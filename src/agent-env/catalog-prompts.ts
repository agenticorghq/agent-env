import { id, type Catalog } from "./model.ts";

export function buildCreationPrompt(
  kind: "profile" | "specialist" | "catalog",
  mergedCatalog: Catalog,
  nameHint?: string,
): string {
  const safeHint = nameHint !== undefined ? id(nameHint) : undefined;
  const profiles = Object.keys(mergedCatalog.profiles).sort().join(", ");
  const specialists = Object.keys(mergedCatalog.specialists).sort().join(", ");
  const skills = Object.keys(mergedCatalog.skills).sort().join(", ");
  const plugins = Object.keys(mergedCatalog.plugins ?? {}).sort().join(", ");
  const header = [
    `# AgentEnv Guided Creation Prompt (${kind})`,
    "",
    "You are helping the user add or enrich their local AgentEnv catalog (~/.agent-env/catalog.json) without rebuilding AgentEnv.",
    "Do NOT hand-edit ~/.agent-env/catalog.json directly. Interview the user briefly, draft the JSON, get their confirmation, and pipe it into the AgentEnv CLI command below.",
    "",
    "## Live catalog inventory",
    `- Profiles: ${profiles}`,
    `- Specialists (personas): ${specialists}`,
    `- Skills: ${skills}`,
    ...(plugins ? [`- Plugins: ${plugins}`] : []),
    "",
  ];

  if (kind === "profile") {
    const target = safeHint || "<profile-name>";
    return [
      ...header,
      "## Questions to ask the user",
      "1. Profile name (lowercase kebab-case, e.g. `my-saas`), or an existing profile name to enrich (e.g. `rust-backend`).",
      "2. One-line description (optional when enriching an existing profile).",
      "3. Existing profiles to inherit via `extends` (e.g. `rust-backend`, `svelte`, `supabase`).",
      "4. Additional skills from the live list above (every skill required by an included specialist must be present directly or via `extends`).",
      "5. Specialists (personas) from the live list above.",
      "6. Optional catalog plugins from the live list above.",
      "",
      "## Apply via CLI (flags or stdin JSON)",
      "```sh",
      `agent-env profile create ${target} --stdin <<'EOF'`,
      "{",
      '  "description": "One-line summary (omit to keep existing when enriching)",',
      '  "extends": ["rust-backend"],',
      '  "skills": [],',
      '  "agents": [],',
      '  "plugins": []',
      "}",
      "EOF",
      "```",
      `Or directly with flags: \`agent-env profile create ${target} --description "..." --extends rust-backend --skills a,b --agents c --plugins p\``,
      "Add `--replace` (or `\"replaceFields\": [\"skills\"]` in JSON) to replace specific lists instead of merging additively.",
      "Note: If the profile needs a brand-new skill or specialist too, run `agent-env catalog create` instead to create them together in one atomic step.",
    ].join("\n");
  }

  if (kind === "specialist") {
    const target = safeHint || "<specialist-name>";
    return [
      ...header,
      "## Questions to ask the user",
      "1. Specialist / persona name (lowercase kebab-case, e.g. `billing-reviewer`), or an existing specialist name to enrich.",
      "2. One-line role description (when should the coordinator delegate to this persona?).",
      "3. Required skills from the live list above (or note if a new skill is needed first).",
      "4. Operating instructions (`body`): domain invariants, review checklist, boundaries, and verification expectations.",
      "",
      "## Apply via CLI (flags or stdin JSON)",
      "```sh",
      `agent-env persona create ${target} --stdin <<'EOF'`,
      "{",
      '  "description": "Owns domain reviews and verification for ...",',
      '  "skills": ["backend-engineering"],',
      '  "body": "Focused operating instructions for this persona."',
      "}",
      "EOF",
      "```",
      `Or directly with flags: \`agent-env persona create ${target} --description "..." --skills a,b --body "..."\` (alias: \`agent-env specialist create\`).`,
      "Add `--replace` to replace the skills list instead of merging additively (omit `--body` for an empty body).",
      "Note: To create a brand-new skill + specialist + profile in one atomic command, run `agent-env catalog create`.",
    ].join("\n");
  }

  return [
    ...header,
    "## Questions to ask the user",
    "1. What capability, persona (specialist), or stack profile do they want to add or enrich?",
    "2. If adding a custom skill: name, invocation policy (`auto`, `manual`, or `private`), and either inline `SKILL.md` instructions (with YAML frontmatter `name:`) or a pinned GitHub source (`repo`, 40-char `revision`, `path`).",
    "3. If adding or enriching a specialist (persona): name, role description, required `skills`, and focused `body` instructions.",
    "4. If adding or enriching a profile: name, description, `extends` (from live profiles), `skills`, and `agents`.",
    "",
    "## Apply via CLI (single atomic validated write)",
    "```sh",
    "agent-env catalog create --stdin <<'EOF'",
    "{",
    '  "schema": 1,',
    '  "skills": {',
    '    "my-skill": {',
    '      "policy": "auto",',
    '      "files": {',
    '        "SKILL.md": "---\\nname: my-skill\\ndescription: Short summary\\n---\\nInstructions here.\\n"',
    "      }",
    "    }",
    "  },",
    '  "specialists": {',
    '    "my-persona": {',
    '      "description": "Owns ...",',
    '      "skills": ["my-skill"],',
    '      "body": "Focused instructions."',
    "    }",
    "  },",
    '  "profiles": {',
    '    "my-profile": {',
    '      "description": "Custom stack profile",',
    '      "extends": ["rust-backend"],',
    '      "skills": ["my-skill"],',
    '      "agents": ["my-persona"]',
    "    }",
    "  }",
    "}",
    "EOF",
    "```",
    "Omit any top-level section (`skills`, `specialists`, `profiles`, `global`) you do not need. For existing profiles or specialists, lists are merged additively unless `\"replaceFields\"` or `\"replace\": true` is specified.",
  ].join("\n");
}
