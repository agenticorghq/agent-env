use clap::{Args, Subcommand};
use clap_complete::engine::ArgValueCandidates;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::engine::catalog::{build_creation_prompt, upsert_specialist};
use crate::engine::global::global_root;
use crate::engine::model::{built_in_catalog, unknown_name, validate_id};
use crate::engine::persona::PersonaSettings;
use crate::error::CliError;
use crate::features::{
    complete_personas, load_active_catalog, load_listing_catalog, custom_label, parse_csv_list, read_stdin_json,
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
        #[arg(long, conflicts_with_all = ["stdin", "description", "skills", "body", "model", "tools", "disallowed_tools", "replace"])]
        prompt: bool,

        /// Read specialist JSON definition from stdin
        #[arg(long, conflicts_with_all = ["description", "skills", "body", "model", "tools", "disallowed_tools"])]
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

        /// Model for one agent, in that agent's own naming; repeatable, empty value clears
        #[arg(long, value_name = "AGENT=MODEL")]
        model: Vec<String>,

        /// Permitted tools for one agent (claude, antigravity, copilot); repeatable, empty value clears
        #[arg(long, value_name = "AGENT=TOOL,TOOL")]
        tools: Vec<String>,

        /// Tools to withhold (claude only); repeatable, empty value clears
        #[arg(long, value_name = "AGENT=TOOL,TOOL")]
        disallowed_tools: Vec<String>,

        /// Replace skills list instead of merging additively
        #[arg(long)]
        replace: bool,
    },
}

/// Parses repeated `agent=value` flags into the JSON shape used by the catalog overlay.
fn parse_agent_values(flag: &str, values: &[String], is_list: bool) -> Result<Value, ShellError> {
    let mut out = Map::new();
    for raw in values {
        let (agent, value) = raw
            .split_once('=')
            .map(|(agent, value)| (agent.trim(), value.trim()))
            .filter(|(agent, _)| !agent.is_empty())
            .ok_or_else(|| {
                ShellError::usage(format!("{flag} expects <agent>=<value>, got '{raw}'"))
            })?;
        let parsed = if value.is_empty() {
            Value::Null
        } else if is_list {
            let names = split_tools(value);
            if names.is_empty() {
                return Err(ShellError::usage(format!(
                    "{flag} '{raw}' names no tools; use {flag} {agent}= to clear it"
                )));
            }
            json!(names)
        } else {
            json!(value)
        };
        if out.insert(agent.to_string(), parsed).is_some() {
            return Err(ShellError::usage(format!("{flag} sets '{agent}' more than once")));
        }
    }
    Ok(Value::Object(out))
}

/// Splits on commas outside parentheses, so `Agent(worker,researcher)` stays one entry.
fn split_tools(raw: &str) -> Vec<String> {
    let mut depth = 0usize;
    raw.split(|c: char| {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == ',' && depth == 0
    })
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
    .collect()
}

#[derive(Serialize)]
struct PersonaListEntry {
    name: String,
    description: String,
    skills: Vec<String>,
    source: String,
    #[serde(flatten)]
    settings: PersonaSettings,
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
            let catalog = load_listing_catalog()?;
            refresh_completion_caches(&catalog);
            let entries: Vec<PersonaListEntry> = catalog
                .specialists
                .iter()
                .map(|(name, spec)| {
                    let source = if catalog.overlay.custom_specialists.contains(name) {
                        custom_label(&catalog)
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
                        settings: spec.settings.clone(),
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
            let catalog = load_listing_catalog()?;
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
                custom_label(&catalog)
            } else if catalog.overlay.extended_specialists.contains(&id_name) {
                "extended"
            } else {
                "built-in"
            };
            let mut data = json!({
                "name": id_name,
                "source": source_label,
                "description": spec.description,
                "skills": spec.skills,
                "body": spec.body,
            });
            if let (Some(out), Value::Object(settings)) =
                (data.as_object_mut(), json!(spec.settings))
            {
                out.extend(settings);
            }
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
            for (label, value) in spec.settings.summary() {
                ctx.println_out(&format!("{label}: {value}"))?;
            }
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
            model,
            tools,
            disallowed_tools,
            replace,
        } => {
            let has_flags = description.is_some()
                || skills.is_some()
                || body.is_some()
                || !model.is_empty()
                || !tools.is_empty()
                || !disallowed_tools.is_empty();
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
                for (field, flag, values, is_list) in [
                    ("model", "--model", model, false),
                    ("tools", "--tools", tools, true),
                    ("disallowedTools", "--disallowed-tools", disallowed_tools, true),
                ] {
                    if !values.is_empty() {
                        map.insert(field.to_string(), parse_agent_values(flag, values, is_list)?);
                    }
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
