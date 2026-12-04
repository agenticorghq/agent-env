import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createHash, randomUUID } from "node:crypto";
import { hash, object, requireThat } from "./model.ts";
import { lstat, privateJson, readJson, registerProcessCleanup, replace, safe, withLock, writeFileAtomic } from "./fs.ts";
import { available, command } from "./exec.ts";

const binaryPath = ".local/bin/agent-env";
const previousPath = binaryPath + ".previous";
const updateState = ".agent-env/.state/updater";
const journalPath = updateState + "/pending.json";
const RELEASE_REPO = "agenticorghq/agent-env";
export const RELEASE_TAG_RE = /^(?:v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-(?:[0-9a-f]{40}|[0-9a-f]{64}))$/;

export type Probe = (binary: string, root: string) => void;
export type ActivationMetadata = { channel?: "stable" | "preview"; tag?: string };

type BinaryMeta = { hash: string; mode: number } | null;

export function hashFile(filePath: string): string {
  const hasher = createHash("sha256");
  const fd = fs.openSync(filePath, "r");
  const buf = Buffer.allocUnsafe(1024 * 1024);
  try {
    let bytesRead: number;
    while ((bytesRead = fs.readSync(fd, buf, 0, buf.length, null)) > 0) {
      hasher.update(bytesRead === buf.length ? buf : buf.subarray(0, bytesRead));
    }
  } finally {
    fs.closeSync(fd);
  }
  return hasher.digest("hex");
}

function inspectBinary(root: string, rel: string, label: string): BinaryMeta {
  const p = safe(root, rel);
  const st = lstat(p);
  if (!st) return null;
  requireThat(st.isFile() && !st.isSymbolicLink(), label);
  return { hash: hashFile(p), mode: st.mode & 0o777 };
}

function copyFileAtomic(srcAbs: string, root: string, toRel: string, mode?: number): void {
  const dst = safe(root, toRel);
  const srcStat = lstat(srcAbs);
  requireThat(srcStat?.isFile() && !srcStat.isSymbolicLink(), "Unsafe binary source: " + srcAbs);
  const targetMode = mode ?? (srcStat!.mode & 0o777);
  fs.mkdirSync(path.dirname(dst), { recursive: true });
  safe(root, toRel);
  const tmp = path.join(path.dirname(dst), ".agent-env-bin-" + randomUUID());
  try {
    fs.copyFileSync(srcAbs, tmp, fs.constants.COPYFILE_EXCL);
    // Ensure owner-writable before opening "r+" for fsync (handles 0o555 read-only source binaries).
    fs.chmodSync(tmp, 0o600);
    const fd = fs.openSync(tmp, "r+");
    try {
      fs.fsyncSync(fd);
    } finally {
      fs.closeSync(fd);
    }
    fs.chmodSync(tmp, targetMode);
    fs.renameSync(tmp, dst);
  } finally {
    if (lstat(tmp)) fs.unlinkSync(tmp);
  }
}

export function probeExecutable(binary: string, root: string): void {
  const version = command([binary, "version"], root, { timeout: 30_000 }).toString().trim();
  requireThat(/^agent-env\s+\S+/.test(version), "Candidate did not identify itself as agent-env");
  const help = command([binary, "--help"], root, { timeout: 30_000 }).toString();
  requireThat(help.includes("agent-env") && help.includes("apply"), "Candidate failed its basic CLI startup check");
}

