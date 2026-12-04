# AgentEnv Benchmarks & Footprint

Side-by-side binary-size and latency comparison between the initial **`v0.1.0` Bun/TypeScript** release (`65a49a825120`, Bun `1.4.4`) and the **native Rust** single-binary CLI (`rust-cli-vsa` architecture, stripped thin-LTO build).

---

## 1. Binary Size Comparison

| Implementation | Platform | Binary Size | Reduction |
| --- | --- | ---: | ---: |
| Bun/TypeScript `v0.1.0` | `darwin-arm64` (published) | 85.25 MiB | baseline |
| Bun/TypeScript `v0.1.0` | `linux-x64` / `linux-arm64` | 104.27–104.36 MiB | baseline |
| **Native Rust (current)** | **`darwin-arm64` (local release)** | **4.07 MiB** *(4,272,528 bytes)* | **20.9× smaller** |

- Built-in catalog (`catalog/agent-env.yml` + 25 built-in skills) is parsed at compile time in `build.rs` and embedded as compact JSON (~48 KB) — zero YAML parser shipped at runtime.
- Zero JavaScript/Bun runtime or JIT engine: macOS Hardened Runtime signing requires **zero** JIT entitlements (`packaging/macos/agent-env.entitlements` has an empty `<dict/>`).
- **Update bandwidth:** `agent-env machine apply` fetches only the 65-byte `.sha256` file first and skips downloading the binary whenever the installed executable already matches.

---

## 2. Startup & Top-3 Actions Latency (`darwin-arm64`)

Measured on macOS Apple Silicon inside an isolated temporary Git repository and isolated temporary `$HOME` (real `$HOME` untouched) using identical commands in `scripts/benchmark.ts`:

| Category | Command | Bun `v0.1.0` Median | **Rust Median** | **Rust Min** | Speedup |
| --- | --- | ---: | ---: | ---: | ---: |
| Warm startup | `agent-env --version` | 63.6–130.9 ms | **9.6 ms** | **7.1 ms** | **6.6–13.6× faster** |
| Warm startup | `agent-env --help` | 62.1–126.7 ms | **9.8 ms** | **7.4 ms** | **6.3–12.9× faster** |
| Catalog read | `agent-env profile list` | 72.8–153.0 ms | **11.0 ms** | **8.0 ms** | **6.6–13.9× faster** |
| **Action 1** | `agent-env profile install rust-backend --no-hooks` *(fresh repo)* | 229.1 ms | **184.4 ms** | **164.5 ms** | **1.24× faster** |
| **Action 2** | `agent-env apply --check` *(read-only drift check)* | 108.6 ms | **16.3 ms** | **10.0 ms** | **6.7× faster** |
| **Action 3** | `agent-env apply --no-hooks` *(idempotent reapply)* | 194.3 ms | **48.5 ms** | **43.7 ms** | **4.0× faster** |
| Inspection | `agent-env info` | 93.1–115.6 ms | **15.4 ms** | **10.5 ms** | **6.0–7.5× faster** |
| **Peak RSS** | `agent-env apply --check` (`/usr/bin/time -l`) | 34.4 MiB | **10.5 MiB** | — | **3.3× less RAM** |

> **Notes:**
> - Cold 1st launch on macOS right after compiling takes ~204 ms (down from ~2.0 s for the 85 MiB Bun binary) because macOS Gatekeeper / XProtect scans a 4 MiB Mach-O executable instead of 85 MiB.
> - `apply --check` and `info` run with **zero `git` subprocess spawns** in standard Git repositories by resolving `.git` directly before falling back to `git rev-parse` for worktrees/submodules.
> - `apply` and `profile install` still run `git ls-files` as a safety check to guarantee local-only paths are never tracked in Git.
> - Not included in offline timings: `agent-env machine apply` with external GitHub skill fetches (dominated by GitHub network latency on first fetch; subsequent `--check` runs are offline/local).

---

## 3. Reproducing Locally

Build the standalone Rust release binary and run the isolated benchmark script (never touches your real `$HOME`):

```sh
cargo build --release --locked
node --experimental-strip-types scripts/benchmark.ts
```
