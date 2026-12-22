//! Project MCP servers: one portable declaration, translated to each agent's own config file.
//!
//! These files usually hold hand-written settings too, so AgentEnv owns single server entries
//! rather than whole files. A declaration names environment variables instead of holding secrets,
//! because everything written here is committed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use toml_edit::{DocumentMut, InlineTable, Item, Table};

use crate::engine::model::{active_harness_set, assert_no_control_chars, stable_key, validate_id};
use crate::engine::render::{Lock, Receipt, ReconcileResult};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{
    Op, Snapshot, SnapshotEntry, file_snap, format_json_pretty, parse_json_file, same_snap,
    snap_text, snapshot,
};

/// Receipt kind for a file in which only the listed server entries are managed.
pub const MCP_RECEIPT_KIND: &str = "mcp";

static ENV_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static HEADER_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").unwrap());
static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^/?#\s@]+(?:[/?#]\S*)?$").unwrap());
static URL_PASSWORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"://[^/\s:@]*:[^/\s@]+@").unwrap());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Variables passed through from the environment that starts the agent.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub env_vars: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Header name to the environment variable that holds its value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub header_env: BTreeMap<String, String>,
    /// Environment variable that holds the bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_env: Option<String>,
}

impl McpServer {
    pub fn reads_environment(&self) -> bool {
        !self.env_vars.is_empty() || !self.header_env.is_empty() || self.bearer_env.is_some()
    }

    /// Whether the agent's project config can express this server without storing a secret.
    pub fn works_with(&self, agent: &str) -> bool {
        agent != "antigravity" || !self.reads_environment()
    }

    pub fn endpoint(&self) -> String {
        match (&self.url, &self.command) {
            (Some(url), _) => url.clone(),
            (None, Some(command)) => std::iter::once(command)
                .chain(&self.args)
                .cloned()
                .collect::<Vec<_>>()
                .join(" "),
            (None, None) => String::new(),
        }
    }