function finishInterrupted(root: string, probe: Probe): void {
  const j = readJson<{
    schema?: unknown;
    candidateHash?: unknown;
    previousHash?: unknown;
    channel?: unknown;
    tag?: unknown;
  } | null>(root, journalPath, null);
  if (!j) return;
  requireThat(
    j.schema === 1 &&
      typeof j.candidateHash === "string" &&
      /^[0-9a-f]{64}$/.test(j.candidateHash) &&
      (j.previousHash === null || (typeof j.previousHash === "string" && /^[0-9a-f]{64}$/.test(j.previousHash))),
    "Invalid update recovery journal",
  );
  const active = inspectBinary(root, binaryPath, "Unsafe active executable during recovery");
  const backup = inspectBinary(root, previousPath, "Unsafe backup executable during recovery");
  const currentHash = active?.hash ?? null;
  requireThat(
    currentHash === j.candidateHash || currentHash === j.previousHash,
    "Executable changed outside AgentEnv; update recovery blocked",
  );
  if (currentHash === j.candidateHash) {
    try {
      probe(safe(root, binaryPath), root);
    } catch (error) {
      requireThat(
        j.previousHash === null || (backup !== null && backup.hash === j.previousHash),
        "Candidate startup failed and a verified previous executable is unavailable",
      );
      if (j.previousHash === null) replace(root, binaryPath, null);
      else copyFileAtomic(safe(root, previousPath), root, binaryPath);
      replace(root, journalPath, null);
      throw error;
    }
    // Persist last.json (including channel/tag) so rollback and channel-switch notices stay valid after recovery.
    privateJson(root, updateState + "/last.json", {
      schema: 1,
      candidateHash: j.candidateHash,
      previousHash: j.previousHash,
      ...(j.channel === "stable" || j.channel === "preview" ? { channel: j.channel } : {}),
      ...(typeof j.tag === "string" && RELEASE_TAG_RE.test(j.tag) ? { tag: j.tag } : {}),
    });
  }
  replace(root, journalPath, null);
}

function syncActivationMetadata(root: string, expectedHash: string, meta?: ActivationMetadata): void {
  if (!meta?.channel && !meta?.tag) return;
  const existing = readJson<{
    schema?: number;
    candidateHash?: string;
    previousHash?: string | null;
    channel?: string;
    tag?: string;
  } | null>(root, updateState + "/last.json", null);
  const nextChannel = meta.channel ?? existing?.channel;
  const nextTag = meta.tag ?? existing?.tag;
  if (
    existing?.schema === 1 &&
    existing.candidateHash === expectedHash &&
    (existing.channel !== nextChannel || existing.tag !== nextTag)
  ) {
    privateJson(root, updateState + "/last.json", {
      ...existing,
      ...(nextChannel ? { channel: nextChannel } : {}),
      ...(nextTag ? { tag: nextTag } : {}),
    });
  }
}

function activateStaged(
  root: string,
  expectedHash: string,
  stageWriter: (stageRel: string) => void,
  probe: Probe,
  meta?: ActivationMetadata,
): boolean {
  return withLock(root, updateState, () => {
    finishInterrupted(root, probe);
    const before = inspectBinary(root, binaryPath, "Refusing an unsafe executable destination");
    if (before && before.hash === expectedHash && (before.mode & 0o100)) {
      try {
        probe(safe(root, binaryPath), root);
        syncActivationMetadata(root, expectedHash, meta);
        return false;
      } catch {
        // Re-stage and probe before repair.
      }
    }
    const stage = ".local/bin/.agent-env-candidate-" + randomUUID();
    try {
      stageWriter(stage);
      // Re-hash the staged binary inside the lock to close any source-file TOCTOU window.
      requireThat(hashFile(safe(root, stage)) === expectedHash, "Staged candidate checksum mismatch");
      probe(safe(root, stage), root);
      const current = inspectBinary(root, binaryPath, "Refusing an unsafe executable destination");
      requireThat(
        current?.hash === before?.hash && current?.mode === before?.mode,
        "Executable changed while validating update",
      );
      if (before) copyFileAtomic(safe(root, binaryPath), root, previousPath, before.mode);
      privateJson(root, journalPath, {
        schema: 1,
        candidateHash: expectedHash,
        previousHash: before ? before.hash : null,
        ...(meta?.channel ? { channel: meta.channel } : {}),
        ...(meta?.tag ? { tag: meta.tag } : {}),
      });
      fs.renameSync(safe(root, stage), safe(root, binaryPath));
      try {
        probe(safe(root, binaryPath), root);
      } catch (error) {
        if (before) copyFileAtomic(safe(root, previousPath), root, binaryPath, before.mode);
        else replace(root, binaryPath, null);
        replace(root, journalPath, null);
        throw error;
      }
      privateJson(root, updateState + "/last.json", {
        schema: 1,
        candidateHash: expectedHash,
        previousHash: before ? before.hash : null,
        ...(meta?.channel ? { channel: meta.channel } : {}),
        ...(meta?.tag ? { tag: meta.tag } : {}),
      });
      replace(root, journalPath, null);
      return true;
    } finally {
      if (lstat(safe(root, stage))) replace(root, stage, null);
    }
  });
}

