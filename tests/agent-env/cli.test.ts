import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { main, type MainOptions } from "../../src/agent-env/cli.ts";
import { hash } from "../../src/agent-env/model.ts";
import { activateCandidate } from "../../src/agent-env/update.ts";
import { Sources } from "../../src/agent-env/sources.ts";

async function runCli(
  argv: string[],
  opts: {
    cwd?: string;
    env?: Record<string, string | undefined>;
    stdin?: string;
    isStdinTty?: boolean;
    promptLine?: MainOptions["promptLine"];
    createSources?: MainOptions["createSources"];
    refreshInstalled?: MainOptions["refreshInstalled"];
    spawnChild?: MainOptions["spawnChild"];
  } = {},
) {
  const stdout: string[] = [];
  const stderr: string[] = [];
  const prevLog = console.log;
  const prevErr = console.error;
  const prevCwd = process.cwd();
  const prevEnv = { ...process.env };
  console.log = (...args: unknown[]) => stdout.push(args.map(String).join(" "));
  console.error = (...args: unknown[]) => stderr.push(args.map(String).join(" "));
  if (opts.cwd) process.chdir(opts.cwd);
  if (opts.env) {
    for (const [key, value] of Object.entries(opts.env)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
  try {
    const code = main(argv, {
      ...(opts.stdin !== undefined ? { readStdin: () => opts.stdin! } : {}),
      isStdinTty: () => Boolean(opts.isStdinTty),
      promptLine: opts.promptLine,
      createSources: opts.createSources,
      refreshInstalled: opts.refreshInstalled,
      spawnChild: opts.spawnChild,
    });
    return { code, stdout: stdout.join("\n"), stderr: stderr.join("\n") };
  } finally {
    console.log = prevLog;
    console.error = prevErr;
    process.chdir(prevCwd);
    for (const key of Object.keys(process.env)) {
      if (!(key in prevEnv)) delete process.env[key];
    }
    Object.assign(process.env, prevEnv);
  }
}

async function withTempWorkspace(
  fn: (ctx: { base: string; repo: string; outside: string; home: string; env: Record<string, string> }) => Promise<void>,
) {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-cli-")));
  const repo = path.join(base, "repo");
  const outside = path.join(base, "outside");
  const home = path.join(base, "home");
  const bin = path.join(base, "bin");
  fs.mkdirSync(repo);
  fs.mkdirSync(outside);
  fs.mkdirSync(home);
  fs.mkdirSync(bin);
  // Stub gortex so tests never touch the developer's real Gortex daemon or config.
  fs.writeFileSync(path.join(bin, "gortex"), `#!/bin/sh\nexit 0\n`, { mode: 0o755 });
  execFileSync("git", ["init", "-q"], { cwd: repo });
  const env = {
    HOME: home,
    PATH: `${bin}${path.delimiter}${process.env.PATH || ""}`,
  };
  try {
    await fn({ base, repo, outside, home, env });
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
}

test("help, usage, version, and hidden bootstrap commands match contract", async () => {
  for (const argv of [[], ["--help"], ["-h"], ["help"], ["help", "--help"], ["help", "-h"]]) {
    const res = await runCli(argv);
    assert.equal(res.code, 0);
    assert.ok(res.stdout.includes("agent-env"));
    assert.ok(res.stdout.includes("apply"));
    assert.ok(!res.stdout.includes("bootstrap-protocol"));
    assert.ok(!res.stdout.includes("self-install"));
  }

  const nestedHelp = await runCli(["machine", "apply", "--help"]);
  assert.equal(nestedHelp.code, 0);
  assert.match(nestedHelp.stdout, /agent-env machine apply/);
  assert.match(nestedHelp.stdout, /--no-refresh/);
  assert.match(nestedHelp.stdout, /--no-tools/);

  // `global` remains a working alias for `machine`.
  const aliasHelp = await runCli(["global", "apply", "--help"]);
  assert.equal(aliasHelp.code, 0);
  assert.match(aliasHelp.stdout, /agent-env machine apply/);

  const helpSub = await runCli(["skill", "help", "install"]);
  assert.equal(helpSub.code, 0);
  assert.match(helpSub.stdout, /agent-env skill install/);
  assert.match(helpSub.stdout, /--source-path/);

  const nestedHelpWord = await runCli(["help", "skill", "install"]);
  assert.equal(nestedHelpWord.code, 0);
  assert.match(nestedHelpWord.stdout, /agent-env skill install/);
  assert.match(nestedHelpWord.stdout, /--source-path/);

  const unknownHelp = await runCli(["help", "nonexistent"]);
  assert.equal(unknownHelp.code, 2);
  assert.match(unknownHelp.stderr, /ERROR: Unknown command 'nonexistent'/);

  const unknownNestedHelp = await runCli(["help", "global", "nonexistent"]);
  assert.equal(unknownNestedHelp.code, 2);
  assert.match(unknownNestedHelp.stderr, /ERROR: Unknown command 'nonexistent'/);

  for (const argv of [["version"], ["--version"], ["-v"]]) {
    const res = await runCli(argv);
    assert.equal(res.code, 0);
    assert.match(res.stdout.trim(), /^agent-env \S+ \(.+\)$/);
  }

  const proto = await runCli(["bootstrap-protocol"]);
  assert.equal(proto.code, 0);
  assert.equal(proto.stdout.trim(), "agent-env-bootstrap-1");

  const badInstall = await runCli(["self-install", "not-a-sha"]);
  assert.equal(badInstall.code, 2);
  assert.match(badInstall.stderr, /Invalid installer checksum/);
});

test("profile list works outside Git while repo commands refuse non-Git directories", async () => {
  await withTempWorkspace(async ({ outside, env }) => {
    const list = await runCli(["profile", "list"], { cwd: outside, env });
    assert.equal(list.code, 0);
    assert.match(list.stdout, /rust-backend/);

    const apply = await runCli(["apply"], { cwd: outside, env });
    assert.equal(apply.code, 2);
    assert.match(apply.stderr, /No Git repository found/);
  });
});

test("repository profile lifecycle, drift exit codes (0/1/2), and info --json work end-to-end", async () => {
  await withTempWorkspace(async ({ repo, env }) => {
    fs.mkdirSync(path.join(repo, "services/api"), { recursive: true });

    const install = await runCli(["profile", "install", "rust-backend", "--path=services/api"], { cwd: repo, env });
    assert.equal(install.code, 0, install.stderr);
    assert.ok(fs.existsSync(path.join(repo, "services/api/.agents/skills/rust-cli-vsa/SKILL.md")));

    const clean = await runCli(["apply", "--check"], { cwd: repo, env });
    assert.equal(clean.code, 0, clean.stderr);

    const validated = await runCli(["apply", "--validate"], { cwd: repo, env });
    assert.equal(validated.code, 0, validated.stderr);

    const info = await runCli(["info", "--json"], { cwd: repo, env });
    assert.equal(info.code, 0, info.stderr);
    const parsed = JSON.parse(info.stdout);
    assert.equal(parsed.root, repo);
    assert.ok(parsed.profiles.some((p: any) => p.path === "services/api" && p.profiles.includes("rust-backend")));

    // Introduce drift and verify exit code 1.
    fs.unlinkSync(path.join(repo, "services/api/.agents/skills/rust-cli-vsa/SKILL.md"));
    const drifted = await runCli(["apply", "--check"], { cwd: repo, env });
    assert.equal(drifted.code, 1);

    // Re-apply restores clean state.
    const restored = await runCli(["apply"], { cwd: repo, env });
    assert.equal(restored.code, 0, restored.stderr);
    assert.equal((await runCli(["apply", "--check"], { cwd: repo, env })).code, 0);

    // Remove profile using option-before-positional syntax.
    const removed = await runCli(["profile", "remove", "--path", "services/api", "rust-backend"], { cwd: repo, env });
    assert.equal(removed.code, 0, removed.stderr);
    assert.equal(fs.existsSync(path.join(repo, "services/api/.agents/skills/rust-cli-vsa/SKILL.md")), false);
  });
});

test("external skill install/remove and plugin validation rules work through Commander", async () => {
  await withTempWorkspace(async ({ repo, env }) => {
    const createSources = () => {
      const sources = new Sources();
      const origSkill = sources.skill.bind(sources);
      sources.skill = (s) =>
        s.name === "demo-skill"
          ? new Map([
              ["SKILL.md", { data: Buffer.from("---\nname: demo-skill\ndescription: Fixture\n---\nDemo\n"), mode: 0o644 }],
            ])
          : origSkill(s);
      return sources;
    };
    const sha = "a".repeat(40);
    const install = await runCli(
      [
        "skill",
        "install",
        "example/skills",
        "--skill",
        "demo-skill",
        "--source-path",
        "skills/demo-skill",
        "--revision",
        sha,
        "--manual",
        "--local",
      ],
      { cwd: repo, env, createSources },
    );
    assert.equal(install.code, 0, install.stderr);
    assert.ok(fs.existsSync(path.join(repo, ".agents/env.local.json")));

    const remove = await runCli(["skill", "remove", "demo-skill", "--local"], { cwd: repo, env, createSources });
    assert.equal(remove.code, 0, remove.stderr);
    const localManifest = JSON.parse(fs.readFileSync(path.join(repo, ".agents/env.local.json"), "utf8"));
    assert.deepEqual(localManifest.skills, []);

    const codex = await runCli(["plugin", "install", "demo", "--agent", "codex", "--source", "example/plugins"], {
      cwd: repo,
      env,
      createSources,
    });
    assert.equal(codex.code, 2);
    assert.match(codex.stderr, /Codex native CLI cannot install project-scoped plugins/);

    const claudePath = await runCli(
      ["plugin", "install", "demo@market", "--source", "example/plugins", "--source-path", "sub"],
      { cwd: repo, env, createSources },
    );
    assert.equal(claudePath.code, 2);
    assert.match(claudePath.stderr, /Claude source path comes from its marketplace/);
  });
});

test("global info and strict argument validation reject invalid flags, duplicates, missing values, and extras", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    const gInfo = await runCli(["global", "info", "--json"], { cwd: repo, env });
    assert.equal(gInfo.code, 0, gInfo.stderr);
    const parsed = JSON.parse(gInfo.stdout);
    assert.equal(parsed.root, home);

    const cases: Array<{ argv: string[]; match: RegExp }> = [
      { argv: ["apply", "--unknown"], match: /unknown option '--unknown'/i },
      { argv: ["apply", "-x"], match: /unknown option '-x'/i },
      { argv: ["--unknown", "apply"], match: /unknown option '--unknown'/i },
      { argv: ["global", "--check"], match: /unknown option '--check'/i },
      { argv: ["apply", "--check", "--validate"], match: /cannot be used with option '--validate'/i },
      { argv: ["global", "apply", "--check", "--validate"], match: /cannot be used with option '--validate'/i },
      { argv: ["global", "apply", "--no-refresh=true"], match: /unknown option '--no-refresh=true'/i },
      { argv: ["profile", "install", "rust-backend", "--path", ".", "--path", "."], match: /Duplicate option --path/ },
      { argv: ["profile", "install", "rust-backend", "--path", ""], match: /Missing option value --path/ },
      { argv: ["profile", "install", "rust-backend", "--path"], match: /option '--path <component>' argument missing/i },
      { argv: ["skill", "install", "example/skills", "--skill", "--manual", "--source-path", "dir"], match: /Missing option value --skill/ },
      { argv: ["skill", "install", "example/skills", "--skill", "--source-path", "dir"], match: /Missing option value --skill/ },
      { argv: ["apply", "extra"], match: /too many arguments/i },
      { argv: ["profile", "list", "extra"], match: /too many arguments/i },
      { argv: ["version", "extra"], match: /too many arguments/i },
      { argv: ["bootstrap-protocol", "extra"], match: /too many arguments/i },
      { argv: ["self-install"], match: /missing required argument 'checksum'/i },
      { argv: ["--version", "--unknown"], match: /unknown option '--unknown'/i },
      { argv: ["machine"], match: /Usage: agent-env machine/ },
      { argv: ["global"], match: /Usage: agent-env machine/ },
      { argv: ["profile"], match: /Usage: agent-env profile/ },
      { argv: ["global", "bogus"], match: /unknown command 'bogus'/i },
      { argv: ["profile", "bogus"], match: /unknown command 'bogus'/i },
      { argv: ["skill", "bogus"], match: /unknown command 'bogus'/i },
      { argv: ["plugin", "bogus"], match: /unknown command 'bogus'/i },
      { argv: ["nonexistent"], match: /unknown command 'nonexistent'/i },
    ];

    for (const { argv, match } of cases) {
      const res = await runCli(argv, { cwd: repo, env });
      assert.equal(res.code, 2, `Expected exit code 2 for: ${argv.join(" ")}`);
      assert.match(res.stderr, match, `Unexpected stderr for: ${argv.join(" ")}`);
    }
  });
});