    pub fn validate(&self) -> Result<(), ShellError> {
        validate_id(&self.name)?;
        let fail = |detail: String| {
            Err(ShellError::runtime(format!(
                "MCP server {}: {detail}",
                self.name
            )))
        };
        match (&self.command, &self.url) {
            (Some(command), None) => {
                if command.trim().is_empty() {
                    return fail("the command is empty".to_string());
                }
                if !self.headers.is_empty()
                    || !self.header_env.is_empty()
                    || self.bearer_env.is_some()
                {
                    return fail("headers need a URL, not a command".to_string());
                }
            }
            (None, Some(url)) => {
                if !self.args.is_empty() || !self.env.is_empty() || !self.env_vars.is_empty() {
                    return fail("arguments and environment need a command, not a URL".to_string());
                }
                if !URL_RE.is_match(url) {
                    return fail(
                        "the URL must be http:// or https:// and must not contain credentials"
                            .to_string(),
                    );
                }
                let query = url.split_once('?').map_or("", |(_, q)| q);
                let query = query.split('#').next().unwrap_or_default();
                for pair in query.split('&') {
                    let key = pair.split('=').next().unwrap_or_default();
                    if names_a_secret(key) {
                        return fail(format!(
                            "'{key}' in the URL looks like a secret, and this file is committed; send it in a header with --header-env"
                        ));
                    }
                }
            }
            _ => return fail("needs either a command or a URL".to_string()),
        }

        let literals = self
            .command
            .iter()
            .chain(&self.args)
            .chain(&self.url)
            .chain(self.env.values())
            .chain(self.headers.values());
        for text in literals {
            assert_no_control_chars(text, &format!("MCP server {}", self.name))?;
            if text.contains(['\r', '\n']) {
                return fail("values must be on one line".to_string());
            }
            if text.contains("${") {
                return fail(format!(
                    "'{text}' uses ${{...}}, which not every agent expands; name the variable with --env-var, --header-env or --bearer-env"
                ));
            }
            if URL_PASSWORD_RE.is_match(text) {
                return fail(
                    "a value contains a URL with a password, and this file is committed; pass it with --env-var"
                        .to_string(),
                );
            }
        }
        for (i, arg) in self.args.iter().enumerate() {
            let Some(flag) = arg.strip_prefix("--") else {
                continue;
            };
            let (flag, has_value) = match flag.split_once('=') {
                Some((flag, value)) => (flag, !value.is_empty()),
                None => (
                    flag,
                    self.args.get(i + 1).is_some_and(|next| !next.starts_with('-')),
                ),
            };
            if has_value && names_a_secret(flag) {
                return fail(format!(
                    "'--{flag}' looks like a secret, and this file is committed; pass it with --env-var"
                ));
            }
        }

        for name in self.env.keys().chain(&self.env_vars) {
            if !ENV_NAME_RE.is_match(name) {
                return fail(format!("'{name}' is not a valid environment variable name"));
            }
        }
        for name in self.header_env.values().chain(&self.bearer_env) {
            if !ENV_NAME_RE.is_match(name) {
                return fail(format!("'{name}' is not a valid environment variable name"));
            }
        }
        if let Some(name) = self.env.keys().find(|k| self.env_vars.contains(*k)) {
            return fail(format!("{name} has both a value and a pass-through"));
        }
        if let Some(name) = self.env.keys().find(|k| names_a_secret(k)) {
            return fail(format!(
                "{name} looks like a secret, and this file is committed; use --env-var {name}"
            ));
        }

        let mut seen = BTreeSet::new();
        if self.bearer_env.is_some() {
            seen.insert("authorization".to_string());
        }
        for name in self.headers.keys().chain(self.header_env.keys()) {
            if !HEADER_NAME_RE.is_match(name) {
                return fail(format!("'{name}' is not a valid header name"));
            }
            if !seen.insert(name.to_ascii_lowercase()) {
                return fail(format!("header {name} is set more than once"));
            }
        }
        if let Some(name) = self.headers.keys().find(|k| {
            names_a_secret(k)
                || ["authorization", "proxy-authorization", "cookie"]
                    .contains(&k.to_ascii_lowercase().as_str())
        }) {
            return fail(format!(
                "header {name} looks like a secret, and this file is committed; use --header-env or --bearer-env"
            ));
        }
        Ok(())
    }

    /// Entry for JSON configs. `reference` writes an environment variable in the agent's syntax.
    fn json_entry(&self, typed: Typed, reference: fn(&str) -> String) -> Value {
        let mut out = Map::new();
        if let Some(url) = &self.url {
            if typed == Typed::Both {
                out.insert("type".into(), json!("http"));
            }
            let key = if typed == Typed::Neither { "serverUrl" } else { "url" };
            out.insert(key.into(), json!(url));
            let mut headers: BTreeMap<&str, String> = BTreeMap::new();
            headers.extend(self.headers.iter().map(|(k, v)| (k.as_str(), v.clone())));
            headers.extend(self.header_env.iter().map(|(k, v)| (k.as_str(), reference(v))));
            if let Some(var) = &self.bearer_env {
                headers.insert("Authorization", format!("Bearer {}", reference(var)));
            }
            if !headers.is_empty() {
                out.insert("headers".into(), json!(headers));
            }
        } else {
            if typed != Typed::Neither {
                out.insert("type".into(), json!("stdio"));
            }
            out.insert("command".into(), json!(self.command));
            if !self.args.is_empty() {
                out.insert("args".into(), json!(self.args));
            }
            let mut env: BTreeMap<&str, String> = BTreeMap::new();
            env.extend(self.env.iter().map(|(k, v)| (k.as_str(), v.clone())));
            env.extend(self.env_vars.iter().map(|v| (v.as_str(), reference(v))));
            if !env.is_empty() {
                out.insert("env".into(), json!(env));
            }
        }
        Value::Object(out)
    }

