import path from "node:path";
import fs from "node:fs";
import {
  activeHarnessSet,
  component,
  exact,
  hash,
  id,
  key,
  MANAGED_HOME_PATH_RE,
  MANAGED_REPO_PATH_RE,
  object,
  parseFrontmatter,
  relative,
  requireThat,
  skillBase,
  specialistName,
  stableKey,
  validateRecipe,
  type GlobalRecipe,
  type Harness,
  type NativePlugin,
  type Recipe,
  type Skill,
} from "./model.ts";
import {
  content,
  file,
  fingerprint,
  link,
  lstat,
  parseJsonFile,
  safe,
  same,
  snapshot,
  type Op,
  type Snapshot,
} from "./fs.ts";
import { Sources } from "./sources.ts";

export type Wanted = { value: Exclude<Snapshot, null>; block?: boolean; bundle?: string };
export type Receipt = { hash: string; owned: boolean; kind: string; bundle?: string; created?: boolean };
export type Lock = {
  schema: 1 | 2;
  manifest: string;
  recipe: Recipe | GlobalRecipe | null;
  files: Record<string, Receipt>;
  integrity?: string;
};
export type DriftEntry = { path: string; status: string };

export const begin = "<!-- agent-env:begin -->";
export const end = "<!-- agent-env:end -->";

export function sealLock(
  manifest: string,
  recipeValue: Recipe | GlobalRecipe | null,
  files: Record<string, Receipt>,
): Lock {
  const data = { schema: 2 as const, manifest, recipe: recipeValue, files };
  return { ...data, integrity: stableKey(data) };
}

export const emptyLock = (): Lock => sealLock("", null, {});

// Git preserves the binary executable bit, not arbitrary POSIX mode bits.
// Normalize any executable mode (0o755, 0o750, 0o700 under umask 027/077) to 0o111 while keeping schema-2 lock compatibility.
const receiptFingerprint = (s: Snapshot): string | null =>
  s === null ? null : s.kind === "file" ? fingerprint({ ...s, mode: s.mode & 0o111 ? 0o111 : 0 }) : fingerprint(s);

export function managedPath(p: string, global: boolean): void {
  relative(p);
  requireThat((global ? MANAGED_HOME_PATH_RE : MANAGED_REPO_PATH_RE).test(p), "Unrecognized managed path: " + p);
}

export function validateLock(lock: unknown, global = false): Lock {
  const obj = lock as Record<string, any> | null;
  requireThat(obj && [1, 2].includes(obj.schema), "Unsupported lock schema; preserve the lock for migration");
  exact(
    obj,
    obj.schema === 2 ? ["schema", "manifest", "recipe", "files", "integrity"] : ["schema", "manifest", "recipe", "files"],
    "lock",
  );
  requireThat(
    typeof obj.manifest === "string" && (obj.manifest === "" || /^[0-9a-f]{64}$/.test(obj.manifest)),
    "Invalid manifest digest in lock",
  );
  requireThat(obj.files && typeof obj.files === "object" && !Array.isArray(obj.files), "Invalid file inventory in lock");
  if (obj.manifest) validateRecipe(obj.recipe, global);
  else requireThat(obj.recipe === null && Object.keys(obj.files).length === 0, "Incomplete lock");
  for (const [p, r] of Object.entries(obj.files) as [string, Receipt][]) {
    managedPath(p, global);
    requireThat(
      r &&
        Object.keys(r).every((k) => ["hash", "owned", "kind", "bundle", "created"].includes(k)) &&
        /^[0-9a-f]{64}$/.test(r.hash) &&
        typeof r.owned === "boolean" &&
        ["file", "link", "block"].includes(r.kind),
      "Invalid receipt: " + p,
    );
    requireThat(r.bundle === undefined || /^[0-9a-f]{64}$/.test(r.bundle), "Invalid bundle identity: " + p);
    requireThat(r.created === undefined || typeof r.created === "boolean", "Invalid creation receipt: " + p);
  }
  if (obj.schema === 2) {
    const { integrity, ...data } = obj;
    requireThat(
      integrity === stableKey(data),
      "Lock integrity mismatch (recipe or complete file inventory changed). Restore it from Git/backup; do not delete it to suppress the error.",
    );
  }
  return obj as Lock;
}

