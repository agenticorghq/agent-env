---
name: tech-spec-drive
description: Draft and review implementation-ready technical specifications with explicit invariants and acceptance tests.
---

# tech-spec-drive

Read the supplied requirements and actual implementation before proposing a design.
Separate observed facts, assumptions, decisions, alternatives, and unresolved questions.
Define scope and non-goals, state ownership, schemas, trust boundaries, failure behavior,
compatibility, migration, rollback, and operational observability.
For reconcilers, specify validation, observation, planning, application, verification, and state recording.
Define tests for missing input, collisions, concurrent writers, interruption, recovery, and idempotency.
Tie acceptance criteria to measurable behavior rather than unverified performance promises.
Mark incomplete integrations explicitly. Do not label a specification implemented or production-ready
without evidence from the relevant tests and deployed environment.