    fn codex_entry(&self) -> Value {
        let mut out = Map::new();
        if let Some(url) = &self.url {
            out.insert("url".into(), json!(url));
            if let Some(var) = &self.bearer_env {
                out.insert("bearer_token_env_var".into(), json!(var));
            }
            if !self.headers.is_empty() {
                out.insert("http_headers".into(), json!(self.headers));
            }
            if !self.header_env.is_empty() {
                out.insert("env_http_headers".into(), json!(self.header_env));
            }
        } else {
            out.insert("command".into(), json!(self.command));
            if !self.args.is_empty() {
                out.insert("args".into(), json!(self.args));
            }
            if !self.env_vars.is_empty() {
                out.insert("env_vars".into(), json!(self.env_vars));
            }
            if !self.env.is_empty() {
                out.insert("env".into(), json!(self.env));
            }
        }
        Value::Object(out)
    }
}

/// True when the last word of a variable, header or flag name usually labels a secret.
fn names_a_secret(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let last = lower.rsplit(['_', '-', '.']).next().unwrap_or_default();
    ["token", "secret", "password", "passwd", "credential", "credentials", "key"].contains(&last)
        || ["apikey", "accesstoken", "authtoken", "clientsecret"]
            .iter()
            .any(|s| last.ends_with(s))
}

pub fn validate_servers(servers: &[McpServer]) -> Result<(), ShellError> {
    let mut seen = BTreeSet::new();
    for server in servers {
        server.validate()?;
        if !seen.insert(server.name.as_str()) {
            return Err(ShellError::runtime(format!(
                "Duplicate MCP server: {}",
                server.name
            )));
        }
    }
    Ok(())
}

/// Which transports carry a `type` field in a JSON config.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typed {
    Both,
    StdioOnly,
    Neither,
}

struct Target {
    path: &'static str,
    /// Agents that read this file.
    agents: &'static [&'static str],
    entry: fn(&McpServer) -> Value,
}

const TARGETS: [Target; 4] = [
    Target {
        path: ".mcp.json",
        agents: &["claude", "copilot"],
        entry: |s| s.json_entry(Typed::Both, |v| format!("${{{v}}}")),
    },
    Target {
        path: ".codex/config.toml",
        agents: &["codex"],
        entry: McpServer::codex_entry,
    },
    Target {
        path: ".agents/mcp_config.json",
        agents: &["antigravity"],
        // Never reached with a variable: `works_with` excludes those servers.
        entry: |s| s.json_entry(Typed::Neither, str::to_string),
    },
    Target {
        path: ".cursor/mcp.json",
        agents: &["cursor"],
        entry: |s| s.json_entry(Typed::StdioOnly, |v| format!("${{env:{v}}}")),
    },
];

pub fn is_mcp_path(path: &str) -> bool {
    TARGETS.iter().any(|t| t.path == path)
}

/// Agents, out of `harnesses`, whose config cannot hold this server.
pub fn unsupported_agents(server: &McpServer, harnesses: Option<&[String]>) -> Vec<String> {
    active_harness_set(harnesses)
        .into_iter()
        .filter(|agent| !server.works_with(agent))
        .collect()
}

enum Doc {
    Json(Map<String, Value>),
    Toml(Box<DocumentMut>),
}

impl Doc {
    fn parse(path: &str, text: &str) -> Result<Self, ShellError> {
        let invalid = |what: &str| {
            ShellError::runtime_with_help(
                format!("Cannot edit {path}: {what}"),
                "AgentEnv adds servers next to your own entries, so the file must be valid first",
            )
        };
        if path.ends_with(".toml") {
            let doc: DocumentMut = text.parse().map_err(|e| invalid(&format!("{e}")))?;
            if doc.get("mcp_servers").is_some_and(|v| !v.is_table_like()) {
                return Err(invalid("mcp_servers is not a table"));
            }
            return Ok(Self::Toml(Box::new(doc)));
        }
        if text.trim().is_empty() {
            return Ok(Self::Json(Map::new()));
        }
        let value: Value = parse_json_file(text, path).map_err(|e| invalid(&e.to_string()))?;
        let Value::Object(root) = value else {
            return Err(invalid("it is not a JSON object"));
        };
        if root.get("mcpServers").is_some_and(|v| !v.is_object()) {
            return Err(invalid("mcpServers is not an object"));
        }
        Ok(Self::Json(root))
    }

