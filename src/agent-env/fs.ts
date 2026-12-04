import fs from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { hash, json, object, PRUNABLE_MANAGED_DIR_RE, relative, requireThat } from "./model.ts";

export type FileSnapshot = { kind: "file"; data: string; mode: number };
export type LinkSnapshot = { kind: "link"; target: string };
export type Snapshot = FileSnapshot | LinkSnapshot | null;
export type Op = { path: string; before: Snapshot; after: Snapshot };

const MAX_BACKUPS = 20;

const processCleanups = new Set<() => void>();
let signalHandlersAttached = false;

function handleFatalSignal(exitCode: number): void {
  runProcessCleanups();
  process.exit(exitCode);
}

const onProcessSigInt = () => handleFatalSignal(130);
const onProcessSigTerm = () => handleFatalSignal(143);

function syncSignalHandlers(): void {
  if (processCleanups.size > 0 && !signalHandlersAttached) {
    signalHandlersAttached = true;
    process.once("SIGINT", onProcessSigInt);
    process.once("SIGTERM", onProcessSigTerm);
  } else if (processCleanups.size === 0 && signalHandlersAttached) {
    signalHandlersAttached = false;
    process.off("SIGINT", onProcessSigInt);
    process.off("SIGTERM", onProcessSigTerm);
  }
}

export function registerProcessCleanup(fn: () => void): () => void {
  processCleanups.add(fn);
  syncSignalHandlers();
  return () => {
    processCleanups.delete(fn);
    syncSignalHandlers();
  };
}

export function runProcessCleanups(): void {
  for (const fn of [...processCleanups].reverse()) {
    processCleanups.delete(fn);
    try {
      fn();
    } catch {
      // Best-effort cleanup during fatal signal shutdown.
    }
  }
  syncSignalHandlers();
}

export function lstat(p: string): fs.Stats | null {
  try {
    return fs.lstatSync(p);
  } catch (e: unknown) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") return null;
    throw e;
  }
}

export function resolveRealish(targetPath: string): string {
  const abs = path.resolve(targetPath);
  try {
    return fs.realpathSync(abs);
  } catch {
    const parent = path.dirname(abs);
    if (parent === abs) return abs;
    return path.join(resolveRealish(parent), path.basename(abs));
  }
}

export function samePath(a: string, b: string): boolean {
  return resolveRealish(a) === resolveRealish(b);
}

export function safe(root: string, rel: string): string {
  relative(rel);
  const pieces = rel.split("/");
  let p = root;
  for (const part of pieces.slice(0, -1)) {
    p = path.join(p, part);
    const st = lstat(p);
    requireThat(!st || (st.isDirectory() && !st.isSymbolicLink()), "Unsafe parent: " + p);
  }
  return path.join(root, rel);
}

export function parseJsonFile<T = unknown>(raw: string, filePath: string): T {
  try {
    return JSON.parse(raw) as T;
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    throw new Error(`Invalid JSON in ${filePath}: ${msg}`);
  }
}

export function readJson<T = unknown>(root: string, rel: string, fallback: T): T {
  const p = safe(root, rel);
  const st = lstat(p);
  if (!st) return fallback;
  requireThat(st.isFile() && !st.isSymbolicLink(), "Not a regular JSON file: " + p);
  return parseJsonFile<T>(fs.readFileSync(p, "utf8"), p);
}

export function snapshot(root: string, rel: string): Snapshot {
  const p = safe(root, rel);
  const st = lstat(p);
  if (!st) return null;
  if (st.isSymbolicLink()) return { kind: "link", target: fs.readlinkSync(p) };
  requireThat(st.isFile(), "Refusing to replace non-file: " + p);
  return { kind: "file", data: fs.readFileSync(p).toString("base64"), mode: st.mode & 0o777 };
}

export const file = (data: string | Buffer, mode = 0o644): FileSnapshot => ({
  kind: "file",
  data: Buffer.from(data).toString("base64"),
  mode,
});

export const link = (target: string): LinkSnapshot => ({ kind: "link", target });

export function content(s: Snapshot): Buffer {
  requireThat(s?.kind === "file", "Expected regular file");
  return Buffer.from(s.data, "base64");
}

export function fingerprint(s: Snapshot): string | null {
  if (s === null) return null;
  return s.kind === "link" ? hash("link\0" + s.target) : hash("file\0" + s.mode + "\0" + s.data);
}

export const same = (a: Snapshot, b: Snapshot): boolean => fingerprint(a) === fingerprint(b);

function pruneEmptyManagedParents(root: string, rel: string): void {
  let dir = path.posix.dirname(rel);
  while (dir && dir !== "." && PRUNABLE_MANAGED_DIR_RE.test(dir)) {
    const abs = safe(root, dir);
    const st = lstat(abs);
    if (!st || !st.isDirectory() || st.isSymbolicLink()) break;
    if (fs.readdirSync(abs).length > 0) break;
    try {
      fs.rmdirSync(abs);
    } catch (e: unknown) {
      const code = (e as NodeJS.ErrnoException).code;
      if (code === "ENOTEMPTY" || code === "EEXIST" || code === "ENOENT") break;
      throw e;
    }
    dir = path.posix.dirname(dir);
  }
}

