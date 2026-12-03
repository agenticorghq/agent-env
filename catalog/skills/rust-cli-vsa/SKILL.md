---
name: rust-cli-vsa
description: Implement and review Rust CLI features as vertical slices with explicit boundaries and verification.
---

# rust-cli-vsa

Read the workspace layout, Cargo manifests, repository instructions, and existing tests.
Trace the requested behavior from CLI parsing through the application boundary to persistence or I/O.
Keep feature-specific code together where the repository already follows vertical slices;
do not introduce a new architecture just to match this skill's name.
Use typed errors and clear ownership. Avoid panics for user input, hidden global state,
and unnecessary shared mutable data. Preserve CLI compatibility unless change is authorized.
Add unit tests for logic and integration tests for user-visible CLI behavior.
Run repository formatting, targeted tests, and cargo check. Report commands and remaining gaps.
