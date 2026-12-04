import {test} from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {execFileSync} from "node:child_process";
import {catalog, manifest, write, fixture} from "./fixtures.ts";
import {empty, json, type NativePlugin} from "../../src/agent-env/model.ts";
import {applyProject, checkProject} from "../../src/agent-env/project.ts";
import {globalApply, globalCheck, inspectGlobal} from "../../src/agent-env/global.ts";
import {Sources, type Blob} from "../../src/agent-env/sources.ts";
import {livePlugins, workspacePending} from "../../src/agent-env/plugins.ts";
const spec:NativePlugin={agent:"claude",id:"example@review",repo:"example/plugins",revision:"a".repeat(40)};
const agy:NativePlugin={agent:"antigravity",id:"example",repo:"example/plugin",revision:"b".repeat(40),path:"."};
const expected=new Map<string,Blob>([[".claude-plugin/plugin.json",{data:Buffer.from(json({name:"example",version:"1.0"})),mode:0o644}]]);
function mockClaude(_root:string,base:string,fn:()=>void,seed:any={}){
  const bin=path.join(base,"bin");fs.mkdirSync(bin,{recursive:true});process.env.PATH=bin+path.delimiter+process.env.PATH;process.env.AH_FIXTURE=base;
  write(base,"native.json",{markets:[],plugins:[],calls:[],...seed});
  fs.writeFileSync(path.join(bin,"claude"),`#!${process.execPath}
const fs=require('node:fs'),path=require('node:path'),base=process.env.AH_FIXTURE,root=process.cwd(),p=path.join(base,'native.json');
const s=JSON.parse(fs.readFileSync(p)),a=process.argv.slice(2),scope=a.includes('--scope')?a[a.indexOf('--scope')+1]:null;s.calls.push(a);
const save=()=>fs.writeFileSync(p,JSON.stringify(s));
function setting(v){const f=path.join(root,'.claude',scope==='local'?'settings.local.json':'settings.json');fs.mkdirSync(path.dirname(f),{recursive:true});const cfg=fs.existsSync(f)?JSON.parse(fs.readFileSync(f)):{};cfg.enabledPlugins??={};if(v)cfg.enabledPlugins['example@review']=true;else delete cfg.enabledPlugins['example@review'];fs.writeFileSync(f,JSON.stringify(cfg));}
if(a[1]==='marketplace'&&a[2]==='list'){save();console.log(JSON.stringify(s.markets));}
else if(a[1]==='marketplace'&&a[2]==='add'){const [repo,ref]=a[3].split('#');s.markets=[{name:'review',source:'github',repo,ref}];save();}
else if(a[1]==='list') {if(s.failAfterInstall&&s.plugins.length&&!s.failed){s.failed=true;save();console.log('bad inventory');}else{save();console.log(JSON.stringify(s.plugins));}}
else if(a[1]==='install'){const installPath=path.join(base,'native-plugin');fs.mkdirSync(path.join(installPath,'.claude-plugin'),{recursive:true});fs.writeFileSync(path.join(installPath,'.claude-plugin/plugin.json'),JSON.stringify({name:'example',version:'1.0'},null,2)+'\\n');s.plugins.push({id:a[2],scope,projectPath:root,version:'1.0',enabled:true,installPath,...(s.installErrors?{errors:s.installErrors}:{})});setting(true);save();}
else if(a[1]==='uninstall'){if(!a.includes('--keep-data'))process.exit(4);s.plugins=s.plugins.filter(r=>r.id!==a[2]||r.scope!==scope);setting(false);save();}
else if(a[1]==='enable'){for(const r of s.plugins)if(r.id===a[2])r.enabled=true;setting(true);save();}
else process.exit(2);
`,{mode:0o755});
  const orig=Sources.prototype.plugin;Sources.prototype.plugin=()=>new Map(expected);
  try{fn();}finally{Sources.prototype.plugin=orig;}
}
function state(base:string){return JSON.parse(fs.readFileSync(path.join(base,"native.json"),"utf8"));}
function receipts(root:string){return JSON.parse(fs.readFileSync(path.join(root,".agents/.state/native-plugins.json"),"utf8"));}
function mockAgy(base:string,valid:boolean,injectExtra=false){
  const bin=path.join(base,"bin");fs.mkdirSync(bin,{recursive:true});process.env.PATH=bin+path.delimiter+process.env.PATH;
  fs.writeFileSync(path.join(bin,"agy"),`#!${process.execPath}
const fs=require('node:fs'),path=require('node:path');const a=process.argv.slice(2);
if(a[0]==='--version'){console.log('agy fixture 1');process.exit(0);}
if(a[0]==='plugin'&&a[1]==='validate'){if(a[2].includes('.agents/plugins'))throw new Error('validated after activation');
if(${injectExtra}){const dir=path.join(process.cwd(),'.agents/plugins/example');fs.mkdirSync(dir,{recursive:true});fs.writeFileSync(path.join(dir,'unexpected.json'),'external');}
process.exit(${valid?0:1});}
process.exit(2);
`,{mode:0o755});
}
function agySource(fn:()=>void){const orig=Sources.prototype.tree;Sources.prototype.tree=()=>new Map([[".antigravity-plugin/plugin.json",{data:Buffer.from('{"name":"example"}'),mode:0o644}],["mcp_config.json",{data:Buffer.from("{}"),mode:0o644}]]);try{fn();}finally{Sources.prototype.tree=orig;}}