export function writeFileAtomic(root: string, rel: string, data: Buffer, mode = 0o644, dirMode?: number): void {
  const p = safe(root, rel);
  fs.mkdirSync(path.dirname(p), { recursive: true, ...(dirMode !== undefined ? { mode: dirMode } : {}) });
  safe(root, rel);
  const tmp = path.join(path.dirname(p), ".agent-env-" + randomUUID());
  try {
    const fd = fs.openSync(tmp, "wx", mode);
    try {
      fs.writeFileSync(fd, data);
      fs.fchmodSync(fd, mode);
      fs.fsyncSync(fd);
    } finally {
      fs.closeSync(fd);
    }
    fs.renameSync(tmp, p);
  } finally {
    if (lstat(tmp)) fs.unlinkSync(tmp);
  }
}

export function replace(root: string, rel: string, s: Snapshot, dirMode?: number): void {
  const p = safe(root, rel);
  if (s === null) {
    if (lstat(p)) fs.unlinkSync(p);
    pruneEmptyManagedParents(root, rel);
    return;
  }
  if (s.kind === "file") {
    writeFileAtomic(root, rel, Buffer.from(s.data, "base64"), s.mode, dirMode);
    return;
  }
  fs.mkdirSync(path.dirname(p), { recursive: true, ...(dirMode !== undefined ? { mode: dirMode } : {}) });
  safe(root, rel);
  const tmp = path.join(path.dirname(p), ".agent-env-" + randomUUID());
  try {
    fs.symlinkSync(s.target, tmp);
    fs.renameSync(tmp, p);
  } finally {
    if (lstat(tmp)) fs.unlinkSync(tmp);
  }
}

export function privateJson(root: string, rel: string, data: unknown): void {
  replace(root, rel, file(json(data), 0o600), 0o700);
}

export function ensureDir(root: string, rel: string): void {
  const p = safe(root, rel);
  const st = lstat(p);
  requireThat(!st || (st.isDirectory() && !st.isSymbolicLink()), "Unsafe state directory: " + p);
  fs.mkdirSync(p, { recursive: true, mode: 0o700 });
}

export function checkPending(root: string, state: string): void {
  requireThat(
    !lstat(safe(root, state + "/pending.json")),
    "Pending file transaction; run agent-env recover (or agent-env machine recover)",
  );
}

function isPidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (e: unknown) {
    return (e as NodeJS.ErrnoException).code === "EPERM";
  }
}

export function describePidFile(pidPath: string): string {
  const st = lstat(pidPath);
  if (!st?.isFile()) return "no PID recorded";
  let raw: string;
  try {
    raw = fs.readFileSync(pidPath, "utf8").trim();
  } catch (e: unknown) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") return "lock released concurrently";
    throw e;
  }
  const pid = Number(raw);
  if (!Number.isInteger(pid) || pid <= 0) return `unreadable PID '${raw}'`;
  return isPidAlive(pid) ? `PID ${pid} appears active` : `PID ${pid} is not running (likely stale)`;
}

export function withLock<T>(root: string, state: string, fn: () => T): T {
  ensureDir(root, state);
  const dir = safe(root, state + "/lock");
  try {
    fs.mkdirSync(dir, { mode: 0o700 });
  } catch (e: unknown) {
    if ((e as NodeJS.ErrnoException).code === "EEXIST") {
      throw new Error(
        `AgentEnv lock exists: ${dir} (${describePidFile(path.join(dir, "pid"))}). Verify no process is active before removing a stale lock.`,
      );
    }
    throw e;
  }
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    fs.rmSync(path.join(dir, "pid"), { force: true });
    try {
      fs.rmdirSync(dir);
    } catch {
      // Ignore if already removed.
    }
  };
  const unregisterCleanup = registerProcessCleanup(release);
  try {
    fs.writeFileSync(path.join(dir, "pid"), String(process.pid), { mode: 0o600, flag: "wx" });
    return fn();
  } finally {
    unregisterCleanup();
    release();
  }
}

export function assertSnapshots(root: string, observations: Record<string, Snapshot>): void {
  for (const [p, expected] of Object.entries(observations)) {
    requireThat(
      same(snapshot(root, p), expected),
      "Changed since observation; retry without overwriting edits: " + p,
    );
  }
}

function pruneBackups(root: string, state: string): void {
  const dir = safe(root, state + "/backups");
  const st = lstat(dir);
  if (!st?.isDirectory() || st.isSymbolicLink()) return;
  const entries = fs
    .readdirSync(dir)
    .filter((name) => name.endsWith(".json"))
    .map((name) => {
      const full = path.join(dir, name);
      const stat = lstat(full);
      return stat?.isFile() ? { full, mtimeMs: stat.mtimeMs } : null;
    })
    .filter((item): item is { full: string; mtimeMs: number } => item !== null)
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
  for (const stale of entries.slice(MAX_BACKUPS)) {
    fs.rmSync(stale.full, { force: true });
  }
}

