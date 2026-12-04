import path from "node:path";
import { available, command } from "./exec.ts";
import { Sources, type Blob } from "./sources.ts";
import {
  empty,
  key,
  object,
  requireThat,
  validateManifest,
  type NativePlugin,
} from "./model.ts";
import { parseJsonFile, privateJson, readJson, samePath } from "./fs.ts";
import { payloadHash, receiptKey, treeFiles, type PluginScope, type PluginSource } from "./plugin-tree.ts";

const repoStateDir = ".agents/.state";
const globalStateDir = ".agent-env/.state";
const stateFile = (stateDir: string) => stateDir + "/native-plugins.json";
const actionsFile = (stateDir: string) => stateDir + "/plugin-actions.json";

type NativePluginRow = {
  id?: string;
  pluginId?: string;
  name?: string;
  scope?: string;
  projectPath?: string;
  version?: string;
  installPath?: string;
  enabled?: boolean;
  errors?: unknown[];
};

type MarketplaceRow = {
  name?: string;
  source?: string;
  repo?: string;
  ref?: string;
};

type Action = {
  operation: "install" | "remove";
  spec: NativePlugin;
  scope: PluginScope;
  beforeAbsent: boolean;
  approvedHash?: string;
  status: "pending" | "verified";
};

export type NativePluginReceipt = {
  scope: PluginScope;
  spec: NativePlugin;
  owned: boolean;
  version?: string;
  installPath?: string;
  status?: "verified" | "unverified";
  sourceHash?: string;
  contentHash?: string;
  error?: string;
};

export type LivePluginEntry = {
  agent: string;
  id?: string;
  scope?: string;
  projectPath?: string;
  enabled?: boolean | null;
  version?: string | null;
  errors?: unknown[];
  status?: string;
};

export type PrefetchedPluginSources = Map<string, { files: Map<string, Blob>; approvedHash: string }>;

export function listNativePlugins(cwd: string, agent = "claude", timeout = 180_000): NativePluginRow[] {
  const raw = parseJsonFile<unknown>(
    command([agent, "plugin", "list", "--json"], cwd, { timeout }).toString(),
    `${agent} plugin list`,
  );
  const rows = agent === "codex" && object(raw) ? raw.installed : raw;
  requireThat(Array.isArray(rows) && rows.every(object), "Unsupported " + agent + " plugin inventory");
  return rows as NativePluginRow[];
}

function list(cwd: string, agent = "claude"): NativePluginRow[] {
  return listNativePlugins(cwd, agent);
}

function match(rows: NativePluginRow[], root: string, scope: PluginScope, p: NativePlugin): NativePluginRow | undefined {
  const found = rows.filter((r) => {
    if (r.id !== p.id || r.scope !== scope) return false;
    if (scope === "user") return true;
    return typeof r.projectPath === "string" && samePath(r.projectPath, root);
  });
  requireThat(found.length <= 1, `Ambiguous Claude ${scope} plugin: ${p.id}`);
  return found[0];
}

function observeMarketplace(root: string, p: NativePlugin): MarketplaceRow | undefined {
  const name = p.id.split("@")[1];
  const rows = parseJsonFile<unknown>(
    command(["claude", "plugin", "marketplace", "list", "--json"], root).toString(),
    "claude plugin marketplace list",
  );
  requireThat(Array.isArray(rows) && rows.every(object), "Unsupported Claude marketplace list schema");
  const found = (rows as MarketplaceRow[]).filter((r) => r.name === name);
  requireThat(found.length <= 1, "Ambiguous marketplace " + name);
  if (found.length) {
    requireThat(
      found[0].source === "github" &&
        typeof found[0].repo === "string" &&
        found[0].repo.toLowerCase() === p.repo.toLowerCase() &&
        found[0].ref === p.revision,
      "Marketplace " + name + " has another source/revision; it was not overwritten",
    );
  }
  return found[0];
}