// Streaming file-based activation avoids buffering ~83–104 MB binaries in RAM.
export function activateCandidateFile(
  root: string,
  sourcePath: string,
  expectedHash: string,
  probe: Probe = probeExecutable,
  meta?: ActivationMetadata,
): boolean {
  const realSrc = fs.realpathSync(sourcePath);
  requireThat(/^[0-9a-f]{64}$/.test(expectedHash) && hashFile(realSrc) === expectedHash, "Release checksum mismatch");
  return activateStaged(root, expectedHash, (stage) => copyFileAtomic(realSrc, root, stage, 0o755), probe, meta);
}

// Buffer-based activation retained for unit tests and in-memory fixtures.
export function activateCandidate(
  root: string,
  bytes: Buffer,
  expectedHash: string,
  probe: Probe = probeExecutable,
): boolean {
  requireThat(/^[0-9a-f]{64}$/.test(expectedHash) && hash(bytes) === expectedHash, "Release checksum mismatch");
  return activateStaged(root, expectedHash, (stage) => writeFileAtomic(root, stage, bytes, 0o755), probe);
}

// Only invoked on a process-start error or explicit `agent-env machine rollback`.
export function restorePrevious(root: string, probe: Probe = probeExecutable): void {
  withLock(root, updateState, () => {
    finishInterrupted(root, probe);
    const last = readJson<{ schema?: unknown; candidateHash?: unknown; previousHash?: unknown } | null>(
      root,
      updateState + "/last.json",
      null,
    );
    requireThat(last?.schema === 1, "No previous executable activation metadata found");
    requireThat(
      typeof last.previousHash === "string" && /^[0-9a-f]{64}$/.test(last.previousHash),
      "No previous executable backup exists to roll back to",
    );
    const active = inspectBinary(root, binaryPath, "Unsafe active executable during rollback");
    const backup = inspectBinary(root, previousPath, "Unsafe backup executable during rollback");
    requireThat(
      active !== null && active.hash === last.candidateHash && backup !== null && backup.hash === last.previousHash,
      "Cannot safely restore the previous executable (active or backup hash mismatch)",
    );
    probe(safe(root, previousPath), root);
    copyFileAtomic(safe(root, previousPath), root, binaryPath, backup.mode);
    // Update last.json so a second rollback reports no further backup cleanly instead of a hash mismatch.
    privateJson(root, updateState + "/last.json", {
      schema: 1,
      candidateHash: last.previousHash,
      previousHash: null,
    });
  });
}

export function targetName(): string {
  const platform = process.platform;
  const arch = process.arch;
  requireThat(["linux", "darwin"].includes(platform) && ["x64", "arm64"].includes(arch), "Unsupported release platform");
  return `agent-env-${platform}-${arch}`;
}

export function resolveChannel(previewFlag = false, rawChannel = process.env.AGENT_ENV_CHANNEL): "stable" | "preview" {
  if (rawChannel !== undefined && rawChannel !== "" && rawChannel !== "stable" && rawChannel !== "preview") {
    throw new Error(`Invalid AGENT_ENV_CHANNEL '${rawChannel}'; expected 'stable' or 'preview'`);
  }
  return previewFlag || rawChannel === "preview" ? "preview" : "stable";
}

type ReleaseRecord = { tag_name?: unknown; draft?: unknown; prerelease?: unknown };

function pickReleaseTag(rawJson: string, includePreview: boolean): string {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch {
    return "";
  }
  const items: unknown[] = Array.isArray(parsed) ? parsed : object(parsed) ? [parsed] : [];
  for (const item of items) {
    if (!object(item)) continue;
    const r = item as ReleaseRecord;
    if (r.draft !== false) continue;
    if (!includePreview && r.prerelease !== false) continue;
    if (typeof r.tag_name === "string" && RELEASE_TAG_RE.test(r.tag_name)) {
      return r.tag_name;
    }
  }
  return "";
}

