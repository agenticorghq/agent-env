import {
  assertNoControlChars,
  assertSingleLineSafeText,
  expand,
  id,
  isAllHarnesses,
  isValidFormula,
  normalizeHarnesses,
  object,
  requireThat,
  validatePlugin,
  validateSkill,
  type Catalog,
  type Harness,
  type NativePlugin,
  type OverlayMeta,
  type Skill,
} from "./model.ts";
import { privateJson, readJson, replace, withLock } from "./fs.ts";

export { buildCreationPrompt } from "./catalog-prompts.ts";

export const catalogOverlayPath = ".agent-env/catalog.json";
const catalogStateDir = ".agent-env/.state";

const OVERLAY_TOP_KEYS = ["schema", "skills", "plugins", "specialists", "profiles", "global"] as const;
const PROFILE_LIST_FIELDS = ["extends", "skills", "agents", "plugins"] as const;
const SPECIALIST_LIST_FIELDS = ["skills"] as const;
const PROFILE_OVERLAY_FIELDS = ["description", "extends", "skills", "agents", "plugins", "replace", "replaceFields"] as const;
const SPECIALIST_OVERLAY_FIELDS = ["description", "skills", "body", "replace", "replaceFields"] as const;

function validateGlobalToolTuple(entry: unknown, context: string): [string, string] {
  requireThat(
    Array.isArray(entry) && entry.length === 2 && typeof entry[0] === "string" && typeof entry[1] === "string",
    `Invalid ${context}: expected [binary, formula] string tuple`,
  );
  const bin = id(entry[0]);
  requireThat(isValidFormula(entry[1]), "Invalid formula: " + entry[1]);
  return [bin, entry[1]];
}

export function parseReplaceFieldSet(
  raw: Record<string, unknown>,
  allowed: readonly string[],
  label: string,
): Set<string> {
  if (raw.replace !== undefined) {
    requireThat(typeof raw.replace === "boolean", `Invalid replace flag on ${label}; expected boolean`);
  }
  requireThat(
    !(raw.replace === true && raw.replaceFields !== undefined),
    `Cannot combine 'replace: true' with 'replaceFields' on ${label}`,
  );
  if (raw.replaceFields !== undefined) {
    requireThat(
      Array.isArray(raw.replaceFields) && raw.replaceFields.length > 0,
      `Invalid replaceFields on ${label}; expected a non-empty array`,
    );
    for (const f of raw.replaceFields) {
      requireThat(typeof f === "string" && allowed.includes(f), `Invalid replaceFields entry '${String(f)}' on ${label}`);
      requireThat(raw[f] !== undefined, `replaceFields entry '${f}' on ${label} requires '${f}' to be provided`);
    }
    return new Set(raw.replaceFields as string[]);
  }
  if (raw.replace === true) {
    const present = allowed.filter((f) => raw[f] !== undefined);
    requireThat(
      present.length > 0,
      `'replace: true' on ${label} requires at least one list field (${allowed.join(", ")})`,
    );
    return new Set(present);
  }
  return new Set();
}

