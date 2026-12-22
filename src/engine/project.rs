use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::conflicts::{
    Conflict, ConflictKind, Decision, OnDisk, Resolution, SavedCopies, conflict_error, mark_kept,
    on_disk, unchanged,
};
use crate::engine::git_exclude::ensure_ignored;
use crate::engine::lock_recovery::{has_conflict_markers, recover_shared_lock};
use crate::engine::mcp::{MCP_RECEIPT_KIND, McpServer, reconcile_mcp};
use crate::engine::model::{
    DEFAULT_HARNESSES, Catalog, DeclaredSkill, GitSource, Manifest, NativePlugin, Recipe,
    RecipeScope, SkillLayout,
    active_harness_set, add_declared_skill, build_recipe, expand, is_default_harnesses,
    normalize_harnesses, skill_layout_for, skill_policies, stable_key, validate_component,
    validate_id, validate_manifest, validate_manifest_value, validate_revision,
    validate_source,
};
use crate::engine::plugins::{
    LivePluginEntry, NativePluginReceipt, ValidationEntry, apply_plugins, assert_workspace_payloads,
    live_plugins, plugin_pending, preflight_plugins, prune_workspace_validations,
    validate_workspace_plugins, verify_plugin_sources, workspace_pending,
};
use crate::engine::render::{
    DriftEntry, Lock, Wanted, compile_repo, drift, empty_lock, reconcile_with, seal_lock,
    skill_places, validate_lock_value,
};
use crate::engine::shared_catalog::{
    SHARED_CATALOG_PATH, explain_missing, explain_missing_local,
};
use crate::engine::sources::{Sources, head, repo_git};
use crate::shell::platform::{EXACT_CHECKOUT, canonicalize, to_lf};
use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, available, run_command};
use crate::shell::paths::home_dir;
use crate::shell::fs_tx::{
    Move, Op, Snapshot, SnapshotEntry, assert_snapshots, check_pending, file_snap, format_json_pretty,
    lstat, parse_json_file, read_json_or, safe_path, same_path, same_snap, snap_text, snapshot,
    transaction_with_moves, validate_relative, with_lock,
};

pub const SHARED_PATH: &str = ".agents/env.json";
pub const LOCAL_PATH: &str = ".agents/env.local.json";
pub const SHARED_LOCK: &str = ".agents/env.lock.json";
pub const REPO_STATE: &str = ".agents/.state";
pub const LOCAL_LOCK: &str = ".agents/.state/local.lock.json";

pub fn git_root(cwd: &Path) -> Result<PathBuf, ShellError> {
    // Fast path: walk ancestors for a standard `.git` directory when GIT_DIR/GIT_WORK_TREE are unset.
    // Falls back to `git rev-parse --show-toplevel` for worktrees, submodules (`.git` file), or custom GIT_DIR.
    if std::env::var_os("GIT_DIR").is_none() && std::env::var_os("GIT_WORK_TREE").is_none() {
        let abs = canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        for ancestor in abs.ancestors() {
            let dot_git = ancestor.join(".git");
            if let Ok(meta) = fs::symlink_metadata(&dot_git) {
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    return Ok(ancestor.to_path_buf());
                }
                break;
            }
        }
    }
    let out = repo_git(&["rev-parse", "--show-toplevel"], cwd)?;
    let raw = String::from_utf8_lossy(&out).trim().to_string();
    canonicalize(&raw).map_err(ShellError::from)
}

pub struct ProjectState {
    pub shared: Manifest,
    pub local: Manifest,
    pub shared_lock: Lock,
    pub local_lock: Lock,
    pub has_shared: bool,
    pub has_local: bool,
    pub inputs: BTreeMap<String, Snapshot>,
}

const REBUILD_HELP: &str = "If this came from a branch merge, run `agent-env apply --rebuild-lock` to combine both branches and rebuild the lock from Git";

pub fn read_project(root: &Path) -> Result<ProjectState, ShellError> {
    read_project_with(root, None)
}

/// Read the project, taking the shared declaration and lock from `shared` instead of from disk.
fn read_project_with(
    root: &Path,
    shared_override: Option<(&Manifest, &Lock)>,
) -> Result<ProjectState, ShellError> {
    check_pending(root, REPO_STATE)?;
    let mut inputs: BTreeMap<String, Snapshot> = BTreeMap::new();

    let mut read_val = |p: &str| -> Result<Option<Value>, ShellError> {
        let s = snapshot(root, p)?;
        inputs.insert(p.to_string(), s.clone());
        let Some(entry) = s else {
            return Ok(None);
        };
        if !matches!(entry, SnapshotEntry::File { .. }) {
            return Err(ShellError::runtime(format!(
                "Input must be a regular file: {p}"
            )));
        }
        let is_shared = p == SHARED_PATH || p == SHARED_LOCK;
        if is_shared && shared_override.is_some() {
            return Ok(None);
        }
        let text = snap_text(&Some(entry))?;
        if is_shared && has_conflict_markers(&text) {
            return Err(ShellError::runtime_with_help(
                format!("Unresolved merge conflict in {p}"),
                if p == SHARED_PATH {
                    "Run `agent-env apply --rebuild-lock` to combine both branches. If the conflict markers are already committed, resolve them in this file by hand first"
                } else {
                    "Run `agent-env apply --rebuild-lock` to combine both branches and rebuild the lock from Git"
                },
            ));
        }
        let label = safe_path(root, p)?.to_string_lossy().into_owned();
        let val: Value = parse_json_file(&text, &label)?;
        Ok(Some(val))
    };

    let shared = match (read_val(SHARED_PATH)?, shared_override) {
        (_, Some((manifest, _))) => manifest.clone(),
        (Some(v), None) => validate_manifest_value(&v, false)?,
        (None, None) => Manifest::empty(),
    };
    let local = match read_val(LOCAL_PATH)? {
        Some(v) => validate_manifest_value(&v, true)?,
        None => Manifest::empty(),
    };
    let shared_lock = match (read_val(SHARED_LOCK), shared_override) {
        (_, Some((_, lock))) => lock.clone(),
        (Ok(None), None) => empty_lock(),
        (Ok(Some(v)), None) => {
            validate_lock_value(&v, false).map_err(|e| with_default_help(e, REBUILD_HELP))?
        }
        (Err(e), None) => return Err(with_default_help(e, REBUILD_HELP)),
    };
    let local_lock = match read_val(LOCAL_LOCK)? {
        Some(v) => validate_lock_value(&v, false)?,
        None => empty_lock(),
    };

    let has_shared = inputs.get(SHARED_PATH).is_some_and(|s| s.is_some());
    let has_local = inputs.get(LOCAL_PATH).is_some_and(|s| s.is_some());
    let has_shared_lock = inputs.get(SHARED_LOCK).is_some_and(|s| s.is_some());
    let has_local_lock = inputs.get(LOCAL_LOCK).is_some_and(|s| s.is_some());

    if !has_shared && has_shared_lock {
        return Err(ShellError::runtime(
            "Missing shared declaration with existing lock. Restore .agents/env.json; use an explicit empty declaration to remove resources.",
        ));
    }
    if !has_local && has_local_lock {
        return Err(ShellError::runtime(
            "Missing local declaration with existing lock. Restore .agents/env.local.json; use an explicit empty declaration to remove resources.",
        ));
    }

    for p in [
        format!("{REPO_STATE}/native-plugins.json"),
        format!("{REPO_STATE}/plugin-actions.json"),
        format!("{REPO_STATE}/plugin-validations.json"),
    ] {
        inputs.insert(p.clone(), snapshot(root, &p)?);
    }

    for p in [
        format!("{REPO_STATE}/native-plugins.json"),
        format!("{REPO_STATE}/plugin-actions.json"),
    ] {
        if let Some(Some(entry)) = inputs.get(&p) {
            let text = snap_text(&Some(entry.clone()))?;
            let label = safe_path(root, &p)?.to_string_lossy().into_owned();
            let data: Value = parse_json_file(&text, &label)?;
            let entries = data
                .as_object()
                .and_then(|o| o.get("entries"))
                .and_then(|v| v.as_object())
                .ok_or_else(|| ShellError::runtime(format!("Invalid native state: {p}")))?;
            for entry_val in entries.values() {
                let eo = entry_val
                    .as_object()
                    .ok_or_else(|| ShellError::runtime(format!("Invalid native state entry: {p}")))?;
                let decl = if eo.get("scope").and_then(|v| v.as_str()) == Some("local") {
                    LOCAL_PATH
                } else {
                    SHARED_PATH
                };
                if !inputs.get(decl).is_some_and(|s| s.is_some()) {
                    return Err(ShellError::runtime(format!(
                        "Missing declaration with recorded native ownership/intent: {decl}"
                    )));
                }
            }
        }
    }

    Ok(ProjectState {
        shared,
        local,
        shared_lock,
        local_lock,
        has_shared,
        has_local,
        inputs,
    })
}

