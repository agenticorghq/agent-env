use std::collections::BTreeMap;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::json;

use crate::engine::model::{Catalog, Skill, unknown_name, validate_id};
use crate::engine::project::remove_external_skill;
use crate::engine::skills::{
    InstallSkillArgs, Retarget, SkillFilter, SkillRequest, SkillStatus, UpdateState, install_skill,
    list_source_skills, outdated_skills, update_skills,
};
use crate::engine::sources::{DiscoveredSkill, Sources};
use crate::error::CliError;
use crate::features::{
    ChangeArgs, complete_skills, custom_label, load_listing_catalog, load_repo_catalog,
    print_apply_output, refresh_completion_caches, require_git_root,
};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::output::{ToTableRow, render_list};

const INSTALL_EXAMPLES: &str = "Examples:
  agent-env skill install svelte-5
  agent-env skill install owner/repo --list
  agent-env skill install owner/repo --skill example
  agent-env skill install https://github.com/owner/repo/tree/main/skills/example
  agent-env skill install git@gitlab.example.com:team/skills.git --skill example --ref v2";

/// Which skill and version to take from a repository.
#[derive(Debug, Args)]
pub struct SourceSelectArgs {
    /// Skill name inside the repository (needed only when it has several)
    #[arg(long)]
    pub skill: Option<String>,

    /// Folder of the skill inside the repository (default: found by name)
    #[arg(long, value_name = "dir")]
    pub source_path: Option<String>,

    /// Branch or tag to install from and to follow on update (default: the default branch)
    #[arg(long = "ref", value_name = "branch|tag")]
    pub git_ref: Option<String>,

    /// Exact commit SHA; without --ref, updates leave the skill on this commit
    #[arg(long, value_name = "sha")]
    pub revision: Option<String>,
}

impl SourceSelectArgs {
    pub fn request<'a>(&'a self, source: &'a str) -> SkillRequest<'a> {
        SkillRequest {
            source,
            skill: self.skill.as_deref(),
            source_path: self.source_path.as_deref(),
            revision: self.revision.as_deref(),
            git_ref: self.git_ref.as_deref(),
        }
    }
}

#[derive(Debug, Args)]
pub struct RetargetArgs {
    /// Switch one skill to this branch or tag and follow it from now on
    #[arg(long = "ref", value_name = "branch|tag")]
    pub git_ref: Option<String>,

    /// Switch one skill to this exact commit SHA
    #[arg(long, value_name = "sha")]
    pub revision: Option<String>,
}

