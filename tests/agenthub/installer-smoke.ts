// Run against the actual compiled executable, with a fake HTTPS curl downloader and isolated HOME.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { hash } from "../../src/agenthub/model.ts";

const binary = path.resolve(process.argv[2]);
const installer = path.resolve("install.sh");
const base = fs.mkdtempSync(path.join(os.tmpdir(), "agenthub-installer-"));
const home = path.join(base, "home");
const bin = path.join(base, "bin");
fs.mkdirSync(home);
fs.mkdirSync(bin);

fs.writeFileSync(
  path.join(bin, "curl"),
  `#!${process.execPath}
const fs = require('node:fs'), crypto = require('node:crypto'), a = process.argv.slice(2);
if (!a.includes('=https') || !a.includes('--tlsv1.2')) process.exit(2);
const outIdx = a.indexOf('-o');
const outPath = outIdx !== -1 ? a[outIdx + 1] : null;
const url = a[a.length - 1] || '';
const writeOut = (buf) => { if (outPath) fs.writeFileSync(outPath, buf); else process.stdout.write(buf); };
const releases = JSON.parse(process.env.AH_RELEASES || JSON.stringify([{ tag_name: 'agent-hub-' + 'a'.repeat(40), draft: false, prerelease: false }]));
if (url.endsWith('/releases/latest')) {
  const latest = releases.find((r) => !r.draft && !r.prerelease);
  if (!latest) process.exit(22);
  writeOut(JSON.stringify(latest));
  process.exit(0);
}
if (url.includes('/releases?per_page=100')) {
  writeOut(JSON.stringify(releases));
  process.exit(0);
}
if (url.includes('/releases/download/')) {
  const bytes = fs.readFileSync(process.env.AH_BINARY);
  if (url.endsWith('.sha256')) {
    writeOut(crypto.createHash('sha256').update(bytes).digest('hex') + '  agenthub\\n');
  } else {
    writeOut(bytes);
  }
  process.exit(0);
}
process.exit(2);
`,
  { mode: 0o755 },
);

try {
  const env = { ...process.env, HOME: home, PATH: bin + path.delimiter + process.env.PATH, AH_BINARY: binary };
  // Invalid AGENTHUB_CHANNEL must fail explicitly with exit code 2.
  assert.throws(
    () => execFileSync("sh", [installer], { env: { ...env, AGENTHUB_CHANNEL: "beta" }, stdio: "pipe" }),
    /Invalid AGENTHUB_CHANNEL/,
  );
  // Stable channel must refuse prerelease-only lists instead of silently installing a prerelease.
  const preOnly = JSON.stringify([{ tag_name: "agent-hub-" + "b".repeat(40), draft: false, prerelease: true }]);
  assert.throws(
    () => execFileSync("sh", [installer], { env: { ...env, AH_RELEASES: preOnly }, stdio: "pipe" }),
    /AGENTHUB_CHANNEL=preview/,
  );
  // Explicit preview channel installs the prerelease and records channel/tag metadata without leaving staging dirs.
  execFileSync("sh", [installer], {
    env: { ...env, AH_RELEASES: preOnly, AGENTHUB_CHANNEL: "preview", GITHUB_TOKEN: "test-token-value" },
    stdio: "inherit",
  });
  const installed = path.join(home, ".local/bin/agent-hub");
  assert.equal(hash(fs.readFileSync(installed)), hash(fs.readFileSync(binary)));
  const previewLast = JSON.parse(fs.readFileSync(path.join(home, ".agenthub/.state/updater/last.json"), "utf8"));
  assert.equal(previewLast.channel, "preview");
  assert.equal(previewLast.tag, "agent-hub-" + "b".repeat(40));
  assert.equal(
    fs.readdirSync(path.join(home, ".local/bin")).some((n) => n.startsWith(".agenthub-install.")),
    false,
  );
  // Default stable channel installs stable releases, updates channel/tag metadata on same-hash promotion, and cleans up updater pending state.
  execFileSync("sh", [installer], { env, stdio: "inherit" });
  assert.equal(hash(fs.readFileSync(installed)), hash(fs.readFileSync(binary)));
  const stableLast = JSON.parse(fs.readFileSync(path.join(home, ".agenthub/.state/updater/last.json"), "utf8"));
  assert.equal(stableLast.channel, "stable");
  assert.equal(stableLast.tag, "agent-hub-" + "a".repeat(40));
  assert.match(execFileSync(installed, ["version"], { env }).toString(), /^agent-hub /);
  execFileSync("sh", [installer], { env, stdio: "inherit" });
  assert.equal(fs.existsSync(path.join(home, ".agenthub/.state/updater/pending.json")), false);
  // SHA-256 Git repositories publish 64-hex commit tags; verify installer & self-install accept them cleanly.
  const sha256Tag = "agent-hub-" + "f".repeat(64);
  execFileSync("sh", [installer], {
    env: { ...env, AH_RELEASES: JSON.stringify([{ tag_name: sha256Tag, draft: false, prerelease: false }]) },
    stdio: "inherit",
  });
  const sha256Last = JSON.parse(fs.readFileSync(path.join(home, ".agenthub/.state/updater/last.json"), "utf8"));
  assert.equal(sha256Last.channel, "stable");
  assert.equal(sha256Last.tag, sha256Tag);
  // An older published binary (including one that prints an unknown-command error to stderr) must be refused as legacy protocol.
  const old = path.join(base, "old-agenthub");
  fs.writeFileSync(
    old,
    '#!/bin/sh\nif [ "$1" = version ]; then echo "agenthub 0.1.0"; exit 0; fi\necho "ERROR: Unknown command: $1" >&2\nexit 2\n',
    { mode: 0o755 },
  );
  assert.throws(
    () => execFileSync("sh", [installer], { env: { ...env, AH_BINARY: old }, stdio: "pipe" }),
    /predates the supported bootstrap protocol/,
  );
  assert.equal(hash(fs.readFileSync(installed)), hash(fs.readFileSync(binary)));
  // A binary that fails to execute with stderr (e.g. loader/glibc/noexec error) surfaces its diagnostic instead of legacy-protocol text.
  const broken = path.join(base, "broken-agenthub");
  fs.writeFileSync(broken, '#!/bin/sh\necho "GLIBC_2.39 not found" >&2\nexit 127\n', { mode: 0o755 });
  assert.throws(
    () => execFileSync("sh", [installer], { env: { ...env, AH_BINARY: broken }, stdio: "pipe" }),
    /GLIBC_2\.39 not found/,
  );
  assert.equal(hash(fs.readFileSync(installed)), hash(fs.readFileSync(binary)));
  console.log("Compiled installer smoke passed, including curl HTTPS download, channel gating, and incompatible release rejection.");
} finally {
  fs.rmSync(base, { recursive: true, force: true });
}