test("runtime ~/.agent-env/catalog.json adds custom profiles/personas and enriches built-in profiles without rebuilding", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    const overlayPath = path.join(home, ".agent-env/catalog.json");
    fs.mkdirSync(path.dirname(overlayPath), { recursive: true });
    fs.writeFileSync(
      overlayPath,
      JSON.stringify(
        {
          schema: 1,
          skills: {
            "billing-rules": {
              policy: "auto",
              files: {
                "SKILL.md": "---\nname: billing-rules\ndescription: Custom billing domain rules\n---\nAlways use integer cents.\n",
              },
            },
          },
          specialists: {
            "billing-reviewer": {
              description: "Reviews billing and ledger invariants",
              skills: ["billing-rules"],
              body: "Verify idempotency keys and ledger balance invariants.",
            },
          },
          profiles: {
            "my-saas": {
              description: "Custom SaaS stack",
              extends: ["rust-backend"],
              skills: ["billing-rules"],
              agents: ["billing-reviewer"],
            },
            "rust-backend": {
              skills: ["billing-rules"],
            },
          },
        },
        null,
        2,
      ),
    );

    const list = await runCli(["profile", "list"], { cwd: repo, env });
    assert.equal(list.code, 0, list.stderr);
    assert.match(list.stdout, /my-saas.*\(custom\)/);
    assert.match(list.stdout, /rust-backend.*\(extended\)/);

    const install = await runCli(["profile", "install", "my-saas"], { cwd: repo, env });
    assert.equal(install.code, 0, install.stderr);
    assert.ok(fs.existsSync(path.join(repo, ".agents/skills/billing-rules/SKILL.md")));
    assert.ok(fs.existsSync(path.join(repo, ".claude/agents/billing-reviewer.md")));
    assert.ok(fs.existsSync(path.join(repo, ".codex/agents/billing-reviewer.toml")));
    assert.ok(fs.existsSync(path.join(repo, ".agents/agents/billing-reviewer/agent.md")));
    assert.equal((await runCli(["apply", "--check"], { cwd: repo, env })).code, 0);

    // Malformed overlay fails catalog commands cleanly without breaking version or --help.
    fs.writeFileSync(overlayPath, JSON.stringify({ schema: 1, profiles: { broken: { description: "Bad", skills: ["missing-skill"] } } }));
    const brokenList = await runCli(["profile", "list"], { cwd: repo, env });
    assert.equal(brokenList.code, 2);
    assert.match(brokenList.stderr, /Unknown skill: missing-skill/);

    const ver = await runCli(["version"], { cwd: repo, env });
    assert.equal(ver.code, 0);
    const help = await runCli(["--help"], { cwd: repo, env });
    assert.equal(help.code, 0);
  });
});

