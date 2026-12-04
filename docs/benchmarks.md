# AgentEnv Benchmarks & Footprint

Baseline performance and binary-size measurements for **`agent-env v0.1.0`** (`65a49a825120`, built with Bun `1.4.4`).

---

## 1. Binary Size (`v0.1.0` GitHub Release)

Standalone executables embed the Bun + JavaScriptCore runtime, Commander CLI parser, and the full canonical catalog (`catalog/agent-env.yml` + 25 built-in skills), requiring **zero** external runtimes at install time.

| Platform | Asset | Published Size |
| --- | --- | --- |
| macOS Apple Silicon | `agent-env-darwin-arm64` | **85.25 MiB** (83.51 MiB unsigned local build) |
| macOS Intel | `agent-env-darwin-x64` | **93.82 MiB** |
| Linux x86_64 | `agent-env-linux-x64` | **104.27 MiB** |
| Linux ARM64 | `agent-env-linux-arm64` | **104.36 MiB** |

> **Update bandwidth:** `agent-env machine apply` fetches only the 65-byte `.sha256` file first and skips downloading the binary whenever the installed executable already matches.

---

## 2. Startup & Top Actions Latency

Measured on macOS Apple Silicon (`darwin-arm64`, standalone `dist/agent-env-darwin-arm64`) inside an isolated temporary Git repository and isolated temporary `$HOME` (real `$HOME` untouched):

| Category | Command | Min | Median | Max | Runs |
| --- | --- | ---: | ---: | ---: | ---: |
| 1st run (warm disk cache) | `agent-env --version` *(~2.0 s immediately after fresh compile due to macOS Gatekeeper scan)* | — | **292.0 ms** | — | 1 |
| Warm startup | `agent-env --version` | **62.6 ms** | **130.9 ms** | 303.4 ms | 10 |
| Warm startup | `agent-env --help` | **62.0 ms** | **126.7 ms** | 159.3 ms | 10 |
| Catalog read | `agent-env profile list` | **75.7 ms** | **153.0 ms** | 376.1 ms | 10 |
| **Action 1** | `agent-env profile install rust-backend --no-hooks` (fresh repo) | **210.1 ms** | **229.1 ms** | 893.0 ms | 5 |
| **Action 2** | `agent-env apply --check` (read-only drift check) | **94.0 ms** | **108.6 ms** | 209.4 ms | 10 |
| **Action 3** | `agent-env apply --no-hooks` (idempotent reapply) | **156.5 ms** | **194.3 ms** | 215.2 ms | 10 |
| Inspection | `agent-env info` | **83.4 ms** | **93.1 ms** | 105.2 ms | 10 |

- **Peak RSS (`apply --check`):** **34.4 MiB** (`/usr/bin/time -l`).
- **Not included in offline timings:** `agent-env machine apply` with external GitHub skill fetches (dominated by GitHub network latency on first fetch; subsequent `--check` runs are offline/local).

---

## 3. Bottleneck Analysis

1. **Cold 1st launch (~2.0 s on macOS):** macOS Gatekeeper / XProtect scans a newly written ~85 MiB Mach-O executable on first run; subsequent warm runs drop to **56–128 ms**.
2. **Repo actions (`apply`, `apply --check`, `profile install` at ~250–511 ms):** Most wall-clock time comes from Bun process startup (~60–130 ms) plus synchronous `git` subprocess spawns (`git rev-parse --show-toplevel`, `git rev-parse --git-path info/exclude`, `git ls-files`), rather than JavaScript reconciliation work.
3. **Binary size (~85–104 MiB):** Fixed baseline overhead of Bun's single-file executable format (JavaScriptCore + Zig runtime).

---

## 4. Optimization Roadmap

- **Near-term TypeScript wins (low effort, high return):**
  - Enable Bun bytecode precompilation (`bytecode: true` in `scripts/build-agent-env.ts`) to cut warm startup latency.
  - Deduplicate repeated `git rev-parse` subprocess calls across `src/agent-env/project.ts` and `src/agent-env/git-exclude.ts` to shave ~100–200 ms off `apply --check` (especially useful if invoked from Git hooks).
- **Long-term ceiling (post-`v1.0`, only if needed):**
  - Moving to a native single-binary Rust implementation would reduce binary size to ~4–8 MiB (~15× smaller) and cold/warm startup to ~3–15 ms, at the cost of rewriting the reconciler and test suite once the CLI/catalog contract stabilizes.

---

## 5. Reproducing Locally

Build the standalone binary for your host platform and run the isolated benchmark script (never touches your real `$HOME`):

```sh
bun run scripts/build-agent-env.ts
npm run bench
```
