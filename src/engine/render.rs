use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::conflicts::{
    Conflict, ConflictKind, Decision, OnDisk, Resolution, conflict_error, on_disk, unchanged,
};
use crate::engine::mcp::{MCP_RECEIPT_KIND, McpEntryReceipt, is_mcp_path, mcp_receipt_actual};
use crate::engine::model::{
    GlobalRecipe, GlobalSkill, NativePlugin, Recipe, RecipeScope, Skill, active_harness_set, parse_frontmatter,
    posix_dirname, posix_join, posix_relative, specialist_name, stable_key,
    validate_component, validate_id, validate_recipe_value,
};
use crate::engine::sources::Sources;
use crate::shell::platform::{EXACT_CHECKOUT, to_lf};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{
    Op, Snapshot, SnapshotEntry, file_snap, fingerprint, link_snap, lstat, parse_json_file,
    safe_path, same_path, same_snap, sha256_hex, snap_bytes, snap_text, snapshot, validate_relative,
};
use crate::shell::paths::home_dir;

pub const BEGIN_MARKER: &str = "<!-- agent-env:begin -->";
pub const END_MARKER: &str = "<!-- agent-env:end -->";

static HEX64_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static SHARED_SKILL_BASE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?\.agents/(?:skills|library|\.local/skills/[^/]+)/[^/]+)/SKILL\.md$").unwrap());
static FM_NAME_LINE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^name:.*$").unwrap());

#[derive(Debug, Clone)]
pub struct Wanted {
    pub value: SnapshotEntry,
    pub block: bool,
    pub bundle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub hash: String,
    pub owned: bool,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<bool>,
    /// Managed MCP servers in this file, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<BTreeMap<String, McpEntryReceipt>>,
    /// The user chose to keep their own version; `hash` is still AgentEnv's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<bool>,
}

impl Receipt {
    pub fn is_kept(&self) -> bool {
        self.kept == Some(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    pub schema: u32,
    pub manifest: String,
    pub recipe: Option<Value>,
    pub files: BTreeMap<String, Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftEntry {
    pub path: String,
    pub status: String,
}

#[derive(Debug, Clone, Default)]
pub struct ReconcileResult {
    pub records: BTreeMap<String, Receipt>,
    pub operations: Vec<Op>,
    pub observations: BTreeMap<String, Snapshot>,
    /// Files that need a decision; nothing may be applied while there are any.
    pub conflicts: Vec<Conflict>,
    /// Files that stay as the user has them.
    pub kept: Vec<String>,
    /// Files whose current content is replaced by the user's choice.
    pub replaced: Vec<String>,
    /// Directories that stand where a file or link belongs and must move away first.
    pub moved_directories: Vec<String>,
}

pub fn seal_lock(
    manifest: String,
    recipe_value: Option<Value>,
    files: BTreeMap<String, Receipt>,
) -> Result<Lock, ShellError> {
    let data = json!({
        "schema": 2,
        "manifest": manifest,
        "recipe": recipe_value,
        "files": files,
    });
    let integrity = stable_key(&data)?;
    Ok(Lock {
        schema: 2,
        manifest,
        recipe: recipe_value,
        files,
        integrity: Some(integrity),
    })
}

pub fn empty_lock() -> Lock {
    seal_lock(String::new(), None, BTreeMap::new()).expect("empty lock sealing cannot fail")
}

pub fn receipt_fingerprint(s: &Snapshot) -> Option<String> {
    match s {
        None => None,
        Some(SnapshotEntry::File { data, mode }) => fingerprint(&Some(SnapshotEntry::File {
            data: data.clone(),
            mode: if mode & 0o111 != 0 { 0o111 } else { 0 },
        })),
        Some(other) => fingerprint(&Some(other.clone())),
    }
}

pub fn managed_path(p: &str, global: bool) -> Result<(), ShellError> {
    validate_relative(p, false)?;
    let re = if global {
        &*crate::engine::model::MANAGED_HOME_PATH_RE
    } else {
        &*crate::engine::model::MANAGED_REPO_PATH_RE
    };
    if !re.is_match(p) {
        return Err(ShellError::runtime(format!(
            "Unrecognized managed path: {p}"
        )));
    }
    Ok(())
}

fn integrity_error() -> ShellError {
    ShellError::runtime(
        "Lock integrity mismatch (recipe or complete file inventory changed). Restore it from Git/backup; do not delete it to suppress the error.",
    )
}

pub fn validate_lock_value(raw: &Value, global: bool) -> Result<Lock, ShellError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime("Unsupported lock schema; preserve the lock for migration"))?;
    let schema = obj
        .get("schema")
        .and_then(|v| v.as_u64())
        .filter(|&s| s == 1 || s == 2)
        .ok_or_else(|| ShellError::runtime("Unsupported lock schema; preserve the lock for migration"))?;

    let mut expected_keys: Vec<&str> = if schema == 2 {
        vec!["schema", "manifest", "recipe", "files", "integrity"]
    } else {
        vec!["schema", "manifest", "recipe", "files"]
    };
    let mut actual_keys: Vec<&str> = obj.keys().map(|s| s.as_str()).collect();
    expected_keys.sort();
    actual_keys.sort();
    if actual_keys != expected_keys {
        return Err(ShellError::runtime("Invalid lock fields"));
    }

    let manifest = obj
        .get("manifest")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ShellError::runtime("Invalid manifest digest in lock"))?;
    if !manifest.is_empty() && !HEX64_RE.is_match(manifest) {
        return Err(ShellError::runtime("Invalid manifest digest in lock"));
    }

    let files_obj = obj
        .get("files")
        .and_then(|v| v.as_object())
        .ok_or_else(|| ShellError::runtime("Invalid file inventory in lock"))?;

    let recipe_val = obj.get("recipe").cloned().unwrap_or(Value::Null);
    if !manifest.is_empty() {
        validate_recipe_value(&recipe_val, global)?;
    } else if !recipe_val.is_null() || !files_obj.is_empty() {
        return Err(ShellError::runtime("Incomplete lock"));
    }