export function mergeCatalog(base: Catalog, overlay: unknown): Catalog {
  if (overlay === null || overlay === undefined) return base;
  requireThat(object(overlay) && overlay.schema === 1, "Invalid user catalog overlay: expected object with schema: 1");
  requireThat(
    Object.keys(overlay).every((k) => (OVERLAY_TOP_KEYS as readonly string[]).includes(k)),
    "Invalid user catalog overlay fields (allowed: schema, skills, plugins, specialists, profiles, global)",
  );
  const merged: Catalog = structuredClone(base);
  merged.plugins ??= {};
  merged.global.plugins ??= [];
  const customProfiles = new Set<string>();
  const extendedProfiles = new Set<string>();
  const customSpecialists = new Set<string>();
  const extendedSpecialists = new Set<string>();
  const customSkills = new Set<string>();
  const overriddenSkills = new Set<string>();
  const customPlugins = new Set<string>();
  const overriddenPlugins = new Set<string>();

  if (overlay.skills !== undefined) {
    requireThat(object(overlay.skills), "User catalog skills must be an object");
    for (const [name, raw] of Object.entries(overlay.skills)) {
      id(name);
      requireThat(object(raw), "Invalid user catalog skill: " + name);
      const spec = raw.name === undefined ? { ...raw, name } : raw;
      requireThat(spec.name === name, "User catalog skill name mismatch: " + name);
      const existed = Object.hasOwn(merged.skills, name);
      merged.skills[name] = validateSkill(spec);
      if (existed) overriddenSkills.add(name);
      else customSkills.add(name);
    }
  }

  if (overlay.plugins !== undefined) {
    requireThat(object(overlay.plugins), "User catalog plugins must be an object");
    for (const [name, raw] of Object.entries(overlay.plugins)) {
      id(name);
      requireThat(object(raw), "Invalid user catalog plugin: " + name);
      const existed = Object.hasOwn(merged.plugins, name);
      merged.plugins[name] = validatePlugin(raw);
      if (existed) overriddenPlugins.add(name);
      else customPlugins.add(name);
    }
  }

  if (overlay.specialists !== undefined) {
    requireThat(object(overlay.specialists), "User catalog specialists must be an object");
    for (const [name, raw] of Object.entries(overlay.specialists)) {
      id(name);
      requireThat(object(raw), "Invalid user catalog specialist: " + name);
      requireThat(
        Object.keys(raw).every((k) => (SPECIALIST_OVERLAY_FIELDS as readonly string[]).includes(k)),
        "Invalid user catalog specialist fields: " + name,
      );
      const prev = Object.hasOwn(merged.specialists, name) ? merged.specialists[name] : null;
      const replaced = parseReplaceFieldSet(raw, SPECIALIST_LIST_FIELDS, `specialist ${name}`);
      const description = raw.description ?? prev?.description;
      const body = raw.body ?? prev?.body ?? "";
      requireThat(typeof description === "string" && description.length > 0, "User catalog specialist requires description: " + name);
      requireThat(typeof body === "string", "User catalog specialist body must be a string: " + name);
      assertSingleLineSafeText(description, `specialist ${name} description`);
      assertNoControlChars(body, `specialist ${name} body`);
      let skills: string[];
      if (raw.skills !== undefined) {
        requireThat(Array.isArray(raw.skills), "User catalog specialist skills must be an array: " + name);
        const incoming = (raw.skills as unknown[]).map(id);
        skills = prev && !replaced.has("skills") ? [...new Set([...prev.skills, ...incoming])] : [...new Set(incoming)];
      } else {
        requireThat(prev !== null, "User catalog specialist requires skills array: " + name);
        skills = [...prev.skills];
      }
      merged.specialists[name] = { description, skills, body };
      if (prev) extendedSpecialists.add(name);
      else customSpecialists.add(name);
    }
  }

  if (overlay.profiles !== undefined) {
    requireThat(object(overlay.profiles), "User catalog profiles must be an object");
    for (const [name, raw] of Object.entries(overlay.profiles)) {
      id(name);
      requireThat(object(raw), "Invalid user catalog profile: " + name);
      requireThat(
        Object.keys(raw).every((k) => (PROFILE_OVERLAY_FIELDS as readonly string[]).includes(k)),
        "Invalid user catalog profile fields: " + name,
      );
      const prev = Object.hasOwn(merged.profiles, name) ? merged.profiles[name] : null;
      const replaced = parseReplaceFieldSet(raw, PROFILE_LIST_FIELDS, `profile ${name}`);
      const description = raw.description ?? prev?.description;
      requireThat(typeof description === "string" && description.length > 0, "User catalog profile requires description: " + name);
      assertSingleLineSafeText(description, `profile ${name} description`);
      const readList = (field: "extends" | "skills" | "agents" | "plugins"): string[] => {
        const incoming = raw[field];
        if (incoming !== undefined) {
          requireThat(Array.isArray(incoming), `User catalog profile ${field} must be an array: ${name}`);
          const validated = (incoming as unknown[]).map(id);
          if (replaced.has(field)) return [...new Set(validated)];
          return [...new Set([...(prev?.[field] ?? []), ...validated])];
        }
        return prev?.[field] ? [...prev[field]!] : [];
      };
      const profilePlugins = readList("plugins");
      merged.profiles[name] = {
        description,
        extends: readList("extends"),
        skills: readList("skills"),
        agents: readList("agents"),
        ...(profilePlugins.length ? { plugins: profilePlugins } : {}),
      };
      if (prev) extendedProfiles.add(name);
      else customProfiles.add(name);
    }
  }

  if (overlay.global !== undefined) {
    requireThat(object(overlay.global), "User catalog global section must be an object");
    requireThat(
      Object.keys(overlay.global).every((k) => ["harnesses", "skills", "plugins", "tools"].includes(k)),
      "Invalid user catalog global fields (allowed: harnesses, skills, plugins, tools)",
    );
    if (overlay.global.harnesses !== undefined) {
      const normalized = normalizeHarnesses(overlay.global.harnesses);
      if (isAllHarnesses(normalized)) delete merged.global.harnesses;
      else merged.global.harnesses = normalized;
    }
    if (overlay.global.skills !== undefined) {
      requireThat(Array.isArray(overlay.global.skills), "User catalog global.skills must be an array");
      const extraSkills: string[] = [];
      for (const s of overlay.global.skills as unknown[]) {
        const skillName = id(s);
        requireThat(Object.hasOwn(merged.skills, skillName), "Unknown global skill in user catalog: " + skillName);
        requireThat(
          merged.skills[skillName].policy !== "private",
          `Private skill '${skillName}' cannot be installed in global.skills (private skills stay out of automatic discovery)`,
        );
        extraSkills.push(skillName);
      }
      merged.global.skills = [...new Set([...merged.global.skills, ...extraSkills])];
    }
    if (overlay.global.plugins !== undefined) {
      requireThat(Array.isArray(overlay.global.plugins), "User catalog global.plugins must be an array");
      const extraPlugins: string[] = [];
      for (const p of overlay.global.plugins as unknown[]) {
        const pluginKey = id(p);
        requireThat(Object.hasOwn(merged.plugins, pluginKey), "Unknown global plugin in user catalog: " + pluginKey);
        extraPlugins.push(pluginKey);
      }
      merged.global.plugins = [...new Set([...(merged.global.plugins ?? []), ...extraPlugins])];
    }
    if (overlay.global.tools !== undefined) {
      requireThat(Array.isArray(overlay.global.tools), "User catalog global.tools must be an array");
      const byBinary = new Map<string, [string, string]>(merged.global.tools.map((t) => [t[0], t]));
      for (const t of overlay.global.tools as unknown[]) {
        const [bin, formula] = validateGlobalToolTuple(t, "user catalog global tool");
        byBinary.set(bin, [bin, formula]);
      }
      merged.global.tools = [...byBinary.values()];
    }
  }

  for (const pluginKey of merged.global.plugins ?? []) {
    requireThat(Object.hasOwn(merged.plugins, pluginKey), "Unknown global plugin in catalog: " + pluginKey);
  }
  for (const skillName of merged.global.skills) {
    requireThat(Object.hasOwn(merged.skills, skillName), "Unknown global skill in catalog: " + skillName);
    requireThat(
      merged.skills[skillName].policy !== "private",
      `Private skill '${skillName}' cannot be installed in global.skills (private skills stay out of automatic discovery)`,
    );
  }
  for (const [name, spec] of Object.entries(merged.specialists)) {
    for (const s of spec.skills) {
      requireThat(Object.hasOwn(merged.skills, s), `Specialist ${name} references unknown skill: ${s}`);
    }
  }
  for (const name of Object.keys(merged.profiles)) {
    const expanded = expand(merged, [name]);
    for (const agentName of expanded.agents) {
      for (const dep of merged.specialists[agentName].skills) {
        requireThat(
          expanded.skills.includes(dep),
          `Profile ${name} missing skill ${dep} required by specialist ${agentName}`,
        );
      }
    }
  }

  Object.defineProperty(merged, "_overlay", {
    value: {
      customProfiles,
      extendedProfiles,
      customSpecialists,
      extendedSpecialists,
      customSkills,
      overriddenSkills,
      customPlugins,
      overriddenPlugins,
    } satisfies OverlayMeta,
    enumerable: false,
  });
  return merged;
}

