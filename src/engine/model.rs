use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::git_source::validate_ref;
use crate::engine::mcp::{McpServer, validate_servers};
use crate::engine::persona::PersonaSettings;
use crate::engine::shared_catalog::SharedContext;
pub use crate::engine::git_source::validate_source;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{sha256_hex, validate_relative};

pub const ALL_HARNESSES: [&str; 5] = ["claude", "codex", "antigravity", "cursor", "copilot"];

/// Agents configured when nothing is selected. This set is frozen: an absent `harnesses` field in
/// committed manifests and locks means exactly these, so agents added later are opt-in.
pub const DEFAULT_HARNESSES: [&str; 3] = ["claude", "codex", "antigravity"];

static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,95}$").unwrap());
static COMP_SEG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-][A-Za-z0-9_.-]*$").unwrap());
static REV_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$").unwrap());
static CONTROL_CHARS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]").unwrap());
static MARKER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<!--\s*agent-env:(?:begin|end)\s*-->").unwrap());
static FORMULA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_.@+/-]*$").unwrap());
static FRONTMATTER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^---\r?\n(.*?)\r?\n---(?:\r?\n|$)").unwrap());
static FM_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)^name:\s*['"]?([a-z0-9_-]+)['"]?\s*$"#).unwrap());

pub static MANAGED_REPO_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*/)*)(?:\.agents/(?:skills|library|agents|plugins|\.local)/.+|\.claude/(?:skills|agents)/.+|\.codex/agents/.+|\.cursor/agents/.+|\.github/agents/.+\.agent\.md|AGENTS\.md|CLAUDE\.md)$|^(?:\.mcp\.json|\.cursor/mcp\.json|\.codex/config\.toml|\.agents/mcp_config\.json|\.agents/catalog\.json)$").unwrap()
});
pub static MANAGED_HOME_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\.agents/skills/.+|\.claude/(?:skills/.+|CLAUDE\.md)|\.codex/AGENTS\.md|\.copilot/copilot-instructions\.md|\.gemini/(?:GEMINI\.md|config/skills/.+|config/plugins/.+|antigravity-cli/skills/.+)|\.agent-env/library/.+)$").unwrap()
});

const FORBIDDEN_PROTO_KEYS: [&str; 9] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSource {
    pub repo: String,
    pub revision: String,
    pub path: String,
    /// Branch or tag that `skill update` follows (default branch when absent). A full commit SHA
    /// keeps the skill on that commit.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
}

impl GitSource {
    pub fn validate(&self) -> Result<(), ShellError> {
        validate_source(&self.repo)?;
        validate_revision(&self.revision)?;
        validate_relative(&self.path, true)?;
        if let Some(r) = &self.git_ref {
            validate_ref(r)?;
        }
        Ok(())
    }

