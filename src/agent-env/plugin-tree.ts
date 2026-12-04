import fs from "node:fs";
import path from "node:path";
import { compareCodepoints, hash, requireThat, stableKey, type NativePlugin } from "./model.ts";
import { lstat, safe } from "./fs.ts";
import type { Blob } from "./sources.ts";

export type PluginScope = "project" | "local" | "user";
export type PluginSource = { plugins: NativePlugin[] };

const MAX_PLUGIN_FILES = 30_000;
const MAX_PLUGIN_BYTES = 200_000_000;

export const receiptKey = (scope: string, p: NativePlugin): string => scope + ":" + p.id;

export function treeFiles(root: string, skipGit = true): Map<string, Blob> {
  const st = lstat(root);
  requireThat(st?.isDirectory() && !st.isSymbolicLink(), "Plugin cache missing or symlinked: " + root);
  const files = new Map<string, Blob>();
  let totalBytes = 0;
  const walk = (dir: string) => {
    for (const n of fs.readdirSync(path.join(root, dir)).sort()) {
      if (skipGit && !dir && n === ".git") continue;
      const p = dir ? dir + "/" + n : n;
      const f = safe(root, p);
      const stat = lstat(f);
      requireThat(stat !== null, "File disappeared during plugin verification: " + p);
      requireThat(!stat.isSymbolicLink(), "Cannot verify plugin with symlinked contents: " + p);
      if (stat.isDirectory()) {
        walk(p);
      } else {
        requireThat(stat.isFile(), "Non-file plugin content: " + p);
        requireThat(files.size < MAX_PLUGIN_FILES, "Too many plugin files in cache: " + root);
        totalBytes += stat.size;
        requireThat(totalBytes <= MAX_PLUGIN_BYTES, "Plugin cache exceeds maximum size limit: " + root);
        files.set(p, { data: fs.readFileSync(f), mode: stat.mode & 0o777 });
      }
    }
  };
  walk("");
  return files;
}

export function payloadHash(files: Map<string, Blob>): string {
  return stableKey(
    [...files]
      .sort(([a], [b]) => compareCodepoints(a, b))
      .map(([p, b]) => [p, hash(b.data), !!(b.mode & 0o111)]),
  );
}