function ensureMarketplace(root: string, p: NativePlugin, scope: string): void {
  const name = p.id.split("@")[1];
  if (observeMarketplace(root, p)) return;
  command(["claude", "plugin", "marketplace", "add", p.repo + "#" + p.revision, "--scope", scope], root);
  requireThat(observeMarketplace(root, p), "Marketplace pin not verified: " + name);
}

function ledger(root: string, stateDir = repoStateDir): { schema: number; root: string; entries: Record<string, NativePluginReceipt> } {
  const allowedScopes: PluginScope[] = stateDir === globalStateDir ? ["user"] : ["project", "local"];
  const s = readJson<{ schema: number; root: string; entries: Record<string, NativePluginReceipt> }>(root, stateFile(stateDir), {
    schema: 2,
    root,
    entries: {},
  });
  requireThat(
    object(s) && [1, 2].includes(s.schema) && typeof s.root === "string" && samePath(s.root, root) && object(s.entries),
    "Native receipts belong to another checkout or are invalid",
  );
  for (const [k, r] of Object.entries(s.entries)) {
    requireThat(
      object(r) && allowedScopes.includes(r.scope) && typeof r.owned === "boolean",
      "Invalid native receipt",
    );
    validateManifest({ ...empty(), plugins: [r.spec] });
    requireThat(k === receiptKey(r.scope, r.spec), "Native receipt identity mismatch");
  }
  return s;
}

function actions(root: string, stateDir = repoStateDir): { schema: number; root: string; entries: Record<string, Action> } {
  const allowedScopes: PluginScope[] = stateDir === globalStateDir ? ["user"] : ["project", "local"];
  const a = readJson<{ schema: number; root: string; entries: Record<string, Action> }>(root, actionsFile(stateDir), {
    schema: 1,
    root,
    entries: {},
  });
  requireThat(
    object(a) && a.schema === 1 && typeof a.root === "string" && samePath(a.root, root) && object(a.entries),
    "Invalid native action journal",
  );
  for (const [k, r] of Object.entries(a.entries)) {
    requireThat(
      object(r) &&
        allowedScopes.includes(r.scope) &&
        ["install", "remove"].includes(r.operation) &&
        ["pending", "verified"].includes(r.status) &&
        typeof r.beforeAbsent === "boolean",
      "Invalid native action intent",
    );
    validateManifest({ ...empty(), plugins: [r.spec] });
    requireThat(k === receiptKey(r.scope, r.spec), "Native action identity mismatch");
  }
  return a;
}

function desired(shared: PluginSource, local: PluginSource) {
  const map = new Map<string, { scope: PluginScope; spec: NativePlugin }>();
  for (const [m, scope] of [
    [shared, "project"],
    [local, "local"],
  ] as const) {
    for (const p of m.plugins.filter((item) => item.agent === "claude")) {
      requireThat(
        ![...map.values()].some((v) => v.spec.id === p.id),
        "Same plugin declared both shared and local: " + p.id,
      );
      map.set(receiptKey(scope, p), { scope, spec: p });
    }
  }
  return map;
}

function desiredGlobal(plugins: NativePlugin[]) {
  const map = new Map<string, { scope: PluginScope; spec: NativePlugin }>();
  for (const p of plugins.filter((item) => item.agent === "claude")) {
    const k = receiptKey("user", p);
    requireThat(!map.has(k), "Duplicate global Claude plugin: " + p.id);
    map.set(k, { scope: "user", spec: p });
  }
  return map;
}

function verifiedIdentity(row: NativePluginRow | undefined, expected: Map<string, Blob>, spec: NativePlugin) {
  requireThat(
    row &&
      typeof row.version === "string" &&
      typeof row.installPath === "string" &&
      path.isAbsolute(row.installPath),
    "Plugin installation identity unavailable: " + spec.id,
  );
  const descriptor = expected.get(".claude-plugin/plugin.json");
  if (descriptor) {
    const metadata = parseJsonFile<unknown>(descriptor.data.toString(), ".claude-plugin/plugin.json");
    requireThat(
      object(metadata) &&
        metadata.name === spec.id.split("@")[0] &&
        (metadata.version === undefined || metadata.version === row.version),
      "Plugin version/identity does not match approved source: " + spec.id,
    );
  }
  const actual = payloadHash(treeFiles(row.installPath));
  const approved = payloadHash(expected);
  requireThat(
    actual === approved,
    "Plugin content does not match pinned source; left untouched/unverified: " + spec.id,
  );
  return { sourceHash: approved, contentHash: actual };
}

