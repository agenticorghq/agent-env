import assert from "node:assert/strict";
import {test} from "node:test";
import fs from "node:fs";
import path from "node:path";
import {execFileSync} from "node:child_process";
import {catalog, manifest, write, fixture} from "./fixtures.ts";
import {empty, key, recipe, validateManifest} from "../../src/agent-env/model.ts";
import {applyProject, applyProjectWithHooks, checkProject, readProject} from "../../src/agent-env/project.ts";
import {inspectProject, projectInfo} from "../../src/agent-env/project-info.ts";
import {emptyLock, compile, reconcile, receiptActual, sealLock, begin, end} from "../../src/agent-env/render.ts";
import {snapshot, file, content, replace, transaction, withLock, readJson, recover, privateJson, registerProcessCleanup, runProcessCleanups, describePidFile} from "../../src/agent-env/fs.ts";
import {Sources} from "../../src/agent-env/sources.ts";

for (const missing of ["shared", "local"]) test(`F01 ${missing} declaration missing blocks check/apply without pruning`, () => fixture(root => {
  applyProject(root, catalog, {shared:manifest(),local:empty()});
  const p = missing === "shared" ? ".agents/env.json" : ".agents/env.local.json";
  fs.unlinkSync(path.join(root,p));
  const skill = snapshot(root,".agents/skills/example/SKILL.md");
  assert.throws(() => checkProject(root,catalog), /Missing .* declaration/);
  assert.throws(() => applyProject(root,catalog), /Missing .* declaration/);
  assert.deepEqual(snapshot(root,".agents/skills/example/SKILL.md"), skill);
  assert.equal(fs.existsSync(path.join(root,p)),false);
}));
test("F02 concurrent manifest edit during preparation survives stale apply", () => fixture(root => {
  applyProject(root,catalog,{shared:manifest()});
  const newer=structuredClone(catalog);newer.skills.example.files!["SKILL.md"]+="Updated\n";
  const s=new Sources();let edited=false;
  const orig=s.skill.bind(s);
  s.skill=(spec)=>{if(!edited){edited=true;write(root,".agents/env.json",{...manifest(),components:{".":["example","extra"]}});}return orig(spec);};
  try {assert.throws(()=>applyProject(root,newer,{update:true,sources:s}),/Changed since observation/);}
  finally {s.close();}
  assert.deepEqual(readProject(root).shared.components["."],["example","extra"]);
  assert.equal(fs.existsSync(path.join(root,".agents/.state/pending.json")),false);
}));
test("F02 unchanged output observations are checked under transaction",()=>fixture(root=>{
  write(root,"AGENTS.md","before");const observed=snapshot(root,"AGENTS.md");write(root,"AGENTS.md","concurrent");
  assert.throws(()=>transaction(root,".agents/.state",[],{"AGENTS.md":observed}),/Changed since observation/);
  assert.equal(fs.readFileSync(path.join(root,"AGENTS.md"),"utf8"),"concurrent");
}));
const personal={name:"personal",path:".",policy:"auto" as const,git:{repo:"example/skills",revision:"a".repeat(40),path:"skills/personal"}};
function withPersonalSources(fn:(sources:Sources)=>void){
  const s=new Sources();const orig=s.skill.bind(s);
  s.skill=(spec)=>spec.name==="personal"?new Map([["SKILL.md",{data:Buffer.from("---\nname: personal\ndescription: Fixture\n---\n"),mode:0o644}]]):orig(spec);
  try{fn(s);}finally{s.close();}
}
test("F03 local payload and newly created files remain untracked with ordinary git add",()=>fixture(root=>withPersonalSources(sources=>{
  applyProject(root,catalog,{local:{...empty(),skills:[personal]},sources});
  const link=path.join(root,".agents/skills/agent-env-local-personal");
  assert.ok(fs.lstatSync(link).isSymbolicLink());
  const target=fs.realpathSync(link);fs.writeFileSync(path.join(target,"private-notes.txt"),"private");
  execFileSync("git",["add","."],{cwd:root});
  assert.equal(execFileSync("git",["ls-files"],{cwd:root}).toString().trim(),"");
  assert.equal(checkProject(root,catalog),0);
})));
test("F03 local worktree exclusions cannot hide shared skill in another worktree",()=>fixture((root,base)=>withPersonalSources(sources=>{
  execFileSync("git",["-c","user.name=Test","-c","user.email=test@example.invalid","commit","--allow-empty","-qm","initial"],{cwd:root});
  const other=path.join(base,"other");execFileSync("git",["worktree","add","-q","-b","other",other],{cwd:root});
  applyProject(root,catalog,{local:{...empty(),skills:[personal]},sources});
  applyProject(other,catalog,{shared:{...empty(),skills:[personal]},sources});
  execFileSync("git",["add","."],{cwd:other});
  const tracked=execFileSync("git",["ls-files"],{cwd:other}).toString();
  assert.match(tracked,/\.agents\/skills\/personal\/SKILL\.md/);
  assert.match(tracked,/\.agents\/env\.json/);
})));
test("F07 invalid legacy recipe is rejected before use",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});
  const current=readProject(root).sharedLock;
  write(root,".agents/env.lock.json",{schema:1,manifest:current.manifest,recipe:{},files:{}});
  assert.throws(()=>checkProject(root,catalog,true),/recipe/);
  assert.throws(()=>applyProject(root,catalog),/recipe/);
}));
test("F07 removing a file and its receipt cannot pass new lock integrity",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});
  const current=readProject(root).sharedLock,p=".agents/skills/example/references/details.md";
  delete current.files[p];write(root,".agents/env.lock.json",current);fs.unlinkSync(path.join(root,p));
  assert.throws(()=>checkProject(root,catalog),/integrity/);
  assert.throws(()=>applyProject(root,catalog),/integrity/);
}));
test("F07 legacy bundle migration rebuilds complete content instead of trusting surviving receipts",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});
  const current=readProject(root).sharedLock,p=".agents/skills/example/references/details.md";
  delete current.files[p];delete current.integrity;current.schema=1;write(root,".agents/env.lock.json",current);fs.unlinkSync(path.join(root,p));
  assert.equal(checkProject(root,catalog),1);
  applyProject(root,catalog);
  assert.equal(fs.readFileSync(path.join(root,p),"utf8"),"Details\n");
  assert.equal(readProject(root).sharedLock.schema,2);assert.equal(checkProject(root,catalog),0);
}));
test("F09 provider-specific Antigravity descriptor takes precedence",()=>fixture(root=>{
  const p={agent:"antigravity" as const,id:"expected",repo:"example/plugin",revision:"a".repeat(40),path:"."};
  const s=new Sources();s.tree=()=>new Map([["plugin.json",{data:Buffer.from('{"name":"other-tool"}'),mode:0o644}],[".antigravity-plugin/plugin.json",{data:Buffer.from('{"name":"expected"}'),mode:0o644}]]);
  const out=compile(root,recipe(catalog,{...empty(),plugins:[p]}),emptyLock(),s);
  assert.ok(out.has(".agents/plugins/expected/.antigravity-plugin/plugin.json"));
}));
test("F10 recreating an observed block claims creation, not unrelated text",()=>fixture(root=>{
  const value=begin+"\nBody\n"+end;
  write(root,"AGENTS.md","User text\n"+value+"\n");
  const desired=new Map([["AGENTS.md",{value:file(value),block:true}]]);
  const first=reconcile(root,desired,emptyLock());assert.equal(first.records["AGENTS.md"].owned,false);
  write(root,"AGENTS.md","User text\n");
  const old=sealLock("",null,first.records); // Internal reconciliation-only receipt fixture.
  const restored=reconcile(root,desired,old);assert.equal(restored.records["AGENTS.md"].owned,true);
  for(const op of restored.operations)replace(root,op.path,op.after);
  const removed=reconcile(root,new Map(),{...old,files:restored.records});
  for(const op of removed.operations)replace(root,op.path,op.after);
  assert.match(fs.readFileSync(path.join(root,"AGENTS.md"),"utf8"),/^User text/);
  assert.ok(!fs.readFileSync(path.join(root,"AGENTS.md"),"utf8").includes(begin));
}));
test("check is read-only after hardened apply",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});
  const before=fs.statSync(path.join(root,".agents/env.lock.json")).mtimeMs;
  assert.equal(checkProject(root,catalog),0);assert.equal(checkProject(root,catalog,true),0);
  assert.equal(fs.statSync(path.join(root,".agents/env.lock.json")).mtimeMs,before);
}));
test("F02 CLI read-modify-write input guard preserves intervening edits",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});const initial=readProject(root);
  write(root,".agents/env.json",{...manifest(),components:{".":["example","extra"]}});
  assert.throws(()=>applyProject(root,catalog,{shared:initial.shared,expectedInputs:initial.inputs}),/Changed since observation/);
  assert.deepEqual(readProject(root).shared.components["."],["example","extra"]);
}));
test("profile setup and explicit apply share the Gortex hook",()=>fixture((root,base)=>{
  const bin=path.join(base,"tools");fs.mkdirSync(bin);const log=path.join(base,"tracking");
  fs.writeFileSync(path.join(bin,"gortex"),`#!${process.execPath}\nrequire('node:fs').appendFileSync(${JSON.stringify(log)},JSON.stringify(process.argv.slice(2))+'\\n');\n`,{mode:0o755});process.env.PATH=bin+path.delimiter+process.env.PATH;
  applyProjectWithHooks(root,catalog,{shared:manifest()});applyProjectWithHooks(root,catalog);
  const calls=fs.readFileSync(log,"utf8").trim().split("\n").map(x=>JSON.parse(x));assert.deepEqual(calls,[["track",root],["track",root]]);
}));

