---
name: dotnet-engineering
description: "Use when writing or reviewing C# or .NET code: ASP.NET Core APIs, EF Core queries or migrations, dependency injection, HttpClient, BackgroundService, or upgrading a target framework."
---

# .NET engineering

## Read first

- `global.json`, `Directory.Build.props`, `Directory.Packages.props` and the `.csproj` files: SDK,
  target framework, central package versions, analyzers, `TreatWarningsAsErrors`.
- One existing endpoint and its test. Follow its style (minimal API or controllers, MediatR or not,
  result types or exceptions). Do not introduce a second style.

Checked December 2026: .NET 10 (LTS) and .NET 11 (STS) are supported, both until November 2028. .NET
8 and 9 are out of support. New services target `net10.0` unless the repository says otherwise. Get
package versions with `dotnet package search <id> --exact-match` or `dotnet add package <id>`; do
not type a `.0.0` from memory. The newest package can require a newer framework: on `net10.0`, take
the latest 10.x of EF Core, ASP.NET Core and `dotnet-ef`, not 11.x.

## Dependency injection

- `DbContext` is scoped and not thread-safe. Never capture it in a singleton, and never run two
  queries on one context with `Task.WhenAll`.
- A `BackgroundService` is a singleton. Create a scope per unit of work with `IServiceScopeFactory`.
- An unhandled exception in `ExecuteAsync` stops the host by default. Catch inside the loop, log,
  continue, and let cancellation through.
- With several instances, every instance runs the timer. Claim work with a conditional update or
  `SKIP LOCKED`.
- Inject `TimeProvider` instead of reading `DateTime.UtcNow`, so tests can control time.

## HTTP clients

- Use `IHttpClientFactory` typed clients. Set `BaseAddress` with a trailing slash and use relative
  paths without a leading one, or the base path is dropped.
- `AddStandardResilienceHandler()` retries every method, POST included. For non-idempotent calls:

```csharp
using Microsoft.Extensions.Http.Resilience;

services.AddHttpClient<PaymentClient>(c => c.BaseAddress = new Uri(options.BaseUrl))
    .AddStandardResilienceHandler(o => o.Retry.DisableForUnsafeHttpMethods());
```

- Its total timeout is 30 s and each attempt 10 s. Change those options rather than adding a second
  handler.
- A timeout surfaces as `TaskCanceledException` (or `TimeoutRejectedException` from the handler).
  Tell it apart from the caller cancelling by checking `ct.IsCancellationRequested`.

## Async

- Accept a `CancellationToken` and pass it to every call. Once a payment or other irreversible step
  has begun, use `CancellationToken.None` to record its result.
- No `.Result`, `.Wait()` or `async void`. Await fire-and-forget work through a bounded `Channel<T>`
  read by a hosted service.

## EF Core

- Project reads into a DTO with `Select`, or use `AsNoTracking()`. Never return entities from an
  endpoint.
- `Include` on two collections multiplies rows: use `AsSplitQuery()`. Always `OrderBy` a unique key
  before `Skip`/`Take`.
- `ExecuteUpdateAsync` and `ExecuteDeleteAsync` run immediately, bypass the change tracker and skip
  `SaveChanges` interceptors. Their return value is the row count: use it for conditional state
  changes.
- With `EnableRetryOnFailure`, wrap manual transactions in
  `Database.CreateExecutionStrategy().ExecuteAsync(...)`.
- Npgsql maps `DateTime` to `timestamptz` only when its `Kind` is UTC. `DateTimeOffset` must have
  offset zero.
- Set precision on `decimal`. Add a concurrency token where users edit the same row.
- Read the generated SQL of any new query (`ToQueryString()` or the log) before calling it done.
- Create migrations with `dotnet ef migrations add`, read them, and commit them. `EnsureCreated` is
  for throwaway databases and cannot be mixed with migrations. Apply them as a deploy step, not at
  startup of every instance.

## ASP.NET Core

- Require authorization on the route group or as the fallback policy, and opt out per endpoint.
- `AddJwtBearer` renames `sub` by default. Set `MapInboundClaims = false` if the code reads `sub`.
- Return `TypedResults` with declared types, so OpenAPI is right. Errors are `ProblemDetails`,
  through `AddProblemDetails()` and `UseExceptionHandler()`.
- Minimal APIs do not run data-annotation validation until `AddValidation()` is registered (.NET 10
  and later).
- Bind configuration to an options class with `ValidateDataAnnotations().ValidateOnStart()`.

## Code

Nullable reference types stay on. Fix the cause of a warning; `!` needs a reason. Use `sealed`
classes, records for values, and message templates for logs (`LogInformation("Paid {OrderId}", id)`,
not interpolation).

## Verify

```sh
dotnet build -warnaserror
dotnet test
dotnet format --verify-no-changes
dotnet ef migrations has-pending-model-changes   # if EF Core changed
dotnet package list --vulnerable --include-transitive
```

Test data access against the real engine, with Testcontainers or a local instance. The EF in-memory
provider ignores constraints, transactions and SQL translation. Use `WebApplicationFactory` for
endpoints, replacing only outbound clients.

Report which of these ran, and say so if no SDK or container runtime was available.
