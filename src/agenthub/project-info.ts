import fs from "node:fs";
import { ALL_HARNESSES, compareCodepoints, json, object, requireThat, type Catalog } from "./model.ts";
import { lstat, readJson, safe, samePath } from "./fs.ts";
import {
  livePlugins,
  pluginPending,
  workspacePending,
  type LivePluginEntry,
  type NativePluginReceipt,
  type ValidationEntry,
} from "./plugins.ts";
import { projectDrift, readProject, resolveRecipe, state } from "./project.ts";

function readStateEntries<T>(root: string, relPath: string): Record<string, T> {
  const raw = readJson<unknown>(root, relPath, { schema: 1, entries: {} });
  requireThat(object(raw) && object(raw.entries), "Invalid native state: " + relPath);
  for (const v of Object.values(raw.entries as Record<string, unknown>)) {
    requireThat(object(v), "Invalid native state entry: " + relPath);
  }
  return raw.entries as Record<string, T>;
}

function inventory(root: string, paths: string[], managed: Record<string, { owned?: boolean }>) {
  const entries: { path: string; status: "managed" | "observed" | "unmanaged" }[] = [];
  for (const prefix of paths) {
    const dir = safe(root, prefix);
    const st = lstat(dir);
    if (!st?.isDirectory() || st.isSymbolicLink()) continue;
    for (const n of fs.readdirSync(dir).sort(compareCodepoints)) {
      const p = prefix + "/" + n;
      const owned = Object.entries(managed).some(([k, r]) => (k === p || k.startsWith(p + "/")) && r.owned);
      const known = Object.keys(managed).some((k) => k === p || k.startsWith(p + "/"));
      entries.push({ path: p, status: owned ? "managed" : known ? "observed" : "unmanaged" });
    }
  }
  return entries;
}

export function inspectProject(root: string, catalog: Catalog, live = false) {
  const cur = readProject(root);
  const s = resolveRecipe(catalog, cur.shared, cur.sharedLock, false, false);
  const l = resolveRecipe(catalog, cur.local, cur.localLock, true, false);
  const managed = { ...cur.sharedLock.files, ...cur.localLock.files };
  const prefixes = new Set([
    ".agents/skills",
    ".agents/library",
    ".agents/plugins",
    ".agents/agents",
    ".claude/skills",
    ".claude/agents",
    ".codex/agents",
  ]);
  for (const scope of [...s.scopes, ...l.scopes]) {
    if (scope.path !== ".") {
      for (const p of [".agents/skills", ".agents/library", ".claude/skills"]) {
        prefixes.add(scope.path + "/" + p);
      }
    }
  }
  const receipts = readStateEntries<NativePluginReceipt>(root, state + "/native-plugins.json");
  const workspaceValidations = readStateEntries<ValidationEntry>(root, state + "/plugin-validations.json");
  const native: (LivePluginEntry & { ownership: string })[] | null = live
    ? livePlugins(root).map((r) => {
        const installed = Object.values(receipts).find(
          (p) =>
            p.spec &&
            r.agent === p.spec.agent &&
            r.id === p.spec.id &&
            r.scope === p.scope &&
            r.projectPath &&
            samePath(r.projectPath, root),
        );
        return {
          ...r,
          ownership: installed?.owned ? "managed" : installed ? "observed" : r.status ? "unverified" : "unmanaged",
        };
      })
    : null;
  return {
    root,
    harnesses: s.harnesses ?? [...ALL_HARNESSES],
    profiles: s.scopes.map((v) => ({
      path: v.path,
      profiles: v.profiles,
      skills: v.skills.map((k) => ({ name: k.name, policy: k.policy })),
      specialists: v.agents.map((a) => a.name),
    })),
    localSkills: cur.local.skills,
    desiredPlugins: [
      ...s.plugins.map((p) => ({ ...p, scope: "project" })),
      ...l.plugins.map((p) => ({ ...p, scope: "local" })),
    ],
    workspaceValidations,
    nativeReceipts: receipts,
    liveNative: native,
    files: inventory(root, [...prefixes], managed),
    drift: projectDrift(root, cur, s, l),
    nativePending: [...pluginPending(root, s, l), ...workspacePending(root, s, l)],
    inherited: "Machine configuration is separate; run agent-hub machine info",
    configured: cur.hasShared || cur.hasLocal,
  };
}

export function projectInfo(root: string, catalog: Catalog, opts: { live: boolean; json: boolean }): void {
  const data = inspectProject(root, catalog, opts.live);
  if (opts.json) {
    console.log(json(data).trimEnd());
    return;
  }
  console.log("AgentHub repository: " + root);
  console.log("harnesses: " + data.harnesses.join(", "));
  for (const p of data.profiles) {
    const label = p.profiles.length ? p.profiles.join(", ") : "external skills";
    console.log(`${p.path}: ${label} | ${p.skills.length} skills | ${p.specialists.length} specialists`);
  }
  for (const row of data.files) console.log(row.status.padEnd(12) + row.path);
  for (const sk of data.localSkills) console.log(`local skill ${sk.name} (${sk.path}) [${sk.policy}]`);
  for (const p of data.desiredPlugins) console.log(`declared ${p.agent} ${p.id} (${p.scope})`);
  for (const [k, r] of Object.entries(data.workspaceValidations)) {
    console.log(`workspace ${k} [${r.status}]${r.error ? " " + r.error : ""}`);
  }
  for (const [k, r] of Object.entries(data.nativeReceipts)) {
    console.log(`${r.owned ? "managed " : "observed "}${k} v${r.version || "unknown"} [${r.status || "unverified"}]`);
  }
  for (const r of data.liveNative || []) {
    const errSuffix = r.errors?.length
      ? " LOAD ERRORS: " + r.errors.map((e) => (typeof e === "string" ? e : JSON.stringify(e))).join("; ")
      : "";
    console.log(`live ${r.agent} ${r.id || r.status} ${r.ownership || ""} ${r.scope || ""}${errSuffix}`);
  }
  for (const d of data.drift) console.log(`drift ${d.path} ${d.status}`);
  for (const p of data.nativePending) console.log("pending " + p);
  if (!data.liveNative) console.log("Native inventories not queried. Use info --live.");
  console.log(data.inherited);
}
