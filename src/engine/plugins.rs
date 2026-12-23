use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::git_source::is_github_shorthand;
use crate::engine::model::{
    Manifest, NativePlugin, stable_key, validate_manifest,
};
use crate::engine::render::{Wanted, local_plugin_base, snap_content_bytes};
use crate::engine::sources::{Blob, Sources};
use crate::shell::platform::{EXACT_CHECKOUT, PermissionsExt, to_lf};
use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, available, run_command};
use crate::shell::fs_tx::{
    SnapshotEntry, b64_encode, lstat, parse_json_file, private_json, read_json_or,
    register_process_cleanup, replace, safe_path, same_path, sha256_hex,
};

const MAX_PLUGIN_FILES: usize = 30_000;
const MAX_PLUGIN_BYTES: u64 = 200_000_000;

const REPO_STATE_DIR: &str = ".agents/.state";
const GLOBAL_STATE_DIR: &str = ".agent-env/.state";
const REPO_VALIDATION_PATH: &str = ".agents/.state/plugin-validations.json";
const GLOBAL_VALIDATION_PATH: &str = ".agent-env/.state/plugin-validations.json";
const LIVE_INVENTORY_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginScope {
    Project,
    Local,
    User,
}

impl PluginScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Local => "local",
            Self::User => "user",
        }
    }
}

pub fn receipt_key(scope: PluginScope, p: &NativePlugin) -> String {
    format!("{}:{}", scope.as_str(), p.id)
}

pub fn tree_files(root: &Path, skip_git: bool) -> Result<BTreeMap<String, Blob>, ShellError> {
    let st = lstat(root)?;
    if !st.is_some_and(|s| s.is_dir() && !s.file_type().is_symlink()) {
        return Err(ShellError::runtime(format!(
            "Plugin cache missing or symlinked: {}",
            root.display()
        )));
    }
    let mut files = BTreeMap::new();
    let mut total_bytes = 0u64;
    walk_tree_files(root, "", skip_git, &mut files, &mut total_bytes)?;
    Ok(files)
}

