# AgentEnv Reference

Detailed command reference, runtime catalog overlay format, filesystem layout, release channels, and development workflow. For the quickstart, see [README.md](../README.md).

## Prerequisites & release channels

- **Runtime:** Git, POSIX `sh`, `curl`, and your native coding agents (`claude`, `codex`, `agy`, `cursor`, `copilot`) installed separately. Homebrew is optional (used by `agent-env machine apply` to install missing machine tools `gortex`, `agent-browser`, `sccache`, `mold` on Linux, `rg`, `jq`, `uv`).
- **Channels:** Both `install.sh` and `agent-env machine apply` (alias: `global`) default to **stable** SemVer releases (`vX.Y.Z`) and never silently fall back to prereleases. Opt into preview/prerelease builds (`vX.Y.Z-beta.1` or `preview` branch builds) with `AGENT_ENV_CHANNEL=preview` or `agent-env machine apply --preview`.
- **Rate limits / private forks:** Set `GITHUB_TOKEN` or `GH_TOKEN` if you need authenticated GitHub API requests.
- **macOS signing & provenance:** Release binaries support Apple Developer ID Application signing + notarization and GitHub Build Provenance Attestations; see [docs/releasing.md](releasing.md) for setup and verification.
- **Machine apply options:**
  - `--no-refresh` — skip checking GitHub for a newer binary
  - `--no-tools` — skip Homebrew tool install and Cargo config setup (recommended on Linux without Homebrew; `machine apply --check` honors `--no-tools` automatically)
  - `--upgrade-tools` — upgrade owned Homebrew tools and re-run native setup
  - `agent-env machine rollback` — restore the previous verified executable (`~/.local/bin/agent-env.previous`)

---

## Command reference

Run `agent-env --help` or `agent-env <command> --help` for full options.

