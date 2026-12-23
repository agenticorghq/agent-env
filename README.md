# AgentEnv

AgentEnv gives your coding agents the same setup in every repository. It installs and updates skills, personas (subagents), MCP servers, and `AGENTS.md`/`CLAUDE.md` instructions for **Claude Code**, **Codex**, **Google Antigravity**, **Cursor**, and **GitHub Copilot**.

Each agent reads its own files in its own format, so people copy these between projects and the copies drift apart. With AgentEnv you name a stack profile (like `rust-backend`, `svelte`, or `react-native`) for a repository or for each part of a monorepo, and it writes the files each agent expects.

- **For you:** one command per repository and one per machine. Files you wrote are never overwritten.
- **For a team:** commit the setup, and everyone who clones the repository gets the same one. A [CI check](#5-check-it-in-ci) catches drift.
- **For an organization:** use the same standards across repositories with different stacks.

Under the hood, AgentEnv is a single standalone CLI with a built-in catalog of composable profiles, on-demand skills, and specialist personas—which you can enrich locally at any time without rebuilding. When you install or apply a profile, it saves your declaration in `.agents/env.json`, locks the resolved content in `.agents/env.lock.json`, and reconciles `.agents/`, `.claude/`, `.codex/`, and marked instruction blocks safely without overwriting your own files or running any background daemon.

## 1. Install

```sh
curl -fsSL https://raw.githubusercontent.com/agenticorghq/agent-env/main/install.sh | sh
```

Or with Homebrew, on macOS or Linux:

```sh
brew tap agenticorghq/agent-env https://github.com/agenticorghq/agent-env
brew install agenticorghq/agent-env/agent-env
```

On Windows, in PowerShell (see [what differs on Windows](docs/reference.md#windows)):

```powershell
irm https://raw.githubusercontent.com/agenticorghq/agent-env/main/install.ps1 | iex
```

Update a script install with `agent-env machine apply`, a Homebrew install with `brew upgrade agent-env`, and a Windows install by running the installer again.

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

## 5. Check it in CI

Fail a pull request when the committed agent files no longer match the lock:

```yaml
# .github/workflows/agent-env.yml
name: AgentEnv
on: pull_request
permissions:
  contents: read
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: agenticorghq/agent-env@main
```

This runs the latest release. See the [reference](docs/reference.md#ci-check) to pin a version.

## Docs

- [Full CLI reference, catalog overlay & development](docs/reference.md)
- [Releasing, versioning & Apple code signing](docs/releasing.md)
- [Benchmarks & binary footprint](docs/benchmarks.md)
- [Architecture](docs/architecture.md)
- [Hardening & safety guarantees](docs/hardening.md)
- [Contributing](CONTRIBUTING.md) & [Security Policy](SECURITY.md)

## License

MIT — see [LICENSE](LICENSE).