test("agent-native profile/persona/catalog create prompts, stdin persistence, show, and remove work end-to-end", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    // No args prints agent-ready interview prompts with live catalog inventory.
    const profilePrompt = await runCli(["profile", "create"], { cwd: repo, env });
    assert.equal(profilePrompt.code, 0);
    assert.match(profilePrompt.stdout, /AgentEnv Guided Creation Prompt \(profile\)/);
    assert.match(profilePrompt.stdout, /rust-backend/);
    assert.match(profilePrompt.stdout, /agent-env profile create/);

    const personaPrompt = await runCli(["persona", "create", "billing-reviewer"], { cwd: repo, env });
    assert.equal(personaPrompt.code, 0);
    assert.match(personaPrompt.stdout, /AgentEnv Guided Creation Prompt \(specialist\)/);
    assert.match(personaPrompt.stdout, /billing-reviewer/);

    const catalogPrompt = await runCli(["catalog", "create"], { cwd: repo, env });
    assert.equal(catalogPrompt.code, 0);
    assert.match(catalogPrompt.stdout, /AgentEnv Guided Creation Prompt \(catalog\)/);
    assert.match(catalogPrompt.stdout, /agent-env catalog create --stdin/);

    // Apply a multi-item bundle atomically via `catalog create --stdin`.
    const bundleJson = JSON.stringify({
      schema: 1,
      skills: {
        "ledger-rules": {
          policy: "auto",
          files: {
            "SKILL.md": "---\nname: ledger-rules\ndescription: Ledger invariants\n---\nKeep double-entry balanced.\n",
          },
        },
      },
      specialists: {
        "ledger-auditor": {
          description: "Audits ledger and double-entry invariants",
          skills: ["ledger-rules"],
          body: "Verify all postings balance to zero.",
        },
      },
      profiles: {
        "fintech-api": {
          description: "Rust fintech backend",
          extends: ["rust-backend"],
          skills: ["ledger-rules"],
          agents: ["ledger-auditor"],
        },
      },
    });
    const createdBundle = await runCli(["catalog", "create", "--stdin"], { cwd: repo, env, stdin: bundleJson });
    assert.equal(createdBundle.code, 0, createdBundle.stderr);

    // Create another persona via `persona create --stdin` and a profile via direct flags.
    const createdPersona = await runCli(["persona", "create", "payments-reviewer", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        description: "Reviews payment webhook idempotency",
        skills: ["ledger-rules"],
        body: "Check idempotency keys and replay protection.",
      }),
    });
    assert.equal(createdPersona.code, 0, createdPersona.stderr);

    const createdProfile = await runCli(
      [
        "profile",
        "create",
        "payments-service",
        "--description",
        "Payments service profile",
        "--extends",
        "rust-backend",
        "--skills",
        "ledger-rules",
        "--agents",
        "payments-reviewer",
      ],
      { cwd: repo, env },
    );
    assert.equal(createdProfile.code, 0, createdProfile.stderr);

    // Specialist list and catalog show reflect custom items.
    const specList = await runCli(["persona", "list"], { cwd: repo, env });
    assert.equal(specList.code, 0, specList.stderr);
    assert.match(specList.stdout, /ledger-auditor.*\(custom\)/);
    assert.match(specList.stdout, /payments-reviewer.*\(custom\)/);

    const shown = await runCli(["catalog", "show", "--json"], { cwd: repo, env });
    assert.equal(shown.code, 0, shown.stderr);
    const overlay = JSON.parse(shown.stdout);
    assert.ok(overlay.profiles["fintech-api"]);
    assert.ok(overlay.profiles["payments-service"]);

    // Install custom profile directly in repo.
    const install = await runCli(["profile", "install", "payments-service"], { cwd: repo, env });
    assert.equal(install.code, 0, install.stderr);
    assert.ok(fs.existsSync(path.join(repo, ".claude/agents/payments-reviewer.md")));
    assert.equal((await runCli(["apply", "--check"], { cwd: repo, env })).code, 0);

    // Removing a skill still referenced by a specialist fails safely.
    const badRemove = await runCli(["catalog", "remove", "skill", "ledger-rules"], { cwd: repo, env });
    assert.equal(badRemove.code, 2);
    assert.match(badRemove.stderr, /unknown skill: ledger-rules/i);

    // Removing dependent entries in order succeeds and prunes empty overlay file.
    assert.equal((await runCli(["catalog", "remove", "profile", "fintech-api"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "profile", "payments-service"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "persona", "ledger-auditor"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "specialist", "payments-reviewer"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "skill", "ledger-rules"], { cwd: repo, env })).code, 0);
    assert.equal(fs.existsSync(path.join(home, ".agent-env/catalog.json")), false);
  });
});

