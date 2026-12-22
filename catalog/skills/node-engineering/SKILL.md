---
name: node-engineering
description: "Use when writing or reviewing server-side Node.js or TypeScript: Fastify, Express, NestJS or Hono services, workers, streams, tsconfig, npm or pnpm packaging, or Node and TypeScript upgrades."
---

# Node.js and TypeScript services

For browser code use `web-engineering` or the framework skill.

## Read first

- `package.json` (`type`, `engines`, `packageManager`, `scripts`), the lockfile, `tsconfig.json`,
  the Docker base image. Use the package manager that owns the lockfile.
- How TypeScript runs: compiled to `dist`, bundled, or run directly by Node.

Checked December 2026: Node 26 is the active LTS: use it for new services. 24 is in maintenance
until April 2028; plan moves off 22. TypeScript is at 7.x. It no longer accepts `baseUrl`,
`moduleResolution: node` or `target: es5`, and `types` defaults to `[]`, so list `"node"`.
typescript-eslint does not run with `typescript` 7 yet, not even its untyped rules: keep 6.0 in
projects that lint with it, and do not force the install with `--legacy-peer-deps`. Install with
`npm install <name>` so the registry supplies the version.

## TypeScript

- `strict`, `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`, `verbatimModuleSyntax`. For a
  service run by Node, `module` is `nodenext`.
- Node strips types and does not check them. Run `tsc --noEmit` in CI. Running `.ts` directly also
  needs `erasableSyntaxOnly` (no `enum`, no parameter properties) and `.ts` import extensions.
- External data is `unknown` until a schema parses it: bodies, environment, queue messages, database
  JSON, `fetch` results. `as` is a claim, not a check.

## Async and the event loop

- A rejected promise nobody handles ends the process. Await it, return it, or attach a catch. Enable
  `no-floating-promises`.
- `Promise.all` rejects on the first failure and leaves the others running. Use `allSettled` for
  partial results, and limit concurrency over user-sized lists.
- CPU work blocks every request: big `JSON.parse`, sync crypto and `fs`, catastrophic regular
  expressions. Use worker threads or a limit.
- An `error` event without a listener throws. Pools, sockets and streams all need one.

## HTTP

- `fetch` has no useful default deadline. Pass `signal: AbortSignal.timeout(ms)`. It does not reject
  on 4xx or 5xx: check `res.ok`.
- Consume or cancel every response body, including error responses, or the connection is not reused.
- Set the server's `keepAliveTimeout` above the load balancer's idle timeout, or clients see random
  502s.
- Behind a proxy, configure trust for the exact hops before using the client IP.
- For signed webhooks, keep the raw body. Re-serialized JSON does not match the signature.
- Express 4 does not catch rejected async handlers; Express 5 does.

## Streams

Use `pipeline` from `node:stream/promises`, so errors propagate and backpressure holds. It destroys
every stream on failure; `.pipe()` does not, and leaks file descriptors. An incoming request can be
the source: you can still send an error on `res` afterwards, as long as `res` is not in the
pipeline. Set `Connection: close` on that response, because the unread body blocks the connection
for the next request. Count bytes yourself when the body is not buffered: framework body limits may
not apply.

## node-postgres

- Run a transaction on one client from `pool.connect()`, and release it in `finally`.
  `pool.query('BEGIN')` can use a different connection for every statement.
- `int8` and `numeric` come back as strings. Convert deliberately and test the JSON response:
  `"1000"` instead of `1000` is a common contract bug.
- Handle the pool's `error` event. Set `connectionTimeoutMillis` and `statement_timeout`.

## Process

- Parse the environment through a schema at startup and exit if it is wrong.
- Start with `node dist/server.js`, not `npm start`, so SIGTERM reaches the process. Handle it: fail
  readiness, close the server, drain, close the pool, with a forced exit before the platform's
  deadline.
- Separate building the app from listening, so tests can inject requests.

## Dependencies

Prefer what Node ships: `fetch`, `node:test`, `--env-file`, `--watch`, `parseArgs`. For a new
package, check its name, maintenance and install scripts. CI installs with `npm ci` or `pnpm install
--frozen-lockfile`.

## Verify

Run the project's scripts. The equivalent set is:

```sh
npx tsc --noEmit
npx eslint .        # or biome
npm test
npm run build && node dist/server.js   # then call it, and send SIGTERM
npm audit --omit=dev
```

Test SQL against a real PostgreSQL, not a fake pool: a fake accepts invalid SQL and returns the
types you wrote. Report what was faked.