export type CatalogOverlay = {
  schema: 1;
  skills?: Record<string, Record<string, unknown>>;
  plugins?: Record<string, Record<string, unknown>>;
  specialists?: Record<string, Record<string, unknown>>;
  profiles?: Record<string, Record<string, unknown>>;
  global?: { harnesses?: Harness[]; skills?: string[]; plugins?: string[]; tools?: [string, string][] };
};

export type ProfilePatch = {
  description?: string;
  extends?: string[];
  skills?: string[];
  agents?: string[];
  plugins?: string[];
  replace?: boolean;
  replaceFields?: ("extends" | "skills" | "agents" | "plugins")[];
};

export type SpecialistPatch = {
  description?: string;
  skills?: string[];
  body?: string;
  replace?: boolean;
  replaceFields?: ("skills")[];
};

export function readCatalogOverlay(root: string): CatalogOverlay | null {
  return readJson<CatalogOverlay | null>(root, catalogOverlayPath, null);
}

export function loadCatalog(root: string, baseCatalog: Catalog): Catalog {
  return mergeCatalog(baseCatalog, readCatalogOverlay(root));
}

function emptyOverlay(): CatalogOverlay {
  return { schema: 1 };
}

function pruneNonEmptyBucket(
  bucket: Record<string, Record<string, unknown>> | undefined,
): Record<string, Record<string, unknown>> | undefined {
  if (!bucket || !object(bucket)) return undefined;
  const kept = Object.fromEntries(
    Object.entries(bucket).filter(([, v]) => object(v) && Object.keys(v).length > 0),
  );
  return Object.keys(kept).length ? kept : undefined;
}