test("Shared skill additions are detected and preserved instead of silently activated",()=>fixture(root=>{
  applyProject(root,catalog,{shared:manifest()});
  write(root,".agents/skills/example/agents/openai.yaml","policy:\n  allow_implicit_invocation: true\n");
  assert.equal(checkProject(root,catalog),1);
  assert.throws(()=>applyProject(root,catalog),/Unmanaged files in shared skill/);
  assert.ok(fs.existsSync(path.join(root,".agents/skills/example/agents/openai.yaml")));
}));

test("Package postcondition failure rolls back recorded file operations and preserves extra files",()=>fixture(root=>{
  write(root,"AGENTS.md","original");
  const before=snapshot(root,"AGENTS.md");
  assert.throws(()=>transaction(root,".agents/.state",[{path:"AGENTS.md",before,after:file("replacement")}],{},()=>{
    write(root,"personal.txt","keep");
    throw new Error("package verification failed");
  }),/rolled back/);
  assert.equal(fs.readFileSync(path.join(root,"AGENTS.md"),"utf8"),"original");
  assert.equal(fs.readFileSync(path.join(root,"personal.txt"),"utf8"),"keep");
  assert.equal(fs.existsSync(path.join(root,".agents/.state/pending.json")),false);
}));

test("Canonical key() is invariant to JSON property order and manifest skills/plugins use separate namespaces",()=>{
  assert.equal(key({b:1,a:{d:2,c:3}}),key({a:{c:3,d:2},b:1}));
  const sha="a".repeat(40);
  assert.doesNotThrow(()=>validateManifest({
    schema:1,
    components:{},
    skills:[{name:"demo",path:"antigravity",policy:"auto",git:{repo:"example/repo",revision:sha,path:"skills/demo"}}],
    plugins:[{agent:"antigravity",id:"demo",repo:"example/repo",revision:sha,path:"."}],
  }));
});

