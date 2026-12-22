# Reconciliation hardening

This document records AgentEnv's reconciliation invariants, failure recovery guarantees, and explicit verification boundaries.

| Finding | Implemented behavior | Regression coverage |
| --- | --- | --- |
| F01 Missing declaration | A scope with a lock but no declaration is blocked. An intentionally empty declaration authorizes removal. | Shared and local missing-input tests |
| F02 Concurrent edits | Capture exact initial inputs; recheck them and unchanged outputs under lock. CLI read/modify/write carries its original snapshots. | Edits during source preparation, unchanged outputs, and CLI mutation guard |
| F03 Local content | Local payloads live under `.agents/.local`; reserved `agent-env-local-*` discovery links cannot collide with shared names. Entire local namespaces are ignored. Git exclusion updates are serialized. | New local notes stay untracked; shared skill staging in sibling worktree |
| F04 Workspace validation | Validate a private complete staged tree before activation; retain failed/unverified results. Missing validator blocks activation. | Rejected candidate, rejected update, missing validator, validator that edits the candidate, unmanaged files, prior package preservation |
| F05 Native interruption | Durable per-plugin install/removal intents are read on retry. Only a pinned-content match plus the saved pre-install observation establishes ownership. | Interrupted post-install inventory, failed or refused install command, missing receipt, interrupted removal, retry/removal, redeclaration, immediate retirement |
| F06 Native identity | Reject native load errors. Compare native cache files with the actual same-repository plugin subtree at the pinned marketplace commit. Unknown/dynamic provenance remains unverified. | Matching observed, wrong-source observed, load-error, changed cache or pin, disabled plugin, other scopes, conflicting marketplace, and unverifiable source cases |
| F07 Lock integrity | Validate recipe/receipt schemas; seal the complete recipe and file inventory. Legacy locks require a verified apply and cannot use incomplete cached bundle reuse. | Corruption, missing receipt, legacy complete rebuild |
| F08 Update rollback | Installer and updater share candidate startup checks, private update lock, durable recovery, previous-binary backup and post-activation rollback. | Bad candidate, bad checksum, successful activation, post-activation failure, failed restore, tampered backup, interrupted activation; actual compiled installer smoke |
| F09 Manifest precedence | Prefer `.antigravity-plugin/plugin.json` over root metadata. | Multi-provider package fixture |
| F10 Restored block ownership | A block recreated by AgentEnv is owned, while unrelated text remains untouched. | Observed/deleted/restored/removed cycle |
| Source access | Requests run first without credentials. Only the settings that reach or authenticate to a host are then taken from the user's Git configuration; hooks, aliases and unscoped `extraHeader` are not. `GH_TOKEN`/`GITHUB_TOKEN` go to github.com only. Sources with passwords, `http://` or `file://` are rejected. A user's own catch-all credential helper still answers for any host a manifest names. | Source validation, settings filter, attempt order |
| Personal skills | Machine copies of skills that profiles install stay outside discovery; other clashes are reported. | Machine apply layout, warning in `apply`, `apply --check` and `info` |
| Gortex setup | Every mutating CLI command uses the same apply-and-setup path. | Profile setup and ordinary apply call the same hook |

These cases live in `tests/plugin_safety.rs`, `tests/reconciliation_safety.rs` and `tests/engine_hardening.rs`, except source access (unit tests in `src/engine/git_source.rs`), personal skills (`tests/skills.rs`) and the installer smoke check (`scripts/installer-smoke.ts`).

## Existing installations

Do not delete a manifest or lock to reset an installation. Restore a missing file from Git or backup. Use `profile remove`, `skill remove` or an explicit empty declaration to remove resources deliberately. A damaged integrity-protected lock must be restored or rebuilt with `agent-env apply --rebuild-lock`, not hand-edited to remove receipts. The rebuild only trusts locks from Git that validate and match their declaration, and it still reports edited files.

A valid schema-1 lock is migrated during apply. Pinned upstream bundles are re-read to establish a complete inventory before writing schema 2. A read-only check reports that migration is pending. Schema-2 integrity checks detect accidental merge damage; these hashes are not signatures or a security boundary against a malicious repository author.

Local capabilities now use a reserved discovery name (`agent-env-local-<name>`); manage them by their original name with `skill remove <name> --local`. Their payloads are under `.agents/.local/`. Newly created notes/runtime files inside those payloads remain ignored by ordinary Git staging. Native discovery behavior still needs smoke testing in each real agent version. Git ignore does not prevent deliberate `git add -f`.

Old per-file exclusions recorded by this worktree can be retired during local migration. A stale exclusion from another old worktree that would hide shared output causes an actionable error. Preserve unknown personal files; review them before moving old local directories. To promote a local capability, remove its local declaration first, then install it without `--local`. New reserved local exclusions do not hide the shared installation.

## Verification boundaries

Static verification covers the entire Rust workspace (`src/`, `tests/`, `build.rs`) using `cargo clippy --all-targets --locked -- -D warnings` with dependencies pinned in `Cargo.lock`. `catalog/agent-env.yml` and `catalog/skills/*/SKILL.md` are compiled into the binary at build time (`serde_yaml` is build-only), so the installed ~4 MiB binary requires no external runtime or package manager and runs under macOS Hardened Runtime with zero JIT entitlements. CI runs `cargo clippy`, the full offline regression suite (`cargo test --locked -- --test-threads=1`, including lossless `toml_edit` Cargo config merging), pinned upstream GitHub source checks (`cargo test --locked --test source_smoke -- --ignored`, with retry), four standalone platform builds (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`), an isolated compiled installer test (`scripts/installer-smoke.ts`), overlay/update smoke checks, isolated global configuration with `--no-tools`, and a real `toml_edit` Cargo merge smoke check on the compiled binary (also mirrored in `scripts/test-lima-vm.ts` inside a disposable Ubuntu Lima VM).

Tests do not run real Claude/Codex/Antigravity sessions, real Homebrew installs, Gortex daemons, browser setup, deployment or signing. Native load errors are observed during apply/live inspection, not by a read-only check that deliberately avoids running native CLIs. Source verification covers supported pinned directory plugins; command/registry/remote-source plugins and native caches with generated or altered files are blocked as unverified, never silently adopted or rewritten. Runtime dependencies remain outside source-pin guarantees.

Native operations and validation receipts are separate from the local-file rollback journal. The tool preserves recoverable intent, but does not claim an atomic transaction spanning package managers, agent registries and project files. A checksum-verified update must pass startup probes; this does not prove all application behavior or authenticate a compromised release publisher.

## Follow-up hardening

Global reconciliation re-observes native-owned instruction surfaces after tool setup while retaining guards for other outputs and the original lock. Workspace plugin activation rejects unrecorded extra files and verifies active payloads after the file transaction. Native plugin retirement verifies identity separately from activation health. Same-version executable repair checks permissions and startup. Bootstrap refuses incompatible old release protocols before attempting activation.

Package-wide postconditions run before the file recovery journal is finalized. If the activated payload does not match the approved staged tree, AgentEnv attempts to roll back only its recorded changes and preserves extra files. A conflicting external edit blocks rollback and leaves the recovery journal for inspection. Shared skill bundles reject extra files; move personal notes outside shared managed bundles or use local-only skills.
