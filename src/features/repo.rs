use std::io::Write;

use clap::Args;
use serde_json::json;

use crate::engine::conflicts::{ConflictKind, Resolution, render_diff};
use crate::engine::model::parse_harness_list;
use crate::engine::project::{
    ApplyProjectOptions, REPO_STATE, apply_project_with_hooks, check_project, diff_project,
    inspect_project, read_project, set_project_harnesses, shadow_warning, shadowed_skills,
};
use crate::engine::shared_catalog::describe;
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{
    ChangeArgs, load_rebuild_catalog, load_repo_catalog, load_saved_repo_catalog, print_apply_output,
    require_git_root,
};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{recover, with_lock};
use crate::shell::terminal::sanitize;

#[derive(Debug, Args)]
pub struct ApplyArgs {
    /// Check read-only observed drift (exits 0 clean, 1 drift, 2 error)
    #[arg(long, conflicts_with_all = ["validate", "dry_run", "harnesses", "keep", "overwrite"])]
    pub check: bool,

    /// Validate declarations and persisted recipe/inventory integrity
    #[arg(long, conflicts_with_all = ["check", "dry_run", "harnesses", "keep", "overwrite"])]
    pub validate: bool,

    /// Preview planned file changes without mutating disk or running hooks
    #[arg(long, conflicts_with_all = ["check", "validate"])]
    pub dry_run: bool,

    /// Limit generated files to selected harnesses: claude, codex, antigravity, cursor, copilot, or all
    #[arg(long, value_name = "list", conflicts_with_all = ["check", "validate"])]
    pub harnesses: Option<String>,

    /// After a branch merge, combine both branches' declarations and rebuild the lock from Git
    #[arg(long, conflicts_with_all = ["check", "validate", "harnesses"])]
    pub rebuild_lock: bool,

    #[command(flatten)]
    pub change: ChangeArgs,
}

#[derive(Debug, Args)]
pub struct DiffArgs {
    /// Limit the output to these files or folders, relative to the repository root
    #[arg(value_name = "path")]
    pub paths: Vec<String>,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Preview planned updates without mutating disk or running hooks
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub change: ChangeArgs,
}

#[derive(Debug, Args)]
pub struct InfoArgs {
    /// Include live native agent inventory
    #[arg(long)]
    pub live: bool,
}

pub fn run_apply(ctx: &mut ExecutionContext, args: &ApplyArgs) -> Result<(), CliError> {
    if ctx.json && !(args.check || args.validate) {
        return Err(
            ShellError::usage("--json is only supported with --check or --validate").into(),
        );
    }
    let root = require_git_root()?;

    if args.check || args.validate {
        let catalog = load_saved_repo_catalog(&root)?;
        let res = check_project(&root, &catalog, args.validate)?;
        let shadowed = shadowed_skills(&root, &catalog)?;
        if args.validate {
            if ctx.json {
                ctx.write_json(&json!({ "root": res.root, "valid": true }))?;
            } else if !ctx.quiet {
                ctx.println_out("Repository declarations valid (no runtime checks).")?;
            }
            return Ok(());
        }
        if ctx.json {
            ctx.write_json(&json!({
                "root": res.root,
                "clean": res.clean,
                "drift": res.drift,
                "shadowedSkills": shadowed,
            }))?;
        } else if !ctx.quiet {
            for c in &res.drift {
                ctx.println_out(&format!("[{}] {}", c.status, c.path))?;
            }
            ctx.println_out(if res.clean {
                "No observed repository file drift; native CLI/runtime discovery unverified."
            } else {
                "Repository drift detected."
            })?;
        }
        if let Some(warning) = shadow_warning(&shadowed) {
            ctx.note(&warning);
        }
        return if res.clean { Ok(()) } else { Err(CliError::Drift) };
    }

    let flags = args.change.flags(&root)?;
    let mut sources = Sources::default();
    let catalog = if args.rebuild_lock {
        load_rebuild_catalog(&root, &mut sources)?
    } else {
        load_repo_catalog(&root, &mut sources)?
    };
    let out = if let Some(ref raw_h) = args.harnesses {
        let parsed = parse_harness_list(raw_h)?;
        set_project_harnesses(
            &root,
            &catalog,
            &parsed,
            false,
            args.dry_run,
            flags,
            &mut sources,
        )?
    } else {
        apply_project_with_hooks(
            &root,
            &catalog,
            ApplyProjectOptions {
                update: false,
                dry_run: args.dry_run,
                no_hooks: flags.no_hooks,
                resolution: flags.resolution,
                rebuild_lock: args.rebuild_lock,
                ..Default::default()
            },
            &mut sources,
        )?
    };
    print_apply_output(ctx, &out)?;
    Ok(())
}

