use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::mcp::{MCP_RECEIPT_KIND, McpEntryReceipt, is_mcp_path, mcp_receipt_actual};
use crate::engine::model::{
    GlobalRecipe, GlobalSkill, NativePlugin, Recipe, Skill, active_harness_set, parse_frontmatter,
    posix_dirname, posix_join, posix_relative, specialist_name, stable_key,
    validate_component, validate_id, validate_recipe_value,
};
use crate::engine::sources::Sources;
use crate::shell::platform::{EXACT_CHECKOUT, to_lf};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{
    Op, Snapshot, SnapshotEntry, file_snap, fingerprint, link_snap, lstat, parse_json_file,
    safe_path, same_snap, sha256_hex, snap_bytes, snap_text, snapshot, validate_relative,
};

pub const BEGIN_MARKER: &str = "<!-- agent-env:begin -->";
pub const END_MARKER: &str = "<!-- agent-env:end -->";

static HEX64_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static SHARED_SKILL_BASE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?\.agents/(?:skills|library)/[^/]+)/SKILL\.md$").unwrap());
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

#[derive(Debug, Clone)]
pub struct ReconcileResult {
    pub records: BTreeMap<String, Receipt>,
    pub operations: Vec<Op>,
    pub observations: BTreeMap<String, Snapshot>,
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
        let allowed = ["hash", "owned", "kind", "bundle", "created", "entries"];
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
        let entries: Option<BTreeMap<String, McpEntryReceipt>> = match r_obj.get("entries") {
            None => None,
            Some(v) => Some(serde_json::from_value(v.clone()).map_err(|_| {
                ShellError::runtime(format!("Invalid MCP server receipt: {p}"))
            })?),
        };
        // Only named entries may be managed in a shared config file, never the file itself.
        let is_mcp = kind == MCP_RECEIPT_KIND;
        if is_mcp != is_mcp_path(p) || is_mcp != entries.as_ref().is_some_and(|e| !e.is_empty()) {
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
                entries,
            },
        );
    }

    let integrity = if schema == 2 {
        let recorded = obj
            .get("integrity")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ShellError::runtime(
                    "Lock integrity mismatch (recipe or complete file inventory changed). Restore it from Git/backup; do not delete it to suppress the error.",
                )
            })?;
        let mut without_integrity = obj.clone();
        without_integrity.remove("integrity");
        let computed = stable_key(&Value::Object(without_integrity))?;
        if recorded != computed {
            return Err(ShellError::runtime(
                "Lock integrity mismatch (recipe or complete file inventory changed). Restore it from Git/backup; do not delete it to suppress the error.",
            ));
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

struct BlockRange<'a> {
    start: usize,
    stop: usize,
    raw: &'a str,
}

