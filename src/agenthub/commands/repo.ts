import { Command, Option } from "commander";
import { compareCodepoints, id, json, parseHarnessList, requireThat } from "../model.ts";
import { recover, withLock } from "../fs.ts";
import {
  applyProjectWithHooks,
  checkProject,
  installExternalSkill,
  installProjectPlugin,
  removeExternalSkill,
  removeProjectPlugin,
  setProjectHarnesses,
  state,
} from "../project.ts";
import { projectInfo } from "../project-info.ts";
import { formatColumns, requireGitRoot, singleValue, type CliContext } from "./shared.ts";

export function registerRepoCommands(program: Command, ctx: CliContext): void {
  program
    .command("apply")
    .description("Reconcile the current Git repository/worktree using its saved recipe")
    .allowExcessArguments(false)
    .addOption(
      new Option("--check", "Check read-only observed drift (exits 0 clean, 1 drift, 2 error)").conflicts([
        "validate",
        "dryRun",
      ]),
    )
    .addOption(
      new Option("--validate", "Validate declarations and persisted recipe/inventory integrity").conflicts([
        "check",
        "dryRun",
      ]),
    )
    .addOption(
      new Option("--dry-run", "Preview planned file changes without mutating disk or running hooks").conflicts([
        "check",
        "validate",
        "json",
      ]),
    )
    .option("--json", "Output machine-readable JSON (with --check or --validate)")
    .addOption(
      new Option("--harnesses <list>", "Limit generated files to selected harnesses: claude, codex, antigravity, or all")
        .argParser(singleValue("--harnesses"))
        .conflicts(["check", "validate"]),
    )
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action(
      (opts: {
        check?: boolean;
        validate?: boolean;
        dryRun?: boolean;
        json?: boolean;
        harnesses?: string;
        hooks: boolean;
      }) => {
        const root = requireGitRoot();
        const catalog = ctx.loadCatalog();
        if (opts.json) {
          requireThat(Boolean(opts.check || opts.validate), "--json is only supported with --check or --validate");
        }
        if (opts.check || opts.validate) {
          ctx.setExitCode(checkProject(root, catalog, Boolean(opts.validate), Boolean(opts.json)));
          return;
        }
        const sources = ctx.createSources?.();
        try {
          if (opts.harnesses !== undefined) {
            setProjectHarnesses(root, catalog, parseHarnessList(opts.harnesses), {
              update: false,
              dryRun: Boolean(opts.dryRun),
              noHooks: opts.hooks === false,
              sources,
            });
          } else {
            applyProjectWithHooks(root, catalog, {
              update: false,
              dryRun: Boolean(opts.dryRun),
              noHooks: opts.hooks === false,
              sources,
            });
          }
        } finally {
          sources?.close();
        }
      },
    );

  program
    .command("update")
    .description("Refresh saved repository recipes from the active catalog")
    .allowExcessArguments(false)
    .option("--dry-run", "Preview planned updates without mutating disk or running hooks")
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action((opts: { dryRun?: boolean; hooks: boolean }) => {
      const sources = ctx.createSources?.();
      try {
        applyProjectWithHooks(requireGitRoot(), ctx.loadCatalog(), {
          update: true,
          dryRun: Boolean(opts.dryRun),
          noHooks: opts.hooks === false,
          sources,
        });
      } finally {
        sources?.close();
      }
    });

  program
    .command("info")
    .description("Show repository profiles, ownership, validation status, and optional native inventory")
    .allowExcessArguments(false)
    .option("--live", "Include live native agent inventory")
    .option("--json", "Output machine-readable JSON")
    .action((opts: { live?: boolean; json?: boolean }) => {
      projectInfo(requireGitRoot(), ctx.loadCatalog(), { live: Boolean(opts.live), json: Boolean(opts.json) });
    });

  program
    .command("recover")
    .description("Recover an interrupted repository file transaction")
    .allowExcessArguments(false)
    .action(() => {
      const root = requireGitRoot();
      withLock(root, state, () => recover(root, state));
    });

  const skill = program.command("skill").description("List, install, or remove repository skills");

  skill
    .command("list")
    .description("List available skills in the active catalog")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const meta = catalog._overlay;
      const entries = Object.entries(catalog.skills)
        .sort(([a], [b]) => compareCodepoints(a, b))
        .map(([name, spec]) => ({
          name,
          policy: spec.policy,
          origin: spec.git ? spec.git.repo : "inline",
          source: meta?.customSkills.has(name)
            ? "custom"
            : meta?.overriddenSkills.has(name)
              ? "overridden"
              : "built-in",
        }));
      if (opts.json) {
        console.log(json(entries).trimEnd());
        return;
      }
      const lines = formatColumns(
        entries.map((e) => {
          const tag = e.source === "built-in" ? "" : ` (${e.source})`;
          return [e.name, `[${e.policy}] ${e.origin}${tag}`];
        }),
      );
      for (const line of lines) console.log(line);
    });

  skill
    .command("show")
    .description("Show details for a single skill in the active catalog")
    .argument("<name>", "Skill identifier")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((rawName: string, opts: { json?: boolean }) => {
      const name = id(rawName);
      const catalog = ctx.loadCatalog();
      requireThat(Object.hasOwn(catalog.skills, name), "Unknown skill: " + name);
      const spec = catalog.skills[name];
      const meta = catalog._overlay;
      const sourceLabel = meta?.customSkills.has(name)
        ? "custom"
        : meta?.overriddenSkills.has(name)
          ? "overridden"
          : "built-in";
      const data = {
        name,
        source: sourceLabel,
        policy: spec.policy,
        ...(spec.git ? { git: spec.git } : { files: Object.keys(spec.files || {}).sort(compareCodepoints) }),
      };
      if (opts.json) {
        console.log(json(data).trimEnd());
        return;
      }
      console.log(`${name} (${sourceLabel}) [${spec.policy}]`);
      if (spec.git) {
        console.log(`Source: ${spec.git.repo} @ ${spec.git.revision} (${spec.git.path})`);
      } else {
        console.log(`Inline files: ${Object.keys(spec.files || {}).sort(compareCodepoints).join(", ") || "none"}`);
      }
    });

  skill
    .command("install")
    .description("Install an external Git-pinned skill into the repository")
    .argument("<owner/repo>", "Source GitHub repository (owner/repo)")
    .allowExcessArguments(false)
    .requiredOption("--skill <name>", "Skill identifier", singleValue("--skill"))
    .requiredOption(
      "--source-path <dir>",
      "Relative path to the skill directory inside the repository",
      singleValue("--source-path"),
    )
    .option("--revision <sha>", "Pinned 40-character Git commit SHA (defaults to resolving HEAD once)", singleValue("--revision"))
    .option("--path <component>", "Target component directory inside the repository (default: .)", singleValue("--path"))
    .option("--manual", "Install with manual invocation policy instead of auto")
    .option("--local", "Install into ignored personal local scope")
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action(
      (
        repoArg: string,
        opts: {
          skill: string;
          sourcePath: string;
          revision?: string;
          path?: string;
          manual?: boolean;
          local?: boolean;
          hooks: boolean;
        },
      ) => {
        const sources = ctx.createSources?.();
        try {
          installExternalSkill(requireGitRoot(), ctx.loadCatalog(), {
            repo: repoArg,
            skill: opts.skill,
            sourcePath: opts.sourcePath,
            revision: opts.revision,
            path: opts.path,
            manual: opts.manual,
            local: opts.local,
            noHooks: opts.hooks === false,
            sources,
          });
        } finally {
          sources?.close();
        }
      },
    );

  skill
    .command("remove")
    .description("Remove a declared external skill from the repository")
    .argument("<name>", "Declared external skill identifier")
    .allowExcessArguments(false)
    .option("--path <component>", "Target component directory inside the repository (default: .)", singleValue("--path"))
    .option("--local", "Remove from ignored personal local scope")
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action((nameArg: string, opts: { path?: string; local?: boolean; hooks: boolean }) => {
      const sources = ctx.createSources?.();
      try {
        removeExternalSkill(requireGitRoot(), ctx.loadCatalog(), {
          name: nameArg,
          path: opts.path,
          local: opts.local,
          noHooks: opts.hooks === false,
          sources,
        });
      } finally {
        sources?.close();
      }
    });

  const plugin = program.command("plugin").description("Install or remove repository-scoped native plugins");

  plugin
    .command("install")
    .description("Install a repository-scoped Claude plugin or Antigravity workspace package")
    .argument("<id>", "Claude plugin@marketplace or Antigravity package name")
    .allowExcessArguments(false)
    .requiredOption("--source <owner/repo>", "Source GitHub repository (owner/repo)", singleValue("--source"))
    .option("--agent <claude|antigravity>", "Target native agent (claude or antigravity; default: claude)", singleValue("--agent"))
    .option("--source-path <dir>", "Plugin directory inside repository (Antigravity only)", singleValue("--source-path"))
    .option("--revision <sha>", "Pinned 40-character Git commit SHA (defaults to resolving HEAD once)", singleValue("--revision"))
    .option("--local", "Install into ignored personal local scope")
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action(
      (
        pluginId: string,
        opts: {
          source: string;
          agent?: string;
          sourcePath?: string;
          revision?: string;
          local?: boolean;
          hooks: boolean;
        },
      ) => {
        const sources = ctx.createSources?.();
        try {
          installProjectPlugin(requireGitRoot(), ctx.loadCatalog(), {
            id: pluginId,
            source: opts.source,
            agent: opts.agent,
            sourcePath: opts.sourcePath,
            revision: opts.revision,
            local: opts.local,
            noHooks: opts.hooks === false,
            sources,
          });
        } finally {
          sources?.close();
        }
      },
    );

  plugin
    .command("remove")
    .description("Remove a declared repository plugin")
    .argument("<id>", "Declared plugin identifier")
    .allowExcessArguments(false)
    .option("--agent <claude|antigravity>", "Target native agent (claude or antigravity; default: claude)", singleValue("--agent"))
    .option("--local", "Remove from ignored personal local scope")
    .option("--no-hooks", "Skip post-apply Gortex tracking hook")
    .action((pluginId: string, opts: { agent?: string; local?: boolean; hooks: boolean }) => {
      const sources = ctx.createSources?.();
      try {
        removeProjectPlugin(requireGitRoot(), ctx.loadCatalog(), {
          id: pluginId,
          agent: opts.agent,
          local: opts.local,
          noHooks: opts.hooks === false,
          sources,
        });
      } finally {
        sources?.close();
      }
    });
}
