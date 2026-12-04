import { mkdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { loadCatalogFromDir } from "../src/agent-env/catalog-loader.ts";

type BunBuildPlugin = {
  name: string;
  setup(build: {
    onLoad(
      filter: { filter: RegExp },
      cb: () => { contents: string; loader: "js" },
    ): void;
  }): void;
};

declare const Bun: {
  version: string;
  build(options: Record<string, unknown>): Promise<{ success: boolean; logs: unknown[] }>;
};

const pinned = readFileSync(new URL("../.bun-version", import.meta.url), "utf8").trim();
if (Bun.version !== pinned) {
  throw new Error(`Build requires pinned Bun ${pinned}; found ${Bun.version}`);
}
const target = process.argv[2] || `bun-${process.platform}-${process.arch}`;
if (!/^bun-(linux|darwin)-(x64|arm64)$/.test(target)) {
  throw new Error("Unsupported target");
}
const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?$/;
const rawRefVersion =
  process.env.AGENT_ENV_VERSION ||
  (process.env.GITHUB_REF_TYPE === "tag" && process.env.GITHUB_REF_NAME?.startsWith("v")
    ? process.env.GITHUB_REF_NAME.slice(1)
    : "");
const embeddedCatalog = loadCatalogFromDir(fileURLToPath(new URL("../catalog", import.meta.url)));
const buildVersion = rawRefVersion || embeddedCatalog.version;
if (!SEMVER_RE.test(buildVersion)) {
  throw new Error(`Invalid release version '${buildVersion}'; expected SemVer (e.g. 0.1.0 or 0.2.0-beta.1)`);
}
embeddedCatalog.version = buildVersion;
const buildRelease = process.env.GITHUB_SHA ? process.env.GITHUB_SHA.slice(0, 12) : "development";
const embedCatalogPlugin: BunBuildPlugin = {
  name: "embed-default-catalog",
  setup(build) {
    build.onLoad({ filter: /[\\/]default-catalog\.ts$/ }, () => ({
      contents: `export const builtInCatalog = ${JSON.stringify(embeddedCatalog)};\n`,
      loader: "js",
    }));
  },
};

mkdirSync("dist", { recursive: true });
const result = await Bun.build({
  entrypoints: ["src/agent-env/cli.ts"],
  plugins: [embedCatalogPlugin],
  compile: {
    target,
    outfile: "dist/agent-env-" + target.slice(4),
    autoloadDotenv: false,
    autoloadBunfig: false,
  },
  define: {
    "process.env.AGENT_ENV_VERSION": JSON.stringify(buildVersion),
    "process.env.AGENT_ENV_RELEASE": JSON.stringify(buildRelease),
  },
  minify: true,
});
if (!result.success) {
  for (const log of result.logs) console.error(log);
  process.exit(1);
}
