import { Command, Option } from "commander";
import { expand, id, json, parseHarnessList, requireThat } from "../model.ts";
import {
  applyCatalogPatch,
  buildCreationPrompt,
  readCatalogOverlay,
  removeCatalogEntry,
  upsertProfile,
  upsertSpecialist,
} from "../catalog.ts";
import { globalRoot } from "../global.ts";
import { installProjectProfile, removeProjectProfile } from "../project.ts";
import {
  formatColumns,
  listValue,
  optionalEmptyTextValue,
  parseCsvList,
  parseStdinJson,
  requireGitRoot,
  resolveNameWithStdin,
  singleValue,
  textValue,
  type CliContext,
} from "./shared.ts";

export function registerCatalogCommands(program: Command, ctx: CliContext): void {
  const profile = program.command("profile").description("List, inspect, create, install, or remove repository profiles");

  profile
    .command("list")
    .description("List available profiles in the active catalog")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const meta = catalog._overlay;
      const entries = Object.entries(catalog.profiles).map(([name, p]) => ({
        name,
        description: p.description,
        extends: p.extends,
        skills: p.skills,
        agents: p.agents,
        source: meta?.customProfiles.has(name) ? "custom" : meta?.extendedProfiles.has(name) ? "extended" : "built-in",
      }));
      if (opts.json) {
        console.log(json(entries).trimEnd());
        return;
      }
      const lines = formatColumns(
        entries.map((e) => {
          const inherited = e.extends.length ? ` [inherits ${e.extends.join(", ")}]` : "";
          const tag = e.source === "built-in" ? "" : ` (${e.source})`;
          return [e.name, e.description + inherited + tag];
        }),
      );
      for (const line of lines) console.log(line);
    });

  profile
    .command("show")
    .description("Inspect a profile's direct and inherited skills and specialists")
    .argument("<profile>", "Profile name from `agent-env profile list`")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((profileArg: string, opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const name = id(profileArg);
      requireThat(Object.hasOwn(catalog.profiles, name), "Unknown profile: " + name);
      const spec = catalog.profiles[name];
      const resolved = expand(catalog, [name]);
      const meta = catalog._overlay;
      const sourceLabel = meta?.customProfiles.has(name)
        ? "custom"
        : meta?.extendedProfiles.has(name)
          ? "extended"
          : "built-in";
      const data = {
        name,
        source: sourceLabel,
        description: spec.description,
        extends: spec.extends,
        directSkills: spec.skills,
        directSpecialists: spec.agents,
        directPlugins: spec.plugins ?? [],
        resolvedProfiles: resolved.profiles,
        resolvedSkills: resolved.skills,
        resolvedSpecialists: resolved.agents,
        resolvedPlugins: resolved.plugins,
      };
      if (opts.json) {
        console.log(json(data).trimEnd());
        return;
      }
      console.log(`${name} (${sourceLabel}) — ${spec.description}`);
      if (spec.extends.length) console.log(`Inherits: ${spec.extends.join(", ")}`);
      console.log(`Resolved skills (${resolved.skills.length}): ${resolved.skills.join(", ") || "none"}`);
      console.log(`Resolved specialists (${resolved.agents.length}): ${resolved.agents.join(", ") || "none"}`);
      if (resolved.plugins.length) {
        console.log(`Resolved plugins (${resolved.plugins.length}): ${resolved.plugins.join(", ")}`);
      }
    });

  profile
    .command("install")
    .description("Persist and immediately reconcile a repository profile")
    .argument("<profile>", "Profile name from `agent-env profile list`")
    .allowExcessArguments(false)
    .option("--path <component>", "Target component directory inside the repository (default: .)", singleValue("--path"))
    .option(
      "--harnesses <list>",
      "Limit generated files to selected harnesses: claude, codex, antigravity, or all",
      singleValue("--harnesses"),
    )
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action((profileArg: string, opts: { path?: string; harnesses?: string; hooks: boolean }) => {
      const sources = ctx.createSources?.();
      try {
        installProjectProfile(
          requireGitRoot(),
          ctx.loadCatalog(),
          profileArg,
          opts.path ?? ".",
          opts.hooks === false,
          sources,
          opts.harnesses !== undefined ? parseHarnessList(opts.harnesses) : undefined,
        );
      } finally {
        sources?.close();
      }
    });

  profile
    .command("remove")
    .description("Remove a declared repository profile and reconcile immediately")
    .argument("<profile>", "Declared profile name to remove")
    .allowExcessArguments(false)
    .option("--path <component>", "Target component directory inside the repository (default: .)", singleValue("--path"))
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action((profileArg: string, opts: { path?: string; hooks: boolean }) => {
      const sources = ctx.createSources?.();
      try {
        removeProjectProfile(requireGitRoot(), ctx.loadCatalog(), profileArg, opts.path ?? ".", opts.hooks === false, sources);
      } finally {
        sources?.close();
      }
    });

  profile
    .command("create")
    .description("Create or enrich a local profile in ~/.agent-env/catalog.json (prints an agent-ready prompt without flags)")
    .argument("[name]", "Profile name (lowercase kebab-case)")
    .allowExcessArguments(false)
    .addOption(
      new Option("--prompt", "Print an agent-ready interview prompt with live catalog context").conflicts([
        "stdin",
        "description",
        "extends",
        "skills",
        "agents",
        "plugins",
        "replace",
      ]),
    )
    .addOption(
      new Option("--stdin", "Read profile JSON definition from stdin").conflicts([
        "description",
        "extends",
        "skills",
        "agents",
        "plugins",
      ]),
    )
    .option("--description <text>", "One-line profile description", textValue("--description"))
    .option("--extends <profiles>", "Comma-separated base profiles to inherit (empty \"\" with --replace clears)", listValue("--extends"))
    .option("--skills <skills>", "Comma-separated skill names (empty \"\" with --replace clears)", listValue("--skills"))
    .option("--agents <specialists>", "Comma-separated specialist (persona) names (empty \"\" with --replace clears)", listValue("--agents"))
    .option("--plugins <plugins>", "Comma-separated catalog plugin keys (empty \"\" with --replace clears)", listValue("--plugins"))
    .option("--replace", "Replace provided lists instead of merging additively")
    .action(
      (
        nameArg: string | undefined,
        opts: {
          prompt?: boolean;
          stdin?: boolean;
          description?: string;
          extends?: string;
          skills?: string;
          agents?: string;
          plugins?: string;
          replace?: boolean;
        },
      ) => {
        const hasListFlags =
          opts.extends !== undefined ||
          opts.skills !== undefined ||
          opts.agents !== undefined ||
          opts.plugins !== undefined;
        const hasFlags = opts.description !== undefined || hasListFlags;
        if (opts.replace && !opts.stdin && !hasListFlags) {
          throw new Error("--replace requires --stdin or at least one list flag (--extends, --skills, --agents, --plugins)");
        }
        if (opts.prompt || (!opts.stdin && !hasFlags)) {
          console.log(buildCreationPrompt("profile", ctx.loadCatalog(), nameArg));
          return;
        }
        const root = globalRoot();
        let name: string;
        let patch: {
          description?: string;
          extends?: string[];
          skills?: string[];
          agents?: string[];
          plugins?: string[];
          replace?: boolean;
        };
        if (opts.stdin) {
          const payload = parseStdinJson(ctx);
          name = resolveNameWithStdin(nameArg, payload, "Profile");
          const { name: _ignored, ...rest } = payload;
          patch = { ...rest, ...(opts.replace ? { replace: true } : {}) } as typeof patch;
        } else {
          requireThat(Boolean(nameArg), "Profile name is required");
          name = id(nameArg);
          const allowEmpty = Boolean(opts.replace);
          patch = {
            ...(opts.description !== undefined ? { description: opts.description } : {}),
            ...(opts.extends !== undefined ? { extends: parseCsvList(opts.extends, allowEmpty) } : {}),
            ...(opts.skills !== undefined ? { skills: parseCsvList(opts.skills, allowEmpty) } : {}),
            ...(opts.agents !== undefined ? { agents: parseCsvList(opts.agents, allowEmpty) } : {}),
            ...(opts.plugins !== undefined ? { plugins: parseCsvList(opts.plugins, allowEmpty) } : {}),
            ...(opts.replace ? { replace: true } : {}),
          };
        }
        upsertProfile(root, ctx.builtInCatalog, name, patch);
        console.log(
          `Saved profile '${name}' in ~/.agent-env/catalog.json. Next: agent-env profile install ${name} (or agent-env update)`,
        );
      },
    );

  const specialist = program
    .command("specialist")
    .alias("persona")
    .description("List, inspect, create, or enrich local specialists (personas) in ~/.agent-env/catalog.json");

  specialist
    .command("list")
    .description("List available specialists (personas) in the active catalog")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const meta = catalog._overlay;
      const entries = Object.entries(catalog.specialists).map(([name, spec]) => ({
        name,
        description: spec.description,
        skills: spec.skills,
        source: meta?.customSpecialists.has(name)
          ? "custom"
          : meta?.extendedSpecialists.has(name)
            ? "extended"
            : "built-in",
      }));
      if (opts.json) {
        console.log(json(entries).trimEnd());
        return;
      }
      const lines = formatColumns(
        entries.map((e) => {
          const skills = e.skills.length ? ` [skills: ${e.skills.join(", ")}]` : "";
          const tag = e.source === "built-in" ? "" : ` (${e.source})`;
          return [e.name, e.description + skills + tag];
        }),
      );
      for (const line of lines) console.log(line);
    });

  specialist
    .command("show")
    .description("Inspect a specialist (persona) definition, skills, and operating instructions")
    .argument("<name>", "Specialist / persona name from `agent-env persona list`")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((nameArg: string, opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const name = id(nameArg);
      requireThat(Object.hasOwn(catalog.specialists, name), "Unknown specialist: " + name);
      const spec = catalog.specialists[name];
      const meta = catalog._overlay;
      const sourceLabel = meta?.customSpecialists.has(name)
        ? "custom"
        : meta?.extendedSpecialists.has(name)
          ? "extended"
          : "built-in";
      const data = { name, source: sourceLabel, ...spec };
      if (opts.json) {
        console.log(json(data).trimEnd());
        return;
      }
      console.log(`${name} (${sourceLabel}) — ${spec.description}`);
      console.log(`Skills: ${spec.skills.join(", ") || "none"}`);
      if (spec.body.trim()) console.log(`\n${spec.body.trim()}`);
    });

  specialist
    .command("create")
    .description("Create or enrich a local specialist/persona in ~/.agent-env/catalog.json (prints an agent-ready prompt without flags)")
    .argument("[name]", "Specialist / persona name (lowercase kebab-case)")
    .allowExcessArguments(false)
    .addOption(
      new Option("--prompt", "Print an agent-ready interview prompt with live catalog context").conflicts([
        "stdin",
        "description",
        "skills",
        "body",
        "replace",
      ]),
    )
    .addOption(
      new Option("--stdin", "Read specialist JSON definition from stdin").conflicts(["description", "skills", "body"]),
    )
    .option("--description <text>", "One-line role description", textValue("--description"))
    .option("--skills <skills>", "Comma-separated required skill names (empty \"\" with --replace clears)", listValue("--skills"))
    .option("--body <instructions>", "Operating instructions for this persona (pass \"\" to clear)", optionalEmptyTextValue("--body"))
    .option("--replace", "Replace skills list instead of merging additively")
    .action(
      (
        nameArg: string | undefined,
        opts: { prompt?: boolean; stdin?: boolean; description?: string; skills?: string; body?: string; replace?: boolean },
      ) => {
        const hasFlags = opts.description !== undefined || opts.skills !== undefined || opts.body !== undefined;
        if (opts.replace && !opts.stdin && opts.skills === undefined) {
          throw new Error("--replace requires --stdin or --skills");
        }
        if (opts.prompt || (!opts.stdin && !hasFlags)) {
          console.log(buildCreationPrompt("specialist", ctx.loadCatalog(), nameArg));
          return;
        }
        const root = globalRoot();
        let name: string;
        let patch: { description?: string; skills?: string[]; body?: string; replace?: boolean };
        if (opts.stdin) {
          const payload = parseStdinJson(ctx);
          name = resolveNameWithStdin(nameArg, payload, "Specialist");
          const { name: _ignored, ...rest } = payload;
          patch = { ...rest, ...(opts.replace ? { replace: true } : {}) } as typeof patch;
        } else {
          requireThat(Boolean(nameArg), "Specialist name is required");
          name = id(nameArg);
          patch = {
            ...(opts.description !== undefined ? { description: opts.description } : {}),
            ...(opts.skills !== undefined ? { skills: parseCsvList(opts.skills, Boolean(opts.replace)) } : {}),
            ...(opts.body !== undefined ? { body: opts.body } : {}),
            ...(opts.replace ? { replace: true } : {}),
          };
        }
        upsertSpecialist(root, ctx.builtInCatalog, name, patch);
        console.log(
          `Saved specialist '${name}' in ~/.agent-env/catalog.json. Attach it to a profile via agent-env profile create.`,
        );
      },
    );

  const catalogCmd = program
    .command("catalog")
    .description("Inspect, create, or remove local ~/.agent-env/catalog.json overlay entries");

  catalogCmd
    .command("create")
    .description("Apply a multi-item catalog overlay via --stdin, or print an agent-ready prompt without flags")
    .allowExcessArguments(false)
    .addOption(new Option("--prompt", "Print an agent-ready interview prompt with live catalog context").conflicts("stdin"))
    .addOption(new Option("--stdin", "Read a schema-1 catalog overlay JSON patch from stdin").conflicts("prompt"))
    .action((opts: { prompt?: boolean; stdin?: boolean }) => {
      if (opts.prompt || !opts.stdin) {
        console.log(buildCreationPrompt("catalog", ctx.loadCatalog()));
        return;
      }
      const patch = parseStdinJson(ctx);
      applyCatalogPatch(globalRoot(), ctx.builtInCatalog, patch);
      console.log("Updated ~/.agent-env/catalog.json. Run agent-env profile list to verify.");
    });

  catalogCmd
    .command("show")
    .description("Show the current ~/.agent-env/catalog.json overlay")
    .allowExcessArguments(false)
    .option("--json", "Output raw JSON (prints {} if no overlay exists)")
    .action((opts: { json?: boolean }) => {
      const overlay = readCatalogOverlay(globalRoot());
      if (opts.json) {
        console.log(json(overlay ?? {}).trimEnd());
        return;
      }
      if (!overlay) {
        console.log(
          "No local catalog overlay configured (~/.agent-env/catalog.json). Run `agent-env catalog create` to get started.",
        );
        return;
      }
      console.log(json(overlay).trimEnd());
    });

  catalogCmd
    .command("remove")
    .description("Remove a custom entry from ~/.agent-env/catalog.json")
    .argument("<kind>", "Entry type: profile, specialist, persona, skill, plugin, machine-skill, machine-plugin, or machine-tool")
    .argument("<name>", "Custom entry identifier to remove")
    .option("--force", "Skip cross-entry referential checks when repairing multiple broken overlay entries")
    .allowExcessArguments(false)
    .action((rawKind: string, rawName: string, opts: { force?: boolean }) => {
      const normalizedKind =
        rawKind === "persona"
          ? "specialist"
          : rawKind === "machine-skill"
            ? "global-skill"
            : rawKind === "machine-plugin"
              ? "global-plugin"
              : rawKind === "machine-tool"
                ? "global-tool"
                : rawKind;
      requireThat(
        normalizedKind === "profile" ||
          normalizedKind === "specialist" ||
          normalizedKind === "skill" ||
          normalizedKind === "plugin" ||
          normalizedKind === "global-skill" ||
          normalizedKind === "global-plugin" ||
          normalizedKind === "global-tool",
        "Kind must be one of: profile, specialist, persona, skill, plugin, machine-skill, machine-plugin, machine-tool",
      );
      const name = id(rawName);
      removeCatalogEntry(globalRoot(), ctx.builtInCatalog, normalizedKind, name, Boolean(opts.force));
      console.log(`Removed custom ${normalizedKind} '${name}' from ~/.agent-env/catalog.json.`);
    });
}
