# AgentHub

AgentHub is **Desired State Configuration (DSC) for your coding agents**—keeping **Claude Code**, **Codex**, and **Google Antigravity** skills, personas, and instructions in sync across your repositories. Instead of manually copying prompt files, specialist definitions, and `AGENTS.md`/`CLAUDE.md` boilerplate between projects, you declare stack profiles (like `rust-backend`, `svelte`, or `react-native`) at the repo root or per monorepo directory and let AgentHub reconcile the exact native files each agent expects.

Under the hood, AgentHub is a single standalone CLI with a built-in catalog of composable profiles, on-demand skills, and specialist personas—which you can enrich locally at any time without rebuilding. When you install or apply a profile, it saves your declaration in `.agents/hub.json`, locks the resolved content in `.agents/hub.lock.json`, and reconciles `.agents/`, `.claude/`, `.codex/`, and marked instruction blocks safely without overwriting your own files or running any background daemon.

## 1. Install

```sh
curl -fsSL https://raw.githubusercontent.com/agenticorghq/agent-hub/main/install.sh | sh
```

## 2. First-time machine setup (optional)

Run once per machine to configure machine-level skills (`architecture-rules`, `engineering-protocol`, `agent-browser`, etc.), plugins, and tools. On first run, it detects which harnesses you have installed (`claude`, `codex`, `antigravity`) and asks which ones to configure:

```sh
agent-hub machine apply
```

## 3. Set up or reapply a repository

```sh
cd /path/to/your-repo
agent-hub profile list                  # See available profiles
agent-hub profile install rust-backend  # Apply a stack profile
agent-hub apply                         # Reapply saved desired state anytime
agent-hub apply --check                 # Check for drift
agent-hub info                          # Inspect status & drift
```

For monorepos, pass `--path`:

```sh
agent-hub profile install svelte --path apps/web
agent-hub profile install rust-backend --path services/api
```

Then run `claude`, `codex`, or `agy` at the repo root as usual. To limit a repo to specific harnesses, pass `--harnesses claude` (or `claude,codex`, `all`) on `profile install` or `apply`.

## 4. Customize

Add a skill or plugin to one repo (add `--local` to keep it personal and git-ignored), or install them for your whole machine:

```sh
agent-hub skill install owner/repo --skill name --source-path skills/name
agent-hub plugin install supabase@supabase-agent-skills --source supabase/agent-skills
agent-hub machine skill install owner/repo --skill name --source-path skills/name
agent-hub machine plugin install supabase@supabase-agent-skills --source supabase/agent-skills
```

Create or enrich reusable profiles and personas without rebuilding:

```sh
agent-hub profile create    # Guided prompt for your coding agent
agent-hub persona create    # Guided prompt for a custom persona
agent-hub catalog create    # Guided prompt for a full bundle
```

## Docs

- [Full CLI reference, catalog overlay & development](docs/reference.md)
- [Architecture](docs/architecture.md)
- [Hardening & safety guarantees](docs/hardening.md)
- [Contributing](CONTRIBUTING.md) & [Security Policy](SECURITY.md)

## License

MIT — see [LICENSE](LICENSE).
