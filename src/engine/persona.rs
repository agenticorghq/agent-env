//! Per-agent model and tool settings for personas (specialists).
//!
//! Values are native to each agent and keyed by agent name. There is no portable
//! `fast`/`deep` tier or shared tool vocabulary: agents name models and tools differently, and a
//! mapping table inside the binary would go stale between releases.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::model::{ALL_HARNESSES, assert_single_line_safe};
use crate::shell::error::ShellError;

/// Overlay JSON fields owned by this module.
pub const PERSONA_SETTING_FIELDS: [&str; 3] = ["model", "tools", "disallowedTools"];

const ANTIGRAVITY_MODELS: [&str; 3] = ["inherit", "flash", "pro"];

static MODEL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/@\[\]-]{0,127}$").unwrap());
static CLAUDE_TOOL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_-]*\*?(?:\([^()\r\n]+\))?$").unwrap());
static ANTIGRAVITY_TOOL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]*$").unwrap());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonaSettings {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disallowed_tools: BTreeMap<String, Vec<String>>,
}

impl PersonaSettings {
    /// Applies overlay values on top of `self`. A `null` agent entry clears the inherited value.
    pub fn with_overlay(
        mut self,
        raw: &Map<String, Value>,
        label: &str,
    ) -> Result<Self, ShellError> {
        for (agent, value) in agent_entries(raw, "model", label)? {
            match value {
                Value::Null => {
                    self.model.remove(&agent);
                }
                Value::String(model) => {
                    self.model.insert(agent, model);
                }
                _ => {
                    return Err(ShellError::runtime(format!(
                        "{label} model.{agent} must be a string, or null to clear it"
                    )));
                }
            }
        }
        for (field, target) in [
            ("tools", &mut self.tools),
            ("disallowedTools", &mut self.disallowed_tools),
        ] {
            for (agent, value) in agent_entries(raw, field, label)? {
                if value.is_null() {
                    target.remove(&agent);
                    continue;
                }
                let names: Vec<String> = serde_json::from_value(value).map_err(|_| {
                    ShellError::runtime(format!(
                        "{label} {field}.{agent} must be an array of tool names, or null to clear it"
                    ))
                })?;
                target.insert(agent, names);
            }
        }
        self.validate(label)?;
        Ok(self)
    }

    pub fn validate(&self, label: &str) -> Result<(), ShellError> {
        for (agent, model) in &self.model {
            validate_agent(agent, label)?;
            validate_model(agent, model, label)?;
        }
        for (field, map) in [
            ("tools", &self.tools),
            ("disallowedTools", &self.disallowed_tools),
        ] {
            for (agent, names) in map {
                validate_agent(agent, label)?;
                if names.is_empty() {
                    return Err(ShellError::runtime(format!(
                        "{label} {field}.{agent} is empty; use null to clear it"
                    )));
                }
                for name in names {
                    validate_tool(agent, field, name, label)?;
                }
            }
        }
        for (agent, allowed) in &self.tools {
            let denied = self.disallowed_tools.get(agent);
            // `Bash(git log *)` is removed when the bare `Bash` tool is disallowed.
            let is_denied = |name: &String| {
                let bare = name.split('(').next().unwrap_or(name);
                denied.is_some_and(|d| d.iter().any(|n| n == bare))
            };
            if allowed.iter().all(is_denied) {
                return Err(ShellError::runtime(format!(
                    "{label} disallows every tool that tools.{agent} allows"
                )));
            }
        }
        Ok(())
    }

    /// Extra YAML frontmatter lines for a Claude Code subagent, each newline-terminated.
    pub fn claude_frontmatter(&self) -> String {
        let mut out = String::new();
        push_yaml(&mut out, "model", self.model.get("claude"));
        push_yaml(&mut out, "tools", self.tools.get("claude"));
        push_yaml(&mut out, "disallowedTools", self.disallowed_tools.get("claude"));
        out
    }

    /// Extra YAML frontmatter lines for an Antigravity subagent, each newline-terminated.
    pub fn antigravity_frontmatter(&self) -> String {
        let mut out = String::new();
        push_yaml(&mut out, "model", self.model.get("antigravity"));
        push_yaml(&mut out, "tools", self.tools.get("antigravity"));
        out
    }