    let mut files = BTreeMap::new();
    for (p, raw_r) in files_obj {
        managed_path(p, global)?;
        let r_obj = raw_r
            .as_object()
            .ok_or_else(|| ShellError::runtime(format!("Invalid receipt: {p}")))?;
        let allowed = ["hash", "owned", "kind", "bundle", "created", "entries", "kept"];
        if !r_obj.keys().all(|k| allowed.contains(&k.as_str())) {
            return Err(ShellError::runtime(format!("Invalid receipt: {p}")));
        }
        let hash = r_obj
            .get("hash")
            .and_then(|v| v.as_str())
            .filter(|h| HEX64_RE.is_match(h))
            .ok_or_else(|| ShellError::runtime(format!("Invalid receipt: {p}")))?;
        let owned = r_obj
            .get("owned")
            .and_then(|v| v.as_bool())
            .ok_or_else(|| ShellError::runtime(format!("Invalid receipt: {p}")))?;
        let kind = r_obj
            .get("kind")
            .and_then(|v| v.as_str())
            .filter(|k| matches!(*k, "file" | "link" | "block" | MCP_RECEIPT_KIND))
            .ok_or_else(|| ShellError::runtime(format!("Invalid receipt: {p}")))?;
        let bundle = match r_obj.get("bundle") {
            None => None,
            Some(v) => {
                let s = v
                    .as_str()
                    .filter(|h| HEX64_RE.is_match(h))
                    .ok_or_else(|| ShellError::runtime(format!("Invalid bundle identity: {p}")))?;
                Some(s.to_string())
            }
        };
        let created = match r_obj.get("created") {
            None => None,
            Some(v) => {
                let b = v
                    .as_bool()
                    .ok_or_else(|| ShellError::runtime(format!("Invalid creation receipt: {p}")))?;
                Some(b)
            }
        };
        let kept = match r_obj.get("kept") {
            None => None,
            Some(v) => Some(
                v.as_bool()
                    .ok_or_else(|| ShellError::runtime(format!("Invalid receipt: {p}")))?,
            ),
        };
        let entries: Option<BTreeMap<String, McpEntryReceipt>> = match r_obj.get("entries") {
            None => None,
            Some(v) => Some(serde_json::from_value(v.clone()).map_err(|_| {
                ShellError::runtime(format!("Invalid MCP server receipt: {p}"))
            })?),
        };
        // Only named entries may be managed in a shared config file, never the file itself.
        let is_mcp = kind == MCP_RECEIPT_KIND;
        if (is_mcp && kept.is_some())
            || is_mcp != is_mcp_path(p)
            || is_mcp != entries.as_ref().is_some_and(|e| !e.is_empty()) {
            return Err(ShellError::runtime(format!("Invalid MCP server receipt: {p}")));
        }
        files.insert(
            p.clone(),
            Receipt {
                hash: hash.to_string(),
                owned,
                kind: kind.to_string(),
                bundle,
                created,
                kept,
                entries,
            },
        );
    }

    let integrity = if schema == 2 {
        let recorded = obj
            .get("integrity")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                integrity_error()
            })?;
        let mut without_integrity = obj.clone();
        without_integrity.remove("integrity");
        let computed = stable_key(&Value::Object(without_integrity))?;
        if recorded != computed {
            return Err(integrity_error());
        }
        Some(recorded.to_string())
    } else {
        None
    };

    Ok(Lock {
        schema: schema as u32,
        manifest: manifest.to_string(),
        recipe: if recipe_val.is_null() {
            None
        } else {
            Some(recipe_val)
        },
        files,
        integrity,
    })
}

fn block_text(text: &str) -> String {
    format!("{BEGIN_MARKER}\n{}\n{END_MARKER}", text.trim_end())
}

pub struct BlockRange<'a> {
    pub start: usize,
    pub stop: usize,
    pub raw: &'a str,
}

pub fn block_range(s: &str) -> Result<Option<BlockRange<'_>>, ShellError> {
    let starts = s.matches(BEGIN_MARKER).count();
    let ends = s.matches(END_MARKER).count();
    if starts != ends || starts > 1 {
        return Err(ShellError::runtime_with_help(
            "Malformed or duplicate AgentEnv instruction block",
            format!(
                "Leave exactly one block, from `{BEGIN_MARKER}` to `{END_MARKER}`, or delete every marker line and apply again to write a new block"
            ),
        ));
    }
    if starts == 0 {
        return Ok(None);
    }
    let start = s.find(BEGIN_MARKER).unwrap();
    let rel_stop = s[start..]
        .find(END_MARKER)
        .ok_or_else(|| ShellError::runtime("Invalid AgentEnv instruction marker order"))?;
    let stop = start + rel_stop + END_MARKER.len();
    Ok(Some(BlockRange {
        start,
        stop,
        raw: &s[start..stop],
    }))
}

/// Undoes what a checkout on Windows changes: the file with the line endings and executable bit it
/// was recorded with, if that explains the recorded hash, and otherwise the file as it is.
fn recorded_form(entry: SnapshotEntry, hash: &str) -> Result<SnapshotEntry, ShellError> {
    if !matches!(entry, SnapshotEntry::File { .. }) {
        return Ok(entry);
    }
    let raw = snap_content_bytes(&entry)?;
    for data in [&raw[..], &to_lf(&raw)] {
        for mode in [0o644, 0o755] {
            let candidate = file_snap(data, mode);
            if receipt_fingerprint(&candidate).as_deref() == Some(hash) {
                return Ok(candidate.unwrap());
            }
        }
    }
    Ok(entry)
}

/// Name the instruction file that a block error is about.
pub fn in_file(err: ShellError, path: &str) -> ShellError {
    match err {
        ShellError::Runtime { message, help } => ShellError::Runtime {
            message: format!("{message}: {path}"),
            help,
        },
        other => other,
    }
}

/// A managed path as messages show it: relative to the repository, or to `~` for the home directory.
fn shown_path(root: &Path, path: &str) -> String {
    let is_home = home_dir().is_ok_and(|home| same_path(&home, root));
    if is_home { format!("~/{path}") } else { path.to_string() }
}

/// The hash that a receipt of this kind would record for the given content, ignoring what a checkout
/// on Windows changes.
pub fn receipt_hash(content: &Snapshot, r: &Receipt) -> Result<Option<String>, ShellError> {
    match content {
        Some(SnapshotEntry::File { .. }) if r.kind == "block" => {
            Ok(block_range(&snap_text(content)?)?.map(|b| {
                let hash = sha256_hex(b.raw.as_bytes());
                if EXACT_CHECKOUT || hash == r.hash {
                    return hash;
                }
                sha256_hex(&to_lf(b.raw.as_bytes()))
            }))
        }
        Some(_) if r.kind == "block" => {
            Err(ShellError::runtime("Instruction file is not regular"))
        }
        Some(entry) if !EXACT_CHECKOUT => {
            Ok(receipt_fingerprint(&Some(recorded_form(entry.clone(), &r.hash)?)))
        }
        _ => Ok(receipt_fingerprint(content)),
    }
}

pub fn receipt_actual(root: &Path, p: &str, r: &Receipt) -> Result<Option<String>, ShellError> {
    let content = snapshot(root, p)?;
    if r.kind == MCP_RECEIPT_KIND {
        return mcp_receipt_actual(p, &content, r);
    }
    receipt_hash(&content, r).map_err(|e| in_file(e, &shown_path(root, p)))
}

fn shared_skill_bases<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in paths {
        if let Some(caps) = SHARED_SKILL_BASE_RE.captures(p)
            && let Some(m) = caps.get(1) {
                set.insert(m.as_str().to_string());
            }
    }
    set.into_iter().collect()
}

fn unmanageable(path: &str, reason: &ShellError) -> ShellError {
    ShellError::runtime_with_help(
        format!("Cannot manage a file inside a skill: {path} ({reason})"),
        "Move it out of the skill's folder and run the command again",
    )
}

fn extra_skill_paths(
    root: &Path,
    paths: &[&str],
    bases: &[String],
) -> Result<Vec<String>, ShellError> {
    let known: BTreeSet<&str> = paths.iter().copied().collect();
    let mut extras = Vec::new();
    for base in bases {
        let dir = safe_path(root, base)?;
        let Some(st) = lstat(&dir)? else {
            continue;
        };
        if !st.is_dir() || st.file_type().is_symlink() {
            return Err(ShellError::runtime(format!(
                "Unsafe shared skill directory: {base}"
            )));
        }
        // Notes in a local-only skill are the user's, and Git ignores them.
        if !base.starts_with(".agents/.local/") {
            walk_extras(root, base, &known, &mut extras)?;
        }
    }
    Ok(extras)
}