function pruneOverlay(overlay: CatalogOverlay): CatalogOverlay | null {
  const clean: CatalogOverlay = { schema: 1 };
  const skills = pruneNonEmptyBucket(overlay.skills);
  const plugins = pruneNonEmptyBucket(overlay.plugins);
  const specialists = pruneNonEmptyBucket(overlay.specialists);
  const profiles = pruneNonEmptyBucket(overlay.profiles);
  if (skills) clean.skills = skills;
  if (plugins) clean.plugins = plugins;
  if (specialists) clean.specialists = specialists;
  if (profiles) clean.profiles = profiles;
  if (overlay.global) {
    const g: { harnesses?: Harness[]; skills?: string[]; plugins?: string[]; tools?: [string, string][] } = {};
    if (overlay.global.harnesses?.length && !isAllHarnesses(overlay.global.harnesses)) g.harnesses = overlay.global.harnesses;
    if (overlay.global.skills?.length) g.skills = overlay.global.skills;
    if (overlay.global.plugins?.length) g.plugins = overlay.global.plugins;
    if (overlay.global.tools?.length) g.tools = overlay.global.tools;
    if (Object.keys(g).length) clean.global = g;
  }
  return Object.keys(clean).length > 1 ? clean : null;
}

function mergeList(
  existing: unknown,
  incoming: unknown,
  replaceList: boolean,
  label: string,
): string[] | undefined {
  if (incoming === undefined) {
    return Array.isArray(existing) ? (existing as string[]) : undefined;
  }
  requireThat(Array.isArray(incoming), `${label} must be an array of identifiers`);
  const validated = incoming.map(id);
  if (replaceList) return [...new Set(validated)];
  const prev = Array.isArray(existing) ? (existing as string[]) : [];
  return [...new Set([...prev, ...validated])];
}

