import { fileURLToPath } from "node:url";
import { loadCatalogFromDir } from "./catalog-loader.ts";
import type { Catalog } from "./model.ts";

// In standalone builds, scripts/build-agent-env.ts replaces this module at compile time
// with the resolved catalog/agent-env.yml + catalog/skills/* object so no YAML parser or file read runs at startup.
export const builtInCatalog: Catalog = loadCatalogFromDir(fileURLToPath(new URL("../../catalog", import.meta.url)));
