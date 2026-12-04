# Reconciliation hardening

This document records AgentEnv's reconciliation invariants, failure recovery guarantees, and explicit verification boundaries.

| Finding | Implemented behavior | Regression coverage |
| --- | --- | --- |
| F01 Missing declaration | A scope with a lock but no declaration is blocked. An intentionally empty declaration authorizes removal. | Shared and local missing-input tests |
| F02 Concurrent edits | Capture exact initial inputs; recheck them and unchanged outputs under lock. CLI read/modify/write carries its original snapshots. | Edits during source preparation, unchanged outputs, and CLI mutation guard |
| F03 Local content | Local payloads live under `.agents/.local`; reserved `agent-env-local-*` discovery links cannot collide with shared names. Entire local namespaces are ignored. Git exclusion updates are serialized. | New local notes stay untracked; shared skill staging in sibling worktree |
| F04 Workspace validation | Validate a private complete staged tree before activation; retain failed/unverified results. Missing validator blocks activation. | Rejected candidate, rejected update, missing validator, prior package preservation |
| F05 Native interruption | Durable per-plugin install/removal intents are read on retry. Only a pinned-content match plus the saved pre-install observation establishes ownership. | Interrupted post-install inventory, retry/removal, immediate retirement |
| F06 Native identity | Reject native load errors. Compare native cache files with the actual same-repository plugin subtree at the pinned marketplace commit. Unknown/dynamic provenance remains unverified. | Matching observed, wrong-source observed, and load-error cases |
| F07 Lock integrity | Validate recipe/receipt schemas; seal the complete recipe and file inventory. Legacy locks require a verified apply and cannot use incomplete cached bundle reuse. | Corruption, missing receipt, legacy complete rebuild |
| F08 Update rollback | Installer and updater share candidate startup checks, private update lock, durable recovery, previous-binary backup and post-activation rollback. | Bad candidate, bad checksum, successful activation, post-activation failure, interrupted activation; actual compiled installer smoke |
| F09 Manifest precedence | Prefer `.antigravity-plugin/plugin.json` over root metadata. | Multi-provider package fixture |
| F10 Restored block ownership | A block recreated by AgentEnv is owned, while unrelated text remains untouched. | Observed/deleted/restored/removed cycle |
| Gortex setup | Every mutating CLI command uses the same apply-and-setup path. | Profile setup and ordinary apply call the same hook |

## Existing installations

Do not delete a manifest or lock to reset an installation. Restore a missing file from Git or backup. Use `profile remove`, `skill remove` or an explicit empty declaration to remove resources deliberately. A damaged integrity-protected lock must be restored, not hand-edited to remove receipts.

A valid schema-1 lock is migrated during apply. Pinned upstream bundles are re-read to establish a complete inventory before writing schema 2. A read-only check reports that migration is pending. Schema-2 integrity checks detect accidental merge damage; these hashes are not signatures or a security boundary against a malicious repository author.

Local capabilities now use a reserved discovery name (`agent-env-local-<name>`); manage them by their original name with `skill remove <name> --local`. Their payloads are under `.agents/.local/`. Newly created notes/runtime files inside those payloads remain ignored by ordinary Git staging. Native discovery behavior still needs smoke testing in each real agent version. Git ignore does not prevent deliberate `git add -f`.

Old per-file exclusions recorded by this worktree can be retired during local migration. A stale exclusion from another old worktree that would hide shared output causes an actionable error. Preserve unknown personal files; review them before moving old local directories. To promote a local capability, remove its local declaration first, then install it without `--local`. New reserved local exclusions do not hide the shared installation.

## Verification boundaries

Typechecking covers `src/`, `tests/`, and `scripts/` using pinned development-only TypeScript and Node types, locked via `package-lock.json` (`npm ci --ignore-scripts`). Releases pin Bun via `.bun-version`. Commander (`15.1.0`, zero transitive dependencies) is bundled into the standalone executable, so the installed binary requires no external runtime or package manager. CI runs the full offline regression suite under both Node (`npm test`) and pinned Bun 1.4.4 (`npm run test:bun`, exercising real `Bun.TOML.parse`), upstream source checks (with retry), four standalone platform builds, an isolated compiled installer test, overlay/update smoke checks, isolated global configuration with `--no-tools`, and a real `Bun.TOML.parse` Cargo merge smoke check on the compiled binary (also mirrored in `npm run test:vm` inside a disposable Ubuntu Lima VM).

Tests do not run real Claude/Codex/Antigravity sessions, real Homebrew installs, Gortex daemons, browser setup, deployment or signing. Native load errors are observed during apply/live inspection, not by a read-only check that deliberately avoids running native CLIs. Source verification covers supported pinned directory plugins; command/registry/remote-source plugins and native caches with generated or altered files are blocked as unverified, never silently adopted or rewritten. Runtime dependencies remain outside source-pin guarantees.

Native operations and validation receipts are separate from the local-file rollback journal. The tool preserves recoverable intent, but does not claim an atomic transaction spanning package managers, agent registries and project files. A checksum-verified update must pass startup probes; this does not prove all application behavior or authenticate a compromised release publisher.

## Follow-up hardening

Global reconciliation re-observes native-owned instruction surfaces after tool setup while retaining guards for other outputs and the original lock. Workspace plugin activation rejects unrecorded extra files and verifies active payloads after the file transaction. Native plugin retirement verifies identity separately from activation health. Same-version executable repair checks permissions and startup. Bootstrap refuses incompatible old release protocols before attempting activation.

Package-wide postconditions run before the file recovery journal is finalized. If the activated payload does not match the approved staged tree, AgentEnv attempts to roll back only its recorded changes and preserves extra files. A conflicting external edit blocks rollback and leaves the recovery journal for inspection. Shared skill bundles reject extra files; move personal notes outside shared managed bundles or use local-only skills.