    /// Same content, whatever branch or tag each one follows.
    pub fn same_content(&self, other: &Self) -> bool {
        (&self.repo, &self.revision, &self.path) == (&other.repo, &other.revision, &other.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredSkill {
    pub name: String,
    pub path: String,
    pub policy: String,
    /// Absent for a skill taken from the active catalog by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePlugin {
    pub agent: String,
    pub id: String,
    pub repo: String,
    pub revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harnesses: Option<Vec<String>>,
    pub components: BTreeMap<String, Vec<String>>,
    pub skills: Vec<DeclaredSkill>,
    pub plugins: Vec<NativePlugin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpServer>,
    /// Team catalog for this repository: the folder that holds its catalog.json.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<GitSource>,
}

impl Manifest {
    pub fn empty() -> Self {
        Self {
            schema: 1,
            harnesses: None,
            components: BTreeMap::new(),
            skills: Vec::new(),
            plugins: Vec::new(),
            mcp: Vec::new(),
            catalog: None,
        }
    }

    /// Declares anything that needs project routing. MCP servers alone do not.
    pub fn is_nonempty(&self) -> bool {
        !self.components.is_empty() || !self.skills.is_empty() || !self.plugins.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistSpec {
    pub description: String,
    pub skills: Vec<String>,
    pub body: String,
    #[serde(flatten)]
    pub settings: PersonaSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Specialist {
    pub name: String,
    pub description: String,
    pub skills: Vec<String>,
    pub body: String,
    #[serde(flatten)]
    pub settings: PersonaSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSpec {
    pub description: String,
    pub extends: Vec<String>,
    pub skills: Vec<String>,
    pub agents: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct OverlayMeta {
    pub custom_profiles: BTreeSet<String>,
    pub extended_profiles: BTreeSet<String>,
    pub custom_specialists: BTreeSet<String>,
    pub extended_specialists: BTreeSet<String>,
    pub custom_skills: BTreeSet<String>,
    pub overridden_skills: BTreeSet<String>,
    pub custom_plugins: BTreeSet<String>,
    pub overridden_plugins: BTreeSet<String>,
    /// Skills the user listed in `global.skills` themselves.
    pub global_skills: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalCatalogSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harnesses: Option<Vec<String>>,
    pub skills: Vec<String>,
    /// Global skills that repository profiles also install. They are written to
    /// `~/.agent-env/library/` instead of a discovery directory, because Claude Code prefers a
    /// personal skill over a repository skill with the same name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<String>,
    pub tools: Vec<[String; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<u32>,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    pub global: GlobalCatalogSection,
    pub skills: BTreeMap<String, Skill>,
    #[serde(default)]
    pub plugins: BTreeMap<String, NativePlugin>,
    pub specialists: BTreeMap<String, SpecialistSpec>,
    pub profiles: BTreeMap<String, ProfileSpec>,
    #[serde(skip)]
    pub overlay: OverlayMeta,
    /// Set when the repository pins a shared catalog, which this catalog then includes.
    #[serde(skip)]
    pub shared: Option<Arc<SharedContext>>,
}

impl Catalog {
    /// The catalog for a repository's shared or ignored personal declarations.
    pub fn for_scope(&self, local: bool) -> &Catalog {
        match &self.shared {
            Some(ctx) if local => &ctx.personal,
            _ => self,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeScope {
    pub path: String,
    pub profiles: Vec<String>,
    /// Policy of each skill that the profiles provide, so that a declared skill can be changed or
    /// removed later without the profile's catalog. Absent in locks from older versions.
    #[serde(
        rename = "profileSkills",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub profile_skills: Option<BTreeMap<String, String>>,
    pub skills: Vec<Skill>,
    pub agents: Vec<Specialist>,
}

impl Skill {
    /// Both install the same files, whatever branch or tag each one follows.
    fn same_files(&self, other: &Self) -> bool {
        let same_source = match (&self.git, &other.git) {
            (Some(a), Some(b)) => a.same_content(b),
            (a, b) => a == b,
        };
        same_source && self.files == other.files && self.policy == other.policy
    }
}

/// Where a repository with components keeps its skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillLayout {
    /// Once at the repository root, where agents started there or in a component look.
    Root,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    pub version: String,
    pub architecture: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harnesses: Option<Vec<String>>,
    /// Absent when every scope is the root, and in locks from versions that kept a copy in each
    /// component. Those locks keep their layout until their profiles are refreshed.
    #[serde(rename = "skillLayout", default, skip_serializing_if = "Option::is_none")]
    pub skill_layout: Option<SkillLayout>,
    pub scopes: Vec<RecipeScope>,
    pub plugins: Vec<NativePlugin>,
}

/// The layout for a newly resolved recipe.
pub fn skill_layout_for(scopes: &[RecipeScope]) -> Option<SkillLayout> {
    scopes.iter().any(|s| s.path != ".").then_some(SkillLayout::Root)
}

impl Recipe {
    /// The scope directory that holds a skill. In the root layout this is the repository root,
    /// unless components need different content there: then each keeps its own.
    pub fn skill_home<'a>(&self, scope: &'a RecipeScope, skill: &Skill) -> &'a str {
        if self.skill_layout.is_none() {
            return &scope.path;
        }
        let mut same_place = self
            .scopes
            .iter()
            .flat_map(|s| s.skills.iter().map(move |k| (s.path.as_str(), k)))
            .filter(|(_, k)| {
                k.name == skill.name && (k.policy == "private") == (skill.policy == "private")
            });
        let fits_root = match same_place.clone().find(|(path, _)| *path == ".") {
            Some((_, root)) => root.same_files(skill),
            None => same_place.all(|(_, k)| k.same_files(skill)),
        };
        if fits_root { "." } else { &scope.path }
    }

    /// Repository-relative directory of an installed skill.
    pub fn skill_base(&self, scope: &RecipeScope, skill: &Skill) -> Result<String, ShellError> {
        skill_base(self.skill_home(scope, skill), &skill.name, &skill.policy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalSkill {
    #[serde(flatten)]
    pub skill: Skill,
    /// Kept in `~/.agent-env/library/`, outside automatic discovery. v0.2.0 ignores this field and
    /// treats the skill as an ordinary one, so `machine rollback` keeps working.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub library: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalRecipe {
    pub version: String,
    pub architecture: String,
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harnesses: Option<Vec<String>>,
    pub skills: Vec<GlobalSkill>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<NativePlugin>,
    pub tools: Vec<[String; 2]>,
}

pub struct ParsedFrontmatter {
    pub header: String,
    pub body: String,
    pub name: Option<String>,
}

pub fn built_in_catalog() -> Catalog {
    const RAW: &str = include_str!(concat!(env!("OUT_DIR"), "/built_in_catalog.json"));
    serde_json::from_str(RAW).expect("embedded built-in catalog JSON must be valid")
}

pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize_json).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize_json(&map[k]));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn stable_key<T: Serialize>(value: &T) -> Result<String, ShellError> {
    let val = serde_json::to_value(value)
        .map_err(|e| ShellError::runtime(format!("Failed to serialize key: {e}")))?;
    let canon = canonicalize_json(&val);
    let raw = serde_json::to_string(&canon)
        .map_err(|e| ShellError::runtime(format!("Failed to stringify canonical key: {e}")))?;
    Ok(sha256_hex(raw.as_bytes()))
}

pub fn parse_frontmatter(raw: &str) -> Option<ParsedFrontmatter> {
    let caps = FRONTMATTER_RE.captures(raw)?;
    let full = caps.get(0)?;
    let header = caps.get(1)?.as_str().to_string();
    let body = raw[full.end()..].to_string();
    let name = FM_NAME_RE
        .captures(&header)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    Some(ParsedFrontmatter { header, body, name })
}

pub fn validate_id(v: &str) -> Result<String, ShellError> {
    if !ID_RE.is_match(v) || v == "constructor" || v == "__proto__" {
        return Err(ShellError::runtime(format!("Invalid identifier: {v}")));
    }
    if v.starts_with("agent-env-local-") {
        return Err(ShellError::runtime(
            "The agent-env-local- prefix is reserved for local adapters",
        ));
    }
    Ok(v.to_string())
}

pub fn validate_component(v: &str) -> Result<String, ShellError> {
    validate_relative(v, true)?;
    if v != "." {
        for seg in v.split('/') {
            if seg.starts_with('.')
                || FORBIDDEN_PROTO_KEYS.contains(&seg)
                || !COMP_SEG_RE.is_match(seg)
            {
                return Err(ShellError::runtime(format!("Invalid component path: {v}")));
            }
        }
    }
    Ok(v.to_string())
}

pub fn validate_revision(v: &str) -> Result<String, ShellError> {
    if !REV_RE.is_match(v) {
        return Err(ShellError::runtime("Pin a full Git commit SHA"));
    }
    Ok(v.to_string())
}

pub fn assert_no_control_chars(text: &str, label: &str) -> Result<(), ShellError> {
    if CONTROL_CHARS_RE.is_match(text) {
        return Err(ShellError::runtime(format!(
            "Invalid control characters in {label}"
        )));
    }
    Ok(())
}

pub fn assert_no_markers(text: &str, label: &str) -> Result<(), ShellError> {
    if MARKER_RE.is_match(text) {
        return Err(ShellError::runtime(format!(
            "Disallowed AgentEnv marker in {label}"
        )));
    }
    Ok(())
}

pub fn assert_single_line_safe(text: &str, label: &str) -> Result<(), ShellError> {
    assert_no_control_chars(text, label)?;
    if text.contains('\r') || text.contains('\n') {
        return Err(ShellError::runtime(format!(
            "Newlines are not allowed in {label}"
        )));
    }
    assert_no_markers(text, label)
}

pub fn is_valid_formula(formula: &str) -> bool {
    FORMULA_RE.is_match(formula) && !formula.contains("..")
}

pub fn normalize_harnesses(raw: &[String]) -> Result<Vec<String>, ShellError> {
    if raw.is_empty() {
        return Err(ShellError::runtime(
            format!("Harnesses must be a non-empty array of: {}", ALL_HARNESSES.join(", ")),
        ));
    }
    let mut seen = BTreeSet::new();
    for item in raw {
        let mapped = if item == "agy" {
            "antigravity"
        } else {
            item.as_str()
        };
        if !ALL_HARNESSES.contains(&mapped) {
            return Err(ShellError::runtime(format!(
                "Invalid harness '{item}'; expected one of: {}",
                ALL_HARNESSES.join(", ")
            )));
        }
        seen.insert(mapped);
    }
    Ok(ALL_HARNESSES
        .iter()
        .filter(|h| seen.contains(**h))
        .map(|h| (*h).to_string())
        .collect())
}

pub fn parse_harness_list(raw: &str) -> Result<Vec<String>, ShellError> {
    let parts: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(ShellError::runtime(
            format!("Expected at least one harness: {}, or all", ALL_HARNESSES.join(", ")),
        ));
    }
    if parts.iter().any(|p| p == "all") {
        if parts.len() != 1 {
            return Err(ShellError::runtime(
                "Cannot combine 'all' with individual harness names",
            ));
        }
        return Ok(ALL_HARNESSES.iter().map(|h| (*h).to_string()).collect());
    }
    normalize_harnesses(&parts)
}

/// Whether the selection is the default one, which is stored as an absent field.
pub fn is_default_harnesses(harnesses: Option<&[String]>) -> bool {
    match harnesses {
        None => true,
        Some(list) => normalize_harnesses(list)
            .map(|n| n == DEFAULT_HARNESSES)
            .unwrap_or(false),
    }
}

pub fn active_harness_set(harnesses: Option<&[String]>) -> BTreeSet<String> {
    match harnesses {
        Some(list) if !list.is_empty() => list.iter().cloned().collect(),
        _ => DEFAULT_HARNESSES.iter().map(|h| (*h).to_string()).collect(),
    }
}

pub fn validate_plugin(p: &NativePlugin) -> Result<(), ShellError> {
    if p.agent != "claude" && p.agent != "antigravity" {
        return Err(ShellError::runtime(
            "No project-native Codex plugin installer; use skill install or native configuration explicitly",
        ));
    }
    validate_source(&p.repo)?;
    validate_revision(&p.revision)?;
    if p.agent == "claude" {
        let parts: Vec<&str> = p.id.split('@').collect();
        if parts.len() != 2 {
            return Err(ShellError::runtime("Use plugin@marketplace"));
        }
        validate_id(parts[0])?;
        validate_id(parts[1])?;
        if p.path.is_some() {
            return Err(ShellError::runtime(
                "Claude plugin path is defined by its marketplace",
            ));
        }
    } else {
        validate_id(&p.id)?;
        let rel = p
            .path
            .as_deref()
            .ok_or_else(|| ShellError::runtime("Antigravity plugin requires path"))?;
        validate_relative(rel, true)?;
    }
    Ok(())
}

pub fn validate_skill(s: &Skill) -> Result<(), ShellError> {
    validate_id(&s.name)?;
    if !matches!(s.policy.as_str(), "auto" | "manual" | "private") {
        return Err(ShellError::runtime("Invalid skill recipe policy"));
    }
    match (&s.git, &s.files) {
        (Some(git), None) => {
            git.validate()?;
        }
        (None, Some(files)) => {
            let skill_md = files
                .get("SKILL.md")
                .ok_or_else(|| ShellError::runtime("Missing inline SKILL.md"))?;
            for p in files.keys() {
                validate_relative(p, false)?;
            }
            let fm = parse_frontmatter(skill_md).ok_or_else(|| {
                ShellError::runtime(format!(
                    "Inline SKILL.md requires YAML frontmatter: {}",
                    s.name
                ))
            })?;
            if fm.name.as_deref() != Some(s.name.as_str()) {
                return Err(skill_name_mismatch(&s.name, fm.name.as_deref()));
            }
        }
        _ => return Err(ShellError::runtime("Invalid skill recipe fields")),
    }
    Ok(())
}

pub fn validate_manifest_value(raw: &Value, local: bool) -> Result<Manifest, ShellError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid AgentEnv manifest"))?;
    if obj.get("schema").and_then(|v| v.as_u64()) != Some(1) {
        return Err(ShellError::runtime("Invalid AgentEnv manifest"));
    }
    let allowed = ["schema", "harnesses", "components", "skills", "plugins", "mcp", "catalog"];
    if !obj.keys().all(|k| allowed.contains(&k.as_str())) {
        return Err(ShellError::runtime("Invalid AgentEnv manifest"));
    }
    if !obj.get("components").is_some_and(|v| v.is_object())
        || !obj.get("skills").is_some_and(|v| v.is_array())
        || !obj.get("plugins").is_some_and(|v| v.is_array())
    {
        return Err(ShellError::runtime(
            "Manifest needs components, skills, plugins",
        ));
    }
    let manifest: Manifest = serde_json::from_value(raw.clone())
        .map_err(|e| ShellError::runtime(format!("Invalid AgentEnv manifest: {e}")))?;
    validate_manifest(&manifest, local)?;
    Ok(manifest)
}

pub fn validate_manifest(m: &Manifest, local: bool) -> Result<(), ShellError> {
    if m.schema != 1 {
        return Err(ShellError::runtime("Invalid AgentEnv manifest"));
    }
    if let Some(h) = &m.harnesses {
        if local {
            return Err(ShellError::runtime(
                "Harness selection belongs in shared .agents/env.json, not local override",
            ));
        }
        normalize_harnesses(h)?;
    }
    if local && !m.components.is_empty() {
        return Err(ShellError::runtime(
            "Local override supports external skills/plugins only",
        ));
    }
    if local && !m.mcp.is_empty() {
        return Err(ShellError::runtime(
            "Agents have no ignored project file for MCP servers; declare them in shared .agents/env.json",
        ));
    }
    validate_servers(&m.mcp)?;
    if let Some(pin) = &m.catalog {
        if local {
            return Err(ShellError::runtime(
                "A shared catalog belongs in shared .agents/env.json, not local override",
            ));
        }
        pin.validate()?;
    }
    for (p, names) in &m.components {
        validate_component(p)?;
        let uniq: BTreeSet<&String> = names.iter().collect();
        if names.is_empty() || uniq.len() != names.len() {
            return Err(ShellError::runtime(format!("Invalid profile list: {p}")));
        }
        for n in names {
            validate_id(n)?;
        }
    }
    let mut seen_skills = BTreeSet::new();
    for s in &m.skills {
        validate_id(&s.name)?;
        validate_component(&s.path)?;
        if !matches!(s.policy.as_str(), "auto" | "manual" | "private") {
            return Err(ShellError::runtime("Invalid skill loading policy"));
        }
        if let Some(git) = &s.git {
            git.validate()?;
        }
        let k = format!("{}:{}", s.path, s.name);
        if !seen_skills.insert(k.clone()) {
            return Err(ShellError::runtime(format!("Duplicate skill: {k}")));
        }
    }
    let mut seen_plugins = BTreeSet::new();
    for p in &m.plugins {
        validate_plugin(p)?;
        let k = format!("{}:{}", p.agent, p.id);
        if !seen_plugins.insert(k.clone()) {
            return Err(ShellError::runtime(format!("Duplicate plugin: {k}")));
        }
    }
    Ok(())
}

/// The name that a skill is requested or stored under must be the one its SKILL.md declares.
pub fn skill_name_mismatch(expected: &str, declared: Option<&str>) -> ShellError {
    match declared {
        Some(actual) => ShellError::runtime_with_help(
            format!("Skill name mismatch: expected `{expected}`, but its SKILL.md says `name: {actual}`"),
            format!("Use `{actual}` as the skill name, or change the name in SKILL.md if the skill is yours"),
        ),
        None => ShellError::runtime_with_help(
            format!("Skill name missing: the SKILL.md for `{expected}` has no `name` in its frontmatter"),
            format!("Add `name: {expected}` to the frontmatter"),
        ),
    }
}

/// An error for a name that is not in the catalog, with the closest known name if there is one.
pub fn unknown_name<'a>(
    kind: &str,
    name: &str,
    known: impl IntoIterator<Item = &'a String>,
    list_command: &str,
) -> ShellError {
    let limit = (name.chars().count() / 3).max(1);
    let closest = known
        .into_iter()
        .map(|k| (strsim::osa_distance(name, k), k))
        .filter(|(distance, _)| *distance <= limit)
        .min();
    let list = format!("`{list_command}` shows every name");
    ShellError::runtime_with_help(
        format!("Unknown {kind}: {name}"),
        match closest {
            Some((_, k)) => format!("Did you mean `{k}`? {list}"),
            None => list,
        },
    )
}

pub struct ExpandedProfile {
    pub profiles: Vec<String>,
    pub skills: Vec<String>,
    pub agents: Vec<String>,
    pub plugins: Vec<String>,
}

pub fn expand(catalog: &Catalog, names: &[String]) -> Result<ExpandedProfile, ShellError> {
    let mut visited = Vec::new();
    let mut visited_set = BTreeSet::new();
    let mut active = BTreeSet::new();
    let mut skills = Vec::new();
    let mut skills_set = BTreeSet::new();
    let mut agents = Vec::new();
    let mut agents_set = BTreeSet::new();
    let mut plugins = Vec::new();
    let mut plugins_set = BTreeSet::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        catalog: &Catalog,
        name: &str,
        visited: &mut Vec<String>,
        visited_set: &mut BTreeSet<String>,
        active: &mut BTreeSet<String>,
        skills: &mut Vec<String>,
        skills_set: &mut BTreeSet<String>,
        agents: &mut Vec<String>,
        agents_set: &mut BTreeSet<String>,
        plugins: &mut Vec<String>,
        plugins_set: &mut BTreeSet<String>,
    ) -> Result<(), ShellError> {
        validate_id(name)?;
        if active.contains(name) {
            return Err(ShellError::runtime(format!("Profile cycle: {name}")));
        }
        if visited_set.contains(name) {
            return Ok(());
        }
        let p = catalog
            .profiles
            .get(name)
            .ok_or_else(|| {
                unknown_name("profile", name, catalog.profiles.keys(), "agent-env profile list")
            })?;
        active.insert(name.to_string());
        for parent in &p.extends {
            visit(
                catalog,
                parent,
                visited,
                visited_set,
                active,
                skills,
                skills_set,
                agents,
                agents_set,
                plugins,
                plugins_set,
            )?;
        }
        active.remove(name);
        visited_set.insert(name.to_string());
        visited.push(name.to_string());
        for s in &p.skills {
            if !catalog.skills.contains_key(s) {
                return Err(unknown_name("skill", s, catalog.skills.keys(), "agent-env skill list"));
            }
            if skills_set.insert(s.clone()) {
                skills.push(s.clone());
            }
        }
        for a in &p.agents {
            if !catalog.specialists.contains_key(a) {
                return Err(unknown_name(
                    "specialist",
                    a,
                    catalog.specialists.keys(),
                    "agent-env persona list",
                ));
            }
            if agents_set.insert(a.clone()) {
                agents.push(a.clone());
            }
        }
        for pl in &p.plugins {
            if !catalog.plugins.contains_key(pl) {
                return Err(ShellError::runtime(format!("Unknown plugin: {pl}")));
            }
            if plugins_set.insert(pl.clone()) {
                plugins.push(pl.clone());
            }
        }
        Ok(())
    }

    for n in names {
        visit(
            catalog,
            n,
            &mut visited,
            &mut visited_set,
            &mut active,
            &mut skills,
            &mut skills_set,
            &mut agents,
            &mut agents_set,
            &mut plugins,
            &mut plugins_set,
        )?;
    }

    Ok(ExpandedProfile {
        profiles: visited,
        skills,
        agents,
        plugins,
    })
}

/// Add a declared skill to a scope's skills. A catalog skill that a profile already provides only
/// changes its policy; a Git skill must match what the profile provides.
pub fn add_declared_skill(
    catalog: &Catalog,
    skills: &mut Vec<Skill>,
    declared: &DeclaredSkill,
) -> Result<(), ShellError> {
    let existing = skills.iter_mut().find(|v| v.name == declared.name);
    let Some(git) = &declared.git else {
        if let Some(existing) = existing {
            existing.policy = declared.policy.clone();
            return Ok(());
        }
        let mut spec = catalog.skills.get(&declared.name).cloned().ok_or_else(|| {
            ShellError::runtime(format!(
                "Unknown skill: {} (declared by name, but not in the active catalog)",
                declared.name
            ))
        })?;
        spec.policy = declared.policy.clone();
        skills.push(spec);
        return Ok(());
    };
    if let Some(existing) = existing {
        let same = existing.policy == declared.policy
            && existing.git.as_ref().is_some_and(|g| g.same_content(git));
        if !same {
            return Err(ShellError::runtime_with_help(
                format!("External skill conflicts with profile: {}", declared.name),
                format!(
                    "The profile provides another version. Remove the separate declaration with `agent-env skill remove {} --path {}` to use the profile's",
                    declared.name, declared.path
                ),
            ));
        }
        return Ok(());
    }
    skills.push(Skill {
        name: declared.name.clone(),
        policy: declared.policy.clone(),
        git: Some(git.clone()),
        files: None,
    });
    Ok(())
}

pub fn skill_policies(catalog: &Catalog, names: &[String]) -> BTreeMap<String, String> {
    names
        .iter()
        .map(|n| (n.clone(), catalog.skills[n].policy.clone()))
        .collect()
}

pub fn build_recipe(
    catalog: &Catalog,
    manifest: &Manifest,
    local: bool,
) -> Result<Recipe, ShellError> {
    validate_manifest(manifest, local)?;
    let mut scopes: BTreeMap<String, RecipeScope> = BTreeMap::new();
    let mut plugin_map: BTreeMap<String, NativePlugin> = BTreeMap::new();

    let mut add_plugin = |spec: &NativePlugin, label: &str| -> Result<(), ShellError> {
        validate_plugin(spec)?;
        let k = format!("{}:{}", spec.agent, spec.id);
        if let Some(existing) = plugin_map.get(&k) {
            if stable_key(existing)? != stable_key(spec)? {
                return Err(ShellError::runtime(format!(
                    "{label} plugin conflicts with another declaration: {k}"
                )));
            }
        } else {
            plugin_map.insert(k, spec.clone());
        }
        Ok(())
    };

    for (scope_path, names) in &manifest.components {
        let p = expand(catalog, names)?;
        let scope = scopes
            .entry(scope_path.clone())
            .or_insert_with(|| RecipeScope {
                path: scope_path.clone(),
                profiles: Vec::new(),
                profile_skills: None,
                skills: Vec::new(),
                agents: Vec::new(),
            });
        scope.profiles = p.profiles;
        scope.profile_skills = Some(skill_policies(catalog, &p.skills));
        scope.skills = p
            .skills
            .iter()
            .map(|s| catalog.skills[s].clone())
            .collect();
        scope.agents = p
            .agents
            .iter()
            .map(|name| {
                let spec = &catalog.specialists[name];
                Specialist {
                    name: name.clone(),
                    description: spec.description.clone(),
                    skills: spec.skills.clone(),
                    body: spec.body.clone(),
                    settings: spec.settings.clone(),
                }
            })
            .collect();
        for pl in &p.plugins {
            add_plugin(&catalog.plugins[pl], "Profile")?;
        }
    }

    for p in &manifest.plugins {
        add_plugin(p, "Manifest")?;
    }

    for s in &manifest.skills {
        let scope = scopes
            .entry(s.path.clone())
            .or_insert_with(|| RecipeScope {
                path: s.path.clone(),
                profiles: Vec::new(),
                profile_skills: None,
                skills: Vec::new(),
                agents: Vec::new(),
            });
        add_declared_skill(catalog, &mut scope.skills, s)?;
    }

    for scope in scopes.values() {
        for agent in &scope.agents {
            for dep in &agent.skills {
                if !scope.skills.iter().any(|s| s.name == *dep) {
                    return Err(ShellError::runtime(format!(
                        "Missing specialist dependency: {dep}"
                    )));
                }
            }
        }
    }

    let harnesses = if local || is_default_harnesses(manifest.harnesses.as_deref()) {
        None
    } else {
        Some(normalize_harnesses(
            manifest.harnesses.as_deref().unwrap_or(&[]),
        )?)
    };
    let enabled = active_harness_set(harnesses.as_deref());
    let scopes: Vec<RecipeScope> = scopes.into_values().collect();
    let filtered_plugins: Vec<NativePlugin> = plugin_map
        .into_values()
        .filter(|p| enabled.contains(&p.agent))
        .collect();

    Ok(Recipe {
        version: catalog.version.clone(),
        architecture: if local {
            String::new()
        } else {
            catalog.architecture.clone().unwrap_or_default()
        },
        harnesses,
        skill_layout: skill_layout_for(&scopes),
        scopes,
        plugins: filtered_plugins,
    })
}

pub fn posix_join(a: &str, b: &str) -> String {
    if a.is_empty() || a == "." {
        b.to_string()
    } else if b.is_empty() || b == "." {
        a.to_string()
    } else {
        format!("{}/{}", a.trim_end_matches('/'), b.trim_start_matches('/'))
    }
}

pub fn posix_dirname(p: &str) -> &str {
    match p.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir,
        _ => ".",
    }
}

pub fn posix_relative(from: &str, to: &str) -> String {
    let f: Vec<&str> = if from == "." || from.is_empty() {
        Vec::new()
    } else {
        from.split('/').filter(|s| !s.is_empty() && *s != ".").collect()
    };
    let t: Vec<&str> = if to == "." || to.is_empty() {
        Vec::new()
    } else {
        to.split('/').filter(|s| !s.is_empty() && *s != ".").collect()
    };
    let mut common = 0usize;
    while common < f.len() && common < t.len() && f[common] == t[common] {
        common += 1;
    }
    let mut out = vec![".."; f.len().saturating_sub(common)];
    for seg in &t[common..] {
        out.push(*seg);
    }
    if out.is_empty() {
        ".".to_string()
    } else {
        out.join("/")
    }
}

fn skill_base(scope_path: &str, name: &str, policy: &str) -> Result<String, ShellError> {
    let comp = validate_component(scope_path)?;
    let safe_name = validate_id(name)?;
    let dir = if policy == "private" {
        "library"
    } else {
        "skills"
    };
    Ok(posix_join(&comp, &format!(".agents/{dir}/{safe_name}")))
}

pub fn specialist_name(scope_path: &str, name: &str) -> Result<String, ShellError> {
    let safe_name = validate_id(name)?;
    if scope_path == "." {
        Ok(safe_name)
    } else {
        let digest = sha256_hex(scope_path.as_bytes());
        Ok(format!("{safe_name}-{}", &digest[..8]))
    }
}

pub fn validate_recipe_value(raw: &Value, global: bool) -> Result<(), ShellError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid locked recipe fields"))?;
    let has_harnesses = obj.contains_key("harnesses");
    if global {
        let mut expected = vec!["version", "architecture", "protocol", "skills", "tools"];
        if has_harnesses {
            expected.push("harnesses");
        }
        if obj.contains_key("plugins") {
            expected.push("plugins");
        }
        let mut actual: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
        actual.sort();
        expected.sort();
        if actual != expected {
            return Err(ShellError::runtime("Invalid locked recipe fields"));
        }
        let rec: GlobalRecipe = serde_json::from_value(raw.clone())
            .map_err(|e| ShellError::runtime(format!("Invalid global recipe: {e}")))?;
        validate_global_recipe(&rec)
    } else {
        let mut expected = vec!["version", "architecture", "scopes", "plugins"];
        if has_harnesses {
            expected.push("harnesses");
        }
        if obj.contains_key("skillLayout") {
            expected.push("skillLayout");
        }
        let mut actual: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
        actual.sort();
        expected.sort();
        if actual != expected {
            return Err(ShellError::runtime("Invalid locked recipe fields"));
        }
        let rec: Recipe = serde_json::from_value(raw.clone())
            .map_err(|e| ShellError::runtime(format!("Invalid locked recipe: {e}")))?;
        validate_repo_recipe(&rec)
    }
}

pub fn validate_global_recipe(r: &GlobalRecipe) -> Result<(), ShellError> {
    if r.version.is_empty() {
        return Err(ShellError::runtime("Invalid recipe metadata"));
    }
    assert_no_markers(&r.architecture, "recipe architecture")?;
    assert_no_markers(&r.protocol, "global protocol")?;
    if let Some(h) = &r.harnesses {
        normalize_harnesses(h)?;
    }
    let mut seen_skills = BTreeSet::new();
    for GlobalSkill { skill: s, .. } in &r.skills {
        validate_skill(s)?;
        if s.policy == "private" {
            return Err(ShellError::runtime(format!(
                "Private skills cannot be installed globally: {}",
                s.name
            )));
        }
        if !seen_skills.insert(s.name.as_str()) {
            return Err(ShellError::runtime("Duplicate global skill"));
        }
    }
    let mut seen_plugins = BTreeSet::new();
    for p in &r.plugins {
        validate_plugin(p)?;
        let k = format!("{}:{}", p.agent, p.id);
        if !seen_plugins.insert(k.clone()) {
            return Err(ShellError::runtime(format!("Duplicate global plugin: {k}")));
        }
    }
    for [bin, formula] in &r.tools {
        validate_id(bin)?;
        if !is_valid_formula(formula) {
            return Err(ShellError::runtime("Invalid formula"));
        }
    }
    Ok(())
}

pub fn validate_repo_recipe(r: &Recipe) -> Result<(), ShellError> {
    if r.version.is_empty() {
        return Err(ShellError::runtime("Invalid recipe metadata"));
    }
    assert_no_markers(&r.architecture, "recipe architecture")?;
    if let Some(h) = &r.harnesses {
        normalize_harnesses(h)?;
    }
    let mut seen_paths = BTreeSet::new();
    for scope in &r.scopes {
        let sp = validate_component(&scope.path)?;
        if !seen_paths.insert(sp) {
            return Err(ShellError::runtime("Duplicate recipe scope"));
        }
        for p in &scope.profiles {
            validate_id(p)?;
        }
        let mut seen_skills = BTreeSet::new();
        for s in &scope.skills {
            validate_skill(s)?;
            if !seen_skills.insert(s.name.as_str()) {
                return Err(ShellError::runtime("Duplicate recipe skill"));
            }
        }
        let mut seen_agents = BTreeSet::new();
        for a in &scope.agents {
            validate_id(&a.name)?;
            assert_single_line_safe(&a.description, "specialist description")?;
            assert_no_control_chars(&a.body, "specialist body")?;
            a.settings.validate(&format!("specialist {}", a.name))?;
            for dep in &a.skills {
                validate_id(dep)?;
                if !scope.skills.iter().any(|s| s.name == *dep) {
                    return Err(ShellError::runtime("Missing specialist dependency"));
                }
            }
            if !seen_agents.insert(a.name.as_str()) {
                return Err(ShellError::runtime("Duplicate specialist"));
            }
        }
    }
    let mut m = Manifest::empty();
    m.plugins = r.plugins.clone();
    validate_manifest(&m, false)?;
    Ok(())
}