| Command | Effect |
| --- | --- |
| `agent-env apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-hooks]` | Reconcile repo using saved recipe (`--harnesses`: `claude`, `codex`, `antigravity`, `cursor`, `copilot`, or `all`; default: the first three; `--check` exits `0/1/2`) |
| `agent-env apply --rebuild-lock [--dry-run]` | After a branch merge, combine both branches' declarations and rebuild the lock from Git ([details](#merging-branches)) |
| `agent-env diff [path...] [--json]` | Compare managed files that you changed with AgentEnv's version |
| `--keep [path...]` / `--overwrite [path...]` on `apply`, `update`, and repo `profile`, `skill` and `plugin` `install`/`remove` and `mcp` `add`/`remove` | Settle files that differ from what AgentEnv would write ([details](#when-a-file-conflicts)) |
| `agent-env update [--dry-run] [--no-hooks]` | Refresh saved repo recipes from the active catalog (built-in + `~/.agent-env/catalog.json`) |
| `agent-env info [--live] [--json]` | Show declared profiles, ownership, drift, and optional live native inventory |
| `agent-env profile list [--json] \| show <name> [--json]` | List profiles or inspect a profile's resolved skills & specialists |
| `agent-env profile create [name] [--prompt \| --stdin \| flags] [--replace]` | Create/enrich a local profile (or print agent-ready interview prompt) |
| `agent-env profile install <name> [--path <dir>] [--harnesses <list>] [--no-hooks]` / `profile remove <name> [--path <dir>] [--no-hooks]` | Persist and immediately reconcile or remove a profile |
| `agent-env persona list [--json] \| show <name> [--json] \| create [name] [--prompt \| --stdin \| flags] [--replace]` | List, inspect, or create/enrich local personas (`alias: specialist`) |
| `agent-env catalog create [--prompt \| --stdin] \| show [--json] \| remove <kind> <name> [--force]` | Manage multi-item local catalog overlays in `~/.agent-env/catalog.json` (`kind`: `profile`, `persona`/`specialist`, `skill`, `plugin`, `machine-skill`/`global-skill`, `machine-plugin`/`global-plugin`, `machine-tool`/`global-tool`) |
| `agent-env skill list [--json] \| show <name> [--json] \| install\|remove ...` | List/inspect catalog skills or manage external Git skills |
| `agent-env plugin install\|remove ...` | Manage repo-scoped Claude plugins or Antigravity packages (shared or `--local`) |
| `agent-env mcp list [--json] \| add <name> (--url <url> \| -- <command>) \| remove <name>` | Manage project MCP servers for every selected agent |
| `agent-env recover` | Recover an interrupted repository file transaction |
| `agent-env machine apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-refresh] [--preview] [--no-tools \| --upgrade-tools]` | Update and reconcile your machine environment (alias: `global`; `--dry-run` previews changes) |
| `agent-env machine info [--live] [--json]` | Inspect machine tools, skill receipts, declared plugins, and optional native inventory |
| `agent-env machine skill list \| install \| remove ...` | Manage machine-level external Git skills in `~/.agent-env/catalog.json` |
| `agent-env machine plugin list \| install \| remove ...` | Manage machine-level (user-scoped) Claude or Antigravity plugins |
| `agent-env machine recover \| rollback` | Recover an interrupted machine transaction or restore the previous verified executable |
| `agent-env version` | Print AgentEnv version and release SHA |

---

## Skills, plugins & runtime catalog overlays

### Ad-hoc external skills & native plugins

```sh
# Public GitHub skill (isolated fetch: GIT_CONFIG_GLOBAL=/dev/null, GIT_TERMINAL_PROMPT=0)
agent-env skill install owner/repo --skill example --source-path skills/example [--revision <40-sha>] [--manual] [--path <dir>] [--local]
agent-env skill remove example [--path <dir>] [--local]

# Claude Code plugin (project or --local scope; pinned same-repo marketplace plugins only)
agent-env plugin install supabase@supabase-agent-skills --source supabase/agent-skills [--local]

# Antigravity workspace package (validated via `agy plugin validate` before activation)
agent-env plugin install example --agent antigravity --source owner/repo --source-path plugins/example [--local]
agent-env plugin remove <id> [--agent claude|antigravity] [--local]
```

Codex project-scoped plugins are rejected rather than silently installed globally; use `agent-env skill install` for portable skills. When `gortex` is on `PATH`, mutating repository commands also request `gortex track <repo>` (pass `--no-hooks` to skip; Gortex failures warn without undoing applied files).

### Project MCP servers

Declare a server once, and AgentEnv writes it in each selected agent's own format:

```sh
agent-env mcp add playwright -- npx -y @playwright/mcp@latest
agent-env mcp add db --env-var DATABASE_URL -- npx -y @example/db-mcp
agent-env mcp add github --url https://api.githubcopilot.com/mcp/ --bearer-env GITHUB_TOKEN
agent-env mcp list
agent-env mcp remove playwright
```

| Agent | File | Reads environment variables |
| --- | --- | --- |
| Claude Code, Copilot CLI | `.mcp.json` | Yes |
| Codex | `.codex/config.toml` (trusted projects only) | Yes |
| Cursor | `.cursor/mcp.json` | Yes |
| Antigravity | `.agents/mcp_config.json` | No |

- **Secrets stay out of Git.** Name the variable (`--env-var`, `--bearer-env`, `--header-env HEADER=VAR`) and each person sets it in their own environment. `--env` and `--header` take fixed, non-secret values. Common secret names and token formats are rejected, but that check cannot recognize every secret, so review what you commit. A server that needs a variable is not written for Antigravity, whose config cannot reference one.
- **Your own entries are kept.** AgentEnv manages only the servers you add with it, and only the settings it writes for them; tool approvals, timeouts and similar settings that you or an agent add to an entry stay. It stops if a different entry with the same name already exists, or if the command, URL, headers or environment of a managed entry was edited by hand. JSON files must not contain comments, and are reformatted when a server is added or removed (integers beyond 64 bits lose precision); TOML formatting and comments are kept, except inside a list or table whose content changes.
- **Cursor before 3.37** can leave variables whose names end in `_TOKEN`, `_KEY` or `_SECRET` unexpanded on macOS and Linux. Update Cursor, or use a variable with another ending.
- **Repository-wide only.** Servers are declared in `.agents/env.json` and written at the repo root. Use each agent's own `mcp add` command for personal servers.
- AgentEnv never starts a server. Your agent asks for approval, or for the project to be trusted, as usual. Copilot's cloud agent on github.com takes its MCP servers from the repository settings instead.

### Cursor and Copilot

Both are opt-in: repositories and machines set up without `--harnesses` keep configuring Claude Code, Codex and Antigravity only. The first interactive `machine apply` asks, and preselects the agents it finds. `--harnesses all` selects all five. Older AgentEnv versions refuse a repository that uses these agents or MCP servers, so upgrade everyone first.

- **Cursor** gets `.cursor/agents/` personas and reads `AGENTS.md` and `.agents/skills/` directly. `machine apply` gives it the shared skills in `~/.agents/skills/` but no global instructions, because Cursor keeps those in its settings.
- **Copilot** gets `.github/agents/*.agent.md` personas and reads `AGENTS.md` and `.agents/skills/` directly. `machine apply` adds a marked block to `~/.copilot/copilot-instructions.md`.
- Neither supports repo-scoped plugins through AgentEnv.

### Runtime `~/.agent-env/catalog.json` overlay

```sh
# Pipe a multi-item bundle atomically into ~/.agent-env/catalog.json:
agent-env catalog create --stdin <<'EOF'
{
  "schema": 1,
  "skills": {
    "billing-rules": {
      "policy": "auto",
      "files": {
        "SKILL.md": "---\nname: billing-rules\ndescription: Billing domain rules\n---\nAlways use integer cents.\n"
      }
    }
  },
  "specialists": {
    "billing-reviewer": {
      "description": "Reviews billing and ledger invariants",
      "skills": ["billing-rules"],
      "body": "Verify idempotency keys and ledger balance invariants."
    }
  },
  "profiles": {
    "my-saas": {
      "description": "Custom SaaS stack",
      "extends": ["rust-backend"],
      "skills": ["billing-rules"],
      "agents": ["billing-reviewer"]
    },
    "rust-backend": {
      "skills": ["billing-rules"],
      "agents": ["billing-reviewer"]
    }
  }
}
EOF

# Direct one-liner for a profile using existing skills/personas:
agent-env profile create my-api --description "API stack" --extends rust-backend --skills billing-rules --agents billing-reviewer

# Inspect or remove local overlay entries:
agent-env persona list                    # Alias: `agent-env specialist list`
agent-env catalog show [--json]
agent-env catalog remove <profile|persona|specialist|skill|plugin|machine-skill|machine-plugin|machine-tool> <name> [--force]
```

- `persona` and `specialist` are CLI aliases (the JSON overlay bucket is `"specialists"`).
- A persona can set `model`, `tools` and `disallowedTools` per agent; see [Persona model and tools](#persona-model-and-tools).
- Optional `"plugins": { "<key>": { "agent": "claude"|"antigravity", "id": "...", "repo": "...", "revision": "<40-sha>" } }` can be attached to any profile (`profiles.<name>.plugins`) or machine-wide (`global.plugins`).
- Optional `"global": { "skills": [...], "plugins": [...], "tools": [["bin", "formula"]] }` extends machine-wide setup (`global.skills` cannot use `policy: "private"`).
- `agent-env profile list` marks new profiles `(custom)` and enriched built-ins `(extended)`.
- To bake defaults into the distributed binary itself, edit [`catalog/agent-env.yml`](../catalog/agent-env.yml) (and built-in skill files under `catalog/skills/<name>/SKILL.md`), cut a SemVer release via **Actions → Cut Release** (or run `node --experimental-strip-types scripts/bump-version.ts patch` and push `vX.Y.Z`; see [docs/releasing.md](releasing.md)), and run `agent-env machine apply`.

### Persona model and tools

By default a persona uses the session's model and tools. To change that, set values per agent, using that agent's own names:

```sh
agent-env persona create billing-reviewer \
  --model claude=sonnet --model codex=<model-id> --model antigravity=pro \
  --disallowed-tools claude=Edit,Write
agent-env persona create billing-reviewer --model claude=     # Clear one value
```

The same settings in JSON (`persona create --stdin`, `catalog create --stdin`), where `null` clears a value:

```json
{
  "model": { "claude": "sonnet", "codex": "<model-id>", "antigravity": "pro" },
  "tools": { "antigravity": ["read_file", "run_command"] },
  "disallowedTools": { "claude": ["Edit", "Write"] }
}
```

| Setting | Claude Code | Codex | Antigravity | Cursor | Copilot |
|---|---|---|---|---|---|
| `model` | Alias, full model ID or `inherit` | Model ID | `inherit`, `flash` or `pro` | Model ID or `inherit`; options such as `[effort=high]` | Model ID or display name |
| `tools` (permitted tools) | Only these; accepts `Bash(git log *)` and `mcp__server__*` | Not supported | Exact names; see below | Not supported | Aliases such as `read`, `edit`, `execute` or `search`, and `server/*` or `server/tool` |
| `disallowedTools` (all but these) | Yes: bare tool names, `mcp__server` or `mcp__*`; no parentheses | Not supported | Not supported | Not supported | Not supported |

- Unsupported combinations are rejected instead of being ignored. AgentEnv checks the format, not whether a model or tool exists: a wrong Antigravity tool name can hang the subagent.
- Antigravity receives `tools` as its permitted-tools list. AgentEnv has not verified that this removes Antigravity's default tools, so do not rely on it as a restriction.
- AgentEnv has not verified that the part in parentheses, as in `Bash(git log *)`, limits a Claude subagent. Use Claude's `permissions` rules for that.
- A new value replaces the old one for that agent and leaves other agents alone. This also works on built-in personas.
- Withholding `Edit` and `Write` guides a persona but is not a sandbox: it can still change files through `Bash`.
- The built-in `architecture-reviewer` and `api-security-reviewer` withhold `Edit`, `Write` and `NotebookEdit` in Claude Code. No built-in persona sets a model.
- Existing repositories pick up changed settings on `agent-env update`.
- Upgrade AgentEnv for everyone who works in a repository before using these settings. Older versions do not know them: `apply` drops them from the lock and the agent files, and a personal catalog that contains them is rejected. Before rolling back AgentEnv, delete the `model`, `tools` and `disallowedTools` keys from the personas in `~/.agent-env/catalog.json`.

---

## What gets written where

```text
repo/
  AGENTS.md                  # Marked routing block (preserves your existing text)
  CLAUDE.md                  # @AGENTS.md adapter
  .agents/
    env.json                 # Commit: shared declarations
    env.lock.json            # Commit: resolved recipe + integrity digest
    env.local.json           # Ignored: personal declarations (--local)
    .local/                  # Ignored: personal skill/plugin payloads
    .state/                  # Ignored: locks, native receipts, recovery journals
    skills/ library/ agents/ plugins/
  .claude/agents/ .claude/skills/
  .codex/agents/
  .cursor/agents/ .github/agents/          # When Cursor or Copilot is selected
  .mcp.json .codex/config.toml .cursor/mcp.json .agents/mcp_config.json
                             # Only the MCP servers you add
```

- **Shared files** are committed; **local files** (`--local`) live under `.agents/.local/` with git-ignored `agent-env-local-*` aliases in `.git/info/exclude`.
- **Safe by default:** Existing unmanaged files and externally modified managed files are never overwritten unless you ask for it with `--overwrite`. Missing declarations with existing locks fail safely instead of pruning.
- **Global files** live under `~/.agent-env/` (`catalog.json`, `global.lock.json`, `library/`, `.state/`), `~/.local/bin/agent-env` (plus `~/.local/bin/agent-env.previous` backup), `~/.agents/skills/` (linked into `~/.claude/skills/`, `~/.gemini/config/skills/`, and `~/.gemini/antigravity-cli/skills/`), `~/.cargo/config.toml` (when tools are enabled), and marked blocks in `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md`, and `~/.copilot/copilot-instructions.md`.

---

## When a file conflicts

AgentEnv stops, changes nothing, and lists every file that differs from what it would write:

| Listed as | Meaning |
| --- | --- |
| `edited` | You changed a file that AgentEnv wrote |
| `existing` | A file or folder was already there, such as your own skill with the same name |
| `extra` | A file inside a managed skill that AgentEnv does not write |

Look at the differences, then run the same command again with your choice:

```sh
agent-env diff                                              # Lines with - are AgentEnv's, lines with + are yours
agent-env apply --keep .agents/skills/ui/SKILL.md           # Keep yours
agent-env apply --overwrite                                 # Take AgentEnv's version of everything else
agent-env profile install react --keep .agents/skills/ui    # Install a profile around a skill you already have
```

- Without paths, a flag covers every conflicting file. With paths (files or folders, relative to the repository root), it covers only those, and a longer path wins over a shorter one.
- **Kept files are yours.** The lock records the choice, so teammates and `apply --check` accept the file, and `update` leaves it alone. `agent-env info` lists kept files, and `agent-env diff` shows how they differ from the current version. To hand one back, name it in `--overwrite`; a bare `--overwrite` skips files you kept earlier. If a new version has a folder where you kept a file or link, that folder's files are left out until you hand the file back. If you remove the profile, a kept file stays on disk.
- **Overwritten files are saved first** under `.agents/.state/replaced/`, which Git ignores.
- Files inside a plugin package are validated as a whole, so they can only be overwritten.
- For an MCP server, the message says how to settle that one entry. These flags do not apply to it.
- These flags work on repository files. For a changed file in your home directory, `agent-env machine apply` stops and says how to get past it.
- A lock with kept files needs an AgentEnv version that has these flags; older versions report `Invalid receipt`.

## Merging branches

When two branches both change profiles or skills, Git reports conflicts in `.agents/env.json`, `.agents/env.lock.json` and `AGENTS.md`. The lock is sealed with a checksum, so do not merge it by hand. Instead run:

```sh
agent-env apply --rebuild-lock
git add -A && git commit
```

This combines the declarations of both branches, keeps the versions that they had pinned (including an `update` made on only one of them), and writes the lock and generated files again. It works during a merge, rebase, cherry-pick or squash merge, after a bad merge commit, and on a lock that was damaged some other way. If you committed `env.json` with conflict markers in it, resolve those by hand first. Once a squash merge is committed, Git no longer knows the other side, so the command lists the files whose record is lost.

- It stops when both branches changed the same declared skill or plugin, when the conflict is in your own text or in a file you edited, or when the other branch's lock is damaged. The message says what to do.
- MCP servers from both branches are combined as well, also in the agents' config files. Your own settings in those files are never dropped: if they conflict, resolve that conflict first.
- If both branches ran `update` and got different versions, it uses the current branch's and lists them. Run `agent-env update` afterwards for the latest.
- If you resolved `env.json` by hand to something that neither branch nor their combination declares, those folders are resolved from your active catalog.
- Generated files that Git had combined are replaced without asking (even with a bare `--keep`) when both branches held exactly what AgentEnv wrote and the file is still exactly what Git made of them. If you changed it afterwards, staged or not, it is listed as `edited`. After `git merge --squash` or `git stash pop`, files that Git combined without a conflict are also listed as `edited`, because Git does not say where they came from; `--overwrite` is right if you did not change them. Copies go to `.agents/.state/replaced/`.

## Shell completion

Enable zero-network dynamic `<TAB>` completion for subcommands, profiles, personas, and skills:

```sh
# Bash (~/.bashrc)
source <(COMPLETE=bash agent-env)

# Zsh (~/.zshrc)
source <(COMPLETE=zsh agent-env)

# Fish (~/.config/fish/config.fish)
COMPLETE=fish agent-env | source
```

You can also print the snippet via `agent-env completion <bash|zsh|fish>`.

## Development & verification

One Rust codebase (`src/` using `rust-cli-vsa` vertical slices) and one embedded catalog (`catalog/agent-env.yml`), compiled into a single stripped standalone binary (~4 MiB, no Bun/Node/Python required at runtime).

```sh
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked -- --test-threads=1                              # Isolated unit, CLI, and hardening regression suite
cargo test --locked --test source_smoke -- --ignored --nocapture     # Verifies all pinned GitHub sources (network required)
cargo build --release --locked                                       # Builds standalone binary into target/release/agent-env
node --experimental-strip-types scripts/installer-smoke.ts target/release/agent-env
node --experimental-strip-types scripts/benchmark.ts
node --experimental-strip-types scripts/test-lima-vm.ts              # Disposable Ubuntu Lima VM Linux E2E (requires limactl)
```

`catalog/agent-env.yml` and `catalog/skills/*/SKILL.md` are parsed at compile time in `build.rs` and embedded directly into the standalone binary (`serde_yaml` is a build-time dependency only).
