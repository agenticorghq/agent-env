import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { available, command } from "./exec.ts";
import type { Blob } from "./sources.ts";
import { key, object, requireThat, type NativePlugin } from "./model.ts";
import { content, lstat, privateJson, readJson, registerProcessCleanup, replace, safe, samePath } from "./fs.ts";
import { localPluginBase, type Wanted } from "./render.ts";
import { payloadHash, receiptKey, treeFiles, type PluginScope, type PluginSource } from "./plugin-tree.ts";

const repoValidationPath = ".agents/.state/plugin-validations.json";
const globalValidationPath = ".agent-env/.state/plugin-validations.json";

export type ValidationEntry = {
  status: "verified" | "failed" | "unverified";
  spec: NativePlugin;
  payloadHash?: string;
  validator?: string;
  error?: string;
};

type WorkspaceItem = { scope: PluginScope; spec: NativePlugin; base: string };

// Workspace validators operate on a private staging tree, never the active discovery directory.
function workspaceItems(shared: PluginSource, local: PluginSource): WorkspaceItem[] {
  return (
    [
      [shared, "project"],
      [local, "local"],
    ] as const
  ).flatMap(([m, scope]) =>
    m.plugins
      .filter((p) => p.agent === "antigravity")
      .map((spec) => ({
        scope,
        spec,
        base: scope === "local" ? localPluginBase(spec.id) : ".agents/plugins/" + spec.id,
      })),
  );
}

function globalWorkspaceItems(plugins: NativePlugin[]): WorkspaceItem[] {
  return plugins
    .filter((p) => p.agent === "antigravity")
    .map((spec) => ({
      scope: "user",
      spec,
      base: ".gemini/config/plugins/" + spec.id,
    }));
}

function validations(root: string, validationPath = repoValidationPath): { schema: number; root?: string; entries: Record<string, ValidationEntry> } {
  const v = readJson<{ schema: number; root?: string; entries: Record<string, ValidationEntry> }>(
    root,
    validationPath,
    { schema: 1, root, entries: {} },
  );
  requireThat(
    object(v) &&
      v.schema === 1 &&
      object(v.entries) &&
      (v.root === undefined || (typeof v.root === "string" && samePath(v.root, root))),
    "Invalid workspace validation receipts",
  );
  v.root = root;
  return v;
}

function validateItems(
  root: string,
  items: WorkspaceItem[],
  validationPath: string,
  outputsFor: (scope: PluginScope) => Map<string, Wanted>,
  removals: Set<string> = new Set(),
): void {
  const data = validations(root, validationPath);
  for (const { scope, spec, base } of items) {
    const k = receiptKey(scope, spec);
    const outputs = outputsFor(scope);
    const files = new Map<string, Blob>();
    for (const [p, w] of outputs) {
      if (!p.startsWith(base + "/")) continue;
      requireThat(w.value.kind === "file", "Plugin staging only accepts regular files");
      files.set(p.slice(base.length + 1), { data: content(w.value), mode: w.value.mode });
    }
    requireThat(files.size > 0, "No staged plugin content: " + spec.id);
    // Check active directory for unmanaged extras BEFORE touching validation receipts.
    const existing = safe(root, base);
    let existingHash: string | null = null;
    if (lstat(existing)) {
      const existingTree = treeFiles(existing, false);
      const extras = [...existingTree.keys()].filter((p) => !files.has(p) && !removals.has(base + "/" + p));
      requireThat(
        !extras.length,
        "Unmanaged files in active plugin; move them outside the package before applying: " +
          extras.slice(0, 5).join(", "),
      );
      existingHash = payloadHash(existingTree);
    }

    const digest = payloadHash(files);
    const prev = data.entries[k];
    // Short-circuit no-op apply when the active workspace payload already matches a verified receipt.
    if (
      prev?.status === "verified" &&
      key(prev.spec) === key(spec) &&
      prev.payloadHash === digest &&
      existingHash === digest
    ) {
      continue;
    }

    const temp = fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-validate-"));
    const unregisterTemp = registerProcessCleanup(() => fs.rmSync(temp, { recursive: true, force: true }));
    try {
      requireThat(
        available("agy"),
        "Antigravity validator unavailable; candidate is unverified and was not activated",
      );
      const version = command(["agy", "--version"], root).toString().trim();
      requireThat(!!version, "Antigravity validator version unavailable");
      for (const [p, b] of files) {
        replace(temp, p, { kind: "file", data: b.data.toString("base64"), mode: b.mode });
      }
      command(["agy", "plugin", "validate", temp], root);
      requireThat(
        payloadHash(treeFiles(temp, false)) === digest,
        "Validator modified the staged plugin; refusing activation",
      );
      data.entries[k] = { status: "verified", spec, payloadHash: digest, validator: version };
      privateJson(root, validationPath, data);
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      data.entries[k] = {
        status: available("agy") ? "failed" : "unverified",
        spec,
        payloadHash: digest,
        error: msg,
      };
      privateJson(root, validationPath, data);
      throw e;
    } finally {
      unregisterTemp();
      fs.rmSync(temp, { recursive: true, force: true });
    }
  }
}

