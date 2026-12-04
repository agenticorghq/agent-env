import fs from "node:fs";
import path from "node:path";
import {
  activeHarnessSet,
  compareCodepoints,
  component,
  empty,
  expand,
  id,
  isAllHarnesses,
  json,
  key,
  normalizeHarnesses,
  object,
  recipe,
  relative,
  requireThat,
  revision,
  source,
  validateManifest,
  type Catalog,
  type Harness,
  type Manifest,
  type NativePlugin,
  type Recipe,
} from "./model.ts";
import {
  assertSnapshots,
  checkPending,
  content,
  file,
  lstat,
  parseJsonFile,
  safe,
  same,
  snapshot,
  transaction,
  withLock,
  type Op,
  type Snapshot,
} from "./fs.ts";
import { ensureIgnored } from "./git-exclude.ts";
import {
  compile,
  drift,
  emptyLock,
  reconcile,
  sealLock,
  validateLock,
  type DriftEntry,
  type Lock,
} from "./render.ts";
import { available, command } from "./exec.ts";
import { head, repoGit, Sources } from "./sources.ts";
import {
  applyPlugins,
  assertWorkspacePayloads,
  pluginPending,
  preflightPlugins,
  pruneWorkspaceValidations,
  validateWorkspacePlugins,
  verifyPluginSources,
  workspacePending,
} from "./plugins.ts";

export const sharedPath = ".agents/env.json";
export const localPath = ".agents/env.local.json";
export const sharedLock = ".agents/env.lock.json";
export const state = ".agents/.state";
export const localLock = state + "/local.lock.json";

export function gitRoot(cwd: string): string {
  return fs.realpathSync(repoGit(["rev-parse", "--show-toplevel"], cwd).toString().trim());
}

export function readProject(root: string) {
  checkPending(root, state);
  const inputs: Record<string, Snapshot> = {};
  const read = <T>(p: string, fallback: T): T => {
    const s = snapshot(root, p);
    inputs[p] = s;
    if (!s) return fallback;
    requireThat(s.kind === "file", "Input must be a regular file: " + p);
    return parseJsonFile<T>(content(s).toString(), safe(root, p));
  };
  const shared = validateManifest(read(sharedPath, empty()));
  const local = validateManifest(read(localPath, empty()), true);
  const sharedState = validateLock(read(sharedLock, emptyLock()));
  const localState = validateLock(read(localLock, emptyLock()));
  requireThat(
    inputs[sharedPath] || !inputs[sharedLock],
    "Missing shared declaration with existing lock. Restore .agents/env.json; use an explicit empty declaration to remove resources.",
  );
  requireThat(
    inputs[localPath] || !inputs[localLock],
    "Missing local declaration with existing lock. Restore .agents/env.local.json; use an explicit empty declaration to remove resources.",
  );
  for (const p of [
    state + "/native-plugins.json",
    state + "/plugin-actions.json",
    state + "/plugin-validations.json",
  ]) {
    inputs[p] = snapshot(root, p);
  }
  for (const p of [state + "/native-plugins.json", state + "/plugin-actions.json"]) {
    if (!inputs[p]) continue;
    const data = parseJsonFile<unknown>(content(inputs[p]).toString(), safe(root, p));
    requireThat(object(data) && object(data.entries), "Invalid native state: " + p);
    for (const entry of Object.values(data.entries as Record<string, unknown>)) {
      requireThat(object(entry), "Invalid native state entry: " + p);
      const declaration = entry.scope === "local" ? localPath : sharedPath;
      requireThat(inputs[declaration], "Missing declaration with recorded native ownership/intent: " + declaration);
    }
  }
  return {
    shared,
    local,
    sharedLock: sharedState,
    localLock: localState,
    hasShared: !!inputs[sharedPath],
    hasLocal: !!inputs[localPath],
    inputs,
  };
}

function nonempty(m: Manifest): boolean {
  return Object.keys(m.components).length > 0 || m.skills.length > 0 || m.plugins.length > 0;
}

