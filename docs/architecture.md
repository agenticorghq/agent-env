# AgentEnv architecture

AgentEnv has a single native Rust implementation (`rust-cli-vsa` vertical-slice architecture using `clap`, `clap_complete`, `tabled`, `cliclack`, `miette`, and `toml_edit`) compiled into a ~4 MiB standalone binary with zero external runtime dependencies. The canonical catalog (`catalog/agent-env.yml` + `catalog/skills/*/SKILL.md`) is parsed at compile time in `build.rs` and embedded into the binary, and can be enriched at runtime via an optional validated `~/.agent-env/catalog.json` overlay without rebuilding. It configures native agents; it does not run an orchestration service.

## Modules

Dependencies flow strictly downward (`src/features/` -> `src/engine/` -> `src/shell/`):

- **`src/shell/`**: `terminal.rs` (ANSI/control sanitization, broken-pipe-safe stdout), `error.rs` (`ShellError`, `miette` diagnostics, JSON error envelopes on stderr), `paths.rs` (`etcetera` cache/home resolution), `exec.rs` (sanitized `PATH` subprocess execution and executable discovery), `context.rs` (`ExecutionContext`, TTY/color/JSON policy), `output.rs` (borderless `tabled` lists, TSV non-TTY mode, `-q` bare IDs), `prompt.rs` (`cliclack` interactive harness multiselect wizard), `cache.rs` (file-locked atomic completion candidate cache), and `fs_tx.rs` (checked relative paths, atomic per-file writes, PID-checked locks, signal cleanup guards, snapshots, and recovery journals).
- **`src/engine/`**: `mcp.rs` (portable MCP server declarations, per-agent translation, entry-level reconciliation), `model.rs` (schema types, canonical JSON hashing, validators, profile expansion, recipe builder), `shared_catalog.rs` (team catalogs pinned by a repository), `sources.rs` (isolated SHA-1/SHA-256 Git object fetcher, Markdown code-fence-aware helper adaptation, provenance/manual-policy rewriting), `render.rs` (schema-2 lock integrity sealing/validation, skill/specialist/instruction-block generation, `agent-env-local-*` localization, reconciliation), `catalog.rs` (`~/.agent-env/catalog.json` overlay merge/mutation/pruning and guided creation prompts), `git_exclude.rs` (serialized `.git/info/exclude` namespace management with direct `.git` fast path), `plugins.rs` (Claude native plugin action journals/verification, staged Antigravity workspace validation, live inventory), `project.rs` (repository reconciliation, inspection, and fast-path `git_root`), `global.rs` (machine reconciliation, Homebrew tools, lossless `toml_edit` Cargo config merging), and `updater.rs` (checksum-first HTTPS release refresh, streaming SHA-256 activation, startup probe, interrupted-journal recovery, and rollback).
- **`src/features/` & root (`src/cli.rs`, `src/error.rs`, `src/main.rs`)**: `repo.rs`, `profile.rs`, `persona.rs`, `skill.rs`, `plugin.rs`, `mcp.rs`, `catalog.rs`, `machine.rs`, and `completion.rs` (dynamic zero-network `<TAB>` completion via `clap_complete` + `CompleteEnv`, plus hidden `bootstrap-protocol` and `self-install` commands shared with `install.sh`).

## Observation and ownership

Read exact input bytes and capture their snapshots before source preparation. The CLI carries those same snapshots through a read/modify/write command. Recheck both inputs and existing outputs, including unchanged outputs, under the apply lock before writing. A concurrent edit aborts instead of being incorporated into a misleading late snapshot.

Missing declarations with prior locks or native ownership are blockers. An intentionally empty declaration or explicit remove command authorizes removal. Schema-2 locks validate the complete recipe and file inventory and carry a consistency digest. Valid schema-1 locks require a verified migration; source bundles are re-read rather than trusting a possibly incomplete set of surviving receipts. This digest detects accidental corruption, not a malicious author who can replace both data and hashes.

Differing unmanaged files and externally modified managed content are preserved and reported. Matching pre-existing content remains observed, not owned. An instruction block recreated by AgentEnv becomes owned without claiming unrelated surrounding text. `conflicts.rs` holds the user's `--keep` and `--overwrite` choices: a kept file stays in the lock with `"kept": true` and is exempt from drift, and replaced content is copied to `.agents/.state/replaced/` first. `lock_recovery.rs` rebuilds the shared lock from the valid locks on each side of a merge. Shared locks are portable; native receipts and recovery state are machine/worktree-local.

## MCP servers, hooks and permissions

MCP server declarations use the subset that agents share: a command or a streamable HTTP URL, fixed values, and names of environment variables. General `${VAR}` templates are rejected because Codex and Antigravity cannot express them. The config files involved also hold unrelated settings, so receipts of kind `mcp` record individual servers and hash only the keys that AgentEnv writes. A lock cannot claim such a file as a whole, and servers are always generated from the reviewed manifest, never from the lock.

Hooks and permissions are deliberately not translated. Agents differ in event names, payloads, matching rules and what happens on failure, so a translated deny rule could silently stop denying in one of them. Configure these in each agent directly.

