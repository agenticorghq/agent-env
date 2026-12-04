# Contributing to AgentEnv

Thank you for contributing to AgentEnv!

## Architecture Rules

- **Single implementation:** All CLI and reconciliation code lives in `src/agent-env/` (TypeScript/Bun). Do not introduce parallel installers or alternate runtimes.
- **Single canonical catalog:** Built-in profiles, personas, tools, and defaults live in `catalog/agent-env.yml`, and built-in skill Markdown files live in `catalog/skills/<name>/SKILL.md`.
- **Safe by default:** Never overwrite unmanaged files or externally modified managed files, and never test native installation against your real `$HOME` directory—always use isolated temporary fixtures.

## Local Setup & Verification

Prerequisites: Node.js 22+ and Bun (matching `.bun-version`).

```sh
npm ci --ignore-scripts
npm run typecheck
npm test                           # Isolated regression suite on Node
npm run test:bun                   # Full regression suite on pinned Bun (real Bun.TOML.parse)
npm run test:sources               # Verify all pinned upstream GitHub sources (network required)
bun run scripts/build-agent-env.ts  # Build standalone executable into dist/
```

Optional Linux E2E verification (requires `limactl`):

```sh
npm run test:vm
```

## Pull Request Checklist

1. Keep changes focused and add regression tests under `tests/agent-env/` for behavioral changes or bug fixes.
2. Run `npm run typecheck`, `npm test`, and `npm run test:bun` before opening a PR.
3. Update `README.md` or `docs/` when CLI behavior, flags, or guarantees change.
4. Keep `package-lock.json` updated only when dependencies change (`npm ci --ignore-scripts` must pass cleanly).

## Code of Conduct

Participation in this project is governed by the [Code of Conduct](CODE_OF_CONDUCT.md).
