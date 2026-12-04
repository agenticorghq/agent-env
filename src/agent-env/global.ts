import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  activeHarnessSet,
  ALL_HARNESSES,
  isAllHarnesses,
  json,
  key,
  normalizeHarnesses,
  object,
  requireThat,
  validateRecipe,
  type Catalog,
  type GlobalRecipe,
  type Harness,
} from "./model.ts";
import {
  assertSnapshots,
  checkPending,
  content,
  file,
  lstat,
  privateJson,
  readJson,
  resolveRealish,
  safe,
  same,
  snapshot,
  transaction,
  withLock,
  type Op,
  type Snapshot,
} from "./fs.ts";
import { catalogOverlayPath } from "./catalog.ts";
import { compile, drift, emptyLock, reconcile, sealLock, validateLock, type DriftEntry, type Lock } from "./render.ts";
import { available, command } from "./exec.ts";
import { Sources } from "./sources.ts";
import {
  applyGlobalPlugins,
  assertGlobalWorkspacePayloads,
  globalPluginPending,
  globalWorkspacePending,
  livePlugins,
  preflightGlobalPlugins,
  pruneGlobalWorkspaceValidations,
  validateGlobalWorkspacePlugins,
  verifyGlobalPluginSources,
} from "./plugins.ts";

export const globalState = ".agent-env/.state";
const lockPath = ".agent-env/global.lock.json";
const toolsPath = globalState + "/tools.json";

type ToolsReceipt = {
  schema: 1;
  owned: Record<string, string>;
  setup: Record<string, boolean>;
  toolsSkipped?: boolean;
};

export function globalRoot(): string {
  return fs.realpathSync(process.env.HOME || os.homedir());
}

export function hasMachineSetup(root: string): boolean {
  return Boolean(lstat(safe(root, lockPath)));
}

export function detectInstalledHarnesses(root: string): Harness[] {
  const detected: Harness[] = [];
  if (available("claude") || lstat(path.join(root, ".claude"))) detected.push("claude");
  if (available("codex") || lstat(path.join(root, ".codex"))) detected.push("codex");
  if (
    available("agy") ||
    lstat(path.join(root, ".gemini/antigravity-cli")) ||
    lstat(path.join(root, ".gemini/config"))
  ) {
    detected.push("antigravity");
  }
  return detected;
}

function desired(catalog: Catalog): GlobalRecipe {
  const harnesses = isAllHarnesses(catalog.global.harnesses)
    ? undefined
    : normalizeHarnesses(catalog.global.harnesses);
  const enabled = activeHarnessSet(harnesses);
  const catalogPlugins = catalog.plugins ?? {};
  const plugins = (catalog.global.plugins ?? [])
    .map((p) => {
      requireThat(Object.hasOwn(catalogPlugins, p), "Unknown global plugin: " + p);
      return catalogPlugins[p];
    })
    .filter((p) => enabled.has(p.agent));
  return {
    version: catalog.version,
    protocol: catalog.protocol ?? "",
    architecture: catalog.architecture ?? "",
    ...(harnesses ? { harnesses } : {}),
    skills: catalog.global.skills.map((s) => catalog.skills[s]),
    ...(plugins.length ? { plugins } : {}),
    tools: catalog.global.tools,
  };
}

function state(root: string): Lock {
  return validateLock(readJson(root, lockPath, emptyLock()), true);
}

function tools(root: string): ToolsReceipt {
  const raw = readJson<unknown>(root, toolsPath, { schema: 1, owned: {}, setup: {} });
  requireThat(
    object(raw) &&
      raw.schema === 1 &&
      object(raw.owned) &&
      object(raw.setup) &&
      (raw.toolsSkipped === undefined || typeof raw.toolsSkipped === "boolean"),
    "Invalid global tool receipt: " + toolsPath,
  );
  return raw as ToolsReceipt;
}

function declaredNativeSetups(want: GlobalRecipe): ("gortex" | "agent-browser")[] {
  const bins = new Set(want.tools.map(([b]) => b));
  const out: ("gortex" | "agent-browser")[] = [];
  if (bins.has("gortex")) out.push("gortex");
  if (bins.has("agent-browser")) out.push("agent-browser");
  return out;
}