fn walk_extras(
    root: &Path,
    rel_dir: &str,
    known: &BTreeSet<&str>,
    extras: &mut Vec<String>,
) -> Result<(), ShellError> {
    let mut names: Vec<String> = Vec::new();
    for entry in fs::read_dir(safe_path(root, rel_dir)?)? {
        let entry = entry?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    for name in names {
        let p = format!("{rel_dir}/{name}");
        let stat = lstat(&safe_path(root, &p).map_err(|e| unmanageable(&p, &e))?)?
            .ok_or_else(|| ShellError::runtime(format!("File disappeared during inspection: {p}")))?;
        if stat.is_dir() && !stat.file_type().is_symlink() {
            walk_extras(root, &p, known, extras)?;
        } else if !known.contains(p.as_str()) {
            extras.push(p);
        }
    }
    Ok(())
}

pub fn drift(root: &Path, lock: &Lock) -> Result<Vec<DriftEntry>, ShellError> {
    let mut changes = Vec::new();
    for (p, r) in &lock.files {
        let status = match unchanged(root, p, r)? {
            None => "missing",
            Some(false) if !r.is_kept() => "modified",
            Some(_) => continue,
        };
        changes.push(DriftEntry {
            path: p.clone(),
            status: status.to_string(),
        });
    }
    let keys: Vec<&str> = lock.files.keys().map(|s| s.as_str()).collect();
    let bases = shared_skill_bases(keys.iter().copied());
    for extra in extra_skill_paths(root, &keys, &bases)? {
        changes.push(DriftEntry {
            path: extra,
            status: "unmanaged package file".to_string(),
        });
    }
    Ok(changes)
}

fn add_wanted(
    wanted: &mut BTreeMap<String, Wanted>,
    p: String,
    v: Wanted,
    global: bool,
) -> Result<(), ShellError> {
    managed_path(&p, global)?;
    if let Some(old) = wanted.get(&p)
        && (old.block != v.block || !same_snap(&Some(old.value.clone()), &Some(v.value.clone()))) {
            return Err(ShellError::runtime(format!("Generated path collision: {p}")));
        }
    wanted.insert(p, v);
    Ok(())
}

fn emit_text(
    wanted: &mut BTreeMap<String, Wanted>,
    p: String,
    text: &str,
    block: bool,
    global: bool,
) -> Result<(), ShellError> {
    let body = if block {
        block_text(text)
    } else {
        text.to_string()
    };
    let snap = file_snap(body.as_bytes(), 0o644).unwrap();
    add_wanted(
        wanted,
        p,
        Wanted {
            value: snap,
            block,
            bundle: None,
        },
        global,
    )
}

enum BundleSpec<'a> {
    Skill(&'a Skill),
    Plugin(&'a NativePlugin),
}

fn compile_bundle(
    root: &Path,
    wanted: &mut BTreeMap<String, Wanted>,
    prior: &Lock,
    sources: &mut Sources,
    base: &str,
    spec: BundleSpec<'_>,
    global: bool,
) -> Result<(), ShellError> {
    let group = match spec {
        BundleSpec::Skill(s) => stable_key(&json!({
            "adapter": 1,
            "base": base,
            "spec": s,
            "kind": "skill",
        }))?,
        BundleSpec::Plugin(p) => stable_key(&json!({
            "adapter": 1,
            "base": base,
            "spec": p,
            "kind": "plugin",
        }))?,
    };
    let old: Vec<(&String, &Receipt)> = prior
        .files
        .iter()
        .filter(|(_, r)| r.bundle.as_deref() == Some(group.as_str()))
        .collect();
    // Without its main file, what is left of a bundle is not the whole of it.
    let main_file = match spec {
        BundleSpec::Skill(_) => "/SKILL.md",
        BundleSpec::Plugin(_) => "/plugin.json",
    };

    if prior.schema == 2 && old.iter().any(|(p, _)| p.ends_with(main_file)) {
        let mut all_match = true;
        for (p, r) in &old {
            if !r.is_kept() && unchanged(root, p, r)? != Some(true) {
                all_match = false;
                break;
            }
        }
        if all_match {
            for (p, r) in old {
                let snap = match on_disk(root, p)? {
                    OnDisk::Entry(Some(entry)) if EXACT_CHECKOUT => entry,
                    OnDisk::Entry(Some(entry)) => recorded_form(entry, &r.hash)?,
                    // Reconciliation leaves a kept path alone, so its content is not used.
                    _ if r.is_kept() => file_snap(b"", 0o644).unwrap(),
                    _ => {
                        return Err(ShellError::runtime(format!(
                            "Missing cached bundle file: {p}"
                        )));
                    }
                };
                add_wanted(
                    wanted,
                    p.clone(),
                    Wanted {
                        value: snap,
                        block: false,
                        bundle: Some(group.clone()),
                    },
                    global,
                )?;
            }
            return Ok(());
        }
    }

    let blobs = match spec {
        BundleSpec::Skill(s) => sources.skill(s)?,
        BundleSpec::Plugin(p) => {
            let sub = p.path.as_deref().unwrap_or(".");
            let b = sources.tree(&p.repo, &p.revision, sub, false)?;
            let (desc, desc_path) = if let Some(d) = b.get(".antigravity-plugin/plugin.json") {
                (Some(d), ".antigravity-plugin/plugin.json")
            } else {
                (b.get("plugin.json"), "plugin.json")
            };
            let valid = match desc {
                Some(d) => {
                    let parsed: Value =
                        parse_json_file(&String::from_utf8_lossy(&d.data), desc_path)?;
                    parsed.get("name").and_then(|v| v.as_str()) == Some(p.id.as_str())
                }
                None => false,
            };
            if !valid {
                return Err(ShellError::runtime("Not a matching Antigravity plugin bundle"));
            }
            b
        }
    };

    for (p, b) in blobs {
        validate_relative(&p, false)?;
        let target = posix_join(base, &p);
        let snap = file_snap(&b.data, b.mode).unwrap();
        add_wanted(
            wanted,
            target,
            Wanted {
                value: snap,
                block: false,
                bundle: Some(group.clone()),
            },
            global,
        )?;
    }
    Ok(())
}

fn machine_conflict(path: &str, is_block: bool) -> ShellError {
    if is_block {
        return ShellError::runtime_with_help(
            format!("AgentEnv's block was changed in ~/{path}"),
            format!("Move your own text out of the block, delete the block from `{BEGIN_MARKER}` to `{END_MARKER}`, and run the command again; AgentEnv then writes it anew and leaves the rest of the file alone"),
        );
    }
    ShellError::runtime_with_help(
        format!("File in your home directory differs from what AgentEnv would write: ~/{path}"),
        "Move your version somewhere else and run the command again; AgentEnv then writes its own",
    )
}

fn global_library_base(name: &str) -> String {
    format!(".agent-env/library/skills/{name}")
}

pub fn compile_global(
    root: &Path,
    g: &GlobalRecipe,
    prior: &Lock,
    sources: &mut Sources,
) -> Result<BTreeMap<String, Wanted>, ShellError> {
    // Report edits before downloading anything.
    for (p, r) in &prior.files {
        if unchanged(root, p, r)? == Some(false) {
            return Err(machine_conflict(p, r.kind == "block"));
        }
    }
    let mut wanted = BTreeMap::new();
    let harnesses = active_harness_set(g.harnesses.as_deref());
    if !g.architecture.is_empty() {
        emit_text(
            &mut wanted,
            ".agent-env/library/architecture-rules.md".to_string(),
            &g.architecture,
            false,
            true,
        )?;
    }
    let instructions = if !g.protocol.is_empty() {
        if !g.architecture.is_empty() {
            format!(
                "{}\nFor structural work, read the detailed architecture reference at ~/.agent-env/library/architecture-rules.md.\n",
                g.protocol
            )
        } else {
            format!("{}\n", g.protocol)
        }
    } else {
        let load = |name: &str| {
            if g.skills.iter().any(|s| s.skill.name == name && s.library) {
                format!(
                    "use the repository's `{name}` skill if it has one, otherwise read ~/{}/SKILL.md",
                    global_library_base(name)
                )
            } else {
                format!("load the `{name}` skill")
            }
        };
        format!(
            "AgentEnv global setup. Follow the current repository's instructions and verification commands first.\nFor general engineering/verification rules, {}.\nWhen designing or coding new modules/boundaries or performing code/architecture reviews, {}.\n",
            load("engineering-protocol"),
            load("architecture-rules"),
        )
    };
    if harnesses.contains("claude") {
        emit_text(&mut wanted, ".claude/CLAUDE.md".to_string(), &instructions, true, true)?;
    }
    if harnesses.contains("codex") {
        emit_text(&mut wanted, ".codex/AGENTS.md".to_string(), &instructions, true, true)?;
    }
    if harnesses.contains("antigravity") {
        emit_text(&mut wanted, ".gemini/GEMINI.md".to_string(), &instructions, true, true)?;
    }

    if harnesses.contains("copilot") {
        emit_text(
            &mut wanted,
            ".copilot/copilot-instructions.md".to_string(),
            &instructions,
            true,
            true,
        )?;
    }

    // Codex, Cursor and Copilot read ~/.agents/skills directly.
    let mut link_dirs = Vec::new();
    if harnesses.contains("claude") {
        link_dirs.push(".claude/skills");
    }
    if harnesses.contains("antigravity") {
        link_dirs.push(".gemini/config/skills");
        link_dirs.push(".gemini/antigravity-cli/skills");
    }

    for GlobalSkill { skill: s, library } in &g.skills {
        let safe_name = validate_id(&s.name)?;
        let base = if *library {
            global_library_base(&safe_name)
        } else {
            format!(".agents/skills/{safe_name}")
        };
        compile_bundle(root, &mut wanted, prior, sources, &base, BundleSpec::Skill(s), true)?;
        if *library {
            continue;
        }
        for dir in &link_dirs {
            let p = format!("{dir}/{}", s.name);
            let rel = posix_relative(posix_dirname(&p), &base);
            add_wanted(
                &mut wanted,
                p,
                Wanted {
                    value: link_snap(rel).unwrap(),
                    block: false,
                    bundle: None,
                },
                true,
            )?;
        }
    }

    if harnesses.contains("antigravity") {
        for p in g.plugins.iter().filter(|pl| pl.agent == "antigravity") {
            let base = format!(".gemini/config/plugins/{}", validate_id(&p.id)?);
            compile_bundle(root, &mut wanted, prior, sources, &base, BundleSpec::Plugin(p), true)?;
        }
    }
    Ok(wanted)
}

pub fn compile_repo(
    root: &Path,
    r: &Recipe,
    prior: &Lock,
    sources: &mut Sources,
    local: bool,
    harness_override: Option<&[String]>,
) -> Result<BTreeMap<String, Wanted>, ShellError> {
    let mut wanted = BTreeMap::new();
    let harnesses = active_harness_set(harness_override.or(r.harnesses.as_deref()));
    let has_claude = harnesses.contains("claude");
    let has_codex = harnesses.contains("codex");
    let has_antigravity = harnesses.contains("antigravity");
    let has_cursor = harnesses.contains("cursor");
    let has_copilot = harnesses.contains("copilot");
    let has_agents_doc = has_codex || has_antigravity || has_cursor || has_copilot;
    let root_doc_name = if has_agents_doc { "AGENTS.md" } else { "CLAUDE.md" };

    let mut route = Vec::new();
    let mut components = Vec::new();
    let emit_routing = !local && (!r.scopes.is_empty() || !r.plugins.is_empty() || !r.architecture.is_empty());
    let arch_guidance = if !r.architecture.is_empty() {
        "Read .agents/library/architecture-rules.md when planning structural changes. Keep architecture, boundaries and verification consistent."
    } else {
        "Load the architecture-rules skill when designing or coding new modules/boundaries or performing code/architecture reviews. Keep architecture, boundaries and verification consistent."
    };

    if !r.architecture.is_empty() {
        emit_text(
            &mut wanted,
            ".agents/library/architecture-rules.md".to_string(),
            &r.architecture,
            false,
            false,
        )?;
    }

    for scope in &r.scopes {
        validate_component(&scope.path)?;
        let mut names = Vec::new();
        for s in &scope.skills {
            let base = r.skill_base(scope, s)?;
            // Another component may already have placed the same skill here.
            if !wanted.contains_key(&format!("{base}/SKILL.md")) {
                compile_bundle(root, &mut wanted, prior, sources, &base, BundleSpec::Skill(s), false)?;
            }
            if has_claude && s.policy != "private" {
                let p = posix_join(r.skill_home(scope, s), &format!(".claude/skills/{}", s.name));
                let rel = posix_relative(posix_dirname(&p), &base);
                add_wanted(
                    &mut wanted,
                    p,
                    Wanted {
                        value: link_snap(rel).unwrap(),
                        block: false,
                        bundle: None,
                    },
                    false,
                )?;
            }
        }

        for agent in &scope.agents {
            let n = specialist_name(&scope.path, &agent.name)?;
            names.push(n.clone());
            let desc = if scope.path == "." {
                agent.description.clone()
            } else {
                format!("{} Component: {}.", agent.description, scope.path)
            };
            let mut refs = Vec::new();
            for dep_name in &agent.skills {
                let spec = scope
                    .skills
                    .iter()
                    .find(|v| v.name == *dep_name)
                    .ok_or_else(|| {
                        ShellError::runtime(format!("Missing skill for specialist: {dep_name}"))
                    })?;
                refs.push(format!(
                    "- {}/SKILL.md",
                    r.skill_base(scope, spec)?
                ));
            }
            let start_line = if scope.path == "." {
                format!("Start at the repository root and read {root_doc_name}.")
            } else {
                format!(
                    "Start at the repository root; read its {root_doc_name} and {}.",
                    posix_join(&scope.path, root_doc_name)
                )
            };
            let mut body_lines = vec![
                format!(
                    "You are the {} specialist for {}. Own the work this role describes and verify it.",
                    agent.name,
                    if scope.path == "." {
                        "the whole repository"
                    } else {
                        scope.path.as_str()
                    }
                ),
                start_line,
                arch_guidance.to_string(),
            ];
            if !refs.is_empty() {
                body_lines.push(
                    "Read these repository-root-relative skill files only when relevant to the task. Do not preload all instructions:"
                        .to_string(),
                );
                body_lines.extend(refs);
            }
            let trimmed_body = agent.body.trim();
            if !trimmed_body.is_empty() {
                body_lines.push(trimmed_body.to_string());
            }
            body_lines.push(
                "You may inspect other components to understand contracts. Coordinate cross-component writes with the parent; delegate through native subagents only if supported, otherwise return a request to the coordinator. Keep release/signing changes explicitly authorized. Return concise changes, checks, evidence and unresolved risks."
                    .to_string(),
            );
            let body = body_lines.join("\n");
            let desc_json = serde_json::to_string(&desc).unwrap();
            let n_json = serde_json::to_string(&n).unwrap();
            let body_json = serde_json::to_string(&body).unwrap();

            if has_antigravity {
                emit_text(
                    &mut wanted,
                    format!(".agents/agents/{n}/agent.md"),
                    &format!("---\nname: {n}\ndescription: {desc_json}\nsubagent: true\n{}---\n\n{body}\n", agent.settings.antigravity_frontmatter()),
                    false,
                    false,
                )?;
            }
            if has_claude {
                emit_text(
                    &mut wanted,
                    format!(".claude/agents/{n}.md"),
                    &format!("---\nname: {n}\ndescription: {desc_json}\n{}---\n\n{body}\n", agent.settings.claude_frontmatter()),
                    false,
                    false,
                )?;
            }
            if has_codex {
                emit_text(
                    &mut wanted,
                    format!(".codex/agents/{n}.toml"),
                    &format!("name = {n_json}\ndescription = {desc_json}\n{}developer_instructions = {body_json}\n", agent.settings.codex_toml()),
                    false,
                    false,
                )?;
            }
            if has_cursor {
                emit_text(
                    &mut wanted,
                    format!(".cursor/agents/{n}.md"),
                    &format!("---\nname: {n}\ndescription: {desc_json}\n{}---\n\n{body}\n", agent.settings.cursor_frontmatter()),
                    false,
                    false,
                )?;
            }
            if has_copilot {
                emit_text(
                    &mut wanted,
                    format!(".github/agents/{n}.agent.md"),
                    &format!("---\nname: {n}\ndescription: {desc_json}\n{}---\n\n{body}\n", agent.settings.copilot_frontmatter()),
                    false,
                    false,
                )?;
            }
            route.push(format!("- {n}: {desc}"));
        }

        if emit_routing && scope.path != "." {
            let profile_summary = if scope.profiles.is_empty() {
                "external skills".to_string()
            } else {
                scope.profiles.join(", ")
            };
            let specialist_summary = if names.is_empty() {
                String::new()
            } else {
                format!("; native specialists: {}", names.join(", "))
            };
            components.push(format!("{} ({profile_summary})", scope.path));
            let discoverable: Vec<&str> = scope
                .skills
                .iter()
                .filter(|s| s.policy != "private")
                .map(|s| s.name.as_str())
                .collect();
            // Skills at the root no longer show which component they are for, so name them.
            let skill_summary = if r.skill_layout.is_some() && !discoverable.is_empty() {
                format!("the relevant skills for this component: {}", discoverable.join(", "))
            } else {
                "the relevant local skills".to_string()
            };
            let component_body = format!(
                "Component: {}. Profiles: {profile_summary}.\nUse the repository architecture and {skill_summary}{specialist_summary}.\nVerify using this component's actual checks and tests.",
                scope.path
            );
            if has_agents_doc {
                emit_text(
                    &mut wanted,
                    posix_join(&scope.path, "AGENTS.md"),
                    &component_body,
                    true,
                    false,
                )?;
                if has_claude {
                    emit_text(
                        &mut wanted,
                        posix_join(&scope.path, "CLAUDE.md"),
                        "@AGENTS.md",
                        true,
                        false,
                    )?;
                }
            } else if has_claude {
                emit_text(
                    &mut wanted,
                    posix_join(&scope.path, "CLAUDE.md"),
                    &component_body,
                    true,
                    false,
                )?;
            }
        }
    }

    if emit_routing {
        let mut lines = vec![
            "AgentEnv project routing. Keep this coordinator context concise. Follow the repository's existing instructions and conventions."
                .to_string(),
            if !r.architecture.is_empty() {
                "All code work follows cohesive domain boundaries, dependency direction, explicit contracts, vertical slices where appropriate and relevant verification. Read .agents/library/architecture-rules.md for structural work."
            } else {
                "Load the architecture-rules skill when designing or coding new modules, boundaries, or abstractions, and when performing architecture or code reviews."
            }
            .to_string(),
            "For cross-component work, settle requirements and interface contracts, delegate substantial component tasks to the native specialists, then integrate and verify. Small changes may stay in the main context. Do not preload all skills or ask AgentEnv to route tasks."
                .to_string(),
        ];
        for c in &components {
            lines.push(format!("- Component: {c}"));
        }
        if !route.is_empty() {
            lines.push("Available specialist roles:".to_string());
            lines.extend(route);
        }
        lines.push(
            "A specialist can read other components but should coordinate writes; if nested delegation is unavailable, the parent assigns follow-up work. Detailed specialist-only knowledge is outside automatic discovery. Do not publish, rotate credentials or make production changes without explicit authorization."
                .to_string(),
        );
        let root_routing_body = lines.join("\n");
        if has_agents_doc {
            emit_text(&mut wanted, "AGENTS.md".to_string(), &root_routing_body, true, false)?;
            if has_claude {
                emit_text(&mut wanted, "CLAUDE.md".to_string(), "@AGENTS.md", true, false)?;
            }
        } else if has_claude {
            emit_text(&mut wanted, "CLAUDE.md".to_string(), &root_routing_body, true, false)?;
        }
    }

    if has_antigravity {
        for p in r.plugins.iter().filter(|p| p.agent == "antigravity") {
            let base = format!(".agents/plugins/{}", validate_id(&p.id)?);
            compile_bundle(root, &mut wanted, prior, sources, &base, BundleSpec::Plugin(p), false)?;
        }
    }

    if local {
        return localize(&wanted, r, &harnesses);
    }
    Ok(wanted)
}

pub fn local_plugin_base(name: &str) -> Result<String, ShellError> {
    Ok(format!(".agents/.local/plugins/{}", validate_id(name)?))
}

fn local_skill_name(name: &str) -> Result<String, ShellError> {
    let valid = validate_id(name)?;
    if valid.len() <= 48 {
        Ok(format!("agent-env-local-{valid}"))
    } else {
        let digest = sha256_hex(valid.as_bytes());
        Ok(format!("agent-env-local-{}-{}", &valid[..35], &digest[..12]))
    }
}

fn rewrite_frontmatter_name(raw: &str, new_name: &str) -> Result<String, ShellError> {
    let fm = parse_frontmatter(raw)
        .ok_or_else(|| ShellError::runtime("Local skill SKILL.md requires YAML frontmatter"))?;
    let updated_header = FM_NAME_LINE_RE.replace(&fm.header, format!("name: {new_name}"));
    Ok(format!("---\n{updated_header}\n---\n{}", fm.body))
}

/// Where a skill is installed: its own folder first, then the links to it.
pub fn skill_places(
    r: &Recipe,
    scope: &RecipeScope,
    skill: &Skill,
    local: bool,
) -> Result<Vec<String>, ShellError> {
    let home = r.skill_home(scope, skill);
    if !local {
        let link = posix_join(home, &format!(".claude/skills/{}", skill.name));
        return Ok(vec![r.skill_base(scope, skill)?, link]);
    }
    let name = local_skill_name(&skill.name)?;
    Ok(vec![
        local_skill_base(home, &name),
        posix_join(home, &format!(".agents/skills/{name}")),
        posix_join(home, &format!(".claude/skills/{name}")),
    ])
}

fn local_skill_base(home: &str, local_name: &str) -> String {
    format!(".agents/.local/skills/{}/{local_name}", &sha256_hex(home.as_bytes())[..12])
}

fn localize(
    wanted: &BTreeMap<String, Wanted>,
    r: &Recipe,
    harnesses: &BTreeSet<String>,
) -> Result<BTreeMap<String, Wanted>, ShellError> {
    let mut result = BTreeMap::new();
    for (p, v) in wanted {
        if p.starts_with(".agents/.local/") {
            result.insert(p.clone(), v.clone());
        }
    }
    let mut skill_link_dirs = Vec::new();
    if ["codex", "antigravity", "cursor", "copilot"].iter().any(|h| harnesses.contains(*h)) {
        skill_link_dirs.push(".agents/skills");
    }
    if harnesses.contains("claude") {
        skill_link_dirs.push(".claude/skills");
    }

    for scope in &r.scopes {
        for spec in &scope.skills {
            let from = r.skill_base(scope, spec)?;
            let home = r.skill_home(scope, spec);
            let local_name = local_skill_name(&spec.name)?;
            let to = local_skill_base(home, &local_name);
            let from_prefix = format!("{from}/");
            let skill_md_path = format!("{from}/SKILL.md");

            for (p, v) in wanted {
                if !p.starts_with(&from_prefix) {
                    continue;
                }
                let output = if *p == skill_md_path {
                    if let SnapshotEntry::File { mode, .. } = &v.value {
                        let raw = snap_text(&Some(v.value.clone()))?;
                        let rewritten = rewrite_frontmatter_name(&raw, &local_name)?;
                        Wanted {
                            value: file_snap(rewritten.as_bytes(), *mode).unwrap(),
                            block: v.block,
                            bundle: v.bundle.clone(),
                        }
                    } else {
                        v.clone()
                    }
                } else {
                    v.clone()
                };
                result.insert(format!("{to}{}", &p[from.len()..]), output);
            }

            if spec.policy != "private" {
                for dir in &skill_link_dirs {
                    let alias = posix_join(home, &format!("{dir}/{local_name}"));
                    let rel = posix_relative(posix_dirname(&alias), &to);
                    result.insert(
                        alias,
                        Wanted {
                            value: link_snap(rel).unwrap(),
                            block: false,
                            bundle: None,
                        },
                    );
                }
            }
        }
    }

    if harnesses.contains("antigravity") {
        for p in r.plugins.iter().filter(|p| p.agent == "antigravity") {
            let from = format!(".agents/plugins/{}", validate_id(&p.id)?);
            let to = local_plugin_base(&p.id)?;
            let from_prefix = format!("{from}/");
            for (name, v) in wanted {
                if name.starts_with(&from_prefix) {
                    result.insert(format!("{to}{}", &name[from.len()..]), v.clone());
                }
            }
            let alias = format!(".agents/plugins/agent-env-local-{}", p.id);
            let rel = posix_relative(posix_dirname(&alias), &to);
            result.insert(
                alias,
                Wanted {
                    value: link_snap(rel).unwrap(),
                    block: false,
                    bundle: None,
                },
            );
        }
    }
    Ok(result)
}

fn strip_block_cleanly(original: &str, start: usize, stop: usize) -> String {
    let mut before = &original[..start];
    let mut after = &original[stop..];
    if let Some(rest) = after.strip_prefix("\r\n") {
        after = rest;
    } else if let Some(rest) = after.strip_prefix('\n') {
        after = rest;
    }
    if let Some(prefix) = before.strip_suffix("\r\n\r\n") {
        before = &original[..prefix.len() + 2];
    } else if let Some(prefix) = before.strip_suffix("\n\n") {
        before = &original[..prefix.len() + 1];
    }
    format!("{before}{after}")
}

/// Reconcile without any choice about conflicting files: the first one is an error.
pub fn reconcile(
    root: &Path,
    desired: &BTreeMap<String, Wanted>,
    old: &Lock,
    global: bool,
) -> Result<ReconcileResult, ShellError> {
    let result = reconcile_with(root, desired, old, global, &Resolution::default())?;
    match result.conflicts.first() {
        None => Ok(result),
        Some(c) if global => Err(machine_conflict(&c.path, desired.get(&c.path).is_some_and(|w| w.block))),
        Some(_) => Err(conflict_error(&result.conflicts, true)),
    }
}

/// The content AgentEnv compares and records for a path: the marked block or the whole entry.
fn expected_hash(w: &Wanted) -> Result<String, ShellError> {
    let snap = Some(w.value.clone());
    if w.block {
        return Ok(sha256_hex(snap_text(&snap)?.as_bytes()));
    }
    Ok(receipt_fingerprint(&snap).expect("a wanted entry has content"))
}

fn wanted_kind(w: &Wanted) -> &'static str {
    match &w.value {
        _ if w.block => "block",
        SnapshotEntry::File { .. } => "file",
        SnapshotEntry::Link { .. } => "link",
    }
}

fn kept_receipt(
    wanted: Option<&Wanted>,
    previous: Option<&Receipt>,
) -> Result<Option<Receipt>, ShellError> {
    let mut receipt = match (wanted, previous) {
        // A reused bundle carries what is on disk, not AgentEnv's version, so keep the old hash.
        (Some(w), Some(prev)) if w.bundle.is_some() && w.bundle == prev.bundle => prev.clone(),
        (Some(w), prev) => Receipt {
            hash: expected_hash(w)?,
            owned: prev.is_some_and(|r| r.owned),
            kind: wanted_kind(w).to_string(),
            bundle: w.bundle.clone(),
            created: prev.and_then(|r| r.created),
            kept: None,
            entries: None,
        },
        // No longer part of its bundle, which must not look cached because of this one file.
        (None, Some(prev)) => Receipt { bundle: None, ..prev.clone() },
        (None, None) => return Ok(None),
    };
    receipt.kept = Some(true);
    Ok(Some(receipt))
}

/// Compare what should be on disk with what is. Files that differ are settled by `resolution` or
/// returned as conflicts. `old` must have passed through `mark_kept` for `resolution` to apply to
/// files that were kept earlier.
pub fn reconcile_with(
    root: &Path,
    desired: &BTreeMap<String, Wanted>,
    old: &Lock,
    global: bool,
    resolution: &Resolution,
) -> Result<ReconcileResult, ShellError> {
    let mut out = ReconcileResult::default();
    let desired_bases = shared_skill_bases(desired.keys().map(|s| s.as_str()));
    let in_desired_skill = |p: &str| {
        desired_bases
            .iter()
            .any(|b| p.strip_prefix(b.as_str()).is_some_and(|rest| rest.starts_with('/')))
    };

    let mut all_paths = BTreeSet::new();
    for k in desired.keys() {
        all_paths.insert(k.clone());
    }
    for (k, receipt) in &old.files {
        // `reconcile_mcp` handles files that AgentEnv manages by entry.
        if receipt.kind != MCP_RECEIPT_KIND {
            all_paths.insert(k.clone());
        }
    }

    // Everything recorded inside a directory that the user keeps is kept with it.
    let mut kept_directories: Vec<String> = Vec::new();
    for p in all_paths {
        managed_path(&p, global)?;
        let wanted = desired.get(&p);
        let previous = old.files.get(&p);
        let (mut before, is_directory) = match on_disk(root, &p)? {
            OnDisk::Entry(entry) => {
                out.observations.insert(p.clone(), entry.clone());
                (entry, false)
            }
            // The new version has a folder here too. The old file is gone, and what is inside is
            // settled file by file.
            OnDisk::Directory if wanted.is_none() && folder_member(desired, &p).is_some() => continue,
            OnDisk::Directory => (None, true),
        };

        let keep = |out: &mut ReconcileResult| -> Result<(), ShellError> {
            if (wanted.is_some() || in_desired_skill(&p))
                && let Some(receipt) = kept_receipt(wanted, previous)? {
                    out.records.insert(p.clone(), receipt);
                }
            out.kept.push(p.clone());
            Ok(())
        };
        let inside_kept = kept_directories.iter().any(|d| p.starts_with(d.as_str()));
        if (previous.is_some_and(Receipt::is_kept) || inside_kept) && (before.is_some() || is_directory) {
            if is_directory {
                kept_directories.push(format!("{p}/"));
            }
            keep(&mut out)?;
            continue;
        }

        let is_block = wanted.is_some_and(|w| w.block)
            || previous.is_some_and(|prev| prev.kind == "block");
        let replaces_link = is_block && matches!(before, Some(SnapshotEntry::Link { .. }));
        let merged_text = resolution.merged_text(&p);
        let original = if let Some(text) = merged_text {
            text.to_string()
        } else if is_block && before.is_some() && !replaces_link {
            snap_text(&before)?
        } else {
            String::new()
        };
        let existing_block = block_range(&original)
            .map_err(|e| in_file(e, &shown_path(root, &p)))?;
        let next = match wanted {
            Some(w) if is_block => Some(snap_text(&Some(w.value.clone()))?),
            _ => None,
        };
        let wanted_snap = wanted.map(|w| w.value.clone());
        let identical = if is_block {
            match (&existing_block, &next) {
                (Some(b), Some(n)) => {
                    b.raw == n
                        || (!EXACT_CHECKOUT && *to_lf(b.raw.as_bytes()) == *n.as_bytes())
                }
                (b, n) => b.is_none() && n.is_none(),
            }
        } else {
            let wanted_hash = receipt_fingerprint(&wanted_snap);
            let found = match (&before, &wanted_hash) {
                (Some(entry), Some(hash)) if !EXACT_CHECKOUT => {
                    Some(recorded_form(entry.clone(), hash)?)
                }
                _ => before.clone(),
            };
            receipt_fingerprint(&found) == wanted_hash
        } && !is_directory
            && !replaces_link;

        let edited = match previous {
            Some(_) if merged_text.is_some() => true,
            Some(prev) => unchanged(root, &p, prev)? == Some(false),
            None => false,
        };
        let occupied = is_directory
            || if is_block {
                replaces_link || existing_block.is_some()
            } else {
                before.is_some()
            };
        let owned_before = previous.is_some_and(|prev| prev.owned);
        // A folder that holds nothing but files being retired goes away with them.
        let makes_way = is_directory && wanted.is_some() && only_retired_files(root, &p, desired, old)?;
        // Where the new version has a folder, a file cannot stay unless the user keeps it.
        let blocks_folder = before.is_some() && folder_member(desired, &p).is_some();
        let kind = if identical || makes_way {
            None
        } else if edited {
            Some(ConflictKind::Edited)
        } else if (wanted.is_some() || blocks_folder) && occupied && !owned_before {
            Some(ConflictKind::Existing)
        } else {
            None
        };
        let mut replacing = false;
        if let Some(kind) = kind {
            match resolution.decide(&p) {
                Decision::Ask => {
                    out.conflicts.push(Conflict {
                        path: p.clone(),
                        kind,
                        expected: wanted_snap,
                        actual: match &existing_block {
                            Some(b) => file_snap(b.raw.as_bytes(), 0o644),
                            None => before,
                        },
                    });
                    continue;
                }
                Decision::Keep => {
                    if is_directory {
                        kept_directories.push(format!("{p}/"));
                    }
                    keep(&mut out)?;
                    continue;
                }
                // Retiring a path never touches content that was not AgentEnv's to begin with.
                Decision::Overwrite if wanted.is_some() || owned_before || blocks_folder => {
                    let inside = format!("{p}/");
                    if is_directory
                        && let Some(kept) =
                            old.files.iter().find(|(f, r)| f.starts_with(&inside) && r.is_kept())
                    {
                        return Err(ShellError::runtime_with_help(
                            format!("A file has to replace the folder {p}, but you kept {}", kept.0),
                            format!("Add `--overwrite {p}` to replace the whole folder (AgentEnv saves a copy first), or `--keep {p}` to keep it"),
                        ));
                    }
                    replacing = true;
                    out.replaced.push(p.clone());
                    if is_directory {
                        out.moved_directories.push(p.clone());
                    }
                }
                Decision::Overwrite => {}
            }
        }

        if is_block {
            if wanted.is_none() && !owned_before {
                continue;
            }
            let mut result_text = original.clone();
            if let Some(ref next_str) = next {
                result_text = if identical {
                    original.clone()
                } else if let Some(ref b) = existing_block {
                    format!("{}{}{}", &original[..b.start], next_str, &original[b.stop..])
                } else {
                    let nl1 = if !original.is_empty() && !original.ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    let nl2 = if !original.is_empty() { "\n" } else { "" };
                    format!("{original}{nl1}{nl2}{next_str}\n")
                };
                out.records.insert(
                    p.clone(),
                    Receipt {
                        kind: "block".to_string(),
                        hash: sha256_hex(next_str.as_bytes()),
                        owned: owned_before || existing_block.is_none() || replacing,
                        bundle: None,
                        created: Some(
                            previous.is_some_and(|prev| prev.created == Some(true))
                                || before.is_none()
                                || replaces_link,
                        ),
                        kept: None,
                        entries: None,
                    },
                );
            } else if let Some(ref b) = existing_block {
                result_text = strip_block_cleanly(&original, b.start, b.stop);
            } else if replaces_link {
                // The recorded block is gone along with the file that held it.
                out.replaced.retain(|r| r != &p);
                continue;
            }

            let after = if next.is_none()
                && previous.is_some_and(|prev| prev.created == Some(true))
                && result_text.trim().is_empty()
            {
                None
            } else {
                let mode = match &before {
                    Some(SnapshotEntry::File { mode, .. }) => *mode,
                    _ => 0o644,
                };
                file_snap(result_text.as_bytes(), mode)
            };
            if (before.is_some() || next.is_some()) && !same_snap(&before, &after) {
                out.operations.push(Op {
                    path: p,
                    before,
                    after,
                });
            }
            continue;
        }

        if let Some(w) = wanted {
            out.records.insert(
                p.clone(),
                Receipt {
                    hash: expected_hash(w)?,
                    kind: wanted_kind(w).to_string(),
                    owned: owned_before || before.is_none() || replacing,
                    bundle: w.bundle.clone(),
                    created: None,
                    kept: None,
                    entries: None,
                },
            );
            if !identical {
                out.operations.push(Op {
                    path: p,
                    before: before.take(),
                    after: wanted_snap,
                });
            }
        } else if (owned_before || replacing) && before.is_some() {
            out.operations.push(Op {
                path: p,
                before: before.take(),
                after: None,
            });
        }
    }

    let known_set: BTreeSet<&str> = desired
        .keys()
        .chain(old.files.keys())
        .map(|s| s.as_str())
        .collect();
    let known: Vec<&str> = known_set.iter().copied().collect();
    let mut settled: BTreeSet<&str> = desired.keys().map(|s| s.as_str()).collect();
    settled.extend(out.records.keys().map(|s| s.as_str()));
    settled.extend(out.conflicts.iter().map(|c| c.path.as_str()));
    settled.extend(
        out.operations
            .iter()
            .filter(|o| o.after.is_none())
            .map(|o| o.path.as_str()),
    );
    let permitted: Vec<&str> = settled.into_iter().collect();
    let known_bases = shared_skill_bases(known.iter().copied());
    let mut extras = BTreeSet::new();
    for e in extra_skill_paths(root, &known, &known_bases)? {
        extras.insert(e);
    }
    for e in extra_skill_paths(root, &permitted, &desired_bases)? {
        extras.insert(e);
    }
    let moving: Vec<String> = out.moved_directories.iter().map(|d| format!("{d}/")).collect();
    for p in extras.into_iter().filter(|p| !moving.iter().any(|d| p.starts_with(d))) {
        let actual = managed_path(&p, global)
            .and_then(|()| snapshot(root, &p))
            .map_err(|e| unmanageable(&p, &e))?;
        match resolution.decide(&p) {
            Decision::Ask => {
                out.conflicts.push(Conflict {
                    path: p,
                    kind: ConflictKind::Extra,
                    expected: None,
                    actual,
                });
                continue;
            }
            Decision::Keep => {
                if in_desired_skill(&p) {
                    out.records.insert(
                        p.clone(),
                        Receipt {
                            // AgentEnv has no version of this file; no content matches this.
                            hash: sha256_hex(b""),
                            owned: false,
                            kind: match actual {
                                Some(SnapshotEntry::Link { .. }) => "link",
                                _ => "file",
                            }
                            .to_string(),
                            bundle: None,
                            created: None,
                            kept: Some(true),
                            entries: None,
                        },
                    );
                }
                out.kept.push(p.clone());
            }
            Decision::Overwrite => {
                out.replaced.push(p.clone());
                out.operations.push(Op {
                    path: p.clone(),
                    before: actual.clone(),
                    after: None,
                });
            }
        }
        out.observations.insert(p, actual);
    }

    // What lies inside a directory that moves away goes with it.
    let stays = |p: &str| !moving.iter().any(|d| p.starts_with(d.as_str()));
    out.operations.retain(|o| stays(&o.path));
    out.observations.retain(|p, _| stays(p));
    out.conflicts.retain(|c| stays(&c.path));
    out.replaced.retain(|p| stays(p));
    out.moved_directories.retain(|p| stays(p));
    // A kept file where the new version has a folder keeps that folder's files out. Its record joins
    // their bundle, so that handing the file back fetches them.
    for p in &out.kept {
        let (Some(member), Some(receipt)) = (folder_member(desired, p), out.records.get_mut(p)) else {
            continue;
        };
        if !matches!(on_disk(root, p)?, OnDisk::Entry(Some(_))) {
            continue;
        }
        receipt.hash = sha256_hex(b"");
        receipt.bundle = member.bundle.clone();
        let inside = format!("{p}/");
        out.operations.retain(|o| !o.path.starts_with(&inside));
        out.records.retain(|r, _| !r.starts_with(&inside));
    }
    // Removals come first, so that a folder can give way to a file of the same name.
    out.operations.sort_by_key(|o| o.after.is_some());
    Ok(out)
}

/// A wanted file below `path`, which makes `path` a folder in the new version.
fn folder_member<'a>(desired: &'a BTreeMap<String, Wanted>, path: &str) -> Option<&'a Wanted> {
    let inside = format!("{path}/");
    let (first, wanted) = desired.range(inside.clone()..).next()?;
    first.starts_with(&inside).then_some(wanted)
}

