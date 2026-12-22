---
name: react-web-engineering
description: "Use when building or reviewing React or Next.js web code: components, hooks, state, server components, server actions, caching, forms, hydration errors, slow renders, or a Next.js or React upgrade."
---

# React and Next.js

Pair with `web-engineering` for semantics, layout and accessibility.

## Read first

- `package.json` for React, the framework and the major version. `next.config.*` for
  `cacheComponents` and `reactCompiler`; they change the rules below.
- Router (`app/` or `pages/`, or a client router), data library, form library, styling and component
  kit. Use what is there.
- The installed Next.js ships its own docs in `node_modules/next/dist/docs/`. Prefer them to memory.

Checked December 2026: React 19 and Next.js 16 are current.

## Next.js 16 differences that break remembered code

- `params`, `searchParams`, `cookies()`, `headers()` and `draftMode()` are async only. Await them.
- `middleware.ts` is now `proxy.ts`, on the Node runtime. Use it for redirects and headers, not as
  the only authorization check.
- `next lint` is gone and `next build` does not lint. Run ESLint or Biome directly.
- `revalidateTag(tag, 'max')` needs its second argument and serves stale once. In a server action
  use `updateTag(tag)` so users see their own write.
- Turbopack is the default for dev and build; a custom `webpack` config fails the build.
- Every parallel route slot needs a `default.tsx`.

With `cacheComponents: true`: nothing is cached unless marked `'use cache'`; `dynamic`, `revalidate`
and `fetchCache` exports are errors; request data (`cookies`, `searchParams`, and `params` not
covered by `generateStaticParams`) must be read inside `<Suspense>`; pages stay mounted when hidden,
so local state survives navigation. Never read the session inside a shared `'use cache'` function.
Without the flag, the older route-segment options still apply.

## Server and client

- Components are server components until a file says `'use client'`; everything that file imports
  goes to the browser. Put the directive on small leaves and pass server content through as
  `children`.
- Props to client components are serialized into the page. Select only the fields needed. Mark
  server modules with `import 'server-only'`.
- A server action is a public POST endpoint. In every action: authenticate, authorize the specific
  object, validate the arguments, then write.
- `redirect()` and `notFound()` work by throwing. Do not call them inside a `try` that catches
  everything.
- Start independent requests together. An `await` per component down the tree is a waterfall.

## State and effects

Pick the first that fits: compute during render; URL search params (filters, tabs, paging); server
data library; local state; context.

- An effect synchronizes with something outside React. It is not for deriving state, handling
  events, or resetting on prop change (use a `key`).
- Fetching in an effect needs an abort or an ignore flag, or a late response overwrites a newer one.
  Prefer the framework or data library.
- `useOptimistic` updates only inside a transition or action, and reverts to the real value when it
  ends. Refresh the data and show the failure.
- With the React Compiler on, do not add `useMemo`, `useCallback` or `memo` by hand. Without it, add
  them after profiling.
- Keys are stable IDs. An index breaks inputs when a list changes.
- Hydration errors come from dates, locale, random values or `window` during render. Render the same
  on both sides, then update.

## Forms

Use a real `<form>` with labels and an action or submit handler. Validate on the server and return
field errors. Disable only the submit button while pending. Keep what the user typed after an error.

## States

Every view that loads data has loading, empty, error and success states. Put `error.tsx` or an error
boundary where a failure should stop. Reserve space for late content so the layout does not jump.

## Verify

```sh
npx tsc --noEmit        # Next.js: run `npx next typegen` first
npx eslint .
npm test
npm run build
```

- Test through roles and labels with Testing Library. Async server components need an end-to-end
  test (Playwright), not jsdom.
- Open the page in a browser: read the console for hydration and key warnings, tab through it, and
  check a narrow viewport and a slow network.
- For each server action, call it signed out and with another user's ID.

Report what was seen in a browser and what was only type-checked.
