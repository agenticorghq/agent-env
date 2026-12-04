import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  id,
  json,
  object,
  parseFrontmatter,
  relative,
  requireThat,
  revision,
  source,
  type GitSource,
  type NativePlugin,
  type Skill,
} from "./model.ts";
import { parseJsonFile, registerProcessCleanup } from "./fs.ts";
import { command } from "./exec.ts";

export type Blob = { data: Buffer; mode: number };
type TreeRow = { mode: string; type: string; oid: string; name: string };
export type GitUrlResolver = (repo: string) => string;

function protocolArgsFor(url: string): string[] {
  return url.startsWith("https://") ? ["-c", "protocol.allow=never", "-c", "protocol.https.allow=always"] : [];
}

function git(args: string[], cwd: string, input?: Buffer): Buffer {
  const env: NodeJS.ProcessEnv = Object.fromEntries(
    Object.entries(process.env).filter(([k]) => !k.startsWith("GIT_")),
  );
  Object.assign(env, {
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: os.devNull,
    GIT_TERMINAL_PROMPT: "0",
  });
  return command(
    ["git", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=" + os.devNull, ...args],
    cwd,
    { env, input },
  );
}

export function repoGit(args: string[], cwd: string): Buffer {
  return command(
    ["git", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=" + os.devNull, ...args],
    cwd,
  );
}

const defaultGitUrl: GitUrlResolver = (repo: string) => `https://github.com/${repo}.git`;

export function head(repo: string, resolveUrl: GitUrlResolver = defaultGitUrl): string {
  source(repo);
  const url = resolveUrl(repo);
  const out = git([...protocolArgsFor(url), "ls-remote", url, "HEAD"], os.tmpdir())
    .toString()
    .trim()
    .split(/\s+/);
  return revision(out[0]);
}

function replaceOutsideCodeFences(
  markdown: string,
  pattern: RegExp,
  replacer: (match: string, dep: string) => string,
): string {
  let fence: { char: string; len: number } | null = null;
  return markdown
    .split(/(?<=\n)/)
    .map((line) => {
      const m = line.match(/^[ \t]{0,3}(`{3,}|~{3,})/);
      if (m) {
        const marker = m[1];
        const rest = line.slice(m[0].length);
        if (!fence) {
          // CommonMark: backtick fence info strings cannot contain backticks (prevents inline ```code``` false positives).
          if (marker[0] === "`" && rest.includes("`")) {
            return line.replace(pattern, replacer);
          }
          fence = { char: marker[0], len: marker.length };
          return line;
        }
        if (marker[0] === fence.char && marker.length >= fence.len && /^[ \t]*\r?\n?$/.test(rest)) {
          fence = null;
          return line;
        }
      }
      return fence ? line : line.replace(pattern, replacer);
    })
    .join("");
}

export class Sources {
  private roots = new Map<string, string>();
  private base: string | null = null;
  private unregisterCleanup: (() => void) | null = null;
  private resolveUrl: GitUrlResolver;

  constructor(resolveUrl: GitUrlResolver = defaultGitUrl) {
    this.resolveUrl = resolveUrl;
  }

  getUrlResolver(): GitUrlResolver {
    return this.resolveUrl;
  }

  close(): void {
    this.unregisterCleanup?.();
    this.unregisterCleanup = null;
    if (this.base) {
      fs.rmSync(this.base, { recursive: true, force: true });
      this.base = null;
    }
    this.roots.clear();
  }

  private checkout(spec: { repo: string; revision: string }): string {
    source(spec.repo);
    revision(spec.revision);
    const k = spec.repo + "@" + spec.revision;
    if (this.roots.has(k)) return this.roots.get(k)!;
    if (!this.base) {
      this.base = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-source-"));
      const dir = this.base;
      this.unregisterCleanup = registerProcessCleanup(() => fs.rmSync(dir, { recursive: true, force: true }));
    }
    const root = fs.mkdtempSync(path.join(this.base, "git-"));
    const url = this.resolveUrl(spec.repo);
    git(["init", "-q", ...(spec.revision.length === 64 ? ["--object-format=sha256"] : [])], root);
    git([...protocolArgsFor(url), "fetch", "-q", "--depth=1", "--no-tags", url, spec.revision], root);
    requireThat(
      git(["rev-parse", "FETCH_HEAD^{commit}"], root).toString().trim() === spec.revision,
      "Git revision mismatch",
    );
    this.roots.set(k, root);
    return root;
  }

  private list(root: string, paths: string[], validateAllPaths = true): TreeRow[] {
    const raw = git(["ls-tree", "-r", "-z", "FETCH_HEAD", "--", ...paths], root).toString("utf8");
    return raw
      .split("\0")
      .filter(Boolean)
      .map((row) => {
        const tab = row.indexOf("\t");
        const [mode, type, oid] = row.slice(0, tab).split(" ");
        const name = row.slice(tab + 1);
        if (validateAllPaths) relative(name);
        return { mode, type, oid, name };
      });
  }

  private blobs(root: string, rows: TreeRow[]): Map<string, Blob> {
    if (!rows.length) return new Map<string, Blob>();
    requireThat(rows.length <= 30_000, "Too many source files");
    for (const r of rows) {
      requireThat(
        r.type === "blob" && ["100644", "100755"].includes(r.mode),
        "Links/submodules/special files rejected: " + r.name,
      );
    }
    const oidInput = Buffer.from(rows.map((r) => r.oid + "\n").join(""));
    // Pre-check total blob size before streaming raw object contents into memory.
    const sizes = git(["cat-file", "--batch-check=%(objecttype) %(objectsize)"], root, oidInput)
      .toString("utf8")
      .trim()
      .split(/\r?\n/);
    requireThat(sizes.length === rows.length, "Truncated Git blob metadata");
    let totalSize = 0;
    for (const line of sizes) {
      const [objType, rawBytes] = line.split(" ");
      const bytes = Number(rawBytes);
      requireThat(objType === "blob" && Number.isSafeInteger(bytes) && bytes >= 0, "Invalid Git blob metadata");
      totalSize += bytes;
      requireThat(totalSize <= 200_000_000, "Source content too large");
    }
    const out = git(["cat-file", "--batch"], root, oidInput);
    requireThat(out.length <= 200_000_000, "Source content too large");
    let offset = 0;
    const result = new Map<string, Blob>();
    for (const r of rows) {
      const end = out.indexOf(10, offset);
      requireThat(end >= offset, "Truncated Git blob");
      const [oid, type, rawSize] = out.subarray(offset, end).toString().split(" ");
      const size = Number(rawSize);
      requireThat(
        oid === r.oid &&
          type === "blob" &&
          Number.isSafeInteger(size) &&
          size >= 0 &&
          end + 1 + size < out.length,
        "Invalid Git blob",
      );
      result.set(r.name, {
        data: out.subarray(end + 1, end + 1 + size),
        mode: r.mode === "100755" ? 0o755 : 0o644,
      });
      offset = end + 2 + size;
    }
    requireThat(offset === out.length, "Unexpected Git blob output");
    return result;
  }

  tree(spec: { repo: string; revision: string }, subdir: string, includeLicenses = true): Map<string, Blob> {
    relative(subdir, true);
    const root = this.checkout(spec);
    const rows = this.list(root, subdir === "." ? ["."] : [subdir]);
    requireThat(rows.length > 0, "Missing pinned directory: " + subdir);
    const result = new Map<string, Blob>();
    for (const [name, b] of this.blobs(root, rows)) {
      if (subdir !== ".") {
        requireThat(name.startsWith(subdir + "/"), "Pinned source path must be a directory: " + subdir);
      }
      const rel = subdir === "." ? name : name.slice(subdir.length + 1);
      relative(rel);
      result.set(rel, b);
    }
    // Only copy top-level regular license/notice blobs; ignore symlinked or directory LICENSE/NOTICE entries.
    const license = includeLicenses
      ? this.list(root, ["LICENSE", "LICENSE.md", "LICENSE.txt", "NOTICE", "NOTICE.md"], false).filter(
          (r) => r.type === "blob" && ["100644", "100755"].includes(r.mode) && !r.name.includes("/"),
        )
      : [];
    for (const [n, b] of this.blobs(root, license)) {
      if (!result.has("UPSTREAM-" + n)) result.set("UPSTREAM-" + n, b);
    }
    return result;
  }

  // Verify a native cache against the actual plugin subtree at the approved marketplace commit.
  // Unsupported dynamic/remote sources are deliberately unverified, never guessed from a version string.
  plugin(spec: NativePlugin): Map<string, Blob> {
    const root = this.checkout(spec);
    const rows = this.list(root, [".claude-plugin/marketplace.json"]);
    requireThat(
      rows.length === 1 && rows[0].name === ".claude-plugin/marketplace.json",
      "Pinned marketplace descriptor missing",
    );
    const market = parseJsonFile<unknown>(
      this.blobs(root, rows).get(rows[0].name)!.data.toString(),
      ".claude-plugin/marketplace.json",
    );
    const [name, marketplace] = spec.id.split("@");
    requireThat(
      object(market) && market.name === marketplace && Array.isArray(market.plugins),
      "Pinned marketplace identity mismatch",
    );
    const matches = (market.plugins as unknown[]).filter(
      (p): p is Record<string, unknown> => object(p) && p.name === name,
    );
    requireThat(
      matches.length === 1 && typeof matches[0].source === "string" && matches[0].source.startsWith("./"),
      "Cannot verify this native plugin source: only pinned same-repository plugin directories are supported",
    );
    const folder = (matches[0].source as string).replace(/^\.\//, "").replace(/\/$/, "") || ".";
    relative(folder, true);
    const files = this.tree(spec, folder, false);
    const descriptor = files.get(".claude-plugin/plugin.json");
    if (descriptor) {
      const parsed = parseJsonFile<unknown>(descriptor.data.toString(), ".claude-plugin/plugin.json");
      requireThat(object(parsed) && parsed.name === name, "Pinned plugin identity mismatch");
    }
    return files;
  }

  skill(spec: Skill): Map<string, Blob> {
    const result: Map<string, Blob> = spec.git
      ? this.tree(spec.git, spec.git.path)
      : new Map(
          Object.entries(spec.files || {}).map(([p, c]) => [
            relative(p),
            { data: Buffer.from(c), mode: 0o644 },
          ]),
        );
    const s = result.get("SKILL.md");
    requireThat(s, "Missing SKILL.md: " + spec.name);
    const fm = parseFrontmatter(s.data.toString());
    requireThat(fm !== null, "Skill SKILL.md requires YAML frontmatter: " + spec.name);
    requireThat(fm.name === spec.name, "Upstream skill name mismatch: " + spec.name);
    if (spec.git) {
      const gitSpec: GitSource = spec.git;
      const visited = new Set<string>([spec.name]);
      const adapt = (prefix: string, entries: Map<string, Blob>) => {
        for (const [p, b] of entries) {
          const name = prefix + p;
          let data = b.data;
          if (p.endsWith(".md") && !p.startsWith("UPSTREAM-")) {
            // Case-sensitive lowercase skill identifier capture outside fenced code blocks prevents false matches on prose/examples.
            data = Buffer.from(
              replaceOutsideCodeFences(
                data.toString(),
                /(?:call|Call) the Skill tool with ["`“]([a-z0-9][a-z0-9_-]{0,95})["`”]/g,
                (m, rawDep: string) => {
                  const dep = id(rawDep);
                  if (dep === spec.name) return m;
                  if (!visited.has(dep)) {
                    visited.add(dep);
                    const root = this.checkout(gitSpec);
                    const matches = this.list(root, ["skills"], false).filter((r) =>
                      r.name.endsWith("/" + dep + "/SKILL.md"),
                    );
                    requireThat(matches.length === 1, "Unresolved helper: " + dep);
                    relative(matches[0].name);
                    const folder = path.posix.dirname(matches[0].name);
                    const children = this.tree(gitSpec, folder, false);
                    requireThat(!children.has("INSTRUCTIONS.md"), "Helper skill collides with INSTRUCTIONS.md: " + dep);
                    const renamed = new Map(
                      [...children].map(([n, v]) => [n === "SKILL.md" ? "INSTRUCTIONS.md" : n, v]),
                    );
                    adapt("references/_agent-env/" + dep + "/", renamed);
                  }
                  return (
                    "Read and follow references/_agent-env/" +
                    dep +
                    "/INSTRUCTIONS.md relative to the original skill's directory, only within this explicitly invoked workflow"
                  );
                },
              ),
            );
          }
          if (prefix) {
            requireThat(!result.has(name), "Helper reference path collision: " + name);
          }
          result.set(name, { data, mode: b.mode });
        }
      };
      adapt("", new Map(result));
      requireThat(!result.has("AGENTENV-PROVENANCE.json"), "Upstream skill collides with AGENTENV-PROVENANCE.json");
      result.set("AGENTENV-PROVENANCE.json", {
        data: Buffer.from(
          json({
            source: gitSpec,
            adaptation: "Manual invocation policy and private helper references where needed",
          }),
        ),
        mode: 0o644,
      });
    }
    if (spec.policy === "manual") {
      const raw = result.get("SKILL.md")!.data.toString();
      const parsed = parseFrontmatter(raw);
      requireThat(parsed !== null, "Manual skill requires frontmatter: " + spec.name);
      const header = parsed.header.replace(/^(disable-model-invocation|user-invocable):[^\r\n]*\r?\n?/gm, "");
      result.set("SKILL.md", {
        data: Buffer.from(
          "---\n" +
            header.trimEnd() +
            "\ndisable-model-invocation: true\nuser-invocable: true\n---\n" +
            parsed.body,
        ),
        mode: 0o644,
      });
      const yaml = result.get("agents/openai.yaml");
      if (yaml) {
        requireThat(!/^dependencies:/m.test(yaml.data.toString()), "Manual skill has unsupported Codex dependencies");
        requireThat(
          !result.has("agents/openai.upstream.yaml.txt"),
          "Upstream skill collides with agents/openai.upstream.yaml.txt",
        );
        result.set("agents/openai.upstream.yaml.txt", yaml);
      }
      result.set("agents/openai.yaml", {
        data: Buffer.from("policy:\n  allow_implicit_invocation: false\n"),
        mode: 0o644,
      });
    }
    return result;
  }
}