fn with_default_help(err: ShellError, text: &str) -> ShellError {
    match err {
        ShellError::Runtime { message, help: None } => {
            ShellError::runtime_with_help(message, text)
        }
        other => other,
    }
}

/// Skills that a locked scope's profiles provide, with their policies. `None` when an older lock
/// does not say and the active catalog lacks one of the profiles.
pub fn profile_skill_policies(
    catalog: &Catalog,
    scope: &RecipeScope,
) -> Result<Option<BTreeMap<String, String>>, ShellError> {
    if let Some(known) = &scope.profile_skills {
        return Ok(Some(known.clone()));
    }
    if scope.profiles.iter().any(|n| !catalog.profiles.contains_key(n)) {
        return Ok(None);
    }
    let names = expand(catalog, &scope.profiles)?.skills;
    Ok(Some(skill_policies(catalog, &names)))
}

/// Apply a change to a scope's declared skills without touching anything else that is locked there,
/// so that changing one skill never refreshes the others or needs the profile's catalog.
fn patch_scope_skills(
    catalog: &Catalog,
    prior: &RecipeScope,
    before: &[DeclaredSkill],
    after: &[DeclaredSkill],
) -> Result<RecipeScope, ShellError> {
    let mut scope = prior.clone();
    let provided = profile_skill_policies(catalog, &scope)?.ok_or_else(|| {
        ShellError::runtime_with_help(
            format!(
                "Cannot change skills at {}: this lock predates the installed version, and its profiles are not in your catalog: {}",
                scope.path,
                scope.profiles.join(", ")
            ),
            "Ask someone who has the profile to run `agent-env update` and commit the lock",
        )
    })?;
    for old in before.iter().filter(|s| !after.contains(s)) {
        match provided.get(&old.name) {
            // The declaration may have overridden the profile's policy; the profile's applies again.
            Some(policy) => {
                if let Some(slot) = scope.skills.iter_mut().find(|s| s.name == old.name) {
                    slot.policy = policy.clone();
                }
            }
            None => scope.skills.retain(|s| s.name != old.name),
        }
    }
    if !scope.profiles.is_empty() {
        scope.profile_skills = Some(provided);
    }
    for new in after.iter().filter(|s| !before.contains(s)) {
        add_declared_skill(catalog, &mut scope.skills, new)?;
    }
    Ok(scope)
}

pub fn resolve_recipe(
    catalog: &Catalog,
    m: &Manifest,
    lock: &Lock,
    local: bool,
    update: bool,
    prior_manifest: Option<&Manifest>,
) -> Result<Recipe, ShellError> {
    if !update
        && let Some(ref rec_val) = lock.recipe
            && lock.manifest == stable_key(m)? {
                let rec: Recipe = serde_json::from_value(rec_val.clone())
                    .map_err(|e| ShellError::runtime(format!("Invalid locked recipe: {e}")))?;
                return Ok(rec);
            }
    if !m.is_nonempty() {
        let mut empty_rec = build_recipe(catalog, m, local)?;
        empty_rec.architecture = String::new();
        return Ok(empty_rec);
    }

    if !update
        && let (Some(rec_val), Some(prior_m)) = (&lock.recipe, prior_manifest)
            && lock.manifest == stable_key(prior_m)? {
                let prior_recipe: Recipe = serde_json::from_value(rec_val.clone())
                    .map_err(|e| ShellError::runtime(format!("Invalid locked recipe: {e}")))?;
                let prior_by_path: BTreeMap<&str, &RecipeScope> = prior_recipe
                    .scopes
                    .iter()
                    .map(|s| (s.path.as_str(), s))
                    .collect();

                let scope_sig = |manifest: &Manifest, scope_path: &str| -> Result<String, ShellError> {
                    let profiles = manifest
                        .components
                        .get(scope_path)
                        .cloned()
                        .unwrap_or_default();
                    let skills: Vec<&DeclaredSkill> = manifest
                        .skills
                        .iter()
                        .filter(|s| s.path == scope_path)
                        .collect();
                    stable_key(&json!({
                        "profiles": profiles,
                        "skills": skills,
                    }))
                };

                let mut all_paths = BTreeSet::new();
                for k in m.components.keys() {
                    all_paths.insert(k.clone());
                }
                for s in &m.skills {
                    all_paths.insert(s.path.clone());
                }

                let mut preserved_scopes: Vec<RecipeScope> = Vec::new();
                let mut changed_manifest = Manifest::empty();
                for scope_path in &all_paths {
                    if let Some(prior_scope) = prior_by_path.get(scope_path.as_str())
                        && scope_sig(m, scope_path)? == scope_sig(prior_m, scope_path)? {
                            preserved_scopes.push((*prior_scope).clone());
                            continue;
                        }
                    if let Some(prior_scope) = prior_by_path.get(scope_path.as_str())
                        && m.components.get(scope_path) == prior_m.components.get(scope_path) {
                            let declared = |manifest: &Manifest| -> Vec<DeclaredSkill> {
                                manifest
                                    .skills
                                    .iter()
                                    .filter(|s| s.path == *scope_path)
                                    .cloned()
                                    .collect()
                            };
                            preserved_scopes.push(patch_scope_skills(
                                catalog,
                                prior_scope,
                                &declared(prior_m),
                                &declared(m),
                            )?);
                            continue;
                        }
                    if let Some(profs) = m.components.get(scope_path) {
                        changed_manifest
                            .components
                            .insert(scope_path.clone(), profs.clone());
                    }
                    for s in &m.skills {
                        if s.path == *scope_path {
                            changed_manifest.skills.push(s.clone());
                        }
                    }
                }

                let fresh_changed = if !changed_manifest.components.is_empty()
                    || !changed_manifest.skills.is_empty()
                {
                    Some(build_recipe(catalog, &changed_manifest, local)?)
                } else {
                    None
                };

                let kept_plugins = kept_profile_plugins(catalog, m, prior_m, &prior_recipe)?;
                let locked: BTreeSet<String> = kept_plugins.iter().map(plugin_key).collect();
                let mut plugin_map: BTreeMap<String, NativePlugin> = BTreeMap::new();
                let mut plugin_order: Vec<String> = Vec::new();
                let mut add_plugin = |spec: &NativePlugin, label: &str| -> Result<(), ShellError> {
                    let k = plugin_key(spec);
                    if let Some(existing) = plugin_map.get(&k) {
                        if stable_key(existing)? != stable_key(spec)? {
                            return Err(ShellError::runtime(format!(
                                "{label} plugin conflicts with another declaration: {k}"
                            )));
                        }
                    } else {
                        plugin_map.insert(k.clone(), spec.clone());
                        plugin_order.push(k);
                    }
                    Ok(())
                };

                for p in &kept_plugins {
                    add_plugin(p, "Locked profile")?;
                }
                if let Some(ref fc) = fresh_changed {
                    // Only a refresh moves a plugin that is already locked.
                    for p in fc.plugins.iter().filter(|p| !locked.contains(&plugin_key(p))) {
                        add_plugin(p, "Profile")?;
                    }
                }
                for p in &m.plugins {
                    add_plugin(p, "Manifest")?;
                }

                let harnesses = if local || is_default_harnesses(m.harnesses.as_deref()) {
                    None
                } else {
                    Some(normalize_harnesses(m.harnesses.as_deref().unwrap())?)
                };
                let enabled_harnesses = active_harness_set(harnesses.as_deref());

                let mut scopes = preserved_scopes;
                if let Some(fc) = fresh_changed {
                    scopes.extend(fc.scopes);
                }
                scopes.sort_by(|a, b| a.path.cmp(&b.path));

                let plugins: Vec<NativePlugin> = plugin_order
                    .into_iter()
                    .filter_map(|k| plugin_map.remove(&k))
                    .filter(|p| enabled_harnesses.contains(&p.agent))
                    .collect();

                let skill_layout = kept_layout(&prior_recipe, &scopes);
                return Ok(Recipe {
                    version: prior_recipe.version,
                    architecture: if local {
                        String::new()
                    } else if !prior_recipe.architecture.is_empty() {
                        prior_recipe.architecture
                    } else {
                        catalog.architecture.clone().unwrap_or_default()
                    },
                    harnesses,
                    skill_layout,
                    scopes,
                    plugins,
                });
            }

    let mut recipe = build_recipe(catalog, m, local)?;
    if !update && let Some(rec_val) = &lock.recipe {
        let prior: Recipe = serde_json::from_value(rec_val.clone())
            .map_err(|e| ShellError::runtime(format!("Invalid locked recipe: {e}")))?;
        recipe.skill_layout = kept_layout(&prior, &recipe.scopes);
    }
    Ok(recipe)
}

fn plugin_key(p: &NativePlugin) -> String {
    format!("{}:{}", p.agent, p.id)
}

