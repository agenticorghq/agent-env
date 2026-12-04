#!/usr/bin/env node
// Disposable Ubuntu Lima VM end-to-end test for standalone Linux AgentEnv binaries.
// Always stops and deletes its disposable VM in try/finally and on SIGINT/SIGTERM.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const repoRoot = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const arch = process.arch === "arm64" ? "arm64" : "x64";
const target = `bun-linux-${arch}`;
const binaryPath = path.join(repoRoot, "dist", `agent-env-linux-${arch}`);
const installerPath = path.join(repoRoot, "install.sh");
const vmName = process.env.AGENT_ENV_LIMA_VM || `agent-env-e2e-${process.pid}`;

function run(cmd: string, args: string[], opts: { cwd?: string; input?: string; allowFail?: boolean } = {}) {
  const res = spawnSync(cmd, args, {
    cwd: opts.cwd ?? repoRoot,
    input: opts.input,
    stdio: opts.input !== undefined ? ["pipe", "inherit", "inherit"] : "inherit",
    encoding: "utf8",
  });
  if (res.error) throw res.error;
  if (!opts.allowFail && res.status !== 0) {
    throw new Error(`Command failed (${res.status}): ${cmd} ${args.join(" ")}`);
  }
  return res.status ?? 1;
}

function capture(cmd: string, args: string[]): string {
  const res = spawnSync(cmd, args, { cwd: repoRoot, encoding: "utf8" });
  if (res.error) throw res.error;
  if (res.status !== 0) throw new Error(`Command failed (${res.status}): ${cmd} ${args.join(" ")}\n${res.stderr || ""}`);
  return (res.stdout || "").trim();
}

function cleanTempBuildFiles() {
  for (const name of fs.readdirSync(repoRoot)) {
    if (name.startsWith(".") && name.endsWith(".bun-build")) {
      fs.rmSync(path.join(repoRoot, name), { force: true });
    }
  }
}

let created = false;
let cleanedUp = false;

function cleanupVm() {
  if (!created || cleanedUp) return;
  cleanedUp = true;
  console.log(`\n=== Cleaning up disposable Lima VM: ${vmName} ===`);
  run("limactl", ["stop", "-f", vmName], { allowFail: true });
  run("limactl", ["delete", "-f", vmName], { allowFail: true });
}

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, () => {
    cleanupVm();
    process.exit(signal === "SIGINT" ? 130 : 143);
  });
}