function blockText(text: string): string {
  return begin + "\n" + text.trimEnd() + "\n" + end;
}

function blockRange(s: string) {
  const starts = s.split(begin).length - 1;
  const ends = s.split(end).length - 1;
  requireThat(starts === ends && starts <= 1, "Malformed or duplicate AgentEnv instruction block");
  if (!starts) return null;
  const start = s.indexOf(begin);
  const stop = s.indexOf(end, start);
  requireThat(stop >= start, "Invalid AgentEnv instruction marker order");
  return { start, stop: stop + end.length, raw: s.slice(start, stop + end.length) };
}

export function receiptActual(root: string, p: string, r: Receipt): string | null {
  const snap = snapshot(root, p);
  if (!snap) return null;
  if (r.kind === "block") {
    requireThat(snap.kind === "file", "Instruction file is not regular: " + p);
    const b = blockRange(content(snap).toString());
    return b ? hash(b.raw) : null;
  }
  return receiptFingerprint(snap);
}

// Shared packages are complete inventories, not overlays over arbitrary files.
// Local skill payloads deliberately allow private notes and runtime artifacts.
function sharedSkillBases(paths: string[]): string[] {
  return [
    ...new Set(
      paths.flatMap((p) => {
        const m = p.match(/^(.*?\.agents\/(?:skills|library)\/[^/]+)\/SKILL\.md$/);
        return m ? [m[1]] : [];
      }),
    ),
  ];
}

function extraSkillPaths(root: string, paths: string[], bases = sharedSkillBases(paths)): string[] {
  const known = new Set(paths);
  const extras: string[] = [];
  for (const base of bases) {
    const dir = safe(root, base);
    const st = lstat(dir);
    if (!st) continue;
    requireThat(st.isDirectory() && !st.isSymbolicLink(), "Unsafe shared skill directory: " + base);
    const walk = (relativePath: string) => {
      for (const name of fs.readdirSync(safe(root, relativePath))) {
        const p = relativePath + "/" + name;
        const stat = lstat(safe(root, p));
        requireThat(stat !== null, "File disappeared during inspection: " + p);
        if (stat.isDirectory() && !stat.isSymbolicLink()) walk(p);
        else if (!known.has(p)) extras.push(p);
      }
    };
    walk(base);
  }
  return extras;
}

export function drift(root: string, lock: Lock): DriftEntry[] {
  const changes: DriftEntry[] = Object.entries(lock.files).flatMap(([p, r]) => {
    const actual = receiptActual(root, p, r);
    return actual === r.hash ? [] : [{ path: p, status: actual === null ? "missing" : "modified" }];
  });
  return [
    ...changes,
    ...extraSkillPaths(root, Object.keys(lock.files)).map((p) => ({
      path: p,
      status: "unmanaged package file",
    })),
  ];
}