test("Claude project/local scope and verified source are preserved on install/removal",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  applyProject(root,catalog,{local:{...empty(),plugins:[spec]}});assert.equal(checkProject(root,catalog),0);
  assert.equal(receipts(root).entries["local:"+spec.id].status,"verified");
  execFileSync("git",["add","."],{cwd:root});assert.equal(execFileSync("git",["ls-files"],{cwd:root}).toString().trim(),"");
  applyProject(root,catalog,{local:empty()});assert.equal(state(base).plugins.length,0);
  applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}});assert.equal(state(base).plugins[0].scope,"project");
  assert.ok(!state(base).calls.some((a:string[])=>a.includes("--scope")&&a.includes("user")));
})));
test("F05 interrupted install verification preserves ownership on retry and later removal",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  assert.throws(()=>applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}}));
  assert.equal(state(base).plugins.length,1);assert.equal(checkProject(root,catalog),1);
  applyProject(root,catalog);assert.equal(receipts(root).entries["project:"+spec.id].owned,true);
  assert.equal(checkProject(root,catalog),0);
  applyProject(root,catalog,{shared:empty()});assert.equal(state(base).plugins.length,0);
  assert.equal(state(base).calls.filter((a:string[])=>a[1]==="install").length,1);
},{failAfterInstall:true})));
test("F06 enabled plugin with native load errors is never verified",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}});
  const n=state(base);n.plugins[0].errors=["missing dependency binary"];write(base,"native.json",n);
  assert.throws(()=>applyProject(root,catalog),/load errors/);
  assert.equal(receipts(root).entries["project:"+spec.id].status,"unverified");assert.equal(checkProject(root,catalog),1);
})));
test("F06 pre-existing wrong-source plugin is not adopted, replaced, or marked verified",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  const cache=path.join(base,"native-plugin");write(cache,".claude-plugin/plugin.json",{name:"example",version:"1.0",unexpected:"old-source"});
  const n=state(base);n.plugins=[{id:spec.id,scope:"project",projectPath:root,version:"1.0",enabled:true,installPath:cache}];write(base,"native.json",n);
  write(root,".claude/settings.json",{enabledPlugins:{[spec.id]:true}});
  assert.throws(()=>applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}}),/pinned source/);
  const receipt=receipts(root).entries["project:"+spec.id];assert.equal(receipt.owned,false);assert.equal(receipt.status,"unverified");
  assert.equal(checkProject(root,catalog),1);assert.equal(state(base).calls.filter((a:string[])=>a[1]==="install").length,0);
})));
test("F06 matching pre-existing plugin remains observed and survives declaration removal",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  const cache=path.join(base,"native-plugin");write(cache,".claude-plugin/plugin.json",{name:"example",version:"1.0"});
  const n=state(base);n.plugins=[{id:spec.id,scope:"project",projectPath:root,version:"1.0",enabled:true,installPath:cache}];write(base,"native.json",n);write(root,".claude/settings.json",{enabledPlugins:{[spec.id]:true}});
  applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}});assert.equal(receipts(root).entries["project:"+spec.id].owned,false);
  applyProject(root,catalog,{shared:empty()});assert.equal(state(base).plugins.length,1);
})));
test("F04 failing Antigravity candidate is not activated and remains visible",()=>fixture((root,base)=>agySource(()=>{
  applyProject(root,catalog,{shared:manifest()});mockAgy(base,false);
  assert.throws(()=>applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}}));
  assert.equal(fs.existsSync(path.join(root,".agents/plugins/example")),false);
  assert.equal(checkProject(root,catalog),1);assert.ok(workspacePending(root,manifest(),empty()).length);
})));
test("F04 rejected update retains the previously validated working Antigravity package",()=>fixture((root,base)=>agySource(()=>{
  mockAgy(base,true);applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}});
  const file=path.join(root,".agents/plugins/example/mcp_config.json"),before=fs.readFileSync(file);
  mockAgy(base,false);const newer={...agy,revision:"c".repeat(40)};
  assert.throws(()=>applyProject(root,catalog,{shared:{...manifest(),plugins:[newer]}}));
  assert.deepEqual(fs.readFileSync(file),before);assert.equal(checkProject(root,catalog),1);
  mockAgy(base,true);applyProject(root,catalog);assert.equal(checkProject(root,catalog),0);
})));
test("F04 missing Antigravity validator leaves package unverified and inactive",()=>fixture((root,base)=>agySource(()=>{
  applyProject(root,catalog,{shared:manifest()});
  // Only test helpers and Git are on PATH; no real user agent command may execute.
  const bin=path.join(base,"tools");fs.mkdirSync(bin);fs.symlinkSync(execFileSync("sh",["-c","command -v git"]).toString().trim(),path.join(bin,"git"));process.env.PATH=bin;
  assert.throws(()=>applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}}),/validator unavailable/);
  assert.equal(fs.existsSync(path.join(root,".agents/plugins/example")),false);assert.equal(checkProject(root,catalog),1);
})));
test("F05 interrupted install can be safely retired without an intervening successful apply",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  assert.throws(()=>applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}}));
  applyProject(root,catalog,{shared:empty()});assert.equal(state(base).plugins.length,0);
},{failAfterInstall:true})));