/// Plugins that profiles brought in before this change and that still belong, as they are locked.
/// The active catalog may define these profiles differently, or not at all, so it only decides
/// which plugins go with a removed profile and which ones a newly enabled agent needs.
fn kept_profile_plugins(
    catalog: &Catalog,
    m: &Manifest,
    prior_m: &Manifest,
    prior: &Recipe,
) -> Result<Vec<NativePlugin>, ShellError> {
    let names = |m: &Manifest| -> BTreeSet<String> { m.components.values().flatten().cloned().collect() };
    let remaining = names(m);
    if remaining.is_empty() {
        return Ok(Vec::new());
    }
    let before = names(prior_m);
    let removed: BTreeSet<String> = before.difference(&remaining).cloned().collect();
    let stayed: BTreeSet<String> = before.intersection(&remaining).cloned().collect();
    // `None` when the active catalog does not have all of these profiles.
    let provided = |profiles: &BTreeSet<String>| -> Result<Option<Vec<NativePlugin>>, ShellError> {
        if !profiles.iter().all(|n| catalog.profiles.contains_key(n)) {
            return Ok(None);
        }
        let used = expand(catalog, &profiles.iter().cloned().collect::<Vec<_>>())?;
        Ok(Some(used.plugins.iter().filter_map(|n| catalog.plugins.get(n)).cloned().collect()))
    };
    let still_used = provided(&remaining)?;
    let by_stayed = provided(&stayed)?;
    let gone = provided(&removed)?;
    let has = |list: &[NativePlugin], key: &str| list.iter().any(|p| plugin_key(p) == key);
    let declared: BTreeSet<String> = prior_m.plugins.iter().map(plugin_key).collect();
    let belongs = |p: &&NativePlugin| {
        let key = plugin_key(p);
        if declared.contains(&key) {
            // A newly added profile has to agree with the version that the repository declares.
            return by_stayed.as_ref().is_some_and(|used| has(used, &key));
        }
        if still_used.as_ref().is_some_and(|used| has(used, &key)) {
            return true;
        }
        match (&still_used, &gone) {
            (Some(_), Some(gone)) => !has(gone, &key),
            // Nothing says whose plugin this is: assume the removed profile's only if the catalog
            // knows every profile that stays.
            (Some(_), None) => false,
            (None, _) => true,
        }
    };
    let mut kept: Vec<NativePlugin> = prior.plugins.iter().filter(belongs).cloned().collect();

    // The lock leaves out plugins for agents that were not enabled.
    let had = active_harness_set(prior.harnesses.as_deref());
    kept.extend(still_used.into_iter().flatten().filter(|p| !had.contains(&p.agent)));
    Ok(kept)
}

/// Only a refresh changes where an existing monorepo keeps its skills.
fn kept_layout(prior: &Recipe, scopes: &[RecipeScope]) -> Option<SkillLayout> {
    if skill_layout_for(&prior.scopes).is_some() && skill_layout_for(scopes).is_some() {
        prior.skill_layout
    } else {
        skill_layout_for(scopes)
    }
}

/// The recipe to report on without changing anything. When the pinned catalog is not available, the
/// declarations cannot be resolved, so this is what was last applied.
fn resolve_for_report(
    catalog: &Catalog,
    m: &Manifest,
    lock: &Lock,
    local: bool,
) -> Result<Recipe, ShellError> {
    if m.catalog.is_some() && catalog.shared.is_none() {
        return match &lock.recipe {
            Some(rec_val) => serde_json::from_value(rec_val.clone())
                .map_err(|e| ShellError::runtime(format!("Invalid locked recipe: {e}"))),
            None => build_recipe(catalog, &Manifest::empty(), local),
        };
    }
    resolve_recipe(catalog.for_scope(local), m, lock, local, false, None)
}

pub fn validate_paths(root: &Path, manifest: &Manifest) -> Result<(), ShellError> {
    let mut dirs = BTreeSet::new();
    for k in manifest.components.keys() {
        dirs.insert(k.clone());
    }
    for s in &manifest.skills {
        dirs.insert(s.path.clone());
    }
    for p in dirs {
        validate_component(&p)?;
        if p != "." {
            let q = safe_path(root, &format!("{p}/.agent-env-path-check"))?;
            let d = q.parent().unwrap_or(root);
            let st = lstat(d)?;
            if !st.is_some_and(|s| s.is_dir() && !s.file_type().is_symlink()) {
                return Err(ShellError::runtime(format!(
                    "Component directory missing or unsafe: {p}"
                )));
            }
        }
    }
    Ok(())
}

fn op_preserving_mode(
    root: &Path,
    p: &str,
    data: &str,
    default_mode: u32,
) -> Result<Op, ShellError> {
    let before = snapshot(root, p)?;
    let mode = match &before {
        Some(SnapshotEntry::File { mode, .. }) => *mode,
        _ => default_mode,
    };
    Ok(Op {
        path: p.to_string(),
        before,
        after: file_snap(data.as_bytes(), mode),
    })
}

pub fn project_drift(
    root: &Path,
    cur: &ProjectState,
    sr: &Recipe,
    lr: &Recipe,
) -> Result<Vec<DriftEntry>, ShellError> {
    let mut changes = Vec::new();
    for (m, l, exists, label) in [
        (&cur.shared, &cur.shared_lock, cur.has_shared, "shared"),
        (&cur.local, &cur.local_lock, cur.has_local, "local"),
    ] {
        if exists && l.manifest != stable_key(m)? {
            changes.push(DriftEntry {
                path: label.to_string(),
                status: "desired state changed or not applied".to_string(),
            });
        }
        if l.schema == 1 {
            changes.push(DriftEntry {
                path: label.to_string(),
                status: "legacy lock requires verified apply to migrate".to_string(),
            });
        }
        changes.extend(drift(root, l)?);
    }
    for p in plugin_pending(root, &sr.plugins, &lr.plugins)?
        .into_iter()
        .chain(workspace_pending(root, &sr.plugins, &lr.plugins)?)
    {
        changes.push(DriftEntry {
            path: p,
            status: "native receipt/config pending".to_string(),
        });
    }
    Ok(changes)
}

pub struct CheckResult {
    pub root: String,
    pub clean: bool,
    pub drift: Vec<DriftEntry>,
}

pub fn check_project(
    root: &Path,
    catalog: &Catalog,
    validate_only: bool,
) -> Result<CheckResult, ShellError> {
    let cur = read_project(root)?;
    if !cur.has_shared && !cur.has_local {
        return Err(ShellError::runtime(
            "Repository not configured; run agent-env profile install <profile>",
        ));
    }
    validate_paths(root, &cur.shared)?;
    validate_paths(root, &cur.local)?;
    let sr = resolve_for_report(catalog, &cur.shared, &cur.shared_lock, false)?;
    let lr = resolve_for_report(catalog, &cur.local, &cur.local_lock, true)?;
    if validate_only {
        return Ok(CheckResult {
            root: root.to_string_lossy().into_owned(),
            clean: true,
            drift: Vec::new(),
        });
    }
    let changes = project_drift(root, &cur, &sr, &lr)?;
    Ok(CheckResult {
        root: root.to_string_lossy().into_owned(),
        clean: changes.is_empty(),
        drift: changes,
    })
}

#[derive(Default)]
pub struct ApplyProjectOptions {
    pub shared: Option<Manifest>,
    pub local: Option<Manifest>,
    pub update: bool,
    pub dry_run: bool,
    pub expected_inputs: Option<BTreeMap<String, Snapshot>>,
    pub no_hooks: bool,
    pub resolution: Resolution,
    /// Rebuild the shared lock from Git before applying.
    pub rebuild_lock: bool,
    /// Catalog skills, as (path, name), whose locked content is replaced by the active catalog's.
    pub refresh_shared: Vec<(String, String)>,
    pub refresh_local: Vec<(String, String)>,
}

/// Choices that every command which changes the repository accepts.
#[derive(Debug, Clone, Default)]
pub struct ApplyFlags {
    pub no_hooks: bool,
    pub resolution: Resolution,
}

impl From<bool> for ApplyFlags {
    fn from(no_hooks: bool) -> Self {
        Self {
            no_hooks,
            ..Default::default()
        }
    }
}

/// The saved copy of the pinned shared catalog is one of the generated files.
fn add_shared_catalog(
    catalog: &Catalog,
    shared: &Manifest,
    wanted: &mut BTreeMap<String, Wanted>,
) -> Result<(), ShellError> {
    let Some(pin) = &shared.catalog else { return Ok(()) };
    let ctx = catalog
        .shared
        .as_ref()
        .filter(|ctx| ctx.saved.source == *pin)
        .ok_or_else(|| ShellError::runtime("The shared catalog in use is not the pinned one"))?;
    wanted.insert(SHARED_CATALOG_PATH.to_string(), ctx.saved.wanted()?);
    Ok(())
}