export function resolveRecipe(
  catalog: Catalog,
  m: Manifest,
  lock: Lock,
  local: boolean,
  update: boolean,
  priorManifest?: Manifest,
): Recipe {
  if (!update && lock.recipe && lock.manifest === key(m)) return lock.recipe as Recipe;
  if (!nonempty(m)) {
    const emptyRec = recipe(catalog, m, local);
    emptyRec.architecture = "";
    return emptyRec;
  }
  // When mutating one component scope without --update, reuse unchanged locked scopes directly
  // without expanding them against the live catalog (so retired custom profiles in sibling scopes do not crash)
  // and preserve the locked architecture/version until an explicit `agent-env update`.
  if (!update && lock.recipe && priorManifest && lock.manifest === key(priorManifest)) {
    const priorRecipe = lock.recipe as Recipe;
    const priorByPath = new Map(priorRecipe.scopes.map((s) => [s.path, s]));
    const scopeSignature = (manifest: Manifest, scopePath: string) =>
      key({
        profiles: Object.hasOwn(manifest.components, scopePath) ? manifest.components[scopePath] : [],
        skills: manifest.skills.filter((s) => s.path === scopePath),
      });
    const allPaths = new Set<string>([...Object.keys(m.components), ...m.skills.map((s) => s.path)]);
    const preservedScopes: Recipe["scopes"] = [];
    const changedManifest: Manifest = { schema: 1, components: {}, skills: [], plugins: [] };
    for (const scopePath of allPaths) {
      const priorScope = priorByPath.get(scopePath);
      if (priorScope && scopeSignature(m, scopePath) === scopeSignature(priorManifest, scopePath)) {
        preservedScopes.push(structuredClone(priorScope));
      } else {
        if (Object.hasOwn(m.components, scopePath)) {
          changedManifest.components[scopePath] = m.components[scopePath];
        }
        for (const s of m.skills) {
          if (s.path === scopePath) changedManifest.skills.push(s);
        }
      }
    }
    const freshChanged =
      Object.keys(changedManifest.components).length > 0 || changedManifest.skills.length > 0
        ? recipe(catalog, changedManifest, local)
        : null;
    const pluginMap = new Map<string, NativePlugin>();
    const addPlugin = (spec: NativePlugin, label: string) => {
      const k = spec.agent + ":" + spec.id;
      const existing = pluginMap.get(k);
      requireThat(!existing || key(existing) === key(spec), `${label} plugin conflicts with another declaration: ${k}`);
      if (!existing) pluginMap.set(k, spec);
    };
    const priorManifestKeys = new Set(priorManifest.plugins.map((p) => p.agent + ":" + p.id));
    for (const s of preservedScopes) {
      const allKnown = s.profiles.every((n) => Object.hasOwn(catalog.profiles, n));
      if (allKnown) {
        for (const pl of expand(catalog, s.profiles).plugins) {
          addPlugin(catalog.plugins![pl], "Profile");
        }
      } else {
        for (const p of priorRecipe.plugins) {
          if (!priorManifestKeys.has(p.agent + ":" + p.id)) addPlugin(p, "Locked profile");
        }
      }
    }
    for (const p of freshChanged?.plugins ?? []) addPlugin(p, "Profile");
    for (const p of m.plugins) addPlugin(p, "Manifest");
    const harnesses = local || isAllHarnesses(m.harnesses) ? undefined : normalizeHarnesses(m.harnesses);
    const enabledHarnesses = activeHarnessSet(harnesses);
    return {
      version: priorRecipe.version,
      architecture: local ? "" : (priorRecipe.architecture || catalog.architecture || ""),
      ...(harnesses ? { harnesses } : {}),
      scopes: [...preservedScopes, ...(freshChanged?.scopes ?? [])].sort((a, b) => compareCodepoints(a.path, b.path)),
      plugins: [...pluginMap.values()].filter((p) => enabledHarnesses.has(p.agent)),
    };
  }
  return recipe(catalog, m, local);
}