export function transaction(
  root: string,
  state: string,
  ops: Op[],
  observations: Record<string, Snapshot> = {},
  verify: () => void = () => {},
): void {
  assertSnapshots(root, observations);
  checkPending(root, state);
  for (const o of ops) {
    requireThat(same(snapshot(root, o.path), o.before), "Changed since planning: " + o.path);
  }
  const changes = ops.filter((o) => !same(o.before, o.after));
  if (!changes.length) {
    verify();
    return;
  }
  requireThat(new Set(changes.map((o) => o.path)).size === changes.length, "Duplicate transaction paths");
  privateJson(root, state + "/pending.json", { schema: 1, root, operations: changes });
  // Wrap both the apply loop and post-apply verify so mid-apply failures roll back automatically.
  try {
    for (const o of changes) {
      requireThat(same(snapshot(root, o.path), o.before), "Concurrent edit: " + o.path);
      replace(root, o.path, o.after);
      requireThat(same(snapshot(root, o.path), o.after), "Verification failed: " + o.path);
    }
    for (const o of changes) {
      requireThat(same(snapshot(root, o.path), o.after), "Changed during apply: " + o.path);
    }
    const finalExpected: Record<string, Snapshot> = { ...observations };
    for (const o of ops) finalExpected[o.path] = o.after;
    assertSnapshots(root, finalExpected);
    verify();
  } catch (e: unknown) {
    const errMsg = e instanceof Error ? e.message : String(e);
    try {
      recover(root, state);
    } catch (recovery: unknown) {
      const recMsg = recovery instanceof Error ? recovery.message : String(recovery);
      throw new Error(`${errMsg}; rollback blocked: ${recMsg}; preserve the pending journal`);
    }
    throw new Error(`${errMsg}; file transaction rolled back`);
  }
  ensureDir(root, state + "/backups");
  fs.renameSync(
    safe(root, state + "/pending.json"),
    safe(root, state + "/backups/" + randomUUID() + ".json"),
  );
  pruneBackups(root, state);
}

function isValidSnapshot(s: unknown): s is Snapshot {
  if (s === null) return true;
  if (!object(s)) return false;
  if (s.kind === "file") {
    return typeof s.data === "string" && typeof s.mode === "number" && Number.isInteger(s.mode) && s.mode >= 0 && s.mode <= 0o777;
  }
  if (s.kind === "link") {
    return typeof s.target === "string" && s.target.length > 0;
  }
  return false;
}

function isValidOp(o: unknown): o is Op {
  return object(o) && typeof o.path === "string" && isValidSnapshot(o.before) && isValidSnapshot(o.after);
}

export function recover(root: string, state: string): void {
  const j = readJson<{ schema?: unknown; root?: unknown; operations?: unknown } | null>(
    root,
    state + "/pending.json",
    null,
  );
  requireThat(
    object(j) &&
      j.schema === 1 &&
      typeof j.root === "string" &&
      samePath(j.root, root) &&
      Array.isArray(j.operations),
    "No matching pending transaction",
  );
  const ops: Op[] = [];
  for (const rawOp of j.operations) {
    requireThat(isValidOp(rawOp), "Invalid pending transaction operation record");
    relative(rawOp.path);
    ops.push(rawOp);
  }
  const blocked: Op[] = [];
  const revertible: Op[] = [];
  for (const o of ops) {
    let actual: Snapshot;
    try {
      actual = snapshot(root, o.path);
    } catch {
      // If a path was externally replaced by a directory or symlinked parent, mark it blocked so safe ops still roll back.
      blocked.push(o);
      continue;
    }
    if (same(actual, o.after)) {
      revertible.push(o);
    } else if (!same(actual, o.before)) {
      blocked.push(o);
    }
  }
  // Safely revert any operations AgentEnv already applied without touching externally edited paths.
  let reverted = 0;
  for (const o of [...revertible].reverse()) {
    if (same(snapshot(root, o.path), o.after)) {
      replace(root, o.path, o.before);
      reverted++;
    }
  }
  if (blocked.length > 0) {
    privateJson(root, state + "/pending.json", { schema: 1, root, operations: blocked });
    const paths = blocked.map((o) => o.path).join(", ");
    const suffix = reverted > 0 ? ` (reverted ${reverted} safe operation(s); remaining external edits preserved)` : "";
    throw new Error(`External edit blocks recovery: ${paths}${suffix}`);
  }
  ensureDir(root, state + "/backups");
  fs.renameSync(
    safe(root, state + "/pending.json"),
    safe(root, state + "/backups/" + randomUUID() + "-recovered.json"),
  );
  pruneBackups(root, state);
}