function verifiedCache(row: NativePluginRow | undefined, expected: Map<string, Blob>, spec: NativePlugin) {
  requireThat(row && row.enabled === true, "Plugin is not installed and enabled: " + spec.id);
  requireThat(
    row.errors === undefined || (Array.isArray(row.errors) && row.errors.length === 0),
    "Plugin reports load errors: " + spec.id,
  );
  return verifiedIdentity(row, expected, spec);
}

function isOfflineReusable(
  prior: NativePluginReceipt | undefined,
  pending: Action | undefined,
  row: NativePluginRow | undefined,
  spec: NativePlugin,
): boolean {
  if (!prior || prior.status !== "verified" || pending?.status === "pending") return false;
  if (key(prior.spec) !== key(spec) || !prior.sourceHash || prior.sourceHash !== prior.contentHash) return false;
  if (!row || row.enabled !== true) return false;
  if (row.errors !== undefined && (!Array.isArray(row.errors) || row.errors.length > 0)) return false;
  if (row.version !== prior.version || row.installPath !== prior.installPath || !prior.installPath) return false;
  try {
    return payloadHash(treeFiles(prior.installPath)) === prior.contentHash;
  } catch {
    return false;
  }
}

function pendingFor(
  root: string,
  wanted: Map<string, { scope: PluginScope; spec: NativePlugin }>,
  stateDir: string,
): string[] {
  const old = ledger(root, stateDir).entries;
  const changes: string[] = [];
  const journal = actions(root, stateDir).entries;
  for (const [k, item] of wanted) {
    const r = old[k];
    const settings = item.scope === "local" ? ".claude/settings.local.json" : ".claude/settings.json";
    const rawCfg = readJson<unknown>(root, settings, {});
    const cfg = object(rawCfg) ? (rawCfg as { enabledPlugins?: unknown }) : {};
    const enabledPlugins = object(cfg.enabledPlugins) ? (cfg.enabledPlugins as Record<string, unknown>) : {};
    if (
      !r ||
      r.status !== "verified" ||
      key(r.spec) !== key(item.spec) ||
      !r.installPath ||
      enabledPlugins[item.spec.id] !== true
    ) {
      changes.push(k + " missing or unverified");
      continue;
    }
    try {
      if (payloadHash(treeFiles(r.installPath)) !== r.contentHash) changes.push(k + " installed content changed");
    } catch {
      changes.push(k + " cache unverified");
    }
  }
  for (const k of Object.keys(old)) {
    if (!wanted.has(k)) changes.push(k + " retirement pending");
  }
  for (const [k, a] of Object.entries(journal)) {
    if (a.status === "pending") changes.push(k + " native " + a.operation + " verification pending");
  }
  return changes;
}

export function pluginPending(root: string, shared: PluginSource, local: PluginSource): string[] {
  return pendingFor(root, desired(shared, local), repoStateDir);
}

export function globalPluginPending(root: string, plugins: NativePlugin[]): string[] {
  return pendingFor(root, desiredGlobal(plugins), globalStateDir);
}

function preflightFor(
  root: string,
  want: Map<string, { scope: PluginScope; spec: NativePlugin }>,
  stateDir: string,
  settingsFiles: string[],
): void {
  const old = ledger(root, stateDir).entries;
  const pendingActions = actions(root, stateDir).entries;
  if (!want.size && !Object.keys(old).length && !Object.keys(pendingActions).length) return;
  requireThat(available("claude"), "Install Claude Code before applying declared native plugins");
  for (const f of settingsFiles) readJson(root, f, {});
  for (const [k, p] of want) {
    requireThat(
      !old[k] || key(old[k].spec) === key(p.spec),
      "Plugin pin changed; explicitly retire the old declaration first: " + k,
    );
  }
}