/// Recorded files that were changed and that no choice covers.
fn undecided_edits(root: &Path, locks: [&Lock; 2]) -> Result<Vec<Conflict>, ShellError> {
    let mut found = Vec::new();
    for (path, receipt) in locks.iter().flat_map(|l| &l.files) {
        let is_mcp = receipt.kind == MCP_RECEIPT_KIND;
        if !is_mcp && !receipt.is_kept() && unchanged(root, path, receipt)? == Some(false) {
            found.push(Conflict {
                path: path.clone(),
                kind: ConflictKind::Edited,
                expected: None,
                actual: None,
            });
        }
    }
    Ok(found)
}

/// Compare the files on disk with the saved recipe. Returns differing files, including those that an
/// earlier `--keep` left alone.
pub fn diff_project(
    root: &Path,
    catalog: &Catalog,
    sources: &mut Sources,
) -> Result<Vec<Conflict>, ShellError> {
    let cur = read_project(root)?;
    if !cur.has_shared && !cur.has_local {
        return Err(ShellError::runtime(
            "Repository not configured; run agent-env profile install <profile>",
        ));
    }
    let sr = resolve_for_report(catalog, &cur.shared, &cur.shared_lock, false)?;
    let lr = resolve_for_report(catalog, &cur.local, &cur.local_lock, true)?;
    let mut found = Vec::new();
    for (recipe, lock, local) in [(&sr, &cur.shared_lock, false), (&lr, &cur.local_lock, true)] {
        let mut plain = lock.clone();
        for receipt in plain.files.values_mut() {
            receipt.kept = None;
        }
        let harnesses = if local { sr.harnesses.as_deref() } else { None };
        let mut wanted = compile_repo(root, recipe, &plain, sources, local, harnesses)?;
        if !local {
            add_shared_catalog(catalog, &cur.shared, &mut wanted)?;
        }
        let result = reconcile_with(root, &wanted, &plain, false, &Resolution::default())?;
        found.extend(result.conflicts.into_iter().map(|mut c| {
            if lock.files.get(&c.path).is_some_and(|r| r.is_kept()) {
                c.kind = ConflictKind::Kept;
            }
            c
        }));
    }
    Ok(found)
}

fn refresh_catalog_skills(
    catalog: &Catalog,
    recipe: &mut Recipe,
    targets: &[(String, String)],
) -> Result<(), ShellError> {
    for (path, name) in targets {
        let spec = catalog
            .skills
            .get(name)
            .ok_or_else(|| ShellError::runtime(format!("Unknown skill: {name}")))?;
        for skill in recipe
            .scopes
            .iter_mut()
            .filter(|s| s.path == *path)
            .flat_map(|s| s.skills.iter_mut())
            .filter(|s| s.name == *name)
        {
            let policy = std::mem::take(&mut skill.policy);
            *skill = spec.clone();
            skill.policy = policy;
        }
    }
    Ok(())
}

fn installed_recipe(lock: &Lock) -> Vec<Recipe> {
    lock.recipe.iter().filter_map(|r| serde_json::from_value(r.clone()).ok()).collect()
}

/// A kept file only has an effect where its skill is installed. Stop when the skill moves away, and
/// return a note when only some of the components that shared the file get their own copy.
fn check_kept_homes(
    root: &Path,
    kept: &[String],
    before: &[Recipe],
    after: &Recipe,
    local: bool,
) -> Result<Option<String>, ShellError> {
    if kept.is_empty() {
        return Ok(None);
    }
    let mut used = BTreeSet::new();
    for scope in &after.scopes {
        for skill in &scope.skills {
            used.extend(skill_places(after, scope, skill, local)?);
        }
    }
    let mut places: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for recipe in before {
        for scope in &recipe.scopes {
            let Some(new_scope) = after.scopes.iter().find(|s| s.path == scope.path) else { continue };
            for skill in &scope.skills {
                let Some(new) = new_scope.skills.iter().find(|s| s.name == skill.name) else { continue };
                let old_places = skill_places(recipe, scope, skill, local)?;
                let new_places = skill_places(after, new_scope, new, local)?;
                for (old, new) in old_places.into_iter().zip(new_places).filter(|(o, n)| o != n) {
                    places.entry(old).or_default().insert(new);
                }
            }
        }
    }
    let mut leaving = Vec::new();
    let mut shared = Vec::new();
    let mut targets = BTreeSet::new();
    let mut combine = BTreeSet::new();
    for path in kept {
        for (old, new) in &places {
            let Some(rest) = path.strip_prefix(old.as_str()) else { continue };
            if !rest.is_empty() && !rest.starts_with('/') {
                continue;
            }
            let mut to: Vec<String> = new.iter().map(|n| format!("{n}{rest}")).collect();
            if used.contains(old) {
                // Where the user keeps a file as well, there is nothing to copy.
                to.retain(|target| !kept.contains(target));
                if !to.is_empty() {
                    shared.push(format!("{path} -> {}", to.join(" and ")));
                }
                continue;
            }
            leaving.push(format!("{path} -> {}", to.join(" and ")));
            for target in to {
                let taken = kept.contains(&target)
                    || matches!(on_disk(root, &target)?, OnDisk::Directory | OnDisk::Entry(Some(_)));
                if taken || targets.contains(&target) {
                    combine.insert(target.clone());
                }
                targets.insert(target);
            }
        }
    }
    if !leaving.is_empty() {
        let mut help = format!(
            "To keep your version, move each file to its new place and run the same command again with `--keep {}`.",
            targets.into_iter().collect::<Vec<_>>().join(" ")
        );
        if !combine.is_empty() {
            help.push_str(&format!(
                " More than one file belongs at {}: combine them there instead of replacing one with the other.",
                combine.into_iter().collect::<Vec<_>>().join(" and ")
            ));
        }
        help.push_str(" To use AgentEnv's version instead, delete yours.");
        return Err(ShellError::runtime_with_help(
            format!(
                "Nothing was changed, because files that you keep would no longer be used where their skill moves: {}",
                leaving.join(", ")
            ),
            help,
        ));
    }
    Ok((!shared.is_empty()).then(|| {
        format!(
            "NOTE: Some components now have their own copy of a skill, without the changes in the file that you keep: {}. To use your version there too, copy it and run `agent-env apply --keep <new path>`.",
            shared.join(", ")
        )
    }))
}

pub struct ApplyOutput {
    pub file_lines: Vec<String>,
    pub plugin_lines: Vec<String>,
    pub summary: String,
    pub warning: Option<String>,
    pub hook_line: Option<String>,
}

