import { mkdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { loadCatalogFromDir } from "../src/agenthub/catalog-loader.ts";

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
const embeddedCatalog = loadCatalogFromDir(fileURLToPath(new URL("../catalog", import.meta.url)));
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
  entrypoints: ["src/agenthub/cli.ts"],
  plugins: [embedCatalogPlugin],
  compile: {
    target,
    outfile: "dist/agent-hub-" + target.slice(4),
    autoloadDotenv: false,
    autoloadBunfig: false,
  },
  define: {
    "process.env.AGENTHUB_RELEASE": JSON.stringify(process.env.GITHUB_SHA || "development"),
  },
  minify: true,
});
if (!result.success) {
  for (const log of result.logs) console.error(log);
  process.exit(1);
}