test("review regressions: self-lockout recovery, retired profile removal, empty-dir pruning, --body text, --replace, list --json, and --no-hooks", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    // 1. Self-lockout recovery: broken overlay referencing a nonexistent skill can still be repaired via `catalog remove`.
    const overlayPath = path.join(home, ".agent-env/catalog.json");
    fs.mkdirSync(path.dirname(overlayPath), { recursive: true });
    fs.writeFileSync(
      overlayPath,
      JSON.stringify({ schema: 1, profiles: { broken: { description: "Broken", skills: ["retired-skill"] } } }),
    );
    const fixed = await runCli(["catalog", "remove", "profile", "broken"], { cwd: repo, env });
    assert.equal(fixed.code, 0, fixed.stderr);
    assert.equal(fs.existsSync(overlayPath), false);

    // 2. Retired custom profile can be removed from a repository even after disappearing from ~/.agent-env/catalog.json.
    assert.equal(
      (
        await runCli(
          ["profile", "create", "temp-stack", "--description", "Temp", "--extends", "rust-backend"],
          { cwd: repo, env },
        )
      ).code,
      0,
    );
    assert.equal((await runCli(["profile", "install", "temp-stack", "--no-hooks"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "profile", "temp-stack"], { cwd: repo, env })).code, 0);
    const removedRetired = await runCli(["profile", "remove", "temp-stack", "--no-hooks"], { cwd: repo, env });
    assert.equal(removedRetired.code, 0, removedRetired.stderr);

    // 3. Empty managed directories are pruned after removal and NOT reported as unmanaged by `info --json`.
    assert.equal(fs.existsSync(path.join(repo, ".agents/skills/rust-cli-vsa")), false);
    assert.equal(fs.existsSync(path.join(repo, ".agents/agents/rust-developer")), false);
    const infoRes = await runCli(["info", "--json"], { cwd: repo, env });
    assert.equal(infoRes.code, 0, infoRes.stderr);
    const infoData = JSON.parse(infoRes.stdout);
    assert.equal(
      infoData.files.some((f: { status: string }) => f.status === "unmanaged"),
      false,
    );

    // 4. Free-form --body starting with `---` works, `--replace` replaces lists, and `<name>` vs JSON mismatch is rejected.
    const dashedBody = await runCli(
      [
        "persona",
        "create",
        "dashed-persona",
        "--description",
        "-- leading dashes allowed",
        "--skills",
        "backend-engineering,rust-cli-vsa",
        "--body",
        "---\nAlways verify invariants.",
      ],
      { cwd: repo, env },
    );
    assert.equal(dashedBody.code, 0, dashedBody.stderr);

    const replaced = await runCli(
      ["persona", "create", "dashed-persona", "--skills", "backend-engineering", "--replace"],
      { cwd: repo, env },
    );
    assert.equal(replaced.code, 0, replaced.stderr);
    const personaListJson = await runCli(["persona", "list", "--json"], { cwd: repo, env });
    assert.equal(personaListJson.code, 0, personaListJson.stderr);
    const personaEntry = JSON.parse(personaListJson.stdout).find((p: { name: string }) => p.name === "dashed-persona");
    assert.deepEqual(personaEntry.skills, ["backend-engineering"]);

    const mismatch = await runCli(["persona", "create", "alpha", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ name: "beta", description: "x", skills: ["backend-engineering"], body: "y" }),
    });
    assert.equal(mismatch.code, 2);
    assert.match(mismatch.stderr, /name mismatch/);

    const promptConflict = await runCli(["profile", "create", "x", "--prompt", "--description", "y"], { cwd: repo, env });
    assert.equal(promptConflict.code, 2);
    assert.match(promptConflict.stderr, /cannot be used with/);

    // 5. `skill list --json` and `profile list --json` return valid structured arrays.
    const skillsJson = await runCli(["skill", "list", "--json"], { cwd: repo, env });
    assert.equal(skillsJson.code, 0, skillsJson.stderr);
    assert.ok(JSON.parse(skillsJson.stdout).some((s: { name: string }) => s.name === "rust-cli-vsa"));

    const profilesJson = await runCli(["profile", "list", "--json"], { cwd: repo, env });
    assert.equal(profilesJson.code, 0, profilesJson.stderr);
    assert.ok(JSON.parse(profilesJson.stdout).some((p: { name: string }) => p.name === "rust-backend"));
  });
});

test("round-2 regressions: per-field replace, non-array rejection, prototype paths, dry-run, show, update, recover, rollback, and TTY guard", async () => {
  await withTempWorkspace(async ({ repo, env }) => {
    // 1. Per-field replace does not wipe built-in `extends` on later additive updates.
    assert.equal(
      (
        await runCli(["catalog", "create", "--stdin"], {
          cwd: repo,
          env,
          stdin: JSON.stringify({
            schema: 1,
            skills: {
              "custom-a": {
                policy: "auto",
                files: { "SKILL.md": "---\nname: custom-a\ndescription: A\n---\nA\n" },
              },
            },
            global: {
              skills: ["custom-a"],
              tools: [["fd", "fd"]],
            },
          }),
        })
      ).code,
      0,
    );
    assert.equal(
      (await runCli(["profile", "create", "rust-backend", "--skills", "custom-a", "--replace"], { cwd: repo, env })).code,
      0,
    );
    assert.equal(
      (await runCli(["profile", "create", "rust-backend", "--extends", "supabase"], { cwd: repo, env })).code,
      0,
    );
    const shownProfile = await runCli(["profile", "show", "rust-backend", "--json"], { cwd: repo, env });
    assert.equal(shownProfile.code, 0, shownProfile.stderr);
    const profileData = JSON.parse(shownProfile.stdout);
    assert.ok(profileData.extends.includes("backend") && profileData.extends.includes("rust") && profileData.extends.includes("supabase"));
    assert.deepEqual(profileData.directSkills, ["custom-a"]);

    // 2. Global overlay skills/tools are visible in `global info --json`.
    const gInfo = await runCli(["global", "info", "--json"], { cwd: repo, env });
    assert.equal(gInfo.code, 0, gInfo.stderr);
    const gData = JSON.parse(gInfo.stdout);
    assert.ok(gData.skills.includes("custom-a"));
    assert.ok(gData.tools.some((t: { binary: string }) => t.binary === "fd"));

    // 3. Non-array string in stdin JSON is rejected instead of spread into characters.
    const badArray = await runCli(["profile", "create", "bad-prof", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ description: "Bad", skills: "abc" }),
    });
    assert.equal(badArray.code, 2);
    assert.match(badArray.stderr, /must be an array/i);

    // 4. `--replace` without field flags fails; `--replace` with `""` clears a list cleanly.
    const bareReplace = await runCli(["profile", "create", "rust-backend", "--replace"], { cwd: repo, env });
    assert.equal(bareReplace.code, 2);
    assert.match(bareReplace.stderr, /--replace requires/);

    const clearSkills = await runCli(["profile", "create", "rust-backend", "--skills", "", "--replace"], { cwd: repo, env });
    assert.equal(clearSkills.code, 0, clearSkills.stderr);
    const cleared = JSON.parse((await runCli(["profile", "show", "rust-backend", "--json"], { cwd: repo, env })).stdout);
    assert.deepEqual(cleared.directSkills, []);

    // 5. `--stdin` on a TTY fails immediately with an actionable message.
    const ttyRes = await runCli(["catalog", "create", "--stdin"], { cwd: repo, env, isStdinTty: true });
    assert.equal(ttyRes.code, 2);
    assert.match(ttyRes.stderr, /No piped input on stdin/);

    // 6. Object.prototype property names in --path are rejected cleanly.
    const protoPath = await runCli(["profile", "install", "rust-backend", "--path", "toString"], { cwd: repo, env });
    assert.equal(protoPath.code, 2);
    assert.match(protoPath.stderr, /Invalid component path/);

    // 7. `persona show --json` works for built-in specialists.
    const personaShow = await runCli(["persona", "show", "rust-developer", "--json"], { cwd: repo, env });
    assert.equal(personaShow.code, 0, personaShow.stderr);
    assert.equal(JSON.parse(personaShow.stdout).name, "rust-developer");

    // 8. `apply --dry-run` plans changes without mutating files; `update`, `info --live`, `global info --live`, `recover`, `global rollback`.
    assert.equal((await runCli(["profile", "install", "rust-backend", "--no-hooks"], { cwd: repo, env })).code, 0);
    fs.unlinkSync(path.join(repo, ".agents/skills/rust-cli-vsa/SKILL.md"));
    const dry = await runCli(["apply", "--dry-run"], { cwd: repo, env });
    assert.equal(dry.code, 0, dry.stderr);
    assert.match(dry.stdout, /Dry run:/);
    assert.equal(fs.existsSync(path.join(repo, ".agents/skills/rust-cli-vsa/SKILL.md")), false);

    assert.equal((await runCli(["update", "--no-hooks"], { cwd: repo, env })).code, 0);
    assert.equal(fs.existsSync(path.join(repo, ".agents/skills/rust-cli-vsa/SKILL.md")), true);

    assert.equal((await runCli(["info", "--live"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["global", "info", "--live"], { cwd: repo, env })).code, 0);

    // `recover` and `global recover` fail cleanly when no pending transaction exists.
    assert.equal((await runCli(["recover"], { cwd: repo, env })).code, 2);
    assert.equal((await runCli(["global", "recover"], { cwd: repo, env })).code, 2);
    // `global rollback` fails cleanly when no previous backup exists.
    assert.equal((await runCli(["global", "rollback"], { cwd: repo, env })).code, 2);
  });
});

