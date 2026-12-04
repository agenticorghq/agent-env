import fs from "node:fs";
import path from "node:path";
import { randomUUID } from "node:crypto";
import { requireThat } from "./model.ts";
import { describePidFile, lstat, registerProcessCleanup } from "./fs.ts";
import { repoGit } from "./sources.ts";

function ignorePattern(p: string): string {
  return "/" + p.replace(/[\\*?[\]#! ]/g, (m) => "\\" + m);
}

const localIgnores = [
  "/.agents/.state/",
  "/.agents/.local/",
  "/.agents/env.local.json",
  "/.claude/settings.local.json",
  "**/.agents/skills/agent-env-local-*",
  "**/.claude/skills/agent-env-local-*",
  "/.agents/plugins/agent-env-local-*",
];

export function ensureIgnored(
  root: string,
  localManifestPath: string,
  localPaths: string[],
  sharedPaths: string[],
  oldLocalPaths: string[],
): void {
  const externalLocalPaths = localPaths.filter((p) => !p.startsWith(".agents/.local/"));
  const tracked = repoGit(
    [
      "ls-files",
      "-z",
      "--",
      ".agents/.state",
      ".agents/.local",
      localManifestPath,
      ".claude/settings.local.json",
      ...externalLocalPaths,
    ],
    root,
  )
    .toString()
    .split("\0")
    .filter(Boolean);
  requireThat(!tracked.length, "Local-only path is tracked in Git: " + tracked.slice(0, 5).join(", "));
  const absolute = path.resolve(root, repoGit(["rev-parse", "--git-path", "info/exclude"], root).toString().trim());
  fs.mkdirSync(path.dirname(absolute), { recursive: true });
  const lock = absolute + ".agent-env.lock";
  let fd: number;
  try {
    fd = fs.openSync(lock, "wx", 0o600);
  } catch (e: unknown) {
    if ((e as NodeJS.ErrnoException).code === "EEXIST") {
      throw new Error(
        `Git exclusion update is locked (${describePidFile(lock)}); inspect ${lock} before retrying`,
      );
    }
    throw e;
  }
  let released = false;
  const release = () => {
    if (released) return;
    released = true;
    try {
      fs.closeSync(fd);
    } catch {
      // Ignore if already closed.
    }
    fs.rmSync(lock, { force: true });
  };
  const unregisterCleanup = registerProcessCleanup(release);
  try {
    fs.writeFileSync(fd, String(process.pid));
    // Re-check exclude file type/symlink safety under the lock to close concurrent races.
    const st = lstat(absolute);
    requireThat(!st || (st.isFile() && !st.isSymbolicLink()), "Unsafe Git exclude file");
    const original = st ? fs.readFileSync(absolute, "utf8") : "";
    let text = original;
    // Retire only exact old AgentEnv-generated file exclusions known from this worktree's receipts.
    const old = new Set(
      oldLocalPaths
        .filter((p) => !p.startsWith(".agents/.local/") && !p.includes("/agent-env-local-"))
        .map(ignorePattern),
    );
    let managed = false;
    text = text
      .split(/\r?\n/)
      .filter((line) => {
        if (line === "# AgentEnv machine-local files") {
          managed = true;
          return true;
        }
        if (line.startsWith("#") && line !== "# AgentEnv machine-local files") managed = false;
        return !(managed && old.has(line));
      })
      .join("\n");
    const lines = new Set(text.split(/\r?\n/));
    const additions = localIgnores.filter((p) => !lines.has(p));
    const next =
      text +
      (text && !text.endsWith("\n") ? "\n" : "") +
      (additions.length
        ? (text ? "\n" : "") + "# AgentEnv reserved local namespaces\n" + additions.join("\n") + "\n"
        : "");
    // Refuse any surviving exclusion that hides shared output (retired AgentEnv entries were already stripped above).
    const stale = sharedPaths.filter((p) => lines.has(ignorePattern(p)));
    requireThat(
      !stale.length,
      "Shared output is hidden by a legacy per-file Git exclusion. Remove that exclusion explicitly: " +
        stale.slice(0, 5).join(", "),
    );
    if (!st || next !== original) {
      fs.mkdirSync(path.dirname(absolute), { recursive: true });
      const temp = absolute + ".agent-env-" + randomUUID();
      const targetMode = st ? st.mode & 0o777 : 0o600;
      try {
        requireThat(
          (lstat(absolute) ? fs.readFileSync(absolute, "utf8") : "") === original,
          "Git exclusions changed during planning",
        );
        const tfd = fs.openSync(temp, "wx", targetMode);
        try {
          fs.fchmodSync(tfd, targetMode);
          fs.writeFileSync(tfd, next, "utf8");
          fs.fsyncSync(tfd);
        } finally {
          fs.closeSync(tfd);
        }
        fs.renameSync(temp, absolute);
      } finally {
        if (lstat(temp)) fs.unlinkSync(temp);
      }
    }
  } finally {
    unregisterCleanup();
    release();
  }
}
