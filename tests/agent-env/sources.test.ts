import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { available, command, resolveExecutable } from "../../src/agent-env/exec.ts";
import { head, Sources } from "../../src/agent-env/sources.ts";

function makeLocalGitRepo(
  setup: (repoDir: string) => void,
): { base: string; repoDir: string; rev: string; cleanup: () => void } {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-sources-")));
  const repoDir = path.join(base, "origin");
  fs.mkdirSync(repoDir);
  const git = (args: string[]) =>
    execFileSync("git", ["-c", "user.name=Test", "-c", "user.email=test@example.invalid", ...args], {
      cwd: repoDir,
    })
      .toString()
      .trim();
  git(["init", "-q"]);
  setup(repoDir);
  git(["add", "-A"]);
  git(["commit", "-qm", "fixture"]);
  const rev = git(["rev-parse", "HEAD"]);
  return {
    base,
    repoDir,
    rev,
    cleanup: () => fs.rmSync(base, { recursive: true, force: true }),
  };
}

function writeFile(dir: string, rel: string, content: string, mode = 0o644) {
  const full = path.join(dir, rel);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.writeFileSync(full, content, { mode });
}

test("Sources.tree reads pinned directory with exec bit & upstream license, rejects single files and symlinks", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(dir, "LICENSE", "MIT License\n");
    writeFile(dir, "skills/demo/SKILL.md", "---\nname: demo\ndescription: Demo\n---\nHello\n");
    writeFile(dir, "skills/demo/run.sh", "#!/bin/sh\necho ok\n", 0o755);
    writeFile(dir, "skills/linky/SKILL.md", "---\nname: linky\n---\n");
    fs.symlinkSync("../demo/SKILL.md", path.join(dir, "skills/linky/bad-link"));
    writeFile(dir, "single.txt", "just a file\n");
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    const blobs = sources.tree({ repo: "example/repo", revision: fixture.rev }, "skills/demo");
    assert.equal(blobs.get("SKILL.md")?.mode, 0o644);
    assert.equal(blobs.get("run.sh")?.mode, 0o755);
    assert.equal(blobs.get("UPSTREAM-LICENSE")?.data.toString(), "MIT License\n");

    assert.throws(
      () => sources.tree({ repo: "example/repo", revision: fixture.rev }, "single.txt"),
      /must be a directory/,
    );
    assert.throws(
      () => sources.tree({ repo: "example/repo", revision: fixture.rev }, "skills/linky"),
      /Links\/submodules\/special files rejected/,
    );
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.skill validates frontmatter strictly, rewrites manual skills, and adapts helpers safely", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(
      dir,
      "skills/spoof/SKILL.md",
      "# No frontmatter\n\n```yaml\nname: spoof\n```\n",
    );
    writeFile(
      dir,
      "skills/helper/SKILL.md",
      "---\nname: helper\ndescription: Helper\n---\nHelper instructions.\n",
    );
    writeFile(
      dir,
      "skills/workflow/SKILL.md",
      '---\nname: workflow\ndescription: Manual workflow\n---\nStep 1: call the Skill tool with "helper".\n',
    );
    writeFile(
      dir,
      "skills/workflow/agents/openai.yaml",
      "policy:\n  allow_implicit_invocation: true\n",
    );
    writeFile(
      dir,
      "skills/collide/SKILL.md",
      '---\nname: collide\ndescription: Collides\n---\ncall the Skill tool with "helper".\n',
    );
    writeFile(dir, "skills/collide/references/_agent-env/helper/INSTRUCTIONS.md", "existing\n");
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    assert.throws(
      () =>
        sources.skill({
          name: "spoof",
          policy: "auto",
          git: { repo: "example/repo", revision: fixture.rev, path: "skills/spoof" },
        }),
      /requires YAML frontmatter/,
    );

    const manual = sources.skill({
      name: "workflow",
      policy: "manual",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/workflow" },
    });
    const skillText = manual.get("SKILL.md")!.data.toString();
    assert.match(skillText, /disable-model-invocation: true/);
    assert.match(skillText, /user-invocable: true/);
    assert.match(skillText, /references\/_agent-env\/helper\/INSTRUCTIONS\.md/);
    assert.ok(manual.has("references/_agent-env/helper/INSTRUCTIONS.md"));
    assert.ok(manual.has("AGENTENV-PROVENANCE.json"));
    assert.match(manual.get("agents/openai.yaml")!.data.toString(), /allow_implicit_invocation: false/);
    assert.ok(manual.has("agents/openai.upstream.yaml.txt"));

    assert.throws(
      () =>
        sources.skill({
          name: "collide",
          policy: "auto",
          git: { repo: "example/repo", revision: fixture.rev, path: "skills/collide" },
        }),
      /Helper reference path collision/,
    );
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.plugin verifies same-repo marketplace plugins and rejects remote sources or identity mismatches", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(
      dir,
      ".claude-plugin/marketplace.json",
      JSON.stringify({
        name: "market",
        plugins: [
          { name: "ok", source: "./plugins/ok" },
          { name: "remote", source: "https://evil.example/plugin.git" },
          { name: "mismatch", source: "./plugins/mismatch" },
        ],
      }),
    );
    writeFile(dir, "plugins/ok/.claude-plugin/plugin.json", JSON.stringify({ name: "ok", version: "1.0.0" }));
    writeFile(dir, "plugins/mismatch/.claude-plugin/plugin.json", JSON.stringify({ name: "other" }));
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    const ok = sources.plugin({ agent: "claude", id: "ok@market", repo: "example/market", revision: fixture.rev });
    assert.ok(ok.has(".claude-plugin/plugin.json"));

    assert.throws(
      () => sources.plugin({ agent: "claude", id: "remote@market", repo: "example/market", revision: fixture.rev }),
      /only pinned same-repository plugin directories/,
    );
    assert.throws(
      () => sources.plugin({ agent: "claude", id: "mismatch@market", repo: "example/market", revision: fixture.rev }),
      /Pinned plugin identity mismatch/,
    );
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("available() ignores empty and relative PATH segments to prevent CWD binary hijacking", () => {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-path-")));
  const prevCwd = process.cwd();
  const prevPath = process.env.PATH;
  try {
    writeFile(dir, "evil-tool", "#!/bin/sh\nexit 0\n", 0o755);
    process.chdir(dir);
    process.env.PATH = `:${path.delimiter}.${path.delimiter}/nonexistent-dir`;
    assert.equal(available("evil-tool"), false);

    process.env.PATH = `${dir}${path.delimiter}${prevPath || ""}`;
    assert.equal(available("evil-tool"), true);
  } finally {
    process.chdir(prevCwd);
    process.env.PATH = prevPath;
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("head() resolves local repo HEAD, command() strips empty/relative PATH entries, and helper adaptation ignores uppercase prose", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(dir, "LICENSE", "MIT\n");
    writeFile(dir, "skills/helper/SKILL.md", "---\nname: helper\ndescription: Helper\n---\nBody\n");
    writeFile(
      dir,
      "skills/prose/SKILL.md",
      '---\nname: prose\ndescription: Prose\n---\nExample: Call the Skill tool with "MySkill" or call the Skill tool with "helper".\n',
    );
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    assert.equal(head("example/repo", () => fixture.repoDir), fixture.rev);
    const out = command(
      [process.execPath, "-e", "console.log(process.env.PATH)"],
      fixture.repoDir,
      { env: { ...process.env, PATH: `:${path.delimiter}.${path.delimiter}${path.dirname(process.execPath)}` } },
    )
      .toString()
      .trim();
    assert.equal(out, path.dirname(process.execPath));

    const blobs = sources.skill({
      name: "prose",
      policy: "auto",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/prose" },
    });
    const text = blobs.get("SKILL.md")!.data.toString();
    assert.match(text, /"MySkill"/);
    assert.match(text, /references\/_agent-env\/helper\/INSTRUCTIONS\.md/);
    assert.equal(blobs.has("references/_agent-env/helper/UPSTREAM-LICENSE"), false);
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.tree ignores root symlinked LICENSE and NOTICE directory, and helper adaptation skips UPSTREAM-* files", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(dir, "docs/REAL-LICENSE", "Apache 2.0\n");
    fs.symlinkSync("docs/REAL-LICENSE", path.join(dir, "LICENSE"));
    writeFile(dir, "NOTICE/sub.txt", "nested notice\n");
    writeFile(dir, "skills/helper/SKILL.md", "---\nname: helper\ndescription: Helper\n---\nBody\n");
    writeFile(dir, "skills/main/SKILL.md", "---\nname: main\ndescription: Main\n---\nNo helper call.\n");
    writeFile(dir, "skills/main/UPSTREAM-NOTICE.md", 'Mentions call the Skill tool with "helper" in docs.\n');
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    const tree = sources.tree({ repo: "example/repo", revision: fixture.rev }, "skills/main");
    assert.equal(tree.has("UPSTREAM-LICENSE"), false);
    assert.equal(tree.has("UPSTREAM-NOTICE"), false);

    const skill = sources.skill({
      name: "main",
      policy: "auto",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/main" },
    });
    assert.equal(skill.has("references/_agent-env/helper/INSTRUCTIONS.md"), false);
    assert.match(skill.get("UPSTREAM-NOTICE.md")!.data.toString(), /call the Skill tool with "helper"/);
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.skill avoids self-embedding helper loops and command() reports signal termination", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(
      dir,
      "skills/self-ref/SKILL.md",
      '---\nname: self-ref\ndescription: Self reference\n---\nNever loop on call the Skill tool with "self-ref".\n',
    );
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    const blobs = sources.skill({
      name: "self-ref",
      policy: "auto",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/self-ref" },
    });
    assert.equal(blobs.has("references/_agent-env/self-ref/INSTRUCTIONS.md"), false);
    assert.throws(
      () => command([process.execPath, "-e", "process.kill(process.pid, 'SIGTERM')"], fixture.repoDir),
      /signal SIGTERM/,
    );
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.skill rejects helper skill containing both SKILL.md and INSTRUCTIONS.md", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(dir, "skills/dup-helper/SKILL.md", "---\nname: dup-helper\ndescription: Helper\n---\nBody\n");
    writeFile(dir, "skills/dup-helper/INSTRUCTIONS.md", "Existing instructions\n");
    writeFile(
      dir,
      "skills/caller/SKILL.md",
      '---\nname: caller\ndescription: Caller\n---\nCall the Skill tool with "dup-helper".\n',
    );
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    assert.throws(
      () =>
        sources.skill({
          name: "caller",
          policy: "auto",
          git: { repo: "example/repo", revision: fixture.rev, path: "skills/caller" },
        }),
      /Helper skill collides with INSTRUCTIONS\.md/,
    );
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources.skill ignores helper-like Skill tool examples inside Markdown fenced code blocks", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(
      dir,
      "skills/fenced/SKILL.md",
      [
        "---",
        "name: fenced",
        "description: Fenced example",
        "---",
        "```md",
        'Example only: call the Skill tool with "nonexistent-helper".',
        "```",
        "~~~text",
        'Also ignored: call the Skill tool with "another-missing".',
        "~~~",
        "",
      ].join("\n"),
    );
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    const blobs = sources.skill({
      name: "fenced",
      policy: "auto",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/fenced" },
    });
    const text = blobs.get("SKILL.md")!.data.toString();
    assert.match(text, /"nonexistent-helper"/);
    assert.match(text, /"another-missing"/);
  } finally {
    sources.close();
    fixture.cleanup();
  }
});