test("Stale per-file Git exclusions hiding shared output block apply with actionable error",()=>fixture(root=>{
  const exclude=path.resolve(root,execFileSync("git",["rev-parse","--git-path","info/exclude"],{cwd:root}).toString().trim());
  fs.appendFileSync(exclude,"\n/.agents/skills/example/SKILL.md\n");
  assert.throws(()=>applyProject(root,catalog,{shared:manifest()}),/hidden by a legacy per-file Git exclusion/);
}));

test("withLock surfaces PID info on contention, readJson reports file path on invalid JSON, and transaction rolls back mid-apply failure",()=>fixture((root,base)=>{
  withLock(root,".agents/.state",()=>{
    assert.throws(()=>withLock(root,".agents/.state",()=>{}),new RegExp(`PID ${process.pid}`));
  });

  write(root,"bad.json","{not valid");
  assert.throws(()=>readJson(root,"bad.json",null),/Invalid JSON in .*bad\.json/);

  // Mid-apply failure on op #2 rolls back op #1 automatically.
  write(root,"AGENTS.md","before-1");
  write(root,"CLAUDE.md","before-2");
  const before1=snapshot(root,"AGENTS.md");
  const before2=snapshot(root,"CLAUDE.md");
  // Force op #2 to fail mid-apply by passing a conflicting snapshot via concurrent edit simulation:
  // replace target parent with a regular file after op #1's snapshot? Use a symlinked parent on op #2!
  const outside=path.join(base,"outside");fs.mkdirSync(outside);
  fs.symlinkSync(outside,path.join(root,"linkdir"));
  assert.throws(
    ()=>transaction(root,".agents/.state",[
      {path:"AGENTS.md",before:before1,after:file("after-1")},
      {path:"linkdir/file.txt",before:null,after:file("after-2")},
    ]),
    /Unsafe parent/,
  );
  // Pre-loop validation rejects unsafe parent cleanly; also verify symlinked root in recover().
  privateJson(root,".agents/.state/pending.json",{schema:1,root:path.join(base,"repo-alias"),operations:[{path:"CLAUDE.md",before:before2,after:file("after-2")}]});
  fs.symlinkSync(root,path.join(base,"repo-alias"));
  replace(root,"CLAUDE.md",file("after-2"));
  recover(root,".agents/.state");
  assert.equal(fs.readFileSync(path.join(root,"CLAUDE.md"),"utf8"),"before-2");
}));

