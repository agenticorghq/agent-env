import fs from "node:fs";
import path from "node:path";

const SEMVER_RE = /^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/;

function resolveNextVersion(current: string, arg: string): string {
  const m = current.match(SEMVER_RE);
  if (!m) throw new Error(`Current Cargo.toml version '${current}' is not valid SemVer`);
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
  console.error("Usage: node --experimental-strip-types scripts/bump-version.ts <patch|minor|major|X.Y.Z[-prerelease]>");
  process.exit(2);
}

const root = process.cwd();
const cargoTomlPath = path.join(root, "Cargo.toml");
const cargoLockPath = path.join(root, "Cargo.lock");
const catalogPath = path.join(root, "catalog/agent-env.yml");

const cargoToml = fs.readFileSync(cargoTomlPath, "utf8");
const verMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
if (!verMatch) {
  throw new Error("Could not find package version in Cargo.toml");
}
const current = verMatch[1];
const next = resolveNextVersion(current, arg);

const updatedCargoToml = cargoToml.replace(/^version\s*=\s*"[^"]+"/m, `version = "${next}"`);
fs.writeFileSync(cargoTomlPath, updatedCargoToml);

if (fs.existsSync(cargoLockPath)) {
  const lockRaw = fs.readFileSync(cargoLockPath, "utf8");
  const updatedLock = lockRaw.replace(
    /(\[\[package\]\]\nname = "agent-env"\nversion = ")[^"]+(")/,
    `$1${next}$2`,
  );
  if (updatedLock === lockRaw && !lockRaw.includes(`name = "agent-env"\nversion = "${next}"`)) {
    throw new Error("Could not update agent-env package version in Cargo.lock");
  }
  fs.writeFileSync(cargoLockPath, updatedLock);
}

const catalogRaw = fs.readFileSync(catalogPath, "utf8");
const updatedCatalog = catalogRaw.replace(/^version:\s*["']?[^"'\n]+["']?/m, `version: "${next}"`);
if (
  updatedCatalog === catalogRaw &&
  !new RegExp(`^version:\\s*"${next.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"`, "m").test(catalogRaw)
) {
  throw new Error("Could not find top-level 'version:' field in catalog/agent-env.yml");
}
fs.writeFileSync(catalogPath, updatedCatalog);

console.log(`Updated version to ${next} in Cargo.toml, Cargo.lock, and catalog/agent-env.yml.`);
console.log("");
console.log("Next steps to publish a signed release:");
console.log(`  git commit -am "chore(release): v${next}"`);
console.log(`  git tag -a v${next} -m "Release v${next}"`);
console.log(`  git push origin main v${next}`);