pub fn run_update(ctx: &mut ExecutionContext, args: &UpdateArgs) -> Result<(), CliError> {
    let root = require_git_root()?;
    let flags = args.change.flags(&root)?;
    let mut sources = Sources::default();
    let catalog = load_repo_catalog(&root, &mut sources)?;
    let out = apply_project_with_hooks(
        &root,
        &catalog,
        ApplyProjectOptions {
            update: true,
            dry_run: args.dry_run,
            no_hooks: flags.no_hooks,
            resolution: flags.resolution,
            ..Default::default()
        },
        &mut sources,
    )?;
    print_apply_output(ctx, &out)?;
    let declared = read_project(&root)?;
    let mut skills = declared.shared.skills.iter().chain(&declared.local.skills);
    if skills.any(|s| s.git.is_some()) {
        ctx.note("Skills installed from Git keep their commit. Run `agent-env skill outdated` to check them.");
    }
    Ok(())
}

pub fn run_diff(ctx: &mut ExecutionContext, args: &DiffArgs) -> Result<(), CliError> {
    let root = require_git_root()?;
    let filter = Resolution::new(&root, Some(&args.paths), None)?;
    let mut sources = Sources::default();
    let catalog = load_repo_catalog(&root, &mut sources)?;
    let mut found = diff_project(&root, &catalog, &mut sources)?;
    let known = found.iter().map(|c| c.path.clone()).collect();
    let unmatched = filter.unmatched(&known);
    found.retain(|c| filter.selects(&c.path));
    if ctx.json {
        let rows: Vec<_> = found
            .iter()
            .map(|c| Ok(json!({ "path": c.path, "status": c.kind, "diff": render_diff(std::slice::from_ref(c), false)? })))
            .collect::<Result<_, ShellError>>()?;
        ctx.write_json(&json!({ "root": root.to_string_lossy(), "files": rows }))?;
        return Ok(());
    }
    if ctx.quiet {
        for c in &found {
            ctx.println_out(&sanitize(&c.path))?;
        }
        return Ok(());
    }
    if !unmatched.is_empty() {
        ctx.note(&format!("No differences at: {}", unmatched.join(", ")));
    }
    if found.is_empty() {
        ctx.println_out("No file differs from what AgentEnv would write.")?;
        return Ok(());
    }
    for c in &found {
        let note = match c.kind {
            ConflictKind::Edited => "you changed this file after AgentEnv wrote it",
            ConflictKind::Existing if c.actual.is_none() => {
                "this folder was here before and stands where AgentEnv would write"
            }
            ConflictKind::Existing => "this file was here before AgentEnv",
            ConflictKind::Extra => "AgentEnv does not write this file, but it is inside a managed skill",
            ConflictKind::Kept => "you chose to keep your version; use --overwrite with this path to undo",
        };
        ctx.println_out(&format!("[{}] {}: {note}", c.kind.label(), sanitize(&c.path)))?;
    }
    let color = match anstream::ColorChoice::global() {
        anstream::ColorChoice::Auto => ctx.stdout_is_tty,
        choice => choice != anstream::ColorChoice::Never,
    };
    // Written raw: the text is the user's own files and Git's colors.
    let diff = render_diff(&found, color)?;
    if !diff.is_empty() {
        write!(ctx.out(), "\n{diff}").map_err(ShellError::from)?;
    }
    Ok(())
}