function globalDrift(
  root: string,
  old: Lock,
  want: GlobalRecipe,
  t: ToolsReceipt,
  noTools = false,
): DriftEntry[] {
  const changes: DriftEntry[] = [...drift(root, old)];
  if (old.schema === 1) changes.push({ path: lockPath, status: "legacy lock requires verified apply to migrate" });
  if (old.manifest !== key(want)) changes.push({ path: lockPath, status: "global catalog needs apply" });
  const wantPlugins = want.plugins ?? [];
  changes.push(
    ...[...globalPluginPending(root, wantPlugins), ...globalWorkspacePending(root, wantPlugins)].map((p) => ({
      path: p,
      status: "native receipt/config pending",
    })),
  );
  const skipTools = noTools || t.toolsSkipped === true;
  if (!skipTools) {
    for (const [binary] of want.tools) {
      if (!available(binary)) changes.push({ path: binary, status: "missing binary" });
    }
    for (const b of declaredNativeSetups(want)) {
      if (!t.setup[b]) changes.push({ path: b, status: "native setup unverified" });
    }
    if ((globalThis as { Bun?: { TOML?: { parse?: (s: string) => any } } }).Bun?.TOML?.parse) {
      try {
        if (cargoOperation(root)) changes.push({ path: "Cargo rustc-wrapper", status: "configuration pending" });
      } catch (e: unknown) {
        const msg = e instanceof Error ? e.message : String(e);
        changes.push({ path: "Cargo config", status: msg });
      }
    }
  }
  return changes;
}

export function inspectGlobal(root: string, catalog: Catalog, live = false) {
  checkPending(root, globalState);
  const old = state(root);
  const want = desired(catalog);
  const t = tools(root);
  const wantPlugins = want.plugins ?? [];
  return {
    root,
    harnesses: want.harnesses ?? [...ALL_HARNESSES],
    detectedHarnesses: detectInstalledHarnesses(root),
    toolsSkipped: Boolean(t.toolsSkipped),
    tools: catalog.global.tools.map(([binary, formula]) => ({
      binary,
      formula,
      status: available(binary) ? (t.owned[binary] ? "managed" : "observed") : "missing",
    })),
    skills: catalog.global.skills,
    plugins: wantPlugins,
    nativePending: [...globalPluginPending(root, wantPlugins), ...globalWorkspacePending(root, wantPlugins)],
    files: Object.entries(old.files).map(([p, r]) => ({ path: p, ownership: r.owned ? "managed" : "observed" })),
    drift: globalDrift(root, old, want, t),
    native: live ? livePlugins(root) : null,
    legacy: !!lstat(path.join(root, ".agent-env")),
  };
}

export function globalInfo(root: string, catalog: Catalog, live = false, jsonOnly = false): void {
  const data = inspectGlobal(root, catalog, live);
  if (jsonOnly) {
    console.log(json(data).trimEnd());
    return;
  }
  console.log("AgentEnv global: " + root);
  console.log("harnesses: " + data.harnesses.join(", "));
  console.log("detected: " + (data.detectedHarnesses.length ? data.detectedHarnesses.join(", ") : "none"));
  for (const row of data.tools) console.log(row.status.padEnd(12) + row.binary);
  for (const s of data.skills) console.log("desired skill " + s);
  for (const p of data.plugins) console.log(`desired plugin ${p.agent} ${p.id} (user)`);
  for (const d of data.drift) console.log(`drift ${d.path} ${d.status}`);
  for (const p of data.nativePending) console.log("pending " + p);
  for (const r of data.native || []) console.log(`native ${r.agent} ${r.id || r.status} ${r.scope || ""}`);
  if (!live) console.log("Native inventories not queried; use agent-env machine info --live.");
  if (data.legacy) console.log("Legacy ~/.agent-env exists. Existing unmanaged symlinks/config are not overwritten.");
}