    /// Extra top-level TOML lines for a Codex custom agent, each newline-terminated.
    pub fn codex_toml(&self) -> String {
        match self.model.get("codex") {
            Some(model) => format!("model = {}\n", json_literal(model)),
            None => String::new(),
        }
    }

    /// `(label, "agent=value; agent=value")` rows for human-readable output.
    pub fn summary(&self) -> Vec<(&'static str, String)> {
        let lists = |map: &BTreeMap<String, Vec<String>>| {
            map.iter()
                .map(|(agent, names)| format!("{agent}={}", names.join(",")))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let models = self
            .model
            .iter()
            .map(|(agent, model)| format!("{agent}={model}"))
            .collect::<Vec<_>>()
            .join("; ");
        [
            ("Model", models),
            ("Tools", lists(&self.tools)),
            ("Disallowed tools", lists(&self.disallowed_tools)),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect()
    }
}

/// Merges setting fields of a stored overlay record with a patch, agent by agent.
/// `null` is kept in the record so that it can also clear a built-in value.
pub fn merge_setting_fields(
    prev: &Map<String, Value>,
    patch: &Map<String, Value>,
    label: &str,
) -> Result<Map<String, Value>, ShellError> {
    let mut out = Map::new();
    for field in PERSONA_SETTING_FIELDS {
        let mut merged = agent_entries(prev, field, label)?;
        merged.extend(agent_entries(patch, field, label)?);
        if !merged.is_empty() {
            out.insert(field.to_string(), Value::Object(merged.into_iter().collect()));
        }
    }
    Ok(out)
}

fn agent_entries(
    raw: &Map<String, Value>,
    field: &str,
    label: &str,
) -> Result<BTreeMap<String, Value>, ShellError> {
    let Some(value) = raw.get(field) else {
        return Ok(BTreeMap::new());
    };
    let obj = value.as_object().ok_or_else(|| {
        ShellError::runtime(format!(
            "{label} {field} must be an object keyed by agent ({})",
            ALL_HARNESSES.join(", ")
        ))
    })?;
    let mut out = BTreeMap::new();
    for (key, value) in obj {
        let agent = if key == "agy" { "antigravity" } else { key };
        validate_agent(agent, label)?;
        if out.insert(agent.to_string(), value.clone()).is_some() {
            return Err(ShellError::runtime(format!(
                "{label} {field} sets {agent} more than once"
            )));
        }
    }
    Ok(out)
}

fn validate_agent(agent: &str, label: &str) -> Result<(), ShellError> {
    if ALL_HARNESSES.contains(&agent) {
        return Ok(());
    }
    Err(ShellError::runtime(format!(
        "{label} has settings for unknown agent '{agent}'; expected one of: {}",
        ALL_HARNESSES.join(", ")
    )))
}

fn validate_model(agent: &str, model: &str, label: &str) -> Result<(), ShellError> {
    if !MODEL_RE.is_match(model) {
        return Err(ShellError::runtime(format!(
            "{label} model.{agent} is not a valid model name: '{model}'"
        )));
    }
    if agent == "antigravity" && !ANTIGRAVITY_MODELS.contains(&model) {
        return Err(ShellError::runtime(format!(
            "{label} model.antigravity must be one of: {} (got '{model}')",
            ANTIGRAVITY_MODELS.join(", ")
        )));
    }
    if agent == "codex" && model == "inherit" {
        return Err(ShellError::runtime(format!(
            "{label} model.codex cannot be 'inherit'; leave it unset to use the session's model"
        )));
    }
    Ok(())
}

fn validate_tool(agent: &str, field: &str, name: &str, label: &str) -> Result<(), ShellError> {
    let valid = match (agent, field) {
        ("claude", _) => CLAUDE_TOOL_RE.is_match(name),
        ("antigravity", "tools") => ANTIGRAVITY_TOOL_RE.is_match(name),
        _ => {
            return Err(ShellError::runtime(format!(
                "{label} {field}.{agent} is not supported: {agent} personas cannot set it"
            )));
        }
    };
    if !valid {
        return Err(ShellError::runtime(format!(
            "{label} {field}.{agent} has an invalid tool name: '{name}'"
        )));
    }
    if field == "disallowedTools" && name.contains('(') {
        return Err(ShellError::runtime(format!(
            "{label} disallowedTools.{agent} entry '{name}' would remove the whole tool; list the bare tool name"
        )));
    }
    assert_single_line_safe(name, &format!("{label} {field}.{agent}"))
}

/// JSON strings and arrays are valid YAML flow values and valid TOML basic strings.
fn json_literal<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("strings and string lists always serialize")
}

fn push_yaml<T: Serialize>(out: &mut String, key: &str, value: Option<&T>) {
    if let Some(value) = value {
        out.push_str(&format!("{key}: {}\n", json_literal(value)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn overlay(base: PersonaSettings, raw: Value) -> Result<PersonaSettings, ShellError> {
        base.with_overlay(raw.as_object().unwrap(), "specialist x")
    }

    #[test]
    fn renders_native_fields_per_agent() {
        let s = overlay(
            PersonaSettings::default(),
            json!({
                "model": {"claude": "sonnet", "codex": "gpt-x", "agy": "pro"},
                "tools": {"claude": ["Read", "Bash(git log *)", "mcp__github__*"], "antigravity": ["read_file"]},
                "disallowedTools": {"claude": ["Edit"]}
            }),
        )
        .unwrap();
        assert_eq!(
            s.claude_frontmatter(),
            "model: \"sonnet\"\ntools: [\"Read\",\"Bash(git log *)\",\"mcp__github__*\"]\ndisallowedTools: [\"Edit\"]\n"
        );
        assert_eq!(
            s.antigravity_frontmatter(),
            "model: \"pro\"\ntools: [\"read_file\"]\n"
        );
        assert_eq!(s.codex_toml(), "model = \"gpt-x\"\n");
    }

    #[test]
    fn overlay_replaces_per_agent_and_null_clears() {
        let base = overlay(
            PersonaSettings::default(),
            json!({"model": {"claude": "opus", "codex": "gpt-x"}, "disallowedTools": {"claude": ["Edit"]}}),
        )
        .unwrap();
        let next = overlay(
            base,
            json!({"model": {"claude": "haiku"}, "disallowedTools": {"claude": null}}),
        )
        .unwrap();
        assert_eq!(next.model["claude"], "haiku");
        assert_eq!(next.model["codex"], "gpt-x");
        assert!(next.disallowed_tools.is_empty());
    }

    #[test]
    fn rejects_settings_an_agent_would_ignore_or_choke_on() {
        for (raw, expected) in [
            (json!({"model": "sonnet"}), "must be an object keyed by agent"),
            (json!({"model": {"cluade": "sonnet"}}), "unknown agent 'cluade'"),
            (json!({"model": {"claude": "a\nb"}}), "not a valid model name"),
            (json!({"model": {"antigravity": "sonnet"}}), "inherit, flash, pro"),
            (json!({"model": {"codex": "inherit"}}), "leave it unset"),
            (json!({"model": {"agy": "pro", "antigravity": "pro"}}), "more than once"),
            (json!({"tools": {"codex": ["shell"]}}), "not supported"),
            (json!({"tools": {"claude": []}}), "use null to clear"),
            (json!({"tools": {"claude": "Read"}}), "must be an array"),
            (json!({"tools": {"claude": ["Read, Edit"]}}), "invalid tool name"),
            (json!({"tools": {"antigravity": ["Read"]}}), "invalid tool name"),
            (json!({"disallowedTools": {"antigravity": ["edit_file"]}}), "not supported"),
            (json!({"disallowedTools": {"claude": ["Bash(rm *)"]}}), "whole tool"),
            (
                json!({
                    "tools": {"claude": ["Read", "Bash(git log *)"]},
                    "disallowedTools": {"claude": ["Bash", "Read"]}
                }),
                "disallows every tool",
            ),
        ] {
            let err = overlay(PersonaSettings::default(), raw.clone())
                .expect_err(&format!("{raw} must be rejected"))
                .to_string();
            assert!(err.contains(expected), "{raw}: {err}");
        }
    }
}