export function validatePaths(root: string, manifest: Manifest): void {
  const dirs = new Set([...Object.keys(manifest.components), ...manifest.skills.map((s) => s.path)]);
  for (const p of dirs) {
    component(p);
    if (p !== ".") {
      const q = safe(root, p + "/.agent-env-path-check");
      const d = path.dirname(q);
      const st = lstat(d);
      requireThat(st?.isDirectory() && !st.isSymbolicLink(), "Component directory missing or unsafe: " + p);
    }
  }
}

function op(root: string, p: string, value: Snapshot): Op {
  return { path: p, before: snapshot(root, p), after: value };
}

function opPreservingMode(root: string, p: string, data: string, defaultMode = 0o644): Op {
  const before = snapshot(root, p);
  const mode = before?.kind === "file" ? before.mode : defaultMode;
  return { path: p, before, after: file(data, mode) };
}

export function projectDrift(
  root: string,
  cur: ReturnType<typeof readProject>,
  sr: Recipe = { version: "", architecture: "", scopes: [], plugins: cur.shared.plugins },
  lr: Recipe = { version: "", architecture: "", scopes: [], plugins: cur.local.plugins },
): DriftEntry[] {
  const changes: DriftEntry[] = [];
  for (const [m, l, exists, label] of [
    [cur.shared, cur.sharedLock, cur.hasShared, "shared"],
    [cur.local, cur.localLock, cur.hasLocal, "local"],
  ] as const) {
    if (exists && l.manifest !== key(m)) changes.push({ path: label, status: "desired state changed or not applied" });
    if (l.schema === 1) changes.push({ path: label, status: "legacy lock requires verified apply to migrate" });
    changes.push(...drift(root, l));
  }
  changes.push(
    ...[...pluginPending(root, sr, lr), ...workspacePending(root, sr, lr)].map((p) => ({
      path: p,
      status: "native receipt/config pending",
    })),
  );
  return changes;
}

export function checkProject(root: string, catalog: Catalog, validateOnly = false, jsonOnly = false): number {
  const cur = readProject(root);
  requireThat(cur.hasShared || cur.hasLocal, "Repository not configured; run agent-env profile install <profile>");
  validatePaths(root, cur.shared);
  validatePaths(root, cur.local);
  const sr = resolveRecipe(catalog, cur.shared, cur.sharedLock, false, false);
  const lr = resolveRecipe(catalog, cur.local, cur.localLock, true, false);
  if (validateOnly) {
    if (jsonOnly) {
      console.log(json({ root, valid: true }).trimEnd());
    } else {
      console.log("Repository declarations valid (no runtime checks).");
    }
    return 0;
  }
  const changes = projectDrift(root, cur, sr, lr);
  if (jsonOnly) {
    console.log(json({ root, clean: changes.length === 0, drift: changes }).trimEnd());
    return changes.length ? 1 : 0;
  }
  for (const c of changes) console.log("[" + c.status + "] " + c.path);
  console.log(
    changes.length
      ? "Repository drift detected."
      : "No observed repository file drift; native CLI/runtime discovery unverified.",
  );
  return changes.length ? 1 : 0;
}

export type ApplyProjectOptions = {
  shared?: Manifest;
  local?: Manifest;
  update?: boolean;
  dryRun?: boolean;
  expectedInputs?: Record<string, Snapshot>;
  noHooks?: boolean;
  sources?: Sources;
};