pub fn apply_project(
    root: &Path,
    catalog: &Catalog,
    options: ApplyProjectOptions,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    if let Some(ref exp) = options.expected_inputs {
        assert_snapshots(root, exp)?;
    }
    let recovered = if options.rebuild_lock {
        Some(recover_shared_lock(root, catalog, &options.resolution)?)
    } else {
        None
    };
    let current = read_project_with(root, recovered.as_ref().map(|r| (&r.manifest, &r.lock)))?;
    let mut resolution = options.resolution;
    let mut recovery_summary = None;
    let mut one_sided = false;
    let mut arrived = BTreeSet::new();
    let mut shared_before = installed_recipe(&current.shared_lock);
    let local_before = installed_recipe(&current.local_lock);
    if let Some(r) = recovered {
        arrived = r.arrived;
        shared_before.extend(r.recipes);
        assert_snapshots(root, &r.inputs)?;
        resolution = resolution.regenerating(r.regenerate);
        recovery_summary = Some(r.summary);
        one_sided = r.one_sided;
    }
    // `diff` compares with the saved recipe, so it cannot show conflicts with a new one.
    let same_recipe = options.shared.is_none() && options.local.is_none() && !options.update;
    let can_diff = |list: &[Conflict]| {
        !options.rebuild_lock
            && (same_recipe || list.iter().all(|c| c.kind == ConflictKind::Edited))
    };
    let shared = options.shared.unwrap_or_else(|| current.shared.clone());
    let local = options.local.unwrap_or_else(|| current.local.clone());
    validate_manifest(&shared, false)?;
    validate_manifest(&local, true)?;
    let has_shared = current.has_shared || shared != current.shared || current.inputs.get(SHARED_PATH).is_some_and(|s| s.is_some());
    let has_local = current.has_local || local != current.local || current.inputs.get(LOCAL_PATH).is_some_and(|s| s.is_some());
    if !has_shared && !has_local {
        return Err(ShellError::runtime(
            "Repository not configured; run agent-env profile install <profile>",
        ));
    }
    validate_paths(root, &shared)?;
    validate_paths(root, &local)?;

    let mut sr = resolve_recipe(
        catalog,
        &shared,
        &current.shared_lock,
        false,
        options.update,
        Some(&current.shared),
    )
    .map_err(|e| explain_missing(catalog, e))?;
    let mut lr = resolve_recipe(
        catalog.for_scope(true),
        &local,
        &current.local_lock,
        true,
        options.update,
        Some(&current.local),
    )
    .map_err(explain_missing_local)?;
    refresh_catalog_skills(catalog, &mut sr, &options.refresh_shared)?;
    refresh_catalog_skills(catalog.for_scope(true), &mut lr, &options.refresh_local)?;
    preflight_plugins(root, &sr.plugins, &lr.plugins)?;

    let prefetched = verify_plugin_sources(root, &sr.plugins, &lr.plugins, sources)?;
    let mut candidates = BTreeSet::new();
    let shared_prior = mark_kept(root, &current.shared_lock, &resolution, &mut candidates)?;
    let local_prior = mark_kept(root, &current.local_lock, &resolution, &mut candidates)?;
    let compiled = compile_repo(root, &sr, &shared_prior, sources, false, None).and_then(|sw| {
        let harnesses = sr.harnesses.as_deref();
        let lw = compile_repo(root, &lr, &local_prior, sources, true, harnesses)?;
        Ok((sw, lw))
    });
    let (mut sw, lw) = match compiled {
        Ok(both) => both,
        Err(e) => {
            // An edited skill has to be read again from its source, which may be out of reach.
            let edits: Vec<Conflict> = undecided_edits(root, [&shared_prior, &local_prior])?
                .into_iter()
                .filter(|c| resolution.decide(&c.path) == Decision::Ask)
                .collect();
            return Err(if edits.is_empty() {
                e
            } else {
                conflict_error(&edits, can_diff(&edits))
            });
        }
    };
    add_shared_catalog(catalog, &shared, &mut sw)?;

    for k in sw.keys() {
        if lw.contains_key(k) || current.local_lock.files.contains_key(k) {
            return Err(ShellError::runtime(format!(
                "Shared/local generated path collision: {k}"
            )));
        }
    }
    for k in lw.keys() {
        if current.shared_lock.files.contains_key(k) {
            return Err(ShellError::runtime(format!(
                "Local path collides with existing shared ownership: {k}"
            )));
        }
    }

    let mut sp = reconcile_with(root, &sw, &shared_prior, false, &resolution)?;
    for (_, record) in sp.records.iter_mut().filter(|(p, r)| arrived.contains(*p) && !r.is_kept()) {
        record.owned = true;
    }
    let lp = reconcile_with(root, &lw, &local_prior, false, &resolution)?;
    let mp = reconcile_mcp(
        root,
        &shared.mcp,
        shared.harnesses.as_deref(),
        &current.shared_lock,
        &resolution,
    )?;
    if let (true, Some(summary)) = (one_sided, &mut recovery_summary) {
        let unrecorded: Vec<&str> = sp
            .records
            .iter()
            .filter(|(p, r)| !r.owned && !r.is_kept() && !shared_prior.files.contains_key(*p))
            .map(|(p, _)| p.as_str())
            .collect();
        if !unrecorded.is_empty() {
            let more = if unrecorded.len() > 5 { ", ..." } else { "" };
            summary.push_str(&format!(
                "\n{} file(s) were already here without a record in that lock, so AgentEnv treats them as yours and leaves them when you remove their profile or skill: {}{more}. To hand them over, delete them and run `agent-env apply`.",
                unrecorded.len(),
                unrecorded[..unrecorded.len().min(5)].join(", ")
            ));
        }
    }
    let conflicts: Vec<Conflict> = sp.conflicts.into_iter().chain(lp.conflicts).collect();
    let kept: Vec<String> = sp.kept.into_iter().chain(lp.kept).collect();
    let replaced: Vec<String> = sp.replaced.into_iter().chain(lp.replaced).chain(mp.replaced).collect();
    let moved: BTreeSet<String> =
        sp.moved_directories.into_iter().chain(lp.moved_directories).collect();
    candidates.extend(conflicts.iter().map(|c| c.path.clone()));
    candidates.extend(kept.iter().chain(&replaced).cloned());
    let mut unmatched = resolution.unmatched(&candidates);
    // A file that was put where AgentEnv is about to write may already be what it would write.
    let arriving: BTreeSet<String> = sw
        .keys()
        .filter(|p| !shared_prior.files.contains_key(*p) && !sp.operations.iter().any(|o| o.path == **p))
        .chain(lw.keys().filter(|p| {
            !local_prior.files.contains_key(*p) && !lp.operations.iter().any(|o| o.path == **p)
        }))
        .cloned()
        .collect();
    if !unmatched.is_empty() {
        let missing = resolution.unmatched(&arriving);
        unmatched.retain(|p| missing.contains(p));
    }
    if !unmatched.is_empty() {
        let known: Vec<String> = candidates.into_iter().take(10).collect();
        return Err(ShellError::runtime_with_help(
            format!("No conflicting file at: {}", unmatched.join(", ")),
            if known.is_empty() {
                "No file differs from what AgentEnv would write; leave out --keep and --overwrite"
                    .to_string()
            } else {
                format!(
                    "Use paths relative to the repository root. Files that differ: {}",
                    known.join(", ")
                )
            },
        ));
    }
    if !conflicts.is_empty() {
        return Err(conflict_error(&conflicts, can_diff(&conflicts)));
    }
    let notes: Vec<String> = [
        check_kept_homes(root, &kept, &shared_before, &sr, false)?,
        check_kept_homes(root, &kept, &local_before, &lr, true)?,
    ]
    .into_iter()
    .flatten()
    .collect();
    let note = (!notes.is_empty()).then(|| notes.join("\n"));
    let kept_lines: Vec<String> = kept.iter().map(|p| format!("[=] {p} (kept yours)")).collect();
    let mut ops: Vec<Op> = Vec::new();
    ops.extend(sp.operations);
    ops.extend(lp.operations);
    ops.extend(mp.operations);
    let mut shared_records = sp.records;
    shared_records.extend(mp.records);

    let shared_lock_obj = seal_lock(
        stable_key(&shared)?,
        Some(serde_json::to_value(&sr).map_err(|e| ShellError::runtime(e.to_string()))?),
        shared_records,
    )?;
    let local_lock_obj = seal_lock(
        stable_key(&local)?,
        Some(serde_json::to_value(&lr).map_err(|e| ShellError::runtime(e.to_string()))?),
        lp.records,
    )?;

    if has_shared {
        ops.push(op_preserving_mode(
            root,
            SHARED_PATH,
            &format_json_pretty(&shared)?,
            0o644,
        )?);
        ops.push(op_preserving_mode(
            root,
            SHARED_LOCK,
            &format_json_pretty(&shared_lock_obj)?,
            0o644,
        )?);
    }
    if has_local {
        ops.push(Op {
            path: LOCAL_PATH.to_string(),
            before: snapshot(root, LOCAL_PATH)?,
            after: file_snap(format_json_pretty(&local)?.as_bytes(), 0o600),
        });
        ops.push(Op {
            path: LOCAL_LOCK.to_string(),
            before: snapshot(root, LOCAL_LOCK)?,
            after: file_snap(format_json_pretty(&local_lock_obj)?.as_bytes(), 0o600),
        });
    }

    if options.dry_run {
        let planned: Vec<&Op> = ops.iter().filter(|o| !same_snap(&o.before, &o.after)).collect();
        let mut pending_native = plugin_pending(root, &sr.plugins, &lr.plugins)?;
        pending_native.extend(workspace_pending(root, &sr.plugins, &lr.plugins)?);
        let mut file_lines = planned
            .iter()
            .map(|o| {
                let tag = if o.after.is_none() {
                    "[-]"
                } else if o.before.is_none() {
                    "[+]"
                } else {
                    "[~]"
                };
                format!("{tag} {}", o.path)
            })
            .collect::<Vec<_>>();
        file_lines.extend(kept_lines);
        let plugin_lines = pending_native
            .iter()
            .map(|p| format!("[plugin] {p}"))
            .collect::<Vec<_>>();
        let summary = if !planned.is_empty() || !pending_native.is_empty() {
            format!(
                "Dry run: {} file change(s) and {} native plugin action(s) planned; no files were modified.",
                planned.len(),
                pending_native.len()
            )
        } else {
            "Dry run: repository already matches desired state.".to_string()
        };
        return Ok(ApplyOutput {
            file_lines,
            plugin_lines,
            summary,
            warning: note,
            hook_line: None,
        });
    }

    let mut observations = BTreeMap::new();
    observations.extend(sp.observations);
    observations.extend(lp.observations);
    observations.extend(mp.observations);
    observations.extend(current.inputs);
    if let Some(exp) = options.expected_inputs {
        observations.extend(exp);
    }
    assert_snapshots(root, &observations)?;

    let mut file_lines = Vec::new();
    let saved = SavedCopies::new(REPO_STATE);
    with_lock(root, REPO_STATE, || {
        assert_snapshots(root, &observations)?;
        let removals: BTreeSet<String> = ops
            .iter()
            .filter(|o| o.after.is_none())
            .map(|o| o.path.clone())
            .collect();
        validate_workspace_plugins(root, &sr.plugins, &lr.plugins, &sw, &lw, &removals)?;
        let lw_keys: Vec<String> = lw.keys().cloned().collect();
        let sw_keys: Vec<String> = sw.keys().cloned().collect();
        let prev_local_keys: Vec<String> = current.local_lock.files.keys().cloned().collect();
        ensure_ignored(root, LOCAL_PATH, &lw_keys, &sw_keys, &prev_local_keys)?;

        let validation_rel = format!("{REPO_STATE}/plugin-validations.json");
        let file_inputs: BTreeMap<String, Snapshot> = observations
            .iter()
            .filter(|(p, _)| *p != &validation_rel)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for o in ops.iter().filter(|o| replaced.contains(&o.path) && o.before.is_some()) {
            saved.copy(root, &o.path, &o.before)?;
        }
        let moves: Vec<Move> = moved
            .iter()
            .map(|p| Move {
                from: p.clone(),
                to: saved.location(p),
            })
            .collect();
        transaction_with_moves(root, REPO_STATE, &ops, &moves, &file_inputs, || {
            assert_workspace_payloads(root, &sr.plugins, &lr.plugins)?;
            if !drift(root, &shared_lock_obj)?.is_empty() {
                return Err(ShellError::runtime(
                    "Shared package inventory changed during apply",
                ));
            }
            if !drift(root, &local_lock_obj)?.is_empty() {
                return Err(ShellError::runtime(
                    "Local managed inventory changed during apply",
                ));
            }
            Ok(())
        })?;

        prune_workspace_validations(root, &sr.plugins, &lr.plugins)?;
        for o in ops.iter().filter(|o| !same_snap(&o.before, &o.after)) {
            let tag = if o.after.is_none() {
                "[-]"
            } else if o.before.is_none() {
                "[+]"
            } else {
                "[~]"
            };
            file_lines.push(format!("{tag} {}", o.path));
        }
        apply_plugins(root, &sr.plugins, &lr.plugins, &prefetched, sources)?;
        Ok(())
    })?;
    file_lines.extend(kept_lines);
    if !replaced.is_empty() {
        file_lines.push(format!("Your replaced files are saved in {}", saved.dir));
    }
    let applied = "Repository desired state applied. Native sessions need reload/restart; live skill discovery not tested.";

    Ok(ApplyOutput {
        file_lines,
        plugin_lines: Vec::new(),
        summary: match recovery_summary {
            Some(note) => format!("{applied}\n{note}"),
            None => applied.to_string(),
        },
        warning: note,
        hook_line: None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShadowedSkill {
    pub name: String,
    pub path: String,
    pub personal_path: String,
}

/// Files of an installed skill, ignoring the receipt that records where it came from.
fn installed_skill_files(dir: &Path) -> Option<BTreeMap<PathBuf, Vec<u8>>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                walk(base, &path, out)?;
            } else if entry.file_name() != "AGENTENV-PROVENANCE.json"
                && entry.file_type()?.is_file()
            {
                let rel = path.strip_prefix(base).unwrap_or(&path).to_path_buf();
                let bytes = fs::read(&path)?;
                // A Windows checkout may differ from the personal copy only in line endings.
                let bytes = if EXACT_CHECKOUT {
                    bytes
                } else {
                    to_lf(&bytes).into_owned()
                };
                out.insert(rel, bytes);
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out).ok()?;
    out.contains_key(Path::new("SKILL.md")).then_some(out)
}

/// Repository skills that Claude Code ignores because a different personal skill has the same name.
pub fn shadowed_skills_in(root: &Path, recipe: &Recipe, claude_home: &Path) -> Vec<ShadowedSkill> {
    if !active_harness_set(recipe.harnesses.as_deref()).contains("claude") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for scope in &recipe.scopes {
        for skill in scope.skills.iter().filter(|s| s.policy != "private") {
            let personal = claude_home.join("skills").join(&skill.name);
            let Some(theirs) = installed_skill_files(&personal) else {
                continue;
            };
            let Ok(base) = recipe.skill_base(scope, skill) else {
                continue;
            };
            // Components share the copy at the root.
            if !seen.insert(base.clone()) {
                continue;
            }
            if installed_skill_files(&root.join(base)).is_some_and(|ours| ours != theirs) {
                out.push(ShadowedSkill {
                    name: skill.name.clone(),
                    path: scope.path.clone(),
                    personal_path: personal.to_string_lossy().into_owned(),
                });
            }
        }
    }
    out
}

fn claude_home() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home_dir().ok().map(|h| h.join(".claude")),
    }
}