pub fn run_info(ctx: &mut ExecutionContext, args: &InfoArgs) -> Result<(), CliError> {
    let root = require_git_root()?;
    let catalog = load_saved_repo_catalog(&root)?;
    let data = inspect_project(&root, &catalog, args.live)?;
    if ctx.json {
        ctx.write_json(&data)?;
        return Ok(());
    }
    if ctx.quiet {
        ctx.println_out(&data.root)?;
        return Ok(());
    }
    ctx.println_out(&format!("AgentEnv repository: {}", data.root))?;
    ctx.println_out(&format!("harnesses: {}", data.harnesses.join(", ")))?;
    if let Some(pin) = &data.shared_catalog {
        ctx.println_out(&format!("shared catalog: {}", describe(pin)))?;
    }
    for p in &data.profiles {
        let label = if p.profiles.is_empty() {
            "external skills".to_string()
        } else {
            p.profiles.join(", ")
        };
        ctx.println_out(&format!(
            "{}: {} | {} skills | {} specialists",
            p.path,
            label,
            p.skills.len(),
            p.specialists.len()
        ))?;
    }
    for row in &data.files {
        ctx.println_out(&format!("{:<12}{}", row.status, row.path))?;
    }
    for sk in &data.local_skills {
        ctx.println_out(&format!(
            "local skill {} ({}) [{}]",
            sk.name, sk.path, sk.policy
        ))?;
    }
    for p in &data.desired_plugins {
        ctx.println_out(&format!(
            "declared {} {} ({})",
            p.plugin.agent, p.plugin.id, p.scope
        ))?;
    }
    for s in &data.mcp_servers {
        ctx.println_out(&format!("mcp {} {}", s.name, s.endpoint()))?;
    }
    for (k, r) in &data.workspace_validations {
        let err_suffix = r
            .error
            .as_deref()
            .map(|e| format!(" {e}"))
            .unwrap_or_default();
        ctx.println_out(&format!("workspace {k} [{}]{err_suffix}", r.status))?;
    }
    for (k, r) in &data.native_receipts {
        let prefix = if r.owned { "managed " } else { "observed " };
        let ver = r.version.as_deref().unwrap_or("unknown");
        let st = r.status.as_deref().unwrap_or("unverified");
        ctx.println_out(&format!("{prefix}{k} v{ver} [{st}]"))?;
    }
    if let Some(ref live_rows) = data.live_native {
        for r in live_rows {
            let err_suffix = match &r.errors {
                Some(errs) if !errs.is_empty() => {
                    let joined: Vec<String> = errs
                        .iter()
                        .map(|e| {
                            e.as_str()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| e.to_string())
                        })
                        .collect();
                    format!(" LOAD ERRORS: {}", joined.join("; "))
                }
                _ => String::new(),
            };
            let ident = r
                .id
                .as_deref()
                .or(r.status.as_deref())
                .unwrap_or("");
            let own = r.ownership.as_deref().unwrap_or("");
            let scope = r.scope.as_deref().unwrap_or("");
            ctx.println_out(&format!("live {} {ident} {own} {scope}{err_suffix}", r.agent))?;
        }
    }
    for d in &data.drift {
        ctx.println_out(&format!("drift {} {}", d.path, d.status))?;
    }
    for p in &data.kept {
        ctx.println_out(&format!("kept {p}"))?;
    }
    for p in &data.native_pending {
        ctx.println_out(&format!("pending {p}"))?;
    }
    if let Some(warning) = shadow_warning(&data.shadowed_skills) {
        ctx.println_out(&warning)?;
    }
    if data.live_native.is_none() {
        ctx.println_out("Native inventories not queried. Use info --live.")?;
    }
    ctx.println_out(&data.inherited)?;
    Ok(())
}

pub fn run_recover(_ctx: &mut ExecutionContext) -> Result<(), CliError> {
    let root = require_git_root()?;
    with_lock(&root, REPO_STATE, || recover(&root, REPO_STATE))?;
    Ok(())
}