/// Whether a folder has no empty folder in it, which removing its files would leave behind.
fn has_no_empty_folder(root: &Path, dir: &str) -> Result<bool, ShellError> {
    let mut is_empty = true;
    for entry in fs::read_dir(safe_path(root, dir)?)? {
        let entry = entry?;
        is_empty = false;
        let inner = format!("{dir}/{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() && !has_no_empty_folder(root, &inner)? {
            return Ok(false);
        }
    }
    Ok(!is_empty)
}

fn only_retired_files(
    root: &Path,
    dir: &str,
    desired: &BTreeMap<String, Wanted>,
    old: &Lock,
) -> Result<bool, ShellError> {
    let inside = format!("{dir}/");
    let mut retired = Vec::new();
    for (p, r) in old.files.iter().filter(|(p, _)| p.starts_with(&inside)) {
        if r.owned && !r.is_kept() && !desired.contains_key(p) && unchanged(root, p, r)? == Some(true) {
            retired.push(p.as_str());
        }
    }
    let mut others = Vec::new();
    walk_extras(root, dir, &retired.iter().copied().collect(), &mut others)?;
    Ok(!retired.is_empty() && others.is_empty() && has_no_empty_folder(root, dir)?)
}

pub fn snap_content_bytes(entry: &SnapshotEntry) -> Result<Vec<u8>, ShellError> {
    snap_bytes(&Some(entry.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_form_undoes_a_windows_checkout_but_not_an_edit() {
        let snap = |data: &[u8], mode| file_snap(data, mode).unwrap();
        for recorded in [
            snap(b"#!/bin/sh\nrun\n", 0o755),
            snap(b"text\n", 0o644),
            snap(b"@echo off\r\n", 0o644),
        ] {
            let hash = receipt_fingerprint(&Some(recorded.clone())).unwrap();
            let text = String::from_utf8(snap_content_bytes(&recorded).unwrap()).unwrap();
            let crlf = text.replace("\r\n", "\n").replace('\n', "\r\n");
            for on_disk in [snap(text.as_bytes(), 0o644), snap(crlf.as_bytes(), 0o644)] {
                assert_eq!(recorded_form(on_disk, &hash).unwrap(), recorded);
            }
            let edited = snap(format!("{text}edit").as_bytes(), 0o644);
            assert_eq!(recorded_form(edited.clone(), &hash).unwrap(), edited);
        }
    }
}
