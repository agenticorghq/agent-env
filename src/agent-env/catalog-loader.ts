import fs from "node:fs";
import path from "node:path";
import YAML from "yaml";
import { compareCodepoints, object, relative, requireThat, type Catalog } from "./model.ts";

function readSkillDirectory(catalogDir: string, relDir: string): Record<string, string> {
  const cleanDir = relative(relDir);
  const absRoot = fs.realpathSync(catalogDir);
  const absDir = path.resolve(absRoot, cleanDir);
  requireThat(absDir.startsWith(absRoot + path.sep), "Catalog skill path escapes catalog directory: " + relDir);
  const st = fs.lstatSync(absDir);
  requireThat(st.isDirectory() && !st.isSymbolicLink(), "Catalog skill path must be a regular directory: " + relDir);

  const files: Record<string, string> = {};
  const walk = (sub: string) => {
    const dirPath = sub ? path.join(absDir, sub) : absDir;
    for (const entry of fs.readdirSync(dirPath).sort(compareCodepoints)) {
      const relFile = sub ? `${sub}/${entry}` : entry;
      const full = path.join(absDir, relFile);
      const stat = fs.lstatSync(full);
      requireThat(!stat.isSymbolicLink(), "Symlinks are not allowed inside catalog skill directory: " + relFile);
      if (stat.isDirectory()) {
        walk(relFile);
      } else {
        requireThat(stat.isFile(), "Non-file entry inside catalog skill directory: " + relFile);
        files[relative(relFile)] = fs.readFileSync(full, "utf8");
      }
    }
  };
  walk("");
  requireThat(typeof files["SKILL.md"] === "string", "Catalog skill directory missing SKILL.md: " + relDir);
  return files;
}

export function loadCatalogFromDir(catalogDir: string): Catalog {
  const raw = YAML.parse(fs.readFileSync(path.join(catalogDir, "agent-env.yml"), "utf8"));
  requireThat(object(raw), "Invalid catalog/agent-env.yml: expected root object");

  if (object(raw.skills)) {
    const resolvedSkills: Record<string, unknown> = {};
    for (const [name, entry] of Object.entries(raw.skills)) {
      requireThat(object(entry), "Invalid catalog skill entry: " + name);
      if (typeof entry.path === "string") {
        requireThat(entry.git === undefined && entry.files === undefined, "Skill cannot mix path with git/files: " + name);
        const { path: relPath, ...rest } = entry;
        resolvedSkills[name] = { ...rest, files: readSkillDirectory(catalogDir, relPath) };
      } else {
        resolvedSkills[name] = entry;
      }
    }
    raw.skills = resolvedSkills;
  }

  if (object(raw.global) && object(raw.global.tools)) {
    raw.global.tools = Object.entries(raw.global.tools).map(([bin, formula]) => [bin, formula]);
  }
  if (raw.plugins === undefined) raw.plugins = {};
  if (object(raw.global) && raw.global.plugins === undefined) raw.global.plugins = [];

  return raw as unknown as Catalog;
}
