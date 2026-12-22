use std::collections::BTreeSet;

use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::engine::catalog::{build_creation_prompt, upsert_profile};
use crate::engine::global::global_root;
use crate::engine::model::{
    Catalog, built_in_catalog, expand, parse_harness_list, unknown_name, validate_id,
};
use crate::engine::project::{install_project_profile, remove_project_profile};
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{
    ChangeArgs, complete_profiles, custom_label, load_active_catalog, load_listing_catalog,
    load_repo_catalog, parse_csv_list, print_apply_output, read_stdin_json,
    refresh_completion_caches, require_git_root, resolve_name_with_stdin,
};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::output::{ToTableRow, render_list};

#[derive(Debug, Args)]
pub struct ProfileArgs {
    #[command(subcommand)]
    pub command: ProfileCmd,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCmd {
    /// List available profiles in the active catalog
    List,

    /// Inspect a profile's direct and inherited skills and specialists
    Show {
        /// Profile name from `agent-env profile list`
        #[arg(add = ArgValueCandidates::new(complete_profiles))]
        profile: String,
    },

    /// Persist and immediately reconcile a repository profile
    Install {
        /// Profile name from `agent-env profile list`
        #[arg(add = ArgValueCandidates::new(complete_profiles))]
        profile: String,

        /// Target component directory inside the repository (default: .)
        #[arg(long, default_value = ".")]
        path: String,

        /// Limit generated files to selected harnesses: claude, codex, antigravity, cursor, copilot, or all
        #[arg(long, value_name = "list")]
        harnesses: Option<String>,

        #[command(flatten)]
        change: ChangeArgs,
    },

    /// Remove a declared repository profile and reconcile immediately
    Remove {
        /// Declared profile name to remove
        #[arg(add = ArgValueCandidates::new(complete_profiles))]
        profile: String,

        /// Target component directory inside the repository (default: .)
        #[arg(long, default_value = ".")]
        path: String,

        #[command(flatten)]
        change: ChangeArgs,
    },

    /// Create or enrich a local profile in ~/.agent-env/catalog.json (prints an agent-ready prompt without flags)
    Create {
        /// Profile name (lowercase kebab-case)
        name: Option<String>,

        /// Print an agent-ready interview prompt with live catalog context
        #[arg(
            long,
            conflicts_with_all = ["stdin", "description", "extends", "skills", "agents", "plugins", "replace"]
        )]
        prompt: bool,

        /// Read profile JSON definition from stdin
        #[arg(
            long,
            conflicts_with_all = ["description", "extends", "skills", "agents", "plugins"]
        )]
        stdin: bool,

        /// One-line profile description
        #[arg(long)]
        description: Option<String>,

        /// Comma-separated base profiles to inherit (empty "" with --replace clears)
        #[arg(long)]
        extends: Option<String>,

        /// Comma-separated skill names (empty "" with --replace clears)
        #[arg(long)]
        skills: Option<String>,

        /// Comma-separated specialist (persona) names (empty "" with --replace clears)
        #[arg(long)]
        agents: Option<String>,

        /// Comma-separated catalog plugin keys (empty "" with --replace clears)
        #[arg(long)]
        plugins: Option<String>,

        /// Replace provided lists instead of merging additively
        #[arg(long)]
        replace: bool,
    },
}

#[derive(Serialize)]
struct ProfileListEntry {
    name: String,
    description: String,
    extends: Vec<String>,
    skills: Vec<String>,
    agents: Vec<String>,
    source: String,
}

