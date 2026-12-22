use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::engine::catalog::{build_creation_prompt, upsert_specialist};
use crate::engine::global::global_root;
use crate::engine::model::{built_in_catalog, unknown_name, validate_id};
use crate::error::CliError;
use crate::features::{
    complete_personas, load_active_catalog, parse_csv_list, read_stdin_json,
    refresh_completion_caches, resolve_name_with_stdin,
};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::output::{ToTableRow, render_list};

#[derive(Debug, Args)]
pub struct PersonaArgs {
    #[command(subcommand)]
    pub command: PersonaCmd,
}

#[derive(Debug, Subcommand)]
pub enum PersonaCmd {
    /// List available specialists (personas) in the active catalog
    List,

    /// Inspect a specialist (persona) definition, skills, and operating instructions
    Show {
        /// Specialist / persona name from `agent-env persona list`
        #[arg(add = ArgValueCandidates::new(complete_personas))]
        name: String,
    },

    /// Create or enrich a local specialist/persona in ~/.agent-env/catalog.json (prints an agent-ready prompt without flags)
    Create {
        /// Specialist / persona name (lowercase kebab-case)
        name: Option<String>,

        /// Print an agent-ready interview prompt with live catalog context
        #[arg(long, conflicts_with_all = ["stdin", "description", "skills", "body", "replace"])]
        prompt: bool,

        /// Read specialist JSON definition from stdin
        #[arg(long, conflicts_with_all = ["description", "skills", "body"])]
        stdin: bool,

        /// One-line role description
        #[arg(long)]
        description: Option<String>,

        /// Comma-separated required skill names (empty "" with --replace clears)
        #[arg(long)]
        skills: Option<String>,

        /// Operating instructions for this persona (pass "" to clear)
        #[arg(long)]
        body: Option<String>,

        /// Replace skills list instead of merging additively
        #[arg(long)]
        replace: bool,
    },
}

#[derive(Serialize)]
struct PersonaListEntry {
    name: String,
    description: String,
    skills: Vec<String>,
    source: String,
}

impl ToTableRow for PersonaListEntry {
    fn headers() -> &'static [&'static str] {
        &["PERSONA", "DESCRIPTION", "SKILLS", "SOURCE"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        vec![
            self.name.clone(),
            self.description.clone(),
            if self.skills.is_empty() {
                "-".to_string()
            } else {
                self.skills.join(", ")
            },
            self.source.clone(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.name
    }
}

pub fn run(ctx: &mut ExecutionContext, args: &PersonaArgs) -> Result<(), CliError> {
    match &args.command {
        PersonaCmd::List => {
            let catalog = load_active_catalog()?;
            refresh_completion_caches(&catalog);
            let entries: Vec<PersonaListEntry> = catalog
                .specialists
                .iter()
                .map(|(name, spec)| {
                    let source = if catalog.overlay.custom_specialists.contains(name) {
                        "custom"
                    } else if catalog.overlay.extended_specialists.contains(name) {
                        "extended"
                    } else {
                        "built-in"
                    };
                    PersonaListEntry {
                        name: name.clone(),
                        description: spec.description.clone(),
                        skills: spec.skills.clone(),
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
        PersonaCmd::Show { name } => {
            let catalog = load_active_catalog()?;
            let id_name = validate_id(name)?;
            let spec = catalog
                .specialists
                .get(&id_name)
                .ok_or_else(|| {
                    unknown_name(
                        "specialist",
                        &id_name,
                        catalog.specialists.keys(),
                        "agent-env persona list",
                    )
                })?;
            let source_label = if catalog.overlay.custom_specialists.contains(&id_name) {
                "custom"
            } else if catalog.overlay.extended_specialists.contains(&id_name) {
                "extended"
            } else {
                "built-in"
            };
            let data = json!({
                "name": id_name,
                "source": source_label,
                "description": spec.description,
                "skills": spec.skills,
                "body": spec.body,
            });
            if ctx.json {
                ctx.write_json(&data)?;
                return Ok(());
            }
            if ctx.quiet {
                ctx.println_out(&id_name)?;
                return Ok(());
            }
            ctx.println_out(&format!(
                "{id_name} ({source_label}) — {}",
                spec.description
            ))?;
            ctx.println_out(&format!(
                "Skills: {}",
                if spec.skills.is_empty() {
                    "none".to_string()
                } else {
                    spec.skills.join(", ")
                }
            ))?;
            let trimmed = spec.body.trim();
            if !trimmed.is_empty() {
                ctx.println_out(&format!("\n{trimmed}"))?;
            }
            Ok(())
        }
        PersonaCmd::Create {
            name,
            prompt,
            stdin,
            description,
            skills,
            body,
            replace,
        } => {
            let has_flags = description.is_some() || skills.is_some() || body.is_some();
            if *replace && !*stdin && skills.is_none() {
                return Err(ShellError::usage("--replace requires --stdin or --skills").into());
            }
            if *prompt || (!*stdin && !has_flags) {
                let catalog = load_active_catalog()?;
                let text = build_creation_prompt("specialist", &catalog, name.as_deref())?;
                ctx.println_out(&text)?;
                return Ok(());
            }
            let root = global_root()?;
            let base = built_in_catalog();
            let (target_name, patch_val) = if *stdin {
                let mut payload = read_stdin_json(ctx)?;
                let target = resolve_name_with_stdin(name.as_deref(), &payload, "Specialist")?;
                payload.remove("name");
                if *replace {
                    payload.insert("replace".to_string(), Value::Bool(true));
                }
                (target, Value::Object(payload))
            } else {
                let raw_name = name
                    .as_deref()
                    .ok_or_else(|| ShellError::usage("Specialist name is required"))?;
                let target = validate_id(raw_name)?;
                let mut map = Map::new();
                if let Some(d) = description {
                    if d.is_empty() {
                        return Err(ShellError::usage("Missing option value --description").into());
                    }
                    map.insert("description".to_string(), Value::String(d.clone()));
                }
                if let Some(list) = parse_csv_list(skills.as_deref(), *replace)? {
                    map.insert(
                        "skills".to_string(),
                        Value::Array(list.into_iter().map(Value::String).collect()),
                    );
                }
                if let Some(b) = body {
                    map.insert("body".to_string(), Value::String(b.clone()));
                }
                if *replace {
                    map.insert("replace".to_string(), Value::Bool(true));
                }
                (target, Value::Object(map))
            };
            let res = upsert_specialist(&root, &base, &target_name, &patch_val)?;
            refresh_completion_caches(&res.catalog);
            if !ctx.quiet {
                ctx.println_out(&format!(
                    "Saved specialist '{target_name}' in ~/.agent-env/catalog.json. Attach it to a profile via agent-env profile create."
                ))?;
            }
            Ok(())
        }
    }
}
