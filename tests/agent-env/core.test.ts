import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { builtInCatalog as catalog } from "../../src/agent-env/default-catalog.ts";
import { empty, expand, recipe } from "../../src/agent-env/model.ts";
import { file, privateJson, recover, replace, snapshot } from "../../src/agent-env/fs.ts";
import { applyProject, checkProject, readProject } from "../../src/agent-env/project.ts";
import { Sources } from "../../src/agent-env/sources.ts";

function fixture(fn: (root: string) => void): void {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-test-"));
  try {
    execFileSync("git", ["init", "-q"], { cwd: root });
    fn(root);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const manifest = (profiles: Record<string, string[]>) => ({ ...empty(), components: profiles });

function write(root: string, relPath: string, data: string): void {
  fs.mkdirSync(path.dirname(path.join(root, relPath)), { recursive: true });
  fs.writeFileSync(path.join(root, relPath), data);
}

function quiet<T>(fn: () => T): T {
  const old = console.log;
  console.log = () => {};
  try {
    return fn();
  } finally {
    console.log = old;
  }
}

test("all approved profiles resolve, deduplicate inherited foundation and specialist dependencies", () => {
  for (const name of Object.keys(catalog.profiles)) recipe(catalog, manifest({ ".": [name] }));
  const result = expand(catalog, ["svelte", "react-native", "rust-backend"]);
  assert.equal(result.profiles.filter((n) => n === "engineering").length, 1);
  assert.equal(result.skills.filter((n) => n === "principal-ui-designer").length, 1);
  assert.ok(result.agents.includes("ios-release-engineer"));
  assert.ok(!expand(catalog, ["react-native"]).skills.includes("modern-web-guidance"));
  assert.ok(!expand(catalog, ["swiftui-desktop"]).skills.includes("vercel-react-native-skills"));
});

test("cycle and unknown profile reject", () => {
  const c = structuredClone(catalog);
  c.profiles.engineering.extends = ["ui"];
  assert.throws(() => expand(c, ["svelte"]), /cycle/);
  assert.throws(() => expand(catalog, ["unknown"]), /Unknown/);
});

test("monorepo native specialists at root and nested skills; signing library not discovered", () =>
  fixture((root) => {
    fs.mkdirSync(path.join(root, "apps/mobile"), { recursive: true });
    // Fixture substitutes inline content only for network sources; same resolver and render path.
    const c = structuredClone(catalog);
    for (const s of Object.values(c.skills)) {
      if (s.git) {
        delete s.git;
        s.files = { "SKILL.md": `---\nname: ${s.name}\ndescription: Fixture\n---\nInstructions\n` };
      }
    }
    quiet(() => applyProject(root, c, { shared: manifest({ "apps/mobile": ["react-native"], ".": ["rust-backend"] }) }));
    const r = readProject(root);
    const keys = Object.keys(r.sharedLock.files);
    assert.ok(keys.some((p) => p.startsWith(".claude/agents/ios-release-engineer-")));
    assert.ok(keys.some((p) => p.startsWith(".codex/agents/ios-release-engineer-")));
    assert.ok(keys.some((p) => p.startsWith(".agents/agents/ios-release-engineer-")));
    assert.ok(fs.existsSync(path.join(root, "apps/mobile/.agents/library/ios-signing/SKILL.md")));
    assert.ok(!fs.existsSync(path.join(root, "apps/mobile/.agents/skills/ios-signing")));
    assert.ok(fs.existsSync(path.join(root, "apps/mobile/.agents/skills/vercel-react-native-skills/SKILL.md")));
    assert.ok(!fs.existsSync(path.join(root, ".agents/skills/vercel-react-native-skills")));
    assert.equal(quiet(() => checkProject(root, c)), 0);
  }));

test("existing instructions preserved, locked apply idempotent and catalog update explicit", () =>
  fixture((root) => {
    write(root, "AGENTS.md", "My repository instructions.\n");
    const m = manifest({ ".": ["rust-backend"] });
    quiet(() => applyProject(root, catalog, { shared: m }));
    const p = ".agents/skills/rust-cli-vsa/SKILL.md";
    const prior = fs.readFileSync(path.join(root, p), "utf8");
    const mt = fs.statSync(path.join(root, p)).mtimeMs;
    const c = structuredClone(catalog);
    c.skills["rust-cli-vsa"].files!["SKILL.md"] += "\nNew version.\n";
    quiet(() => applyProject(root, c));
    assert.equal(fs.readFileSync(path.join(root, p), "utf8"), prior);
    assert.equal(fs.statSync(path.join(root, p)).mtimeMs, mt);
    quiet(() => applyProject(root, c, { update: true }));
    assert.match(fs.readFileSync(path.join(root, p), "utf8"), /New version/);
    assert.match(fs.readFileSync(path.join(root, "AGENTS.md"), "utf8"), /^My repository instructions/);
    quiet(() => applyProject(root, c, { shared: empty() }));
    assert.equal(fs.existsSync(path.join(root, p)), false);
    assert.match(fs.readFileSync(path.join(root, "AGENTS.md"), "utf8"), /^My repository instructions/);
  }));

test("unmanaged collisions and modified owned files fail without deleting unrelated work", () =>
  fixture((root) => {
    const p = ".agents/skills/rust-cli-vsa/SKILL.md";
    write(root, p, "Unmanaged");
    assert.throws(() => quiet(() => applyProject(root, catalog, { shared: manifest({ ".": ["rust-backend"] }) })), /collision/);
    assert.equal(fs.readFileSync(path.join(root, p), "utf8"), "Unmanaged");
    assert.equal(fs.existsSync(path.join(root, ".agents/env.json")), false);
    fs.unlinkSync(path.join(root, p));
    quiet(() => applyProject(root, catalog, { shared: manifest({ ".": ["rust-backend"] }) }));
    write(root, p, "My edits");
    assert.throws(() => quiet(() => applyProject(root, catalog, { shared: empty() })), /modified/);
    assert.equal(fs.readFileSync(path.join(root, p), "utf8"), "My edits");
  }));

test("local-only generated files and declarations are ignored, never committed by normal git add", () =>
  fixture((root) => {
    const c = structuredClone(catalog);
    const spec = {
      name: "private-example",
      path: ".",
      policy: "auto" as const,
      git: { repo: "example/skills", revision: "a".repeat(40), path: "skills/private-example" },
    };
    const sources = new Sources();
    const origSkill = sources.skill.bind(sources);
    sources.skill = (s) =>
      s.name === spec.name
        ? new Map([["SKILL.md", { data: Buffer.from("---\nname: private-example\ndescription: Fixture\n---\n"), mode: 0o644 }]])
        : origSkill(s);
    try {
      quiet(() => applyProject(root, c, { local: { ...empty(), skills: [spec] }, sources }));
      execFileSync("git", ["add", "."], { cwd: root });
      const tracked = execFileSync("git", ["ls-files"], { cwd: root }).toString();
      assert.equal(tracked.trim(), "");
      assert.ok(fs.existsSync(path.join(root, ".agents/env.local.json")));
    } finally {
      sources.close();
    }
  }));

test("read-only check leaves mtimes unchanged and reports missing files", () =>
  fixture((root) => {
    quiet(() => applyProject(root, catalog, { shared: manifest({ ".": ["swiftui-desktop"] }) }));
    const p = ".agents/env.lock.json";
    const before = fs.statSync(path.join(root, p)).mtimeMs;
    assert.equal(quiet(() => checkProject(root, catalog)), 0);
    assert.equal(fs.statSync(path.join(root, p)).mtimeMs, before);
    fs.unlinkSync(path.join(root, ".agents/skills/swiftui-engineering/SKILL.md"));
    assert.equal(quiet(() => checkProject(root, catalog)), 1);
  }));

test("transaction recovery restores snapshots and refuses external edit", () =>
  fixture((root) => {
    write(root, "AGENTS.md", "old");
    const before = snapshot(root, "AGENTS.md");
    const after = file("new");
    privateJson(root, ".agents/.state/pending.json", { schema: 1, root, operations: [{ path: "AGENTS.md", before, after }] });
    replace(root, "AGENTS.md", after);
    recover(root, ".agents/.state");
    assert.equal(fs.readFileSync(path.join(root, "AGENTS.md"), "utf8"), "old");
    privateJson(root, ".agents/.state/pending.json", { schema: 1, root, operations: [{ path: "AGENTS.md", before, after }] });
    write(root, "AGENTS.md", "external");
    assert.throws(() => recover(root, ".agents/.state"), /External edit/);
  }));

test("safe path refuses symlinked target parents", () =>
  fixture((root) => {
    const outside = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-outside-"));
    try {
      fs.symlinkSync(outside, path.join(root, ".agents"));
      assert.throws(() => quiet(() => applyProject(root, catalog, { shared: manifest({ ".": ["rust-backend"] }) })), /Unsafe parent/);
      assert.deepEqual(fs.readdirSync(outside), []);
    } finally {
      fs.rmSync(outside, { recursive: true, force: true });
    }
  }));
