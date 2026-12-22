---
name: backend-engineering
description: "Use when building or changing a service: HTTP or RPC endpoints, business rules, calls to other services, queues, webhooks, background jobs, retries, idempotency or graceful shutdown."
---

# Backend engineering

Language-neutral rules for services. The stack skill (`dotnet-engineering`, `python-engineering`,
`node-engineering`, `go-engineering`, `java-engineering`, `rust-engineering`) covers how to express
them.

## Before writing code

1. Find an existing endpoint like the one requested. Copy its layering, error format, auth and
   tests.
2. Take dependency versions from the lockfile. For a new dependency, ask the registry for the
   current version; remembered versions are often a major release behind or already unsupported.
   Skip pre-releases, and take the newest major that the project's framework and tools support.
3. Write down the invariant the change must keep, such as "a payment is captured at most once". That
   sentence decides the transaction, the constraint and the test.

## Decisions to make explicitly

| Question | Default |
|---|---|
| Caller retries a write | Require an idempotency key, unique per caller, stored with a hash of the request. Same key and hash returns the first result; same key with a different hash is a 422; same key while the first request is still running is a 409 with `Retry-After` |
| Remote call inside a transaction | Never. Commit the intent, call, then record the outcome with a conditional update |
| Remote side effect timed out | The outcome is unknown, not failed. Keep a pending state and reconcile by asking the provider |
| Event must not be lost | Write it to an outbox table in the same transaction and deliver it from there |
| Event may be lost | A bounded in-memory queue, drained on shutdown, that logs what it drops. Say in the report that it is best effort |
| Retry a call | Only if it is idempotent. Cap attempts, add jitter, and keep the total under the caller's deadline |
| Two requests race on a row | A unique constraint or `UPDATE ... WHERE status = 'pending'` and check the row count. Never read, decide, then write unguarded |
| List endpoint | Always bounded, with a stable sort that ends in a unique column. Prefer keyset over offset for large tables |

## Rules

- Every outbound call has a timeout. Every request has a deadline, and it is passed down.
- Once an irreversible side effect starts, a client disconnect must not cancel recording its result.
- Validate at the edge and turn input into a type the domain trusts. Look up prices, roles and
  owners on the server; never accept them from the request.
- Scope every query by the authenticated owner. Return 404, not 403, when existence is private.
- Bound everything that grows: body size, page size, queue length, concurrency and batch size.
- Liveness must not check dependencies, or a database blip restarts every pod. Readiness may.
- On SIGTERM: fail readiness, wait for traffic to move away, stop accepting, finish in-flight work,
  drain queues, close pools. The sum must fit in the platform's grace period. Some servers, uvicorn
  included, close the listener as soon as they get the signal: there, put the wait in a `preStop`
  hook.
- Log a request ID, the outcome and the duration. Never log tokens, card data or whole bodies.

## Contract changes

Adding an optional field is safe. Renaming, removing, tightening validation or adding an enum value
can break existing clients: expand first, migrate callers, then contract in a later release.

## Verify

- Run SQL against the real database engine, in a container or a local instance. A mocked repository
  or a different engine does not test constraints, locking, types or migrations.
- Test the unhappy paths that matter: duplicate request, two concurrent requests, downstream
  timeout, downstream 500, another tenant's ID.
- Start the service, call the changed endpoint, then stop it with SIGTERM during a request. The
  request must finish, and the exit code must be 0 or 143.

## Report

State what ran against real infrastructure and what was only mocked, which deliveries are best
effort, and any state that needs manual or scheduled reconciliation.