function writeCurlApiConfig(tmpDir: string): string {
  const cfgPath = path.join(tmpDir, "api.cfg");
  const lines = [
    'header = "Accept: application/vnd.github+json"',
    'header = "X-GitHub-Api-Version: 2022-11-28"',
    'header = "User-Agent: agent-env-updater"',
  ];
  const token = process.env.GITHUB_TOKEN || process.env.GH_TOKEN || "";
  if (token && !/[\r\n"\\]/.test(token)) {
    lines.push(`header = "Authorization: Bearer ${token}"`);
  }
  fs.writeFileSync(cfgPath, lines.join("\n") + "\n", { mode: 0o600 });
  return cfgPath;
}

export function refreshInstalled(
  root: string,
  includePreview = resolveChannel() === "preview",
  currentExecPath = process.execPath,
): boolean {
  // Development invocations do not replace the user's installed binary.
  const bin = path.join(root, ".local/bin/agent-env");
  const st = lstat(bin);
  if (!st?.isFile() || st.isSymbolicLink() || fs.realpathSync(currentExecPath) !== fs.realpathSync(bin)) {
    return false;
  }
  requireThat(
    available("curl"),
    "curl is required for release updates; use agent-env machine apply --no-refresh for offline application",
  );
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-release-"));
  const unregisterTmp = registerProcessCleanup(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const name = targetName();
  const channel: "stable" | "preview" = includePreview ? "preview" : "stable";
  try {
    const apiCfg = writeCurlApiConfig(tmp);
    let tag = "";
    // Fast path for stable releases: a single /releases/latest request avoids fetching the full release list.
    if (!includePreview) {
      try {
        const latestRaw = command(
          [
            "curl",
            "--proto",
            "=https",
            "--tlsv1.2",
            "-fsSL",
            "-K",
            apiCfg,
            `https://api.github.com/repos/${RELEASE_REPO}/releases/latest`,
          ],
          root,
        ).toString();
        tag = pickReleaseTag(latestRaw, false);
      } catch {
        // Fall through to release list if /releases/latest returns 404 or non-agent-env tag.
      }
    }
    if (!tag) {
      const listRaw = command(
        [
          "curl",
          "--proto",
          "=https",
          "--tlsv1.2",
          "-fsSL",
          "-K",
          apiCfg,
          `https://api.github.com/repos/${RELEASE_REPO}/releases?per_page=100`,
        ],
        root,
      ).toString();
      tag = pickReleaseTag(listRaw, includePreview);
    }
    requireThat(
      RELEASE_TAG_RE.test(tag),
      includePreview
        ? "No successfully built AgentEnv release is published yet"
        : "No stable AgentEnv release is published yet; pass --preview (or set AGENT_ENV_CHANNEL=preview) to use preview builds",
    );
    const baseUrl = `https://github.com/${RELEASE_REPO}/releases/download/${tag}`;
    // Fetch only the tiny checksum file first to avoid re-downloading ~83–104 MB when already up to date.
    const shaPath = path.join(tmp, name + ".sha256");
    command(["curl", "--proto", "=https", "--tlsv1.2", "-fsSL", "-o", shaPath, `${baseUrl}/${name}.sha256`], root);
    const expected = fs.readFileSync(shaPath, "utf8").trim().split(/\s+/)[0];
    requireThat(/^[a-f0-9]{64}$/.test(expected), "Release checksum mismatch");
    const hasPendingUpdate = Boolean(lstat(safe(root, ".agent-env/.state/updater/pending.json")));
    if (!hasPendingUpdate && (st.mode & 0o100) && hashFile(bin) === expected) {
      try {
        probeExecutable(bin, root);
        // Keep last.json channel/tag metadata current under the updater lock on same-hash channel promotion.
        withLock(root, updateState, () => syncActivationMetadata(root, expected, { channel, tag }));
        return false;
      } catch {
        // Fall through to download and repair if the installed executable fails startup probe.
      }
    }
    const priorMeta = readJson<{ channel?: string; tag?: string } | null>(root, updateState + "/last.json", null);
    if (priorMeta?.channel && priorMeta.channel !== channel) {
      console.log(`Notice: Switching AgentEnv release channel (${priorMeta.channel} -> ${channel}) to ${tag}.`);
    }
    console.log(`Downloading AgentEnv (${channel}: ${tag})...`);
    const downloadedPath = path.join(tmp, name);
    command(["curl", "--proto", "=https", "--tlsv1.2", "-fsSL", "-o", downloadedPath, `${baseUrl}/${name}`], root);
    return activateCandidateFile(root, downloadedPath, expected, probeExecutable, { channel, tag });
  } finally {
    unregisterTmp();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
}
