import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { requireThat } from "./model.ts";

export type CommandOptions = {
  env?: NodeJS.ProcessEnv;
  input?: Buffer | string;
  interactive?: boolean;
  timeout?: number;
};

export function sanitizePathEnv(rawPath: string | undefined): string {
  return (rawPath || "")
    .split(path.delimiter)
    .filter((entry) => entry.length > 0 && path.isAbsolute(entry))
    .join(path.delimiter);
}

export function resolveExecutable(name: string, rawPath: string | undefined = process.env.PATH): string | null {
  if (!name) return null;
  if (name.includes("/")) {
    try {
      fs.accessSync(name, fs.constants.X_OK);
      return fs.statSync(name).isFile() ? name : null;
    } catch {
      return null;
    }
  }
  const dirs = sanitizePathEnv(rawPath).split(path.delimiter).filter(Boolean);
  for (const dir of dirs) {
    try {
      const f = path.join(dir, name);
      fs.accessSync(f, fs.constants.X_OK);
      if (fs.statSync(f).isFile()) return f;
    } catch {
      // Keep searching remaining absolute PATH entries.
    }
  }
  return null;
}

export function command(args: string[], cwd: string, options: CommandOptions = {}): Buffer {
  const env: NodeJS.ProcessEnv = { ...(options.env || process.env) };
  env.PATH = sanitizePathEnv(env.PATH);
  const bin = args[0].includes("/") ? args[0] : (resolveExecutable(args[0], env.PATH) ?? args[0]);
  const r = spawnSync(bin, args.slice(1), {
    cwd,
    env,
    input: options.input,
    stdio: options.interactive ? "inherit" : ["pipe", "pipe", "pipe"],
    maxBuffer: 250_000_000,
    timeout: options.timeout || 180_000,
  });
  if (r.error) throw r.error;
  requireThat(
    r.status === 0,
    args.slice(0, 2).join(" ") +
      " failed" +
      (r.signal ? ` (signal ${r.signal})` : r.status !== null ? ` (exit ${r.status})` : "") +
      (r.stderr ? ": " + r.stderr.toString().slice(-1500) : ""),
  );
  return (r.stdout as Buffer | null) || Buffer.alloc(0);
}

export function available(name: string): boolean {
  return resolveExecutable(name, process.env.PATH) !== null;
}