fn block_range(s: &str) -> Result<Option<BlockRange<'_>>, ShellError> {
    let starts = s.matches(BEGIN_MARKER).count();
    let ends = s.matches(END_MARKER).count();
    if starts != ends || starts > 1 {
        return Err(ShellError::runtime(
            "Malformed or duplicate AgentEnv instruction block",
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

pub fn receipt_actual(root: &Path, p: &str, r: &Receipt) -> Result<Option<String>, ShellError> {
    let snap = snapshot(root, p)?;
    if r.kind == MCP_RECEIPT_KIND {
        return mcp_receipt_actual(p, &snap, r);
    }
    let Some(entry) = snap else {
        return Ok(None);
    };
    if r.kind == "block" {
        if !matches!(entry, SnapshotEntry::File { .. }) {
            return Err(ShellError::runtime(format!(
                "Instruction file is not regular: {p}"
            )));
        }
        let text = snap_text(&Some(entry))?;
        return Ok(block_range(&text)?.map(|b| {
            let hash = sha256_hex(b.raw.as_bytes());
            if EXACT_CHECKOUT || hash == r.hash {
                return hash;
            }
            sha256_hex(&to_lf(b.raw.as_bytes()))
        }));
    }
    let entry = if EXACT_CHECKOUT { entry } else { recorded_form(entry, &r.hash)? };
    Ok(receipt_fingerprint(&Some(entry)))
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
        walk_extras(root, base, &known, &mut extras)?;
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
        let stat = lstat(&safe_path(root, &p)?)?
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
        let actual = receipt_actual(root, p, r)?;
        if actual.as_deref() != Some(r.hash.as_str()) {
            changes.push(DriftEntry {
                path: p.clone(),
                status: if actual.is_none() {
                    "missing".to_string()
                } else {
                    "modified".to_string()
                },
            });
        }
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

    for (p, r) in &old {
        let actual = receipt_actual(root, p, r)?;
        if let Some(act) = actual
            && act != r.hash {
                return Err(ShellError::runtime(format!(
                    "Managed resource modified outside AgentEnv: {p}"
                )));
            }
    }

    if prior.schema == 2 && !old.is_empty() {
        let mut all_match = true;
        for (p, r) in &old {
            if receipt_actual(root, p, r)?.as_deref() != Some(r.hash.as_str()) {
                all_match = false;
                break;
            }
        }
        if all_match {
            for (p, r) in old {
                let mut snap = snapshot(root, p)?
                    .ok_or_else(|| ShellError::runtime(format!("Missing cached bundle file: {p}")))?;
                if !EXACT_CHECKOUT {
                    snap = recorded_form(snap, &r.hash)?;
                }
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

fn global_library_base(name: &str) -> String {
    format!(".agent-env/library/skills/{name}")
}

pub fn compile_global(
    root: &Path,
    g: &GlobalRecipe,
    prior: &Lock,
    sources: &mut Sources,
) -> Result<BTreeMap<String, Wanted>, ShellError> {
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
            let desc = format!("{} Component: {}.", agent.description, scope.path);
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
                    agent.name, scope.path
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
            let scope_hash = sha256_hex(home.as_bytes());
            let to = format!(".agents/.local/skills/{}/{}", &scope_hash[..12], local_name);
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

pub fn reconcile(
    root: &Path,
    desired: &BTreeMap<String, Wanted>,
    old: &Lock,
    global: bool,
) -> Result<ReconcileResult, ShellError> {
    let mut records = BTreeMap::new();
    let mut operations = Vec::new();
    let mut observations = BTreeMap::new();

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

    for p in all_paths {
        managed_path(&p, global)?;
        let before = snapshot(root, &p)?;
        let wanted = desired.get(&p);
        let previous = old.files.get(&p);
        observations.insert(p.clone(), before.clone());

        if let Some(prev) = previous {
            let observed = receipt_actual(root, &p, prev)?;
            if let Some(obs) = observed
                && obs != prev.hash {
                    return Err(ShellError::runtime(format!(
                        "Managed resource modified outside AgentEnv: {p}"
                    )));
                }
        }

        let is_block = wanted.is_some_and(|w| w.block)
            || previous.is_some_and(|prev| prev.kind == "block");
        if is_block {
            if let Some(ref b) = before
                && !matches!(b, SnapshotEntry::File { .. }) {
                    return Err(ShellError::runtime(format!(
                        "Instruction collision (symlink or non-file): {p}"
                    )));
                }
            let original = if before.is_some() {
                snap_text(&before)?
            } else {
                String::new()
            };
            let existing_block = block_range(&original)?;
            let next = match wanted {
                Some(w) => Some(snap_text(&Some(w.value.clone()))?),
                None => None,
            };
            let unchanged = existing_block.as_ref().is_some_and(|b| {
                let same = |raw: &[u8]| next.as_ref().is_some_and(|n| n.as_bytes() == raw);
                same(b.raw.as_bytes()) || (!EXACT_CHECKOUT && same(&to_lf(b.raw.as_bytes())))
            });
            if existing_block.is_some() {
                if previous.is_none() && !unchanged {
                    return Err(ShellError::runtime(format!(
                        "Unmanaged AgentEnv instruction block: {p}"
                    )));
                }
                if let Some(prev) = previous
                    && !prev.owned && next.is_some() && !unchanged {
                        return Err(ShellError::runtime(format!(
                            "Unowned instruction block conflict: {p}"
                        )));
                    }
            }

            let mut result_text = original.clone();
            if let Some(ref next_str) = next {
                result_text = if unchanged {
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
                records.insert(
                    p.clone(),
                    Receipt {
                        kind: "block".to_string(),
                        hash: sha256_hex(next_str.as_bytes()),
                        owned: previous.is_some_and(|prev| prev.owned) || existing_block.is_none(),
                        bundle: None,
                        created: Some(previous.is_some_and(|prev| prev.created == Some(true)) || before.is_none()),
                        entries: None,
                    },
                );
            } else if previous.is_some_and(|prev| prev.owned)
                && let Some(ref b) = existing_block {
                    result_text = strip_block_cleanly(&original, b.start, b.stop);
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
                operations.push(Op {
                    path: p,
                    before,
                    after,
                });
            }
            continue;
        }

        if let Some(w) = wanted {
            let wanted_snap = Some(w.value.clone());
            let wanted_hash = receipt_fingerprint(&wanted_snap).unwrap();
            let before_hash = match &before {
                Some(b) if !EXACT_CHECKOUT => {
                    receipt_fingerprint(&Some(recorded_form(b.clone(), &wanted_hash)?))
                }
                _ => receipt_fingerprint(&before),
            };
            let identical = before_hash.as_deref() == Some(wanted_hash.as_str());
            if before.is_some() && !previous.is_some_and(|prev| prev.owned) && !identical {
                return Err(ShellError::runtime(format!(
                    "Unmanaged file/link collision: {p}"
                )));
            }
            let owned = previous.is_some_and(|prev| prev.owned) || before.is_none();
            let kind = match &w.value {
                SnapshotEntry::File { .. } => "file",
                SnapshotEntry::Link { .. } => "link",
            };
            records.insert(
                p.clone(),
                Receipt {
                    hash: wanted_hash,
                    kind: kind.to_string(),
                    owned,
                    bundle: w.bundle.clone(),
                    created: None,
                    entries: None,
                },
            );
            if !identical {
                operations.push(Op {
                    path: p,
                    before,
                    after: wanted_snap,
                });
            }
        } else if previous.is_some_and(|prev| prev.owned) && before.is_some() {
            operations.push(Op {
                path: p,
                before,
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
    let mut permitted: Vec<&str> = desired.keys().map(|s| s.as_str()).collect();
    for o in &operations {
        if o.after.is_none() {
            permitted.push(o.path.as_str());
        }
    }
    let known_bases = shared_skill_bases(known.iter().copied());
    let desired_bases = shared_skill_bases(desired.keys().map(|s| s.as_str()));
    let mut extras = BTreeSet::new();
    for e in extra_skill_paths(root, &known, &known_bases)? {
        extras.insert(e);
    }
    for e in extra_skill_paths(root, &permitted, &desired_bases)? {
        extras.insert(e);
    }
    if !extras.is_empty() {
        let sample: Vec<String> = extras.into_iter().take(5).collect();
        return Err(ShellError::runtime(format!(
            "Unmanaged files in shared skill; move them outside the package before applying: {}",
            sample.join(", ")
        )));
    }

    Ok(ReconcileResult {
        records,
        operations,
        observations,
    })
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