test("Sources guards malformed marketplace/plugin JSON, handles inline triple-backtick code spans, and resolveExecutable ignores relative PATH", () => {
  const fixture = makeLocalGitRepo((dir) => {
    writeFile(dir, ".claude-plugin/marketplace.json", "null");
    writeFile(dir, "skills/helper/SKILL.md", "---\nname: helper\ndescription: Helper\n---\nHelper body.\n");
    writeFile(
      dir,
      "skills/inline-ticks/SKILL.md",
      [
        "---",
        "name: inline-ticks",
        "description: Inline triple backticks",
        "---",
        "```inline code span``` on one line.",
        'Next line: call the Skill tool with "helper".',
        "",
      ].join("\n"),
    );
  });
  const sources = new Sources(() => fixture.repoDir);
  try {
    // Malformed `null` marketplace.json throws a clean domain error, not raw TypeError.
    assert.throws(
      () => sources.plugin({ agent: "claude", id: "ok@market", repo: "example/market", revision: fixture.rev }),
      /Pinned marketplace identity mismatch/,
    );

    // Inline triple-backtick code span at start of line does NOT open a fenced code block.
    const blobs = sources.skill({
      name: "inline-ticks",
      policy: "auto",
      git: { repo: "example/repo", revision: fixture.rev, path: "skills/inline-ticks" },
    });
    assert.match(blobs.get("SKILL.md")!.data.toString(), /references\/_agent-env\/helper\/INSTRUCTIONS\.md/);
    assert.ok(blobs.has("references/_agent-env/helper/INSTRUCTIONS.md"));
  } finally {
    sources.close();
    fixture.cleanup();
  }

  // Malformed `null` plugin.json also throws a clean domain error.
  const badPlugin = makeLocalGitRepo((dir) => {
    writeFile(
      dir,
      ".claude-plugin/marketplace.json",
      JSON.stringify({ name: "market", plugins: [{ name: "bad", source: "./plugins/bad" }] }),
    );
    writeFile(dir, "plugins/bad/.claude-plugin/plugin.json", "null");
  });
  const badSources = new Sources(() => badPlugin.repoDir);
  try {
    assert.throws(
      () => badSources.plugin({ agent: "claude", id: "bad@market", repo: "example/market", revision: badPlugin.rev }),
      /Pinned plugin identity mismatch/,
    );
  } finally {
    badSources.close();
    badPlugin.cleanup();
  }

  // resolveExecutable ignores empty/relative PATH segments and resolves absolute executables cleanly.
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-resolve-")));
  const prevCwd = process.cwd();
  try {
    writeFile(dir, "demo-bin", "#!/bin/sh\nexit 0\n", 0o755);
    process.chdir(dir);
    assert.equal(resolveExecutable("demo-bin", `:${path.delimiter}.${path.delimiter}relative/dir`), null);
    assert.equal(resolveExecutable("demo-bin", `${dir}${path.delimiter}/usr/bin`), path.join(dir, "demo-bin"));
    assert.equal(resolveExecutable(path.join(dir, "demo-bin"), ""), path.join(dir, "demo-bin"));
  } finally {
    process.chdir(prevCwd);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
