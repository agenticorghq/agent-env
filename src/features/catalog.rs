use std::path::Path;

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::engine::catalog::{
    CatalogRemoveKind, apply_catalog_patch, build_creation_prompt, read_catalog_overlay,
    remove_catalog_entry,
};
use crate::engine::global::global_root;
use crate::engine::model::{GitSource, built_in_catalog, validate_id};
use crate::engine::project::read_project;
use crate::engine::shared_catalog::{
    CatalogChange, describe, newest_pin, not_pinned, pin_catalog, resolve_catalog_request,
    unpin_catalog,
};
use crate::engine::skills::SkillRequest;
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{
    self, load_active_catalog, load_listing_catalog, load_saved_repo_catalog, print_apply_output,
    read_stdin_json, refresh_completion_caches, require_git_root,
};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::format_json_pretty;

const USE_EXAMPLES: &str = "Examples:
  agent-env catalog use acme/agent-catalog
  agent-env catalog use acme/platform --source-path tools/agents --ref stable
  agent-env catalog use git@gitlab.example.com:acme/agent-catalog.git";

#[derive(Debug, Args)]
pub struct PinVersionArgs {
    /// Branch or tag to follow on `catalog update` (default: the default branch)
    #[arg(long = "ref", value_name = "branch|tag")]
    pub git_ref: Option<String>,

    /// Exact commit SHA; without --ref, updates stay on this commit
    #[arg(long, value_name = "sha")]
    pub revision: Option<String>,
}

#[derive(Debug, Args)]
pub struct PinChangeArgs {
    /// Preview the changes without changing any file
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub files: features::ChangeArgs,
}

impl PinChangeArgs {
    fn change(&self, root: &Path) -> Result<CatalogChange, ShellError> {
        Ok(CatalogChange {
            dry_run: self.dry_run,
            flags: self.files.flags(root)?,
        })
    }
}

fn pin(
    ctx: &mut ExecutionContext,
    root: &Path,
    source: GitSource,
    change: &PinChangeArgs,
    sources: &mut Sources,
) -> Result<(), CliError> {
    let overlay = read_catalog_overlay(&global_root()?)?;
    let base = built_in_catalog();
    let label = describe(&source);
    let out = pin_catalog(root, &base, overlay.as_ref(), source, &change.change(root)?, sources)?;
    print_apply_output(ctx, &out)?;
    if !change.dry_run && !ctx.quiet {
        ctx.println_out(&format!(
            "This repository uses the shared catalog {label}. Commit .agents/ so teammates get it."
        ))?;
    }
    Ok(())
}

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
    Show {
        /// Show the shared catalog that this repository uses instead
        #[arg(long)]
        shared: bool,
    },

    /// Use a team catalog in this repository, pinned to a commit
    #[command(after_help = USE_EXAMPLES)]
    Use {
        /// GitHub owner/repo, Git URL, or the web page of the folder that has catalog.json
        #[arg(value_name = "owner/repo|url")]
        source: String,

        /// Folder of catalog.json inside the repository (default: the root)
        #[arg(long, value_name = "dir")]
        source_path: Option<String>,

        #[command(flatten)]
        version: PinVersionArgs,

        #[command(flatten)]
        change: PinChangeArgs,
    },

    /// Move this repository to the newest version of its shared catalog
    Update {
        #[command(flatten)]
        version: PinVersionArgs,

        #[command(flatten)]
        change: PinChangeArgs,
    },

    /// Stop using a shared catalog; installed profiles stay as they are
    Unuse {
        #[command(flatten)]
        change: PinChangeArgs,
    },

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
        CatalogCmd::Show { shared: true } => {
            let catalog = load_listing_catalog()?;
            let saved = &catalog.shared.as_ref().ok_or_else(not_pinned)?.saved;
            if ctx.json {
                ctx.write_json(saved)?;
            } else {
                ctx.println_out(format_json_pretty(saved)?.trim_end())?;
            }
            Ok(())
        }
        CatalogCmd::Use {
            source,
            source_path,
            version,
            change,
        } => {
            let root = require_git_root()?;
            let mut sources = Sources::default();
            let request = SkillRequest {
                source,
                source_path: source_path.as_deref(),
                git_ref: version.git_ref.as_deref(),
                revision: version.revision.as_deref(),
                skill: None,
            };
            let source = resolve_catalog_request(&request, &sources)?;
            pin(ctx, &root, source, change, &mut sources)
        }
        CatalogCmd::Update { version, change } => {
            let root = require_git_root()?;
            let mut sources = Sources::default();
            let current = read_project(&root)?.shared.catalog.ok_or_else(not_pinned)?;
            let next = newest_pin(
                &current,
                version.git_ref.as_deref(),
                version.revision.as_deref(),
                &sources,
            )?;
            if next == current && !ctx.quiet {
                ctx.note("The shared catalog is already at the newest version it follows.");
            }
            pin(ctx, &root, next, change, &mut sources)
        }
        CatalogCmd::Unuse { change } => {
            let root = require_git_root()?;
            let catalog = load_saved_repo_catalog(&root)?;
            let out =
                unpin_catalog(&root, &catalog, &change.change(&root)?, &mut Sources::default())?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
        CatalogCmd::Show { shared: false } => {
            let overlay = read_catalog_overlay(&global_root()?)?;
            if ctx.json {
                let val = overlay.unwrap_or_else(|| json!({ "schema": 1 }));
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