export function applyProject(root: string, catalog: Catalog, options: ApplyProjectOptions = {}): void {
  if (options.expectedInputs) assertSnapshots(root, options.expectedInputs);
  const current = readProject(root);
  const shared = validateManifest(options.shared ?? current.shared);
  const local = validateManifest(options.local ?? current.local, true);
  const hasShared = current.hasShared || options.shared !== undefined;
  const hasLocal = current.hasLocal || options.local !== undefined;
  requireThat(hasShared || hasLocal, "Repository not configured; run agent-env profile install <profile>");
  validatePaths(root, shared);
  validatePaths(root, local);
  const sr = resolveRecipe(catalog, shared, current.sharedLock, false, !!options.update, current.shared);
  const lr = resolveRecipe(catalog, local, current.localLock, true, !!options.update, current.local);
  preflightPlugins(root, sr, lr);
  const ownsSources = !options.sources;
  const sources = options.sources ?? new Sources();
  try {
    // All network reads, plugin source verification, and collision checks happen before any mutation.
    const prefetchedPlugins = verifyPluginSources(root, sr, lr, sources);
    const sw = compile(root, sr, current.sharedLock, sources);
    const lw = compile(root, lr, current.localLock, sources, false, true, sr.harnesses);
    for (const k of sw.keys()) {
      requireThat(!lw.has(k) && !current.localLock.files[k], "Shared/local generated path collision: " + k);
    }
    for (const k of lw.keys()) {
      requireThat(!current.sharedLock.files[k], "Local path collides with existing shared ownership: " + k);
    }
    const sp = reconcile(root, sw, current.sharedLock);
    const lp = reconcile(root, lw, current.localLock);
    const ops: Op[] = [...sp.operations, ...lp.operations];
    if (hasShared) {
      ops.push(opPreservingMode(root, sharedPath, json(shared), 0o644));
      ops.push(opPreservingMode(root, sharedLock, json(sealLock(key(shared), sr, sp.records)), 0o644));
    }
    if (hasLocal) {
      ops.push(op(root, localPath, file(json(local), 0o600)));
      ops.push(op(root, localLock, file(json(sealLock(key(local), lr, lp.records)), 0o600)));
    }
    if (options.dryRun) {
      const planned = ops.filter((o) => !same(o.before, o.after));
      const pendingNative = [
        ...pluginPending(root, sr, lr),
        ...workspacePending(root, sr, lr),
      ];
      for (const o of planned) {
        console.log((o.after === null ? "[-]" : o.before === null ? "[+]" : "[~]") + " " + o.path);
      }
      for (const p of pendingNative) {
        console.log("[plugin] " + p);
      }
      console.log(
        planned.length || pendingNative.length
          ? `Dry run: ${planned.length} file change(s) and ${pendingNative.length} native plugin action(s) planned; no files were modified.`
          : "Dry run: repository already matches desired state.",
      );
      return;
    }
    // Preserve caller-supplied expectedInputs over late re-reads so concurrent edits are caught under withLock().
    const observations: Record<string, Snapshot> = {
      ...sp.observations,
      ...lp.observations,
      ...current.inputs,
      ...(options.expectedInputs ?? {}),
    };
    assertSnapshots(root, observations);
    withLock(root, state, () => {
      assertSnapshots(root, observations);
      validateWorkspacePlugins(
        root,
        sr,
        lr,
        sw,
        lw,
        new Set(ops.filter((o) => o.after === null).map((o) => o.path)),
      );
      ensureIgnored(root, localPath, [...lw.keys()], [...sw.keys()], Object.keys(current.localLock.files));
      const fileInputs = Object.fromEntries(
        Object.entries(observations).filter(([p]) => p !== state + "/plugin-validations.json"),
      );
      transaction(root, state, ops, fileInputs, () => {
        assertWorkspacePayloads(root, sr, lr);
        requireThat(
          !drift(root, sealLock(key(shared), sr, sp.records)).length,
          "Shared package inventory changed during apply",
        );
        requireThat(
          !drift(root, sealLock(key(local), lr, lp.records)).length,
          "Local managed inventory changed during apply",
        );
      });
      // Only prune removed workspace validation receipts after the file transaction commits.
      pruneWorkspaceValidations(root, sr, lr);
      for (const o of ops.filter((o) => !same(o.before, o.after))) {
        console.log((o.after === null ? "[-]" : o.before === null ? "[+]" : "[~]") + " " + o.path);
      }
      applyPlugins(root, sr, lr, prefetchedPlugins, sources);
    });
    console.log("Repository desired state applied. Native sessions need reload/restart; live skill discovery not tested.");
  } finally {
    if (ownsSources) sources.close();
  }
}

