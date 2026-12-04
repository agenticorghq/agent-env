import path from "node:path";
import { spawnSync } from "node:child_process";
import { Command, Option } from "commander";
import {
  ALL_HARNESSES,
  id,
  isAllHarnesses,
  json,
  parseHarnessList,
  relative,
  requireThat,
  revision,
  source,
  validatePlugin,
  validateSkill,
  type NativePlugin,
  type Skill,
} from "../model.ts";
import { recover, withLock } from "../fs.ts";
import { sanitizePathEnv } from "../exec.ts";
import { readCatalogOverlay, removeCatalogEntry, setGlobalHarnesses, upsertGlobalPlugin, upsertGlobalSkill } from "../catalog.ts";
import {
  detectInstalledHarnesses,
  globalApply,
  globalCheck,
  globalInfo,
  globalRoot,
  globalState,
  hasMachineSetup,
} from "../global.ts";
import { head } from "../sources.ts";
import { refreshInstalled, resolveChannel, restorePrevious } from "../update.ts";
import { singleValue, type CliContext } from "./shared.ts";

export function registerGlobalCommands(program: Command, ctx: CliContext): void {
  const globalCmd = program
    .command("machine")
    .alias("global")
    .description("Manage machine-level skills, plugins, tools, and agent-env updates");

  globalCmd
    .command("apply")
    .description("Update and reconcile your machine environment")
    .allowExcessArguments(false)
    .addOption(
      new Option("--check", "Check read-only observed global drift (exits 0 clean, 1 drift, 2 error)").conflicts([
        "validate",
        "dryRun",
      ]),
    )
    .addOption(
      new Option("--validate", "Validate global catalog and persisted inventory integrity").conflicts([
        "check",
        "dryRun",
      ]),
    )
    .addOption(
      new Option("--dry-run", "Preview planned global file and tool changes without mutating disk or downloading updates").conflicts([
        "check",
        "validate",
        "json",
      ]),
    )
    .option("--json", "Output machine-readable JSON (with --check or --validate)")
    .option("--no-refresh", "Skip fetching a newer executable")
    .addOption(
      new Option("--preview", "Allow refreshing from prerelease preview builds").conflicts([
        "check",
        "validate",
        "dryRun",
        "refresh",
      ]),
    )
    .option("--no-tools", "Skip managed global tool installation and setup")
    .addOption(
      new Option("--harnesses <list>", "Limit generated files to selected harnesses: claude, codex, antigravity, or all")
        .argParser(singleValue("--harnesses"))
        .conflicts(["check", "validate"]),
    )
    .addOption(
      new Option("--upgrade-tools", "Upgrade owned Homebrew tools and re-run native tool setup").conflicts([
        "tools",
        "check",
        "validate",
      ]),
    )
    .action(
      (opts: {
        check?: boolean;
        validate?: boolean;
        dryRun?: boolean;
        json?: boolean;
        refresh: boolean;
        preview?: boolean;
        tools: boolean;
        harnesses?: string;
        upgradeTools?: boolean;
      }) => {
        const root = globalRoot();
        const noTools = opts.tools === false;
        if (opts.json) {
          requireThat(Boolean(opts.check || opts.validate), "--json is only supported with --check or --validate");
        }
        if (opts.check || opts.validate) {
          const catalog = ctx.loadCatalog();
          ctx.setExitCode(globalCheck(root, catalog, Boolean(opts.validate), noTools, Boolean(opts.json)));
          return;
        }
        const dryRun = Boolean(opts.dryRun);
        const noRefresh = opts.refresh === false || dryRun;
        const upgradeTools = Boolean(opts.upgradeTools);
        const parsedHarnesses = opts.harnesses !== undefined ? parseHarnessList(opts.harnesses) : undefined;
        // Validate AGENT_ENV_CHANNEL consistently across apply, --no-refresh, and --dry-run.
        const includePreview = resolveChannel(Boolean(opts.preview)) === "preview";
        const refresh = ctx.refreshInstalled ?? refreshInstalled;
        const runChild = ctx.spawnChild ?? spawnSync;
        // Refresh BEFORE loading ~/.agent-env/catalog.json so an older binary can upgrade even if the user's overlay uses newer built-in profiles/skills.
        if (!noRefresh && refresh(root, includePreview)) {
          const childArgs = [
            "machine",
            "apply",
            "--no-refresh",
            ...(noTools ? ["--no-tools"] : []),
            ...(upgradeTools ? ["--upgrade-tools"] : []),
            ...(parsedHarnesses ? ["--harnesses", parsedHarnesses.join(",")] : []),
          ];
          const env: NodeJS.ProcessEnv = { ...process.env, PATH: sanitizePathEnv(process.env.PATH) };
          const child = runChild(path.join(root, ".local/bin/agent-env"), childArgs, { stdio: "inherit", env });
          if (child.error) {
            try {
              restorePrevious(root);
            } catch (rollbackErr: unknown) {
              const rbMsg = rollbackErr instanceof Error ? rollbackErr.message : String(rollbackErr);
              throw new Error(`Refreshed agent-env failed to start (${child.error.message}); rollback unavailable: ${rbMsg}`);
            }
            throw new Error(
              `Refreshed agent-env failed to start (${child.error.message}); rolled back to previous verified executable`,
            );
          }
          if (child.signal) {
            // Fatal crash signals during refreshed startup roll back to the verified previous binary.
            if (["SIGSEGV", "SIGBUS", "SIGILL", "SIGABRT", "SIGKILL"].includes(child.signal)) {
              try {
                restorePrevious(root);
              } catch (rollbackErr: unknown) {
                const rbMsg = rollbackErr instanceof Error ? rollbackErr.message : String(rollbackErr);
                throw new Error(
                  `Refreshed agent-env terminated by signal ${child.signal}; rollback unavailable: ${rbMsg}`,
                );
              }
              throw new Error(
                `Refreshed agent-env terminated by signal ${child.signal}; rolled back to previous verified executable`,
              );
            }
            throw new Error(`Refreshed agent-env terminated by signal ${child.signal}`);
          }
          ctx.setExitCode(child.status ?? 2);
          return;
        }
        let catalog = ctx.loadCatalog();
        let selectedHarnesses = parsedHarnesses;
        if (
          selectedHarnesses === undefined &&
          !dryRun &&
          ctx.isStdinTty() &&
          !hasMachineSetup(root) &&
          !readCatalogOverlay(root)?.global?.harnesses
        ) {
          const detected = detectInstalledHarnesses(root);
          const defaultChoice = detected.length ? detected : [...ALL_HARNESSES];
          const defaultLabel = detected.length ? detected.join(",") : "all";
          console.log(
            detected.length
              ? `Detected installed harnesses: ${detected.join(", ")}`
              : "No native harnesses detected yet (claude, codex, antigravity).",
          );
          const answer = ctx
            .promptLine(
              `Harnesses to configure [${defaultLabel}] (Enter to confirm, or claude/codex/antigravity/all): `,
            )
            .trim();
          selectedHarnesses = answer ? parseHarnessList(answer) : defaultChoice;
        }
        if (selectedHarnesses !== undefined) {
          if (dryRun) {
            catalog = structuredClone(catalog);
            if (isAllHarnesses(selectedHarnesses)) delete catalog.global.harnesses;
            else catalog.global.harnesses = selectedHarnesses;
          } else {
            catalog = setGlobalHarnesses(root, ctx.builtInCatalog, selectedHarnesses).catalog;
          }
        }
        const sources = ctx.createSources?.();
        try {
          globalApply(root, catalog, noTools, upgradeTools, sources, dryRun);
        } finally {
          sources?.close();
        }
      },
    );

  globalCmd
    .command("info")
    .description("Show global tools, skill receipts, and optional native inventory")
    .allowExcessArguments(false)
    .option("--live", "Include live native agent inventory")
    .option("--json", "Output machine-readable JSON")
    .action((opts: { live?: boolean; json?: boolean }) => {
      globalInfo(globalRoot(), ctx.loadCatalog(), Boolean(opts.live), Boolean(opts.json));
    });

  globalCmd
    .command("recover")
    .description("Recover an interrupted global file transaction")
    .allowExcessArguments(false)
    .action(() => {
      const root = globalRoot();
      withLock(root, globalState, () => recover(root, globalState));
    });

  globalCmd
    .command("rollback")
    .description("Restore the verified previous AgentEnv executable backup")
    .allowExcessArguments(false)
    .action(() => {
      const root = globalRoot();
      restorePrevious(root);
      console.log("Restored previous verified AgentEnv executable.");
    });

  const globalPlugin = globalCmd
    .command("plugin")
    .description("List, install, or remove global (user-scoped) native plugins");

  globalPlugin
    .command("list")
    .description("List declared global plugins in the active catalog")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const catalogPlugins = catalog.plugins ?? {};
      const rows = (catalog.global.plugins ?? []).map((keyName) => ({
        name: keyName,
        ...catalogPlugins[keyName],
        source: catalog._overlay?.customPlugins.has(keyName) ? "custom" : "built-in",
      }));
      if (opts.json) {
        console.log(json(rows).trimEnd());
        return;
      }
      if (!rows.length) {
        console.log("No global plugins declared.");
        return;
      }
      for (const r of rows) {
        console.log(`${r.name.padEnd(20)} ${r.agent.padEnd(12)} ${r.id} (${r.repo}@${r.revision.slice(0, 8)}) [${r.source}]`);
      }
    });

  globalPlugin
    .command("install")
    .description("Declare a global (user-scoped) Claude or Antigravity plugin and reconcile immediately")
    .argument("<id>", "Claude plugin@marketplace or Antigravity package name")
    .allowExcessArguments(false)
    .requiredOption("--source <owner/repo>", "Source GitHub repository (owner/repo)", singleValue("--source"))
    .option("--agent <claude|antigravity>", "Target native agent (claude or antigravity; default: claude)", singleValue("--agent"))
    .option("--source-path <dir>", "Plugin directory inside repository (Antigravity only)", singleValue("--source-path"))
    .option("--revision <sha>", "Pinned 40-character Git commit SHA (defaults to resolving HEAD once)", singleValue("--revision"))
    .option("--name <key>", "Catalog plugin key (default: plugin name prefix)", singleValue("--name"))
    .option("--no-tools", "Skip managed global tool installation and setup during reconcile")
    .action(
      (
        pluginId: string,
        opts: {
          source: string;
          agent?: string;
          sourcePath?: string;
          revision?: string;
          name?: string;
          tools: boolean;
        },
      ) => {
        const agent = opts.agent ?? "claude";
        requireThat(
          agent === "claude" || agent === "antigravity",
          "Global plugins support --agent claude or --agent antigravity",
        );
        if (agent === "claude") {
          requireThat(opts.sourcePath === undefined, "Claude source path comes from its marketplace");
        }
        const repo = source(opts.source);
        const rev = opts.revision ? revision(opts.revision) : head(repo);
        const spec: NativePlugin = validatePlugin({
          agent,
          id: pluginId,
          repo,
          revision: rev,
          ...(agent === "antigravity" ? { path: relative(opts.sourcePath ?? ".", true) } : {}),
        });
        const keyName = id(opts.name ?? pluginId.split("@")[0]);
        const root = globalRoot();
        const { catalog } = upsertGlobalPlugin(root, ctx.builtInCatalog, keyName, spec);
        const sources = ctx.createSources?.();
        try {
          globalApply(root, catalog, opts.tools === false, false, sources);
        } finally {
          sources?.close();
        }
      },
    );

  globalPlugin
    .command("remove")
    .description("Remove a custom global plugin declaration and retire it on reconcile")
    .argument("<name>", "Catalog plugin key or plugin ID to remove from global.plugins")
    .allowExcessArguments(false)
    .option("--no-tools", "Skip managed global tool installation and setup during reconcile")
    .action((rawName: string, opts: { tools: boolean }) => {
      const root = globalRoot();
      const active = ctx.loadCatalog();
      const catalogPlugins = active.plugins ?? {};
      const matchedKey = (active.global.plugins ?? []).find(
        (k) => k === rawName || catalogPlugins[k]?.id === rawName,
      );
      const keyName = id(matchedKey ?? rawName);
      let nextCatalog = removeCatalogEntry(root, ctx.builtInCatalog, "global-plugin", keyName).catalog;
      const overlay = readCatalogOverlay(root);
      if (overlay?.plugins && Object.hasOwn(overlay.plugins, keyName)) {
        const stillReferenced = Object.values(nextCatalog.profiles).some((p) => (p.plugins ?? []).includes(keyName));
        if (!stillReferenced) {
          nextCatalog = removeCatalogEntry(root, ctx.builtInCatalog, "plugin", keyName).catalog;
        }
      }
      const sources = ctx.createSources?.();
      try {
        globalApply(root, nextCatalog, opts.tools === false, false, sources);
      } finally {
        sources?.close();
      }
    });

  const globalSkill = globalCmd
    .command("skill")
    .description("List, install, or remove global skills in ~/.agent-env/catalog.json");

  globalSkill
    .command("list")
    .description("List declared global skills in the active catalog")
    .allowExcessArguments(false)
    .option("--json", "Output machine-readable JSON")
    .action((opts: { json?: boolean }) => {
      const catalog = ctx.loadCatalog();
      const rows = catalog.global.skills.map((name) => {
        const spec = catalog.skills[name];
        return {
          name,
          policy: spec.policy,
          source: catalog._overlay?.customSkills.has(name) ? "custom" : "built-in",
          ...(spec.git ? { git: spec.git } : {}),
        };
      });
      if (opts.json) {
        console.log(json(rows).trimEnd());
        return;
      }
      for (const r of rows) {
        const loc = r.git ? `${r.git.repo}@${r.git.revision.slice(0, 8)} (${r.git.path})` : "built-in";
        console.log(`${r.name.padEnd(32)} [${r.policy}] ${loc} (${r.source})`);
      }
    });

  globalSkill
    .command("install")
    .description("Declare an external Git-pinned global skill and reconcile immediately")
    .argument("<owner/repo>", "Source GitHub repository (owner/repo)")
    .allowExcessArguments(false)
    .requiredOption("--skill <name>", "Skill identifier", singleValue("--skill"))
    .requiredOption(
      "--source-path <dir>",
      "Relative path to the skill directory inside the repository",
      singleValue("--source-path"),
    )
    .option("--revision <sha>", "Pinned 40-character Git commit SHA (defaults to resolving HEAD once)", singleValue("--revision"))
    .option("--manual", "Install with manual invocation policy instead of auto")
    .option("--no-tools", "Skip managed global tool installation and setup during reconcile")
    .action(
      (
        repoArg: string,
        opts: {
          skill: string;
          sourcePath: string;
          revision?: string;
          manual?: boolean;
          tools: boolean;
        },
      ) => {
        const repo = source(repoArg);
        const rev = opts.revision ? revision(opts.revision) : head(repo);
        const spec: Skill = validateSkill({
          name: id(opts.skill),
          policy: opts.manual ? "manual" : "auto",
          git: { repo, revision: rev, path: relative(opts.sourcePath) },
        });
        const root = globalRoot();
        const { catalog } = upsertGlobalSkill(root, ctx.builtInCatalog, spec);
        const sources = ctx.createSources?.();
        try {
          globalApply(root, catalog, opts.tools === false, false, sources);
        } finally {
          sources?.close();
        }
      },
    );

  globalSkill
    .command("remove")
    .description("Remove a custom global skill declaration and reconcile immediately")
    .argument("<name>", "Custom global skill identifier to remove")
    .allowExcessArguments(false)
    .option("--no-tools", "Skip managed global tool installation and setup during reconcile")
    .action((rawName: string, opts: { tools: boolean }) => {
      const root = globalRoot();
      const name = id(rawName);
      let nextCatalog = removeCatalogEntry(root, ctx.builtInCatalog, "global-skill", name).catalog;
      const overlay = readCatalogOverlay(root);
      if (overlay?.skills && Object.hasOwn(overlay.skills, name)) {
        const usedByProfile = Object.values(nextCatalog.profiles).some((p) => p.skills.includes(name));
        const usedBySpecialist = Object.values(nextCatalog.specialists).some((s) => s.skills.includes(name));
        if (!usedByProfile && !usedBySpecialist) {
          nextCatalog = removeCatalogEntry(root, ctx.builtInCatalog, "skill", name).catalog;
        }
      }
      const sources = ctx.createSources?.();
      try {
        globalApply(root, nextCatalog, opts.tools === false, false, sources);
      } finally {
        sources?.close();
      }
    });
}