fn walk_tree_files(
    root: &Path,
    dir: &str,
    skip_git: bool,
    files: &mut BTreeMap<String, Blob>,
    total_bytes: &mut u64,
) -> Result<(), ShellError> {
    let current = if dir.is_empty() {
        root.to_path_buf()
    } else {
        root.join(dir)
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(&current)? {
        let entry = entry?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    for n in names {
        if skip_git && dir.is_empty() && n == ".git" {
            continue;
        }
        let p = if dir.is_empty() {
            n.clone()
        } else {
            format!("{dir}/{n}")
        };
        let f = safe_path(root, &p)?;
        let stat = lstat(&f)?.ok_or_else(|| {
            ShellError::runtime(format!("File disappeared during plugin verification: {p}"))
        })?;
        if stat.file_type().is_symlink() {
            return Err(ShellError::runtime(format!(
                "Cannot verify plugin with symlinked contents: {p}"
            )));
        }
        if stat.is_dir() {
            walk_tree_files(root, &p, skip_git, files, total_bytes)?;
        } else {
            if !stat.is_file() {
                return Err(ShellError::runtime(format!("Non-file plugin content: {p}")));
            }
            if files.len() >= MAX_PLUGIN_FILES {
                return Err(ShellError::runtime(format!(
                    "Too many plugin files in cache: {}",
                    root.display()
                )));
            }
            *total_bytes = total_bytes.saturating_add(stat.len());
            if *total_bytes > MAX_PLUGIN_BYTES {
                return Err(ShellError::runtime(format!(
                    "Plugin cache exceeds maximum size limit: {}",
                    root.display()
                )));
            }
            let data = fs::read(&f)?;
            let mode = stat.permissions().mode() & 0o777;
            files.insert(p, Blob { data, mode });
        }
    }
    Ok(())
}

pub fn payload_hash(files: &BTreeMap<String, Blob>) -> Result<String, ShellError> {
    let rows: Vec<Value> = files
        .iter()
        .map(|(p, b)| {
            json!([
                p,
                sha256_hex(&if EXACT_CHECKOUT { Cow::Borrowed(&b.data[..]) } else { to_lf(&b.data) }),
                EXACT_CHECKOUT && (b.mode & 0o111) != 0
            ])
        })
        .collect();
    stable_key(&rows)
}

// --- Claude native plugin management ---

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePluginRow {
    pub id: Option<String>,
    pub plugin_id: Option<String>,
    pub name: Option<String>,
    pub scope: Option<String>,
    pub project_path: Option<String>,
    pub version: Option<String>,
    pub install_path: Option<String>,
    pub enabled: Option<bool>,
    pub errors: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Deserialize)]
struct MarketplaceRow {
    name: Option<String>,
    source: Option<String>,
    repo: Option<String>,
    url: Option<String>,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginAction {
    operation: String,
    spec: NativePlugin,
    scope: PluginScope,
    before_absent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_hash: Option<String>,
    status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativePluginReceipt {
    pub scope: PluginScope,
    pub spec: NativePlugin,
    pub owned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivePluginEntry {
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ownership: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationEntry {
    pub status: String,
    pub spec: NativePlugin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PrefetchedPlugin {
    pub files: BTreeMap<String, Blob>,
    pub approved_hash: String,
}

pub type PrefetchedPluginSources = BTreeMap<String, PrefetchedPlugin>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LedgerFile {
    schema: u32,
    root: String,
    entries: BTreeMap<String, NativePluginReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ActionsFile {
    schema: u32,
    root: String,
    entries: BTreeMap<String, PluginAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ValidationsFile {
    schema: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    entries: BTreeMap<String, ValidationEntry>,
}

fn state_file(state_dir: &str) -> String {
    format!("{state_dir}/native-plugins.json")
}

fn actions_file(state_dir: &str) -> String {
    format!("{state_dir}/plugin-actions.json")
}

pub fn list_native_plugins(
    cwd: &Path,
    agent: &str,
    timeout_ms: u64,
) -> Result<Vec<NativePluginRow>, ShellError> {
    let out = run_command(
        &[agent, "plugin", "list", "--json"],
        cwd,
        CommandOptions {
            timeout_ms: Some(timeout_ms),
            ..Default::default()
        },
    )?;
    let raw: Value = parse_json_file(&String::from_utf8_lossy(&out), &format!("{agent} plugin list"))?;
    let rows_val = if agent == "codex" {
        raw.as_object()
            .and_then(|o| o.get("installed"))
            .unwrap_or(&raw)
    } else {
        &raw
    };
    let arr = rows_val
        .as_array()
        .filter(|a| a.iter().all(|item| item.is_object()))
        .ok_or_else(|| ShellError::runtime(format!("Unsupported {agent} plugin inventory")))?;
    let mut rows = Vec::with_capacity(arr.len());
    for item in arr {
        let row: NativePluginRow = serde_json::from_value(item.clone())
            .map_err(|_| ShellError::runtime(format!("Unsupported {agent} plugin inventory")))?;
        rows.push(row);
    }
    Ok(rows)
}

fn match_row<'a>(
    rows: &'a [NativePluginRow],
    root: &Path,
    scope: PluginScope,
    p: &NativePlugin,
) -> Result<Option<&'a NativePluginRow>, ShellError> {
    let mut found = Vec::new();
    for r in rows {
        if r.id.as_deref() != Some(p.id.as_str()) || r.scope.as_deref() != Some(scope.as_str()) {
            continue;
        }
        if scope == PluginScope::User {
            found.push(r);
        } else if let Some(ref pp) = r.project_path
            && same_path(Path::new(pp), root) {
                found.push(r);
            }
    }
    if found.len() > 1 {
        return Err(ShellError::runtime(format!(
            "Ambiguous Claude {} plugin: {}",
            scope.as_str(),
            p.id
        )));
    }
    Ok(found.into_iter().next())
}

/// Claude Code reads an `https://` address as a Git repository only when it ends in `.git`
/// (Azure DevOps `/_git/` addresses have no such form and are passed through).
fn marketplace_url(repo: &str) -> String {
    if repo.starts_with("https://") && !repo.ends_with(".git") && !repo.contains("/_git/") {
        format!("{repo}.git")
    } else {
        repo.to_string()
    }
}

fn observe_marketplace(root: &Path, p: &NativePlugin) -> Result<Option<MarketplaceRow>, ShellError> {
    let name = p.id.split('@').nth(1).unwrap_or("");
    let out = run_command(
        &["claude", "plugin", "marketplace", "list", "--json"],
        root,
        CommandOptions::default(),
    )?;
    let raw: Value = parse_json_file(
        &String::from_utf8_lossy(&out),
        "claude plugin marketplace list",
    )?;
    let arr = raw
        .as_array()
        .filter(|a| a.iter().all(|i| i.is_object()))
        .ok_or_else(|| ShellError::runtime("Unsupported Claude marketplace list schema"))?;
    let mut found = Vec::new();
    for item in arr {
        let row: MarketplaceRow = serde_json::from_value(item.clone())
            .map_err(|_| ShellError::runtime("Unsupported Claude marketplace list schema"))?;
        if row.name.as_deref() == Some(name) {
            found.push(row);
        }
    }
    if found.len() > 1 {
        return Err(ShellError::runtime(format!("Ambiguous marketplace {name}")));
    }
    if let Some(first) = found.first() {
        let same_source = if is_github_shorthand(&p.repo) {
            first.source.as_deref() == Some("github")
                && first
                    .repo
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case(&p.repo))
        } else {
            first.source.as_deref() == Some("git")
                && first.url.as_deref() == Some(marketplace_url(&p.repo).as_str())
        };
        let ok = same_source
            && first.git_ref.as_deref() == Some(p.revision.as_str());
        if !ok {
            return Err(ShellError::runtime(format!(
                "Marketplace {name} has another source/revision; it was not overwritten"
            )));
        }
    }
    Ok(found.into_iter().next())
}

fn ensure_marketplace(root: &Path, p: &NativePlugin, scope: PluginScope) -> Result<(), ShellError> {
    let name = p.id.split('@').nth(1).unwrap_or("");
    if observe_marketplace(root, p)?.is_some() {
        return Ok(());
    }
    let repo_ref = format!("{}#{}", marketplace_url(&p.repo), p.revision);
    run_command(
        &[
            "claude",
            "plugin",
            "marketplace",
            "add",
            &repo_ref,
            "--scope",
            scope.as_str(),
        ],
        root,
        CommandOptions::default(),
    )?;
    if observe_marketplace(root, p)?.is_none() {
        return Err(ShellError::runtime(format!(
            "Marketplace pin not verified: {name}"
        )));
    }
    Ok(())
}

fn read_ledger(root: &Path, state_dir: &str) -> Result<LedgerFile, ShellError> {
    let allowed_scopes: &[PluginScope] = if state_dir == GLOBAL_STATE_DIR {
        &[PluginScope::User]
    } else {
        &[PluginScope::Project, PluginScope::Local]
    };
    let default = json!({
        "schema": 2,
        "root": root.to_string_lossy(),
        "entries": {}
    });
    let raw: Value = read_json_or(root, &state_file(state_dir), default)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Native receipts belong to another checkout or are invalid"))?;
    let schema = obj.get("schema").and_then(|v| v.as_u64()).unwrap_or(0);
    let rec_root = obj.get("root").and_then(|v| v.as_str()).unwrap_or("");
    if (schema != 1 && schema != 2)
        || rec_root.is_empty()
        || !same_path(Path::new(rec_root), root)
        || !obj.get("entries").is_some_and(|v| v.is_object())
    {
        return Err(ShellError::runtime(
            "Native receipts belong to another checkout or are invalid",
        ));
    }
    let parsed: LedgerFile = serde_json::from_value(raw)
        .map_err(|_| ShellError::runtime("Invalid native receipt"))?;
    for (k, r) in &parsed.entries {
        if !allowed_scopes.contains(&r.scope) {
            return Err(ShellError::runtime("Invalid native receipt"));
        }
        let mut m = Manifest::empty();
        m.plugins.push(r.spec.clone());
        validate_manifest(&m, false)?;
        if *k != receipt_key(r.scope, &r.spec) {
            return Err(ShellError::runtime("Native receipt identity mismatch"));
        }
    }
    Ok(parsed)
}

fn read_actions(root: &Path, state_dir: &str) -> Result<ActionsFile, ShellError> {
    let allowed_scopes: &[PluginScope] = if state_dir == GLOBAL_STATE_DIR {
        &[PluginScope::User]
    } else {
        &[PluginScope::Project, PluginScope::Local]
    };
    let default = json!({
        "schema": 1,
        "root": root.to_string_lossy(),
        "entries": {}
    });
    let raw: Value = read_json_or(root, &actions_file(state_dir), default)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid native action journal"))?;
    let schema = obj.get("schema").and_then(|v| v.as_u64()).unwrap_or(0);
    let rec_root = obj.get("root").and_then(|v| v.as_str()).unwrap_or("");
    if schema != 1
        || rec_root.is_empty()
        || !same_path(Path::new(rec_root), root)
        || !obj.get("entries").is_some_and(|v| v.is_object())
    {
        return Err(ShellError::runtime("Invalid native action journal"));
    }
    let parsed: ActionsFile = serde_json::from_value(raw)
        .map_err(|_| ShellError::runtime("Invalid native action intent"))?;
    for (k, a) in &parsed.entries {
        if !allowed_scopes.contains(&a.scope)
            || !matches!(a.operation.as_str(), "install" | "remove")
            || !matches!(a.status.as_str(), "pending" | "verified")
        {
            return Err(ShellError::runtime("Invalid native action intent"));
        }
        let mut m = Manifest::empty();
        m.plugins.push(a.spec.clone());
        validate_manifest(&m, false)?;
        if *k != receipt_key(a.scope, &a.spec) {
            return Err(ShellError::runtime("Native action identity mismatch"));
        }
    }
    Ok(parsed)
}

fn desired_claude_repo(
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<BTreeMap<String, (PluginScope, NativePlugin)>, ShellError> {
    let mut map: BTreeMap<String, (PluginScope, NativePlugin)> = BTreeMap::new();
    for (list, scope) in [(shared, PluginScope::Project), (local, PluginScope::Local)] {
        for p in list.iter().filter(|item| item.agent == "claude") {
            if map.values().any(|(_, v)| v.id == p.id) {
                return Err(ShellError::runtime(format!(
                    "Same plugin declared both shared and local: {}",
                    p.id
                )));
            }
            map.insert(receipt_key(scope, p), (scope, p.clone()));
        }
    }
    Ok(map)
}

fn desired_claude_global(
    plugins: &[NativePlugin],
) -> Result<BTreeMap<String, (PluginScope, NativePlugin)>, ShellError> {
    let mut map = BTreeMap::new();
    for p in plugins.iter().filter(|item| item.agent == "claude") {
        let k = receipt_key(PluginScope::User, p);
        if map.contains_key(&k) {
            return Err(ShellError::runtime(format!(
                "Duplicate global Claude plugin: {}",
                p.id
            )));
        }
        map.insert(k, (PluginScope::User, p.clone()));
    }
    Ok(map)
}

fn verified_identity(
    row: Option<&NativePluginRow>,
    expected: &BTreeMap<String, Blob>,
    spec: &NativePlugin,
) -> Result<(String, String), ShellError> {
    let r = row.ok_or_else(|| {
        ShellError::runtime(format!("Plugin installation identity unavailable: {}", spec.id))
    })?;
    let Some(ref version) = r.version else {
        return Err(ShellError::runtime(format!(
            "Plugin installation identity unavailable: {}",
            spec.id
        )));
    };
    let Some(ref install_path) = r.install_path else {
        return Err(ShellError::runtime(format!(
            "Plugin installation identity unavailable: {}",
            spec.id
        )));
    };
    if !Path::new(install_path).is_absolute() {
        return Err(ShellError::runtime(format!(
            "Plugin installation identity unavailable: {}",
            spec.id
        )));
    }
    if let Some(desc) = expected.get(".claude-plugin/plugin.json") {
        let meta: Value = parse_json_file(
            &String::from_utf8_lossy(&desc.data),
            ".claude-plugin/plugin.json",
        )?;
        let expected_name = spec.id.split('@').next().unwrap_or("");
        let name_ok = meta.get("name").and_then(|v| v.as_str()) == Some(expected_name);
        let ver_ok = match meta.get("version") {
            None => true,
            Some(v) => v.as_str() == Some(version.as_str()),
        };
        if !name_ok || !ver_ok {
            return Err(ShellError::runtime(format!(
                "Plugin version/identity does not match approved source: {}",
                spec.id
            )));
        }
    }
    let actual = payload_hash(&tree_files(Path::new(install_path), true)?)?;
    let approved = payload_hash(expected)?;
    if actual != approved {
        return Err(ShellError::runtime(format!(
            "Plugin content does not match pinned source; left untouched/unverified: {}",
            spec.id
        )));
    }
    Ok((approved, actual))
}

fn verified_cache(
    row: Option<&NativePluginRow>,
    expected: &BTreeMap<String, Blob>,
    spec: &NativePlugin,
) -> Result<(String, String), ShellError> {
    let r = row.filter(|r| r.enabled == Some(true)).ok_or_else(|| {
        ShellError::runtime(format!("Plugin is not installed and enabled: {}", spec.id))
    })?;
    if let Some(ref errs) = r.errors
        && !errs.is_empty() {
            return Err(ShellError::runtime(format!(
                "Plugin reports load errors: {}",
                spec.id
            )));
        }
    verified_identity(Some(r), expected, spec)
}

fn is_offline_reusable(
    prior: Option<&NativePluginReceipt>,
    pending: Option<&PluginAction>,
    row: Option<&NativePluginRow>,
    spec: &NativePlugin,
) -> bool {
    let Some(prior) = prior else { return false };
    if prior.status.as_deref() != Some("verified") {
        return false;
    }
    if pending.is_some_and(|a| a.status == "pending") {
        return false;
    }
    let Ok(prior_k) = stable_key(&prior.spec) else {
        return false;
    };
    let Ok(spec_k) = stable_key(spec) else {
        return false;
    };
    if prior_k != spec_k {
        return false;
    }
    let (Some(sh), Some(ch)) = (&prior.source_hash, &prior.content_hash) else {
        return false;
    };
    if sh.is_empty() || sh != ch {
        return false;
    }
    let Some(row) = row else { return false };
    if row.enabled != Some(true) {
        return false;
    }
    if row.errors.as_ref().is_some_and(|e| !e.is_empty()) {
        return false;
    }
    let Some(ref install_path) = prior.install_path else {
        return false;
    };
    if row.version != prior.version || row.install_path.as_deref() != Some(install_path.as_str()) {
        return false;
    }
    tree_files(Path::new(install_path), true)
        .and_then(|f| payload_hash(&f))
        .is_ok_and(|h| h == *ch)
}

fn pending_for(
    root: &Path,
    wanted: &BTreeMap<String, (PluginScope, NativePlugin)>,
    state_dir: &str,
) -> Result<Vec<String>, ShellError> {
    let old = read_ledger(root, state_dir)?.entries;
    let journal = read_actions(root, state_dir)?.entries;
    let mut changes = Vec::new();
    for (k, (scope, spec)) in wanted {
        let r = old.get(k);
        let settings = if *scope == PluginScope::Local {
            ".claude/settings.local.json"
        } else {
            ".claude/settings.json"
        };
        let raw_cfg: Value = read_json_or(root, settings, json!({}))?;
        let enabled = raw_cfg
            .get("enabledPlugins")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get(&spec.id))
            .and_then(|v| v.as_bool())
            == Some(true);
        let spec_k = stable_key(spec)?;
        let matches = match r {
            Some(rec) => {
                rec.status.as_deref() == Some("verified")
                    && stable_key(&rec.spec)? == spec_k
                    && rec.install_path.is_some()
                    && enabled
            }
            None => false,
        };
        if !matches {
            changes.push(format!("{k} missing or unverified"));
            continue;
        }
        let rec = r.unwrap();
        let install_path = rec.install_path.as_deref().unwrap();
        match tree_files(Path::new(install_path), true).and_then(|f| payload_hash(&f)) {
            Ok(h) => {
                if rec.content_hash.as_deref() != Some(h.as_str()) {
                    changes.push(format!("{k} installed content changed"));
                }
            }
            Err(_) => changes.push(format!("{k} cache unverified")),
        }
    }
    for k in old.keys() {
        if !wanted.contains_key(k) {
            changes.push(format!("{k} retirement pending"));
        }
    }
    for (k, a) in &journal {
        if a.status == "pending" {
            changes.push(format!("{k} native {} verification pending", a.operation));
        }
    }
    Ok(changes)
}

pub fn plugin_pending(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<Vec<String>, ShellError> {
    let wanted = desired_claude_repo(shared, local)?;
    pending_for(root, &wanted, REPO_STATE_DIR)
}

pub fn global_plugin_pending(
    root: &Path,
    plugins: &[NativePlugin],
) -> Result<Vec<String>, ShellError> {
    let wanted = desired_claude_global(plugins)?;
    pending_for(root, &wanted, GLOBAL_STATE_DIR)
}

fn preflight_for(
    root: &Path,
    want: &BTreeMap<String, (PluginScope, NativePlugin)>,
    state_dir: &str,
    settings_files: &[&str],
) -> Result<(), ShellError> {
    let old = read_ledger(root, state_dir)?.entries;
    let pending_actions = read_actions(root, state_dir)?.entries;
    if want.is_empty() && old.is_empty() && pending_actions.is_empty() {
        return Ok(());
    }
    if !available("claude") {
        return Err(ShellError::runtime(
            "Install Claude Code before applying declared native plugins",
        ));
    }
    for f in settings_files {
        let _: Value = read_json_or(root, f, json!({}))?;
    }
    for (k, (_, spec)) in want {
        if let Some(prev) = old.get(k)
            && stable_key(&prev.spec)? != stable_key(spec)? {
                return Err(ShellError::runtime(format!(
                    "Plugin pin changed; explicitly retire the old declaration first: {k}"
                )));
            }
    }
    Ok(())
}

pub fn preflight_plugins(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<(), ShellError> {
    let want = desired_claude_repo(shared, local)?;
    preflight_for(
        root,
        &want,
        REPO_STATE_DIR,
        &[".claude/settings.json", ".claude/settings.local.json"],
    )
}

pub fn preflight_global_plugins(
    root: &Path,
    plugins: &[NativePlugin],
) -> Result<(), ShellError> {
    let want = desired_claude_global(plugins)?;
    preflight_for(root, &want, GLOBAL_STATE_DIR, &[".claude/settings.json"])
}

fn verify_sources_for(
    root: &Path,
    wanted: &BTreeMap<String, (PluginScope, NativePlugin)>,
    state_dir: &str,
    sources: &mut Sources,
) -> Result<PrefetchedPluginSources, ShellError> {
    let mut prefetched = BTreeMap::new();
    if wanted.is_empty() {
        return Ok(prefetched);
    }
    let old = read_ledger(root, state_dir)?.entries;
    let journal = read_actions(root, state_dir)?.entries;
    let inventory_rows = list_native_plugins(root, "claude", 180_000)?;
    for (k, (scope, spec)) in wanted {
        let prior = old.get(k);
        let pending = journal.get(k);
        let row = match_row(&inventory_rows, root, *scope, spec)?;
        if is_offline_reusable(prior, pending, row, spec) {
            continue;
        }
        let files = sources.plugin(spec)?;
        let approved_hash = payload_hash(&files)?;
        observe_marketplace(root, spec)?;
        prefetched.insert(
            k.clone(),
            PrefetchedPlugin {
                files,
                approved_hash,
            },
        );
    }
    Ok(prefetched)
}

pub fn verify_plugin_sources(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
    sources: &mut Sources,
) -> Result<PrefetchedPluginSources, ShellError> {
    let wanted = desired_claude_repo(shared, local)?;
    verify_sources_for(root, &wanted, REPO_STATE_DIR, sources)
}

pub fn verify_global_plugin_sources(
    root: &Path,
    plugins: &[NativePlugin],
    sources: &mut Sources,
) -> Result<PrefetchedPluginSources, ShellError> {
    let wanted = desired_claude_global(plugins)?;
    verify_sources_for(root, &wanted, GLOBAL_STATE_DIR, sources)
}

fn apply_plugins_for(
    root: &Path,
    wanted: &BTreeMap<String, (PluginScope, NativePlugin)>,
    state_dir: &str,
    settings_files: &[&str],
    prefetched: &PrefetchedPluginSources,
    sources: &mut Sources,
) -> Result<(), ShellError> {
    preflight_for(root, wanted, state_dir, settings_files)?;
    let mut ledger = read_ledger(root, state_dir)?;
    let mut journal = read_actions(root, state_dir)?;
    ledger.schema = 2;

    let all_existing: BTreeSet<String> = ledger
        .entries
        .keys()
        .chain(journal.entries.keys())
        .cloned()
        .collect();

    for k in all_existing {
        if wanted.contains_key(&k) {
            continue;
        }
        let mut r = ledger.entries.get(&k).cloned();
        let a = journal.entries.get(&k).cloned();
        // An earlier receipt for a plugin that was only observed says nothing about this install.
        if r.as_ref()
            .is_none_or(|rec| !rec.owned || rec.content_hash.is_none())
            && let Some(ref act) = a
                && act.operation == "install" && act.status == "pending" {
                    let rows = list_native_plugins(root, "claude", 180_000)?;
                    if let Some(row) = match_row(&rows, root, act.scope, &act.spec)? {
                        let approved = sources.plugin(&act.spec)?;
                        let (source_hash, content_hash) =
                            verified_identity(Some(row), &approved, &act.spec)?;
                        if !act.before_absent
                            || act.approved_hash.as_deref() != Some(source_hash.as_str())
                        {
                            return Err(ShellError::runtime(format!(
                                "Cannot establish interrupted install ownership: {k}"
                            )));
                        }
                        let rec = NativePluginReceipt {
                            scope: act.scope,
                            spec: act.spec.clone(),
                            owned: true,
                            version: row.version.clone(),
                            install_path: row.install_path.clone(),
                            status: Some("unverified".to_string()),
                            source_hash: Some(source_hash),
                            content_hash: Some(content_hash),
                            error: None,
                        };
                        ledger.entries.insert(k.clone(), rec.clone());
                        private_json(root, &state_file(state_dir), &ledger)?;
                        r = Some(rec);
                    }
                }
        if let Some(ref rec) = r
            && rec.owned {
                let rows = list_native_plugins(root, "claude", 180_000)?;
                if let Some(row) = match_row(&rows, root, rec.scope, &rec.spec)? {
                    if row.version != rec.version || row.install_path != rec.install_path {
                        return Err(ShellError::runtime(format!(
                            "Plugin changed outside AgentEnv: {k}"
                        )));
                    }
                    if let Some(ref ch) = rec.content_hash {
                        let ok = row
                            .install_path
                            .as_deref()
                            .is_some_and(|ip| {
                                tree_files(Path::new(ip), true)
                                    .and_then(|f| payload_hash(&f))
                                    .is_ok_and(|h| h == *ch)
                            });
                        if !ok {
                            return Err(ShellError::runtime(format!(
                                "Plugin cache changed; removal blocked: {k}"
                            )));
                        }
                    }
                    journal.entries.insert(
                        k.clone(),
                        PluginAction {
                            operation: "remove".to_string(),
                            scope: rec.scope,
                            spec: rec.spec.clone(),
                            before_absent: false,
                            approved_hash: None,
                            status: "pending".to_string(),
                        },
                    );
                    private_json(root, &actions_file(state_dir), &journal)?;
                    run_command(
                        &[
                            "claude",
                            "plugin",
                            "uninstall",
                            &rec.spec.id,
                            "--scope",
                            rec.scope.as_str(),
                            "--keep-data",
                        ],
                        root,
                        CommandOptions::default(),
                    )?;
                    let after_rows = list_native_plugins(root, "claude", 180_000)?;
                    if match_row(&after_rows, root, rec.scope, &rec.spec)?.is_some() {
                        return Err(ShellError::runtime(format!(
                            "Plugin removal not verified: {k}"
                        )));
                    }
                }
            }
        ledger.entries.remove(&k);
        journal.entries.remove(&k);
        private_json(root, &state_file(state_dir), &ledger)?;
        private_json(root, &actions_file(state_dir), &journal)?;
    }

    for (k, (scope, spec)) in wanted {
        let prior = ledger.entries.get(k).cloned();
        let mut owned = prior.as_ref().is_some_and(|p| p.owned);
        let mut mutated_native = false;
        let mut last_row: Option<NativePluginRow> = None;

        let step_res: Result<(), ShellError> = (|| {
            let rows = list_native_plugins(root, "claude", 180_000)?;
            let row = match_row(&rows, root, *scope, spec)?.cloned();
            last_row = row.clone();
            let pending = journal.entries.get(k).cloned();
            if is_offline_reusable(prior.as_ref(), pending.as_ref(), row.as_ref(), spec) {
                return Ok(());
            }
            let (expected, approved_hash) = if let Some(c) = prefetched.get(k) {
                (c.files.clone(), c.approved_hash.clone())
            } else {
                let files = sources.plugin(spec)?;
                let h = payload_hash(&files)?;
                (files, h)
            };
            ensure_marketplace(root, spec, *scope)?;
            let rows = list_native_plugins(root, "claude", 180_000)?;
            let mut row = match_row(&rows, root, *scope, spec)?.cloned();
            last_row = row.clone();

            if let Some(ref pend) = pending
                && pend.status == "pending" {
                    if pend.operation == "remove" {
                        // Declared again after an interrupted removal. The receipt, if one is left,
                        // still records ownership, so drop the removal and carry on as usual.
                        journal.entries.remove(k);
                        private_json(root, &actions_file(state_dir), &journal)?;
                    } else if pend.operation != "install"
                        || stable_key(&pend.spec)? != stable_key(spec)?
                        || pend.approved_hash.as_deref() != Some(approved_hash.as_str())
                    {
                        return Err(ShellError::runtime(format!(
                            "Conflicting pending native operation: {k}"
                        )));
                    } else if let Some(ref r) = row {
                        verified_identity(Some(r), &expected, spec)?;
                        owned = pend.before_absent || owned;
                    }
                }

            if row.is_none() {
                journal.entries.insert(
                    k.clone(),
                    PluginAction {
                        operation: "install".to_string(),
                        spec: spec.clone(),
                        scope: *scope,
                        before_absent: true,
                        approved_hash: Some(approved_hash.clone()),
                        status: "pending".to_string(),
                    },
                );
                private_json(root, &actions_file(state_dir), &journal)?;
                mutated_native = true;
                let installed = run_command(
                    &[
                        "claude",
                        "plugin",
                        "install",
                        &spec.id,
                        "--scope",
                        scope.as_str(),
                    ],
                    root,
                    CommandOptions::default(),
                );
                if let Err(err) = installed {
                    // Without this, a plugin the user installs later would look like ours.
                    let absent = list_native_plugins(root, "claude", 180_000)
                        .and_then(|rows| Ok(match_row(&rows, root, *scope, spec)?.is_none()))
                        .unwrap_or(false);
                    if absent {
                        owned = false;
                        journal.entries.remove(k);
                        private_json(root, &actions_file(state_dir), &journal)?;
                    }
                    return Err(err);
                }
                let rows = list_native_plugins(root, "claude", 180_000)?;
                row = match_row(&rows, root, *scope, spec)?.cloned();
                last_row = row.clone();
                verified_identity(row.as_ref(), &expected, spec)?;
                owned = true;
            }

            if row.as_ref().is_none_or(|r| r.enabled != Some(true)) && owned {
                mutated_native = true;
                run_command(
                    &[
                        "claude",
                        "plugin",
                        "enable",
                        &spec.id,
                        "--scope",
                        scope.as_str(),
                    ],
                    root,
                    CommandOptions::default(),
                )?;
                let rows = list_native_plugins(root, "claude", 180_000)?;
                row = match_row(&rows, root, *scope, spec)?.cloned();
                last_row = row.clone();
            }

            let (source_hash, content_hash) = verified_cache(row.as_ref(), &expected, spec)?;
            let verified_row = row.as_ref().unwrap();
            ledger.entries.insert(
                k.clone(),
                NativePluginReceipt {
                    scope: *scope,
                    spec: spec.clone(),
                    owned,
                    version: verified_row.version.clone(),
                    install_path: verified_row.install_path.clone(),
                    status: Some("verified".to_string()),
                    source_hash: Some(source_hash),
                    content_hash: Some(content_hash),
                    error: None,
                },
            );
            private_json(root, &state_file(state_dir), &ledger)?;
            if let Some(act) = journal.entries.get_mut(k) {
                act.status = "verified".to_string();
                private_json(root, &actions_file(state_dir), &journal)?;
            }
            Ok(())
        })();

        if let Err(err) = step_res {
            if prior.is_some() || last_row.is_some() || mutated_native {
                let mut rec = prior.unwrap_or(NativePluginReceipt {
                    scope: *scope,
                    spec: spec.clone(),
                    owned,
                    version: None,
                    install_path: None,
                    status: Some("unverified".to_string()),
                    source_hash: None,
                    content_hash: None,
                    error: None,
                });
                rec.scope = *scope;
                rec.spec = spec.clone();
                rec.owned = owned;
                rec.status = Some("unverified".to_string());
                if let Some(r) = last_row {
                    rec.version = r.version;
                    rec.install_path = r.install_path;
                }
                rec.error = Some(err.to_string());
                ledger.entries.insert(k.clone(), rec);
                let _ = private_json(root, &state_file(state_dir), &ledger);
            }
            return Err(err);
        }
    }

    Ok(())
}

pub fn apply_plugins(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
    prefetched: &PrefetchedPluginSources,
    sources: &mut Sources,
) -> Result<(), ShellError> {
    let wanted = desired_claude_repo(shared, local)?;
    apply_plugins_for(
        root,
        &wanted,
        REPO_STATE_DIR,
        &[".claude/settings.json", ".claude/settings.local.json"],
        prefetched,
        sources,
    )
}

pub fn apply_global_plugins(
    root: &Path,
    plugins: &[NativePlugin],
    prefetched: &PrefetchedPluginSources,
    sources: &mut Sources,
) -> Result<(), ShellError> {
    let wanted = desired_claude_global(plugins)?;
    apply_plugins_for(
        root,
        &wanted,
        GLOBAL_STATE_DIR,
        &[".claude/settings.json"],
        prefetched,
        sources,
    )
}

// --- Antigravity workspace plugin staged validation ---

struct WorkspaceItem {
    scope: PluginScope,
    spec: NativePlugin,
    base: String,
}

fn workspace_items(
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<Vec<WorkspaceItem>, ShellError> {
    let mut items = Vec::new();
    for (list, scope) in [(shared, PluginScope::Project), (local, PluginScope::Local)] {
        for spec in list.iter().filter(|p| p.agent == "antigravity") {
            let base = if scope == PluginScope::Local {
                local_plugin_base(&spec.id)?
            } else {
                format!(".agents/plugins/{}", spec.id)
            };
            items.push(WorkspaceItem {
                scope,
                spec: spec.clone(),
                base,
            });
        }
    }
    Ok(items)
}

fn global_workspace_items(plugins: &[NativePlugin]) -> Vec<WorkspaceItem> {
    plugins
        .iter()
        .filter(|p| p.agent == "antigravity")
        .map(|spec| WorkspaceItem {
            scope: PluginScope::User,
            spec: spec.clone(),
            base: format!(".gemini/config/plugins/{}", spec.id),
        })
        .collect()
}

fn read_validations(root: &Path, validation_path: &str) -> Result<ValidationsFile, ShellError> {
    let default = json!({
        "schema": 1,
        "root": root.to_string_lossy(),
        "entries": {}
    });
    let raw: Value = read_json_or(root, validation_path, default)?;
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid workspace validation receipts"))?;
    let schema = obj.get("schema").and_then(|v| v.as_u64()).unwrap_or(0);
    let root_ok = match obj.get("root") {
        None => true,
        Some(v) => v.as_str().is_some_and(|s| same_path(Path::new(s), root)),
    };
    if schema != 1 || !obj.get("entries").is_some_and(|v| v.is_object()) || !root_ok {
        return Err(ShellError::runtime("Invalid workspace validation receipts"));
    }
    let mut parsed: ValidationsFile = serde_json::from_value(raw)
        .map_err(|_| ShellError::runtime("Invalid workspace validation receipts"))?;
    parsed.root = Some(root.to_string_lossy().into_owned());
    Ok(parsed)
}

fn validate_items<'a, F>(
    root: &Path,
    items: &[WorkspaceItem],
    validation_path: &str,
    outputs_for: F,
    removals: &BTreeSet<String>,
) -> Result<(), ShellError>
where
    F: Fn(PluginScope) -> &'a BTreeMap<String, Wanted>,
{
    let mut data = read_validations(root, validation_path)?;
    for item in items {
        let k = receipt_key(item.scope, &item.spec);
        let outputs = outputs_for(item.scope);
        let prefix = format!("{}/", item.base);
        let mut files = BTreeMap::new();
        for (p, w) in outputs {
            if !p.starts_with(&prefix) {
                continue;
            }
            let SnapshotEntry::File { mode, .. } = &w.value else {
                return Err(ShellError::runtime(
                    "Plugin staging only accepts regular files",
                ));
            };
            let bytes = snap_content_bytes(&w.value)?;
            files.insert(
                p[prefix.len()..].to_string(),
                Blob {
                    data: bytes,
                    mode: *mode,
                },
            );
        }
        if files.is_empty() {
            return Err(ShellError::runtime(format!(
                "No staged plugin content: {}",
                item.spec.id
            )));
        }

        let existing = safe_path(root, &item.base)?;
        let mut existing_hash = None;
        if lstat(&existing)?.is_some() {
            let existing_tree = tree_files(&existing, false)?;
            let extras: Vec<String> = existing_tree
                .keys()
                .filter(|p| {
                    !files.contains_key(*p) && !removals.contains(&format!("{}/{p}", item.base))
                })
                .cloned()
                .collect();
            if !extras.is_empty() {
                let sample: Vec<String> = extras.into_iter().take(5).collect();
                return Err(ShellError::runtime(format!(
                    "Unmanaged files in active plugin; move them outside the package before applying: {}",
                    sample.join(", ")
                )));
            }
            existing_hash = Some(payload_hash(&existing_tree)?);
        }

        let digest = payload_hash(&files)?;
        if let Some(prev) = data.entries.get(&k)
            && prev.status == "verified"
                && stable_key(&prev.spec)? == stable_key(&item.spec)?
                && prev.payload_hash.as_deref() == Some(digest.as_str())
                && existing_hash.as_deref() == Some(digest.as_str())
            {
                continue;
            }

        let temp = tempfile::Builder::new()
            .prefix("agent-env-validate-")
            .tempdir()
            .map_err(ShellError::from)?
            .keep();
        let temp_cleanup_dir = temp.clone();
        let _cleanup = register_process_cleanup(move || {
            let _ = fs::remove_dir_all(temp_cleanup_dir);
        });

        let validate_res: Result<(), ShellError> = (|| {
            if !available("agy") {
                return Err(ShellError::runtime(
                    "Antigravity validator unavailable; candidate is unverified and was not activated",
                ));
            }
            let ver_out = run_command(&["agy", "--version"], root, CommandOptions::default())?;
            let version = String::from_utf8_lossy(&ver_out).trim().to_string();
            if version.is_empty() {
                return Err(ShellError::runtime("Antigravity validator version unavailable"));
            }
            for (p, b) in &files {
                let snap = Some(SnapshotEntry::File {
                    data: b64_encode(&b.data),
                    mode: b.mode,
                });
                replace(&temp, p, &snap, None)?;
            }
            let temp_str = temp.to_string_lossy().into_owned();
            run_command(
                &["agy", "plugin", "validate", &temp_str],
                root,
                CommandOptions::default(),
            )?;
            if payload_hash(&tree_files(&temp, false)?)? != digest {
                return Err(ShellError::runtime(
                    "Validator modified the staged plugin; refusing activation",
                ));
            }
            data.entries.insert(
                k.clone(),
                ValidationEntry {
                    status: "verified".to_string(),
                    spec: item.spec.clone(),
                    payload_hash: Some(digest.clone()),
                    validator: Some(version),
                    error: None,
                },
            );
            private_json(root, validation_path, &data)?;
            Ok(())
        })();

        let _ = fs::remove_dir_all(&temp);
        drop(_cleanup);

        if let Err(e) = validate_res {
            data.entries.insert(
                k.clone(),
                ValidationEntry {
                    status: if available("agy") {
                        "failed".to_string()
                    } else {
                        "unverified".to_string()
                    },
                    spec: item.spec.clone(),
                    payload_hash: Some(digest),
                    validator: None,
                    error: Some(e.to_string()),
                },
            );
            let _ = private_json(root, validation_path, &data);
            return Err(e);
        }
    }
    Ok(())
}

fn prune_items(
    root: &Path,
    items: &[WorkspaceItem],
    validation_path: &str,
) -> Result<(), ShellError> {
    let mut data = read_validations(root, validation_path)?;
    let wanted: BTreeSet<String> = items
        .iter()
        .map(|i| receipt_key(i.scope, &i.spec))
        .collect();
    let before_len = data.entries.len();
    data.entries.retain(|k, _| wanted.contains(k));
    if data.entries.len() != before_len {
        private_json(root, validation_path, &data)?;
    }
    Ok(())
}

fn assert_items(
    root: &Path,
    items: &[WorkspaceItem],
    validation_path: &str,
) -> Result<(), ShellError> {
    let mut v = read_validations(root, validation_path)?;
    for item in items {
        let k = receipt_key(item.scope, &item.spec);
        let r = v.entries.get(&k).cloned();
        let check = (|| -> Result<(), ShellError> {
            let Some(ref rec) = r else {
                return Err(ShellError::runtime(format!(
                    "Active plugin differs from validated payload: {}",
                    item.spec.id
                )));
            };
            let active_hash = payload_hash(&tree_files(&safe_path(root, &item.base)?, false)?)?;
            if rec.status != "verified"
                || stable_key(&rec.spec)? != stable_key(&item.spec)?
                || rec.payload_hash.as_deref() != Some(active_hash.as_str())
            {
                return Err(ShellError::runtime(format!(
                    "Active plugin differs from validated payload: {}",
                    item.spec.id
                )));
            }
            Ok(())
        })();
        if let Err(e) = check {
            let mut next = r.unwrap_or(ValidationEntry {
                status: "failed".to_string(),
                spec: item.spec.clone(),
                payload_hash: None,
                validator: None,
                error: None,
            });
            next.spec = item.spec.clone();
            next.status = "failed".to_string();
            next.error = Some(e.to_string());
            v.entries.insert(k, next);
            let _ = private_json(root, validation_path, &v);
            return Err(e);
        }
    }
    Ok(())
}

fn pending_items(
    root: &Path,
    items: &[WorkspaceItem],
    validation_path: &str,
) -> Result<Vec<String>, ShellError> {
    let v = read_validations(root, validation_path)?;
    let mut result = Vec::new();
    let mut wanted = BTreeSet::new();
    for item in items {
        let k = receipt_key(item.scope, &item.spec);
        wanted.insert(k.clone());
        let r = v.entries.get(&k);
        let matches = match r {
            Some(rec) => {
                rec.status == "verified" && stable_key(&rec.spec)? == stable_key(&item.spec)?
            }
            None => false,
        };
        if !matches {
            let st = r.map(|rec| rec.status.as_str()).unwrap_or("unverified");
            result.push(format!("{k} workspace validation {st}"));
            continue;
        }
        let rec = r.unwrap();
        match safe_path(root, &item.base)
            .and_then(|p| tree_files(&p, false))
            .and_then(|f| payload_hash(&f))
        {
            Ok(h) => {
                if rec.payload_hash.as_deref() != Some(h.as_str()) {
                    result.push(format!("{k} validated content changed"));
                }
            }
            Err(_) => result.push(format!("{k} active package missing or unverified")),
        }
    }
    for (k, r) in &v.entries {
        if !wanted.contains(k) && r.status != "verified" {
            result.push(format!("{k} failed/unverified candidate requires reconciliation"));
        }
    }
    Ok(result)
}

pub fn validate_workspace_plugins(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
    sw: &BTreeMap<String, Wanted>,
    lw: &BTreeMap<String, Wanted>,
    removals: &BTreeSet<String>,
) -> Result<(), ShellError> {
    let items = workspace_items(shared, local)?;
    validate_items(
        root,
        &items,
        REPO_VALIDATION_PATH,
        |scope| if scope == PluginScope::Local { lw } else { sw },
        removals,
    )
}

pub fn validate_global_workspace_plugins(
    root: &Path,
    plugins: &[NativePlugin],
    generated: &BTreeMap<String, Wanted>,
    removals: &BTreeSet<String>,
) -> Result<(), ShellError> {
    let items = global_workspace_items(plugins);
    validate_items(root, &items, GLOBAL_VALIDATION_PATH, |_| generated, removals)
}

pub fn prune_workspace_validations(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<(), ShellError> {
    let items = workspace_items(shared, local)?;
    prune_items(root, &items, REPO_VALIDATION_PATH)
}

pub fn prune_global_workspace_validations(
    root: &Path,
    plugins: &[NativePlugin],
) -> Result<(), ShellError> {
    let items = global_workspace_items(plugins);
    prune_items(root, &items, GLOBAL_VALIDATION_PATH)
}

pub fn assert_workspace_payloads(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<(), ShellError> {
    let items = workspace_items(shared, local)?;
    assert_items(root, &items, REPO_VALIDATION_PATH)
}

pub fn assert_global_workspace_payloads(
    root: &Path,
    plugins: &[NativePlugin],
) -> Result<(), ShellError> {
    let items = global_workspace_items(plugins);
    assert_items(root, &items, GLOBAL_VALIDATION_PATH)
}

pub fn workspace_pending(
    root: &Path,
    shared: &[NativePlugin],
    local: &[NativePlugin],
) -> Result<Vec<String>, ShellError> {
    let items = workspace_items(shared, local)?;
    pending_items(root, &items, REPO_VALIDATION_PATH)
}

pub fn global_workspace_pending(
    root: &Path,
    plugins: &[NativePlugin],
) -> Result<Vec<String>, ShellError> {
    let items = global_workspace_items(plugins);
    pending_items(root, &items, GLOBAL_VALIDATION_PATH)
}

pub fn live_plugins(root: &Path) -> Vec<LivePluginEntry> {
    let mut result = Vec::new();
    for agent in ["claude", "codex", "agy"] {
        if !available(agent) {
            result.push(LivePluginEntry {
                agent: agent.to_string(),
                id: None,
                scope: None,
                project_path: None,
                enabled: None,
                version: None,
                errors: None,
                status: Some("CLI unavailable".to_string()),
                ownership: None,
            });
            continue;
        }
        match list_native_plugins(root, agent, LIVE_INVENTORY_TIMEOUT_MS) {
            Ok(rows) => {
                for r in rows {
                    result.push(LivePluginEntry {
                        agent: agent.to_string(),
                        id: r.id.or(r.plugin_id).or(r.name),
                        scope: Some(r.scope.unwrap_or_else(|| "unknown".to_string())),
                        project_path: r.project_path,
                        enabled: r.enabled,
                        version: r.version,
                        errors: Some(r.errors.unwrap_or_default()),
                        status: None,
                        ownership: None,
                    });
                }
            }
            Err(_) => {
                result.push(LivePluginEntry {
                    agent: agent.to_string(),
                    id: None,
                    scope: None,
                    project_path: None,
                    enabled: None,
                    version: None,
                    errors: None,
                    status: Some("inventory unverified".to_string()),
                    ownership: None,
                });
            }
        }
    }
    result
}