// Every mutating CLI entry point uses this path; the filesystem API remains testable without launching tools.
export function applyProjectWithHooks(root: string, catalog: Catalog, options: ApplyProjectOptions = {}): void {
  applyProject(root, catalog, options);
  if (options.dryRun || options.noHooks) return;
  if (available("gortex")) {
    try {
      command(["gortex", "track", root], root, { interactive: true, timeout: 300_000 });
      console.log("Gortex tracking requested; graph readiness is not verified.");
    } catch (e: unknown) {
      const msg = e instanceof Error ? e.message : String(e);
      console.error(`WARNING: Gortex tracking failed (repository desired state was already applied): ${msg}`);
    }
  } else {
    console.log("Gortex not on PATH. Use agent-env machine apply to install it.");
  }
}

function validatePluginAgent(agent: string, pluginId: string): "claude" | "antigravity" {
  requireThat(
    agent === "claude" || agent === "antigravity",
    "Codex native CLI cannot install project-scoped plugins; use portable skill install",
  );
  if (agent === "claude") {
    requireThat(pluginId.split("@").length === 2, "Use plugin@marketplace");
    pluginId.split("@").forEach(id);
  } else {
    id(pluginId);
  }
  return agent;
}

export function installProjectProfile(
  root: string,
  catalog: Catalog,
  rawProfile: string,
  rawPath = ".",
  noHooks = false,
  sources?: Sources,
  harnesses?: Harness[],
): void {
  const cur = readProject(root);
  const manifest = structuredClone(cur.shared);
  const target = component(rawPath);
  const profileName = id(rawProfile);
  expand(catalog, [profileName]);
  const old = Object.hasOwn(manifest.components, target) ? manifest.components[target] : [];
  manifest.components[target] = [...new Set([...old, profileName])];
  if (harnesses !== undefined) {
    const normalized = normalizeHarnesses(harnesses);
    if (isAllHarnesses(normalized)) delete manifest.harnesses;
    else manifest.harnesses = normalized;
  }
  applyProjectWithHooks(root, catalog, { shared: manifest, expectedInputs: cur.inputs, noHooks, sources });
}

export function setProjectHarnesses(
  root: string,
  catalog: Catalog,
  harnesses: Harness[],
  options: { update?: boolean; dryRun?: boolean; noHooks?: boolean; sources?: Sources } = {},
): void {
  const cur = readProject(root);
  requireThat(cur.hasShared || cur.hasLocal, "Repository not configured; run agent-env profile install <profile>");
  const manifest = structuredClone(cur.shared);
  const normalized = normalizeHarnesses(harnesses);
  if (isAllHarnesses(normalized)) delete manifest.harnesses;
  else manifest.harnesses = normalized;
  applyProjectWithHooks(root, catalog, {
    shared: manifest,
    expectedInputs: cur.inputs,
    update: options.update,
    dryRun: options.dryRun,
    noHooks: options.noHooks,
    sources: options.sources,
  });
}

export function removeProjectProfile(
  root: string,
  catalog: Catalog,
  rawProfile: string,
  rawPath = ".",
  noHooks = false,
  sources?: Sources,
): void {
  const cur = readProject(root);
  const manifest = structuredClone(cur.shared);
  const target = component(rawPath);
  const profileName = id(rawProfile);
  const old = Object.hasOwn(manifest.components, target) ? manifest.components[target] : [];
  requireThat(old.includes(profileName), `Profile not declared at ${target}`);
  const next = old.filter((item) => item !== profileName);
  if (next.length) manifest.components[target] = next;
  else delete manifest.components[target];
  applyProjectWithHooks(root, catalog, { shared: manifest, expectedInputs: cur.inputs, noHooks, sources });
}