export function compile(
  root: string,
  recipeValue: Recipe | GlobalRecipe,
  prior: Lock,
  sources: Sources,
  global = false,
  local = false,
  harnessOverride?: Harness[],
): Map<string, Wanted> {
  const wanted = new Map<string, Wanted>();
  const add = (p: string, v: Wanted) => {
    managedPath(p, global);
    const old = wanted.get(p);
    requireThat(!old || (old.block === v.block && same(old.value, v.value)), "Generated path collision: " + p);
    wanted.set(p, v);
  };
  const emit = (p: string, text: string, block = false) =>
    add(p, { value: file(block ? blockText(text) : text), block });

  function bundle(base: string, spec: Skill | NativePlugin, kind: "skill" | "plugin" = "skill") {
    const group = key({ adapter: 1, base, spec, kind });
    const old = Object.entries(prior.files).filter(([, r]) => r.bundle === group);
    // Reject externally modified managed files BEFORE attempting any network re-fetch.
    for (const [p, r] of old) {
      const actual = receiptActual(root, p, r);
      requireThat(actual === null || actual === r.hash, "Managed resource modified outside AgentEnv: " + p);
    }
    // Reuse pinned, already materialized bytes, including in an offline checkout.
    if (prior.schema === 2 && old.length && old.every(([p, r]) => receiptActual(root, p, r) === r.hash)) {
      for (const [p] of old) {
        const snap = snapshot(root, p);
        requireThat(snap !== null, "Missing cached bundle file: " + p);
        add(p, { value: snap, bundle: group });
      }
      return;
    }
    const blobs =
      kind === "skill"
        ? sources.skill(spec as Skill)
        : sources.tree(spec as NativePlugin, (spec as NativePlugin).path || ".", false);
    if (kind === "plugin") {
      const descriptor = blobs.get(".antigravity-plugin/plugin.json") || blobs.get("plugin.json");
      const descriptorPath = blobs.has(".antigravity-plugin/plugin.json")
        ? ".antigravity-plugin/plugin.json"
        : "plugin.json";
      const parsedDesc = descriptor ? parseJsonFile<unknown>(descriptor.data.toString(), descriptorPath) : null;
      requireThat(
        object(parsedDesc) && parsedDesc.name === (spec as NativePlugin).id,
        "Not a matching Antigravity plugin bundle",
      );
    }
    for (const [p, b] of blobs) {
      add(path.posix.join(base, relative(p)), { value: file(b.data, b.mode), bundle: group });
    }
  }

  if (global) {
    const g = recipeValue as GlobalRecipe;
    const harnesses = activeHarnessSet(g.harnesses);
    if (g.architecture) emit(".agent-env/library/architecture-rules.md", g.architecture);
    const instructions = g.protocol
      ? g.protocol +
        (g.architecture
          ? "\nFor structural work, read the detailed architecture reference at ~/.agent-env/library/architecture-rules.md.\n"
          : "\n")
      : [
          "AgentEnv global setup. Follow the current repository's instructions and verification commands first.",
          "Load the `engineering-protocol` skill for general engineering/verification rules, and load the `architecture-rules` skill when designing or coding new modules/boundaries or performing code/architecture reviews.",
          "",
        ].join("\n");
    if (harnesses.has("claude")) emit(".claude/CLAUDE.md", instructions, true);
    if (harnesses.has("codex")) emit(".codex/AGENTS.md", instructions, true);
    if (harnesses.has("antigravity")) emit(".gemini/GEMINI.md", instructions, true);
    const linkDirs = [
      ...(harnesses.has("claude") ? [".claude/skills"] : []),
      ...(harnesses.has("antigravity") ? [".gemini/config/skills", ".gemini/antigravity-cli/skills"] : []),
    ];
    for (const s of g.skills) {
      const base = ".agents/skills/" + id(s.name);
      bundle(base, s);
      for (const dir of linkDirs) {
        const p = dir + "/" + s.name;
        add(p, { value: link(path.posix.relative(path.posix.dirname(p), base)) });
      }
    }
    if (harnesses.has("antigravity")) {
      for (const p of (g.plugins ?? []).filter((pl) => pl.agent === "antigravity")) {
        bundle(".gemini/config/plugins/" + id(p.id), p, "plugin");
      }
    }
    return wanted;
  }

  const r = recipeValue as Recipe;
  const harnesses = activeHarnessSet(harnessOverride ?? r.harnesses);
  const hasClaude = harnesses.has("claude");
  const hasCodex = harnesses.has("codex");
  const hasAntigravity = harnesses.has("antigravity");
  const hasAgentsDoc = hasCodex || hasAntigravity;
  const rootDocName = hasAgentsDoc ? "AGENTS.md" : "CLAUDE.md";
  const route: string[] = [];
  const components: string[] = [];
  const emitRouting = !local && (r.scopes.length > 0 || r.plugins.length > 0 || Boolean(r.architecture));
  const archGuidance = r.architecture
    ? "Read .agents/library/architecture-rules.md when planning structural changes. Keep architecture, boundaries and verification consistent."
    : "Load the architecture-rules skill when designing or coding new modules/boundaries or performing code/architecture reviews. Keep architecture, boundaries and verification consistent.";
  if (r.architecture) emit(".agents/library/architecture-rules.md", r.architecture);
  for (const scope of r.scopes) {
    component(scope.path);
    const names: string[] = [];
    for (const s of scope.skills) {
      const base = skillBase(scope.path, s);
      bundle(base, s);
      if (hasClaude && s.policy !== "private") {
        const p = path.posix.join(scope.path, ".claude/skills", s.name);
        add(p, { value: link(path.posix.relative(path.posix.dirname(p), base)) });
      }
    }
    for (const agent of scope.agents) {
      const n = specialistName(scope.path, agent.name);
      names.push(n);
      const desc = agent.description + " Component: " + scope.path + ".";
      const refs = agent.skills.map((s) => {
        const spec = scope.skills.find((v) => v.name === s);
        requireThat(spec, "Missing skill for specialist: " + s);
        return "- " + skillBase(scope.path, spec) + "/SKILL.md";
      });
      const startLine =
        scope.path === "."
          ? `Start at the repository root and read ${rootDocName}.`
          : `Start at the repository root; read its ${rootDocName} and ${path.posix.join(scope.path, rootDocName)}.`;
      const bodyLines = [
        `You are the ${agent.name} specialist. Own implementation and verification for ${scope.path}.`,
        startLine,
        archGuidance,
        ...(refs.length
          ? [
              "Read these repository-root-relative skill files only when relevant to the task. Do not preload all instructions:",
              ...refs,
            ]
          : []),
        ...(agent.body?.trim() ? [agent.body.trim()] : []),
        "You may inspect other components to understand contracts. Coordinate cross-component writes with the parent; delegate through native subagents only if supported, otherwise return a request to the coordinator. Keep release/signing changes explicitly authorized. Return concise changes, checks, evidence and unresolved risks.",
      ];
      const body = bodyLines.join("\n");
      if (hasAntigravity) {
        emit(
          `.agents/agents/${n}/agent.md`,
          `---\nname: ${n}\ndescription: ${JSON.stringify(desc)}\nsubagent: true\n---\n\n${body}\n`,
        );
      }
      if (hasClaude) {
        emit(
          `.claude/agents/${n}.md`,
          `---\nname: ${n}\ndescription: ${JSON.stringify(desc)}\n---\n\n${body}\n`,
        );
      }
      if (hasCodex) {
        emit(
          `.codex/agents/${n}.toml`,
          `name = ${JSON.stringify(n)}\ndescription = ${JSON.stringify(desc)}\ndeveloper_instructions = ${JSON.stringify(body)}\n`,
        );
      }
      route.push("- " + n + ": " + desc);
    }
    if (emitRouting && scope.path !== ".") {
      const profileSummary = scope.profiles.length ? scope.profiles.join(", ") : "external skills";
      const specialistSummary = names.length ? `; native specialists: ${names.join(", ")}` : "";
      components.push(`${scope.path} (${profileSummary})`);
      const componentBody = `Component: ${scope.path}. Profiles: ${profileSummary}.\nUse the repository architecture and the relevant local skills${specialistSummary}.\nVerify using this component's actual checks and tests.`;
      if (hasAgentsDoc) {
        emit(path.posix.join(scope.path, "AGENTS.md"), componentBody, true);
        if (hasClaude) emit(path.posix.join(scope.path, "CLAUDE.md"), "@AGENTS.md", true);
      } else if (hasClaude) {
        emit(path.posix.join(scope.path, "CLAUDE.md"), componentBody, true);
      }
    }
  }
  if (emitRouting) {
    const rootRoutingBody = [
      "AgentEnv project routing. Keep this coordinator context concise. Follow the repository's existing instructions and conventions.",
      r.architecture
        ? "All code work follows cohesive domain boundaries, dependency direction, explicit contracts, vertical slices where appropriate and relevant verification. Read .agents/library/architecture-rules.md for structural work."
        : "Load the architecture-rules skill when designing or coding new modules, boundaries, or abstractions, and when performing architecture or code reviews.",
      "For cross-component work, settle requirements and interface contracts, delegate substantial component tasks to the native specialists, then integrate and verify. Small changes may stay in the main context. Do not preload all skills or ask AgentEnv to route tasks.",
      ...components.map((s) => "- Component: " + s),
      ...(route.length ? ["Available specialist roles:", ...route] : []),
      "A specialist can read other components but should coordinate writes; if nested delegation is unavailable, the parent assigns follow-up work. Detailed specialist-only knowledge is outside automatic discovery. Do not publish, rotate credentials or make production changes without explicit authorization.",
    ].join("\n");
    if (hasAgentsDoc) {
      emit("AGENTS.md", rootRoutingBody, true);
      if (hasClaude) emit("CLAUDE.md", "@AGENTS.md", true);
    } else if (hasClaude) {
      emit("CLAUDE.md", rootRoutingBody, true);
    }
  }
  if (hasAntigravity) {
    for (const p of r.plugins.filter((p) => p.agent === "antigravity")) {
      bundle(".agents/plugins/" + id(p.id), p, "plugin");
    }
  }
  if (local) return localize(wanted, r, harnesses);
  return wanted;
}

