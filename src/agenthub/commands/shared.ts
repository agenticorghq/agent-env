import fs from "node:fs";
import type { SpawnSyncOptions, SpawnSyncReturns } from "node:child_process";
import { id, object, requireThat, type Catalog } from "../model.ts";
import { gitRoot } from "../project.ts";
import type { Sources } from "../sources.ts";

export type CliContext = {
  builtInCatalog: Catalog;
  loadCatalog: () => Catalog;
  setExitCode: (code: number) => void;
  readStdin: () => string;
  isStdinTty: () => boolean;
  promptLine: (question: string) => string;
  createSources?: () => Sources;
  refreshInstalled?: (root: string, includePreview: boolean) => boolean;
  spawnChild?: (cmd: string, args: string[], opts: SpawnSyncOptions) => SpawnSyncReturns<Buffer | string>;
};

export function defaultPromptLine(question: string): string {
  process.stdout.write(question);
  const chunks: number[] = [];
  const buf = Buffer.alloc(1);
  while (chunks.length < 256) {
    let n = 0;
    try {
      n = fs.readSync(0, buf, 0, 1, null);
    } catch {
      break;
    }
    if (n <= 0) break;
    if (buf[0] === 0x0a) break; // '\n'
    if (buf[0] !== 0x0d) chunks.push(buf[0]);
  }
  return Buffer.from(chunks).toString("utf8");
}

export function requireGitRoot(): string {
  try {
    return gitRoot(process.cwd());
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    if (/not a git repository/i.test(msg)) {
      throw new Error("No Git repository found. For your machine use agent-hub machine apply.");
    }
    throw e;
  }
}

export function singleValue(flag: string) {
  return (value: string, previous: string | undefined): string => {
    requireThat(previous === undefined, `Duplicate option ${flag}`);
    requireThat(value.length > 0 && !value.startsWith("--"), `Missing option value ${flag}`);
    return value;
  };
}

export function listValue(flag: string) {
  return (value: string, previous: string | undefined): string => {
    requireThat(previous === undefined, `Duplicate option ${flag}`);
    requireThat(!value.startsWith("--"), `Missing option value ${flag}`);
    return value;
  };
}

export function textValue(flag: string) {
  return (value: string, previous: string | undefined): string => {
    requireThat(previous === undefined, `Duplicate option ${flag}`);
    requireThat(value.length > 0, `Missing option value ${flag}`);
    return value;
  };
}

export function optionalEmptyTextValue(flag: string) {
  return (value: string, previous: string | undefined): string => {
    requireThat(previous === undefined, `Duplicate option ${flag}`);
    return value;
  };
}

export function parseCsvList(raw: string | undefined, allowEmpty = false): string[] | undefined {
  if (raw === undefined) return undefined;
  const trimmed = raw.trim();
  if (trimmed === "") {
    requireThat(allowEmpty, "Expected at least one comma-separated identifier (pass --replace with \"\" to clear)");
    return [];
  }
  const items = trimmed
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  requireThat(items.length > 0, "Expected at least one comma-separated identifier");
  return items;
}

export function parseStdinJson(ctx: CliContext): Record<string, unknown> {
  requireThat(!ctx.isStdinTty(), "No piped input on stdin; pipe JSON via `<<'EOF' ... EOF` or run with `--prompt`");
  const raw = ctx.readStdin().trim();
  requireThat(raw.length > 0, "Expected JSON on stdin");
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (e: unknown) {
    const msg = e instanceof Error ? e.message : String(e);
    throw new Error(`Invalid JSON on stdin: ${msg}`);
  }
  requireThat(object(parsed), "Stdin payload must be a JSON object");
  return parsed;
}

export function formatColumns(rows: [string, string][]): string[] {
  const width = Math.max(0, ...rows.map(([name]) => name.length)) + 2;
  return rows.map(([name, detail]) => name.padEnd(width) + detail);
}

export function resolveNameWithStdin(
  positional: string | undefined,
  payload: Record<string, unknown>,
  label: string,
): string {
  requireThat(
    payload.name === undefined || typeof payload.name === "string",
    `${label} JSON "name" must be a string`,
  );
  const fromJson = typeof payload.name === "string" ? payload.name : undefined;
  if (positional && fromJson) {
    requireThat(
      positional === fromJson,
      `${label} name mismatch between argument '${positional}' and JSON '${fromJson}'`,
    );
  }
  const target = positional ?? fromJson;
  requireThat(Boolean(target), `${label} name is required (pass <name> or include "name" in JSON)`);
  return id(target);
}

export function defaultReadStdin(): string {
  return fs.readFileSync(0, "utf8");
}
