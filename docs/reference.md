# AgentHub Reference

Detailed command reference, runtime catalog overlay format, filesystem layout, release channels, and development workflow. For the quickstart, see [README.md](../README.md).

## Prerequisites & release channels

- **Runtime:** Git, POSIX `sh`, `curl`, and your native coding agents (`claude`, `codex`, `agy`) installed separately. Homebrew is optional (used by `agent-hub machine apply` to install missing machine tools `gortex`, `agent-browser`, `sccache`, `rg`, `jq`, `uv`).
- **Channels:** Both `install.sh` and `agent-hub machine apply` (alias: `global`) default to **stable** releases from `main` and never silently fall back to prereleases. Opt into preview builds with `AGENTHUB_CHANNEL=preview` or `agent-hub machine apply --preview`.
- **Rate limits / private forks:** Set `GITHUB_TOKEN` or `GH_TOKEN` if you need authenticated GitHub API requests.
- **macOS note:** Release binaries are currently unsigned until Apple signing secrets are added to the repository.
- **Machine apply options:**
  - `--no-refresh` — skip checking GitHub for a newer binary
  - `--no-tools` — skip Homebrew tool install and Cargo config setup (recommended on Linux without Homebrew; `machine apply --check` honors `--no-tools` automatically)
  - `--upgrade-tools` — upgrade owned Homebrew tools and re-run native setup
  - `agent-hub machine rollback` — restore the previous verified executable (`~/.local/bin/agent-hub.previous`)

---

## Command reference

Run `agent-hub --help` or `agent-hub <command> --help` for full options.

| Command | Effect |
| --- | --- |
| `agent-hub apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-hooks]` | Reconcile repo using saved recipe (`--harnesses`: `claude`, `codex`, `antigravity`, or `all`; `--check` exits `0/1/2`) |
| `agent-hub update [--dry-run] [--no-hooks]` | Refresh saved repo recipes from the active catalog (built-in + `~/.agenthub/catalog.json`) |
| `agent-hub info [--live] [--json]` | Show declared profiles, ownership, drift, and optional live native inventory |
| `agent-hub profile list [--json] \| show <name> [--json]` | List profiles or inspect a profile's resolved skills & specialists |
| `agent-hub profile create [name] [--prompt \| --stdin \| flags] [--replace]` | Create/enrich a local profile (or print agent-ready interview prompt) |
| `agent-hub profile install <name> [--path <dir>] [--harnesses <list>] [--no-hooks]` / `profile remove <name> [--path <dir>] [--no-hooks]` | Persist and immediately reconcile or remove a profile |
| `agent-hub persona list [--json] \| show <name> [--json] \| create [name] [--prompt \| --stdin \| flags] [--replace]` | List, inspect, or create/enrich local personas (`alias: specialist`) |
| `agent-hub catalog create [--prompt \| --stdin] \| show [--json] \| remove <kind> <name> [--force]` | Manage multi-item local catalog overlays in `~/.agenthub/catalog.json` (`kind`: `profile`, `persona`/`specialist`, `skill`, `plugin`, `machine-skill`/`global-skill`, `machine-plugin`/`global-plugin`, `machine-tool`/`global-tool`) |
| `agent-hub skill list [--json] \| show <name> [--json] \| install\|remove ...` | List/inspect catalog skills or manage external Git skills |
| `agent-hub plugin install\|remove ...` | Manage repo-scoped Claude plugins or Antigravity packages (shared or `--local`) |
| `agent-hub recover` | Recover an interrupted repository file transaction |
| `agent-hub machine apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-refresh] [--preview] [--no-tools \| --upgrade-tools]` | Update and reconcile your machine environment (alias: `global`; `--dry-run` previews changes) |
| `agent-hub machine info [--live] [--json]` | Inspect machine tools, skill receipts, declared plugins, and optional native inventory |
| `agent-hub machine skill list \| install \| remove ...` | Manage machine-level external Git skills in `~/.agenthub/catalog.json` |
| `agent-hub machine plugin list \| install \| remove ...` | Manage machine-level (user-scoped) Claude or Antigravity plugins |
| `agent-hub machine recover \| rollback` | Recover an interrupted machine transaction or restore the previous verified executable |
| `agent-hub version` | Print AgentHub version and release SHA |

---

## Skills, plugins & runtime catalog overlays

### Ad-hoc external skills & native plugins

