use clap::{Args, Subcommand};

use crate::engine::project::{
    InstallProjectPluginArgs, install_project_plugin, remove_project_plugin,
};
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{
    ChangeArgs, load_repo_catalog, print_apply_output, require_git_root,
};
use crate::shell::context::ExecutionContext;

#[derive(Debug, Args)]
pub struct PluginArgs {
    #[command(subcommand)]
    pub command: PluginCmd,
}

#[derive(Debug, Subcommand)]
pub enum PluginCmd {
    /// Install a repository-scoped Claude plugin or Antigravity workspace package
    Install {
        /// Claude plugin@marketplace or Antigravity package name
        id: String,

        /// Source repository (GitHub owner/repo or a Git URL)
        #[arg(long, value_name = "owner/repo|url")]
        source: String,

        /// Target native agent (claude or antigravity; default: claude)
        #[arg(long, default_value = "claude", value_name = "claude|antigravity")]
        agent: String,

        /// Plugin directory inside repository (Antigravity only)
        #[arg(long, value_name = "dir")]
        source_path: Option<String>,

        /// Pinned Git commit SHA (defaults to resolving HEAD once)
        #[arg(long, value_name = "sha")]
        revision: Option<String>,

        /// Install into ignored personal local scope
        #[arg(long)]
        local: bool,

        #[command(flatten)]
        change: ChangeArgs,
    },

    /// Remove a declared repository plugin
    Remove {
        /// Declared plugin identifier
        id: String,

        /// Target native agent (claude or antigravity; default: claude)
        #[arg(long, default_value = "claude", value_name = "claude|antigravity")]
        agent: String,

        /// Remove from ignored personal local scope
        #[arg(long)]
        local: bool,

        #[command(flatten)]
        change: ChangeArgs,
    },
}

pub fn run(ctx: &mut ExecutionContext, args: &PluginArgs) -> Result<(), CliError> {
    match &args.command {
        PluginCmd::Install {
            id,
            source,
            agent,
            source_path,
            revision,
            local,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let out = install_project_plugin(
                &root,
                &catalog,
                InstallProjectPluginArgs {
                    id,
                    source,
                    agent,
                    source_path: source_path.as_deref(),
                    revision: revision.as_deref(),
                    local: *local,
                    no_hooks: flags,
                },
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
        PluginCmd::Remove {
            id,
            agent,
            local,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let out = remove_project_plugin(
                &root,
                &catalog,
                id,
                agent,
                *local,
                flags,
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
    }
}