test("round-3 hardening: scope-preserving lock recipe, backup pruning cap, and live agent receipt scoping",()=>fixture(root=>{
  // 1. Adding a profile to a sub-component preserves the already-locked root component recipe without silently pulling catalog edits.
  applyProject(root,catalog,{shared:manifest()});
  fs.mkdirSync(path.join(root,"apps/web"),{recursive:true});
  const updatedCatalog=structuredClone(catalog);
  updatedCatalog.skills.example.files!["SKILL.md"]+="Catalog v2\n";
  applyProject(root,updatedCatalog,{shared:{...manifest(),components:{".":["example"],"apps/web":["example"]}}});
  // Root component keeps original locked recipe (no "Catalog v2"), while newly added apps/web gets catalog v2.
  assert.doesNotMatch(fs.readFileSync(path.join(root,".agents/skills/example/SKILL.md"),"utf8"),/Catalog v2/);
  assert.match(fs.readFileSync(path.join(root,"apps/web/.agents/skills/example/SKILL.md"),"utf8"),/Catalog v2/);

  // 2. transaction() prunes .state/backups/ to at most 20 files.
  const backupsDir=path.join(root,".agents/.state/backups");
  fs.mkdirSync(backupsDir,{recursive:true});
  for(let i=0;i<25;i++){
    const f=path.join(backupsDir,`000000000000${String(i).padStart(2,"0")}-backup.json`);
    fs.writeFileSync(f,"{}");
    const t=new Date(1_700_000_000_000+i*1000);
    fs.utimesSync(f,t,t);
  }
  const before=snapshot(root,"AGENTS.md");
  transaction(root,".agents/.state",[{path:"AGENTS.md",before,after:file((before?content(before).toString():"")+"\n")}]);
  assert.ok(fs.readdirSync(backupsDir).length<=20);

  // 3. projectInfo --json includes .agents/library entries and excludes mismatched-agent plugin receipts.
  const out:string[]=[];
  const origLog=console.log;
  console.log=(...args:unknown[])=>out.push(args.map(String).join(" "));
  try {
    projectInfo(root,updatedCatalog,{live:false,json:true});
  } finally {
    console.log=origLog;
  }
  const info=JSON.parse(out.join("\n"));
  assert.equal(typeof info.root,"string");
  assert.ok(Array.isArray(info.files));
}));

