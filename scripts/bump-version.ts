import fs from "node:fs";
import path from "node:path";

const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/;

function resolveNextVersion(current: string, arg: string): string {
  const m = current.match(SEMVER_RE);
  if (!m) throw new Error(`Current package.json version '${current}' is not valid SemVer`);
  const major = Number(m[1]);
  const minor = Number(m[2]);
  const patch = Number(m[3]);
  if (arg === "patch") return `${major}.${minor}.${patch + 1}`;
  if (arg === "minor") return `${major}.${minor + 1}.0`;
  if (arg === "major") return `${major + 1}.0.0`;
  const cleaned = arg.startsWith("v") ? arg.slice(1) : arg;
  if (!SEMVER_RE.test(cleaned)) {
    throw new Error(`Invalid version '${arg}'. Pass patch, minor, major, or SemVer (e.g. 0.2.0 or 0.2.0-beta.1).`);
  }
  return cleaned;
}

const arg = process.argv[2];
if (!arg) {
  console.error("Usage: npm run release:bump -- <patch|minor|major|X.Y.Z[-prerelease]>");
  process.exit(2);
}

const root = process.cwd();
const pkgPath = path.join(root, "package.json");
const lockPath = path.join(root, "package-lock.json");
const catalogPath = path.join(root, "catalog/agent-env.yml");

const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8")) as { version: string; [k: string]: unknown };
const next = resolveNextVersion(pkg.version, arg);

pkg.version = next;
fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + "\n");

if (fs.existsSync(lockPath)) {
  const lock = JSON.parse(fs.readFileSync(lockPath, "utf8")) as {
    version?: string;
    packages?: Record<string, { version?: string }>;
  };
  lock.version = next;
  if (lock.packages?.[""]) lock.packages[""].version = next;
  fs.writeFileSync(lockPath, JSON.stringify(lock, null, 2) + "\n");
}

const catalogRaw = fs.readFileSync(catalogPath, "utf8");
const updatedCatalog = catalogRaw.replace(/^version:\s*["']?[^"'\n]+["']?/m, `version: "${next}"`);
if (updatedCatalog === catalogRaw && !new RegExp(`^version:\\s*"${next.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"`, "m").test(catalogRaw)) {
  throw new Error("Could not find top-level 'version:' field in catalog/agent-env.yml");
}
fs.writeFileSync(catalogPath, updatedCatalog);

console.log(`Updated version to ${next} in package.json, package-lock.json, and catalog/agent-env.yml.`);
console.log("");
console.log("Next steps to publish a signed release:");
console.log(`  git commit -am "chore(release): v${next}"`);
console.log(`  git tag -a v${next} -m "Release v${next}"`);
console.log(`  git push origin main v${next}`);
