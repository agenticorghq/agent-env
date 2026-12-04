import { createHash } from "node:crypto";
import { posix } from "node:path";

export const ALL_HARNESSES = ["claude", "codex", "antigravity"] as const;
export type Harness = (typeof ALL_HARNESSES)[number];
export type GitSource = { repo: string; revision: string; path: string };
export type SkillPolicy = "auto" | "manual" | "private";
export type Skill = {
  name: string;
  policy: SkillPolicy;
  git?: GitSource;
  files?: Record<string, string>;
};
export type DeclaredSkill = {
  name: string;
  path: string;
  policy: SkillPolicy;
  git: GitSource;
};
export type NativePlugin = {
  agent: "claude" | "antigravity";
  id: string;
  repo: string;
  revision: string;
  path?: string;
};
export type Manifest = {
  schema: 1;
  harnesses?: Harness[];
  components: Record<string, string[]>;
  skills: DeclaredSkill[];
  plugins: NativePlugin[];
};
export type SpecialistSpec = {
  description: string;
  skills: string[];
  body: string;
};
export type Specialist = SpecialistSpec & { name: string };
export type ProfileSpec = {
  description: string;
  extends: string[];
  skills: string[];
  agents: string[];
  plugins?: string[];
};
export type OverlayMeta = {
  customProfiles: Set<string>;
  extendedProfiles: Set<string>;
  customSpecialists: Set<string>;
  extendedSpecialists: Set<string>;
  customSkills: Set<string>;
  overriddenSkills: Set<string>;
  customPlugins: Set<string>;
  overriddenPlugins: Set<string>;
};
export type Catalog = {
  schema?: number;
  version: string;
  protocol?: string;
  architecture?: string;
  global: { harnesses?: Harness[]; skills: string[]; plugins?: string[]; tools: [string, string][] };
  skills: Record<string, Skill>;
  plugins?: Record<string, NativePlugin>;
  specialists: Record<string, SpecialistSpec>;
  profiles: Record<string, ProfileSpec>;
  _overlay?: OverlayMeta;
};
export type RecipeScope = {
  path: string;
  profiles: string[];
  skills: Skill[];
  agents: Specialist[];
};
export type Recipe = {
  version: string;
  architecture: string;
  harnesses?: Harness[];
  scopes: RecipeScope[];
  plugins: NativePlugin[];
};
export type GlobalRecipe = {
  version: string;
  architecture: string;
  protocol: string;
  harnesses?: Harness[];
  skills: Skill[];
  plugins?: NativePlugin[];
  tools: [string, string][];
};

export type ParsedFrontmatter = {
  header: string;
  body: string;
  name: string | null;
};

const CONTROL_CHARS_RE = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/;
const MARKER_RE = /<!--\s*agent-env:(?:begin|end)\s*-->/;
const FORMULA_RE = /^[a-zA-Z0-9][a-zA-Z0-9_.@+/-]*$/;
const FORBIDDEN_PROTOTYPE_KEYS = new Set([
  "__proto__",
  "constructor",
  "prototype",
  "toString",
  "valueOf",
  "hasOwnProperty",
  "isPrototypeOf",
  "propertyIsEnumerable",
  "toLocaleString",
]);

export const fail = (message: string): never => {
  throw new Error(message);
};

export function requireThat(ok: unknown, message: string): asserts ok {
  if (!ok) fail(message);
}

export const hash = (value: string | Buffer): string =>
  createHash("sha256").update(value).digest("hex");

export const json = (value: unknown): string => JSON.stringify(value, null, 2) + "\n";

export const object = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === "object" && !Array.isArray(v);

function canonicalize(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(canonicalize);
  if (object(value)) {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map((k) => [k, canonicalize(value[k])]),
    );
  }
  return value;
}

export function stableKey(v: unknown): string {
  return hash(JSON.stringify(canonicalize(v)));
}

// Canonical content key independent of JSON object key ordering.
export const key = (v: unknown): string => stableKey(v);