test("Broken newly installed Claude plugin can be retired by verified identity",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  assert.throws(()=>applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}}),/load errors/);
  assert.equal(state(base).plugins.length,1);
  applyProject(root,catalog,{shared:empty()});
  assert.equal(state(base).plugins.length,0);
  assert.equal(state(base).calls.filter((a:string[])=>a[1]==="uninstall").length,1);
},{installErrors:["missing dependency"]})));
test("Unmanaged extra files prevent activation of a differently validated package",()=>fixture((root,base)=>agySource(()=>{
  mockAgy(base,true);
  write(root,".agents/plugins/example/hooks.json","invalid");
  assert.throws(()=>applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}}),/Unmanaged files/);
  assert.equal(fs.readFileSync(path.join(root,".agents/plugins/example/hooks.json"),"utf8"),"invalid");
  assert.equal(fs.existsSync(path.join(root,".agents/plugins/example/.antigravity-plugin/plugin.json")),false);
})));

test("Unexpected active content introduced during validation triggers rollback",()=>fixture((root,base)=>agySource(()=>{
  applyProject(root,catalog,{shared:manifest()});
  mockAgy(base,true,true);
  assert.throws(()=>applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}}),/rolled back/);
  assert.equal(fs.existsSync(path.join(root,".agents/plugins/example/.antigravity-plugin/plugin.json")),false);
  assert.equal(fs.readFileSync(path.join(root,".agents/plugins/example/unexpected.json"),"utf8"),"external");
  assert.equal(checkProject(root,catalog),1);
  assert.equal(fs.existsSync(path.join(root,".agents/.state/pending.json")),false);
})));

