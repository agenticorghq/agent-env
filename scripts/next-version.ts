import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

export const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z][0-9A-Za-z.-]*))?$/;

export type BumpMode = "auto" | "patch" | "minor" | "major" | "rc";

export type ComputeVersionInput = {
  latestTag?: string | null;
  currentVersion: string;
  commits: string[];
  bump: BumpMode;
  prerelease?: boolean;
  customVersion?: string;
};

export type ComputeVersionResult = {
  previousTag: string | null;
  baseVersion: string;
  version: string;
  tag: string;
  prerelease: boolean;
  reason: string;
};

function parseSemver(raw: string): { major: number; minor: number; patch: number; pre: string | null } {
  const cleaned = raw.startsWith("v") ? raw.slice(1) : raw;
  const m = cleaned.match(SEMVER_RE);
  if (!m) throw new Error(`Invalid SemVer '${raw}'`);
  return { major: Number(m[1]), minor: Number(m[2]), patch: Number(m[3]), pre: m[4] ?? null };
}

function classifyCommits(commits: string[]): "breaking" | "feat" | "patch" {
  let level: "breaking" | "feat" | "patch" = "patch";
  for (const msg of commits) {
    const firstLine = msg.split(/\r?\n/, 1)[0] ?? "";
    if (/^[a-z][a-z0-9_-]*(?:\([^)]+\))?!:/.test(firstLine) || /^BREAKING[ -]CHANGE:/m.test(msg)) {
      return "breaking";
    }
    if (/^feat(?:\([^)]+\))?:/i.test(firstLine)) {
      level = "feat";
    }
  }
  return level;
}

function nextRcNumber(pre: string | null): number {
  if (!pre) return 1;
  const m = pre.match(/^rc\.(\d+)$/);
  return m ? Number(m[1]) + 1 : 1;
}

export function computeNextVersion(input: ComputeVersionInput): ComputeVersionResult {
  const previousTag = input.latestTag?.trim() || null;
  const baseRaw = previousTag ?? input.currentVersion;
  const parsed = parseSemver(baseRaw);

  if (input.customVersion?.trim()) {
    const custom = input.customVersion.trim().replace(/^v/, "");
    const customParsed = parseSemver(custom);
    const isPre = Boolean(customParsed.pre) || Boolean(input.prerelease);
    const finalVersion = customParsed.pre ? custom : isPre ? `${custom}-rc.1` : custom;
    return {
      previousTag,
      baseVersion: `${parsed.major}.${parsed.minor}.${parsed.patch}${parsed.pre ? "-" + parsed.pre : ""}`,
      version: finalVersion,
      tag: `v${finalVersion}`,
      prerelease: isPre,
      reason: `explicit custom version (${input.customVersion.trim()})`,
    };
  }

  const wantsPre = input.bump === "rc" || Boolean(input.prerelease);
  const currentCore = `${parsed.major}.${parsed.minor}.${parsed.patch}`;

  // Promoting an existing prerelease tag (e.g. v0.2.0-rc.2 -> v0.2.0) on auto + stable.
  if (previousTag && parsed.pre && input.bump === "auto" && !wantsPre) {
    return {
      previousTag,
      baseVersion: `${currentCore}-${parsed.pre}`,
      version: currentCore,
      tag: `v${currentCore}`,
      prerelease: false,
      reason: `promote prerelease ${previousTag} to stable v${currentCore}`,
    };
  }

  // Incrementing an existing prerelease tag (e.g. v0.2.0-rc.1 -> v0.2.0-rc.2).
  if (previousTag && parsed.pre && (input.bump === "rc" || (input.bump === "auto" && wantsPre))) {
    const rc = nextRcNumber(parsed.pre);
    const next = `${currentCore}-rc.${rc}`;
    return {
      previousTag,
      baseVersion: `${currentCore}-${parsed.pre}`,
      version: next,
      tag: `v${next}`,
      prerelease: true,
      reason: `increment prerelease from ${previousTag} to v${next}`,
    };
  }

  let effectiveBump: "major" | "minor" | "patch";
  let reason: string;

  if (input.bump === "major" || input.bump === "minor" || input.bump === "patch") {
    effectiveBump = input.bump;
    reason = `explicit ${input.bump} bump`;
  } else {
    const commitLevel = classifyCommits(input.commits);
    if (commitLevel === "breaking") {
      // On 0.x.y, breaking changes bump minor to avoid unintentionally jumping to 1.0.0; use bump=major for 1.0.0.
      effectiveBump = parsed.major === 0 ? "minor" : "major";
      reason =
        parsed.major === 0
          ? "auto: breaking change on 0.x bumped minor (use bump=major for 1.0.0)"
          : "auto: breaking change detected";
    } else if (commitLevel === "feat") {
      effectiveBump = "minor";
      reason = "auto: feature commit(s) detected";
    } else {
      effectiveBump = "patch";
      reason = "auto: patch/maintenance commit(s)";
    }
  }

  let nextMajor = parsed.major;
  let nextMinor = parsed.minor;
  let nextPatch = parsed.patch;
  if (effectiveBump === "major") {
    nextMajor += 1;
    nextMinor = 0;
    nextPatch = 0;
  } else if (effectiveBump === "minor") {
    nextMinor += 1;
    nextPatch = 0;
  } else {
    nextPatch += 1;
  }

  const nextCore = `${nextMajor}.${nextMinor}.${nextPatch}`;
  const version = wantsPre ? `${nextCore}-rc.1` : nextCore;
  return {
    previousTag,
    baseVersion: `${currentCore}${parsed.pre ? "-" + parsed.pre : ""}`,
    version,
    tag: `v${version}`,
    prerelease: wantsPre,
    reason,
  };
}

function runGit(args: string[]): string {
  return execFileSync("git", args, { encoding: "utf8" }).trim();
}

function main(): void {
  const args = process.argv.slice(2);
  let bump: BumpMode = "auto";
  let prerelease = false;
  let customVersion = "";
  let currentVersion = "0.1.0";
  let latestTagOverride: string | undefined;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--bump") bump = (args[++i] || "auto") as BumpMode;
    else if (a === "--prerelease") prerelease = args[++i] === "true";
    else if (a === "--custom-version") customVersion = args[++i] || "";
    else if (a === "--current-version") currentVersion = args[++i] || "0.1.0";
    else if (a === "--latest-tag") latestTagOverride = args[++i] || "";
    else throw new Error(`Unknown argument: ${a}`);
  }

  if (!["auto", "patch", "minor", "major", "rc"].includes(bump)) {
    throw new Error(`Invalid --bump '${bump}'; expected auto, patch, minor, major, or rc`);
  }

  const latestTag =
    latestTagOverride !== undefined
      ? latestTagOverride || null
      : (runGit(["tag", "-l", "v*", "--sort=-v:refname"])
          .split(/\r?\n/)
          .map((t) => t.trim())
          .find((t) => SEMVER_RE.test(t.replace(/^v/, ""))) ?? null);

  const range = latestTag ? `${latestTag}..HEAD` : "HEAD";
  const rawLog = runGit(["log", range, "--format=%B%x1e", "--", ".", ":(exclude)Formula"]);
  const commits = rawLog
    .split("\x1e")
    .map((s) => s.trim())
    .filter(Boolean);

  const result = computeNextVersion({
    latestTag,
    currentVersion,
    commits,
    bump,
    prerelease,
    customVersion,
  });

  console.log(JSON.stringify({ ...result, commitCount: commits.length }, null, 2));
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main();
}
