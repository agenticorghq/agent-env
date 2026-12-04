import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { empty, json, type Catalog } from "../../src/agent-env/model.ts";

export const catalog: Catalog = {
  version: "fixture",
  architecture: "Architecture fixture",
  protocol: "Protocol fixture",
  global: { skills: ["example"], tools: [] },
  skills: {
    example: {
      name: "example",
      policy: "auto",
      files: {
        "SKILL.md": "---\nname: example\ndescription: Fixture\n---\nFixture\n",
        "references/details.md": "Details\n",
      },
    },
  },
  specialists: {},
  profiles: {
    example: { description: "Fixture", extends: [], skills: ["example"], agents: [] },
    extra: { description: "Extra", extends: [], skills: [], agents: [] },
  },
};

export const manifest = () => ({ ...empty(), components: { ".": ["example"] } });

export function write(root: string, relPath: string, data: unknown): void {
  const full = path.join(root, relPath);
  fs.mkdirSync(path.dirname(full), { recursive: true });
  fs.writeFileSync(full, typeof data === "string" ? data : json(data));
}

export function fixture(fn: (root: string, base: string) => void): void {
  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "agent-env-regression-")));
  const root = path.join(base, "repo");
  fs.mkdirSync(root);
  const env = { ...process.env };
  const log = console.log;
  execFileSync("git", ["init", "-q"], { cwd: root });
  console.log = () => {};
  try {
    fn(root, base);
  } finally {
    console.log = log;
    for (const k of Object.keys(process.env)) {
      if (!(k in env)) delete process.env[k];
    }
    Object.assign(process.env, env);
    fs.rmSync(base, { recursive: true, force: true });
  }
}
