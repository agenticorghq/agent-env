---
name: svelte-5
description: "Use when building or reviewing Svelte 5 or SvelteKit code: runes, components, snippets, stores, load functions, form actions, SSR or hydration problems, or moving from Svelte 4."
---

# Svelte 5 and SvelteKit

Pair with `web-engineering` for semantics, layout and accessibility.

## Read first

- Versions of `svelte` and `@sveltejs/kit`, the Kit config, the adapter, the `check` script, and the
  package manager from the lockfile.
- Whether the component is in runes mode. A file with any rune is; one with `export let` or `$:` is
  legacy. Do not mix them in a file, and do not migrate working legacy components outside the
  request.

Checked December 2026: SvelteKit 3 is current. Use the names of the installed major:

| SvelteKit 2 | SvelteKit 3 |
|---|---|
| `svelte.config.js` | options of `sveltekit()` in `vite.config.*` |
| `$env/static/private`, `$env/dynamic/private` (still work, deprecated) | `$app/env/private`, with each variable declared in `src/env.ts` through `defineEnvVars` |
| `$app/environment` | `$app/env` |
| `$app/stores` (deprecated) | removed; use `$app/state` |
| `$lib` | `#lib`, declared under `imports` in `package.json` |
| `redirect(303, 'https://other.example')` | needs the `external` option |

Stay on TypeScript 6 unless asked. On TypeScript 7, `svelte-check` needs 4.8 or later and
`@sveltejs/ts-content-mapper` listed under `contentMappers` in `tsconfig.json`; without it,
`.svelte` files are not checked.

## Runes

| Legacy | Runes |
|---|---|
| `export let x` | `let { x } = $props()` |
| `$: y = f(x)` | `const y = $derived(f(x))` |
| `$: { sideEffect() }` | `$effect(() => { ... })` |
| `on:click`, `createEventDispatcher` | `onclick`, callback props |
| `<slot>` | `{@render children()}` and snippets |

- Compute with `$derived`. An `$effect` that assigns state is nearly always a `$derived` written
  wrong.
- `$effect` runs only in the browser, after the DOM updates, and tracks only what it reads
  synchronously. Values read after an `await` or in a timer are not tracked. Return a cleanup
  function.
- `$state` makes plain objects and arrays deeply reactive. Class instances are not: declare `$state`
  fields in the class. Use `SvelteMap` and `SvelteSet` for collections. Use `$state.raw` for large
  data that is replaced whole.
- Destructuring a `$state` object copies the current values and loses reactivity. Destructuring
  `$props()` does not.
- Props are read-only unless declared `$bindable`. Do not mutate an object the parent passed.
- State shared between components goes in a `.svelte.ts` module. An exported `$state` variable
  cannot be reassigned from outside: export an object or accessor functions.
- Pass `$state.snapshot(value)` to libraries and `structuredClone`, not the proxy.
- Key every `{#each}` over data that can change: `{#each items as item (item.id)}`.

## SvelteKit

- **Module state on the server is shared by all users.** Never keep user data in a module variable
  or a global store. Use `event.locals` on the server and context in components.
- Use `+page.server.ts` for database access, secrets and cookies. A universal `+page.ts` also runs
  in the browser. Private values come from the private env module or a `.server` file.
- Data returned from `load` is sent to the browser. Return only the needed fields.
- Use the `fetch` passed to `load`: it forwards cookies and avoids a second request on hydration.
- Start independent requests together. Avoid `await parent()` before work that does not need it.
- A layout `load` does not rerun on every navigation, so it does not protect child pages. Authorize
  in `hooks.server.ts` or in each server `load` and action.
- Change data with form actions and `use:enhance`. Validate on the server, return `fail(400, {
  errors, values })`, and never send a password back.
- `redirect()` and `error()` throw. Do not catch them by accident.
- Use `page` from `$app/state`.
- `{@html}` does not sanitize.

## Verify

```sh
npm run check      # svelte-kit sync && svelte-check
npm run lint
npm test
npm run build
```

Use the project's package manager. Test components with Testing Library or Vitest browser mode, and
flows with Playwright. Then open the page: load it directly and by navigation, submit the form with
JavaScript disabled if it is meant to work, and read the console for hydration warnings. Report what
was seen in a browser and what was only checked statically.
