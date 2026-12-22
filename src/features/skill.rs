use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::json;

use crate::engine::model::{unknown_name, validate_id};
use crate::engine::project::{
    InstallExternalSkillArgs, install_external_skill, remove_external_skill,
};
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{
    ChangeArgs, complete_skills, load_active_catalog, print_apply_output,
    refresh_completion_caches, require_git_root,
};
use crate::shell::context::ExecutionContext;
use crate::shell::output::{ToTableRow, render_list};

#[derive(Debug, Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub command: SkillCmd,
}

#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// List available skills in the active catalog
    List,

    /// Show details for a single skill in the active catalog
    Show {
        /// Skill identifier
        #[arg(add = ArgValueCandidates::new(complete_skills))]
        name: String,
    },

    /// Install an external Git-pinned skill into the repository
    Install {
        /// Source GitHub repository (owner/repo)
        #[arg(value_name = "owner/repo")]
        repo: String,

        /// Skill identifier
        #[arg(long)]
        skill: String,

        /// Relative path to the skill directory inside the repository
        #[arg(long, value_name = "dir")]
        source_path: String,

        /// Pinned Git commit SHA (defaults to resolving HEAD once)
        #[arg(long, value_name = "sha")]
        revision: Option<String>,

        /// Target component directory inside the repository (default: .)
        #[arg(long, default_value = ".")]
        path: String,

        /// Install with manual invocation policy instead of auto
        #[arg(long)]
        manual: bool,

        /// Install into ignored personal local scope
        #[arg(long)]
        local: bool,

        #[command(flatten)]
        change: ChangeArgs,
    },

    /// Remove a declared external skill from the repository
    Remove {
        /// Declared external skill identifier
        #[arg(add = ArgValueCandidates::new(complete_skills))]
        name: String,

        /// Target component directory inside the repository (default: .)
        #[arg(long, default_value = ".")]
        path: String,

        /// Remove from ignored personal local scope
        #[arg(long)]
        local: bool,

        #[command(flatten)]
        change: ChangeArgs,
    },
}

#[derive(Serialize)]
struct SkillListEntry {
    name: String,
    policy: String,
    origin: String,
    source: String,
}

impl ToTableRow for SkillListEntry {
    fn headers() -> &'static [&'static str] {
        &["SKILL", "POLICY", "ORIGIN", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        vec![
            self.name.clone(),
            self.policy.clone(),
            self.origin.clone(),
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

pub fn run(ctx: &mut ExecutionContext, args: &SkillArgs) -> Result<(), CliError> {
    match &args.command {
        SkillCmd::List => {
            let catalog = load_active_catalog()?;
            refresh_completion_caches(&catalog);
            let entries: Vec<SkillListEntry> = catalog
                .skills
                .iter()
                .map(|(name, spec)| {
                    let source = if catalog.overlay.custom_skills.contains(name) {
                        "custom"
                    } else if catalog.overlay.overridden_skills.contains(name) {
                        "overridden"
                    } else {
                        "built-in"
                    };
                    SkillListEntry {
                        name: name.clone(),
                        policy: spec.policy.clone(),
                        origin: spec
                            .git
                            .as_ref()
                            .map(|g| g.repo.clone())
                            .unwrap_or_else(|| "inline".to_string()),
                        source: source.to_string(),
                    }
                })
                .collect();
            if ctx.json {
                ctx.write_json(&entries)?;
                return Ok(());
            }
            render_list(ctx, &entries)?;
            Ok(())
        }
        SkillCmd::Show { name } => {
            let id_name = validate_id(name)?;
            let catalog = load_active_catalog()?;
            let spec = catalog
                .skills
                .get(&id_name)
                .ok_or_else(|| {
                    unknown_name("skill", &id_name, catalog.skills.keys(), "agent-env skill list")
                })?;
            let source_label = if catalog.overlay.custom_skills.contains(&id_name) {
                "custom"
            } else if catalog.overlay.overridden_skills.contains(&id_name) {
                "overridden"
            } else {
                "built-in"
            };
            let data = if let Some(ref g) = spec.git {
                json!({
                    "name": id_name,
                    "source": source_label,
                    "policy": spec.policy,
                    "git": g,
                })
            } else {
                let files: Vec<&String> = spec
                    .files
                    .as_ref()
                    .map(|f| f.keys().collect())
                    .unwrap_or_default();
                json!({
                    "name": id_name,
                    "source": source_label,
                    "policy": spec.policy,
                    "files": files,
                })
            };
            if ctx.json {
                ctx.write_json(&data)?;
                return Ok(());
            }
            if ctx.quiet {
                ctx.println_out(&id_name)?;
                return Ok(());
            }
            ctx.println_out(&format!("{id_name} ({source_label}) [{}]", spec.policy))?;
            if let Some(ref g) = spec.git {
                ctx.println_out(&format!("Source: {} @ {} ({})", g.repo, g.revision, g.path))?;
            } else {
                let files: Vec<String> = spec
                    .files
                    .as_ref()
                    .map(|f| f.keys().cloned().collect())
                    .unwrap_or_default();
                ctx.println_out(&format!(
                    "Inline files: {}",
                    if files.is_empty() {
                        "none".to_string()
                    } else {
                        files.join(", ")
                    }
                ))?;
            }
            Ok(())
        }
        SkillCmd::Install {
            repo,
            skill,
            source_path,
            revision,
            path,
            manual,
            local,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let catalog = load_active_catalog()?;
            let mut sources = Sources::default();
            let out = install_external_skill(
                &root,
                &catalog,
                InstallExternalSkillArgs {
                    repo,
                    skill,
                    source_path,
                    revision: revision.as_deref(),
                    path,
                    manual: *manual,
                    local: *local,
                    no_hooks: flags,
                },
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
        SkillCmd::Remove {
            name,
            path,
            local,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let catalog = load_active_catalog()?;
            let mut sources = Sources::default();
            let out = remove_external_skill(
                &root,
                &catalog,
                name,
                path,
                *local,
                flags,
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
    }
}