test("round-3 regressions: private global skill guard, catalog remove global-*, non-boolean replace, malformed bucket, and global flag conflicts", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    // 1. Private skills cannot be added to global.skills.
    const privateGlobal = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        skills: {
          "priv-only": {
            policy: "private",
            files: { "SKILL.md": "---\nname: priv-only\ndescription: Private\n---\nPrivate\n" },
          },
        },
        global: { skills: ["priv-only"] },
      }),
    });
    assert.equal(privateGlobal.code, 2);
    assert.match(privateGlobal.stderr, /Private skill 'priv-only' cannot be installed in global\.skills/);

    // 2. Non-boolean `replace` field in overlay JSON is rejected strictly.
    const badReplace = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        profiles: {
          "rust-backend": { replace: "true", skills: [] },
        },
      }),
    });
    assert.equal(badReplace.code, 2);
    assert.match(badReplace.stderr, /expected boolean/);

    // 3. `catalog remove global-skill` and `catalog remove global-tool` remove global overlay additions cleanly.
    assert.equal(
      (
        await runCli(["catalog", "create", "--stdin"], {
          cwd: repo,
          env,
          stdin: JSON.stringify({
            schema: 1,
            skills: {
              "g-custom": {
                policy: "auto",
                files: { "SKILL.md": "---\nname: g-custom\ndescription: Global custom\n---\nHi\n" },
              },
            },
            global: {
              skills: ["g-custom"],
              tools: [["fd", "fd"]],
            },
          }),
        })
      ).code,
      0,
    );
    assert.equal((await runCli(["catalog", "remove", "global-skill", "g-custom"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "global-tool", "fd"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "skill", "g-custom"], { cwd: repo, env })).code, 0);
    assert.equal(fs.existsSync(path.join(home, ".agent-env/catalog.json")), false);

    // 4. Malformed overlay bucket (array instead of object) fails cleanly with an actionable error.
    const overlayPath = path.join(home, ".agent-env/catalog.json");
    fs.mkdirSync(path.dirname(overlayPath), { recursive: true });
    fs.writeFileSync(overlayPath, JSON.stringify({ schema: 1, profiles: [] }));
    const badBucket = await runCli(["catalog", "remove", "profile", "foo"], { cwd: repo, env });
    assert.equal(badBucket.code, 2);
    assert.match(badBucket.stderr, /invalid 'profiles' section; expected an object/);
    fs.unlinkSync(overlayPath);

    // 5. Mutually exclusive global flags are rejected with exit code 2.
    for (const argv of [
      ["global", "apply", "--check", "--upgrade-tools"],
      ["global", "apply", "--validate", "--upgrade-tools"],
      ["global", "apply", "--check", "--preview"],
      ["global", "apply", "--validate", "--preview"],
    ]) {
      const res = await runCli(argv, { cwd: repo, env });
      assert.equal(res.code, 2, `Expected exit 2 for ${argv.join(" ")}`);
      assert.match(res.stderr, /cannot be used with/i);
    }
  });
});

test("round-4 regressions: global.tools non-string rejection, empty specialist body via flags, invalid AGENT_ENV_CHANNEL, and non-string stdin name", async () => {
  await withTempWorkspace(async ({ repo, env }) => {
    // 1. Non-string values in global.tools are rejected strictly (no String(null) coercion).
    const badTool = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, global: { tools: [["foo", null]] } }),
    });
    assert.equal(badTool.code, 2);
    assert.match(badTool.stderr, /expected \[binary, formula\] string tuple/i);

    // 2. Specialist can be created via CLI flags without --body (defaults to "") and cleared with --body "".
    const noBody = await runCli(
      ["persona", "create", "lean-specialist", "--description", "Lean role", "--skills", "backend-engineering"],
      { cwd: repo, env },
    );
    assert.equal(noBody.code, 0, noBody.stderr);
    const shown1 = JSON.parse((await runCli(["persona", "show", "lean-specialist", "--json"], { cwd: repo, env })).stdout);
    assert.equal(shown1.body, "");

    assert.equal(
      (await runCli(["persona", "create", "lean-specialist", "--body", "Custom rules."], { cwd: repo, env })).code,
      0,
    );
    assert.equal(
      (await runCli(["persona", "create", "lean-specialist", "--body", ""], { cwd: repo, env })).code,
      0,
    );
    const shown2 = JSON.parse((await runCli(["persona", "show", "lean-specialist", "--json"], { cwd: repo, env })).stdout);
    assert.equal(shown2.body, "");

    // 3. Invalid AGENT_ENV_CHANNEL fails explicitly with exit code 2.
    const badChan = await runCli(["global", "apply", "--no-refresh", "--no-tools"], {
      cwd: repo,
      env: { ...env, AGENT_ENV_CHANNEL: "beta" },
    });
    assert.equal(badChan.code, 2);
    assert.match(badChan.stderr, /Invalid AGENT_ENV_CHANNEL/);

    // 4. Non-string "name" in stdin JSON is rejected even when positional <name> is provided.
    const badName = await runCli(["persona", "create", "alpha", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ name: 123, description: "Bad", skills: ["backend-engineering"] }),
    });
    assert.equal(badName.code, 2);
    assert.match(badName.stderr, /JSON "name" must be a string/);
  });
});

test("round-5 regressions: built-in global private override guard, replaceFields edge cases, empty patch rejection, skill show, and --check --json", async () => {
  await withTempWorkspace(async ({ repo, env }) => {
    // 1. Overriding a built-in global skill (agent-browser) to policy: "private" WITHOUT overlay.global is rejected.
    const privOverride = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        skills: {
          "agent-browser": {
            policy: "private",
            files: { "SKILL.md": "---\nname: agent-browser\ndescription: Override\n---\nPrivate\n" },
          },
        },
      }),
    });
    assert.equal(privOverride.code, 2);
    assert.match(privOverride.stderr, /Private skill 'agent-browser' cannot be installed in global\.skills/);

    // 2. Combining replace: true with replaceFields, omitting a listed replaceFields key, and empty {} patches are rejected.
    const comboReplace = await runCli(["profile", "create", "rust-backend", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ replace: true, replaceFields: ["skills"], skills: [] }),
    });
    assert.equal(comboReplace.code, 2);
    assert.match(comboReplace.stderr, /Cannot combine 'replace: true' with 'replaceFields'/);

    const missingField = await runCli(["profile", "create", "rust-backend", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ replaceFields: ["extends"] }),
    });
    assert.equal(missingField.code, 2);
    assert.match(missingField.stderr, /requires 'extends' to be provided/);

    const emptyPatch = await runCli(["profile", "create", "rust-backend", "--stdin"], {
      cwd: repo,
      env,
      stdin: "{}",
    });
    assert.equal(emptyPatch.code, 2);
    assert.match(emptyPatch.stderr, /has no fields to update/);

    // 3. `skill show <name> [--json]` works symmetrically with profile/persona show.
    const skillShow = await runCli(["skill", "show", "rust-cli-vsa", "--json"], { cwd: repo, env });
    assert.equal(skillShow.code, 0, skillShow.stderr);
    const skillData = JSON.parse(skillShow.stdout);
    assert.equal(skillData.name, "rust-cli-vsa");
    assert.equal(skillData.source, "built-in");
    assert.ok(skillData.files.includes("SKILL.md"));

    // 4. `apply --check --json` returns structured JSON with exit 0 (clean) and exit 1 (drift); `apply --json` alone fails.
    assert.equal((await runCli(["profile", "install", "rust-backend", "--no-hooks"], { cwd: repo, env })).code, 0);
    const checkClean = await runCli(["apply", "--check", "--json"], { cwd: repo, env });
    assert.equal(checkClean.code, 0, checkClean.stderr);
    assert.equal(JSON.parse(checkClean.stdout).clean, true);

    fs.unlinkSync(path.join(repo, ".agents/skills/rust-cli-vsa/SKILL.md"));
    const checkDrift = await runCli(["apply", "--check", "--json"], { cwd: repo, env });
    assert.equal(checkDrift.code, 1);
    const driftData = JSON.parse(checkDrift.stdout);
    assert.equal(driftData.clean, false);
    assert.ok(driftData.drift.some((d: { path: string }) => d.path === ".agents/skills/rust-cli-vsa/SKILL.md"));

    const bareJson = await runCli(["apply", "--json"], { cwd: repo, env });
    assert.equal(bareJson.code, 2);
    assert.match(bareJson.stderr, /--json is only supported with --check or --validate/);

    // 5. `global apply --check --json` works cleanly too (using offline Sources stub).
    const offlineGlobalSources = () => {
      const s = new Sources();
      const origSkill = s.skill.bind(s);
      s.skill = (spec) =>
        spec.git
          ? new Map([
              ["SKILL.md", { data: Buffer.from(`---\nname: ${spec.name}\ndescription: Fixture\n---\nFixture\n`), mode: 0o644 }],
            ])
          : origSkill(spec);
      return s;
    };
    assert.equal(
      (await runCli(["global", "apply", "--no-refresh", "--no-tools"], { cwd: repo, env, createSources: offlineGlobalSources })).code,
      0,
    );
    const gCheck = await runCli(["global", "apply", "--check", "--json"], { cwd: repo, env });
    assert.equal(gCheck.code, 0, gCheck.stderr);
    assert.equal(JSON.parse(gCheck.stdout).clean, true);
  });
});