```sh
# Public GitHub skill (isolated fetch: GIT_CONFIG_GLOBAL=/dev/null, GIT_TERMINAL_PROMPT=0)
agent-hub skill install owner/repo --skill example --source-path skills/example [--revision <40-sha>] [--manual] [--path <dir>] [--local]
agent-hub skill remove example [--path <dir>] [--local]

# Claude Code plugin (project or --local scope; pinned same-repo marketplace plugins only)
agent-hub plugin install supabase@supabase-agent-skills --source supabase/agent-skills [--local]

# Antigravity workspace package (validated via `agy plugin validate` before activation)
agent-hub plugin install example --agent antigravity --source owner/repo --source-path plugins/example [--local]
agent-hub plugin remove <id> [--agent claude|antigravity] [--local]
```

Codex project-scoped plugins are rejected rather than silently installed globally; use `agent-hub skill install` for portable skills. When `gortex` is on `PATH`, mutating repository commands also request `gortex track <repo>` (pass `--no-hooks` to skip; Gortex failures warn without undoing applied files).

### Runtime `~/.agenthub/catalog.json` overlay

```sh
# Pipe a multi-item bundle atomically into ~/.agenthub/catalog.json:
agent-hub catalog create --stdin <<'EOF'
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
agent-hub profile create my-api --description "API stack" --extends rust-backend --skills billing-rules --agents billing-reviewer

# Inspect or remove local overlay entries:
agent-hub persona list                    # Alias: `agent-hub specialist list`
agent-hub catalog show [--json]
agent-hub catalog remove <profile|persona|specialist|skill|plugin|machine-skill|machine-plugin|machine-tool> <name> [--force]
```

- `persona` and `specialist` are CLI aliases (the JSON overlay bucket is `"specialists"`).
- Optional `"plugins": { "<key>": { "agent": "claude"|"antigravity", "id": "...", "repo": "...", "revision": "<40-sha>" } }` can be attached to any profile (`profiles.<name>.plugins`) or machine-wide (`global.plugins`).
- Optional `"global": { "skills": [...], "plugins": [...], "tools": [["bin", "formula"]] }` extends machine-wide setup (`global.skills` cannot use `policy: "private"`).
- `agent-hub profile list` marks new profiles `(custom)` and enriched built-ins `(extended)`.
- To bake defaults into the distributed binary itself, edit [`catalog/agenthub.yml`](../catalog/agenthub.yml) (and built-in skill files under `catalog/skills/<name>/SKILL.md`), push to `main` (stable) or `preview` (prerelease), and run `agent-hub machine apply` (with `--preview` for preview builds).

---

## What gets written where

```text
repo/
  AGENTS.md                  # Marked routing block (preserves your existing text)
  CLAUDE.md                  # @AGENTS.md adapter
  .agents/
    hub.json                 # Commit: shared declarations
    hub.lock.json            # Commit: resolved recipe + integrity digest
    hub.local.json           # Ignored: personal declarations (--local)
    .local/                  # Ignored: personal skill/plugin payloads
    .state/                  # Ignored: locks, native receipts, recovery journals
    skills/ library/ agents/ plugins/
  .claude/agents/ .claude/skills/
  .codex/agents/
```

- **Shared files** are committed; **local files** (`--local`) live under `.agents/.local/` with git-ignored `agenthub-local-*` aliases in `.git/info/exclude`.
- **Safe by default:** Existing unmanaged files and externally modified managed files are never overwritten. Missing declarations with existing locks fail safely instead of pruning.
- **Global files** live under `~/.agenthub/` (`catalog.json`, `global.lock.json`, `library/`, `.state/`), `~/.local/bin/agent-hub` (plus `~/.local/bin/agent-hub.previous` backup), `~/.agents/skills/` (linked into `~/.claude/skills/`, `~/.gemini/config/skills/`, and `~/.gemini/antigravity-cli/skills/`), `~/.cargo/config.toml` (when tools are enabled), and marked blocks in `~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, and `~/.gemini/GEMINI.md`.

---

## Development & verification

One Bun/TypeScript codebase (`src/agenthub/`) and one embedded catalog (`catalog/agenthub.yml`), compiled into a single standalone binary (~83 MB, no Bun/Node/Python required at runtime).

```sh
npm ci --ignore-scripts
npm run typecheck
npm test                           # Isolated regression tests on Node
npm run test:bun                   # Same full test suite on pinned Bun 1.4.4 (real Bun.TOML.parse)
npm run test:sources               # Verifies all pinned GitHub sources (network required)
npm run test:vm                    # End-to-end Linux test in a disposable Ubuntu Lima VM (requires `limactl` + Bun 1.4.4; auto-cleaned)
bun run src/agenthub/cli.ts --help
bun run scripts/build-agenthub.ts  # Builds standalone binary into dist/ (requires Bun 1.4.4)
```

Commander (`15.1.0`) is pinned for CLI routing/usage and bundled into the standalone executable; `yaml`, TypeScript, and `@types/node` are development/build-time dependencies only (`catalog/agenthub.yml` is compiled directly into the standalone binary).
