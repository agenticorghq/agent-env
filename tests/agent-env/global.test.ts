import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fixture, catalog, write } from "./fixtures.ts";
import { findTopLevelBuildHeader, globalApply, globalCheck, globalInfo, globalState, inspectGlobal } from "../../src/agent-env/global.ts";
import { refreshInstalled, resolveChannel } from "../../src/agent-env/update.ts";
import { file, privateJson, recover, replace, snapshot } from "../../src/agent-env/fs.ts";

// Under Bun 1.4.4, globalThis.Bun.TOML.parse is real and readonly — use it directly!
// Under Node, supply a minimal TOML stub so Cargo merge tests run on both runtimes.
function withTomlRuntime(fn: () => void): void {
  const g = globalThis as { Bun?: { TOML?: { parse?: (s: string) => unknown } } };
  if (g.Bun?.TOML?.parse) {
    fn();
    return;
  }
  const previous = g.Bun;
  g.Bun = {
    TOML: {
      parse: (s: string) => {
        const m = s.match(/rustc-wrapper\s*=\s*"([^"]+)"/);
        const hasBuild = /^\s*\[build\]/m.test(s);
        return hasBuild ? { build: m ? { "rustc-wrapper": m[1] } : {} } : {};
      },
    },
  };
  try {
    fn();
  } finally {
    if (previous === undefined) delete g.Bun;
    else g.Bun = previous;
  }
}

test("Global tool setup merges Gortex instruction writes and is idempotent on repeat apply", () =>
  fixture((root, base) => {
    const bin = path.join(base, "bin");
    const log = path.join(base, "calls.log");
    fs.mkdirSync(bin);
    for (const name of ["gortex", "agent-browser"]) {
      fs.writeFileSync(
        path.join(bin, name),
        `#!${process.execPath}
const fs=require('node:fs'),path=require('node:path');
fs.appendFileSync(${JSON.stringify(log)}, path.basename(process.argv[1])+' '+process.argv.slice(2).join(' ')+'\\n');
if(process.argv[1].endsWith('gortex')){
  const f=path.join(process.cwd(),'.codex/AGENTS.md');fs.mkdirSync(path.dirname(f),{recursive:true});
  const old=fs.existsSync(f)?fs.readFileSync(f,'utf8'):'';
  if(!old.includes('Gortex fixture'))fs.writeFileSync(f,old+'\\nGortex fixture\\n');
}
`,
        { mode: 0o755 },
      );
    }
    process.env.PATH = bin + path.delimiter + process.env.PATH;
    process.env.CARGO_HOME = path.join(root, ".cargo");
    const withNativeTools = structuredClone(catalog);
    withNativeTools.global.tools = [
      ["gortex", "zzet/tap/gortex"],
      ["agent-browser", "agent-browser"],
    ];
    withTomlRuntime(() => {
      write(root, ".codex/AGENTS.md", "Personal instructions\n");
      globalApply(root, withNativeTools);
      const text = fs.readFileSync(path.join(root, ".codex/AGENTS.md"), "utf8");
      assert.match(text, /Personal instructions/);
      assert.match(text, /Gortex fixture/);
      assert.match(text, /Protocol fixture/);
      assert.equal(globalCheck(root, withNativeTools), 0);
      assert.deepEqual(inspectGlobal(root, withNativeTools, false).drift, []);

      // Second apply skips already-verified native setup unless upgradeTools=true.
      globalApply(root, withNativeTools);
      assert.equal(fs.readFileSync(path.join(root, ".codex/AGENTS.md"), "utf8"), text);
      const callsBefore = fs.readFileSync(log, "utf8").trim().split("\n");
      assert.equal(callsBefore.length, 2);

      // Explicit upgradeTools re-runs native setup.
      globalApply(root, withNativeTools, false, true);
      const callsAfter = fs.readFileSync(log, "utf8").trim().split("\n");
      assert.equal(callsAfter.length, 4);
    });
  }));

