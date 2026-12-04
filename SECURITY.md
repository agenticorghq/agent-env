# Security Policy

## Supported Versions

Security fixes are released from `main` and published as SemVer standalone binaries (`vX.Y.Z`) with SHA-256 checksums and build provenance attestations on [GitHub Releases](https://github.com/agenticorghq/agent-env/releases).

| Version / Channel | Supported |
| --- | --- |
| Latest stable release (`main`) | Yes |
| Latest preview prerelease (`preview`) | Best-effort |
| Older releases | No — upgrade via `agent-env machine apply` |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities in public GitHub issues.

Report vulnerabilities privately through GitHub Security Advisories:

- https://github.com/agenticorghq/agent-env/security/advisories/new

Include:

- A clear description of the issue and affected component (`install.sh`, updater, reconciler, source fetch, plugin validation, etc.)
- Minimal reproduction steps or a failing test fixture
- Any suggested mitigation or patch

We aim to acknowledge reports within 3 business days and coordinate a fix and release before public disclosure.

## Threat Model & Safety Boundaries

AgentEnv reconciles files and invokes native agent CLIs on the developer's machine. See [docs/hardening.md](docs/hardening.md) for documented safety invariants, checksum/rollback guarantees, and explicit trust boundaries (for example, external skill/plugin repos and lock digests).
