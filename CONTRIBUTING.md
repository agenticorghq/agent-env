# Contributing to AgentEnv

Thank you for contributing to AgentEnv!

## Architecture Rules

- **Single implementation:** All CLI and reconciliation code lives in `src/` (single-binary Rust CLI organized as `src/features/` vertical slices -> `src/engine/` reconciler -> `src/shell/` I/O & transactional primitives). Do not introduce parallel installers or alternate runtimes.
- **Single canonical catalog:** Built-in profiles, personas, tools, and defaults live in `catalog/agent-env.yml`, and built-in skill Markdown files live in `catalog/skills/<name>/SKILL.md` (embedded at compile time by `build.rs`).
- **Safe by default:** Never overwrite unmanaged files or externally modified managed files, and never test native installation against your real `$HOME` directory—always use isolated temporary fixtures.

## Local Setup & Verification

Prerequisites: Rust stable toolchain (edition 2024, MSRV 1.89) and Node.js 22+ (for optional smoke/benchmark helper scripts).

```sh
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked -- --test-threads=1                              # Isolated unit, CLI, and hardening regression suite
cargo test --locked --test source_smoke -- --ignored --nocapture     # Verify all pinned upstream GitHub sources (network required)
cargo build --release --locked                                       # Build stripped standalone executable into target/release/agent-env
node --experimental-strip-types scripts/installer-smoke.ts target/release/agent-env
node --experimental-strip-types scripts/benchmark.ts
```

Optional Linux E2E verification (requires `limactl`):

```sh
node --experimental-strip-types scripts/test-lima-vm.ts
```

## Pull Request Checklist

1. Keep changes focused and add regression tests under `tests/` for behavioral changes or bug fixes.
2. Run `cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked -- --test-threads=1` before opening a PR.
3. Update `README.md` or `docs/` when CLI behavior, flags, or guarantees change.
4. Keep `Cargo.lock` committed and in sync (`--locked` must pass cleanly in CI).

## Code of Conduct

Participation in this project is governed by the [Code of Conduct](CODE_OF_CONDUCT.md).