export function preflightPlugins(root: string, shared: PluginSource, local: PluginSource): void {
  preflightFor(root, desired(shared, local), repoStateDir, [".claude/settings.json", ".claude/settings.local.json"]);
}

export function preflightGlobalPlugins(root: string, plugins: NativePlugin[]): void {
  preflightFor(root, desiredGlobal(plugins), globalStateDir, [".claude/settings.json"]);
}

// Verify pinned Claude plugin sources and marketplace compatibility BEFORE committing env.json/locks.
function verifySourcesFor(
  root: string,
  wanted: Map<string, { scope: PluginScope; spec: NativePlugin }>,
  stateDir: string,
  sources: Sources,
): PrefetchedPluginSources {
  const prefetched: PrefetchedPluginSources = new Map();
  if (!wanted.size) return prefetched;
  const old = ledger(root, stateDir).entries;
  const journal = actions(root, stateDir).entries;
  const inventoryRows = list(root);
  for (const [k, { scope, spec }] of wanted) {
    const prior = old[k];
    const pending = journal[k];
    const row = match(inventoryRows, root, scope, spec);
    if (isOfflineReusable(prior, pending, row, spec)) continue;
    const files = sources.plugin(spec);
    const approvedHash = payloadHash(files);
    observeMarketplace(root, spec);
    prefetched.set(k, { files, approvedHash });
  }
  return prefetched;
}

export function verifyPluginSources(
  root: string,
  shared: PluginSource,
  local: PluginSource,
  sources: Sources,
): PrefetchedPluginSources {
  return verifySourcesFor(root, desired(shared, local), repoStateDir, sources);
}

export function verifyGlobalPluginSources(
  root: string,
  plugins: NativePlugin[],
  sources: Sources,
): PrefetchedPluginSources {
  return verifySourcesFor(root, desiredGlobal(plugins), globalStateDir, sources);
}

