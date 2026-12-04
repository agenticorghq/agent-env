# AgentEnv architecture

AgentEnv has a single Bun/TypeScript implementation using Commander for CLI command parsing (bundled into its standalone executable with no external runtime dependencies). The embedded default catalog composes profiles, skills, rules and specialists, and can be enriched at runtime via an optional validated `~/.agent-env/catalog.json` overlay without rebuilding the binary. It configures native agents; it does not run an orchestration service.

## Modules

`model.ts` resolves profiles, defines canonical managed-path patterns, and validates declarations and persisted recipes. `catalog-loader.ts` and `default-catalog.ts` load the canonical `catalog/agent-env.yml` catalog and resolve local `catalog/skills/<name>/` files (compiled directly into standalone binaries at build time); `catalog.ts` owns `~/.agent-env/catalog.json` overlay merging, validation, and persistence, while `catalog-prompts.ts` builds agent-ready guided creation prompts. `exec.ts` provides sanitized `PATH` subprocess execution and executable discovery (`command`, `available`, `sanitizePathEnv`). `sources.ts` fetches exact Git objects in isolated temporary repositories (with HTTPS protocol restriction for remote GitHub fetches), rejects unsafe source entries, retains supporting files, adapts manual workflows (skipping Markdown fenced code blocks) and resolves verifiable native plugin subtrees. `render.ts` generates component skills, specialist libraries, root native specialist definitions and marked instruction blocks. `fs.ts` implements checked paths, atomic per-file writes, locks, ref-counted signal cleanup hooks, snapshots and recovery journals. `project.ts`, `project-info.ts`, and `global.ts` coordinate scope-specific reconciliation and reporting; `git-exclude.ts` serializes `.git/info/exclude` namespace updates and legacy exclusion checks; `claude-plugins.ts` handles durable native Claude Code plugin actions, `workspace-plugins.ts` handles staged Antigravity workspace validation, `plugin-tree.ts` provides shared plugin tree/descriptor utilities, and `plugins.ts` re-exports the plugin surface alongside multi-agent `livePlugins()` inventory with bounded timeouts. `update.ts` implements release channel selection, checksum-first release refresh, shared installer/self-update streaming SHA-256 activation, startup checks, and rollback. `cli.ts` is the Commander-based CLI entry point delegating to focused command modules under `commands/` (`repo.ts`, `catalog-cmd.ts`, `global-cmd.ts`, `shared.ts`).

## Observation and ownership

Read exact input bytes and capture their snapshots before source preparation. The CLI carries those same snapshots through a read/modify/write command. Recheck both inputs and existing outputs, including unchanged outputs, under the apply lock before writing. A concurrent edit aborts instead of being incorporated into a misleading late snapshot.

Missing declarations with prior locks or native ownership are blockers. An intentionally empty declaration or explicit remove command authorizes removal. Schema-2 locks validate the complete recipe and file inventory and carry a consistency digest. Valid schema-1 locks require a verified migration; source bundles are re-read rather than trusting a possibly incomplete set of surviving receipts. This digest detects accidental corruption, not a malicious author who can replace both data and hashes.

Differing unmanaged files and externally modified managed content are preserved and reported. Matching pre-existing content remains observed, not owned. An instruction block recreated by AgentEnv becomes owned without claiming unrelated surrounding text. Shared locks are portable; native receipts and recovery state are machine/worktree-local.

## Local-only content

Shared content remains in ordinary component `.agents/skills` and native adapters. Personal payloads are separated under `.agents/.local`; reserved `agent-env-local-*` discovery aliases point there. Entire local namespaces, local declarations and state are excluded from normal Git staging. Updates to Git's common exclude file are serialized. The reserved patterns do not match shared names in sibling worktrees. Known legacy per-file exclusions can be retired; unknown exclusions that hide shared output block the run.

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

Native agent applications must be installed and authenticated separately. Homebrew is a prerequisite for missing managed binaries. SDKs, Xcode, Android Studio, signing credentials and provider accounts are not implicitly installed. New mobile/desktop/signing playbooks are starter content, not exhaustive audited vendor guidance. Supabase/Cloudflare profiles add instructions, not live connections or deployment permission.

Machine-scoped native plugins (`agent-env machine plugin`) cover Claude Code (`--scope user`) and Antigravity (`~/.gemini/config/plugins/`), while no generic MCP compiler is implemented beyond native integrations such as Gortex and no universal project-native Codex plugin translation is claimed. CI verifies filesystem behavior, command fixtures, source acquisition and standalone executables; actual native sessions, delegation/context use and workstation tools still require live validation. See [review findings, regression coverage and migration](hardening.md).
