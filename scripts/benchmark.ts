import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";

const defaultBin = path.resolve(`dist/agent-env-${process.platform}-${process.arch}`);
const bin = path.resolve(process.argv[2] || defaultBin);

if (!fs.existsSync(bin)) {
  console.error(`Standalone binary not found at ${bin}. Run 'bun run scripts/build-agent-env.ts' first.`);
  process.exit(2);
}

const sizeBytes = fs.statSync(bin).size;
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-bench-"));
const home = path.join(tmp, "home");
const repo = path.join(tmp, "repo");
fs.mkdirSync(home);
fs.mkdirSync(repo);
execFileSync("git", ["init", "-q"], { cwd: repo });
const env = { ...process.env, HOME: home };

function bench(label: string, args: string[], cwd: string, runs: number, setup?: () => void): void {
  const times: number[] = [];
  for (let i = 0; i < runs; i++) {
    setup?.();
    const t0 = performance.now();
    execFileSync(bin, args, { cwd, env, stdio: "pipe" });
    times.push(performance.now() - t0);
  }
  const sorted = [...times].sort((a, b) => a - b);
  const med = sorted[Math.floor(sorted.length / 2)];
  const min = sorted[0];
  const max = sorted[sorted.length - 1];
  console.log(`${label.padEnd(44)} min=${min.toFixed(1)}ms  median=${med.toFixed(1)}ms  max=${max.toFixed(1)}ms  (n=${runs})`);
}

try {
  console.log(`Binary: ${bin}`);
  console.log(`Size on disk: ${(sizeBytes / 1024 / 1024).toFixed(2)} MiB (${sizeBytes.toLocaleString()} bytes)\n`);

  const coldT0 = performance.now();
  execFileSync(bin, ["--version"], { cwd: repo, env, stdio: "pipe" });
  console.log(`${"startup: --version (cold 1st run)".padEnd(44)} ${(performance.now() - coldT0).toFixed(1)}ms`);

  bench("startup: --version (warm)", ["--version"], repo, 10);
  bench("startup: --help (warm)", ["--help"], repo, 10);
  bench("startup: profile list (warm)", ["profile", "list"], repo, 10);

  bench("action 1: profile install rust-backend", ["profile", "install", "rust-backend", "--no-hooks"], repo, 5, () => {
    fs.rmSync(repo, { recursive: true, force: true });
    fs.mkdirSync(repo);
    execFileSync("git", ["init", "-q"], { cwd: repo });
  });

  bench("action 2: apply --check (clean)", ["apply", "--check"], repo, 10);
  bench("action 3: apply (idempotent reapply)", ["apply", "--no-hooks"], repo, 10);
  bench("info", ["info"], repo, 10);

  if (process.platform === "darwin") {
    try {
      const res = execFileSync(
        "sh",
        ["-c", `/usr/bin/time -l "$1" apply --check 2>&1 >/dev/null | grep -i "maximum resident set size"`, "_", bin],
        { cwd: repo, env, encoding: "utf8" },
      ).trim();
      const bytes = Number(res.split(/\s+/)[0]);
      if (bytes) console.log(`\nPeak RSS (apply --check): ${(bytes / 1024 / 1024).toFixed(1)} MiB`);
    } catch {
      // Ignore if /usr/bin/time is unavailable.
    }
  }
} finally {
  fs.rmSync(tmp, { recursive: true, force: true });
}