    fn get(&self, name: &str) -> Option<Value> {
        match self {
            Self::Json(root) => root.get("mcpServers")?.get(name).cloned(),
            Self::Toml(doc) => doc
                .get("mcp_servers")?
                .as_table_like()?
                .get(name)
                .map(toml_to_json),
        }
    }

    fn set(&mut self, name: &str, entry: &Value) {
        match self {
            Self::Json(root) => {
                let servers = root.entry("mcpServers").or_insert_with(|| json!({}));
                servers[name] = entry.clone();
            }
            Self::Toml(doc) => {
                let servers = doc.entry("mcp_servers").or_insert_with(|| {
                    let mut table = Table::new();
                    table.set_implicit(true);
                    Item::Table(table)
                });
                let mut table = Table::new();
                for (key, value) in entry.as_object().into_iter().flatten() {
                    table.insert(key, Item::Value(json_to_toml(value)));
                }
                if let Some(servers) = servers.as_table_like_mut() {
                    servers.insert(name, Item::Table(table));
                }
            }
        }
    }

    fn remove(&mut self, name: &str) {
        match self {
            Self::Json(root) => {
                if let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
                    servers.shift_remove(name);
                }
            }
            Self::Toml(doc) => {
                if let Some(servers) = doc
                    .get_mut("mcp_servers")
                    .and_then(Item::as_table_like_mut)
                {
                    servers.remove(name);
                }
            }
        }
    }

    /// Nothing left but an empty server list.
    fn is_empty(&self) -> bool {
        match self {
            Self::Json(root) => root
                .iter()
                .all(|(k, v)| k == "mcpServers" && v.as_object().is_some_and(Map::is_empty)),
            Self::Toml(doc) => {
                doc.iter().all(|(k, v)| {
                    k == "mcp_servers" && v.as_table_like().is_some_and(|t| t.is_empty())
                }) && !doc.to_string().contains('#')
            }
        }
    }

    fn render(&self) -> Result<String, ShellError> {
        match self {
            Self::Json(root) => format_json_pretty(root),
            Self::Toml(doc) => Ok(doc.to_string()),
        }
    }
}

fn json_to_toml(value: &Value) -> toml_edit::Value {
    match value {
        Value::Array(items) => {
            toml_edit::Value::Array(items.iter().map(json_to_toml).collect())
        }
        Value::Object(map) => {
            let mut table = InlineTable::new();
            for (k, v) in map {
                table.insert(k, json_to_toml(v));
            }
            toml_edit::Value::InlineTable(table)
        }
        // Entries hold only strings, lists and maps.
        other => other.as_str().unwrap_or_default().into(),
    }
}

fn toml_to_json(item: &Item) -> Value {
    if let Some(table) = item.as_table_like() {
        return Value::Object(
            table
                .iter()
                .map(|(k, v)| (k.to_string(), toml_to_json(v)))
                .collect(),
        );
    }
    if let Some(array) = item.as_array() {
        return array
            .iter()
            .map(|v| toml_to_json(&Item::Value(v.clone())))
            .collect();
    }
    match item.as_str() {
        Some(text) => json!(text),
        // Other types only need to differ from anything AgentEnv writes, and to be stable.
        None => json!({ "toml": item.to_string().trim() }),
    }
}

fn entries_hash(doc: &Doc, names: &BTreeMap<String, bool>) -> Result<Option<String>, ShellError> {
    let found: BTreeMap<&String, Value> = names
        .keys()
        .filter_map(|name| doc.get(name).map(|v| (name, v)))
        .collect();
    if found.is_empty() {
        return Ok(None);
    }
    stable_key(&found).map(Some)
}