function readExistingReplaceFields(prev: Record<string, unknown>, allowed: string[]): Set<string> {
  if (Array.isArray(prev.replaceFields)) {
    return new Set(prev.replaceFields.filter((f): f is string => typeof f === "string" && allowed.includes(f)));
  }
  if (prev.replace === true) {
    return new Set(allowed.filter((f) => prev[f] !== undefined));
  }
  return new Set();
}

function mergeProfileRecord(
  name: string,
  prev: Record<string, unknown>,
  patch: Record<string, unknown>,
): Record<string, unknown> {
  requireThat(Object.keys(patch).length > 0, `Profile patch for '${name}' has no fields to update`);
  requireThat(
    Object.keys(patch).every((k) => (PROFILE_OVERLAY_FIELDS as readonly string[]).includes(k)),
    "Invalid profile fields: " + name,
  );
  const existingReplaced = readExistingReplaceFields(prev, [...PROFILE_LIST_FIELDS]);
  const incomingReplaced = parseReplaceFieldSet(patch, PROFILE_LIST_FIELDS, `profile ${name}`);
  requireThat(
    Object.keys(patch).some((k) => k !== "replace" && k !== "replaceFields"),
    `Profile patch for '${name}' has no fields to update`,
  );

  const next: Record<string, unknown> = {};
  if (patch.description !== undefined) {
    requireThat(typeof patch.description === "string", `Profile ${name} description must be a string`);
    next.description = patch.description;
  } else if (prev.description !== undefined) {
    next.description = prev.description;
  }

  const nextReplaceFields = new Set<string>(existingReplaced);
  for (const field of PROFILE_LIST_FIELDS) {
    const isReplacing = incomingReplaced.has(field);
    if (isReplacing) nextReplaceFields.add(field);
    const merged = mergeList(prev[field], patch[field], isReplacing, `Profile ${name} ${field}`);
    if (merged !== undefined) next[field] = merged;
  }
  if (nextReplaceFields.size > 0) {
    next.replaceFields = [...nextReplaceFields].sort();
  }
  return next;
}

function mergeSpecialistRecord(
  name: string,
  prev: Record<string, unknown>,
  patch: Record<string, unknown>,
): Record<string, unknown> {
  requireThat(Object.keys(patch).length > 0, `Specialist patch for '${name}' has no fields to update`);
  requireThat(
    Object.keys(patch).every((k) => (SPECIALIST_OVERLAY_FIELDS as readonly string[]).includes(k)),
    "Invalid specialist fields: " + name,
  );
  const existingReplaced = readExistingReplaceFields(prev, [...SPECIALIST_LIST_FIELDS]);
  const incomingReplaced = parseReplaceFieldSet(patch, SPECIALIST_LIST_FIELDS, `specialist ${name}`);
  requireThat(
    Object.keys(patch).some((k) => k !== "replace" && k !== "replaceFields"),
    `Specialist patch for '${name}' has no fields to update`,
  );

  const next: Record<string, unknown> = {};
  if (patch.description !== undefined) {
    requireThat(typeof patch.description === "string", `Specialist ${name} description must be a string`);
    next.description = patch.description;
  } else if (prev.description !== undefined) {
    next.description = prev.description;
  }
  if (patch.body !== undefined) {
    requireThat(typeof patch.body === "string", `Specialist ${name} body must be a string`);
    next.body = patch.body;
  } else if (prev.body !== undefined) {
    next.body = prev.body;
  }

  const nextReplaceFields = new Set<string>(existingReplaced);
  const isReplacing = incomingReplaced.has("skills");
  if (isReplacing) nextReplaceFields.add("skills");
  const skills = mergeList(prev.skills, patch.skills, isReplacing, `Specialist ${name} skills`);
  if (skills !== undefined) next.skills = skills;
  if (nextReplaceFields.size > 0) {
    next.replaceFields = [...nextReplaceFields].sort();
  }
  return next;
}

