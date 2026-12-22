---
name: python-engineering
description: "Use when writing or reviewing Python: FastAPI, Django or Flask services, asyncio code, SQLAlchemy models or queries, Pydantic schemas, packaging with uv or pip, typing or pytest."
---

# Python engineering

## Read first

- `pyproject.toml` and the lockfile: Python range, package manager, linter, type checker, pytest
  settings. Use the manager that owns the lockfile (`uv.lock`, `poetry.lock`, `pdm.lock`,
  `requirements*.txt`).
- Whether the service is sync or async. Do not mix the two inside one request path.

Checked December 2026: 3.15 is the current release and 3.10 is out of support. SQLAlchemy is at 2.1,
where async needs the `sqlalchemy[asyncio]` extra and the default PostgreSQL driver is psycopg 3.
Add dependencies with `uv add <name>` (or the project's manager) so the resolver picks the current
version, and commit the lockfile.

## Async

- A blocking call in `async def` stops every request. That includes `requests`, sync database
  drivers, `time.sleep`, large file reads, password hashing and most vendor SDKs. Use an async
  client, or `await asyncio.to_thread(fn, ...)`.
- FastAPI runs plain `def` endpoints in a thread pool. If all the work is blocking, `def` is the
  right choice.
- A timeout around `to_thread` stops the waiting, not the thread. A charge may still go through.
  Hung calls also use up the shared pool: set the SDK's own timeout, and give a slow vendor its own
  bounded executor.
- `asyncio.create_task` keeps only a weak reference. Hold the task in a set, or use
  `asyncio.TaskGroup`.
- `TaskGroup` cancels siblings on the first error. For "best of three calls", catch inside each
  task, or use `gather(..., return_exceptions=True)`.
- Never swallow `CancelledError`. A bare `except:` or `except BaseException` must re-raise it.
- Create one HTTP client in the lifespan and share it. Set its timeout explicitly.
- FastAPI background tasks do not run if the handler raises, and are lost if the process dies.

## SQLAlchemy

- One `AsyncSession` per request or task. Sharing one across `gather` corrupts its state.
- Lazy loading under async raises `MissingGreenlet`. Load relationships in the query with
  `selectinload` (collections) or `joinedload` (single), and create the sessionmaker with
  `expire_on_commit=False`.
- Commit or close before slow network calls, so the connection goes back to the pool.
- Forking servers must create the engine after the fork.
- Use Alembic for migrations. Read what autogenerate produced: it misses renames and some constraint
  and type changes.

Django: `select_related` and `prefetch_related` for loops, `F()` for counters,
`transaction.on_commit` for anything that enqueues work, and `makemigrations --check` in CI.

## Data and types

- Annotate every function signature. Convert unknown input at the edge with Pydantic; inside, use
  plain typed objects.
- Request models set `extra="forbid"` where clients should not send unknown fields. Response models
  are separate from ORM models.
- Pydantic v2 names: `model_validate`, `model_dump`, `field_validator`, `ConfigDict`. The v1 names
  are deprecated.
- Datetimes are aware: `datetime.now(UTC)`. `utcnow()` is deprecated and naive.
- Money is `Decimal` built from strings, or integer minor units.
- Pass `encoding="utf-8"` to `open`; it is only the default from 3.15.
- Raise specific exceptions with `raise ... from err`. Log with `logger.exception` once, where it is
  handled.

## Layout

Use a `src/` package and import from the installed package. Read settings once at startup into a
typed settings object that fails if a value is missing. Do no work at import time.

## Verify

```sh
uv sync --locked
uv run ruff check . && uv run ruff format --check .
uv run mypy .            # or pyright or ty, whichever the project uses
uv run pytest -q
uv run alembic check     # if models changed; needs a database at head
```

- In a new project, enable Ruff's `ASYNC`, `B`, `UP` and `S` rules; `ASYNC` catches many blocking
  calls. Turn on the type checker's strict mode from the first commit.
- Test against the real database engine. SQLite in place of PostgreSQL hides type, constraint and
  locking errors.
- Turn warnings into errors for the package under test (`filterwarnings = ["error"]`) to catch
  un-awaited coroutines. With pytest-asyncio also set `asyncio_default_fixture_loop_scope`, or its
  own warning stops the run.

Report which checks ran and which services were faked.
