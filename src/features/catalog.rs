use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::engine::catalog::{
    CatalogRemoveKind, apply_catalog_patch, build_creation_prompt, read_catalog_overlay,
    remove_catalog_entry,
};
use crate::engine::global::global_root;
use crate::engine::model::{built_in_catalog, validate_id};
use crate::error::CliError;
use crate::features::{load_active_catalog, read_stdin_json, refresh_completion_caches};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::format_json_pretty;

#[derive(Debug, Args)]
pub struct CatalogArgs {
    #[command(subcommand)]
    pub command: CatalogCmd,
}

#[derive(Debug, Subcommand)]
pub enum CatalogCmd {
    /// Apply a multi-item catalog overlay via --stdin, or print an agent-ready prompt without flags
    Create {
        /// Print an agent-ready interview prompt with live catalog context
        #[arg(long, conflicts_with = "stdin")]
        prompt: bool,

        /// Read a schema-1 catalog overlay JSON patch from stdin
        #[arg(long, conflicts_with = "prompt")]
        stdin: bool,
    },

    /// Show the current ~/.agent-env/catalog.json overlay
    Show,

    /// Remove a custom entry from ~/.agent-env/catalog.json
    Remove {
        /// Entry type: profile, specialist, persona, skill, plugin, machine-skill, machine-plugin, or machine-tool
        kind: String,

        /// Custom entry identifier to remove
        name: String,

        /// Skip cross-entry referential checks when repairing multiple broken overlay entries
        #[arg(long)]
        force: bool,
    },
}

pub fn run(ctx: &mut ExecutionContext, args: &CatalogArgs) -> Result<(), CliError> {
    match &args.command {
        CatalogCmd::Create { prompt, stdin } => {
            if *prompt || !*stdin {
                let catalog = load_active_catalog()?;
                let text = build_creation_prompt("catalog", &catalog, None)?;
                ctx.println_out(&text)?;
                return Ok(());
            }
            let payload = read_stdin_json(ctx)?;
            let root = global_root()?;
            let base = built_in_catalog();
            let res = apply_catalog_patch(&root, &base, &Value::Object(payload))?;
            refresh_completion_caches(&res.catalog);
            if !ctx.quiet {
                ctx.println_out(
                    "Updated ~/.agent-env/catalog.json. Run agent-env profile list to verify.",
                )?;
            }
            Ok(())
        }
        CatalogCmd::Show => {
            let overlay = read_catalog_overlay(&global_root()?)?;
            if ctx.json {
                let val = overlay.unwrap_or_else(|| json!({}));
                ctx.write_json(&val)?;
                return Ok(());
            }
            let Some(ov) = overlay else {
                if !ctx.quiet {
                    ctx.println_out(
                        "No local catalog overlay configured (~/.agent-env/catalog.json). Run `agent-env catalog create` to get started.",
                    )?;
                }
                return Ok(());
            };
            let pretty = format_json_pretty(&ov)?;
            ctx.println_out(pretty.trim_end())?;
            Ok(())
        }
        CatalogCmd::Remove { kind, name, force } => {
            let parsed_kind = match kind.as_str() {
                "profile" => CatalogRemoveKind::Profile,
                "specialist" | "persona" => CatalogRemoveKind::Specialist,
                "skill" => CatalogRemoveKind::Skill,
                "plugin" => CatalogRemoveKind::Plugin,
                "machine-skill" | "global-skill" => CatalogRemoveKind::GlobalSkill,
                "machine-plugin" | "global-plugin" => CatalogRemoveKind::GlobalPlugin,
                "machine-tool" | "global-tool" => CatalogRemoveKind::GlobalTool,
                _ => {
                    return Err(ShellError::usage(
                        "Kind must be one of: profile, specialist, persona, skill, plugin, machine-skill, machine-plugin, machine-tool",
                    )
                    .into());
                }
            };
            let label = match parsed_kind {
                CatalogRemoveKind::Profile => "profile",
                CatalogRemoveKind::Specialist => "specialist",
                CatalogRemoveKind::Skill => "skill",
                CatalogRemoveKind::Plugin => "plugin",
                CatalogRemoveKind::GlobalSkill => "global-skill",
                CatalogRemoveKind::GlobalPlugin => "global-plugin",
                CatalogRemoveKind::GlobalTool => "global-tool",
            };
            let valid_name = validate_id(name)?;
            let root = global_root()?;
            let base = built_in_catalog();
            let res = remove_catalog_entry(&root, &base, parsed_kind, &valid_name, *force)?;
            refresh_completion_caches(&res.catalog);
            if !ctx.quiet {
                ctx.println_out(&format!(
                    "Removed custom {label} '{valid_name}' from ~/.agent-env/catalog.json."
                ))?;
            }
            Ok(())
        }
    }
}