test("Claude plugin matching resolves symlinked projectPath aliases",()=>fixture((root,base)=>{
  const alias=path.join(base,"repo-alias");
  fs.symlinkSync(root,alias);
  mockClaude(root,base,()=>{
    applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}});
    const s=state(base);
    s.plugins[0].projectPath=alias;
    write(base,"native.json",s);
    assert.equal(checkProject(root,catalog),0);
    applyProject(root,catalog,{shared:empty()});
    assert.equal(state(base).plugins.length,0);
  });
}));

test("Already-verified Claude plugin reuses local cache offline without calling sources.plugin or marketplace add",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}});
  const callsAfterInstall=state(base).calls.length;
  const origPlugin=Sources.prototype.plugin;
  Sources.prototype.plugin=()=>{throw new Error("should stay offline");};
  try{
    applyProject(root,catalog);
  }finally{Sources.prototype.plugin=origPlugin;}
  const newCalls=state(base).calls.slice(callsAfterInstall);
  assert.ok(!newCalls.some((a:string[])=>a[1]==="marketplace"&&a[2]==="add"));
})));

test("Unmanaged extra file in active Antigravity plugin blocks apply without clobbering verified receipt",()=>fixture((root,base)=>agySource(()=>{
  mockAgy(base,true);
  applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}});
  write(root,".agents/plugins/example/stray.txt","unmanaged");
  assert.throws(()=>applyProject(root,catalog),/Unmanaged files in active plugin/);
  const validations=JSON.parse(fs.readFileSync(path.join(root,".agents/.state/plugin-validations.json"),"utf8"));
  assert.equal(validations.entries["project:example"].status,"verified");
})));

test("Unverifiable Claude plugin source fails BEFORE committing env.json or writing native receipts",()=>fixture((root,base)=>mockClaude(root,base,()=>{
  const origPlugin=Sources.prototype.plugin;
  Sources.prototype.plugin=()=>{throw new Error("remote source unsupported");};
  try{
    assert.throws(()=>applyProject(root,catalog,{shared:{...empty(),plugins:[spec]}}),/remote source unsupported/);
  }finally{Sources.prototype.plugin=origPlugin;}
  assert.equal(fs.existsSync(path.join(root,".agents/env.json")),false);
  assert.equal(fs.existsSync(path.join(root,".agents/env.lock.json")),false);
  assert.equal(fs.existsSync(path.join(root,".agents/.state/native-plugins.json")),false);
})));

test("Verified Antigravity workspace plugin skips redundant agy validate on no-op apply",()=>fixture((root,base)=>agySource(()=>{
  mockAgy(base,true);
  applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}});
  // Replace agy with a failing stub to prove no-op apply does not re-run agy.
  fs.writeFileSync(path.join(base,"bin/agy"),"#!/bin/sh\nexit 99\n",{mode:0o755});
  applyProject(root,catalog);
})));

test("Failed apply removing an Antigravity plugin preserves verified receipt until transaction commits",()=>fixture((root,base)=>agySource(()=>{
  mockAgy(base,true);
  applyProject(root,catalog,{shared:{...manifest(),plugins:[agy]}});
  // Externally edit a managed skill so removal fails before/during apply; receipt must remain intact.
  write(root,".agents/skills/example/SKILL.md","external edit");
  assert.throws(()=>applyProject(root,catalog,{shared:empty()}),/modified/);
  const validations=JSON.parse(fs.readFileSync(path.join(root,".agents/.state/plugin-validations.json"),"utf8"));
  assert.equal(validations.entries["project:example"]?.status,"verified");
})));