test("round-6 regressions: strict patch.global keys, empty catalog patch, marker/newline descriptions, --replace validation, and global re-exec rollback", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    // 1. Unknown key in patch.global, empty global {}, and empty {"schema":1} are rejected cleanly.
    const badGlobalKey = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, global: { skill: ["agent-browser"] } }),
    });
    assert.equal(badGlobalKey.code, 2);
    assert.match(badGlobalKey.stderr, /Invalid catalog patch global fields/);

    const emptyGlobal = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, global: {} }),
    });
    assert.equal(emptyGlobal.code, 2);
    assert.match(emptyGlobal.stderr, /global section has no fields/);

    const emptyCatalogPatch = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1 }),
    });
    assert.equal(emptyCatalogPatch.code, 2);
    assert.match(emptyCatalogPatch.stderr, /at least one section/);

    // 2. Formula with `..` traversal is rejected.
    const badFormula = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, global: { tools: [["fd", "tap/../fd"]] } }),
    });
    assert.equal(badFormula.code, 2);
    assert.match(badFormula.stderr, /Invalid formula/);

    // 3. Newlines and AgentEnv markers in descriptions are rejected at catalog creation time.
    const newlineDesc = await runCli(
      ["profile", "create", "bad-desc", "--description", "Line 1\nLine 2", "--extends", "rust-backend"],
      { cwd: repo, env },
    );
    assert.equal(newlineDesc.code, 2);
    assert.match(newlineDesc.stderr, /Newlines are not allowed/);

    const markerDesc = await runCli(
      ["persona", "create", "bad-marker", "--description", "Breaks <!-- agent-env:end -->", "--skills", "backend-engineering"],
      { cwd: repo, env },
    );
    assert.equal(markerDesc.code, 2);
    assert.match(markerDesc.stderr, /Disallowed AgentEnv marker/);

    // 4. `--replace` paired only with non-list flags (`--description` / `--body`) is rejected.
    const replaceDescOnly = await runCli(
      ["profile", "create", "rust-backend", "--description", "Updated", "--replace"],
      { cwd: repo, env },
    );
    assert.equal(replaceDescOnly.code, 2);
    assert.match(replaceDescOnly.stderr, /--replace requires/);

    const replaceBodyOnly = await runCli(
      ["persona", "create", "rust-developer", "--body", "Updated", "--replace"],
      { cwd: repo, env },
    );
    assert.equal(replaceBodyOnly.code, 2);
    assert.match(replaceBodyOnly.stderr, /--replace requires/);

    // 5. Malformed overlay with `null` profile value fails with clean domain error (not raw TypeError).
    const overlayPath = path.join(home, ".agent-env/catalog.json");
    fs.mkdirSync(path.dirname(overlayPath), { recursive: true });
    fs.writeFileSync(overlayPath, JSON.stringify({ schema: 1, profiles: { broken: null } }));
    const nullProfile = await runCli(["catalog", "remove", "profile", "broken"], { cwd: repo, env });
    assert.equal(nullProfile.code, 2);
    assert.match(nullProfile.stderr, /malformed profiles\.broken/);

    // 6. `global apply` refreshes BEFORE loading ~/.agent-env/catalog.json, re-execs refreshed binary,
    //    and rolls back to `.previous` on spawn error or fatal crash signal (SIGSEGV).
    const v1 = Buffer.from('#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.1.0"; else echo "agent-env apply"; fi\n');
    const v2 = Buffer.from('#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.2.0"; else echo "agent-env apply"; fi\n');
    assert.equal(activateCandidate(home, v1, hash(v1)), true);
    assert.equal(activateCandidate(home, v2, hash(v2)), true);

    // Even with a broken overlay on disk, refresh + child re-exec succeeds before loadCatalog() is ever called.
    let childInvocation: { cmd: string; args: string[] } | null = null;
    const reexecOk = await runCli(["global", "apply", "--no-tools"], {
      cwd: repo,
      env,
      refreshInstalled: () => true,
      spawnChild: (cmd, args) => {
        childInvocation = { cmd, args };
        return { pid: 1, output: [], stdout: "", stderr: "", status: 0, signal: null };
      },
    });
    assert.equal(reexecOk.code, 0, reexecOk.stderr);
    assert.deepEqual(childInvocation, {
      cmd: path.join(home, ".local/bin/agent-env"),
      args: ["machine", "apply", "--no-refresh", "--no-tools"],
    });

    // Fatal SIGSEGV during refreshed binary execution rolls back to v1 automatically.
    const crashRollback = await runCli(["global", "apply", "--no-tools"], {
      cwd: repo,
      env,
      refreshInstalled: () => true,
      spawnChild: () => ({ pid: 2, output: [], stdout: "", stderr: "", status: null, signal: "SIGSEGV" }),
    });
    assert.equal(crashRollback.code, 2);
    assert.match(crashRollback.stderr, /terminated by signal SIGSEGV; rolled back to previous verified executable/);
    assert.deepEqual(fs.readFileSync(path.join(home, ".local/bin/agent-env")), v1);

    // Spawn error (e.g. ENOENT/EACCES) also rolls back to v1 and reports explicit rollback outcome.
    assert.equal(activateCandidate(home, v2, hash(v2)), true);
    const spawnRollback = await runCli(["global", "apply", "--no-tools"], {
      cwd: repo,
      env,
      refreshInstalled: () => true,
      spawnChild: () => ({
        pid: 0,
        output: [],
        stdout: "",
        stderr: "",
        status: null,
        signal: null,
        error: new Error("spawn ENOEXEC"),
      }),
    });
    assert.equal(spawnRollback.code, 2);
    assert.match(spawnRollback.stderr, /spawn ENOEXEC\); rolled back to previous verified executable/);
    assert.deepEqual(fs.readFileSync(path.join(home, ".local/bin/agent-env")), v1);
  });
});

