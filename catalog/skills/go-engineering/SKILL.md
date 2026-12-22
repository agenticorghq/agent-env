---
name: go-engineering
description: "Use when writing or reviewing Go: net/http or gRPC services, goroutines and channels, context, database/sql or pgx, errors, modules, table tests, race or goroutine-leak problems."
---

# Go engineering

## Read first

- `go.mod`: the `go` line controls which language and standard-library features are allowed. Check
  it before using a recent API. The formatter and linter are in `.golangci.yml` or the Makefile.
- The existing package layout and error style. Do not add a framework to a `net/http` service.

Checked December 2026: 1.27 is current, and only the two newest releases get security fixes. Recent
additions worth using when the `go` line allows: `sync.WaitGroup.Go` (1.25), `testing/synctest`
(1.25), `encoding/json/v2` and the `goroutineleak` profile (1.27). `go fix ./...` rewrites old
patterns; run it as a separate commit. Add modules with `go get <module>@latest`.

## Design

- Use `internal/` for everything that is not public API.
- Define an interface where it is used, with the methods that caller needs. Return concrete types.
- Pass dependencies through constructors. No package-level clients, no `init` with side effects.
- `main` parses config, calls `run(ctx) error`, and is the only place that exits.

## Errors

- Wrap with context and `%w`: `fmt.Errorf("load order %s: %w", id, err)`. Match with `errors.Is` and
  `errors.As`.
- Handle an error once: log it or return it, not both.
- An interface holding a nil pointer is not nil. Return a literal `nil`, not a typed nil `*MyError`.

## Concurrency

- Before starting a goroutine, know how it stops and who waits for it.
- `ctx` is the first parameter, is not stored in structs, and reaches every blocking call. Always
  call `cancel`.
- For work that outlives the request, derive from `context.WithoutCancel(ctx)`, add a timeout, and
  hand it to something that is drained on shutdown.
- Use `errgroup` for "all or fail"; `WaitGroup` with a results slice for partial results. Limit
  fan-out with `SetLimit`.
- The sender closes a channel. An unbuffered send to a receiver that has left leaks the goroutine:
  select on `ctx.Done()`.
- Maps are not safe for concurrent writes. Do not copy a struct containing a mutex.

## HTTP

- The default server and client have no timeouts. Set `ReadHeaderTimeout`, `ReadTimeout`,
  `WriteTimeout` and `IdleTimeout`; give clients a `Timeout` or a request context deadline. A
  `WriteTimeout` cuts off streaming responses.
- Reuse one `http.Client`. Close every response body. Raise `MaxIdleConnsPerHost` (default 2) for
  busy upstreams.
- Limit bodies with `http.MaxBytesReader`. Return after writing an error; `http.Error` does not stop
  the handler.
- `ServeMux` handles methods and path values: `mux.HandleFunc("GET /orders/{id}", h)`.
- `srv.Shutdown` does not wait for goroutines you started or hijacked connections, and
  `ListenAndServe` returns at once with `ErrServerClosed`. Wait for `Shutdown` to finish before
  exiting.

## Data

- Check `rows.Err()` after the loop and `defer rows.Close()`. `defer tx.Rollback(ctx)` right after
  `Begin`; it is harmless after commit.
- Everything in a transaction goes through `tx`. A stray `pool.Query` runs outside it and can
  deadlock a small pool.
- Set the pool size. Defaults are per process, and the total across pods must fit the database.
- `encoding/json` encodes a nil slice as `null`. Return an empty slice if clients expect `[]`.
- Its `omitempty` drops `0` and `false`. Use a pointer when absent and zero mean different things.
- In `encoding/json/v2` a nil slice is `[]`, and `omitempty` drops only `null`, `""`, `[]` and `{}`.
  Moving an existing API to v2 changes its contract.

## Tests

- Table tests with `t.Run`, `t.Context()` and `t.Cleanup`. Compare whole values with `cmp.Diff`.
- Use `httptest` for handlers and upstreams. Use `testing/synctest` for timers and timeouts, not
  `time.Sleep`.
- Run queries against a real database. A fake store does not test SQL.
- Fuzz parsers of untrusted input.

## Verify

```sh
gofmt -l .                # must print nothing
go vet ./...
golangci-lint run         # if configured
go test -race ./...
go run golang.org/x/vuln/cmd/govulncheck@latest ./...
go mod tidy -diff
```

Report which ran, and whether the SQL ran against a real database.
