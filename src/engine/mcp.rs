//! Project MCP servers: one portable declaration, translated to each agent's own config file.
//!
//! These files usually hold hand-written settings too, so AgentEnv owns single server entries
//! rather than whole files. A declaration names environment variables instead of holding secrets,
//! because everything written here is committed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use toml_edit::{DocumentMut, InlineTable, Item, Table};

use crate::engine::conflicts::Resolution;
use crate::engine::model::{active_harness_set, assert_no_control_chars, stable_key, validate_id};
use crate::engine::render::{Lock, Receipt, ReconcileResult};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{
    Op, Snapshot, SnapshotEntry, file_snap, format_json_pretty, parse_json_file, same_snap,
    snap_bytes, snapshot,
};

/// Receipt kind for a file in which only the listed server entries are managed.
pub const MCP_RECEIPT_KIND: &str = "mcp";

/// Names that Claude Code skips in project config.
const CLAUDE_RESERVED_NAMES: [&str; 3] = ["workspace", "claude-in-chrome", "computer-use"];

/// Keys that AgentEnv writes. Others in the same entry belong to the user or the agent: Codex, for
/// example, saves "always allow" tool approvals there.
const MANAGED_KEYS: [&str; 11] = [
    "type",
    "command",
    "args",
    "env",
    "env_vars",
    "url",
    "serverUrl",
    "headers",
    "bearer_token_env_var",
    "http_headers",
    "env_http_headers",
];

static ENV_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
static HEADER_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").unwrap());
static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[^/?#\s@]+(?:[/?#]\S*)?$").unwrap());
static ASSIGNMENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z_][A-Za-z0-9_-]*)=.").unwrap());
static HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z][A-Za-z0-9-]*):\s*\S").unwrap());
/// Well-known credential shapes. Best effort: most secrets have no recognizable form.
static CREDENTIAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^A-Za-z0-9])(?:gh[pousr]_|github_pat_|glpat-|sk-(?:ant|proj|svcacct)-|sk-[A-Za-z0-9_]{16}|xox[abeprs]-|AKIA[0-9A-Z]{12}|AIza[A-Za-z0-9_-]{20}|(?i:bearer)\s+\S)",
    )
    .unwrap()
});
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