impl RetargetArgs {
    pub fn retarget(&self) -> Retarget<'_> {
        Retarget {
            git_ref: self.git_ref.as_deref(),
            revision: self.revision.as_deref(),
        }
    }
}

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

    /// Install a skill by catalog name, or from a Git repository
    #[command(after_help = INSTALL_EXAMPLES)]
    Install {
        /// Catalog skill name, GitHub owner/repo, Git URL, or the web page of a skill folder
        #[arg(value_name = "name|owner/repo|url", add = ArgValueCandidates::new(complete_skills))]
        source: String,

        #[command(flatten)]
        select: SourceSelectArgs,

        /// List the skills the repository offers without installing anything
        #[arg(long)]
        list: bool,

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

    /// Move declared skills to their newest version
    Update {
        /// Declared skills to update (default: all of them)
        names: Vec<String>,

        #[command(flatten)]
        retarget: RetargetArgs,

        /// Only skills declared for this component directory
        #[arg(long)]
        path: Option<String>,

        /// Only skills in the ignored personal local scope
        #[arg(long)]
        local: bool,

        /// Preview the updates without changing any file
        #[arg(long)]
        dry_run: bool,

        #[command(flatten)]
        change: ChangeArgs,
    },

    /// Show which declared skills have a newer version
    Outdated {
        /// Declared skills to check (default: all of them)
        names: Vec<String>,

        /// Only skills declared for this component directory
        #[arg(long)]
        path: Option<String>,

        /// Only skills in the ignored personal local scope
        #[arg(long)]
        local: bool,

        /// Exit 1 when an update is available
        #[arg(long)]
        check: bool,
    },

    /// Remove a declared skill from the repository
    Remove {
        /// Declared skill identifier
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

impl ToTableRow for DiscoveredSkill {
    fn headers() -> &'static [&'static str] {
        &["SKILL", "FOLDER", "DESCRIPTION"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        vec![
            self.name.clone(),
            self.path.clone(),
            self.description.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

fn short(version: &str) -> String {
    version.chars().take(8).collect()
}

impl ToTableRow for SkillStatus {
    fn headers() -> &'static [&'static str] {
        &["SKILL", "SCOPE", "PATH", "CURRENT", "LATEST", "STATUS", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        vec![
            self.name.clone(),
            self.scope.clone(),
            self.path.clone(),
            short(&self.current),
            self.latest.as_deref().map(short).unwrap_or_else(|| "-".to_string()),
            self.status.as_str().to_string(),
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

pub fn print_source_skills(
    ctx: &mut ExecutionContext,
    request: &SkillRequest<'_>,
) -> Result<(), CliError> {
    let found = list_source_skills(request, &mut Sources::default())?;
    if ctx.json {
        ctx.write_json(&found)?;
        return Ok(());
    }
    if found.is_empty() {
        ctx.note("No skills found.");
    }
    render_list(ctx, &found)?;
    Ok(())
}

fn print_notes(ctx: &ExecutionContext, rows: &[SkillStatus]) {
    for note in rows.iter().filter_map(|r| r.note.as_deref()) {
        ctx.note(note);
    }
}

/// Fail after the results are printed when some sources could not be checked.
pub fn unchecked_error(rows: &[SkillStatus]) -> Result<(), CliError> {
    let failed: Vec<String> = rows
        .iter()
        .filter_map(|r| r.error.as_ref().map(|e| format!("{}: {e}", r.name)))
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    Err(ShellError::runtime(format!(
        "Could not check {} skill(s): {}",
        failed.len(),
        failed.join("; ")
    ))
    .into())
}

pub fn print_outdated(
    ctx: &mut ExecutionContext,
    rows: &[SkillStatus],
    check: bool,
) -> Result<(), CliError> {
    let stale = rows
        .iter()
        .filter(|r| r.status == UpdateState::Outdated)
        .count();
    if ctx.json {
        ctx.write_json(&rows)?;
    } else {
        let shown: Vec<SkillStatus> = rows
            .iter()
            .filter(|r| matches!(r.status, UpdateState::Outdated | UpdateState::Error))
            .cloned()
            .collect();
        render_list(ctx, &shown)?;
        print_notes(ctx, rows);
        if rows.is_empty() {
            ctx.note("No skills are declared here.");
        } else if shown.is_empty() {
            ctx.note("No updates available.");
        }
    }
    unchecked_error(rows)?;
    if check && stale > 0 {
        return Err(CliError::Drift);
    }
    Ok(())
}

/// One line per skill that moves, e.g. `example: 1a2b3c4d -> 5e6f7a8b`.
pub fn print_moves(ctx: &mut ExecutionContext, rows: &[SkillStatus]) -> Result<(), ShellError> {
    if ctx.quiet || ctx.json {
        return Ok(());
    }
    for r in rows.iter().filter(|r| r.status == UpdateState::Outdated) {
        let place = if r.scope == "machine" {
            String::new()
        } else {
            format!(" ({}, {})", r.path, r.scope)
        };
        let latest = r.latest.as_deref().unwrap_or_default();
        ctx.println_out(&format!(
            "{}{place}: {} -> {}",
            r.name,
            short(&r.current),
            short(latest)
        ))?;
    }
    Ok(())
}

/// Catalog skills, plus those that only `--local` can install in a repository with a shared catalog.
fn installable_skills(catalog: &Catalog) -> BTreeMap<&String, &Skill> {
    let mut all: BTreeMap<_, _> = catalog.for_scope(true).skills.iter().collect();
    all.extend(&catalog.skills);
    all
}

fn skill_source(catalog: &Catalog, name: &str) -> &'static str {
    if !catalog.skills.contains_key(name) {
        "personal (--local)"
    } else if catalog.overlay.custom_skills.contains(name) {
        custom_label(catalog)
    } else if catalog.overlay.overridden_skills.contains(name) {
        "overridden"
    } else {
        "built-in"
    }
}

pub fn run(ctx: &mut ExecutionContext, args: &SkillArgs) -> Result<(), CliError> {
    match &args.command {
        SkillCmd::List => {
            let catalog = load_listing_catalog()?;
            refresh_completion_caches(&catalog);
            let entries: Vec<SkillListEntry> = installable_skills(&catalog)
                .into_iter()
                .map(|(name, spec)| {
                    let source = skill_source(&catalog, name);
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
            let catalog = load_listing_catalog()?;
            let mut installable = installable_skills(&catalog);
            let spec = installable.remove(&id_name).ok_or_else(|| {
                unknown_name("skill", &id_name, installable.keys().copied(), "agent-env skill list")
            })?;
            let source_label = skill_source(&catalog, &id_name);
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
            source,
            select,
            list,
            path,
            manual,
            local,
            change,
        } => {
            let request = select.request(source);
            if *list {
                return print_source_skills(ctx, &request);
            }
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let args = InstallSkillArgs {
                request,
                path,
                manual: *manual,
                local: *local,
                no_hooks: flags,
            };
            let out = install_skill(&root, &catalog, args, &mut sources)?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
        SkillCmd::Update {
            names,
            retarget,
            path,
            local,
            dry_run,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let filter = SkillFilter {
                names,
                path: path.as_deref(),
                local: *local,
            };
            let out = update_skills(
                &root,
                &catalog,
                &filter,
                &retarget.retarget(),
                *dry_run,
                flags,
                &mut sources,
            )?;
            if ctx.json {
                ctx.write_json(&json!({
                    "dryRun": dry_run,
                    "skills": out.rows,
                    "warning": out.apply.as_ref().and_then(|a| a.warning.as_deref()),
                }))?;
            }
            print_notes(ctx, &out.rows);
            print_moves(ctx, &out.rows)?;
            match &out.apply {
                Some(_) if ctx.json => {}
                Some(applied) => print_apply_output(ctx, applied)?,
                None if out.rows.is_empty() => ctx.note("No skills are declared here."),
                None => ctx.note("No skill updates to apply."),
            }
            unchecked_error(&out.rows)
        }
        SkillCmd::Outdated {
            names,
            path,
            local,
            check,
        } => {
            let root = require_git_root()?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let filter = SkillFilter {
                names,
                path: path.as_deref(),
                local: *local,
            };
            let rows = outdated_skills(&root, &catalog, &filter, &mut sources)?;
            print_outdated(ctx, &rows, *check)
        }
        SkillCmd::Remove {
            name,
            path,
            local,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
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