fn read_text(path: &str, snap: &Snapshot) -> Result<String, ShellError> {
    match snap {
        None => Ok(String::new()),
        Some(SnapshotEntry::File { .. }) => snap_text(snap),
        Some(_) => Err(ShellError::runtime(format!(
            "MCP config is not a regular file: {path}"
        ))),
    }
}

/// Current hash of the managed entries in `path`, or `None` when none of them is there.
pub fn mcp_receipt_actual(
    path: &str,
    snap: &Snapshot,
    receipt: &Receipt,
) -> Result<Option<String>, ShellError> {
    let doc = Doc::parse(path, &read_text(path, snap)?)?;
    entries_hash(&doc, receipt.entries.as_ref().unwrap_or(&BTreeMap::new()))
}

pub fn reconcile_mcp(
    root: &Path,
    servers: &[McpServer],
    harnesses: Option<&[String]>,
    old: &Lock,
) -> Result<ReconcileResult, ShellError> {
    let active = active_harness_set(harnesses);
    let mut result = ReconcileResult {
        records: BTreeMap::new(),
        operations: Vec::new(),
        observations: BTreeMap::new(),
    };
    for target in &TARGETS {
        let path = target.path;
        let previous = old.files.get(path);
        let readers: Vec<&str> = target
            .agents
            .iter()
            .copied()
            .filter(|a| active.contains(*a))
            .collect();
        let desired: BTreeMap<&str, Value> = servers
            .iter()
            .filter(|s| readers.iter().any(|a| s.works_with(a)))
            .map(|s| (s.name.as_str(), (target.entry)(s)))
            .collect();
        if desired.is_empty() && previous.is_none() {
            continue;
        }

        let before = snapshot(root, path)?;
        result.observations.insert(path.to_string(), before.clone());
        let mut doc = Doc::parse(path, &read_text(path, &before)?)?;
        let no_entries = BTreeMap::new();
        let prior = previous.and_then(|r| r.entries.as_ref()).unwrap_or(&no_entries);
        if let Some(receipt) = previous
            && entries_hash(&doc, prior)?.is_some_and(|hash| hash != receipt.hash)
        {
            return Err(ShellError::runtime(format!(
                "Managed resource modified outside AgentEnv: {path}"
            )));
        }

        let mut changed = false;
        let mut entries = BTreeMap::new();
        for (name, entry) in &desired {
            let was_owned = prior.get(*name) == Some(&true);
            let owned = match doc.get(name) {
                Some(found) if found == *entry => was_owned,
                Some(_) if !was_owned => {
                    return Err(ShellError::runtime_with_help(
                        format!("{path} already has a different MCP server named {name}"),
                        "AgentEnv did not write that entry. Rename or remove it, or choose another name",
                    ));
                }
                _ => {
                    doc.set(name, entry);
                    changed = true;
                    true
                }
            };
            entries.insert((*name).to_string(), owned);
        }
        for (name, owned) in prior {
            if *owned && !desired.contains_key(name.as_str()) && doc.get(name).is_some() {
                doc.remove(name);
                changed = true;
            }
        }

        let created =
            before.is_none() || previous.is_some_and(|r| r.created == Some(true));
        if let Some(hash) = entries_hash(&doc, &entries)? {
            result.records.insert(
                path.to_string(),
                Receipt {
                    hash,
                    owned: entries.values().any(|owned| *owned),
                    kind: MCP_RECEIPT_KIND.to_string(),
                    bundle: None,
                    created: Some(created),
                    entries: Some(entries),
                },
            );
        }
        if !changed {
            continue;
        }
        let after = if created && doc.is_empty() {
            None
        } else {
            let mode = match &before {
                Some(SnapshotEntry::File { mode, .. }) => *mode,
                _ => 0o644,
            };
            file_snap(doc.render()?.as_bytes(), mode)
        };
        if !same_snap(&before, &after) {
            result.operations.push(Op {
                path: path.to_string(),
                before,
                after,
            });
        }
    }
    Ok(result)
}
