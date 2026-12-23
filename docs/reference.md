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
  - `agent-env machine rollback` — restore the previous verified executable (`~/.local/bin/agent-env.previous`); see [the limits for v0.2.0](#installing-and-updating-skills)

---

## Command reference

Run `agent-env --help` or `agent-env <command> --help` for full options.

| Command | Effect |
| --- | --- |
| `agent-env apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-hooks]` | Reconcile repo using saved recipe (`--harnesses`: `claude`, `codex`, `antigravity`, `cursor`, `copilot`, or `all`; default: the first three; `--check` exits `0/1/2`) |
| `agent-env apply --rebuild-lock [--dry-run]` | After a branch merge, combine both branches' declarations and rebuild the lock from Git ([details](#merging-branches)) |
| `agent-env diff [path...] [--json]` | Compare managed files that you changed with AgentEnv's version |
| `--keep [path...]` / `--overwrite [path...]` on `apply`, `update`, and repo `profile`, `skill` and `plugin` `install`/`remove`, `skill update`, `mcp` `add`/`remove` and `catalog` `use`/`update`/`unuse` | Settle files that differ from what AgentEnv would write ([details](#when-a-file-conflicts)) |
| `agent-env update [--dry-run] [--no-hooks]` | Refresh saved repo recipes from the active catalog (built-in + the repo's shared catalog, or `~/.agent-env/catalog.json` when it has none) |
| `agent-env info [--live] [--json]` | Show declared profiles, ownership, drift, and optional live native inventory |
| `agent-env profile list [--json] \| show <name> [--json]` | List profiles or inspect a profile's resolved skills & specialists |
| `agent-env profile create [name] [--prompt \| --stdin \| flags] [--replace]` | Create/enrich a local profile (or print agent-ready interview prompt) |
| `agent-env profile install <name> [--path <dir>] [--harnesses <list>] [--no-hooks]` / `profile remove <name> [--path <dir>] [--no-hooks]` | Persist and immediately reconcile or remove a profile |
| `agent-env persona list [--json] \| show <name> [--json] \| create [name] [--prompt \| --stdin \| flags] [--replace]` | List, inspect, or create/enrich local personas (`alias: specialist`) |
| `agent-env catalog create [--prompt \| --stdin] \| show [--json] \| remove <kind> <name> [--force]` | Manage multi-item local catalog overlays in `~/.agent-env/catalog.json` (`kind`: `profile`, `persona`/`specialist`, `skill`, `plugin`, `machine-skill`/`global-skill`, `machine-plugin`/`global-plugin`, `machine-tool`/`global-tool`) |
| `agent-env catalog use <owner/repo\|url> [--source-path <dir>] [--ref <branch\|tag> \| --revision <sha>] [--dry-run]` / `catalog update` / `catalog unuse` / `catalog show --shared` | Pin, move, drop or print this repository's [shared catalog](#shared-team-catalogs) |
| `agent-env skill list [--json] \| show <name> [--json]` | List or inspect catalog skills |
| `agent-env skill install <name\|owner/repo\|url> [--skill <name>] [--ref <branch\|tag>] [--list]` / `skill remove <name>` | Install one skill from the catalog or any Git repository, or remove it |
| `agent-env skill outdated [names] [--check] [--json]` / `skill update [names] [--dry-run]` | Show or apply newer versions of installed skills (`--check` exits `0/1/2`) |
| `agent-env plugin install\|remove ...` | Manage repo-scoped Claude plugins or Antigravity packages (shared or `--local`) |
| `agent-env mcp list [--json] \| add <name> (--url <url> \| -- <command>) \| remove <name>` | Manage project MCP servers for every selected agent |
| `agent-env recover` | Recover an interrupted repository file transaction |
| `agent-env machine apply [--check \| --validate \| --dry-run] [--json] [--harnesses <list>] [--no-refresh] [--preview] [--no-tools \| --upgrade-tools]` | Update and reconcile your machine environment (alias: `global`; `--dry-run` previews changes) |
| `agent-env machine info [--live] [--json]` | Inspect machine tools, skill receipts, declared plugins, and optional native inventory |
| `agent-env machine skill list \| install \| outdated \| update \| remove ...` | Manage machine-level skills in `~/.agent-env/catalog.json` |
| `agent-env machine plugin list \| install \| remove ...` | Manage machine-level (user-scoped) Claude or Antigravity plugins |
| `agent-env machine recover \| rollback` | Recover an interrupted machine transaction or restore the previous verified executable |
| `agent-env version` | Print AgentEnv version and release SHA |

---

## Skills, plugins & runtime catalog overlays

### Installing and updating skills

```sh
agent-env skill install svelte-5                             # From the catalog, by name
agent-env skill install owner/repo --list                    # What does this repository offer?
agent-env skill install owner/repo --skill example           # Found by name; no path needed
agent-env skill install https://github.com/owner/repo/tree/main/skills/example
agent-env skill install https://gitlab.com/group/repo.git --skill example --ref v2
agent-env skill install git@git.example.com:team/skills.git --skill example

agent-env skill outdated                                     # What has a newer version?
agent-env skill update [example] [--dry-run]                 # Move all of them, or one
agent-env skill update example --ref v3                      # Follow another branch or tag
agent-env skill remove example
```

All of these take `--path <dir>` for a component and `--local` for personal, git-ignored skills. `install` also takes `--manual`, `--source-path <dir>` when a name exists in several folders, and `--revision <sha>` for an exact commit.

- **What is saved.** `.agents/env.json` records the repository, folder and exact commit. It also records `ref`, the branch or tag to follow. Without `ref`, updates follow the default branch. A skill installed with `--revision` and no `--ref` is pinned: `update` leaves it alone until you pass `--ref` or `--revision` for it. Skills declared by an older version have no `ref`, so they follow the default branch.
- **What counts as an update.** Only a change to the skill's own files. Other commits in the same repository are ignored. If the folder moved, the skill is found again by name.
- **What else changes.** Nothing. Installing, updating or removing one skill leaves every other locked skill as it is. `agent-env update` is the command that refreshes profile skills from the catalog.
- **Catalog skills** are declared by name and locked like profile skills. `skill update` takes the version in your active catalog.
- **Skills that a profile also provides.** One declared from the catalog overrides the profile's loading policy (`--manual`), and `skill update` refreshes it on its own. One declared from Git must be at the profile's commit, so `skill update` skips it. If the profile later moves to another commit, `agent-env update` stops and asks you to remove the declaration.

**Working with v0.2.0 and older.** Upgrade everyone who uses a repository, and its CI, before you use the features below in it.

- Older versions stop with an error on a skill declared by catalog name, on a source outside GitHub, and on a skill at the root of its repository.
- They ignore `ref`, which is saved by `--ref`, `--revision` and web-page URLs. `apply --check` then reports drift, and any command that edits `.agents/env.json` drops the `ref`, so a pinned skill starts to follow the default branch.
- Before `agent-env machine rollback` to v0.2.0, remove machine skills and plugins that come from outside GitHub, and machine skills at the root of a repository. The older version cannot start with them or remove them.

### Private and non-GitHub repositories

`owner/repo` means GitHub. Any other host works with a full `https://`, `ssh://` or `user@host:path` address, for skills and for plugins. `http://`, `file://` and addresses that contain a password are rejected.

Each request first runs without credentials. If that fails, agent-env tries again with your own access settings, and then with `GH_TOKEN` or `GITHUB_TOKEN` for github.com only:

- **HTTPS** uses your Git credential helper. For GitHub, run `gh auth setup-git`.
- **SSH** uses your agent and `~/.ssh/config`. The host must already be in `known_hosts`, because agent-env does not prompt. A custom `core.sshCommand` that is not OpenSSH must be non-interactive by itself.
- **Settings used** are `credential.*`, `url.*.insteadOf`, `core.sshCommand`, and the proxy and CA certificate settings under `http.*`. `extraHeader`, `sslCert` and `sslKey` are used only when set for one address (`http.https://git.example.com/.sslCert`), so that they never go to other hosts. Hooks, aliases and everything else stay off.

In CI, set `GITHUB_TOKEN`, or configure a credential helper or SSH key as you would for `git clone`. The login that `actions/checkout` leaves in the repository is not used.

**Untrusted repositories.** `apply` contacts every host named in `.agents/env.json`, and offers it whatever your Git setup would offer that host. A credential helper that answers for any host will give its password to a host that a pull request adds. Use helpers scoped to one host (`credential.https://git.example.com.helper`), and do not run `apply` with credentials on pull requests you have not reviewed. `apply --check` never contacts a source.

### Personal skills with the same name

Claude Code runs a personal skill from `~/.claude/skills/` instead of a repository skill with the same name. To keep the locked version in charge:

- `machine apply` writes `architecture-rules` and `engineering-protocol`, which every profile also installs, to `~/.agent-env/library/skills/`. Your global instructions point there for repositories that have no version of their own. Cursor has no global instructions to point there, so on a machine with both Claude Code and Cursor, Cursor only sees the repository's version. To have one listed as a personal skill anyway, run `agent-env machine skill install <name>`. On a machine set up without Claude Code, both are ordinary skills in `~/.agents/skills/`.
- For any other clash with different content, repository commands, including `apply --check`, print a warning unless you pass `-q`. `info --json` and `apply --check --json` list the skills under `shadowedSkills`.

### Native plugins

```sh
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

- **Cursor** gets `.cursor/agents/` personas and reads `AGENTS.md` and `.agents/skills/` directly. `machine apply` gives it the shared skills in `~/.agents/skills/` but no global instructions, because Cursor keeps those in its settings. Two skills are left out when Claude Code is set up too: see [Personal skills with the same name](#personal-skills-with-the-same-name).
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

### Shared team catalogs

Profiles in `~/.agent-env/catalog.json` exist only on your machine. A teammate can apply a repository that uses them, but `update` fails for them, or puts the built-in version back if you had changed one. To share them, put the catalog in a Git repository and pin it:

```sh
agent-env catalog show --json > catalog.json     # Start from your own; commit and push it
agent-env catalog use acme/agent-catalog         # In each project; then commit .agents/
agent-env catalog update                         # Later: move to the newest version
```

`use` accepts the same sources as `skill install`, private ones included. `--source-path tools/agents` selects a folder, so a catalog can also live inside a larger repository, or in the project itself once it is pushed. `--ref` follows a branch or tag, and `--revision` stays on one commit.

The file has the same format as `~/.agent-env/catalog.json`, with one addition: a skill can be a folder next to `catalog.json` instead of text inside it.

```json
{
  "schema": 1,
  "skills": { "billing-rules": { "policy": "auto", "path": "skills/billing-rules" } },
  "profiles": {
    "my-saas": { "description": "Our stack", "extends": ["rust-backend"], "skills": ["billing-rules"] }
  }
}
```

- **What is saved.** The pin is in `.agents/env.json`, and the catalog itself in `.agents/catalog.json`. Changes show up in pull requests, and listing, installing and updating need no access to the catalog's repository. Skills that come from Git, including those in folders, still do when they are first installed.
- **What changes when.** `agent-env update` keeps the pin. `catalog use` and `catalog update` also refresh every installed profile, and stop without changing anything if the new version lacks one of them.
- **Your personal catalog** is not used for shared declarations in such a repository, so nobody can commit something that teammates cannot reproduce. It still works for `--local` skills, which `skill list` marks as `personal (--local)`.
- **Machine setup is out of reach.** A `global` section in a shared catalog is ignored.
- **Do not edit `.agents/catalog.json`.** An edited copy is never used, and commands stop rather than overwrite it. To recover, run `agent-env apply --overwrite .agents/catalog.json`, or delete it and run `agent-env apply`. It cannot be kept with `--keep`. To change the catalog, change its source, then run `catalog update`.
- **Dropping it.** `catalog unuse` keeps installed profiles as they are locked, but they can no longer be updated.

### Monorepos

`--path` installs a profile or skill for one component. Its instructions go to that component, and its skills to `.agents/skills/` (and `.claude/skills/`) at the repository root. Claude Code, Codex and the Antigravity CLI search from the folder they start in up to the root, so they find these skills from the root and from any component. In Cursor, Copilot and the Antigravity IDE, open the repository root: whether they look above an opened subfolder is not confirmed. The component's `AGENTS.md` names the ones that are meant for it.

- **Different versions.** If components need different versions of a skill, each keeps its own copy in its folder until they match again. A version installed for the root stays at the root.
- **Existing monorepos** keep one copy per component until you refresh them with `agent-env update`, `catalog use` or `catalog update`. `apply` never moves skills.
- **Upgrade everyone first.** AgentEnv v0.2.0 and older refuse a repository that has moved its skills or pins a shared catalog.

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
    catalog.json             # Commit: copy of the shared catalog, when one is pinned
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
- **Kept files are yours.** The lock records the choice, so teammates and `apply --check` accept the file, and `update` leaves it alone. `agent-env info` lists kept files, and `agent-env diff` shows how they differ from the current version. To hand one back, name it in `--overwrite`; a bare `--overwrite` skips files you kept earlier. If a new version has a folder where you kept a file or link, that folder's files are left out until you hand the file back. If you remove the profile, a kept file stays on disk. If a change would install the skill in another folder, as when a monorepo starts to share one copy, the command stops and says where to move your file. If only some components get their own copy, it says which.
- **Overwritten files are saved first** under `.agents/.state/replaced/`, which Git ignores.
- Files that you add to a `--local` skill's folder are yours: they are never reported or removed.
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
- A shared catalog that one branch pinned or updated is carried over. If both branches moved it to different versions, the command stops: choose one `catalog` entry in `.agents/env.json` and run it again.
- MCP servers from both branches are combined as well, also in the agents' config files. Your own settings in those files are never dropped: if they conflict, resolve that conflict first.
- If both branches ran `update` and got different versions, it uses the current branch's and lists them. Run `agent-env update` afterwards for the latest.
- If you resolved `env.json` by hand to something that neither branch nor their combination declares, those folders are resolved from your active catalog.
- Generated files that Git had combined are replaced without asking (even with a bare `--keep`) when both branches held exactly what AgentEnv wrote and the file is still exactly what Git made of them. If you changed it afterwards, staged or not, it is listed as `edited`. After `git merge --squash` or `git stash pop`, files that Git combined without a conflict are also listed as `edited`, because Git does not say where they came from; `--overwrite` is right if you did not change them. Copies go to `.agents/.state/replaced/`.

---

## Windows

There is a native x64 build. It needs [Git for Windows](https://git-scm.com/download/win) and writes the same files and locks as macOS and Linux, so a team can mix systems.

**Before the first use:** AgentEnv links skills into `.claude/skills/` with symbolic links, which Windows and Git turn off by default.

1. Turn on Developer Mode in Windows settings (search for "Developer").
2. Run `git config --global core.symlinks true`.
3. Clone again any repository that already contains AgentEnv files. Without this, Git writes the links as small text files, and `agent-env apply --check` reports them as modified.

**What differs:**

- To update, run `install.ps1` again. `machine apply` does not update the executable, and `machine rollback` has nothing to restore.
- `machine apply` skips machine tools and the Cargo config, as with `--no-tools`, because the tools come from Homebrew.
- Files that Git checked out with CRLF line endings count as unchanged. AgentEnv writes LF.
- Windows has no executable bit, so AgentEnv cannot notice when only that changed. If you add a skill that contains executable scripts from Windows, run `git update-index --chmod=+x <file>` on each script before you commit. Otherwise macOS, Linux and the CI check report those files as modified. Adding such skills from macOS or Linux avoids this.
- If a skill's own source files use CRLF line endings, add a rule such as `.agents/skills/<name>/** -text` to `.gitattributes`, then run `git add --renormalize .agents/skills/<name>`, plus a normal `git add` for files that are new. Otherwise Git may store them with LF, and macOS, Linux and the CI check report them as modified.
- Personal files are not made private with permissions; they rely on your user profile's own access rules.
- Shell completion is not available for PowerShell.
- The binary is not signed, so SmartScreen may warn if you download it with a browser.

In WSL, use the Linux install instead.

---

## CI check

`agenticorghq/agent-env` is also a GitHub Action for Linux and macOS runners. It downloads a release, verifies its checksum, and runs `agent-env apply --check`, which changes nothing. The job fails when a managed file was edited (and not [kept](#when-a-file-conflicts)), is missing, or no longer matches `.agents/env.json`, and the log lists the files. Native plugins are skipped, because their install receipts stay on each person's machine.

| Input | Default | Meaning |
| --- | --- | --- |
| `version` | See below | Release to run, such as `v0.2.0` |
| `working-directory` | `.` | Any directory inside the repository to check |

Without `version`, the action runs the release it is pinned to (`uses: agenticorghq/agent-env@vX.Y.Z`, for releases after v0.2.0), or the latest stable release when it is pinned to a branch or commit. Use the version your team uses: older releases refuse a lock that needs newer features.

On other CI systems, install AgentEnv and run `agent-env apply --check` yourself. It exits `0` when clean, `1` on drift and `2` when it cannot check.

---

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
