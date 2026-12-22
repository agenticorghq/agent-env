use clap::{Parser, Subcommand};

use crate::features::{catalog, completion, machine, mcp, persona, plugin, profile, repo, skill};

#[derive(Debug, Parser)]
#[command(
    name = "agent-env",
    about = "Set up coding agents the same way in every repository, for you, your team or your organization (repository scope by default; machine scope explicit)",
    disable_version_flag = true,
    propagate_version = false,
    arg_required_else_help = false
)]
pub struct Cli {
    /// Show AgentEnv version and release metadata
    #[arg(short = 'v', long = "version")]
    pub version: bool,

    /// Output machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,

    /// Suppress decorative output (emit IDs only for lists)
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Disable interactive prompts
    #[arg(long, global = true)]
    pub no_input: bool,

    /// Disable ANSI colors
    #[arg(long, global = true)]
    pub no_color: bool,

    #[command(flatten)]
    pub color: colorchoice_clap::Color,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show AgentEnv version and release metadata
    Version,

    /// Reconcile the current Git repository/worktree using its saved recipe
    Apply(repo::ApplyArgs),

    /// Compare managed files that you changed with AgentEnv's version
    Diff(repo::DiffArgs),

    /// Refresh saved repository recipes from the active catalog
    Update(repo::UpdateArgs),

    /// Show repository profiles, ownership, validation status, and optional native inventory
    Info(repo::InfoArgs),

    /// Recover an interrupted repository file transaction
    Recover,

    /// List, inspect, create, install, or remove repository profiles
    Profile(profile::ProfileArgs),

    /// List, inspect, create, or enrich local specialists (personas) in ~/.agent-env/catalog.json
    #[command(alias = "persona")]
    Specialist(persona::PersonaArgs),

    /// List, install, or remove repository skills
    Skill(skill::SkillArgs),

    /// Install or remove repository-scoped native plugins
    Plugin(plugin::PluginArgs),

    /// Add, list, or remove project MCP servers for every selected agent
    Mcp(mcp::McpArgs),

    /// Inspect, create, or remove local ~/.agent-env/catalog.json overlay entries
    Catalog(catalog::CatalogArgs),

    /// Manage machine-level skills, plugins, tools, and agent-env updates
    #[command(alias = "global")]
    Machine(machine::MachineArgs),

    /// Print dynamic shell completion activation snippet
    Completion(completion::CompletionArgs),

    /// Print the supported installer bootstrap protocol marker
    #[command(hide = true, name = "bootstrap-protocol")]
    BootstrapProtocol,

    /// Activate the current executable using its verified SHA-256 checksum
    #[command(hide = true, name = "self-install")]
    SelfInstall(completion::SelfInstallArgs),
}
