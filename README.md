# AgentEnv

AgentEnv is **Desired State Configuration (DSC) for your coding agents**—keeping **Claude Code**, **Codex**, **Google Antigravity**, **Cursor**, and **GitHub Copilot** skills, personas, MCP servers, and instructions in sync across your repositories. Instead of manually copying prompt files, specialist definitions, and `AGENTS.md`/`CLAUDE.md` boilerplate between projects, you declare stack profiles (like `rust-backend`, `svelte`, or `react-native`) at the repo root or per monorepo directory and let AgentEnv reconcile the exact native files each agent expects.

Under the hood, AgentEnv is a single standalone CLI with a built-in catalog of composable profiles, on-demand skills, and specialist personas—which you can enrich locally at any time without rebuilding. When you install or apply a profile, it saves your declaration in `.agents/env.json`, locks the resolved content in `.agents/env.lock.json`, and reconciles `.agents/`, `.claude/`, `.codex/`, and marked instruction blocks safely without overwriting your own files or running any background daemon.

## 1. Install

```sh
curl -fsSL https://raw.githubusercontent.com/agenticorghq/agent-env/main/install.sh | sh
```

## 2. First-time machine setup (optional)

Run once per machine to configure machine-level skills (`architecture-rules`, `engineering-protocol`, `agent-browser`, etc.), plugins, and tools. On first run, it detects which harnesses you have installed (`claude`, `codex`, `antigravity`, `cursor`, `copilot`) and asks which ones to configure:

```sh
agent-env machine apply
```

## 3. Set up or reapply a repository

```sh
cd /path/to/your-repo
agent-env profile list                  # See available profiles
agent-env profile install rust-backend  # Apply a stack profile
agent-env apply                         # Reapply saved desired state anytime
agent-env apply --check                 # Check for drift
agent-env info                          # Inspect status & drift
```

For monorepos, pass `--path`:

```sh
agent-env profile install svelte --path apps/web
agent-env profile install rust-backend --path services/api
```

Each skill is stored once, at the repo root, however many components use it.

Then run `claude`, `codex`, or `agy` in the repo root or in a component. A repo configures those three by default. To choose others, pass `--harnesses claude,cursor` (or `copilot`, `all`) on `profile install` or `apply`.

## 4. Customize

Add a skill or plugin to one repo (add `--local` to keep it personal and git-ignored), or install them for your whole machine:

```sh
agent-env skill install svelte-5                    # From the built-in catalog
agent-env skill install owner/repo --skill name     # From GitHub, or any Git URL, private ones too
agent-env skill outdated                            # Then `skill update` to move to newer versions
agent-env plugin install supabase@supabase-agent-skills --source supabase/agent-skills
agent-env machine skill install owner/repo --skill name
agent-env machine plugin install supabase@supabase-agent-skills --source supabase/agent-skills
```

Add an MCP server once for every selected agent, without committing secrets:

```sh
agent-env mcp add playwright -- npx -y @playwright/mcp@latest
agent-env mcp add github --url https://api.githubcopilot.com/mcp/ --bearer-env GITHUB_TOKEN
```

Create or enrich reusable profiles and personas without rebuilding:

```sh
agent-env profile create    # Guided prompt for your coding agent
agent-env persona create    # Guided prompt for a custom persona
agent-env catalog create    # Guided prompt for a full bundle
```

Share your profiles with a team by pinning a catalog in the repo. Everyone who clones it can then install and update them, with no setup of their own:

```sh
agent-env catalog use acme/agent-catalog    # A Git repository with a catalog.json
agent-env catalog update                    # Later: move to its newest version
```

[How to create a shared catalog](docs/reference.md#shared-team-catalogs)

## Docs

- [Full CLI reference, catalog overlay & development](docs/reference.md)
- [Releasing, versioning & Apple code signing](docs/releasing.md)
- [Benchmarks & binary footprint](docs/benchmarks.md)
- [Architecture](docs/architecture.md)
- [Hardening & safety guarantees](docs/hardening.md)
- [Contributing](CONTRIBUTING.md) & [Security Policy](SECURITY.md)

## License

MIT — see [LICENSE](LICENSE).