test("round-7 regressions: empty catalog sections, no-op stdin replace/replaceFields, global apply --dry-run, and --prompt name validation", async () => {
  await withTempWorkspace(async ({ repo, home, env }) => {
    // 1. Empty skills/specialists/profiles objects in catalog create --stdin are rejected.
    for (const payload of [
      { schema: 1, skills: {} },
      { schema: 1, specialists: {} },
      { schema: 1, profiles: {} },
    ]) {
      const res = await runCli(["catalog", "create", "--stdin"], {
        cwd: repo,
        env,
        stdin: JSON.stringify(payload),
      });
      assert.equal(res.code, 2);
      assert.match(res.stderr, /has no entries to update/);
    }

    // 2. No-op stdin replace: true (without list fields) and empty replaceFields: [] are rejected.
    const noopReplace = await runCli(["profile", "create", "rust-backend", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ replace: true, description: "No list fields" }),
    });
    assert.equal(noopReplace.code, 2);
    assert.match(noopReplace.stderr, /requires at least one list field/);

    const emptyReplaceFields = await runCli(["persona", "create", "rust-developer", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ replaceFields: [], description: "Empty replaceFields" }),
    });
    assert.equal(emptyReplaceFields.code, 2);
    assert.match(emptyReplaceFields.stderr, /non-empty array/);

    // 3. Invalid [name] hint on --prompt is rejected before interpolating into shell snippets.
    const badHint = await runCli(["profile", "create", "bad name; rm -rf", "--prompt"], { cwd: repo, env });
    assert.equal(badHint.code, 2);
    assert.match(badHint.stderr, /Invalid identifier/);

    // 4. `global apply --dry-run --no-tools` previews planned changes without writing files to disk.
    const offlineGlobalSources = () => {
      const s = new Sources();
      const origSkill = s.skill.bind(s);
      s.skill = (spec) =>
        spec.git
          ? new Map([
              ["SKILL.md", { data: Buffer.from(`---\nname: ${spec.name}\ndescription: Fixture\n---\nFixture\n`), mode: 0o644 }],
            ])
          : origSkill(spec);
      return s;
    };
    const dryGlobal = await runCli(["global", "apply", "--dry-run", "--no-tools"], {
      cwd: repo,
      env,
      createSources: offlineGlobalSources,
    });
    assert.equal(dryGlobal.code, 0, dryGlobal.stderr);
    assert.match(dryGlobal.stdout, /Dry run:/);
    assert.equal(fs.existsSync(path.join(home, ".agent-env/global.lock.json")), false);
    assert.equal(fs.existsSync(path.join(home, ".codex/AGENTS.md")), false);

    // 5. Empty global.skills / global.tools arrays and `--no-refresh --preview` are rejected.
    const emptyGlobalSkills = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, global: { skills: [] } }),
    });
    assert.equal(emptyGlobalSkills.code, 2);
    assert.match(emptyGlobalSkills.stderr, /non-empty array/);

    const conflictPreview = await runCli(["global", "apply", "--no-refresh", "--preview"], { cwd: repo, env });
    assert.equal(conflictPreview.code, 2);
    assert.match(conflictPreview.stderr, /cannot be used with/i);

    // 6. `catalog remove --force` breaks multi-entry broken overlay deadlock without hand-editing JSON.
    const overlayPath = path.join(home, ".agent-env/catalog.json");
    fs.mkdirSync(path.dirname(overlayPath), { recursive: true });
    fs.writeFileSync(
      overlayPath,
      JSON.stringify({
        schema: 1,
        specialists: {
          "broken-spec": { description: "Broken", skills: ["retired-skill"], body: "" },
        },
        profiles: {
          "broken-prof": { description: "Broken", skills: ["retired-skill"] },
        },
      }),
    );
    assert.equal((await runCli(["catalog", "remove", "profile", "broken-prof"], { cwd: repo, env })).code, 2);
    assert.equal((await runCli(["catalog", "remove", "profile", "broken-prof", "--force"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "specialist", "broken-spec"], { cwd: repo, env })).code, 0);
    assert.equal(fs.existsSync(overlayPath), false);

    // 7. Versioned (`@`) and `+`-bearing Homebrew formulas (e.g. `postgresql@16`, `gtk+3`) are accepted.
    const versionedFormulas = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        global: {
          tools: [
            ["psql", "postgresql@16"],
            ["gtk-demo", "gtk+3"],
          ],
        },
      }),
    });
    assert.equal(versionedFormulas.code, 0, versionedFormulas.stderr);
    const shownTools = JSON.parse((await runCli(["catalog", "show", "--json"], { cwd: repo, env })).stdout);
    assert.deepEqual(shownTools.global.tools, [
      ["psql", "postgresql@16"],
      ["gtk-demo", "gtk+3"],
    ]);

    // 8. Empty skill patch `{}` must fail and NEVER silently delete an existing custom skill; `{ replace: false }` no-op must fail.
    const seedSkill = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        skills: {
          "keep-skill": {
            policy: "auto",
            files: { "SKILL.md": "---\nname: keep-skill\ndescription: Keep\n---\nBody\n" },
          },
        },
      }),
    });
    assert.equal(seedSkill.code, 0, seedSkill.stderr);
    const emptySkillPatch = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ schema: 1, skills: { "keep-skill": {} } }),
    });
    assert.equal(emptySkillPatch.code, 2);
    assert.match(emptySkillPatch.stderr, /has no fields to update/);
    const afterEmptySkill = JSON.parse((await runCli(["catalog", "show", "--json"], { cwd: repo, env })).stdout);
    assert.ok(afterEmptySkill.skills?.["keep-skill"]);

    const noopReplaceFalse = await runCli(["profile", "create", "rust-backend", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({ replace: false }),
    });
    assert.equal(noopReplaceFalse.code, 2);
    assert.match(noopReplaceFalse.stderr, /has no fields to update/);

    // 9. Catalog plugins attached to profiles (`--plugins`, `profile show`) and `global plugin list|install|remove`.
    const sha = "a".repeat(40);
    const seedPlugin = await runCli(["catalog", "create", "--stdin"], {
      cwd: repo,
      env,
      stdin: JSON.stringify({
        schema: 1,
        plugins: {
          "demo-claude": {
            agent: "claude",
            id: "demo@market",
            repo: "example/market",
            revision: sha,
          },
        },
        profiles: {
          "with-plugin": {
            description: "Profile with plugin",
            extends: ["engineering"],
            plugins: ["demo-claude"],
          },
        },
      }),
    });
    assert.equal(seedPlugin.code, 0, seedPlugin.stderr);
    const shownProfile = await runCli(["profile", "show", "with-plugin", "--json"], { cwd: repo, env });
    assert.equal(shownProfile.code, 0, shownProfile.stderr);
    assert.deepEqual(JSON.parse(shownProfile.stdout).resolvedPlugins, ["demo-claude"]);

    // `profile create --plugins "" --replace` clears plugins so `catalog remove plugin` succeeds.
    assert.equal(
      (await runCli(["profile", "create", "with-plugin", "--plugins", "", "--replace"], { cwd: repo, env })).code,
      0,
    );
    assert.equal((await runCli(["catalog", "remove", "plugin", "demo-claude"], { cwd: repo, env })).code, 0);
    assert.equal((await runCli(["catalog", "remove", "profile", "with-plugin"], { cwd: repo, env })).code, 0);

    const emptyGlobalPlugins = await runCli(["global", "plugin", "list", "--json"], { cwd: repo, env });
    assert.equal(emptyGlobalPlugins.code, 0, emptyGlobalPlugins.stderr);
    assert.deepEqual(JSON.parse(emptyGlobalPlugins.stdout), []);

    // 10. `global skill list|install|remove` persists into ~/.agent-env/catalog.json and reconciles cleanly.
    const globalSkillList = await runCli(["global", "skill", "list", "--json"], { cwd: repo, env });
    assert.equal(globalSkillList.code, 0, globalSkillList.stderr);
    assert.ok(JSON.parse(globalSkillList.stdout).some((s: { name: string }) => s.name === "architecture-rules"));

    const installGlobalSkill = await runCli(
      [
        "global",
        "skill",
        "install",
        "example/skills",
        "--skill",
        "my-global-skill",
        "--source-path",
        "skills/my-global-skill",
        "--revision",
        sha,
        "--no-tools",
      ],
      { cwd: repo, env, createSources: offlineGlobalSources },
    );
    assert.equal(installGlobalSkill.code, 0, installGlobalSkill.stderr);
    assert.ok(fs.existsSync(path.join(home, ".agents/skills/my-global-skill/SKILL.md")));
    assert.equal((await runCli(["global", "apply", "--check"], { cwd: repo, env })).code, 0);
    const savedOverlay = JSON.parse(fs.readFileSync(overlayPath, "utf8"));
    assert.ok(savedOverlay.skills?.["my-global-skill"]);
    assert.ok(savedOverlay.global?.skills?.includes("my-global-skill"));

    const removeGlobalSkill = await runCli(["global", "skill", "remove", "my-global-skill", "--no-tools"], {
      cwd: repo,
      env,
      createSources: offlineGlobalSources,
    });
    assert.equal(removeGlobalSkill.code, 0, removeGlobalSkill.stderr);
    assert.equal(fs.existsSync(path.join(home, ".agents/skills/my-global-skill/SKILL.md")), false);
    assert.equal((await runCli(["global", "apply", "--check"], { cwd: repo, env })).code, 0);

    // 11. `--harnesses claude` restricts both repo and machine outputs to Claude Code, and switching back to `all` restores the rest.
    const claudeRepoInstall = await runCli(["profile", "install", "rust-backend", "--harnesses", "claude"], {
      cwd: repo,
      env,
    });
    assert.equal(claudeRepoInstall.code, 0, claudeRepoInstall.stderr);
    assert.ok(fs.existsSync(path.join(repo, "CLAUDE.md")));
    assert.match(fs.readFileSync(path.join(repo, "CLAUDE.md"), "utf8"), /AgentEnv project routing/);
    assert.equal(fs.existsSync(path.join(repo, "AGENTS.md")), false);
    assert.ok(fs.existsSync(path.join(repo, ".claude/agents/rust-developer.md")));
    assert.equal(fs.existsSync(path.join(repo, ".codex/agents/rust-developer.toml")), false);
    assert.equal(fs.existsSync(path.join(repo, ".agents/agents/rust-developer/agent.md")), false);
    assert.equal((await runCli(["apply", "--check"], { cwd: repo, env })).code, 0);
    assert.deepEqual(JSON.parse((await runCli(["info", "--json"], { cwd: repo, env })).stdout).harnesses, ["claude"]);

    // Switching repo to `--harnesses all` restores AGENTS.md, Codex, and Antigravity cleanly.
    const allRepo = await runCli(["apply", "--harnesses", "all"], { cwd: repo, env });
    assert.equal(allRepo.code, 0, allRepo.stderr);
    assert.ok(fs.existsSync(path.join(repo, "AGENTS.md")));
    assert.ok(fs.existsSync(path.join(repo, ".codex/agents/rust-developer.toml")));
    assert.ok(fs.existsSync(path.join(repo, ".agents/agents/rust-developer/agent.md")));
    assert.equal((await runCli(["apply", "--check"], { cwd: repo, env })).code, 0);

    // Machine `--harnesses claude` writes only ~/.claude/* (removing ~/.codex/AGENTS.md & ~/.gemini/GEMINI.md).
    const claudeMachine = await runCli(["machine", "apply", "--harnesses", "claude", "--no-tools", "--no-refresh"], {
      cwd: repo,
      env,
      createSources: offlineGlobalSources,
    });
    assert.equal(claudeMachine.code, 0, claudeMachine.stderr);
    assert.ok(fs.existsSync(path.join(home, ".claude/CLAUDE.md")));
    assert.ok(fs.existsSync(path.join(home, ".claude/skills/architecture-rules")));
    assert.equal(fs.existsSync(path.join(home, ".codex/AGENTS.md")), false);
    assert.equal(fs.existsSync(path.join(home, ".gemini/GEMINI.md")), false);
    assert.equal(fs.existsSync(path.join(home, ".gemini/config/skills/architecture-rules")), false);
    assert.equal((await runCli(["machine", "apply", "--check"], { cwd: repo, env })).code, 0);
    assert.deepEqual(
      JSON.parse((await runCli(["machine", "info", "--json"], { cwd: repo, env })).stdout).harnesses,
      ["claude"],
    );

    // Invalid harness name fails with exit code 2.
    const badHarness = await runCli(["apply", "--harnesses", "unknown-agent"], { cwd: repo, env });
    assert.equal(badHarness.code, 2);
    assert.match(badHarness.stderr, /Invalid harness/);

    // 12. First-time interactive `machine apply` detects installed harnesses, prompts once, and remembers the choice.
    const freshHome = path.join(path.dirname(home), "fresh-detect-home");
    fs.mkdirSync(path.join(freshHome, ".claude"), { recursive: true });
    const freshBin = path.join(path.dirname(home), "fresh-bin");
    fs.mkdirSync(freshBin, { recursive: true });
    const freshEnv = { HOME: freshHome, PATH: freshBin };
    const prompts: string[] = [];
    const firstApply = await runCli(["machine", "apply", "--no-tools", "--no-refresh"], {
      cwd: repo,
      env: freshEnv,
      isStdinTty: true,
      promptLine: (q) => {
        prompts.push(q);
        return ""; // Press Enter to accept detected default ([claude]).
      },
      createSources: offlineGlobalSources,
    });
    assert.equal(firstApply.code, 0, firstApply.stderr);
    assert.equal(prompts.length, 1);
    assert.match(prompts[0], /\[claude\]/);
    assert.match(firstApply.stdout, /Detected installed harnesses: claude/);
    assert.ok(fs.existsSync(path.join(freshHome, ".claude/CLAUDE.md")));
    assert.equal(fs.existsSync(path.join(freshHome, ".codex/AGENTS.md")), false);
    assert.equal(fs.existsSync(path.join(freshHome, ".gemini/GEMINI.md")), false);

    // Repeat `machine apply` does NOT prompt again once configured.
    const secondApply = await runCli(["machine", "apply", "--no-tools", "--no-refresh"], {
      cwd: repo,
      env: freshEnv,
      isStdinTty: true,
      promptLine: () => {
        throw new Error("Should not prompt on repeat machine apply");
      },
      createSources: offlineGlobalSources,
    });
    assert.equal(secondApply.code, 0, secondApply.stderr);
    assert.deepEqual(
      JSON.parse((await runCli(["machine", "info", "--json"], { cwd: repo, env: freshEnv })).stdout).detectedHarnesses,
      ["claude"],
    );
  });
});