function applyPluginsFor(
  root: string,
  wanted: Map<string, { scope: PluginScope; spec: NativePlugin }>,
  stateDir: string,
  settingsFiles: string[],
  prefetched: PrefetchedPluginSources = new Map(),
  injectedSources?: Sources,
): void {
  preflightFor(root, wanted, stateDir, settingsFiles);
  const s = ledger(root, stateDir);
  const journal = actions(root, stateDir);
  const ownsSources = !injectedSources;
  const sources = injectedSources ?? new Sources();
  s.schema = 2;
  const save = () => privateJson(root, stateFile(stateDir), s);
  const saveActions = () => privateJson(root, actionsFile(stateDir), journal);

  try {
    // Include unfinished installs even when the declaration was removed after an interrupted verification.
    for (const k of new Set([...Object.keys(s.entries), ...Object.keys(journal.entries)])) {
      if (wanted.has(k)) continue;
      let r = s.entries[k];
      const a = journal.entries[k];
      if ((!r || !r.contentHash) && a?.operation === "install" && a.status === "pending") {
        const row = match(list(root), root, a.scope, a.spec);
        if (row) {
          const approved = sources.plugin(a.spec);
          const identity = verifiedIdentity(row, approved, a.spec);
          requireThat(
            a.beforeAbsent && a.approvedHash === payloadHash(approved),
            "Cannot establish interrupted install ownership: " + k,
          );
          r = {
            scope: a.scope,
            spec: a.spec,
            owned: true,
            version: row.version,
            installPath: row.installPath,
            ...identity,
            status: "unverified",
          };
          s.entries[k] = r;
          save();
        }
      }
      if (r?.owned) {
        const row = match(list(root), root, r.scope, r.spec);
        if (row) {
          requireThat(
            row.version === r.version && row.installPath === r.installPath,
            "Plugin changed outside AgentEnv: " + k,
          );
          if (r.contentHash) {
            requireThat(
              typeof row.installPath === "string" && payloadHash(treeFiles(row.installPath)) === r.contentHash,
              "Plugin cache changed; removal blocked: " + k,
            );
          }
          journal.entries[k] = {
            operation: "remove",
            scope: r.scope,
            spec: r.spec,
            beforeAbsent: false,
            status: "pending",
          };
          saveActions();
          command(["claude", "plugin", "uninstall", r.spec.id, "--scope", r.scope, "--keep-data"], root);
          requireThat(!match(list(root), root, r.scope, r.spec), "Plugin removal not verified: " + k);
        }
      }
      delete s.entries[k];
      delete journal.entries[k];
      save();
      saveActions();
    }

    for (const [k, { scope, spec }] of wanted) {
      const prior = s.entries[k];
      let row: NativePluginRow | undefined;
      let owned = prior?.owned ?? false;
      let mutatedNative = false;
      try {
        row = match(list(root), root, scope, spec);
        const pending = journal.entries[k];
        if (isOfflineReusable(prior, pending, row, spec)) {
          continue;
        }
        const cached = prefetched.get(k);
        const expected = cached ? cached.files : sources.plugin(spec);
        const approvedHash = cached ? cached.approvedHash : payloadHash(expected);
        ensureMarketplace(root, spec, scope);
        row = match(list(root), root, scope, spec);
        if (pending?.status === "pending") {
          requireThat(
            pending.operation === "install" &&
              key(pending.spec) === key(spec) &&
              pending.approvedHash === approvedHash,
            "Conflicting pending native operation: " + k,
          );
          if (row) {
            verifiedIdentity(row, expected, spec);
            owned = pending.beforeAbsent || owned;
          }
        }
        if (!row) {
          journal.entries[k] = {
            operation: "install",
            spec,
            scope,
            beforeAbsent: true,
            approvedHash,
            status: "pending",
          };
          saveActions();
          mutatedNative = true;
          command(["claude", "plugin", "install", spec.id, "--scope", scope], root);
          owned = true;
          row = match(list(root), root, scope, spec);
        }
        if (row?.enabled !== true && owned) {
          mutatedNative = true;
          command(["claude", "plugin", "enable", spec.id, "--scope", scope], root);
          row = match(list(root), root, scope, spec);
        }
        const verified = verifiedCache(row, expected, spec);
        s.entries[k] = {
          scope,
          spec,
          owned,
          version: row!.version,
          installPath: row!.installPath,
          status: "verified",
          ...verified,
        };
        save();
        if (journal.entries[k]) {
          journal.entries[k].status = "verified";
          saveActions();
        }
      } catch (e: unknown) {
        const msg = e instanceof Error ? e.message : String(e);
        if (prior || row || mutatedNative) {
          s.entries[k] = {
            ...prior,
            scope,
            spec,
            owned,
            status: "unverified",
            ...(row ? { version: row.version, installPath: row.installPath } : {}),
            error: msg,
          };
          save();
        }
        throw e;
      }
    }
  } finally {
    if (ownsSources) sources.close();
  }
}

export function applyPlugins(
  root: string,
  shared: PluginSource,
  local: PluginSource,
  prefetched: PrefetchedPluginSources = new Map(),
  injectedSources?: Sources,
): void {
  applyPluginsFor(
    root,
    desired(shared, local),
    repoStateDir,
    [".claude/settings.json", ".claude/settings.local.json"],
    prefetched,
    injectedSources,
  );
}

export function applyGlobalPlugins(
  root: string,
  plugins: NativePlugin[],
  prefetched: PrefetchedPluginSources = new Map(),
  injectedSources?: Sources,
): void {
  applyPluginsFor(root, desiredGlobal(plugins), globalStateDir, [".claude/settings.json"], prefetched, injectedSources);
}