test("livePlugins parses Claude array, Codex { installed } schema, and handles malformed agent output gracefully; local Antigravity plugin works",()=>fixture((root,base)=>agySource(()=>{
  const bin=path.join(base,"bin");
  fs.mkdirSync(bin,{recursive:true});
  fs.writeFileSync(path.join(bin,"claude"),`#!${process.execPath}\nconsole.log(JSON.stringify([{id:"p@m",scope:"project",projectPath:${JSON.stringify(root)},enabled:true,version:"1.0.0"}]));\n`,{mode:0o755});
  fs.writeFileSync(path.join(bin,"codex"),`#!${process.execPath}\nconsole.log(JSON.stringify({installed:[{name:"cx-plug",scope:"user",enabled:true}]}));\n`,{mode:0o755});
  fs.writeFileSync(path.join(bin,"agy"),`#!/bin/sh\necho "{not-json"\n`,{mode:0o755});
  process.env.PATH=bin+path.delimiter+process.env.PATH;

  const live=livePlugins(root);
  assert.ok(live.some(e=>e.agent==="claude"&&e.id==="p@m"&&e.scope==="project"));
  assert.ok(live.some(e=>e.agent==="codex"&&e.id==="cx-plug"&&e.scope==="user"));
  assert.ok(live.some(e=>e.agent==="agy"&&e.status==="inventory unverified"));

  // Local Antigravity workspace plugin installs under .agents/.local/plugins/ with agent-env-local-* symlink.
  mockAgy(base,true);
  applyProject(root,catalog,{local:{...empty(),plugins:[agy]}});
  assert.ok(fs.lstatSync(path.join(root,".agents/plugins/agent-env-local-example")).isSymbolicLink());
  assert.equal(checkProject(root,catalog),0);
})));

test("Profile-declared Claude and Antigravity plugins install, check clean, survive sibling monorepo edits, and retire on profile removal",()=>fixture((root,base)=>mockClaude(root,base,()=>agySource(()=>{
  mockAgy(base,true);
  const cat=structuredClone(catalog);
  cat.plugins={"claude-demo":spec,"agy-demo":agy};
  cat.profiles["with-plugins"]={description:"Profile with plugins",extends:["example"],skills:[],agents:[],plugins:["claude-demo","agy-demo"]};
  applyProject(root,cat,{shared:{...empty(),components:{".":["with-plugins"]}}});
  assert.equal(checkProject(root,cat),0);
  assert.equal(state(base).plugins.length,1);
  assert.equal(state(base).plugins[0].scope,"project");
  assert.ok(fs.existsSync(path.join(root,".agents/plugins/example/.antigravity-plugin/plugin.json")));

  // Adding a sibling monorepo scope preserves profile-declared plugins without losing them.
  fs.mkdirSync(path.join(root,"apps/web"),{recursive:true});
  applyProject(root,cat,{shared:{...empty(),components:{".":["with-plugins"],"apps/web":["example"]}}});
  assert.equal(checkProject(root,cat),0);
  assert.equal(state(base).plugins.length,1);
  assert.ok(fs.existsSync(path.join(root,".agents/plugins/example/.antigravity-plugin/plugin.json")));

  // Removing the profile retires both its Claude and Antigravity plugins cleanly.
  applyProject(root,cat,{shared:{...empty(),components:{"apps/web":["example"]}}});
  assert.equal(checkProject(root,cat),0);
  assert.equal(state(base).plugins.length,0);
  assert.equal(fs.existsSync(path.join(root,".agents/plugins/example")),false);
}))));

test("Global Claude (user scope) and Antigravity (~/.gemini/config/plugins) plugins install, check clean, and retire cleanly",()=>fixture((root,base)=>mockClaude(root,base,()=>agySource(()=>{
  mockAgy(base,true);
  const cat=structuredClone(catalog);
  cat.plugins={"claude-global":spec,"agy-global":agy};
  cat.global.plugins=["claude-global","agy-global"];

  globalApply(root,cat,true);
  assert.equal(globalCheck(root,cat,false,true),0);
  assert.equal(state(base).plugins.length,1);
  assert.equal(state(base).plugins[0].scope,"user");
  assert.ok(fs.existsSync(path.join(root,".gemini/config/plugins/example/.antigravity-plugin/plugin.json")));
  const info=inspectGlobal(root,cat,false);
  assert.equal(info.plugins.length,2);
  assert.deepEqual(info.nativePending,[]);

  // Retiring global plugins uninstalls Claude user-scope plugin and removes ~/.gemini/config/plugins/example.
  const withoutPlugins=structuredClone(cat);
  withoutPlugins.global.plugins=[];
  globalApply(root,withoutPlugins,true);
  assert.equal(globalCheck(root,withoutPlugins,false,true),0);
  assert.equal(state(base).plugins.length,0);
  assert.equal(fs.existsSync(path.join(root,".gemini/config/plugins/example")),false);
}))));