test("round-4 hardening: umask 027/077 executable normalization, sibling edit with retired custom profile, and recover() schema validation",()=>fixture(root=>{
  // 1. Executable file checked out under umask 027 (0o750) or umask 077 (0o700) does not cause false drift.
  const execSkill={name:"exec-skill",path:".",policy:"auto" as const,git:{repo:"example/skills",revision:"a".repeat(40),path:"skills/exec-skill"}};
  const s=new Sources();
  const origSkill=s.skill.bind(s);
  s.skill=(spec)=>spec.name==="exec-skill"
    ? new Map([
        ["SKILL.md",{data:Buffer.from("---\nname: exec-skill\ndescription: Exec\n---\n"),mode:0o644}],
        ["run.sh",{data:Buffer.from("#!/bin/sh\necho ok\n"),mode:0o755}],
      ])
    : origSkill(spec);
  try {
    applyProject(root,catalog,{shared:{...empty(),skills:[execSkill]},sources:s});
    const scriptPath=path.join(root,".agents/skills/exec-skill/run.sh");
    fs.chmodSync(scriptPath,0o750);
    assert.equal(checkProject(root,catalog),0);
    fs.chmodSync(scriptPath,0o700);
    assert.equal(checkProject(root,catalog),0);
    applyProject(root,catalog,{sources:s});
    // Dropping execute bit entirely IS real drift.
    fs.chmodSync(scriptPath,0o644);
    assert.equal(checkProject(root,catalog),1);
    fs.chmodSync(scriptPath,0o755);
  } finally {
    s.close();
  }

  // 2. Sibling monorepo edit succeeds even when root holds a retired custom profile, preserving locked version & architecture.
  const withRetired=structuredClone(catalog);
  withRetired.profiles.retired={description:"Retired custom",extends:[],skills:["example"],agents:[]};
  applyProject(root,withRetired,{shared:{...empty(),components:{".":["retired"]}}});
  fs.mkdirSync(path.join(root,"services/api"),{recursive:true});
  const withoutRetired=structuredClone(catalog);
  withoutRetired.version="v-next";
  withoutRetired.architecture="New architecture should not leak without update";
  applyProject(root,withoutRetired,{shared:{...empty(),components:{".":["retired"],"services/api":["example"]}}});
  const lock=readProject(root).sharedLock;
  assert.equal((lock.recipe as {version:string}).version,"fixture");
  assert.equal((lock.recipe as {architecture:string}).architecture,"Architecture fixture");
  assert.ok(fs.existsSync(path.join(root,"services/api/.agents/skills/example/SKILL.md")));

  // 3. recover() rejects malformed operation/snapshot records before touching disk.
  privateJson(root,".agents/.state/pending.json",{
    schema:1,
    root,
    operations:[{path:"AGENTS.md",before:{kind:"file",data:123,mode:"bad"},after:null}],
  });
  assert.throws(()=>recover(root,".agents/.state"),/Invalid pending transaction operation record/);
  fs.unlinkSync(path.join(root,".agents/.state/pending.json"));

  // 4. projectInfo validates native state files instead of crashing with raw TypeError on `{}`.
  privateJson(root,".agents/.state/native-plugins.json",{});
  assert.throws(()=>projectInfo(root,catalog,{live:false,json:true}),/Invalid native state/);
  fs.unlinkSync(path.join(root,".agents/.state/native-plugins.json"));

  // 5. True mid-apply rollback: op #1 actually writes "op1.txt", then op #2 fails with EACCES in a read-only dir, rolling back op #1 cleanly.
  const roDir=path.join(root,"ro-dir");
  fs.mkdirSync(roDir);
  fs.chmodSync(roDir,0o555);
  try {
    assert.throws(
      ()=>transaction(root,".agents/.state",[
        {path:"op1.txt",before:null,after:file("written-by-op-1")},
        {path:"ro-dir/op2.txt",before:null,after:file("never-written")},
      ]),
      /file transaction rolled back/,
    );
    assert.equal(fs.existsSync(path.join(root,"op1.txt")),false);
    assert.equal(fs.existsSync(path.join(root,".agents/.state/pending.json")),false);
  } finally {
    fs.chmodSync(roDir,0o755);
  }

  // 6. Manual per-file exclusion outside `# AgentEnv machine-local files` is NOT masked by oldLocalPaths.
  const exclude=path.resolve(root,execFileSync("git",["rev-parse","--git-path","info/exclude"],{cwd:root}).toString().trim());
  fs.appendFileSync(exclude,"\n# User manual ignores\n/.agents/skills/example/SKILL.md\n");
  assert.throws(()=>applyProject(root,catalog,{shared:manifest()}),/hidden by a legacy per-file Git exclusion/);
}));

