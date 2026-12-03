import { available } from "./exec.ts";
import { listNativePlugins, type LivePluginEntry } from "./claude-plugins.ts";

export { payloadHash, treeFiles, receiptKey, type PluginScope, type PluginSource } from "./plugin-tree.ts";
export {
  applyGlobalPlugins,
  applyPlugins,
  globalPluginPending,
  pluginPending,
  preflightGlobalPlugins,
  preflightPlugins,
  verifyGlobalPluginSources,
  verifyPluginSources,
  type LivePluginEntry,
  type NativePluginReceipt,
  type PrefetchedPluginSources,
} from "./claude-plugins.ts";
export {
  assertGlobalWorkspacePayloads,
  assertWorkspacePayloads,
  globalWorkspacePending,
  pruneGlobalWorkspaceValidations,
  pruneWorkspaceValidations,
  validateGlobalWorkspacePlugins,
  validateWorkspacePlugins,
  workspacePending,
  type ValidationEntry,
} from "./workspace-plugins.ts";

const LIVE_INVENTORY_TIMEOUT_MS = 15_000;

export function livePlugins(root: string): LivePluginEntry[] {
  const result: LivePluginEntry[] = [];
  for (const agent of ["claude", "codex", "agy"]) {
    if (!available(agent)) {
      result.push({ agent, status: "CLI unavailable" });
      continue;
    }
    try {
      for (const r of listNativePlugins(root, agent, LIVE_INVENTORY_TIMEOUT_MS)) {
        result.push({
          agent,
          id: r.id ?? r.pluginId ?? r.name,
          scope: r.scope ?? "unknown",
          projectPath: r.projectPath,
          enabled: r.enabled ?? null,
          version: r.version ?? null,
          errors: r.errors ?? [],
        });
      }
    } catch {
      result.push({ agent, status: "inventory unverified" });
    }
  }
  return result;
}