// Prune validation receipts for removed workspace plugins only AFTER transaction() commits.
function pruneItems(root: string, items: WorkspaceItem[], validationPath: string): void {
  const data = validations(root, validationPath);
  const wanted = new Set(items.map(({ scope, spec }) => receiptKey(scope, spec)));
  const removed = Object.keys(data.entries).filter((k) => !wanted.has(k));
  if (removed.length) {
    for (const k of removed) delete data.entries[k];
    privateJson(root, validationPath, data);
  }
}

function assertItems(root: string, items: WorkspaceItem[], validationPath: string): void {
  const v = validations(root, validationPath);
  for (const { scope, spec, base } of items) {
    const k = receiptKey(scope, spec);
    const r = v.entries[k];
    try {
      requireThat(
        r?.status === "verified" &&
          key(r.spec) === key(spec) &&
          payloadHash(treeFiles(safe(root, base), false)) === r.payloadHash,
        "Active plugin differs from validated payload: " + spec.id,
      );
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      v.entries[k] = { ...r, spec, status: "failed", error: msg };
      privateJson(root, validationPath, v);
      throw e;
    }
  }
}

function pendingItems(root: string, items: WorkspaceItem[], validationPath: string): string[] {
  const v = validations(root, validationPath);
  const result: string[] = [];
  const wanted = new Set<string>();
  for (const { scope, spec, base } of items) {
    const k = receiptKey(scope, spec);
    wanted.add(k);
    const r = v.entries[k];
    if (!r || r.status !== "verified" || key(r.spec) !== key(spec)) {
      result.push(k + " workspace validation " + (r?.status || "unverified"));
      continue;
    }
    try {
      if (payloadHash(treeFiles(safe(root, base), false)) !== r.payloadHash) {
        result.push(k + " validated content changed");
      }
    } catch {
      result.push(k + " active package missing or unverified");
    }
  }
  for (const [k, r] of Object.entries(v.entries)) {
    if (!wanted.has(k) && r.status !== "verified") {
      result.push(k + " failed/unverified candidate requires reconciliation");
    }
  }
  return result;
}

export function validateWorkspacePlugins(
  root: string,
  shared: PluginSource,
  local: PluginSource,
  sw: Map<string, Wanted>,
  lw: Map<string, Wanted>,
  removals: Set<string> = new Set(),
): void {
  validateItems(root, workspaceItems(shared, local), repoValidationPath, (scope) => (scope === "local" ? lw : sw), removals);
}

export function validateGlobalWorkspacePlugins(
  root: string,
  plugins: NativePlugin[],
  generated: Map<string, Wanted>,
  removals: Set<string> = new Set(),
): void {
  validateItems(root, globalWorkspaceItems(plugins), globalValidationPath, () => generated, removals);
}

export function pruneWorkspaceValidations(root: string, shared: PluginSource, local: PluginSource): void {
  pruneItems(root, workspaceItems(shared, local), repoValidationPath);
}

export function pruneGlobalWorkspaceValidations(root: string, plugins: NativePlugin[]): void {
  pruneItems(root, globalWorkspaceItems(plugins), globalValidationPath);
}

export function assertWorkspacePayloads(root: string, shared: PluginSource, local: PluginSource): void {
  assertItems(root, workspaceItems(shared, local), repoValidationPath);
}

export function assertGlobalWorkspacePayloads(root: string, plugins: NativePlugin[]): void {
  assertItems(root, globalWorkspaceItems(plugins), globalValidationPath);
}

export function workspacePending(root: string, shared: PluginSource, local: PluginSource): string[] {
  return pendingItems(root, workspaceItems(shared, local), repoValidationPath);
}

export function globalWorkspacePending(root: string, plugins: NativePlugin[]): string[] {
  return pendingItems(root, globalWorkspaceItems(plugins), globalValidationPath);
}