function validateOverlayEnvelope(existing: unknown): asserts existing is CatalogOverlay {
  requireThat(
    object(existing) && existing.schema === 1,
    "Existing ~/.agent-env/catalog.json is malformed; expected a JSON object with schema: 1",
  );
  for (const bucket of ["skills", "plugins", "specialists", "profiles", "global"] as const) {
    requireThat(
      existing[bucket] === undefined || object(existing[bucket]),
      `Existing ~/.agent-env/catalog.json has invalid '${bucket}' section; expected an object`,
    );
  }
  for (const bucket of ["skills", "plugins", "specialists", "profiles"] as const) {
    if (existing[bucket] !== undefined && object(existing[bucket])) {
      for (const [k, v] of Object.entries(existing[bucket] as Record<string, unknown>)) {
        requireThat(object(v), `Existing ~/.agent-env/catalog.json has malformed ${bucket}.${k}; expected an object`);
      }
    }
  }
  if (existing.global !== undefined && object(existing.global)) {
    requireThat(
      existing.global.harnesses === undefined || Array.isArray(existing.global.harnesses),
      "Existing ~/.agent-env/catalog.json global.harnesses must be an array",
    );
    requireThat(
      existing.global.skills === undefined || Array.isArray(existing.global.skills),
      "Existing ~/.agent-env/catalog.json global.skills must be an array",
    );
    requireThat(
      existing.global.plugins === undefined || Array.isArray(existing.global.plugins),
      "Existing ~/.agent-env/catalog.json global.plugins must be an array",
    );
    if (existing.global.tools !== undefined) {
      requireThat(
        Array.isArray(existing.global.tools),
        "Existing ~/.agent-env/catalog.json global.tools must be an array",
      );
      for (const t of existing.global.tools as unknown[]) {
        requireThat(
          Array.isArray(t) && t.length === 2 && typeof t[0] === "string" && typeof t[1] === "string",
          "Existing ~/.agent-env/catalog.json has malformed global.tools entry; expected [binary, formula]",
        );
      }
    }
  }
}

// Validate only structural envelope before running updater so a broken/retired
// reference in an existing overlay can always be repaired or removed via CLI.
function mutateOverlay(
  root: string,
  baseCatalog: Catalog,
  updater: (current: CatalogOverlay) => CatalogOverlay,
  skipCrossValidation = false,
) {
  return withLock(root, catalogStateDir, () => {
    const existing = readCatalogOverlay(root);
    if (existing !== null) validateOverlayEnvelope(existing);
    const next = pruneOverlay(updater(existing ? structuredClone(existing) : emptyOverlay()));
    const merged = skipCrossValidation ? baseCatalog : mergeCatalog(baseCatalog, next);
    if (next) privateJson(root, catalogOverlayPath, next);
    else replace(root, catalogOverlayPath, null);
    return { overlay: next, catalog: merged };
  });
}

export function upsertProfile(root: string, baseCatalog: Catalog, rawName: string, patch: ProfilePatch) {
  const name = id(rawName);
  requireThat(object(patch), "Invalid profile definition");
  return mutateOverlay(root, baseCatalog, (overlay) => {
    overlay.profiles ??= {};
    const prev = Object.hasOwn(overlay.profiles, name) ? overlay.profiles[name] : {};
    overlay.profiles[name] = mergeProfileRecord(name, prev, patch as Record<string, unknown>);
    return overlay;
  });
}

export function upsertSpecialist(root: string, baseCatalog: Catalog, rawName: string, patch: SpecialistPatch) {
  const name = id(rawName);
  requireThat(object(patch), "Invalid specialist definition");
  return mutateOverlay(root, baseCatalog, (overlay) => {
    overlay.specialists ??= {};
    const prev = Object.hasOwn(overlay.specialists, name) ? overlay.specialists[name] : {};
    overlay.specialists[name] = mergeSpecialistRecord(name, prev, patch as Record<string, unknown>);
    return overlay;
  });
}

