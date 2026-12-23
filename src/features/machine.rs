use std::process::{Command, Stdio};

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::json;

use crate::engine::catalog::{
    CatalogRemoveKind, add_global_catalog_skill, read_catalog_overlay, remove_catalog_entry, set_global_harnesses,
    upsert_global_plugin, upsert_global_skill,
};
use crate::engine::global::{
    GLOBAL_STATE, GlobalApplyOutput, detect_installed_harnesses, global_apply, global_check, global_root,
    has_machine_setup, inspect_global,
};
use crate::engine::model::{
    GitSource, NativePlugin, Skill, built_in_catalog, is_default_harnesses, parse_harness_list,
    validate_id, validate_plugin, validate_revision, validate_source,
};
use crate::engine::skills::{
    ResolvedSkill, Retarget, plan_machine_updates, preview_machine_updates, resolve_skill_request,
    save_machine_updates,
};
use crate::engine::sources::{Sources, head};
use crate::engine::updater::{
    probe_executable, refresh_installed, resolve_channel, restore_previous,
};
use crate::error::CliError;
use crate::features::skill::{
    RetargetArgs, SourceSelectArgs, print_moves, print_outdated, print_source_skills,
    unchecked_error,
};
use crate::features::{complete_skills, load_active_catalog, refresh_completion_caches};
use crate::shell::platform::ExitStatusExt;
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::exec::sanitize_path_env;
use crate::shell::fs_tx::{recover, validate_relative, with_lock};
use crate::shell::output::{ToTableRow, render_list};
use crate::shell::prompt::multiselect_harnesses;

#[derive(Debug, Args)]
pub struct MachineArgs {
    #[command(subcommand)]
    pub command: MachineCmd,
}

#[derive(Debug, Subcommand)]
pub enum MachineCmd {
    /// Update and reconcile your machine environment
    Apply {
        /// Check read-only observed global drift (exits 0 clean, 1 drift, 2 error)
        #[arg(long, conflicts_with_all = ["validate", "dry_run", "preview", "harnesses", "upgrade_tools"])]
        check: bool,

        /// Validate global catalog and persisted inventory integrity
        #[arg(long, conflicts_with_all = ["check", "dry_run", "preview", "harnesses", "upgrade_tools"])]
        validate: bool,

        /// Preview planned global file and tool changes without mutating disk or downloading updates
        #[arg(long, conflicts_with_all = ["check", "validate", "preview"])]
        dry_run: bool,

        /// Skip fetching a newer executable
        #[arg(long)]
        no_refresh: bool,

        /// Allow refreshing from prerelease preview builds
        #[arg(long, conflicts_with_all = ["check", "validate", "dry_run", "no_refresh"])]
        preview: bool,

        /// Skip managed global tool installation and setup
        #[arg(long)]
        no_tools: bool,

        /// Limit generated files to selected harnesses: claude, codex, antigravity, cursor, copilot, or all
        #[arg(long, value_name = "list", conflicts_with_all = ["check", "validate"])]
        harnesses: Option<String>,

        /// Upgrade owned Homebrew tools and re-run native tool setup
        #[arg(long, conflicts_with_all = ["no_tools", "check", "validate"])]
        upgrade_tools: bool,
    },

    /// Show global tools, skill receipts, and optional native inventory
    Info {
        /// Include live native agent inventory
        #[arg(long)]
        live: bool,
    },

    /// Recover an interrupted global file transaction
    Recover,

    /// Restore the verified previous AgentEnv executable backup
    Rollback,

    /// List, install, or remove global (user-scoped) native plugins
    Plugin {
        #[command(subcommand)]
        command: MachinePluginCmd,
    },

    /// List, install, or remove global skills in ~/.agent-env/catalog.json
    Skill {
        #[command(subcommand)]
        command: MachineSkillCmd,
    },
}

#[derive(Debug, Subcommand)]
pub enum MachinePluginCmd {
    /// List declared global plugins in the active catalog
    List,

    /// Declare a global (user-scoped) Claude or Antigravity plugin and reconcile immediately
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

        /// Catalog plugin key (default: plugin name prefix)
        #[arg(long, value_name = "key")]
        name: Option<String>,