export function globalCheck(
  root: string,
  catalog: Catalog,
  validateOnly = false,
  noTools = false,
  jsonOnly = false,
): number {
  checkPending(root, globalState);
  const old = state(root);
  const want = desired(catalog);
  validateRecipe(want, true);
  const t = tools(root);
  if (validateOnly) {
    if (jsonOnly) {
      console.log(json({ root, valid: true }).trimEnd());
    } else {
      console.log("Global catalog declarations valid.");
    }
    return 0;
  }
  const changes = globalDrift(root, old, want, t, noTools);
  if (jsonOnly) {
    console.log(json({ root, clean: changes.length === 0, drift: changes }).trimEnd());
    return changes.length ? 1 : 0;
  }
  for (const d of changes) console.log(`[${d.status}] ${d.path}`);
  console.log(
    changes.length
      ? "Global drift detected."
      : "No observed global file/tool drift; actual native runtime health not checked.",
  );
  return changes.length ? 1 : 0;
}

// Tracks single-line quotes (with escapes), literal strings, comments, and multiline triple-quoted strings
// so `[build]` inside any TOML string or comment is never mistaken for a top-level table header.
export function findTopLevelBuildHeader(raw: string): { start: number; end: number } | null {
  type Mode = "normal" | "tripleDouble" | "tripleSingle";
  let mode: Mode = "normal";
  let offset = 0;

  for (const line of raw.split(/(?<=\n)/)) {
    const trimmed = line.replace(/\r?\n$/, "");
    if (mode === "normal" && /^\s*\[build\][ \t]*(?:#.*)?$/.test(trimmed)) {
      return { start: offset, end: offset + trimmed.length };
    }
    let inSingleLineDouble = false;
    let inSingleLineSingle = false;
    for (let i = 0; i < trimmed.length; i++) {
      const ch = trimmed[i];
      if (mode === "tripleDouble") {
        if (ch === "\\") {
          i++;
          continue;
        }
        if (trimmed.startsWith('"""', i)) {
          mode = "normal";
          i += 2;
        }
        continue;
      }
      if (mode === "tripleSingle") {
        if (trimmed.startsWith("'''", i)) {
          mode = "normal";
          i += 2;
        }
        continue;
      }
      if (inSingleLineDouble) {
        if (ch === "\\") {
          i++;
          continue;
        }
        if (ch === '"') inSingleLineDouble = false;
        continue;
      }
      if (inSingleLineSingle) {
        if (ch === "'") inSingleLineSingle = false;
        continue;
      }
      if (ch === "#") break;
      if (trimmed.startsWith('"""', i)) {
        mode = "tripleDouble";
        i += 2;
      } else if (trimmed.startsWith("'''", i)) {
        mode = "tripleSingle";
        i += 2;
      } else if (ch === '"') {
        inSingleLineDouble = true;
      } else if (ch === "'") {
        inSingleLineSingle = true;
      }
    }
    offset += line.length;
  }
  return null;
}

function cargoOperation(root: string): Op | null {
  const realRoot = resolveRealish(root);
  const cargo = resolveRealish(process.env.CARGO_HOME || path.join(realRoot, ".cargo"));
  const relDir = path.relative(realRoot, cargo).split(path.sep).join("/");
  requireThat(
    relDir && !relDir.startsWith("..") && !path.isAbsolute(relDir),
    "CARGO_HOME must be inside HOME for managed caching",
  );
  requireThat(!lstat(safe(root, relDir + "/config")), "Legacy Cargo config exists; migrate it before applying sccache");
  const rel = relDir + "/config.toml";
  const before = snapshot(root, rel);
  requireThat(!before || before.kind === "file", "Cargo config must be regular");
  const raw = before ? content(before).toString() : "";
  const parser = (globalThis as { Bun?: { TOML?: { parse?: (s: string) => any } } }).Bun?.TOML?.parse;
  requireThat(parser, "Compiled Bun runtime required for Cargo TOML validation");
  const parsed = parser(raw);
  if (parsed.build?.["rustc-wrapper"] === "sccache") return null;
  requireThat(parsed.build?.["rustc-wrapper"] === undefined, "Another Cargo rustc-wrapper is configured; not overwritten");
  const buildHeader = findTopLevelBuildHeader(raw);
  let next: string;
  if (buildHeader) {
    next = raw.slice(0, buildHeader.end) + '\nrustc-wrapper = "sccache"' + raw.slice(buildHeader.end);
  } else {
    requireThat(!parsed.build, "Nonstandard build table needs manual merge");
    next = raw + (raw && !raw.endsWith("\n") ? "\n" : "") + '\n[build]\nrustc-wrapper = "sccache"\n';
  }
  requireThat(parser(next).build?.["rustc-wrapper"] === "sccache", "Cargo merge validation failed");
  return { path: rel, before, after: file(next, before?.kind === "file" ? before.mode : 0o600) };
}

function ensureTools(root: string, want: GlobalRecipe, upgradeTools = false): void {
  const t = tools(root);
  requireThat(t.schema === 1 && t.owned && t.setup, "Invalid tool receipt");
  const missing = want.tools.filter(([binary]) => !available(binary));
  if (missing.length) {
    requireThat(
      available("brew"),
      "Homebrew must be installed first to install missing tools (or pass --no-tools): " +
        missing.map((x) => x[0]).join(", "),
    );
  }
  for (const [binary, formula] of want.tools) {
    if (!available(binary)) {
      console.log("[+] Install " + formula);
      command(["brew", "install", formula], root, { interactive: true, timeout: 900_000 });
      requireThat(available(binary), "Installed binary is not on PATH: " + binary);
      t.owned[binary] = formula;
      t.toolsSkipped = false;
      privateJson(root, toolsPath, t);
    } else if (upgradeTools && t.owned[binary] === formula && available("brew")) {
      // Upgrade only packages this installation actually installed; never purge Homebrew.
      console.log("[~] Check/update owned " + formula);
      command(["brew", "upgrade", formula], root, { interactive: true, timeout: 900_000 });
      requireThat(available(binary), "Tool missing after upgrade: " + binary);
    }
  }
  const setups = new Set(declaredNativeSetups(want));
  if (setups.has("gortex") && (upgradeTools || !t.setup.gortex)) {
    console.log("[~] Configure Gortex via its native installer");
    command(["gortex", "install", "--start"], root, { interactive: true, timeout: 300_000 });
    t.setup.gortex = true;
    t.toolsSkipped = false;
    privateJson(root, toolsPath, t);
  }
  if (setups.has("agent-browser") && (upgradeTools || !t.setup["agent-browser"])) {
    console.log("[~] Configure agent-browser browser runtime");
    command(["agent-browser", "install"], root, { interactive: true, timeout: 900_000 });
    t.setup["agent-browser"] = true;
    t.toolsSkipped = false;
    privateJson(root, toolsPath, t);
  }
  if (t.toolsSkipped) {
    t.toolsSkipped = false;
    privateJson(root, toolsPath, t);
  }
}

export function globalApply(
  root: string,
  catalog: Catalog,
  noTools = false,
  upgradeTools = false,
  injectedSources?: Sources,
  dryRun = false,
): void {
  checkPending(root, globalState);
  const inputs: Record<string, Snapshot> = {
    [lockPath]: snapshot(root, lockPath),
    [toolsPath]: snapshot(root, toolsPath),
    [catalogOverlayPath]: snapshot(root, catalogOverlayPath),
  };
  const old = state(root);
  const want = desired(catalog);
  validateRecipe(want, true);
  const wantPlugins = want.plugins ?? [];
  preflightGlobalPlugins(root, wantPlugins);
  const ownsSources = !injectedSources;
  const sources = injectedSources ?? new Sources();
  try {
    const prefetchedPlugins = verifyGlobalPluginSources(root, wantPlugins, sources);
    const generated = compile(root, want, old, sources, true);
    const p = reconcile(root, generated, old, true);
    // Fail on unsafe Cargo config before invoking package managers.
    const cargo = noTools ? null : cargoOperation(root);
    if (dryRun) {
      const nextLock = sealLock(key(want), want, p.records);
      const previewOps: Op[] = [
        ...p.operations,
        { path: lockPath, before: inputs[lockPath], after: file(json(nextLock), 0o600) },
      ];
      if (cargo) previewOps.push(cargo);
      const planned = previewOps.filter((o) => !same(o.before, o.after));
      const toolActions: string[] = [];
      if (!noTools) {
        const t = tools(root);
        for (const [binary, formula] of want.tools) {
          if (!available(binary)) toolActions.push(`install ${formula}`);
          else if (upgradeTools && t.owned[binary] === formula) toolActions.push(`upgrade ${formula}`);
        }
        for (const setupBin of declaredNativeSetups(want)) {
          if (upgradeTools || !t.setup[setupBin]) toolActions.push(`setup ${setupBin}`);
        }
      }
      const pluginActions = [
        ...globalPluginPending(root, wantPlugins),
        ...globalWorkspacePending(root, wantPlugins),
      ];
      for (const o of planned) {
        console.log((o.after === null ? "[-]" : o.before === null ? "[+]" : "[~]") + " " + o.path);
      }
      for (const action of toolActions) {
        console.log("[tool] " + action);
      }
      for (const action of pluginActions) {
        console.log("[plugin] " + action);
      }
      console.log(
        planned.length || toolActions.length || pluginActions.length
          ? `Dry run: ${planned.length} file change(s), ${toolActions.length} tool action(s), and ${pluginActions.length} plugin action(s) planned; no files were modified.`
          : "Dry run: global environment already matches desired state.",
      );
      return;
    }
    assertSnapshots(root, { ...p.observations, ...inputs });
    withLock(root, globalState, () => {
      assertSnapshots(root, { ...p.observations, ...inputs });
      if (!noTools) ensureTools(root, want, upgradeTools);
      // Gortex owns separate marked blocks in these instruction files.
      // Re-observe those files only; all other original observations remain guarded.
      const nativeInstructionPaths = new Set([".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/GEMINI.md"]);
      const unchanged = Object.fromEntries(
        Object.entries(p.observations).filter(([name]) => noTools || !nativeInstructionPaths.has(name)),
      );
      assertSnapshots(root, {
        ...unchanged,
        [lockPath]: inputs[lockPath],
        [catalogOverlayPath]: inputs[catalogOverlayPath],
      });
      const fresh = reconcile(root, generated, old, true);
      const nextLock = sealLock(key(want), want, fresh.records);
      const finalOps: Op[] = [
        ...fresh.operations,
        { path: lockPath, before: inputs[lockPath], after: file(json(nextLock), 0o600) },
      ];
      if (noTools) {
        const curTools = tools(root);
        if (!curTools.toolsSkipped) {
          finalOps.push({
            path: toolsPath,
            before: inputs[toolsPath],
            after: file(json({ ...curTools, toolsSkipped: true }), 0o600),
          });
        }
      }
      // Re-compute cargoOperation inside the lock after ensureTools() to close any Cargo config TOCTOU window.
      const freshCargo = noTools ? null : cargoOperation(root);
      if (freshCargo) finalOps.push(freshCargo);
      validateGlobalWorkspacePlugins(
        root,
        wantPlugins,
        generated,
        new Set(finalOps.filter((o) => o.after === null).map((o) => o.path)),
      );
      transaction(
        root,
        globalState,
        finalOps,
        {
          ...fresh.observations,
          ...unchanged,
          [lockPath]: inputs[lockPath],
          [catalogOverlayPath]: inputs[catalogOverlayPath],
        },
        () => {
          assertGlobalWorkspacePayloads(root, wantPlugins);
          requireThat(!drift(root, nextLock).length, "Global package inventory changed during apply");
        },
      );
      pruneGlobalWorkspaceValidations(root, wantPlugins);
      applyGlobalPlugins(root, wantPlugins, prefetchedPlugins, sources);
    });
    console.log(
      noTools
        ? "Global instructions/skills applied; tool installation explicitly skipped."
        : "Global tools and configuration applied; actual agent/daemon sessions not verified.",
    );
  } finally {
    if (ownsSources) sources.close();
  }
}