const remoteTestScript = String.raw`
set -euo pipefail
echo "=== VM environment ==="
uname -a
head -n 2 /etc/os-release
git --version

echo "=== 1. Test install.sh with verified SHA-256 activation via curl ==="
mkdir -p "$HOME/fakebin"
cat > "$HOME/fakebin/curl" <<'CURLEOF'
#!/usr/bin/env bash
set -eo pipefail
out=""
url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -K|-H|--proto) shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
write_out() {
  if [ -n "$out" ]; then
    printf '%s' "$1" > "$out"
  else
    printf '%s' "$1"
  fi
}
if [[ "$url" == */releases/latest ]]; then
  if [ "$AH_PRERELEASE_ONLY" = "1" ]; then
    exit 22
  fi
  write_out '{"tag_name":"agent-env-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","draft":false,"prerelease":false}'
  exit 0
fi
if [[ "$url" == */releases?per_page=100 ]]; then
  if [ "$AH_PRERELEASE_ONLY" = "1" ]; then
    write_out '[{"tag_name":"agent-env-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","draft":false,"prerelease":true}]'
  else
    write_out '[{"tag_name":"agent-env-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","draft":false,"prerelease":false}]'
  fi
  exit 0
fi
if [[ "$url" == */releases/download/*.sha256 ]]; then
  sha256sum /tmp/agent-env-linux | awk '{print $1}' > "$out"
  exit 0
fi
if [[ "$url" == */releases/download/* ]]; then
  cp /tmp/agent-env-linux "$out"
  exit 0
fi
exit 2
CURLEOF
chmod +x "$HOME/fakebin/curl"
set +e
err=$(AH_PRERELEASE_ONLY=1 PATH="$HOME/fakebin:$PATH" sh /tmp/install.sh 2>&1)
pre_rc=$?
set -e
test "$pre_rc" -eq 2
printf '%s' "$err" | grep -q "AGENT_ENV_CHANNEL=preview"
PATH="$HOME/fakebin:$PATH" sh /tmp/install.sh
export PATH="$HOME/.local/bin:$PATH"

echo "=== 2. Verify installed binary basic CLI ==="
which agent-env
agent-env version
agent-env --help | head -n 15
agent-env help global apply | head -n 10
agent-env profile list | head -n 8

echo "=== 3. Test global apply --no-refresh --no-tools & real Bun.TOML.parse Cargo merge ==="
agent-env global apply --no-refresh --no-tools
test -f "$HOME/.agents/skills/architecture-rules/SKILL.md"
test -f "$HOME/.agents/skills/engineering-protocol/SKILL.md"
test -f "$HOME/.agents/skills/agent-browser/SKILL.md"
test -f "$HOME/.agents/skills/prototype/SKILL.md"
test -f "$HOME/.claude/CLAUDE.md"
test -f "$HOME/.codex/AGENTS.md"
test -f "$HOME/.gemini/GEMINI.md"
agent-env global apply --check
agent-env global apply --validate
agent-env global info --json | head -n 15

cargo_home="$HOME/cargo-test-home"
cargo_bin="$HOME/cargo-stub-bin"
mkdir -p "$cargo_home/.cargo" "$cargo_bin"
for tool in gortex agent-browser sccache rg jq uv; do
  printf '#!/bin/sh\nexit 0\n' > "$cargo_bin/$tool"
  chmod +x "$cargo_bin/$tool"
done
printf 'note = """\n[build]\n"""\n[build]\njobs = 4\n' > "$cargo_home/.cargo/config.toml"
HOME="$cargo_home" CARGO_HOME="$cargo_home/.cargo" PATH="$cargo_bin:$PATH" agent-env global apply --no-refresh
grep -q 'rustc-wrapper = "sccache"' "$cargo_home/.cargo/config.toml"
grep -q 'jobs = 4' "$cargo_home/.cargo/config.toml"
HOME="$cargo_home" CARGO_HOME="$cargo_home/.cargo" PATH="$cargo_bin:$PATH" agent-env global apply --check

echo "=== 4. Test repository profile lifecycle, monorepo, and drift exit codes (0/1/2) ==="
mkdir -p "$HOME/demo-repo/apps/web" "$HOME/demo-repo/services/api"
cd "$HOME/demo-repo"
git init -q
agent-env profile install rust-backend --path services/api
agent-env profile install svelte --path apps/web
agent-env apply --check
test -f services/api/.agents/skills/rust-cli-vsa/SKILL.md
test -f apps/web/.agents/skills/modern-web-guidance/SKILL.md

rm services/api/.agents/skills/rust-cli-vsa/SKILL.md
set +e
agent-env apply --check
rc=$?
set -e
echo "Drift exit code: $rc"
test "$rc" -eq 1

agent-env apply
agent-env apply --check
agent-env info --json | head -n 15

echo "=== 5. Test agent-native catalog/profile/persona create (no rebuild) ==="
agent-env catalog create | grep -q "AgentEnv Guided Creation Prompt (catalog)"
agent-env profile create | grep -q "AgentEnv Guided Creation Prompt (profile)"
agent-env persona create | grep -q "AgentEnv Guided Creation Prompt (specialist)"
agent-env catalog create --stdin <<'CAT'
{
  "schema": 1,
  "skills": {
    "billing-rules": {
      "policy": "auto",
      "files": {
        "SKILL.md": "---\nname: billing-rules\ndescription: Custom billing domain rules\n---\nAlways use integer cents.\n"
      }
    }
  },
  "specialists": {
    "billing-reviewer": {
      "description": "Reviews billing and ledger invariants",
      "skills": ["billing-rules"],
      "body": "Verify idempotency keys and ledger balance invariants."
    }
  },
  "profiles": {
    "my-saas": {
      "description": "Custom SaaS stack",
      "extends": ["rust-backend"],
      "skills": ["billing-rules"],
      "agents": ["billing-reviewer"]
    },
    "rust-backend": {
      "skills": ["billing-rules"],
      "agents": ["billing-reviewer"]
    }
  }
}
CAT

agent-env persona list | grep -E "billing-reviewer.*\(custom\)"
agent-env catalog show --json | grep -q "billing-reviewer"
agent-env profile list | grep -E "my-saas.*\(custom\)|rust-backend.*\(extended\)"
agent-env update
test -f services/api/.agents/skills/billing-rules/SKILL.md
ls .claude/agents/billing-reviewer-*.md
ls .codex/agents/billing-reviewer-*.toml
agent-env apply --check

mkdir -p "$HOME/custom-repo"
cd "$HOME/custom-repo"
git init -q
agent-env profile install my-saas
test -f .agents/skills/billing-rules/SKILL.md
test -f .claude/agents/billing-reviewer.md
test -f .codex/agents/billing-reviewer.toml
test -f .agents/agents/billing-reviewer/agent.md
agent-env apply --check

echo "=== 6. Test strict CLI error handling (expect exit code 2) ==="
set +e
agent-env apply --unknown 2>/dev/null; rc1=$?
agent-env profile install rust-backend --path "" 2>/dev/null; rc2=$?
agent-env apply --check --validate 2>/dev/null; rc3=$?
set -e
echo "Error exit codes: $rc1 $rc2 $rc3"
test "$rc1" -eq 2 && test "$rc2" -eq 2 && test "$rc3" -eq 2

echo "=== ALL LIMA VM E2E TESTS PASSED ==="
`;

try {
  // Refuse to clobber an existing Lima VM.
  const existing = capture("limactl", ["list", "-q"]).split(/\r?\n/).filter(Boolean);
  if (existing.includes(vmName)) {
    throw new Error(`Refusing to reuse existing Lima VM '${vmName}'. Choose another AGENT_ENV_LIMA_VM name.`);
  }

  console.log(`=== Building standalone Linux binary (${target}) ===`);
  run("bun", ["run", "scripts/build-agent-env.ts", target]);
  cleanTempBuildFiles();

  console.log(`=== Starting disposable Ubuntu Lima VM (${vmName}) ===`);
  const startArgs = [
    "start",
    "-y",
    `--name=${vmName}`,
    "--plain",
    "--cpus=2",
    "--memory=2",
    ...(process.platform === "darwin" ? ["--vm-type=vz"] : []),
    "template:ubuntu",
  ];
  created = true;
  run("limactl", startArgs);

  console.log("=== Copying binary and installer into VM ===");
  run("limactl", ["copy", binaryPath, `${vmName}:/tmp/agent-env-linux`]);
  run("limactl", ["copy", installerPath, `${vmName}:/tmp/install.sh`]);

  console.log("=== Running E2E test suite inside VM ===");
  run("limactl", ["shell", vmName, "--", "bash"], { input: remoteTestScript });
} finally {
  cleanupVm();
  cleanTempBuildFiles();
}