/// What AgentEnv recorded about one server entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpEntryReceipt {
    pub hash: String,
    /// False for an entry that already existed with the same meaning.
    pub owned: bool,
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
        if CLAUDE_RESERVED_NAMES.contains(&self.name.as_str()) {
            return Err(ShellError::runtime(format!(
                "Claude Code reserves the MCP server name {}; choose another",
                self.name
            )));
        }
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
            if CREDENTIAL_RE.is_match(text) {
                return fail(
                    "a value looks like a credential, and this file is committed; keep it in an environment variable and pass its name"
                        .to_string(),
                );
            }
            if let Some(key) = secret_query_key(text) {
                return fail(format!(
                    "'{key}' in a URL looks like a secret, and this file is committed; send it in a header with --header-env, or pass it with --env-var"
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
            let flag = arg.strip_prefix("--");
            let plain = match flag {
                Some(flag) => flag.split_once('=').map_or("", |(_, value)| value),
                None => arg,
            };
            if let Some(name) = secret_in_argument(plain) {
                return fail(format!(
                    "the value of {name} looks like a secret, and this file is committed; pass it with --env-var"
                ));
            }
            let Some(flag) = flag else {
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
        if let Some(name) = self.headers.keys().find(|k| is_secret_header(k)) {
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
    ["token", "secret", "pass", "credential", "credentials", "key", "pat"].contains(&last)
        // A bare PWD is the working directory.
        || (last == "pwd" && last != lower)
        || ["password", "passwd", "apikey", "accesstoken", "authtoken", "clientsecret"]
            .iter()
            .any(|s| last.ends_with(s))
}

/// Name of a secret in a `NAME=value` or `Header: value` argument.
fn secret_in_argument(arg: &str) -> Option<&str> {
    let name = |re: &Regex| Some(re.captures(arg)?.get(1)?.as_str());
    name(&ASSIGNMENT_RE)
        .filter(|n| names_a_secret(n))
        .or_else(|| name(&HEADER_RE).filter(|n| is_secret_header(n)))
}

fn is_secret_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    names_a_secret(name)
        || lower.ends_with("authorization")
        || ["auth", "cookie"].contains(&lower.rsplit('-').next().unwrap_or_default())
}

/// First query parameter with a secret-looking name, in any URL inside `text`.
fn secret_query_key(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once("://")?;
    let (_, query) = rest.split_once('?')?;
    query
        .split(['&', '#'])
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, _)| key)
        .find(|key| names_a_secret(key))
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

/// Agent config files that contain a server with this name.
pub fn files_with_server(root: &Path, name: &str) -> Result<Vec<&'static str>, ShellError> {
    let mut found = Vec::new();
    for target in &TARGETS {
        let snap = snapshot(root, target.path)?;
        if snap.is_some()
            && Doc::parse(target.path, &read_text(target.path, &snap)?)?.get(name).is_some()
        {
            found.push(target.path);
        }
    }
    Ok(found)
}

/// A server name, or `mcpServers` itself, that a JSON config has twice, as a branch merge can leave it.
fn repeated_server(text: &str) -> Option<String> {
    struct Keys {
        inner: bool,
        repeated: Option<String>,
    }
    impl<'de> DeserializeSeed<'de> for &mut Keys {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<(), D::Error> {
            input.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for &mut Keys {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = BTreeSet::new();
            while let Some(key) = map.next_key::<String>()? {
                let is_servers = !self.inner && key == "mcpServers";
                if (self.inner || is_servers) && !seen.insert(key.clone()) {
                    self.repeated.get_or_insert(key);
                }
                if is_servers {
                    self.inner = true;
                    map.next_value_seed(&mut *self)?;
                    self.inner = false;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    let mut keys = Keys { inner: false, repeated: None };
    // Anything malformed is reported by the parser proper.
    let _ = keys.deserialize(&mut serde_json::Deserializer::from_str(text));
    keys.repeated
}

enum Doc {
    Json(Map<String, Value>),
    Toml(Box<DocumentMut>),
}

impl Doc {
    fn parse(path: &str, text: &str) -> Result<Self, ShellError> {
        let invalid = |what: &str| {
            ShellError::runtime_with_help(
                format!("Cannot read {path}: {what}"),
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
        // The parser would drop all but the last one.
        if let Some(name) = repeated_server(text) {
            let (message, help) = if name == "mcpServers" {
                (format!("{path} has mcpServers more than once"), "Combine them into one")
            } else {
                let message = format!("{path} has more than one MCP server named {name}");
                (message, "Rename or remove one of them")
            };
            return Err(ShellError::runtime_with_help(
                message,
                format!("{help}, then run the command again"),
            ));
        }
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

    /// Writes the managed keys of an entry and leaves its other keys alone.
    fn set(&mut self, name: &str, entry: &Value) {
        let wanted = entry.as_object().into_iter().flatten();
        let stale = MANAGED_KEYS.iter().filter(|k| entry.get(**k).is_none());
        match self {
            Self::Json(root) => {
                let servers = root.entry("mcpServers").or_insert_with(|| json!({}));
                let slot = &mut servers[name];
                if !slot.is_object() {
                    *slot = json!({});
                }
                if let Some(slot) = slot.as_object_mut() {
                    stale.for_each(|key| {
                        slot.shift_remove(*key);
                    });
                    slot.extend(wanted.map(|(k, v)| (k.clone(), v.clone())));
                }
            }
            Self::Toml(doc) => {
                let servers = doc.entry("mcp_servers").or_insert_with(|| {
                    let mut table = Table::new();
                    table.set_implicit(true);
                    Item::Table(table)
                });
                let Some(servers) = servers.as_table_like_mut() else {
                    return;
                };
                if !servers.get(name).is_some_and(Item::is_table_like) {
                    servers.insert(name, Item::Table(Table::new()));
                }
                if let Some(slot) = servers.get_mut(name).and_then(Item::as_table_like_mut) {
                    stale.for_each(|key| {
                        slot.remove(key);
                    });
                    for (key, value) in wanted {
                        let mut next = json_to_toml(value);
                        match slot.get_mut(key) {
                            Some(item) if toml_to_json(item) == *value => {}
                            Some(Item::Value(old)) => {
                                *next.decor_mut() = old.decor().clone();
                                *old = next;
                            }
                            _ => {
                                slot.remove(key);
                                slot.insert(key, Item::Value(next));
                            }
                        }
                    }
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

    /// Removes an entry and returns the lines with comments that went with it.
    fn remove_with_comments(&mut self, name: &str) -> Vec<String> {
        let commented = |doc: &Self| -> Vec<String> {
            let Self::Toml(doc) = doc else { return Vec::new() };
            doc.to_string().lines().filter(|l| l.contains('#')).map(str::to_string).collect()
        };
        let mut lost = commented(self);
        self.remove(name);
        for line in commented(self) {
            if let Some(i) = lost.iter().position(|l| *l == line) {
                lost.remove(i);
            }
        }
        lost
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

/// The managed part of an entry, with equivalent spellings made equal.
fn managed_part(path: &str, entry: &Value) -> Value {
    let Some(entry) = entry.as_object() else {
        return entry.clone();
    };
    let is_empty = |v: &Value| {
        v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(Map::is_empty)
    };
    let mut out: Map<String, Value> = entry
        .iter()
        .filter(|(k, v)| MANAGED_KEYS.contains(&k.as_str()) && !is_empty(v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let transport = match out.get("type").and_then(Value::as_str) {
        Some("local") => Some("stdio"),
        Some("streamable-http") => Some("http"),
        None if !out.contains_key("type") && out.contains_key("command") => Some("stdio"),
        // Claude Code needs the type of a remote server; Cursor does not.
        None if !out.contains_key("type") && path == ".cursor/mcp.json" => Some("http"),
        _ => None,
    };
    if let Some(transport) = transport {
        out.insert("type".into(), json!(transport));
    }
    Value::Object(out)
}

fn entry_hash(path: &str, entry: &Value) -> Result<String, ShellError> {
    stable_key(&managed_part(path, entry))
}

/// Hash of the listed entries as they are in the file, or `None` when none of them is there.
fn combined_hash<'a>(
    path: &str,
    doc: &Doc,
    names: impl Iterator<Item = &'a String>,
) -> Result<Option<String>, ShellError> {
    let mut found = BTreeMap::new();
    for name in names {
        if let Some(entry) = doc.get(name) {
            found.insert(name, entry_hash(path, &entry)?);
        }
    }
    if found.is_empty() {
        return Ok(None);
    }
    stable_key(&found).map(Some)
}

fn read_text(path: &str, snap: &Snapshot) -> Result<String, ShellError> {
    match snap {
        None => Ok(String::new()),
        Some(SnapshotEntry::File { .. }) => String::from_utf8(snap_bytes(snap)?)
            .map_err(|_| ShellError::runtime(format!("Cannot read {path}: it is not UTF-8 text"))),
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
    combined_hash(path, &doc, receipt.entries.iter().flat_map(BTreeMap::keys))
}

/// A config file in which Git left a conflict, as our side has it, when nothing would be lost: apart
/// from servers that AgentEnv wrote, which are written again anyway, the sides must be the same.
pub fn settle_mcp_conflict(
    path: &str,
    [ours, theirs]: &[String; 2],
    records: &[&Receipt],
) -> Option<String> {
    let (mut left, mut right) = (Doc::parse(path, ours).ok()?, Doc::parse(path, theirs).ok()?);
    for (name, known) in records.iter().filter_map(|r| r.entries.as_ref()).flatten() {
        let written = |doc: &Doc| {
            doc.get(name)
                .filter(|e| known.owned && entry_hash(path, e).is_ok_and(|h| h == known.hash))
        };
        let (in_ours, in_theirs) = (written(&left), written(&right));
        let our_comments = if in_ours.is_some() { left.remove_with_comments(name) } else { Vec::new() };
        if let Some(entry) = &in_theirs {
            // What the user added to their entry has to be in ours as well.
            let is_plain = entry
                .as_object()
                .is_some_and(|e| e.keys().all(|k| MANAGED_KEYS.contains(&k.as_str())));
            if !is_plain && in_ours.as_ref() != Some(entry) {
                return None;
            }
            if right.remove_with_comments(name).iter().any(|c| !our_comments.contains(c)) {
                return None;
            }
        }
    }
    let rest = |mut doc: Doc| -> Option<String> {
        if doc.is_empty() {
            return Some(String::new());
        }
        if let Doc::Json(root) = &mut doc
            && root.get("mcpServers").and_then(Value::as_object).is_some_and(Map::is_empty)
        {
            root.shift_remove("mcpServers");
        }
        Some(doc.render().ok()?.trim().to_string())
    };
    (rest(left)? == rest(right)?).then(|| ours.clone())
}

/// Combine what the sides of a merge recorded for a config file. `committed` holds each side's file
/// and record: a server that a side has and did not record as AgentEnv's is the user's. `elsewhere` holds
/// the records of every config file: Git can move a server along when it takes a file for renamed.
pub fn merge_mcp_receipts(
    path: &str,
    text: &str,
    records: &[&Receipt],
    committed: &[(Snapshot, Option<&Receipt>)],
    elsewhere: &[(&str, &Receipt)],
) -> Result<Receipt, ShellError> {
    let doc = Doc::parse(path, text)?;
    let mut entries: BTreeMap<String, McpEntryReceipt> = BTreeMap::new();
    for (name, known) in records.iter().filter_map(|r| r.entries.as_ref()).flatten() {
        let found = doc.get(name).map(|e| entry_hash(path, &e)).transpose()?;
        let slot = entries.entry(name.clone()).or_insert_with(|| known.clone());
        let owned = slot.owned || known.owned;
        if found.as_ref() == Some(&known.hash) {
            *slot = known.clone();
        }
        slot.owned = owned;
    }
    for (origin, record) in elsewhere.iter().filter(|(origin, _)| *origin != path) {
        for (name, known) in record.entries.iter().flatten().filter(|(_, known)| known.owned) {
            if let Some(found) = doc.get(name)
                && !entries.contains_key(name)
                && entry_hash(origin, &found)? == known.hash
            {
                let hash = entry_hash(path, &found)?;
                entries.insert(name.clone(), McpEntryReceipt { hash, owned: true });
            }
        }
    }
    for (content, record) in committed {
        // History cannot be repaired. What a broken version had is unknown, so only its record counts.
        let theirs = read_text(path, content).and_then(|text| Doc::parse(path, &text)).ok();
        for (name, slot) in &mut entries {
            let recorded = record.and_then(|r| r.entries.as_ref()?.get(name)).is_some_and(|e| e.owned);
            slot.owned &= recorded || theirs.as_ref().is_some_and(|doc| doc.get(name).is_none());
        }
    }
    let mut receipt = records[0].clone();
    receipt.owned = entries.values().any(|e| e.owned);
    receipt.created = Some(
        records.iter().any(|r| r.created == Some(true))
            && committed.iter().all(|(content, record)| content.is_none() || record.is_some()),
    );
    receipt.entries = Some(entries);
    Ok(receipt)
}

pub fn reconcile_mcp(
    root: &Path,
    servers: &[McpServer],
    harnesses: Option<&[String]>,
    old: &Lock,
    resolution: &Resolution,
) -> Result<ReconcileResult, ShellError> {
    let active = active_harness_set(harnesses);
    let mut result = ReconcileResult::default();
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
        let merged = resolution.merged_text(path);
        let text = match merged {
            Some(text) => text.to_string(),
            None => read_text(path, &before)?,
        };
        let mut doc = Doc::parse(path, &text)?;
        let no_entries = BTreeMap::new();
        let prior = previous.and_then(|r| r.entries.as_ref()).unwrap_or(&no_entries);
        let edited = |name: &str| {
            ShellError::runtime_with_help(
                format!("Managed resource modified outside AgentEnv: {path} (MCP server {name})"),
                format!("Undo the edit, or delete the {name} entry, then run the command again"),
            )
        };

        let mut changed = merged.is_some();
        if changed {
            result.replaced.push(path.to_string());
        }
        let mut entries = BTreeMap::new();
        for (name, entry) in &desired {
            let hash = entry_hash(path, entry)?;
            let known = prior.get(*name);
            let owned = match doc.get(name) {
                Some(found) => {
                    let found = entry_hash(path, &found)?;
                    let was_owned = known.is_some_and(|k| k.owned);
                    if found != hash {
                        match known {
                            Some(k) if k.hash != found => return Err(edited(name)),
                            Some(k) if k.owned => {}
                            _ => {
                                return Err(ShellError::runtime_with_help(
                                    format!("{path} already has a different MCP server named {name}"),
                                    "AgentEnv did not write that entry. Rename or remove it, or choose another name",
                                ));
                            }
                        }
                        doc.set(name, entry);
                        changed = true;
                    }
                    was_owned
                }
                None => {
                    doc.set(name, entry);
                    changed = true;
                    true
                }
            };
            entries.insert((*name).to_string(), McpEntryReceipt { hash, owned });
        }
        for (name, known) in prior {
            if !known.owned || desired.contains_key(name.as_str()) {
                continue;
            }
            if let Some(found) = doc.get(name) {
                if entry_hash(path, &found)? != known.hash {
                    return Err(edited(name));
                }
                doc.remove(name);
                changed = true;
            }
        }

        let created =
            before.is_none() || previous.is_some_and(|r| r.created == Some(true));
        if let Some(hash) = combined_hash(path, &doc, entries.keys())? {
            result.records.insert(
                path.to_string(),
                Receipt {
                    hash,
                    owned: entries.values().any(|e| e.owned),
                    kind: MCP_RECEIPT_KIND.to_string(),
                    bundle: None,
                    created: Some(created),
                    entries: Some(entries),
                    kept: None,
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
            let mut rendered = doc.render()?.replace("\r\n", "\n");
            if text.contains("\r\n") {
                rendered = rendered.replace('\n', "\r\n");
            }
            file_snap(rendered.as_bytes(), mode)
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
