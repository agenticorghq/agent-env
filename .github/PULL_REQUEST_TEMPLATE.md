## Summary

<!-- Describe what changed and why. -->

## Verification

- [ ] `npm run typecheck`
- [ ] `npm test`
- [ ] `npm run test:bun`
- [ ] `npm run test:sources` (if catalog or source fetching changed)
- [ ] `bun run scripts/build-agent-env.ts` (if build, CLI, or catalog loading changed)

## Checklist

- [ ] Added or updated regression tests under `tests/agent-env/`
- [ ] Updated docs (`README.md` / `docs/`) if user-facing behavior changed
- [ ] Preserved single implementation (`src/agent-env/`) and canonical catalog (`catalog/agent-env.yml`)