// Local payloads and native adapters have reserved namespaces; exclusions never match shared files.
export function localPluginBase(name: string): string {
  return ".agents/.local/plugins/" + id(name);
}

function localSkillName(name: string): string {
  id(name);
  return "agent-env-local-" + (name.length <= 48 ? name : name.slice(0, 35) + "-" + hash(name).slice(0, 12));
}

function rewriteFrontmatterName(raw: string, newName: string): string {
  const fm = parseFrontmatter(raw);
  requireThat(fm !== null, "Local skill SKILL.md requires YAML frontmatter");
  const updatedHeader = fm.header.replace(/^name:.*$/m, "name: " + newName);
  return `---\n${updatedHeader}\n---\n${fm.body}`;
}

function localize(wanted: Map<string, Wanted>, r: Recipe, harnesses: Set<Harness>): Map<string, Wanted> {
  const result = new Map<string, Wanted>();
  for (const [p, v] of wanted) {
    if (p.startsWith(".agents/.local/")) result.set(p, v);
  }
  const skillLinkDirs = [
    ...(harnesses.has("codex") || harnesses.has("antigravity") ? [".agents/skills"] : []),
    ...(harnesses.has("claude") ? [".claude/skills"] : []),
  ];
  for (const scope of r.scopes) {
    for (const spec of scope.skills) {
      const from = skillBase(scope.path, spec);
      const localName = localSkillName(spec.name);
      const to = ".agents/.local/skills/" + hash(scope.path).slice(0, 12) + "/" + localName;
      for (const [p, v] of wanted) {
        if (!p.startsWith(from + "/")) continue;
        const output =
          p === from + "/SKILL.md" && v.value.kind === "file"
            ? { ...v, value: file(rewriteFrontmatterName(content(v.value).toString(), localName), v.value.mode) }
            : v;
        result.set(to + p.slice(from.length), output);
      }
      if (spec.policy !== "private") {
        for (const dir of skillLinkDirs) {
          const alias = path.posix.join(scope.path, dir, localName);
          result.set(alias, { value: link(path.posix.relative(path.posix.dirname(alias), to)) });
        }
      }
    }
  }
  if (harnesses.has("antigravity")) {
    for (const p of r.plugins.filter((p) => p.agent === "antigravity")) {
      const from = ".agents/plugins/" + id(p.id);
      const to = localPluginBase(p.id);
      for (const [name, v] of wanted) {
        if (name.startsWith(from + "/")) result.set(to + name.slice(from.length), v);
      }
      const alias = ".agents/plugins/agent-env-local-" + p.id;
      result.set(alias, { value: link(path.posix.relative(path.posix.dirname(alias), to)) });
    }
  }
  return result;
}