        /// Skip managed global tool installation and setup during reconcile
        #[arg(long)]
        no_tools: bool,
    },

    /// Remove a custom global plugin declaration and retire it on reconcile
    Remove {
        /// Catalog plugin key or plugin ID to remove from global.plugins
        name: String,

        /// Skip managed global tool installation and setup during reconcile
        #[arg(long)]
        no_tools: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MachineSkillCmd {
    /// List declared global skills in the active catalog
    List,

    /// Install a machine-wide skill by catalog name, or from a Git repository
    Install {
        /// Catalog skill name, GitHub owner/repo, Git URL, or the web page of a skill folder
        #[arg(value_name = "name|owner/repo|url", add = ArgValueCandidates::new(complete_skills))]
        source: String,

        #[command(flatten)]
        select: SourceSelectArgs,

        /// List the skills the repository offers without installing anything
        #[arg(long)]
        list: bool,

        /// Install with manual invocation policy instead of auto
        #[arg(long)]
        manual: bool,

        /// Skip managed global tool installation and setup during reconcile
        #[arg(long)]
        no_tools: bool,
    },

    /// Move custom machine skills to their newest version
    Update {
        /// Machine skills to update (default: every custom skill from a Git source)
        names: Vec<String>,

        #[command(flatten)]
        retarget: RetargetArgs,

        /// Show the updates without changing any file
        #[arg(long)]
        dry_run: bool,

        /// Skip managed global tool installation and setup during reconcile
        #[arg(long)]
        no_tools: bool,
    },

    /// Show which custom machine skills have a newer version
    Outdated {
        /// Machine skills to check (default: every custom skill from a Git source)
        names: Vec<String>,

        /// Exit 1 when an update is available
        #[arg(long)]
        check: bool,
    },

    /// Remove a custom global skill declaration and reconcile immediately
    Remove {
        /// Custom global skill identifier to remove
        name: String,

        /// Skip managed global tool installation and setup during reconcile
        #[arg(long)]
        no_tools: bool,
    },
}

#[derive(Serialize)]
struct GlobalPluginListRow {
    name: String,
    #[serde(flatten)]
    plugin: NativePlugin,
    source: String,
}

impl ToTableRow for GlobalPluginListRow {
    fn headers() -> &'static [&'static str] {
        &["NAME", "AGENT", "PLUGIN", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        let short_rev = &self.plugin.revision[..self.plugin.revision.len().min(8)];
        vec![
            self.name.clone(),
            self.plugin.agent.clone(),
            format!("{} ({}@{short_rev})", self.plugin.id, self.plugin.repo),
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

#[derive(Serialize)]
struct GlobalSkillListRow {
    name: String,
    policy: String,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<GitSource>,
}

impl ToTableRow for GlobalSkillListRow {
    fn headers() -> &'static [&'static str] {
        &["SKILL", "POLICY", "LOCATION", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        let loc = match &self.git {
            Some(g) => {
                let short = &g.revision[..g.revision.len().min(8)];
                format!("{}@{short} ({})", g.repo, g.path)
            }
            None => "built-in".to_string(),
        };
        vec![
            self.name.clone(),
            self.policy.clone(),
            loc,
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

fn is_fatal_crash_signal(sig: i32) -> bool {
    // SIGILL=4, SIGABRT=6, SIGBUS=7(Linux)/10(macOS), SIGKILL=9, SIGSEGV=11
    matches!(sig, 4 | 6 | 7 | 9 | 10 | 11)
}

fn print_global_output(ctx: &mut ExecutionContext, out: &GlobalApplyOutput) -> Result<(), ShellError> {
    if !ctx.quiet {
        for line in &out.lines {
            ctx.println_out(line)?;
        }
        ctx.println_out(&out.summary)?;
    }
    Ok(())
}

pub fn run(ctx: &mut ExecutionContext, args: &MachineArgs) -> Result<(), CliError> {
    match &args.command {
        MachineCmd::Apply {
            check,
            validate,
            dry_run,
            no_refresh,
            preview,
            no_tools,
            harnesses,
            upgrade_tools,
        } => {
            if ctx.json && !(*check || *validate) {
                return Err(ShellError::usage(
                    "--json is only supported with --check or --validate",
                )
                .into());
            }
            let root = global_root()?;
            if *check || *validate {
                let catalog = load_active_catalog()?;
                let res = global_check(&root, &catalog, *validate, *no_tools)?;
                if *validate {
                    if ctx.json {
                        ctx.write_json(&json!({ "root": res.root, "valid": true }))?;
                    } else if !ctx.quiet {
                        ctx.println_out("Global catalog declarations valid.")?;
                    }
                    return Ok(());
                }
                if ctx.json {
                    ctx.write_json(&json!({
                        "root": res.root,
                        "clean": res.clean,
                        "drift": res.drift,
                    }))?;
                } else if !ctx.quiet {
                    for d in &res.drift {
                        ctx.println_out(&format!("[{}] {}", d.status, d.path))?;
                    }
                    ctx.println_out(if res.clean {
                        "No observed global file/tool drift; actual native runtime health not checked."
                    } else {
                        "Global drift detected."
                    })?;
                }
                return if res.clean {
                    Ok(())
                } else {
                    Err(CliError::Drift)
                };
            }

            let skip_refresh = *no_refresh || *dry_run;
            let parsed_harnesses = match harnesses.as_deref() {
                Some(raw) => Some(parse_harness_list(raw)?),
                None => None,
            };
            let env_channel = std::env::var("AGENT_ENV_CHANNEL").ok();
            let include_preview =
                resolve_channel(*preview, env_channel.as_deref())? == "preview";

            if !skip_refresh {
                let exe = std::env::current_exe().map_err(ShellError::from)?;
                let mut notices = Vec::new();
                let refreshed = refresh_installed(&root, include_preview, &exe, &mut notices)?;
                for n in &notices {
                    if !ctx.quiet {
                        ctx.println_out(n)?;
                    }
                }
                if refreshed {
                    let mut child_args = vec![
                        "machine".to_string(),
                        "apply".to_string(),
                        "--no-refresh".to_string(),
                    ];
                    if *no_tools {
                        child_args.push("--no-tools".to_string());
                    }
                    if *upgrade_tools {
                        child_args.push("--upgrade-tools".to_string());
                    }
                    if let Some(ref h) = parsed_harnesses {
                        child_args.push("--harnesses".to_string());
                        child_args.push(h.join(","));
                    }
                    let clean_path = sanitize_path_env(std::env::var("PATH").ok().as_deref());
                    let bin = root.join(".local/bin/agent-env");
                    let status = Command::new(&bin)
                        .args(&child_args)
                        .env("PATH", clean_path)
                        .stdin(Stdio::inherit())
                        .stdout(Stdio::inherit())
                        .stderr(Stdio::inherit())
                        .status();
                    match status {
                        Err(e) => {
                            if let Err(rb_err) = restore_previous(&root, probe_executable) {
                                return Err(ShellError::runtime(format!(
                                    "Refreshed agent-env failed to start ({e}); rollback unavailable: {rb_err}"
                                ))
                                .into());
                            }
                            return Err(ShellError::runtime(format!(
                                "Refreshed agent-env failed to start ({e}); rolled back to previous verified executable"
                            ))
                            .into());
                        }
                        Ok(st) => {
                            if let Some(sig) = st.signal() {
                                if is_fatal_crash_signal(sig) {
                                    if let Err(rb_err) = restore_previous(&root, probe_executable) {
                                        return Err(ShellError::runtime(format!(
                                            "Refreshed agent-env terminated by signal {sig}; rollback unavailable: {rb_err}"
                                        ))
                                        .into());
                                    }
                                    return Err(ShellError::runtime(format!(
                                        "Refreshed agent-env terminated by signal {sig}; rolled back to previous verified executable"
                                    ))
                                    .into());
                                }
                                return Err(ShellError::runtime(format!(
                                    "Refreshed agent-env terminated by signal {sig}"
                                ))
                                .into());
                            }
                            let code = st.code().unwrap_or(2).clamp(0, 255) as u8;
                            return if code == 0 {
                                Ok(())
                            } else {
                                Err(CliError::ExitCode(code))
                            };
                        }
                    }
                }
            }

            let mut catalog = load_active_catalog()?;
            let mut selected_harnesses = parsed_harnesses;
            let overlay_has_harnesses = read_catalog_overlay(&root)?
                .and_then(|v| v.get("global").and_then(|g| g.get("harnesses")).cloned())
                .is_some();

            if selected_harnesses.is_none()
                && !*dry_run
                && ctx.can_prompt()
                && !has_machine_setup(&root)?
                && !overlay_has_harnesses
            {
                let detected = detect_installed_harnesses(&root);
                selected_harnesses = Some(multiselect_harnesses(&detected)?);
            }

            if let Some(ref chosen) = selected_harnesses {
                if *dry_run {
                    if is_default_harnesses(Some(chosen)) {
                        catalog.global.harnesses = None;
                    } else {
                        catalog.global.harnesses = Some(chosen.clone());
                    }
                } else {
                    catalog = set_global_harnesses(&root, &built_in_catalog(), chosen)?.catalog;
                }
            }

            let mut sources = Sources::default();
            let out = global_apply(
                &root,
                &catalog,
                *no_tools,
                *upgrade_tools,
                *dry_run,
                &mut sources,
            )?;
            if !ctx.quiet {
                for line in &out.lines {
                    ctx.println_out(line)?;
                }
                ctx.println_out(&out.summary)?;
            }
            Ok(())
        }
        MachineCmd::Info { live } => {
            let root = global_root()?;
            let catalog = load_active_catalog()?;
            let data = inspect_global(&root, &catalog, *live)?;
            if ctx.json {
                ctx.write_json(&data)?;
                return Ok(());
            }
            if ctx.quiet {
                ctx.println_out(&data.root)?;
                return Ok(());
            }
            ctx.println_out(&format!("AgentEnv global: {}", data.root))?;
            ctx.println_out(&format!("harnesses: {}", data.harnesses.join(", ")))?;
            ctx.println_out(&format!(
                "detected: {}",
                if data.detected_harnesses.is_empty() {
                    "none".to_string()
                } else {
                    data.detected_harnesses.join(", ")
                }
            ))?;
            for row in &data.tools {
                ctx.println_out(&format!("{:<12}{}", row.status, row.binary))?;
            }
            for s in &data.skills {
                ctx.println_out(&format!("desired skill {s}"))?;
            }
            for p in &data.plugins {
                ctx.println_out(&format!("desired plugin {} {} (user)", p.agent, p.id))?;
            }
            for d in &data.drift {
                ctx.println_out(&format!("drift {} {}", d.path, d.status))?;
            }
            for p in &data.native_pending {
                ctx.println_out(&format!("pending {p}"))?;
            }
            if let Some(ref native) = data.native {
                for r in native {
                    let ident = r.id.as_deref().or(r.status.as_deref()).unwrap_or("");
                    let scope = r.scope.as_deref().unwrap_or("");
                    ctx.println_out(&format!("native {} {ident} {scope}", r.agent))?;
                }
            } else {
                ctx.println_out(
                    "Native inventories not queried; use agent-env machine info --live.",
                )?;
            }
            if data.legacy {
                ctx.println_out(
                    "Legacy ~/.agent-env exists. Existing unmanaged symlinks/config are not overwritten.",
                )?;
            }
            Ok(())
        }
        MachineCmd::Recover => {
            let root = global_root()?;
            with_lock(&root, GLOBAL_STATE, || recover(&root, GLOBAL_STATE))?;
            Ok(())
        }
        MachineCmd::Rollback => {
            let root = global_root()?;
            restore_previous(&root, probe_executable)?;
            if !ctx.quiet {
                ctx.println_out("Restored previous verified AgentEnv executable.")?;
            }
            Ok(())
        }
        MachineCmd::Plugin { command } => match command {
            MachinePluginCmd::List => {
                let catalog = load_active_catalog()?;
                let rows: Vec<GlobalPluginListRow> = catalog
                    .global
                    .plugins
                    .iter()
                    .filter_map(|k| {
                        catalog.plugins.get(k).map(|p| GlobalPluginListRow {
                            name: k.clone(),
                            plugin: p.clone(),
                            source: if catalog.overlay.custom_plugins.contains(k) {
                                "custom"
                            } else {
                                "built-in"
                            }
                            .to_string(),
                        })
                    })
                    .collect();
                if ctx.json {
                    ctx.write_json(&rows)?;
                    return Ok(());
                }
                if rows.is_empty() {
                    if !ctx.quiet {
                        ctx.println_out("No global plugins declared.")?;
                    }
                    return Ok(());
                }
                render_list(ctx, &rows)?;
                Ok(())
            }
            MachinePluginCmd::Install {
                id,
                source,
                agent,
                source_path,
                revision,
                name,
                no_tools,
            } => {
                if agent != "claude" && agent != "antigravity" {
                    return Err(ShellError::usage(
                        "Global plugins support --agent claude or --agent antigravity",
                    )
                    .into());
                }
                if agent == "claude" && source_path.is_some() {
                    return Err(ShellError::usage(
                        "Claude source path comes from its marketplace",
                    )
                    .into());
                }
                let repo = validate_source(source)?;
                let rev = match revision.as_deref() {
                    Some(r) => validate_revision(r)?,
                    None => head(&repo, None)?,
                };
                let path = if agent == "antigravity" {
                    let p = source_path.as_deref().unwrap_or(".");
                    validate_relative(p, true)?;
                    Some(p.to_string())
                } else {
                    None
                };
                let spec = NativePlugin {
                    agent: agent.clone(),
                    id: id.clone(),
                    repo,
                    revision: rev,
                    path,
                };
                validate_plugin(&spec)?;
                let key_name = validate_id(
                    name.as_deref()
                        .unwrap_or_else(|| id.split('@').next().unwrap_or(id.as_str())),
                )?;
                let root = global_root()?;
                let res = upsert_global_plugin(&root, &built_in_catalog(), &key_name, &spec)?;
                let mut sources = Sources::default();
                let out = global_apply(&root, &res.catalog, *no_tools, false, false, &mut sources)?;
                if !ctx.quiet {
                    for line in &out.lines {
                        ctx.println_out(line)?;
                    }
                    ctx.println_out(&out.summary)?;
                }
                Ok(())
            }
            MachinePluginCmd::Remove { name, no_tools } => {
                let root = global_root()?;
                let active = load_active_catalog()?;
                let matched_key = active.global.plugins.iter().find(|k| {
                    *k == name
                        || active
                            .plugins
                            .get(*k)
                            .is_some_and(|p| p.id == *name)
                });
                let key_name = validate_id(matched_key.map(|s| s.as_str()).unwrap_or(name))?;
                let base = built_in_catalog();
                let mut next_catalog =
                    remove_catalog_entry(&root, &base, CatalogRemoveKind::GlobalPlugin, &key_name, false)?
                        .catalog;
                if let Some(ov) = read_catalog_overlay(&root)? {
                    let in_overlay_plugins = ov
                        .get("plugins")
                        .and_then(|v| v.as_object())
                        .is_some_and(|m| m.contains_key(&key_name));
                    if in_overlay_plugins {
                        let still_referenced = next_catalog
                            .profiles
                            .values()
                            .any(|p| p.plugins.contains(&key_name));
                        if !still_referenced {
                            next_catalog = remove_catalog_entry(
                                &root,
                                &base,
                                CatalogRemoveKind::Plugin,
                                &key_name,
                                false,
                            )?
                            .catalog;
                        }
                    }
                }
                let mut sources = Sources::default();
                let out =
                    global_apply(&root, &next_catalog, *no_tools, false, false, &mut sources)?;
                if !ctx.quiet {
                    for line in &out.lines {
                        ctx.println_out(line)?;
                    }
                    ctx.println_out(&out.summary)?;
                }
                Ok(())
            }
        },
        MachineCmd::Skill { command } => match command {
            MachineSkillCmd::List => {
                let catalog = load_active_catalog()?;
                refresh_completion_caches(&catalog);
                let rows: Vec<GlobalSkillListRow> = catalog
                    .global
                    .skills
                    .iter()
                    .filter_map(|name| {
                        catalog.skills.get(name).map(|spec| GlobalSkillListRow {
                            name: name.clone(),
                            policy: spec.policy.clone(),
                            source: if catalog.overlay.custom_skills.contains(name) {
                                "custom"
                            } else {
                                "built-in"
                            }
                            .to_string(),
                            git: spec.git.clone(),
                        })
                    })
                    .collect();
                if ctx.json {
                    ctx.write_json(&rows)?;
                    return Ok(());
                }
                render_list(ctx, &rows)?;
                Ok(())
            }
            MachineSkillCmd::Install {
                source,
                select,
                list,
                manual,
                no_tools,
            } => {
                let request = select.request(source);
                if *list {
                    return print_source_skills(ctx, &request);
                }
                let root = global_root()?;
                let base = built_in_catalog();
                let mut sources = Sources::default();
                let active = load_active_catalog()?;
                let catalog = match resolve_skill_request(&request, &active, &mut sources)? {
                    ResolvedSkill::Catalog { .. } if *manual => {
                        return Err(ShellError::usage(
                            "--manual applies to repository sources; a catalog skill keeps its catalog policy",
                        )
                        .into());
                    }
                    ResolvedSkill::Catalog { name } => {
                        add_global_catalog_skill(&root, &base, &name)?.catalog
                    }
                    ResolvedSkill::Git { name, git } => {
                        let spec = Skill {
                            name,
                            policy: if *manual { "manual" } else { "auto" }.to_string(),
                            git: Some(git),
                            files: None,
                        };
                        // Fetch before saving, so that a bad source never reaches the catalog.
                        sources.skill(&spec)?;
                        upsert_global_skill(&root, &base, &spec)?.catalog
                    }
                };
                refresh_completion_caches(&catalog);
                let out = global_apply(&root, &catalog, *no_tools, false, false, &mut sources)?;
                print_global_output(ctx, &out)?;
                Ok(())
            }
            MachineSkillCmd::Update {
                names,
                retarget,
                dry_run,
                no_tools,
            } => {
                let root = global_root()?;
                let catalog = load_active_catalog()?;
                let mut sources = Sources::default();
                let plan =
                    plan_machine_updates(&catalog, names, &retarget.retarget(), &mut sources)?;
                if ctx.json {
                    ctx.write_json(&json!({ "dryRun": dry_run, "skills": plan.rows }))?;
                }
                print_moves(ctx, &plan.rows)?;
                if !plan.specs.is_empty() {
                    // Fail before saving, or `outdated` would call an update that never arrived current.
                    let preview = preview_machine_updates(&root, &plan.specs)?;
                    global_apply(&root, &preview, *no_tools || *dry_run, false, true, &mut sources)?;
                }
                if plan.specs.is_empty() {
                    ctx.note("No machine skill updates to apply.");
                } else if *dry_run {
                    ctx.note("Dry run: no files were modified.");
                } else {
                    let next = save_machine_updates(&root, &plan.specs)?;
                    let out = global_apply(&root, &next, *no_tools, false, false, &mut sources)?;
                    if !ctx.json {
                        print_global_output(ctx, &out)?;
                    }
                }
                unchecked_error(&plan.rows)
            }
            MachineSkillCmd::Outdated { names, check } => {
                let catalog = load_active_catalog()?;
                let plan = plan_machine_updates(
                    &catalog,
                    names,
                    &Retarget::default(),
                    &mut Sources::default(),
                )?;
                print_outdated(ctx, &plan.rows, *check)
            }
            MachineSkillCmd::Remove { name, no_tools } => {
                let root = global_root()?;
                let safe_name = validate_id(name)?;
                let base = built_in_catalog();
                let mut next_catalog = remove_catalog_entry(
                    &root,
                    &base,
                    CatalogRemoveKind::GlobalSkill,
                    &safe_name,
                    false,
                )?
                .catalog;
                if let Some(ov) = read_catalog_overlay(&root)? {
                    let in_overlay_skills = ov
                        .get("skills")
                        .and_then(|v| v.as_object())
                        .is_some_and(|m| m.contains_key(&safe_name));
                    if in_overlay_skills {
                        let used_by_profile = next_catalog
                            .profiles
                            .values()
                            .any(|p| p.skills.contains(&safe_name));
                        let used_by_specialist = next_catalog
                            .specialists
                            .values()
                            .any(|s| s.skills.contains(&safe_name));
                        if !used_by_profile && !used_by_specialist {
                            next_catalog = remove_catalog_entry(
                                &root,
                                &base,
                                CatalogRemoveKind::Skill,
                                &safe_name,
                                false,
                            )?
                            .catalog;
                        }
                    }
                }
                refresh_completion_caches(&next_catalog);
                let mut sources = Sources::default();
                let out =
                    global_apply(&root, &next_catalog, *no_tools, false, false, &mut sources)?;
                if !ctx.quiet {
                    for line in &out.lines {
                        ctx.println_out(line)?;
                    }
                    ctx.println_out(&out.summary)?;
                }
                Ok(())
            }
        },
    }
}