export function parseFrontmatter(raw: string): ParsedFrontmatter | null {
  const match = raw.match(/^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/);
  if (!match) return null;
  const header = match[1];
  const body = raw.slice(match[0].length);
  const nameMatch = header.match(/^name:\s*['"]?([a-z0-9_-]+)['"]?\s*$/m);
  return { header, body, name: nameMatch ? nameMatch[1] : null };
}

export function id(v: unknown): string {
  requireThat(
    typeof v === "string" &&
      /^[a-z0-9][a-z0-9_-]{0,95}$/.test(v) &&
      !["constructor", "__proto__"].includes(v),
    "Invalid identifier: " + String(v),
  );
  requireThat(
    !v.startsWith("agent-env-local-"),
    "The agent-env-local- prefix is reserved for local adapters",
  );
  return v;
}

export function relative(v: unknown, dot = false): string {
  requireThat(
    typeof v === "string" &&
      ((dot && v === ".") ||
        (v.length > 0 &&
          !v.startsWith("/") &&
          !v.includes("\\") &&
          !/[\u0000-\u001f\u007f]/.test(v) &&
          v.split("/").every((s) => s.length > 0 && ![".", "..", ".git"].includes(s)))),
    "Unsafe relative path: " + String(v),
  );
  return v;
}

export function component(v: unknown): string {
  const p = relative(v, true);
  requireThat(
    p === "." ||
      p
        .split("/")
        .every(
          (s) =>
            !s.startsWith(".") &&
            !FORBIDDEN_PROTOTYPE_KEYS.has(s) &&
            /^[A-Za-z0-9_-][A-Za-z0-9_.-]*$/.test(s),
        ),
    "Invalid component path: " + p,
  );
  return p;
}

export function source(v: unknown): string {
  requireThat(
    typeof v === "string" &&
      /^[A-Za-z0-9][A-Za-z0-9_.-]*\/[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(v),
    "Use a GitHub owner/repository source",
  );
  return v;
}

export function revision(v: unknown): string {
  requireThat(
    typeof v === "string" && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(v),
    "Pin a full Git commit SHA",
  );
  return v;
}

export function empty(): Manifest {
  return { schema: 1, components: {}, skills: [], plugins: [] };
}

export function normalizeHarnesses(raw: unknown): Harness[] {
  requireThat(Array.isArray(raw) && raw.length > 0, "Harnesses must be a non-empty array of: claude, codex, antigravity");
  const seen = new Set<Harness>();
  for (const item of raw) {
    requireThat(typeof item === "string", "Invalid harness entry; expected string");
    const mapped = item === "agy" ? "antigravity" : item;
    requireThat(
      (ALL_HARNESSES as readonly string[]).includes(mapped),
      `Invalid harness '${item}'; expected one of: claude, codex, antigravity`,
    );
    seen.add(mapped as Harness);
  }
  return ALL_HARNESSES.filter((h) => seen.has(h));
}

export function parseHarnessList(raw: string): Harness[] {
  const parts = raw
    .split(",")
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  requireThat(parts.length > 0, "Expected at least one harness: claude, codex, antigravity, or all");
  if (parts.includes("all")) {
    requireThat(parts.length === 1, "Cannot combine 'all' with individual harness names");
    return [...ALL_HARNESSES];
  }
  return normalizeHarnesses(parts);
}

export function isAllHarnesses(harnesses?: Harness[]): boolean {
  return !harnesses || harnesses.length === ALL_HARNESSES.length;
}

export function activeHarnessSet(harnesses?: Harness[]): Set<Harness> {
  return new Set(harnesses && harnesses.length ? harnesses : ALL_HARNESSES);
}

export function validatePlugin(p: unknown): NativePlugin {
  requireThat(
    object(p) && Object.keys(p).every((k) => ["id", "agent", "repo", "revision", "path"].includes(k)),
    "Invalid native plugin entry",
  );
  requireThat(
    typeof p.agent === "string" && ["claude", "antigravity"].includes(p.agent),
    "No project-native Codex plugin installer; use skill install or native configuration explicitly",
  );
  source(p.repo);
  revision(p.revision);
  if (p.agent === "claude") {
    requireThat(typeof p.id === "string" && p.id.split("@").length === 2, "Use plugin@marketplace");
    p.id.split("@").forEach(id);
    requireThat(p.path === undefined, "Claude plugin path is defined by its marketplace");
  } else {
    id(p.id);
    relative(p.path, true);
  }
  return p as unknown as NativePlugin;
}

export function validateManifest(m: unknown, local = false): Manifest {
  requireThat(
    object(m) &&
      m.schema === 1 &&
      Object.keys(m).every((k) => ["schema", "harnesses", "components", "skills", "plugins"].includes(k)),
    "Invalid AgentEnv manifest",
  );
  requireThat(
    object(m.components) && Array.isArray(m.skills) && Array.isArray(m.plugins),
    "Manifest needs components, skills, plugins",
  );
  if (m.harnesses !== undefined) {
    requireThat(!local, "Harness selection belongs in shared .agents/env.json, not local override");
    normalizeHarnesses(m.harnesses);
  }
  if (local) {
    requireThat(
      Object.keys(m.components).length === 0,
      "Local override supports external skills/plugins only",
    );
  }
  for (const [p, names] of Object.entries(m.components)) {
    component(p);
    requireThat(
      Array.isArray(names) && names.length > 0 && new Set(names).size === names.length,
      "Invalid profile list: " + p,
    );
    (names as unknown[]).forEach(id);
  }
  const seenSkills = new Set<string>();
  for (const s of m.skills) {
    requireThat(
      object(s) && Object.keys(s).every((k) => ["name", "path", "policy", "git"].includes(k)),
      "Invalid external skill entry",
    );
    id(s.name);
    component(s.path);
    requireThat(typeof s.policy === "string" && ["auto", "manual", "private"].includes(s.policy), "Invalid skill loading policy");
    requireThat(
      object(s.git) && Object.keys(s.git).length === 3,
      "Skill source requires repo, revision, path",
    );
    source(s.git.repo);
    revision(s.git.revision);
    relative(s.git.path);
    const k = String(s.path) + ":" + String(s.name);
    requireThat(!seenSkills.has(k), "Duplicate skill: " + k);
    seenSkills.add(k);
  }
  const seenPlugins = new Set<string>();
  for (const rawPlugin of m.plugins) {
    const p = validatePlugin(rawPlugin);
    const k = p.agent + ":" + p.id;
    requireThat(!seenPlugins.has(k), "Duplicate plugin: " + k);
    seenPlugins.add(k);
  }
  return m as unknown as Manifest;
}

export function expand(catalog: Catalog, names: string[]) {
  const visited = new Set<string>();
  const active = new Set<string>();
  const skills = new Set<string>();
  const agents = new Set<string>();
  const plugins = new Set<string>();
  const catalogPlugins = catalog.plugins ?? {};

  const visit = (n: string) => {
    id(n);
    requireThat(!active.has(n), "Profile cycle: " + n);
    if (visited.has(n)) return;
    requireThat(Object.hasOwn(catalog.profiles, n), "Unknown profile: " + n);
    active.add(n);
    const p = catalog.profiles[n];
    p.extends.forEach(visit);
    active.delete(n);
    visited.add(n);
    p.skills.forEach((s) => {
      requireThat(Object.hasOwn(catalog.skills, s), "Unknown skill: " + s);
      skills.add(s);
    });
    p.agents.forEach((a) => {
      requireThat(Object.hasOwn(catalog.specialists, a), "Unknown specialist: " + a);
      agents.add(a);
    });
    (p.plugins ?? []).forEach((pl) => {
      requireThat(Object.hasOwn(catalogPlugins, pl), "Unknown plugin: " + pl);
      plugins.add(pl);
    });
  };

  names.forEach(visit);
  return { profiles: [...visited], skills: [...skills], agents: [...agents], plugins: [...plugins] };
}

export function recipe(catalog: Catalog, manifest: Manifest, local = false): Recipe {
  validateManifest(manifest, local);
  const scopes = new Map<string, RecipeScope>();
  const pluginMap = new Map<string, NativePlugin>();
  const addPlugin = (spec: NativePlugin, sourceLabel: string) => {
    const validated = validatePlugin(spec);
    const k = validated.agent + ":" + validated.id;
    const existing = pluginMap.get(k);
    requireThat(!existing || key(existing) === key(validated), `${sourceLabel} plugin conflicts with another declaration: ${k}`);
    if (!existing) pluginMap.set(k, validated);
  };
  const ensure = (p: string): RecipeScope => {
    if (!scopes.has(p)) scopes.set(p, { path: p, profiles: [], skills: [], agents: [] });
    return scopes.get(p)!;
  };
  for (const [scopePath, names] of Object.entries(manifest.components)) {
    const p = expand(catalog, names);
    const scope = ensure(scopePath);
    scope.profiles = p.profiles;
    scope.skills = p.skills.map((s) => catalog.skills[s]);
    scope.agents = p.agents.map((name) => ({ name, ...catalog.specialists[name] }));
    for (const pl of p.plugins) addPlugin(catalog.plugins![pl], "Profile");
  }
  for (const p of manifest.plugins) addPlugin(p, "Manifest");
  for (const s of manifest.skills) {
    const scope = ensure(s.path);
    const existing = scope.skills.find((v) => v.name === s.name);
    const spec: Skill = { name: s.name, policy: s.policy, git: s.git };
    requireThat(!existing || key(existing) === key(spec), "External skill conflicts with profile: " + s.name);
    if (!existing) scope.skills.push(spec);
  }
  for (const s of scopes.values()) {
    for (const a of s.agents) {
      for (const n of a.skills) {
        requireThat(
          s.skills.some((k) => k.name === n),
          "Missing specialist dependency: " + n,
        );
      }
    }
  }
  const harnesses = local || mHasAllHarnesses(manifest.harnesses) ? undefined : normalizeHarnesses(manifest.harnesses);
  const enabledHarnesses = activeHarnessSet(harnesses);
  const filteredPlugins = [...pluginMap.values()].filter((p) => enabledHarnesses.has(p.agent));
  return {
    version: catalog.version,
    architecture: local ? "" : (catalog.architecture ?? ""),
    ...(harnesses ? { harnesses } : {}),
    scopes: [...scopes.values()].sort((a, b) => compareCodepoints(a.path, b.path)),
    plugins: filteredPlugins,
  };
}

function mHasAllHarnesses(harnesses?: Harness[]): boolean {
  return !harnesses || normalizeHarnesses(harnesses).length === ALL_HARNESSES.length;
}

export function skillBase(scopePath: string, skill: Pick<Skill, "name" | "policy">): string {
  return posix.join(
    component(scopePath),
    ".agents",
    skill.policy === "private" ? "library" : "skills",
    id(skill.name),
  );
}

export function specialistName(scopePath: string, name: string): string {
  return scopePath === "." ? id(name) : id(name) + "-" + hash(scopePath).slice(0, 8);
}

export function exact(v: unknown, fields: string[], label: string): asserts v is Record<string, unknown> {
  requireThat(
    object(v) && Object.keys(v).sort().join("\0") === [...fields].sort().join("\0"),
    "Invalid " + label + " fields",
  );
}

export function assertNoControlChars(text: string, label: string): void {
  requireThat(!CONTROL_CHARS_RE.test(text), `Invalid control characters in ${label}`);
}

export function assertNoMarkers(text: string, label: string): void {
  requireThat(!MARKER_RE.test(text), `Disallowed AgentEnv marker in ${label}`);
}

export function assertSingleLineSafeText(text: string, label: string): void {
  assertNoControlChars(text, label);
  requireThat(!/[\r\n]/.test(text), `Newlines are not allowed in ${label}`);
  assertNoMarkers(text, label);
}

export function isValidFormula(formula: unknown): formula is string {
  return typeof formula === "string" && FORMULA_RE.test(formula) && !formula.includes("..");
}

export function validateSkill(s: unknown): Skill {
  requireThat(object(s), "Invalid skill recipe");
  exact(s, s.git !== undefined ? ["name", "policy", "git"] : ["name", "policy", "files"], "skill recipe");
  const skillName = id(s.name);
  requireThat(typeof s.policy === "string" && ["auto", "manual", "private"].includes(s.policy), "Invalid skill recipe policy");
  if (s.git !== undefined) {
    exact(s.git, ["repo", "revision", "path"], "skill source");
    source(s.git.repo);
    revision(s.git.revision);
    relative(s.git.path);
  } else {
    requireThat(object(s.files) && typeof s.files["SKILL.md"] === "string", "Missing inline SKILL.md");
    for (const [p, text] of Object.entries(s.files)) {
      relative(p);
      requireThat(typeof text === "string", "Invalid inline content");
    }
    const fm = parseFrontmatter(s.files["SKILL.md"] as string);
    requireThat(fm !== null, "Inline SKILL.md requires YAML frontmatter: " + skillName);
    requireThat(fm.name === skillName, "Inline SKILL.md frontmatter name mismatch: " + skillName);
  }
  return s as unknown as Skill;
}

export function validateRecipe(r: unknown, global = false): Recipe | GlobalRecipe {
  const hasHarnesses = object(r) && r.harnesses !== undefined;
  const globalFields = [
    "version",
    "architecture",
    "protocol",
    ...(hasHarnesses ? ["harnesses"] : []),
    "skills",
    ...(object(r) && r.plugins !== undefined ? ["plugins"] : []),
    "tools",
  ];
  const repoFields = ["version", "architecture", ...(hasHarnesses ? ["harnesses"] : []), "scopes", "plugins"];
  exact(r, global ? globalFields : repoFields, "locked recipe");
  requireThat(typeof r.version === "string" && !!r.version && typeof r.architecture === "string", "Invalid recipe metadata");
  assertNoMarkers(r.architecture, "recipe architecture");
  if (hasHarnesses) normalizeHarnesses(r.harnesses);
  if (global) {
    requireThat(typeof r.protocol === "string" && Array.isArray(r.skills) && Array.isArray(r.tools), "Invalid global recipe");
    assertNoMarkers(r.protocol, "global protocol");
    const skills = (r.skills as unknown[]).map(validateSkill);
    for (const s of skills) {
      requireThat(s.policy !== "private", "Private skills cannot be installed globally: " + s.name);
    }
    requireThat(new Set(skills.map((s) => s.name)).size === skills.length, "Duplicate global skill");
    if (r.plugins !== undefined) {
      requireThat(Array.isArray(r.plugins), "Invalid global plugins");
      const seenPlugins = new Set<string>();
      for (const rawPlugin of r.plugins as unknown[]) {
        const p = validatePlugin(rawPlugin);
        const k = p.agent + ":" + p.id;
        requireThat(!seenPlugins.has(k), "Duplicate global plugin: " + k);
        seenPlugins.add(k);
      }
    }
    for (const t of r.tools as unknown[]) {
      requireThat(Array.isArray(t) && t.length === 2, "Invalid global tool");
      id(t[0]);
      requireThat(isValidFormula(t[1]), "Invalid formula");
    }
    return r as unknown as GlobalRecipe;
  }
  requireThat(Array.isArray(r.scopes) && Array.isArray(r.plugins), "Invalid recipe scopes/plugins");
  const paths = new Set<string>();
  for (const scope of r.scopes as unknown[]) {
    exact(scope, ["path", "profiles", "skills", "agents"], "recipe scope");
    const scopePath = component(scope.path);
    requireThat(!paths.has(scopePath), "Duplicate recipe scope");
    paths.add(scopePath);
    requireThat(
      Array.isArray(scope.profiles) && Array.isArray(scope.skills) && Array.isArray(scope.agents),
      "Invalid scope lists",
    );
    (scope.profiles as unknown[]).forEach(id);
    const scopeSkills = (scope.skills as unknown[]).map(validateSkill);
    requireThat(new Set(scopeSkills.map((s) => s.name)).size === scopeSkills.length, "Duplicate recipe skill");
    const agentNames: string[] = [];
    for (const a of scope.agents as unknown[]) {
      exact(a, ["name", "description", "skills", "body"], "specialist");
      agentNames.push(id(a.name));
      requireThat(
        typeof a.description === "string" && typeof a.body === "string" && Array.isArray(a.skills),
        "Invalid specialist",
      );
      assertSingleLineSafeText(a.description, "specialist description");
      assertNoControlChars(a.body, "specialist body");
      const depSkills = (a.skills as unknown[]).map(id);
      requireThat(
        depSkills.every((n) => scopeSkills.some((s) => s.name === n)),
        "Missing specialist dependency",
      );
    }
    requireThat(new Set(agentNames).size === agentNames.length, "Duplicate specialist");
  }
  validateManifest({ ...empty(), plugins: r.plugins });
  return r as unknown as Recipe;
}

export const MANAGED_REPO_PATH_RE =
  /^(?:(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*\/)*)(?:\.agents\/(?:skills|library|agents|plugins|\.local)\/.+|\.claude\/(?:skills|agents)\/.+|\.codex\/agents\/.+|AGENTS\.md|CLAUDE\.md)$/;
export const MANAGED_HOME_PATH_RE =
  /^(?:\.agents\/skills\/.+|\.claude\/(?:skills\/.+|CLAUDE\.md)|\.codex\/AGENTS\.md|\.gemini\/(?:GEMINI\.md|config\/skills\/.+|config\/plugins\/.+|antigravity-cli\/skills\/.+)|\.agent-env\/library\/.+)$/;
export const PRUNABLE_MANAGED_DIR_RE =
  /^(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*\/)*(?:\.agents\/(?:skills|library|agents|plugins|\.local)|\.claude\/(?:skills|agents)|\.codex\/agents|\.gemini\/(?:config\/skills|config\/plugins|antigravity-cli\/skills))\/.+$/;

export function compareCodepoints(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}