export function applyCatalogPatch(root: string, baseCatalog: Catalog, patch: unknown) {
  requireThat(object(patch) && patch.schema === 1, "Catalog patch must be a JSON object with schema: 1");
  requireThat(
    Object.keys(patch).every((k) => (OVERLAY_TOP_KEYS as readonly string[]).includes(k)),
    "Invalid catalog patch fields (allowed: schema, skills, plugins, specialists, profiles, global)",
  );
  requireThat(
    Object.keys(patch).some((k) => k !== "schema"),
    "Catalog patch must include at least one section (skills, plugins, specialists, profiles, or global)",
  );
  return mutateOverlay(root, baseCatalog, (overlay) => {
    if (patch.skills !== undefined) {
      requireThat(object(patch.skills), "Catalog patch skills must be an object");
      const entries = Object.entries(patch.skills);
      requireThat(entries.length > 0, "Catalog patch skills section has no entries to update");
      overlay.skills ??= {};
      for (const [name, spec] of entries) {
        id(name);
        requireThat(object(spec) && Object.keys(spec).length > 0, `Skill patch for '${name}' has no fields to update`);
        overlay.skills[name] = spec;
      }
    }
    if (patch.plugins !== undefined) {
      requireThat(object(patch.plugins), "Catalog patch plugins must be an object");
      const entries = Object.entries(patch.plugins);
      requireThat(entries.length > 0, "Catalog patch plugins section has no entries to update");
      overlay.plugins ??= {};
      for (const [name, spec] of entries) {
        id(name);
        requireThat(object(spec) && Object.keys(spec).length > 0, `Plugin patch for '${name}' has no fields to update`);
        overlay.plugins[name] = spec;
      }
    }
    if (patch.specialists !== undefined) {
      requireThat(object(patch.specialists), "Catalog patch specialists must be an object");
      const entries = Object.entries(patch.specialists);
      requireThat(entries.length > 0, "Catalog patch specialists section has no entries to update");
      overlay.specialists ??= {};
      for (const [name, raw] of entries) {
        id(name);
        requireThat(object(raw), "Invalid specialist patch: " + name);
        const prev = Object.hasOwn(overlay.specialists, name) ? overlay.specialists[name] : {};
        overlay.specialists[name] = mergeSpecialistRecord(name, prev, raw);
      }
    }
    if (patch.profiles !== undefined) {
      requireThat(object(patch.profiles), "Catalog patch profiles must be an object");
      const entries = Object.entries(patch.profiles);
      requireThat(entries.length > 0, "Catalog patch profiles section has no entries to update");
      overlay.profiles ??= {};
      for (const [name, raw] of entries) {
        id(name);
        requireThat(object(raw), "Invalid profile patch: " + name);
        const prev = Object.hasOwn(overlay.profiles, name) ? overlay.profiles[name] : {};
        overlay.profiles[name] = mergeProfileRecord(name, prev, raw);
      }
    }
    if (patch.global !== undefined) {
      requireThat(object(patch.global), "Catalog patch global section must be an object");
      const globalKeys = Object.keys(patch.global);
      requireThat(globalKeys.length > 0, "Catalog patch global section has no fields to update");
      requireThat(
        globalKeys.every((k) => ["harnesses", "skills", "plugins", "tools"].includes(k)),
        "Invalid catalog patch global fields (allowed: harnesses, skills, plugins, tools)",
      );
      overlay.global ??= {};
      if (patch.global.harnesses !== undefined) {
        const normalized = normalizeHarnesses(patch.global.harnesses);
        if (isAllHarnesses(normalized)) delete overlay.global.harnesses;
        else overlay.global.harnesses = normalized;
      }
      if (patch.global.skills !== undefined) {
        requireThat(
          Array.isArray(patch.global.skills) && patch.global.skills.length > 0,
          "Catalog patch global.skills must be a non-empty array",
        );
        overlay.global.skills = mergeList(
          overlay.global.skills,
          patch.global.skills,
          false,
          "Catalog patch global.skills",
        );
      }
      if (patch.global.plugins !== undefined) {
        requireThat(
          Array.isArray(patch.global.plugins) && patch.global.plugins.length > 0,
          "Catalog patch global.plugins must be a non-empty array",
        );
        overlay.global.plugins = mergeList(
          overlay.global.plugins,
          patch.global.plugins,
          false,
          "Catalog patch global.plugins",
        );
      }
      if (patch.global.tools !== undefined) {
        requireThat(
          Array.isArray(patch.global.tools) && patch.global.tools.length > 0,
          "Catalog patch global.tools must be a non-empty array",
        );
        const byBinary = new Map<string, [string, string]>((overlay.global.tools ?? []).map((t) => [t[0], t]));
        for (const t of patch.global.tools as unknown[]) {
          const [bin, formula] = validateGlobalToolTuple(t, "global tool entry");
          byBinary.set(bin, [bin, formula]);
        }
        overlay.global.tools = [...byBinary.values()];
      }
    }
    return overlay;
  });
}

