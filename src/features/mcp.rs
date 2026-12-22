use std::collections::{BTreeMap, BTreeSet};

use clap::{ArgGroup, Args, Subcommand};
use serde::Serialize;

use crate::engine::mcp::{McpServer, files_with_server, unsupported_agents};
use crate::engine::model::active_harness_set;
use crate::engine::project::{add_mcp_server, read_project, remove_mcp_server};
use crate::engine::sources::Sources;
use crate::error::CliError;
use crate::features::{load_repo_catalog, print_apply_output, require_git_root};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;
use crate::shell::output::{ToTableRow, render_list};

#[derive(Debug, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub command: McpCmd,
}

#[derive(Debug, Subcommand)]
pub enum McpCmd {
    /// List the MCP servers declared for this repository
    List,

    /// Add an MCP server to every selected agent's project config
    #[command(
        alias = "install",
        override_usage = "agent-env mcp add <NAME> --url <URL> [OPTIONS]\n       agent-env mcp add <NAME> [OPTIONS] -- <COMMAND> [ARGS]...",
        group(ArgGroup::new("endpoint").required(true).args(["url", "command"])),
        after_help = "Examples:\n  agent-env mcp add playwright -- npx -y @playwright/mcp@latest\n  agent-env mcp add github --url https://api.githubcopilot.com/mcp/ --bearer-env GITHUB_TOKEN"
    )]
    Add {
        /// Server name
        name: String,

        /// Streamable HTTP endpoint of a remote server
        #[arg(long)]
        url: Option<String>,

        /// Environment variable that holds the bearer token of a remote server
        #[arg(long, value_name = "VAR", requires = "url")]
        bearer_env: Option<String>,

        /// Header whose value comes from an environment variable; repeatable
        #[arg(long, value_name = "HEADER=VAR", requires = "url")]
        header_env: Vec<String>,

        /// Header with a fixed, non-secret value; repeatable
        #[arg(long, value_name = "HEADER=VALUE", requires = "url")]
        header: Vec<String>,

        /// Environment variable to pass through to a local server; repeatable
        #[arg(long, value_name = "VAR", conflicts_with = "url")]
        env_var: Vec<String>,

        /// Environment variable with a fixed, non-secret value for a local server; repeatable
        #[arg(long, value_name = "VAR=VALUE", conflicts_with = "url")]
        env: Vec<String>,

        /// Change a server that is already declared
        #[arg(long)]
        replace: bool,

        /// Skip post-apply Gortex tracking hook
        #[arg(long)]
        no_hooks: bool,

        /// Command that starts a local server, after `--`
        #[arg(last = true, value_name = "COMMAND")]
        command: Vec<String>,
    },

    /// Remove a declared MCP server from every agent's project config
    Remove {
        /// Server name
        name: String,

        /// Skip post-apply Gortex tracking hook
        #[arg(long)]
        no_hooks: bool,
    },
}

#[derive(Serialize)]
struct McpListEntry {
    #[serde(flatten)]
    server: McpServer,
    agents: Vec<String>,
}

impl ToTableRow for McpListEntry {
    fn headers() -> &'static [&'static str] {
        &["SERVER", "AGENTS", "ENDPOINT"]
    }

    fn to_table_row(&self, _tty: bool) -> Vec<String> {
        vec![
            self.server.name.clone(),
            self.agents.join(", "),
            self.server.endpoint(),
        ]
    }

    fn quiet_id(&self) -> &str {
        &self.server.name
    }
}

fn parse_pairs(flag: &str, values: &[String]) -> Result<BTreeMap<String, String>, ShellError> {
    let mut out = BTreeMap::new();
    for raw in values {
        // The value is not echoed: it may be a secret passed by mistake.
        let (key, value) = raw
            .split_once('=')
            .filter(|(key, _)| !key.is_empty())
            .ok_or_else(|| ShellError::usage(format!("{flag} expects <name>=<value>")))?;
        if out.insert(key.to_string(), value.to_string()).is_some() {
            return Err(ShellError::usage(format!("{flag} sets {key} more than once")));
        }
    }
    Ok(out)
}

pub fn run(ctx: &mut ExecutionContext, args: &McpArgs) -> Result<(), CliError> {
    let root = require_git_root()?;
    match &args.command {
        McpCmd::List => {
            let shared = read_project(&root)?.shared;
            let active = active_harness_set(shared.harnesses.as_deref());
            let entries: Vec<McpListEntry> = shared
                .mcp
                .into_iter()
                .map(|server| McpListEntry {
                    agents: active
                        .iter()
                        .filter(|agent| server.works_with(agent))
                        .cloned()
                        .collect(),
                    server,
                })
                .collect();
            if ctx.json {
                ctx.write_json(&entries)?;
                return Ok(());
            }
            render_list(ctx, &entries)?;
        }
        McpCmd::Add {
            name,
            url,
            bearer_env,
            header_env,
            header,
            env_var,
            env,
            replace,
            no_hooks,
            command,
        } => {
            let mut words = command.iter().cloned();
            let server = McpServer {
                name: name.clone(),
                command: words.next(),
                args: words.collect(),
                env: parse_pairs("--env", env)?,
                env_vars: env_var.iter().cloned().collect::<BTreeSet<_>>(),
                url: url.clone(),
                headers: parse_pairs("--header", header)?,
                header_env: parse_pairs("--header-env", header_env)?,
                bearer_env: bearer_env.clone(),
            };
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let out = add_mcp_server(
                &root,
                &catalog,
                server.clone(),
                *replace,
                *no_hooks,
                &mut sources,
            )?;
            print_apply_output(ctx, &out)?;
            let harnesses = read_project(&root)?.shared.harnesses;
            for agent in unsupported_agents(&server, harnesses.as_deref()) {
                ctx.note(&format!(
                    "Not written for {agent}: its project config cannot read environment variables, and AgentEnv does not store secrets."
                ));
            }
        }
        McpCmd::Remove { name, no_hooks } => {
            let mut sources = Sources::default();
            let catalog = load_repo_catalog(&root, &mut sources)?;
            let out = remove_mcp_server(&root, &catalog, name, *no_hooks, &mut sources)?;
            print_apply_output(ctx, &out)?;
            // The removal itself is done, so a broken file of an unselected agent is not an error.
            let kept = files_with_server(&root, name).unwrap_or_default();
            if !kept.is_empty() {
                ctx.note(&format!(
                    "{name} is still in {}: AgentEnv did not write that entry, so it was kept.",
                    kept.join(", ")
                ));
            }
        }
    }
    Ok(())
}