function stripBlockCleanly(original: string, start: number, stop: number): string {
  let before = original.slice(0, start);
  let after = original.slice(stop);
  if (after.startsWith("\r\n")) after = after.slice(2);
  else if (after.startsWith("\n")) after = after.slice(1);
  if (before.endsWith("\r\n\r\n")) before = before.slice(0, -2);
  else if (before.endsWith("\n\n")) before = before.slice(0, -1);
  return before + after;
}

export function reconcile(root: string, desired: Map<string, Wanted>, old: Lock, global = false) {
  const records: Record<string, Receipt> = Object.create(null);
  const operations: Op[] = [];
  const observations: Record<string, Snapshot> = {};

  for (const p of [...new Set([...desired.keys(), ...Object.keys(old.files)])].sort()) {
    managedPath(p, global);
    const before = snapshot(root, p);
    const wanted = desired.get(p);
    const previous = old.files[p];
    observations[p] = before;
    if (previous) {
      const observed = receiptActual(root, p, previous);
      requireThat(observed === null || observed === previous.hash, "Managed resource modified outside AgentEnv: " + p);
    }
    if (wanted?.block || previous?.kind === "block") {
      requireThat(!before || before.kind === "file", "Instruction collision (symlink or non-file): " + p);
      const original = before ? content(before).toString() : "";
      const b = blockRange(original);
      const next = wanted ? content(wanted.value).toString() : null;
      requireThat(!b || previous || b.raw === next, "Unmanaged AgentEnv instruction block: " + p);
      if (previous && !previous.owned && b && b.raw !== next && wanted) {
        throw new Error("Unowned instruction block conflict: " + p);
      }
      let result = original;
      if (next) {
        result = b
          ? original.slice(0, b.start) + next + original.slice(b.stop)
          : original + (original && !original.endsWith("\n") ? "\n" : "") + (original ? "\n" : "") + next + "\n";
        records[p] = {
          kind: "block",
          hash: hash(next),
          owned: previous?.owned || !b,
          created: previous?.created || !before,
        };
      } else if (previous?.owned && b) {
        result = stripBlockCleanly(original, b.start, b.stop);
      }
      const after: Snapshot =
        !next && previous?.created && !result.trim() ? null : file(result, before?.kind === "file" ? before.mode : 0o644);
      if ((before || next) && !same(before, after)) operations.push({ path: p, before, after });
      continue;
    }
    if (wanted) {
      const identical = receiptFingerprint(before) === receiptFingerprint(wanted.value);
      requireThat(!before || previous?.owned || identical, "Unmanaged file/link collision: " + p);
      const owned = previous?.owned || !before;
      records[p] = {
        hash: receiptFingerprint(wanted.value)!,
        kind: wanted.value.kind,
        owned,
        ...(wanted.bundle ? { bundle: wanted.bundle } : {}),
      };
      if (!identical) operations.push({ path: p, before, after: wanted.value });
    } else if (previous?.owned && before) {
      operations.push({ path: p, before, after: null });
    }
  }

  const known = [...new Set([...desired.keys(), ...Object.keys(old.files)])];
  // Retiring a recorded file is permitted only when an actual owned deletion
  // is planned. Observed old files that survive are extras in retained bundles.
  const permitted = [...desired.keys(), ...operations.filter((o) => o.after === null).map((o) => o.path)];
  const retainedExtras = extraSkillPaths(root, permitted, sharedSkillBases([...desired.keys()]));
  const extras = [...new Set([...extraSkillPaths(root, known), ...retainedExtras])];
  requireThat(
    !extras.length,
    "Unmanaged files in shared skill; move them outside the package before applying: " + extras.slice(0, 5).join(", "),
  );
  return { records, operations, observations };
}