export function setGlobalHarnesses(root: string, baseCatalog: Catalog, harnesses: Harness[]) {
  const normalized = normalizeHarnesses(harnesses);
  return mutateOverlay(root, baseCatalog, (overlay) => {
    overlay.global ??= {};
    if (isAllHarnesses(normalized)) delete overlay.global.harnesses;
    else overlay.global.harnesses = normalized;
    return overlay;
  });
}

export function upsertGlobalSkill(root: string, baseCatalog: Catalog, spec: Skill) {
  const validated = validateSkill(spec);
  requireThat(
    validated.policy !== "private",
    `Private skill '${validated.name}' cannot be installed in global.skills (private skills stay out of automatic discovery)`,
  );
  return mutateOverlay(root, baseCatalog, (overlay) => {
    overlay.skills ??= {};
    overlay.skills[validated.name] = { ...validated };
    overlay.global ??= {};
    overlay.global.skills = mergeList(overlay.global.skills, [validated.name], false, "global.skills");
    return overlay;
  });
}

export function upsertGlobalPlugin(root: string, baseCatalog: Catalog, rawName: string, spec: NativePlugin) {
  const name = id(rawName);
  const validated = validatePlugin(spec);
  return mutateOverlay(root, baseCatalog, (overlay) => {
    overlay.plugins ??= {};
    overlay.plugins[name] = { ...validated };
    overlay.global ??= {};
    overlay.global.plugins = mergeList(overlay.global.plugins, [name], false, "global.plugins");
    return overlay;
  });
}

export function removeCatalogEntry(
  root: string,
  baseCatalog: Catalog,
  kind: "profile" | "specialist" | "skill" | "plugin" | "global-skill" | "global-plugin" | "global-tool",
  rawName: string,
  force = false,
) {
  const name = id(rawName);
  return mutateOverlay(
    root,
    baseCatalog,
    (overlay) => {
      if (kind === "global-skill") {
        const list = overlay.global?.skills;
        requireThat(
          Boolean(list && list.includes(name)),
          `No custom global skill '${name}' found in ~/.agent-env/catalog.json (built-in global skills are not removed)`,
        );
        overlay.global!.skills = list!.filter((s) => s !== name);
        return overlay;
      }
      if (kind === "global-plugin") {
        const list = overlay.global?.plugins;
        requireThat(
          Boolean(list && list.includes(name)),
          `No custom global plugin '${name}' found in ~/.agent-env/catalog.json (built-in global plugins are not removed)`,
        );
        overlay.global!.plugins = list!.filter((p) => p !== name);
        return overlay;
      }
      if (kind === "global-tool") {
        const list = overlay.global?.tools;
        requireThat(
          Boolean(list && list.some(([bin]) => bin === name)),
          `No custom global tool '${name}' found in ~/.agent-env/catalog.json (built-in global tools are not removed)`,
        );
        overlay.global!.tools = list!.filter(([bin]) => bin !== name);
        return overlay;
      }
      const bucket =
        kind === "profile"
          ? "profiles"
          : kind === "specialist"
            ? "specialists"
            : kind === "plugin"
              ? "plugins"
              : "skills";
      const map = overlay[bucket];
      requireThat(
        Boolean(map && Object.hasOwn(map, name)),
        `No custom ${kind} '${name}' found in ~/.agent-env/catalog.json (built-in entries are not removed)`,
      );
      delete map![name];
      return overlay;
    },
    force,
  );
}
