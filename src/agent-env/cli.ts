#!/usr/bin/env bun
import { fileURLToPath } from "node:url";
import { Command, CommanderError } from "commander";
import { builtInCatalog } from "./default-catalog.ts";
import { requireThat } from "./model.ts";
import { samePath } from "./fs.ts";
import { loadCatalog as loadMergedCatalog } from "./catalog.ts";
import { globalRoot } from "./global.ts";
import { activateCandidateFile, RELEASE_TAG_RE } from "./update.ts";
import { defaultPromptLine, defaultReadStdin, type CliContext } from "./commands/shared.ts";
import { registerRepoCommands } from "./commands/repo.ts";
import { registerCatalogCommands } from "./commands/catalog-cmd.ts";
import { registerGlobalCommands } from "./commands/global-cmd.ts";

function versionString(): string {
  const version = process.env.AGENT_ENV_VERSION || builtInCatalog.version;
  return `agent-env ${version} (${process.env.AGENT_ENV_RELEASE || "development"})`;
}

export type MainOptions = {
  readStdin?: () => string;
  isStdinTty?: () => boolean;
  promptLine?: (question: string) => string;
  createSources?: CliContext["createSources"];
  refreshInstalled?: CliContext["refreshInstalled"];
  spawnChild?: CliContext["spawnChild"];
};

export function createProgram(
  onExitCode: (code: number) => void = () => {},
  options: MainOptions = {},
): Command {
  const ctx: CliContext = {
    builtInCatalog,
    loadCatalog: () => loadMergedCatalog(globalRoot(), builtInCatalog),
    setExitCode: onExitCode,
    readStdin: options.readStdin ?? defaultReadStdin,
    isStdinTty: options.isStdinTty ?? (() => Boolean(process.stdin.isTTY)),
    promptLine: options.promptLine ?? defaultPromptLine,
    createSources: options.createSources,
    refreshInstalled: options.refreshInstalled,
    spawnChild: options.spawnChild,
  };

  const program = new Command("agent-env")
    .description("Personal agent environment manager (repository scope by default; global scope explicit)")
    .version(versionString(), "-v, --version", "Show AgentEnv version and release metadata")
    .allowExcessArguments(false)
    .showSuggestionAfterError(true)
    .exitOverride()
    .configureOutput({
      writeOut: (str) => console.log(str.replace(/\n$/, "")),
      writeErr: (str) => console.error(str.replace(/\n$/, "")),
      outputError: () => {},
    });

  // Hidden bootstrap commands shared with install.sh.
  program
    .command("bootstrap-protocol", { hidden: true })
    .description("Print the supported installer bootstrap protocol marker")
    .allowExcessArguments(false)
    .action(() => {
      console.log("agent-env-bootstrap-1");
    });

  program
    .command("self-install", { hidden: true })
    .description("Activate the current executable using its verified SHA-256 checksum")
    .argument("<checksum>", "Expected SHA-256 hex digest of this executable")
    .option("--channel <stable|preview>", "Release channel metadata recorded by installer")
    .option("--tag <tag>", "Release tag metadata recorded by installer")
    .allowExcessArguments(false)
    .action((checksum: string, opts: { channel?: string; tag?: string }) => {
      requireThat(/^[0-9a-f]{64}$/.test(checksum), "Invalid installer checksum");
      const channel = opts.channel === "stable" || opts.channel === "preview" ? opts.channel : undefined;
      const tag = opts.tag && RELEASE_TAG_RE.test(opts.tag) ? opts.tag : undefined;
      activateCandidateFile(globalRoot(), process.execPath, checksum, undefined, {
        ...(channel ? { channel } : {}),
        ...(tag ? { tag } : {}),
      });
    });

  program
    .command("version")
    .description("Show AgentEnv version and release metadata")
    .allowExcessArguments(false)
    .action(() => {
      console.log(versionString());
    });

  registerRepoCommands(program, ctx);
  registerCatalogCommands(program, ctx);
  registerGlobalCommands(program, ctx);

  return program;
}

function findHelpCommand(root: Command, names: string[]): Command {
  let current = root;
  for (const name of names) {
    requireThat(!name.startsWith("-"), `Unknown option '${name}'`);
    const next = current.commands.find((cmd) => cmd.name() === name || cmd.aliases().includes(name));
    requireThat(Boolean(next), `Unknown command '${name}'`);
    current = next!;
  }
  return current;
}

export function main(argv: string[] = process.argv.slice(2), options: MainOptions = {}): number {
  let exitCode = 0;
  const program = createProgram((code) => {
    exitCode = code;
  }, options);

  if (argv.length === 0) {
    program.outputHelp();
    return 0;
  }

  try {
    if (argv[0] === "help") {
      const rest = argv.slice(1);
      if (rest.length === 1 && (rest[0] === "--help" || rest[0] === "-h")) {
        program.outputHelp();
        return 0;
      }
      findHelpCommand(program, rest).outputHelp();
      return 0;
    }
    const normalized = argv[0] === "--version" || argv[0] === "-v" ? ["version", ...argv.slice(1)] : argv;
    program.parse(normalized, { from: "user" });
    return exitCode;
  } catch (error: unknown) {
    if (error instanceof CommanderError) {
      if (error.exitCode === 0) return 0;
      const clean = error.message.replace(/^error:\s*/i, "");
      if (clean && clean !== "(outputHelp)") console.error(`ERROR: ${clean}`);
      return 2;
    }
    const message = error instanceof Error ? error.message : String(error);
    console.error(`ERROR: ${message}`);
    return 2;
  }
}

const isEntrypoint =
  Boolean((import.meta as { main?: boolean }).main) ||
  (Boolean(process.argv[1]) && samePath(process.argv[1], fileURLToPath(import.meta.url)));

if (isEntrypoint) {
  process.exitCode = main();
}