pub fn shadowed_skills(root: &Path, catalog: &Catalog) -> Result<Vec<ShadowedSkill>, ShellError> {
    let Some(home) = claude_home() else {
        return Ok(Vec::new());
    };
    let cur = read_project(root)?;
    let recipe = resolve_for_report(catalog, &cur.shared, &cur.shared_lock, false)?;
    Ok(shadowed_skills_in(root, &recipe, &home))
}

pub fn shadow_warning(shadowed: &[ShadowedSkill]) -> Option<String> {
    if shadowed.is_empty() {
        return None;
    }
    // Components with different versions of a skill share one personal copy.
    let list: BTreeSet<String> = shadowed
        .iter()
        .map(|s| format!("{} ({})", s.name, s.personal_path))
        .collect();
    Some(format!(
        "WARNING: Claude Code will run your personal copy instead of this repository's version of: {}. Remove or rename the personal copy, or bring both to the same version (`agent-env machine apply`, `agent-env update`, `agent-env skill update`).",
        list.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

pub fn apply_project_with_hooks(
    root: &Path,
    catalog: &Catalog,
    options: ApplyProjectOptions,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let dry_run = options.dry_run;
    let no_hooks = options.no_hooks;
    // Until a rebuild is applied, the declarations and lock on disk cannot be read.
    let readable = !(dry_run && options.rebuild_lock);
    let mut out = apply_project(root, catalog, options, sources)?;
    if readable {
        let shadowed = shadow_warning(&shadowed_skills(root, catalog)?);
        let warnings: Vec<String> = out.warning.take().into_iter().chain(shadowed).collect();
        out.warning = (!warnings.is_empty()).then(|| warnings.join("\n"));
    }
    if dry_run || no_hooks {
        return Ok(out);
    }
    if available("gortex") {
        let root_str = root.to_string_lossy().into_owned();
        match run_command(
            &["gortex", "track", &root_str],
            root,
            CommandOptions {
                interactive: true,
                timeout_ms: Some(300_000),
                ..Default::default()
            },
        ) {
            Ok(_) => {
                out.hook_line =
                    Some("Gortex tracking requested; graph readiness is not verified.".to_string());
            }
            Err(e) => {
                let failed = format!(
                    "WARNING: Gortex tracking failed (repository desired state was already applied): {e}"
                );
                out.warning = Some(match out.warning.take() {
                    Some(prev) => format!("{prev}\n{failed}"),
                    None => failed,
                });
            }
        }
    } else {
        out.hook_line =
            Some("Gortex not on PATH. Use agent-env machine apply to install it.".to_string());
    }
    Ok(out)
}

fn validate_plugin_agent(agent: &str, plugin_id: &str) -> Result<String, ShellError> {
    if agent != "claude" && agent != "antigravity" {
        return Err(ShellError::runtime(
            "Codex native CLI cannot install project-scoped plugins; use portable skill install",
        ));
    }
    if agent == "claude" {
        let parts: Vec<&str> = plugin_id.split('@').collect();
        if parts.len() != 2 {
            return Err(ShellError::runtime("Use plugin@marketplace"));
        }
        validate_id(parts[0])?;
        validate_id(parts[1])?;
    } else {
        validate_id(plugin_id)?;
    }
    Ok(agent.to_string())
}

pub fn install_project_profile(
    root: &Path,
    catalog: &Catalog,
    raw_profile: &str,
    raw_path: &str,
    flags: impl Into<ApplyFlags>,
    harnesses: Option<&[String]>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = cur.shared.clone();
    let target = validate_component(raw_path)?;
    let profile_name = validate_id(raw_profile)?;
    expand(catalog, std::slice::from_ref(&profile_name)).map_err(|e| explain_missing(catalog, e))?;
    let entry = manifest.components.entry(target).or_default();
    if !entry.contains(&profile_name) {
        entry.push(profile_name);
    }
    if let Some(h) = harnesses {
        let normalized = normalize_harnesses(h)?;
        if is_default_harnesses(Some(&normalized)) {
            manifest.harnesses = None;
        } else {
            manifest.harnesses = Some(normalized);
        }
    }
    apply_project_with_hooks(
        root,
        catalog,
        ApplyProjectOptions {
            shared: Some(manifest),
            expected_inputs: Some(cur.inputs),
            no_hooks,
            resolution,
            ..Default::default()
        },
        sources,
    )
}

pub fn set_project_harnesses(
    root: &Path,
    catalog: &Catalog,
    harnesses: &[String],
    update: bool,
    dry_run: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    if !cur.has_shared && !cur.has_local {
        return Err(ShellError::runtime(
            "Repository not configured; run agent-env profile install <profile>",
        ));
    }
    let mut manifest = cur.shared.clone();
    let normalized = normalize_harnesses(harnesses)?;
    if is_default_harnesses(Some(&normalized)) {
        manifest.harnesses = None;
    } else {
        manifest.harnesses = Some(normalized);
    }
    apply_project_with_hooks(
        root,
        catalog,
        ApplyProjectOptions {
            shared: Some(manifest),
            expected_inputs: Some(cur.inputs),
            update,
            dry_run,
            no_hooks,
            resolution,
            ..Default::default()
        },
        sources,
    )
}

pub fn remove_project_profile(
    root: &Path,
    catalog: &Catalog,
    raw_profile: &str,
    raw_path: &str,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = cur.shared.clone();
    let target = validate_component(raw_path)?;
    let profile_name = validate_id(raw_profile)?;
    let existing = manifest.components.get(&target).cloned().unwrap_or_default();
    if !existing.contains(&profile_name) {
        return Err(ShellError::runtime(format!(
            "Profile not declared at {target}"
        )));
    }
    let next: Vec<String> = existing
        .into_iter()
        .filter(|item| item != &profile_name)
        .collect();
    if next.is_empty() {
        manifest.components.remove(&target);
    } else {
        manifest.components.insert(target, next);
    }
    apply_project_with_hooks(
        root,
        catalog,
        ApplyProjectOptions {
            shared: Some(manifest),
            expected_inputs: Some(cur.inputs),
            no_hooks,
            resolution,
            ..Default::default()
        },
        sources,
    )
}

pub struct InstallExternalSkillArgs<'a, F: Into<ApplyFlags> = bool> {
    pub repo: &'a str,
    pub skill: &'a str,
    pub source_path: &'a str,
    pub revision: Option<&'a str>,
    pub path: &'a str,
    pub manual: bool,
    pub local: bool,
    /// `true` to skip hooks, or `ApplyFlags` to also settle conflicting files.
    pub no_hooks: F,
}

pub fn install_external_skill<F: Into<ApplyFlags>>(
    root: &Path,
    catalog: &Catalog,
    args: InstallExternalSkillArgs<'_, F>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let repo = validate_source(args.repo)?;
    let revision = match args.revision {
        Some(r) => validate_revision(r)?,
        None => head(&repo, Some(&sources.url_resolver()))?,
    };
    let git = GitSource {
        repo,
        revision,
        path: args.source_path.to_string(),
        git_ref: None,
    };
    let declared = DeclaredSkill {
        name: validate_id(args.skill)?,
        path: validate_component(args.path)?,
        policy: if args.manual { "manual" } else { "auto" }.to_string(),
        git: Some(git),
    };
    declare_skill(root, catalog, declared, args.local, args.no_hooks, sources)
}

/// Declare a skill and reconcile. Declaring the same skill from the same source again replaces the
/// earlier declaration.
pub fn declare_skill(
    root: &Path,
    catalog: &Catalog,
    declared: DeclaredSkill,
    local: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = if local {
        cur.local.clone()
    } else {
        cur.shared.clone()
    };
    let slot = manifest
        .skills
        .iter_mut()
        .find(|s| s.name == declared.name && s.path == declared.path);
    match slot {
        Some(existing) => {
            let repo = |s: &DeclaredSkill| s.git.as_ref().map(|g| g.repo.clone());
            if repo(existing) != repo(&declared) {
                return Err(ShellError::runtime_with_help(
                    format!(
                        "Skill already declared from {}: {}",
                        repo(existing).unwrap_or_else(|| "the catalog".to_string()),
                        declared.name
                    ),
                    "Remove it first with `agent-env skill remove`",
                ));
            }
            *existing = declared;
        }
        None => manifest.skills.push(declared),
    }
    let mut opts = ApplyProjectOptions {
        expected_inputs: Some(cur.inputs),
        no_hooks,
        resolution,
        ..Default::default()
    };
    if local {
        opts.local = Some(manifest);
    } else {
        opts.shared = Some(manifest);
    }
    apply_project_with_hooks(root, catalog, opts, sources)
}

pub fn remove_external_skill(
    root: &Path,
    catalog: &Catalog,
    name: &str,
    path: &str,
    local: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = if local {
        cur.local.clone()
    } else {
        cur.shared.clone()
    };
    let target = validate_component(path)?;
    let safe_name = validate_id(name)?;
    let before = manifest.skills.len();
    manifest
        .skills
        .retain(|s| !(s.name == safe_name && s.path == target));
    if manifest.skills.len() == before {
        return Err(ShellError::runtime(
            "External skill not declared (profile-owned skills are removed through their profile)",
        ));
    }
    let mut opts = ApplyProjectOptions {
        expected_inputs: Some(cur.inputs),
        no_hooks,
        resolution,
        ..Default::default()
    };
    if local {
        opts.local = Some(manifest);
    } else {
        opts.shared = Some(manifest);
    }
    apply_project_with_hooks(root, catalog, opts, sources)
}

pub struct InstallProjectPluginArgs<'a, F: Into<ApplyFlags> = bool> {
    pub id: &'a str,
    pub source: &'a str,
    pub agent: &'a str,
    pub source_path: Option<&'a str>,
    pub revision: Option<&'a str>,
    pub local: bool,
    /// `true` to skip hooks, or `ApplyFlags` to also settle conflicting files.
    pub no_hooks: F,
}

pub fn install_project_plugin<F: Into<ApplyFlags>>(
    root: &Path,
    catalog: &Catalog,
    args: InstallProjectPluginArgs<'_, F>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = args.no_hooks.into();
    let cur = read_project(root)?;
    let mut manifest = if args.local {
        cur.local.clone()
    } else {
        cur.shared.clone()
    };
    let agent = validate_plugin_agent(args.agent, args.id)?;
    let repo = validate_source(args.source)?;
    if manifest
        .plugins
        .iter()
        .any(|p| p.id == args.id && p.agent == agent)
    {
        return Err(ShellError::runtime("Plugin already declared"));
    }
    if agent == "claude" && args.source_path.is_some() {
        return Err(ShellError::runtime(
            "Claude source path comes from its marketplace",
        ));
    }
    let rev = match args.revision {
        Some(r) => validate_revision(r)?,
        None => head(&repo, Some(&sources.url_resolver()))?,
    };
    let path = if agent == "antigravity" {
        let p = args.source_path.unwrap_or(".");
        validate_relative(p, true)?;
        Some(p.to_string())
    } else {
        None
    };
    manifest.plugins.push(NativePlugin {
        agent,
        id: args.id.to_string(),
        repo,
        revision: rev,
        path,
    });
    let mut opts = ApplyProjectOptions {
        expected_inputs: Some(cur.inputs),
        no_hooks,
        resolution,
        ..Default::default()
    };
    if args.local {
        opts.local = Some(manifest);
    } else {
        opts.shared = Some(manifest);
    }
    apply_project_with_hooks(root, catalog, opts, sources)
}

pub fn remove_project_plugin(
    root: &Path,
    catalog: &Catalog,
    id: &str,
    agent: &str,
    local: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = if local {
        cur.local.clone()
    } else {
        cur.shared.clone()
    };
    let agent_checked = validate_plugin_agent(agent, id)?;
    let before = manifest.plugins.len();
    manifest
        .plugins
        .retain(|p| !(p.id == id && p.agent == agent_checked));
    if manifest.plugins.len() == before {
        return Err(ShellError::runtime("Plugin is not declared by AgentEnv"));
    }
    let mut opts = ApplyProjectOptions {
        expected_inputs: Some(cur.inputs),
        no_hooks,
        resolution,
        ..Default::default()
    };
    if local {
        opts.local = Some(manifest);
    } else {
        opts.shared = Some(manifest);
    }
    apply_project_with_hooks(root, catalog, opts, sources)
}

/// Declares a project MCP server and writes it for every selected agent.
pub fn add_mcp_server(
    root: &Path,
    catalog: &Catalog,
    server: McpServer,
    replace: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    server.validate()?;
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = cur.shared.clone();
    match manifest.mcp.iter_mut().find(|s| s.name == server.name) {
        Some(_) if !replace => {
            return Err(ShellError::runtime_with_help(
                format!("MCP server already declared: {}", server.name),
                "Add --replace to change it",
            ));
        }
        Some(slot) => *slot = server,
        None => manifest.mcp.push(server),
    }
    manifest.mcp.sort_by(|a, b| a.name.cmp(&b.name));
    apply_project_with_hooks(
        root,
        catalog,
        ApplyProjectOptions {
            shared: Some(manifest),
            expected_inputs: Some(cur.inputs),
            no_hooks,
            resolution,
            ..Default::default()
        },
        sources,
    )
}

pub fn remove_mcp_server(
    root: &Path,
    catalog: &Catalog,
    name: &str,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let ApplyFlags { no_hooks, resolution } = flags.into();
    let cur = read_project(root)?;
    let mut manifest = cur.shared.clone();
    manifest.mcp.retain(|s| s.name != name);
    if manifest.mcp.len() == cur.shared.mcp.len() {
        return Err(ShellError::runtime(format!(
            "MCP server not declared by AgentEnv: {name}"
        )));
    }
    apply_project_with_hooks(
        root,
        catalog,
        ApplyProjectOptions {
            shared: Some(manifest),
            expected_inputs: Some(cur.inputs),
            no_hooks,
            resolution,
            ..Default::default()
        },
        sources,
    )
}

// --- Inspection / Info ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInventoryRow {
    pub path: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileScopeSummary {
    pub path: String,
    pub profiles: Vec<String>,
    pub skills: Vec<SkillSummary>,
    pub specialists: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub policy: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopedPlugin {
    #[serde(flatten)]
    pub plugin: NativePlugin,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInspection {
    pub root: String,
    pub harnesses: Vec<String>,
    pub profiles: Vec<ProfileScopeSummary>,
    pub local_skills: Vec<DeclaredSkill>,
    pub desired_plugins: Vec<ScopedPlugin>,
    pub mcp_servers: Vec<McpServer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_catalog: Option<GitSource>,
    pub workspace_validations: BTreeMap<String, ValidationEntry>,
    pub native_receipts: BTreeMap<String, NativePluginReceipt>,
    pub live_native: Option<Vec<LivePluginEntry>>,
    pub files: Vec<FileInventoryRow>,
    pub drift: Vec<DriftEntry>,
    pub kept: Vec<String>,
    pub native_pending: Vec<String>,
    pub shadowed_skills: Vec<ShadowedSkill>,
    pub inherited: String,
    pub configured: bool,
}

fn read_state_entries<T: serde::de::DeserializeOwned>(
    root: &Path,
    rel_path: &str,
) -> Result<BTreeMap<String, T>, ShellError> {
    let raw: Value = read_json_or(root, rel_path, json!({ "schema": 1, "entries": {} }))?;
    let entries = raw
        .as_object()
        .and_then(|o| o.get("entries"))
        .and_then(|v| v.as_object())
        .ok_or_else(|| ShellError::runtime(format!("Invalid native state: {rel_path}")))?;
    let mut out = BTreeMap::new();
    for (k, v) in entries {
        if !v.is_object() {
            return Err(ShellError::runtime(format!(
                "Invalid native state entry: {rel_path}"
            )));
        }
        let parsed: T = serde_json::from_value(v.clone())
            .map_err(|_| ShellError::runtime(format!("Invalid native state entry: {rel_path}")))?;
        out.insert(k.clone(), parsed);
    }
    Ok(out)
}

fn inventory(
    root: &Path,
    prefixes: &[String],
    managed: &BTreeMap<String, crate::engine::render::Receipt>,
) -> Result<Vec<FileInventoryRow>, ShellError> {
    let mut entries = Vec::new();
    for prefix in prefixes {
        let dir = safe_path(root, prefix)?;
        let Some(st) = lstat(&dir)? else { continue };
        if !st.is_dir() || st.file_type().is_symlink() {
            continue;
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        for n in names {
            let p = format!("{prefix}/{n}");
            let p_slash = format!("{p}/");
            let owned = managed
                .iter()
                .any(|(k, r)| (k == &p || k.starts_with(&p_slash)) && r.owned);
            let known = managed
                .keys()
                .any(|k| k == &p || k.starts_with(&p_slash));
            entries.push(FileInventoryRow {
                path: p,
                status: if owned {
                    "managed"
                } else if known {
                    "observed"
                } else {
                    "unmanaged"
                }
                .to_string(),
            });
        }
    }
    Ok(entries)
}

pub fn inspect_project(
    root: &Path,
    catalog: &Catalog,
    live: bool,
) -> Result<ProjectInspection, ShellError> {
    let cur = read_project(root)?;
    let s = resolve_for_report(catalog, &cur.shared, &cur.shared_lock, false)?;
    let l = resolve_for_report(catalog, &cur.local, &cur.local_lock, true)?;

    let mut managed = cur.shared_lock.files.clone();
    managed.extend(cur.local_lock.files.clone());

    let mut prefixes = vec![
        ".agents/skills".to_string(),
        ".agents/library".to_string(),
        ".agents/plugins".to_string(),
        ".agents/agents".to_string(),
        ".claude/skills".to_string(),
        ".claude/agents".to_string(),
        ".codex/agents".to_string(),
        ".cursor/agents".to_string(),
        ".github/agents".to_string(),
    ];
    let mut seen_prefixes: BTreeSet<String> = prefixes.iter().cloned().collect();
    for scope in s.scopes.iter().chain(l.scopes.iter()) {
        if scope.path != "." {
            for p in [".agents/skills", ".agents/library", ".claude/skills"] {
                let full = format!("{}/{p}", scope.path);
                if seen_prefixes.insert(full.clone()) {
                    prefixes.push(full);
                }
            }
        }
    }

    let receipts: BTreeMap<String, NativePluginReceipt> =
        read_state_entries(root, &format!("{REPO_STATE}/native-plugins.json"))?;
    let workspace_validations: BTreeMap<String, ValidationEntry> =
        read_state_entries(root, &format!("{REPO_STATE}/plugin-validations.json"))?;

    let live_native = if live {
        let rows = live_plugins(root)
            .into_iter()
            .map(|mut r| {
                let installed = receipts.values().find(|p| {
                    r.agent == p.spec.agent
                        && r.id.as_deref() == Some(p.spec.id.as_str())
                        && r.scope.as_deref() == Some(p.scope.as_str())
                        && r.project_path
                            .as_deref()
                            .is_some_and(|pp| same_path(Path::new(pp), root))
                });
                r.ownership = Some(
                    if installed.is_some_and(|p| p.owned) {
                        "managed"
                    } else if installed.is_some() {
                        "observed"
                    } else if r.status.is_some() {
                        "unverified"
                    } else {
                        "unmanaged"
                    }
                    .to_string(),
                );
                r
            })
            .collect();
        Some(rows)
    } else {
        None
    };

    let harnesses = s
        .harnesses
        .clone()
        .unwrap_or_else(|| DEFAULT_HARNESSES.iter().map(|h| (*h).to_string()).collect());

    let profiles = s
        .scopes
        .iter()
        .map(|v| ProfileScopeSummary {
            path: v.path.clone(),
            profiles: v.profiles.clone(),
            skills: v
                .skills
                .iter()
                .map(|k| SkillSummary {
                    name: k.name.clone(),
                    policy: k.policy.clone(),
                })
                .collect(),
            specialists: v.agents.iter().map(|a| a.name.clone()).collect(),
        })
        .collect();

    let mut desired_plugins = Vec::new();
    for p in &s.plugins {
        desired_plugins.push(ScopedPlugin {
            plugin: p.clone(),
            scope: "project".to_string(),
        });
    }
    for p in &l.plugins {
        desired_plugins.push(ScopedPlugin {
            plugin: p.clone(),
            scope: "local".to_string(),
        });
    }

    let drift_entries = project_drift(root, &cur, &s, &l)?;
    let mut native_pending = plugin_pending(root, &s.plugins, &l.plugins)?;
    native_pending.extend(workspace_pending(root, &s.plugins, &l.plugins)?);

    Ok(ProjectInspection {
        root: root.to_string_lossy().into_owned(),
        harnesses,
        profiles,
        local_skills: cur.local.skills,
        desired_plugins,
        mcp_servers: cur.shared.mcp,
        shared_catalog: cur.shared.catalog,
        workspace_validations,
        native_receipts: receipts,
        live_native,
        files: inventory(root, &prefixes, &managed)?,
        drift: drift_entries,
        kept: managed
            .iter()
            .filter(|(_, r)| r.is_kept())
            .map(|(p, _)| p.clone())
            .collect(),
        native_pending,
        shadowed_skills: claude_home()
            .map(|h| shadowed_skills_in(root, &s, &h))
            .unwrap_or_default(),
        inherited: "Machine configuration is separate; run agent-env machine info".to_string(),
        configured: cur.has_shared || cur.has_local,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_skill_comparison_follows_checkout_line_endings() {
        let files = |text: &str| {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("SKILL.md"), text).unwrap();
            installed_skill_files(dir.path()).unwrap()
        };
        assert_eq!(files("a\r\nb\r\n") == files("a\nb\n"), !EXACT_CHECKOUT);
        assert_ne!(files("a\n"), files("b\n"));
    }
}