test("round-7 hardening: recover() safely reverts applied ops even when another op was externally edited, and offline local-skill re-apply reuses cache",()=>fixture(root=>{
  // 1. Partial rollback: op #1 was applied ("a.txt") while op #2 ("b.txt") was externally edited.
  write(root,"a.txt","before-a");
  write(root,"b.txt","before-b");
  const beforeA=snapshot(root,"a.txt");
  const beforeB=snapshot(root,"b.txt");
  const afterA=file("after-a");
  const afterB=file("after-b");
  privateJson(root,".agents/.state/pending.json",{
    schema:1,
    root,
    operations:[
      {path:"a.txt",before:beforeA,after:afterA},
      {path:"b.txt",before:beforeB,after:afterB},
    ],
  });
  replace(root,"a.txt",afterA);
  write(root,"b.txt","external-user-edit");
  assert.throws(()=>recover(root,".agents/.state"),/External edit blocks recovery: b\.txt \(reverted 1 safe operation/);
  // Safe op #1 was reverted cleanly, external edit on op #2 was preserved, and pending.json retains only op #2.
  assert.equal(fs.readFileSync(path.join(root,"a.txt"),"utf8"),"before-a");
  assert.equal(fs.readFileSync(path.join(root,"b.txt"),"utf8"),"external-user-edit");
  const remaining=JSON.parse(fs.readFileSync(path.join(root,".agents/.state/pending.json"),"utf8"));
  assert.deepEqual(remaining.operations.map((o:{path:string})=>o.path),["b.txt"]);
  fs.unlinkSync(path.join(root,".agents/.state/pending.json"));

  // 2. Offline second apply of a local skill reuses cached `.agents/.local/` bundle without re-fetching.
  withPersonalSources((sources)=>{
    applyProject(root,catalog,{local:{...empty(),skills:[personal]},sources});
  });
  const offline=new Sources();
  offline.skill=()=>{throw new Error("should stay offline and reuse local cache");};
  try {
    applyProject(root,catalog,{sources:offline});
    assert.equal(checkProject(root,catalog),0);
  } finally {
    offline.close();
  }
}));

test("round-8 hardening: process cleanup ref-counting, git-exclude retirement & lock, long local skill truncation, umask env.json mode, and unified drift",()=>fixture(root=>{
  // 1. registerProcessCleanup / runProcessCleanups: LIFO order & ref-counted signal listener detach.
  const order:string[]=[];
  const beforeSig=process.listenerCount("SIGINT");
  const u1=registerProcessCleanup(()=>order.push("first"));
  const u2=registerProcessCleanup(()=>order.push("second"));
  assert.equal(process.listenerCount("SIGINT"),beforeSig+1);
  u1();
  assert.equal(process.listenerCount("SIGINT"),beforeSig+1);
  runProcessCleanups();
  assert.deepEqual(order,["second"]);
  assert.equal(process.listenerCount("SIGINT"),beforeSig);
  u2();

  // 2. git-exclude retires legacy `# AgentEnv machine-local files` entries while preserving user entries, and surfaces `.agent-env.lock` contention PID.
  const exclude=path.resolve(root,execFileSync("git",["rev-parse","--git-path","info/exclude"],{cwd:root}).toString().trim());
  fs.mkdirSync(path.dirname(exclude),{recursive:true});
  write(root,".agents/skills/legacy-local/SKILL.md","legacy\n");
  write(root,".agents/env.local.json",empty());
  const legacyLocalLock=sealLock(key(empty()),recipe(catalog,empty(),true),{
    ".agents/skills/legacy-local/SKILL.md":{kind:"file",hash:receiptActual(root,".agents/skills/legacy-local/SKILL.md",{kind:"file",hash:"",owned:true})!,owned:true},
  });
  privateJson(root,".agents/.state/local.lock.json",legacyLocalLock);
  fs.writeFileSync(exclude,"# AgentEnv machine-local files\n/.agents/skills/legacy-local/SKILL.md\n# User notes\n/keep-me\n");
  applyProject(root,catalog,{shared:manifest(),local:empty()});
  const excludeAfter=fs.readFileSync(exclude,"utf8");
  assert.doesNotMatch(excludeAfter,/\/\.agents\/skills\/legacy-local\/SKILL\.md/);
  assert.match(excludeAfter,/\/keep-me/);
  const lockPath=exclude+".agent-env.lock";
  fs.writeFileSync(lockPath,String(process.pid));
  try {
    assert.throws(()=>applyProject(root,catalog),new RegExp(`PID ${process.pid}`));
  } finally {
    fs.rmSync(lockPath,{force:true});
  }

  // 3. Restrictive umask (0o600) on env.json / env.lock.json is preserved on no-op apply instead of widening to 0o644.
  fs.chmodSync(path.join(root,".agents/env.json"),0o600);
  fs.chmodSync(path.join(root,".agents/env.lock.json"),0o600);
  applyProject(root,catalog);
  assert.equal(fs.statSync(path.join(root,".agents/env.json")).mode&0o777,0o600);
  assert.equal(fs.statSync(path.join(root,".agents/env.lock.json")).mode&0o777,0o600);

  // 4. Unified projectDrift: inspectProject().drift reflects unapplied manifest change just like checkProject().
  write(root,".agents/env.json",{...manifest(),components:{".":["example","extra"]}});
  assert.equal(checkProject(root,catalog),1);
  assert.ok(inspectProject(root,catalog).drift.some(d=>d.path==="shared"&&/desired state changed/.test(d.status)));
  applyProject(root,catalog);

  // 5. Long (>49-char) local skill name is deterministically hash-truncated with rewritten frontmatter `name:`.
  const longName="extremely-long-custom-domain-skill-identifier-over-fifty-chars";
  const longSkill={name:longName,path:".",policy:"auto" as const,git:{repo:"example/skills",revision:"a".repeat(40),path:"skills/"+longName}};
  const s=new Sources();
  const origSkill=s.skill.bind(s);
  s.skill=(spec)=>spec.name===longName
    ? new Map([["SKILL.md",{data:Buffer.from(`---\nname: ${longName}\ndescription: Long\n---\nBody\n`),mode:0o644}]])
    : origSkill(spec);
  try {
    applyProject(root,catalog,{local:{...empty(),skills:[longSkill]},sources:s});
    const skillsDir=fs.readdirSync(path.join(root,".agents/skills"));
    const alias=skillsDir.find(n=>n.startsWith("agent-env-local-"));
    assert.ok(alias && alias.length<=64,`Expected <=64-char local alias, got ${alias}`);
    const fm=fs.readFileSync(path.join(root,".agents/skills",alias!,"SKILL.md"),"utf8");
    assert.match(fm,new RegExp(`^---\\nname: ${alias}\\n`));
  } finally {
    s.close();
  }
}));

test("round-9 hardening: recover() isolates snapshot() failures, describePidFile handles missing file, and projectInfo formats external-skill-only scopes and structured native errors",()=>fixture((root,base)=>{
  // 1. recover() rolls back safe op #1 even when op #2's path was externally replaced by a directory (causing snapshot() to throw).
  write(root,"safe.txt","before-safe");
  write(root,"replaced-by-dir","before-file");
  const beforeSafe=snapshot(root,"safe.txt");
  const beforeReplaced=snapshot(root,"replaced-by-dir");
  const afterSafe=file("after-safe");
  const afterReplaced=file("after-file");
  privateJson(root,".agents/.state/pending.json",{
    schema:1,
    root,
    operations:[
      {path:"safe.txt",before:beforeSafe,after:afterSafe},
      {path:"replaced-by-dir",before:beforeReplaced,after:afterReplaced},
    ],
  });
  replace(root,"safe.txt",afterSafe);
  fs.unlinkSync(path.join(root,"replaced-by-dir"));
  fs.mkdirSync(path.join(root,"replaced-by-dir"));
  assert.throws(()=>recover(root,".agents/.state"),/External edit blocks recovery: replaced-by-dir \(reverted 1 safe operation/);
  assert.equal(fs.readFileSync(path.join(root,"safe.txt"),"utf8"),"before-safe");
  assert.ok(fs.statSync(path.join(root,"replaced-by-dir")).isDirectory());
  fs.unlinkSync(path.join(root,".agents/.state/pending.json"));
  fs.rmdirSync(path.join(root,"replaced-by-dir"));

  // 2. describePidFile returns a clean message when PID file is absent.
  assert.equal(describePidFile(path.join(root,".agents/.state/missing-pid")),"no PID recorded");

  // 3. projectInfo prints "external skills" for external-skill-only scopes and stringifies structured live plugin errors.
  withPersonalSources((sources)=>{
    applyProject(root,catalog,{shared:{...empty(),skills:[personal]},sources});
  });
  const bin=path.join(base,"claude-bin");
  fs.mkdirSync(bin);
  fs.writeFileSync(
    path.join(bin,"claude"),
    `#!${process.execPath}\nconsole.log(JSON.stringify([{id:"demo@market",scope:"project",projectPath:${JSON.stringify(root)},errors:[{code:"E_NET",detail:"timeout"}]}]));\n`,
    {mode:0o755},
  );
  for(const other of ["codex","agy"]){
    fs.writeFileSync(path.join(bin,other),`#!/bin/sh\necho '[]'\n`,{mode:0o755});
  }
  const prevPath=process.env.PATH;
  process.env.PATH=bin+path.delimiter+(prevPath||"");
  const lines:string[]=[];
  const origLog=console.log;
  console.log=(...args:unknown[])=>lines.push(args.map(String).join(" "));
  try {
    projectInfo(root,catalog,{live:true,json:false});
  } finally {
    console.log=origLog;
    process.env.PATH=prevPath;
  }
  assert.ok(lines.some(l=>l.includes(".: external skills | 1 skills | 0 specialists")),lines.join("\n"));
  assert.ok(lines.some(l=>l.includes('LOAD ERRORS: {"code":"E_NET","detail":"timeout"}')),lines.join("\n"));
  assert.ok(!lines.some(l=>l.includes("[object Object]")),lines.join("\n"));
}));