impl ToTableRow for ProfileListEntry {
    fn headers() -> &'static [&'static str] {
        &["PROFILE", "DESCRIPTION", "INHERITS", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        let inherits = if self.extends.is_empty() {
            "-".to_string()
        } else {
            self.extends.join(", ")
        };
        vec![
            self.name.clone(),
            self.description.clone(),
            inherits,
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

/// Entries behind a profile that only this user's catalog defines or changes.
fn personal_entries(catalog: &Catalog, profile: &str) -> Result<Vec<String>, ShellError> {
    if catalog.shared.is_some() {
        return Ok(Vec::new());
    }
    let used = expand(catalog, &[profile.to_string()])?;
    let meta = &catalog.overlay;
    let found: BTreeSet<String> = [
        (&used.profiles, &meta.custom_profiles, &meta.extended_profiles),
        (&used.skills, &meta.custom_skills, &meta.overridden_skills),
        (&used.agents, &meta.custom_specialists, &meta.extended_specialists),
        (&used.plugins, &meta.custom_plugins, &meta.overridden_plugins),
    ]
    .into_iter()
    .flat_map(|(names, custom, changed)| {
        names.iter().filter(|n| custom.contains(*n) || changed.contains(*n)).cloned()
    })
    .collect();
    Ok(found.into_iter().collect())
}

pub fn run(ctx: &mut ExecutionContext, args: &ProfileArgs) -> Result<(), CliError> {
    match &args.command {
        ProfileCmd::List => {
            let catalog = load_listing_catalog()?;
            refresh_completion_caches(&catalog);
            let entries: Vec<ProfileListEntry> = catalog
                .profiles
                .iter()
                .map(|(name, p)| {
                    let source = if catalog.overlay.custom_profiles.contains(name) {
                        custom_label(&catalog)
                    } else if catalog.overlay.extended_profiles.contains(name) {
                        "extended"
                    } else {
                        "built-in"
                    };
                    ProfileListEntry {
                        name: name.clone(),
                        description: p.description.clone(),
                        extends: p.extends.clone(),
                        skills: p.skills.clone(),
                        agents: p.agents.clone(),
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
        ProfileCmd::Show { profile } => {
            let catalog = load_listing_catalog()?;
            let name = validate_id(profile)?;
            let spec = catalog
                .profiles
                .get(&name)
                .ok_or_else(|| {
                    unknown_name("profile", &name, catalog.profiles.keys(), "agent-env profile list")
                })?;
            let resolved = expand(&catalog, std::slice::from_ref(&name))?;
            let source_label = if catalog.overlay.custom_profiles.contains(&name) {
                custom_label(&catalog)
            } else if catalog.overlay.extended_profiles.contains(&name) {
                "extended"
            } else {
                "built-in"
            };
            let data = json!({
                "name": name,
                "source": source_label,
                "description": spec.description,
                "extends": spec.extends,
                "directSkills": spec.skills,
                "directSpecialists": spec.agents,
                "directPlugins": spec.plugins,
                "resolvedProfiles": resolved.profiles,
                "resolvedSkills": resolved.skills,
                "resolvedSpecialists": resolved.agents,
                "resolvedPlugins": resolved.plugins,
            });
            if ctx.json {
                ctx.write_json(&data)?;
                return Ok(());
            }
            if ctx.quiet {
                ctx.println_out(&name)?;
                return Ok(());
            }
            ctx.println_out(&format!("{name} ({source_label}) — {}", spec.description))?;
            if !spec.extends.is_empty() {
                ctx.println_out(&format!("Inherits: {}", spec.extends.join(", ")))?;
            }
            ctx.println_out(&format!(
                "Resolved skills ({}): {}",
                resolved.skills.len(),
                if resolved.skills.is_empty() {
                    "none".to_string()
                } else {
                    resolved.skills.join(", ")
                }
            ))?;
            ctx.println_out(&format!(
                "Resolved specialists ({}): {}",
                resolved.agents.len(),
                if resolved.agents.is_empty() {
                    "none".to_string()
                } else {
                    resolved.agents.join(", ")
                }
            ))?;
            if !resolved.plugins.is_empty() {
                ctx.println_out(&format!(
                    "Resolved plugins ({}): {}",
                    resolved.plugins.len(),
                    resolved.plugins.join(", ")
                ))?;
            }
            Ok(())
        }
        ProfileCmd::Install {
            profile,
            path,
            harnesses,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let parsed_h = match harnesses.as_deref() {
                Some(raw) => Some(parse_harness_list(raw)?),
                None => None,
            };
            let out = install_project_profile(
                &root,
                &catalog,
                profile,
                path,
                flags,
                parsed_h.as_deref(),
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            let personal = personal_entries(&catalog, profile)?;
            if !personal.is_empty() {
                ctx.note(&format!(
                    "{profile} uses entries from your personal catalog: {}. When a teammate runs `agent-env update`, it fails or puts the built-in version back. To share your catalog, put it in a Git repository and run `agent-env catalog use <owner/repo>`.",
                    personal.join(", ")
                ));
            }
            Ok(())
        }
        ProfileCmd::Remove {
            profile,
            path,
            change,
        } => {
            let root = require_git_root()?;
            let flags = change.flags(&root)?;
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let out =
                remove_project_profile(&root, &catalog, profile, path, flags, &mut sources)?;
            print_apply_output(ctx, &out)?;
            Ok(())
        }
        ProfileCmd::Create {
            name,
            prompt,
            stdin,
            description,
            extends,
            skills,
            agents,
            plugins,
            replace,
        } => {
            let has_list_flags = extends.is_some()
                || skills.is_some()
                || agents.is_some()
                || plugins.is_some();
            let has_flags = description.is_some() || has_list_flags;
            if *replace && !*stdin && !has_list_flags {
                return Err(ShellError::usage(
                    "--replace requires --stdin or at least one list flag (--extends, --skills, --agents, --plugins)",
                )
                .into());
            }
            if *prompt || (!*stdin && !has_flags) {
                let catalog = load_active_catalog()?;
                let text = build_creation_prompt("profile", &catalog, name.as_deref())?;
                ctx.println_out(&text)?;
                return Ok(());
            }
            let root = global_root()?;
            let base = built_in_catalog();
            let (target_name, patch_val) = if *stdin {
                let mut payload = read_stdin_json(ctx)?;
                let target = resolve_name_with_stdin(name.as_deref(), &payload, "Profile")?;
                payload.remove("name");
                if *replace {
                    payload.insert("replace".to_string(), Value::Bool(true));
                }
                (target, Value::Object(payload))
            } else {
                let raw_name = name
                    .as_deref()
                    .ok_or_else(|| ShellError::usage("Profile name is required"))?;
                let target = validate_id(raw_name)?;
                let allow_empty = *replace;
                let mut map = Map::new();
                if let Some(d) = description {
                    if d.is_empty() {
                        return Err(ShellError::usage("Missing option value --description").into());
                    }
                    map.insert("description".to_string(), Value::String(d.clone()));
                }
                if let Some(list) = parse_csv_list(extends.as_deref(), allow_empty)? {
                    map.insert(
                        "extends".to_string(),
                        Value::Array(list.into_iter().map(Value::String).collect()),
                    );
                }
                if let Some(list) = parse_csv_list(skills.as_deref(), allow_empty)? {
                    map.insert(
                        "skills".to_string(),
                        Value::Array(list.into_iter().map(Value::String).collect()),
                    );
                }
                if let Some(list) = parse_csv_list(agents.as_deref(), allow_empty)? {
                    map.insert(
                        "agents".to_string(),
                        Value::Array(list.into_iter().map(Value::String).collect()),
                    );
                }
                if let Some(list) = parse_csv_list(plugins.as_deref(), allow_empty)? {
                    map.insert(
                        "plugins".to_string(),
                        Value::Array(list.into_iter().map(Value::String).collect()),
                    );
                }
                if *replace {
                    map.insert("replace".to_string(), Value::Bool(true));
                }
                (target, Value::Object(map))
            };
            let res = upsert_profile(&root, &base, &target_name, &patch_val)?;
            refresh_completion_caches(&res.catalog);
            if !ctx.quiet {
                ctx.println_out(&format!(
                    "Saved profile '{target_name}' in ~/.agent-env/catalog.json. Next: agent-env profile install {target_name} (or agent-env update)"
                ))?;
            }
            Ok(())
        }
    }
}