An absent `harnesses` field means Claude Code, Codex and Antigravity. That set is frozen, so agents added later never change what an existing manifest or lock produces.

## Shared catalogs

A manifest can pin a catalog repository to a commit. Its `catalog.json` is saved as the managed file `.agents/catalog.json`, together with the pin it came from. The saved copy is used only when its hash matches the lock and its pin matches the manifest; otherwise a command that changes the repository fetches it again, and a read-only one reports drift from what was last applied. Shared declarations then resolve against the built-in and shared catalogs only, so the result does not depend on who runs the command. Ignored local declarations also see the personal catalog.

## Skill placement

A skill used by components is written once under the repository root, as real files. Links from each component were rejected: one user reports that Antigravity on macOS ignores linked skill folders, and agents started at the root would still not find them. `skillLayout` in the locked recipe records this choice. Locks without it keep one copy per component until their profiles are refreshed (`update`, `catalog use`, `catalog update`), and older versions reject locks that have it instead of moving the files back. When scopes hold different content under one name, only the root scope's skill, if any, is placed at the root.

## Local-only content

Shared content remains in ordinary root or component `.agents/skills` and native adapters. Personal payloads are separated under `.agents/.local`; reserved `agent-env-local-*` discovery aliases point there. Entire local namespaces, local declarations and state are excluded from normal Git staging. Updates to Git's common exclude file are serialized. The reserved patterns do not match shared names in sibling worktrees. Known legacy per-file exclusions can be retired; unknown exclusions that hide shared output block the run.

Local discovery names differ from shared names deliberately. Real harness discovery of these aliases still needs a version-specific smoke test. Existing personal files in older directories are not recursively deleted. Promotion is explicit: remove the local declaration, then install shared. Git ignore is not an access-control boundary and does not prevent forced staging.

## Native operations and validation

Claude installs use scope-aware native commands and a durable per-plugin action journal. Saved pre-install absence plus an exact approved-content match is required to resume ownership after an interrupted verification. Load errors, disabled plugins and source mismatches are never recorded as verified. Initially matching pre-existing plugins remain unowned. Only pinned same-repository directory sources can currently be source-verified; unsupported dynamic/remote sources or altered native caches fail conservatively. Source pinning does not lock every runtime dependency.

Antigravity candidates are materialized in a complete private staging directory and validated before entering an active discovery location. A missing validator blocks activation. Validation receipts retain the candidate digest, spec and outcome; a failed update leaves the prior active package in place and cannot produce a clean check. Provider-specific hidden plugin metadata takes precedence over root metadata.

Local files, native plugin registries, package installs and validation receipts are not one atomic transaction. Successful native side effects may remain after a later failure. The journals support conservative retries without claiming cross-tool rollback. `--check` reads saved state and files; new native runtime errors require apply or live inventory to observe them.

## Update safety

The shell installer downloads a release over HTTPS via `curl`, then delegates activation to the candidate executable's shared updater implementation. Both installation paths verify checksums, probe startup before activation, back up a working executable, record durable intent and replace the executable atomically. A post-activation startup failure restores the previous binary. Interrupted activation is resolved before another update. Configuration/tool errors after successful process startup are not confused with an executable startup failure.

Checksums do not independently authenticate a compromised release publisher. Startup probes do not prove every feature works. Filesystem replacement is atomic per file, not a power-loss-proof multi-file transaction or protection against hostile same-user races. Inspect stale lock PIDs before removing a stale lock, and retain independent backups.

## Context and execution

Root specialist definitions provide descriptions and repository-root-relative pointers, not the complete bodies of every skill. The native agent reads relevant component knowledge on demand. Specialists may inspect other component contracts; cross-component writes need coordination. When nested delegation is unsupported, the specialist returns a request to its parent. Private reference libraries minimize automatic discovery; they are not security sandboxes.

## Migration and remaining boundaries

Earlier checkout-based implementations remain only in Git history. Before updating an old checkout, preserve its `.state/ledger.json`, native receipts and linked content. Remove only links proven to belong to that setup, deliberately import useful personal instructions, and retire only owned native plugins through their native managers. Do not delete entire skills/configuration directories. Existing collisions are blocked rather than silently migrated.

Native agent applications must be installed and authenticated separately. Homebrew is a prerequisite for missing managed binaries. SDKs, Xcode, Android Studio, signing credentials and provider accounts are not implicitly installed. Bundled skills give working guidance with dated version facts, not exhaustive vendor documentation; the mobile, desktop and signing ones were written without a Mac, an Android SDK or store accounts to test on. Supabase/Cloudflare profiles add instructions, not live connections or deployment permission.

Machine-scoped native plugins (`agent-env machine plugin`) cover Claude Code (`--scope user`) and Antigravity (`~/.gemini/config/plugins/`), while no universal project-native Codex plugin translation is claimed. CI verifies filesystem behavior, command fixtures, source acquisition and standalone executables; actual native sessions, delegation/context use and workstation tools still require live validation. See [review findings, regression coverage and migration](hardening.md).