export function installExternalSkill(
  root: string,
  catalog: Catalog,
  opts: {
    repo: string;
    skill: string;
    sourcePath: string;
    revision?: string;
    path?: string;
    manual?: boolean;
    local?: boolean;
    noHooks?: boolean;
    sources?: Sources;
  },
): void {
  const cur = readProject(root);
  const isLocal = Boolean(opts.local);
  const manifest = structuredClone(isLocal ? cur.local : cur.shared);
  const target = component(opts.path ?? ".");
  const repo = source(opts.repo);
  const name = id(opts.skill);
  const sourcePath = relative(opts.sourcePath);
  requireThat(!manifest.skills.some((s) => s.name === name && s.path === target), "Skill already declared");
  manifest.skills.push({
    name,
    path: target,
    policy: opts.manual ? "manual" : "auto",
    git: {
      repo,
      revision: opts.revision !== undefined ? revision(opts.revision) : head(repo, opts.sources?.getUrlResolver()),
      path: sourcePath,
    },
  });
  applyProjectWithHooks(root, catalog, {
    ...(isLocal ? { local: manifest } : { shared: manifest }),
    expectedInputs: cur.inputs,
    noHooks: opts.noHooks,
    sources: opts.sources,
  });
}

export function removeExternalSkill(
  root: string,
  catalog: Catalog,
  opts: { name: string; path?: string; local?: boolean; noHooks?: boolean; sources?: Sources },
): void {
  const cur = readProject(root);
  const isLocal = Boolean(opts.local);
  const manifest = structuredClone(isLocal ? cur.local : cur.shared);
  const target = component(opts.path ?? ".");
  const name = id(opts.name);
  const before = manifest.skills.length;
  manifest.skills = manifest.skills.filter((s) => !(s.name === name && s.path === target));
  requireThat(
    manifest.skills.length !== before,
    "External skill not declared (profile-owned skills are removed through their profile)",
  );
  applyProjectWithHooks(root, catalog, {
    ...(isLocal ? { local: manifest } : { shared: manifest }),
    expectedInputs: cur.inputs,
    noHooks: opts.noHooks,
    sources: opts.sources,
  });
}

export function installProjectPlugin(
  root: string,
  catalog: Catalog,
  opts: {
    id: string;
    source: string;
    agent?: string;
    sourcePath?: string;
    revision?: string;
    local?: boolean;
    noHooks?: boolean;
    sources?: Sources;
  },
): void {
  const cur = readProject(root);
  const isLocal = Boolean(opts.local);
  const manifest = structuredClone(isLocal ? cur.local : cur.shared);
  const agent = validatePluginAgent(opts.agent ?? "claude", opts.id);
  const repo = source(opts.source);
  requireThat(!manifest.plugins.some((p) => p.id === opts.id && p.agent === agent), "Plugin already declared");
  requireThat(agent !== "claude" || opts.sourcePath === undefined, "Claude source path comes from its marketplace");
  const spec: NativePlugin = {
    agent,
    id: opts.id,
    repo,
    revision: opts.revision !== undefined ? revision(opts.revision) : head(repo, opts.sources?.getUrlResolver()),
    ...(agent === "antigravity" ? { path: relative(opts.sourcePath ?? ".", true) } : {}),
  };
  manifest.plugins.push(spec);
  applyProjectWithHooks(root, catalog, {
    ...(isLocal ? { local: manifest } : { shared: manifest }),
    expectedInputs: cur.inputs,
    noHooks: opts.noHooks,
    sources: opts.sources,
  });
}

export function removeProjectPlugin(
  root: string,
  catalog: Catalog,
  opts: { id: string; agent?: string; local?: boolean; noHooks?: boolean; sources?: Sources },
): void {
  const cur = readProject(root);
  const isLocal = Boolean(opts.local);
  const manifest = structuredClone(isLocal ? cur.local : cur.shared);
  const agent = validatePluginAgent(opts.agent ?? "claude", opts.id);
  const before = manifest.plugins.length;
  manifest.plugins = manifest.plugins.filter((p) => !(p.id === opts.id && p.agent === agent));
  requireThat(manifest.plugins.length !== before, "Plugin is not declared by AgentEnv");
  applyProjectWithHooks(root, catalog, {
    ...(isLocal ? { local: manifest } : { shared: manifest }),
    expectedInputs: cur.inputs,
    noHooks: opts.noHooks,
    sources: opts.sources,
  });
}
