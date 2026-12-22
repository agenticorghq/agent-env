---
name: database-engineering
description: "Use when adding or changing tables, indexes, migrations, queries, transactions or row-level security, or when a query is slow, locks, deadlocks or returns wrong rows."
---

# Database engineering

Examples are PostgreSQL. Check the engine and version first; locking and online DDL differ.

## Schema

- Put the invariant in the schema: `NOT NULL`, `UNIQUE`, `CHECK`, foreign keys. Application checks
  race.
- Money is an integer of minor units or `numeric`, never a float. Time is `timestamptz`. Free text
  is `text`.
- PostgreSQL does not index foreign keys automatically. Add the index if you join or delete through
  them.
- `NULL` never equals `NULL`: unique constraints allow several nulls unless `NULLS NOT DISTINCT`,
  and `NOT IN (subquery)` returns nothing if the subquery yields a null. Use `NOT EXISTS`.

## Migrations on a live system

Old and new code run together during a deploy, so each migration must work with both.

| Change | Safe way |
|---|---|
| Add a required column | Add it nullable or with a constant default, backfill in batches, then add the constraint |
| Add `NOT NULL`, `CHECK` or a foreign key to a big table | `ADD CONSTRAINT ... NOT VALID`, then `VALIDATE CONSTRAINT` in a later step. For `NOT NULL` before PostgreSQL 18, validate a `CHECK (col IS NOT NULL)` first, then `SET NOT NULL` |
| Add an index | `CREATE INDEX CONCURRENTLY`, outside a transaction. If it fails it leaves an `INVALID` index to drop |
| Rename or change a type | Add new, write both, backfill, switch reads, drop old in a later release |
| Drop a column | Stop reading and writing it, deploy, then drop |

- Set `lock_timeout` (a few seconds) before DDL. A blocked `ALTER TABLE` queues every query behind
  it.
- Backfill in batches with a commit per batch. Never one `UPDATE` over a large table.
- Never edit a migration that has run anywhere shared. Add a new one.
- State the way back. If a step cannot be reversed, say so before it runs.

## Queries

- Read the plan before and after: `EXPLAIN (ANALYZE, BUFFERS)` on realistic volume. `ANALYZE`
  executes the statement, so wrap writes in a transaction and roll back.
- Compare estimated and actual rows. A large gap points at statistics, not at a missing index.
- Composite index order: equality columns first, then the range or sort column.
- A function or cast on a column (`lower(email)`, `created_at::date`) hides its index. Index the
  expression or rewrite the predicate as a range.
- Count queries per request. One query per row of a list is the most common cause of a slow
  endpoint.
- Always pass values as parameters. Identifiers cannot be parameters, so take them from an
  allowlist.

## Transactions

- Keep them short, with no network calls inside.
- Read committed allows lost updates. For read-then-write, use one conditional `UPDATE`, `SELECT ...
  FOR UPDATE`, or a version column.
- Serializable and repeatable read fail with `40001`, and deadlocks with `40P01`. Retry the whole
  transaction, not the statement. Lock rows in a consistent order.
- For a work queue, use `FOR UPDATE SKIP LOCKED`.
- With a transaction-mode pooler such as PgBouncer, session state does not survive: use `SET LOCAL`,
  and avoid session advisory locks and `LISTEN`.
- Total pool size across all instances must stay under `max_connections`.

## Row-level security

- Policies do not apply to the table owner unless `FORCE` is set, and never to superusers or
  `BYPASSRLS` roles. Connect the application as an ordinary role that does not own the tables.
- `USING` filters rows read; `WITH CHECK` guards rows written. Without `WITH CHECK`, `USING` covers
  new rows too; add it when the rule for new rows differs.
- Test as the application role, for the right tenant, the wrong tenant and no tenant.

## Verify

Apply the migration to an empty database and to a copy with representative data. Run the previous
release's tests against the new schema. Test the rollback if one is claimed.

Never run DDL, backfills or data fixes on production without explicit approval of the exact
statement. Report the plan before and after, the locks taken, and what was tested on real data
volume.
