## Summary

<!-- Describe what changed and why. -->

## Verification

- [ ] `npm run typecheck`
- [ ] `npm test`
- [ ] `npm run test:bun`
- [ ] `npm run test:sources` (if catalog or source fetching changed)
- [ ] `bun run scripts/build-agenthub.ts` (if build, CLI, or catalog loading changed)

## Checklist

- [ ] Added or updated regression tests under `tests/agenthub/`
- [ ] Updated docs (`README.md` / `docs/`) if user-facing behavior changed
- [ ] Preserved single implementation (`src/agenthub/`) and canonical catalog (`catalog/agenthub.yml`)