test("globalCheck passes cleanly after globalApply with --no-tools and reports Cargo issues without crashing", () =>
  fixture((root, base) => {
    const withTools = structuredClone(catalog);
    withTools.global.tools = [["nonexistent-binary-xyz", "nonexistent-formula"]];

    globalApply(root, withTools, true);
    assert.equal(globalCheck(root, withTools), 0);
    assert.equal(globalCheck(root, withTools, false, true), 0);
    assert.equal(globalCheck(root, withTools, true), 0);

    // inspectGlobal returns structured data cleanly without console patching.
    const info = inspectGlobal(root, withTools, false);
    assert.equal(info.toolsSkipped, true);

    // Incompatible CARGO_HOME outside HOME reports drift (exit 1) instead of throwing during --check.
    const outsideCargo = path.join(base, "outside-cargo");
    fs.mkdirSync(outsideCargo);
    process.env.CARGO_HOME = outsideCargo;
    withTomlRuntime(() => {
      privateJson(root, globalState + "/tools.json", { schema: 1, owned: {}, setup: { gortex: true, "agent-browser": true } });
      assert.equal(globalCheck(root, catalog), 1);
    });
  }));

test("globalApply handles symlinked CARGO_HOME and global recover restores interrupted transactions", () =>
  fixture((root, base) => {
    const aliasHome = path.join(base, "home-link");
    fs.symlinkSync(root, aliasHome);
    process.env.CARGO_HOME = path.join(aliasHome, ".cargo");
    const bin = path.join(base, "bin");
    fs.mkdirSync(bin);
    for (const name of ["gortex", "agent-browser"]) {
      fs.writeFileSync(path.join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    }
    process.env.PATH = bin + path.delimiter + process.env.PATH;
    withTomlRuntime(() => {
      globalApply(root, catalog);
      assert.match(fs.readFileSync(path.join(root, ".cargo/config.toml"), "utf8"), /rustc-wrapper = "sccache"/);
      assert.equal(globalCheck(root, catalog), 0);
    });

    // Global transaction recovery restores snapshots.
    const before = snapshot(root, ".codex/AGENTS.md");
    const after = file("corrupted\n");
    privateJson(root, globalState + "/pending.json", { schema: 1, root, operations: [{ path: ".codex/AGENTS.md", before, after }] });
    replace(root, ".codex/AGENTS.md", after);
    recover(root, globalState);
    assert.deepEqual(snapshot(root, ".codex/AGENTS.md"), before);
  }));

test("findTopLevelBuildHeader ignores [build] inside TOML strings/comments and handles single-line quotes with triple quotes", () => {
  const toml = [
    '# [build]',
    'description = "contains \'\'\' and \\"\\"\\" inside single-line string"',
    "literal = 'also contains \"\"\" safely'",
    'multiline = """',
    '[build]',
    'escaped \\""" still inside multiline',
    '"""',
    "lit_multi = '''",
    "[build]",
    "'''",
    "[build] # real header",
    'jobs = 4',
    "",
  ].join("\n");
  const found = findTopLevelBuildHeader(toml);
  assert.ok(found !== null);
  assert.equal(toml.slice(found!.start, found!.end), "[build] # real header");

  const onlyInStrings = 'note = """\n[build]\n"""\n';
  assert.equal(findTopLevelBuildHeader(onlyInStrings), null);
});

test("ensureTools installs missing Homebrew formula once and upgrades only on upgradeTools=true; refreshInstalled skips dev runs", () =>
  fixture((root, base) => {
    const bin = path.join(base, "bin");
    const log = path.join(base, "brew.log");
    fs.mkdirSync(bin);
    for (const name of ["gortex", "agent-browser"]) {
      fs.writeFileSync(path.join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    }
    fs.writeFileSync(
      path.join(bin, "brew"),
      `#!${process.execPath}
const fs=require('node:fs'),path=require('node:path');
const args=process.argv.slice(2);
fs.appendFileSync(${JSON.stringify(log)}, args.join(' ')+'\\n');
if(args[0]==='install'&&args[1]==='demo-formula'){
  fs.writeFileSync(path.join(${JSON.stringify(bin)},'demo-tool'),'#!/bin/sh\\nexit 0\\n',{mode:0o755});
}
`,
      { mode: 0o755 },
    );
    process.env.PATH = bin + path.delimiter + process.env.PATH;
    process.env.CARGO_HOME = path.join(root, ".cargo");
    const withTool = structuredClone(catalog);
    withTool.global.tools = [["demo-tool", "demo-formula"]];
    withTomlRuntime(() => {
      globalApply(root, withTool);
      assert.deepEqual(fs.readFileSync(log, "utf8").trim().split("\n"), ["install demo-formula"]);
      // Repeat apply does not upgrade owned formula without upgradeTools=true.
      globalApply(root, withTool);
      assert.deepEqual(fs.readFileSync(log, "utf8").trim().split("\n"), ["install demo-formula"]);
      // Explicit upgradeTools=true upgrades owned formula.
      globalApply(root, withTool, false, true);
      assert.deepEqual(fs.readFileSync(log, "utf8").trim().split("\n"), ["install demo-formula", "upgrade demo-formula"]);
      // Development run (execPath != ~/.local/bin/agent-env) skips self-refresh.
      assert.equal(refreshInstalled(root), false);
    });
  }));

test("refreshInstalled enforces stable vs preview channel, skips full binary download when up to date, validates checksum, and activates candidate", () =>
  fixture((root, base) => {
    const bin = path.join(base, "bin");
    const dlLog = path.join(base, "downloads.log");
    fs.mkdirSync(bin);
    const v1 = '#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.1.0"; else echo "agent-env apply"; fi\n';
    const v2 = '#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.2.0"; else echo "agent-env apply"; fi\n';
    const installedPath = path.join(root, ".local/bin/agent-env");
    replace(root, ".local/bin/agent-env", file(v1, 0o755));
    const candPath = path.join(base, "cand-v2");
    fs.writeFileSync(candPath, v2, { mode: 0o755 });

    fs.writeFileSync(
      path.join(bin, "curl"),
      `#!${process.execPath}
const fs=require('node:fs'),crypto=require('node:crypto'),a=process.argv.slice(2);
if(!a.includes('=https')||!a.includes('--tlsv1.2'))process.exit(2);
const outIdx=a.indexOf('-o');
const outPath=outIdx!==-1?a[outIdx+1]:null;
const url=a[a.length-1]||'';
const writeOut=(buf)=>{if(outPath)fs.writeFileSync(outPath,buf);else process.stdout.write(buf);};
const releases=JSON.parse(process.env.AH_RELEASES||'[]');
if(url.endsWith('/releases/latest')){
  const latest=releases.find(r=>!r.draft&&!r.prerelease);
  if(!latest)process.exit(22);
  writeOut(JSON.stringify(latest));
  process.exit(0);
}
if(url.includes('/releases?per_page=100')){
  writeOut(JSON.stringify(releases));
  process.exit(0);
}
if(url.includes('/releases/download/')){
  const asset=url.split('/').pop();
  fs.appendFileSync(${JSON.stringify(dlLog)}, asset+'\\n');
  const src=process.env.AH_CAND;
  if(asset.endsWith('.sha256')){
    const sha=process.env.AH_BAD_SHA?('0'.repeat(64)):crypto.createHash('sha256').update(fs.readFileSync(src)).digest('hex');
    writeOut(sha+'  '+asset.replace(/\\.sha256$/,'')+'\\n');
  } else {
    writeOut(fs.readFileSync(src));
  }
  process.exit(0);
}
process.exit(2);
`,
      { mode: 0o755 },
    );

    const prevPath = process.env.PATH;
    const prevReleases = process.env.AH_RELEASES;
    const prevCand = process.env.AH_CAND;
    const prevBadSha = process.env.AH_BAD_SHA;
    process.env.PATH = bin + path.delimiter + prevPath;
    process.env.AH_CAND = candPath;
    try {
      // Invalid AGENT_ENV_CHANNEL values fail explicitly.
      assert.throws(() => resolveChannel(false, "beta"), /Invalid AGENT_ENV_CHANNEL/);
      assert.equal(resolveChannel(false, "stable"), "stable");
      assert.equal(resolveChannel(false, "preview"), "preview");
      assert.equal(resolveChannel(true, "stable"), "preview");

      // Prerelease-only list fails explicitly on stable channel with --preview hint.
      process.env.AH_RELEASES = JSON.stringify([
        { tag_name: "agent-env-" + "b".repeat(40), draft: false, prerelease: true },
      ]);
      assert.throws(() => refreshInstalled(root, false, installedPath), /--preview/);

      // Checksum mismatch fails cleanly without changing the active binary.
      process.env.AH_BAD_SHA = "1";
      assert.throws(() => refreshInstalled(root, true, installedPath), /Release checksum mismatch/);
      assert.equal(fs.readFileSync(installedPath, "utf8"), v1);
      delete process.env.AH_BAD_SHA;

      // Explicit includePreview=true downloads checksum + binary and activates the candidate.
      fs.writeFileSync(dlLog, "");
      assert.equal(refreshInstalled(root, true, installedPath), true);
      assert.equal(fs.readFileSync(installedPath, "utf8"), v2);
      assert.equal(fs.readFileSync(path.join(root, ".local/bin/agent-env.previous"), "utf8"), v1);
      const firstRunDownloads = fs.readFileSync(dlLog, "utf8").trim().split("\n");
      assert.equal(firstRunDownloads.length, 2);
      assert.match(firstRunDownloads[0], /\.sha256$/);
      assert.doesNotMatch(firstRunDownloads[1], /\.sha256$/);

      // Repeat refresh when already up to date fetches ONLY .sha256 and skips the full binary download.
      fs.writeFileSync(dlLog, "");
      assert.equal(refreshInstalled(root, true, installedPath), false);
      const secondRunDownloads = fs.readFileSync(dlLog, "utf8").trim().split("\n");
      assert.equal(secondRunDownloads.length, 1);
      assert.match(secondRunDownloads[0], /\.sha256$/);

      // Switching from preview -> stable emits an explicit channel-switch notice and updates last.json channel.
      const v3 = '#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.3.0"; else echo "agent-env apply"; fi\n';
      const candV3 = path.join(base, "cand-v3");
      fs.writeFileSync(candV3, v3, { mode: 0o755 });
      process.env.AH_CAND = candV3;
      process.env.AH_RELEASES = JSON.stringify([
        { tag_name: "agent-env-" + "c".repeat(40), draft: false, prerelease: false },
      ]);
      const notices: string[] = [];
      const origLog = console.log;
      console.log = (...args: unknown[]) => notices.push(args.map(String).join(" "));
      try {
        assert.equal(refreshInstalled(root, false, installedPath), true);
      } finally {
        console.log = origLog;
      }
      assert.ok(notices.some((l) => l.includes("Switching AgentEnv release channel (preview -> stable)")));
      const lastMeta = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
      assert.equal(lastMeta.channel, "stable");
      assert.equal(lastMeta.tag, "agent-env-" + "c".repeat(40));

      // Identical-hash promotion across channels updates last.json channel/tag without re-downloading binary (returns false).
      fs.writeFileSync(dlLog, "");
      process.env.AH_RELEASES = JSON.stringify([
        { tag_name: "agent-env-" + "d".repeat(40), draft: false, prerelease: true },
      ]);
      assert.equal(refreshInstalled(root, true, installedPath), false);
      const promoDownloads = fs.readFileSync(dlLog, "utf8").trim().split("\n");
      assert.equal(promoDownloads.length, 1);
      assert.match(promoDownloads[0], /\.sha256$/);
      const promoMeta = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
      assert.equal(promoMeta.channel, "preview");
      assert.equal(promoMeta.tag, "agent-env-" + "d".repeat(40));

      // SHA-256 Git repository release tags (64 hex chars) are accepted alongside 40-char SHA-1 tags.
      const sha256Tag = "agent-env-" + "e".repeat(64);
      process.env.AH_RELEASES = JSON.stringify([{ tag_name: sha256Tag, draft: false, prerelease: false }]);
      assert.equal(refreshInstalled(root, false, installedPath), false);
      const sha256Meta = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
      assert.equal(sha256Meta.channel, "stable");
      assert.equal(sha256Meta.tag, sha256Tag);

      // SemVer stable (vX.Y.Z) and prerelease (vX.Y.Z-rc.1) tags are accepted with channel enforcement.
      process.env.AH_RELEASES = JSON.stringify([{ tag_name: "v0.2.0-rc.1", draft: false, prerelease: true }]);
      assert.throws(() => refreshInstalled(root, false, installedPath), /No stable AgentEnv release/);
      assert.equal(refreshInstalled(root, true, installedPath), false);
      const semverPreMeta = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
      assert.equal(semverPreMeta.channel, "preview");
      assert.equal(semverPreMeta.tag, "v0.2.0-rc.1");

      process.env.AH_RELEASES = JSON.stringify([{ tag_name: "v0.2.0", draft: false, prerelease: false }]);
      assert.equal(refreshInstalled(root, false, installedPath), false);
      const semverMeta = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
      assert.equal(semverMeta.channel, "stable");
      assert.equal(semverMeta.tag, "v0.2.0");
    } finally {
      process.env.PATH = prevPath;
      if (prevReleases === undefined) delete process.env.AH_RELEASES;
      else process.env.AH_RELEASES = prevReleases;
      if (prevCand === undefined) delete process.env.AH_CAND;
      else process.env.AH_CAND = prevCand;
      if (prevBadSha === undefined) delete process.env.AH_BAD_SHA;
      else process.env.AH_BAD_SHA = prevBadSha;
    }
  }));

test("cargoOperation merges under existing [build], rejects conflicting wrapper or legacy ~/.cargo/config, and validates tools.json/global recipe", () =>
  fixture((root, base) => {
    const bin = path.join(base, "bin");
    fs.mkdirSync(bin);
    for (const name of ["gortex", "agent-browser"]) {
      fs.writeFileSync(path.join(bin, name), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
    }
    process.env.PATH = bin + path.delimiter + process.env.PATH;
    process.env.CARGO_HOME = path.join(root, ".cargo");
    withTomlRuntime(() => {
      // Merge into an existing [build] section preserving existing keys (including multiline strings with [build]).
      write(root, ".cargo/config.toml", 'note = """\n[build]\n"""\n[build]\njobs = 4\n');
      globalApply(root, catalog);
      const merged = fs.readFileSync(path.join(root, ".cargo/config.toml"), "utf8");
      assert.match(merged, /\[build\]\nrustc-wrapper = "sccache"\njobs = 4/);

      // Conflicting rustc-wrapper is refused cleanly.
      write(root, ".cargo/config.toml", '[build]\nrustc-wrapper = "ccache"\n');
      assert.throws(() => globalApply(root, catalog), /Another Cargo rustc-wrapper is configured/);

      // Legacy ~/.cargo/config blocks apply.
      write(root, ".cargo/config.toml", "[build]\njobs = 4\n");
      write(root, ".cargo/config", "[build]\njobs = 2\n");
      assert.throws(() => globalApply(root, catalog), /Legacy Cargo config exists/);
      fs.unlinkSync(path.join(root, ".cargo/config"));

      // Malformed tools.json fails both globalCheck (including validateOnly) and globalInfo.
      privateJson(root, globalState + "/tools.json", { schema: 1, owned: "bad", setup: {} });
      assert.throws(() => globalCheck(root, catalog, true), /Invalid global tool receipt/);
      assert.throws(() => globalInfo(root, catalog), /Invalid global tool receipt/);

      // globalCheck(validateOnly=true) rejects invalid global recipe (e.g. private skill in global.skills).
      privateJson(root, globalState + "/tools.json", { schema: 1, owned: {}, setup: {} });
      const badCat = structuredClone(catalog);
      badCat.skills["priv-g"] = {
        name: "priv-g",
        policy: "private",
        files: { "SKILL.md": "---\nname: priv-g\ndescription: P\n---\n" },
      };
      badCat.global.skills = ["priv-g"];
      assert.throws(() => globalCheck(root, badCat, true), /Private skills cannot be installed globally/);
    });
  }));
