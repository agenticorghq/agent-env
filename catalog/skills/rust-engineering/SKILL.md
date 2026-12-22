---
name: rust-engineering
description: "Use when writing or reviewing Rust: ownership or lifetime errors, error types, async with Tokio, axum or tonic services, sqlx, unsafe code, Cargo features, dependencies, clippy or slow builds."
---

# Rust engineering

For command-line tools also use `rust-cli-vsa`.

## Read first

- `Cargo.toml` and the workspace root: edition, `rust-version`, features, `[lints]`, profiles. Then
  `rust-toolchain.toml`, `clippy.toml` and `deny.toml`.
- Which async runtime, error crate and database layer are in use. Do not add a second one.

New crates use edition 2024. Add dependencies with `cargo add <name>`, which picks the current
version, and enable only the features needed. Commit `Cargo.lock`.

## Types and errors

- Make invalid states impossible: enums over flags and `Option` pairs, newtypes for IDs and units,
  parsing at the edge into a checked type.
- Libraries expose a typed error (`thiserror` or by hand). Applications may use `anyhow` with
  `.context(...)` at each boundary.
- No `unwrap`, `expect`, slicing or `as` casts on values from outside. Use `get`, `try_from` and
  checked arithmetic. `expect` is fine for an invariant if the message states it.
- Match enums you own without `_`, so a new variant fails to compile.

## Ownership

- Take `&str`, `&[T]` or `&Path`; return owned values. Clone when it makes ownership clear and is
  not in a hot loop. Do not fight the borrow checker with `Rc<RefCell<_>>`: move the data or split
  the struct.
- Prefer generics or an enum to `Box<dyn Trait>` unless the set is open. Add a trait only when there
  is a second implementation or a real test need.

## Async

- Never block a runtime thread: no `std::fs`, `std::thread::sleep`, sync clients, or long CPU work.
  Use `spawn_blocking`.
- Do not hold a `std::sync::Mutex` guard across `.await`. Use it for short sections, and
  `tokio::sync::Mutex` only if the guard must cross one.
- A future dropped by `select!` or `timeout` stops at its last `.await`. Do not leave half-finished
  state there. `read_exact` and `write_all` are not cancel safe.
- Keep the handle of every spawned task and look at its result; a panic inside is otherwise silent.
  Use `JoinSet` for groups and `CancellationToken` with `TaskTracker` for shutdown.
- Use bounded channels. Limit fan-out with `buffer_unordered` or a semaphore.
- Put a timeout on every outbound call. `reqwest` has none by default.

## Services

- Build one HTTP client and one pool, and share them through state.
- Map errors to responses in one `IntoResponse` implementation: generic text to the client, detail
  to the log.
- Set body limits, a request timeout and graceful shutdown on SIGTERM as well as Ctrl-C.
- With sqlx use the `query!` macros and commit the `.sqlx` data for offline builds. Dropping a
  transaction without `commit` rolls it back.
- Use `tracing` with fields, not formatted strings, and `#[instrument(skip(...))]` for anything
  secret or large.

## Unsafe

Avoid it. If it is needed, keep it in one small module behind a safe API, write a `// SAFETY:`
comment for each block, and run the tests under Miri.

## Verify

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check            # or cargo audit, if configured
```

- Follow the repository's feature flags. If features are optional, also check
  `--no-default-features` and `--all-features`.
- Test through public interfaces. Use temporary directories and a real database,
  `tokio::time::pause` for timers, and `proptest` for parsers.
- For speed claims, measure a release build with `criterion` or `hyperfine`.

Report the exact commands and which feature sets were built.
