//! Rebuild `.agents/env.lock.json` from Git after a branch merge or accidental damage.
//!
//! The lock is sealed, so Git cannot merge it. Each side of the merge has a valid lock though, and
//! together they say which files AgentEnv wrote and which content was pinned.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::engine::conflicts::{OnDisk, on_disk, unchanged};
use crate::engine::model::{
    Catalog, DeclaredSkill, Manifest, NativePlugin, Recipe, stable_key, validate_manifest,
    validate_manifest_value,
};
use crate::engine::project::{SHARED_LOCK, SHARED_PATH, resolve_recipe};
use crate::engine::render::{Lock, Receipt, block_range, in_file, seal_lock, validate_lock_value};
use crate::engine::sources::repo_git;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{Snapshot, SnapshotEntry, snap_text, snapshot};

const HISTORY_LIMIT: &str = "50";

/// A declaration and the lock that was written for it.
struct Side {
    label: String,
    manifest: Manifest,
    lock: Lock,
    recipe: Recipe,
}

pub struct RecoveredLock {
    pub manifest: Manifest,
    pub lock: Lock,
    /// The files this was computed from, to be re-checked before anything is written.
    pub inputs: BTreeMap<String, Snapshot>,
    /// Generated files that the merge combined or left conflict markers in.
    pub regenerate: BTreeSet<String>,
    pub summary: String,
}

pub fn has_conflict_markers(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("<<<<<<< ")) && text.lines().any(|l| l.starts_with(">>>>>>> "))
}

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    repo_git(args, root)
        .ok()
        .map(|out| String::from_utf8_lossy(&out).into_owned())
}

/// Read a file as `<revision>:<path>`, or from the index when the revision is `:<stage>`.
fn git_json(root: &Path, revision: &str, path: &str) -> Option<Value> {
    serde_json::from_str(&git_text(root, &["show", &format!("{revision}:{path}")])?).ok()
}

fn side(label: &str, manifest: &Value, lock: &Value) -> Option<Side> {
    let manifest = validate_manifest_value(manifest, false).ok()?;
    let lock = validate_lock_value(lock, false).ok()?;
    let recipe = serde_json::from_value(lock.recipe.clone()?).ok()?;
    (lock.manifest == stable_key(&manifest).ok()?).then(|| Side {
        label: label.to_string(),
        manifest,
        lock,
        recipe,
    })
}

fn side_at(root: &Path, revision: &str) -> Option<Side> {
    side(
        revision,
        &git_json(root, revision, SHARED_PATH)?,
        &git_json(root, revision, SHARED_LOCK)?,
    )
}

/// What was last applied here, committed or not.
fn working_side(root: &Path) -> Option<Side> {
    let read = |path: &str| -> Option<Value> {
        serde_json::from_str(&snap_text(&snapshot(root, path).ok()?).ok()?).ok()
    };
    side("the working tree", &read(SHARED_PATH)?, &read(SHARED_LOCK)?)
}

fn push_side(sides: &mut Vec<Side>, found: Option<Side>) {
    if let Some(s) = found
        && !sides.iter().any(|known| known.lock == s.lock) {
            sides.push(s);
        }
}

struct Sides {
    all: Vec<Side>,
    merging: bool,
}

fn find_sides(root: &Path) -> Sides {
    let mut all = Vec::new();
    let mut merging = false;
    push_side(&mut all, working_side(root));
    push_side(&mut all, side_at(root, "HEAD"));
    for other in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"] {
        if git_text(root, &["rev-parse", "--verify", "--quiet", other]).is_some() {
            merging = true;
            push_side(&mut all, side_at(root, other));
        }
    }
    // `git merge --squash` and `git stash pop` leave the sides only in the index.
    for stage in [":2", ":3"] {
        if let Some(lock) = git_json(root, stage, SHARED_LOCK) {
            merging = true;
            let manifest =
                git_json(root, stage, SHARED_PATH).or_else(|| git_json(root, ":0", SHARED_PATH));
            push_side(&mut all, manifest.and_then(|m| side(stage, &m, &lock)));
        }
    }
    if !merging && all.is_empty() {
        // The merge is already committed, with a lock that does not validate.
        for parent in ["HEAD^1", "HEAD^2"] {
            push_side(&mut all, side_at(root, parent));
        }
        merging = git_text(root, &["rev-parse", "--verify", "--quiet", "HEAD^2"]).is_some();
    }
    if all.is_empty() {
        let log = git_text(
            root,
            &["log", "-n", HISTORY_LIMIT, "--format=%h", "--", SHARED_LOCK],
        )
        .unwrap_or_default();
        push_side(&mut all, log.lines().find_map(|commit| side_at(root, commit)));
    }
    Sides { all, merging }
}

/// Three-way merge of keyed entries, keeping our order and appending what they added.
fn merge_entries<T: Clone + PartialEq>(
    base: &[T],
    ours: &[T],
    theirs: &[T],
    key: impl Fn(&T) -> String,
) -> Result<Vec<T>, ShellError> {
    let find = |list: &[T], k: &str| list.iter().find(|v| key(v) == k).cloned();
    let mut keys: Vec<String> = Vec::new();
    for entry in ours.iter().chain(theirs) {
        let k = key(entry);
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut merged = Vec::new();
    for k in keys {
        let (b, o, t) = (find(base, &k), find(ours, &k), find(theirs, &k));
        let chosen = if o == t || t == b {
            o
        } else if o == b {
            t
        } else {
            return Err(ShellError::runtime_with_help(
                format!("Both branches changed {k} in {SHARED_PATH}"),
                format!("Edit {SHARED_PATH} to the version you want, then run `agent-env apply --rebuild-lock` again"),
            ));
        };
        merged.extend(chosen);
    }
    Ok(merged)
}

fn merge_manifests(base: &Manifest, ours: &Manifest, theirs: &Manifest) -> Result<Manifest, ShellError> {
    let mut merged = Manifest::empty();
    let paths: BTreeSet<&String> = ours.components.keys().chain(theirs.components.keys()).collect();
    for path in paths {
        let list = |m: &Manifest| m.components.get(path).cloned().unwrap_or_default();
        let profiles = merge_entries(&list(base), &list(ours), &list(theirs), |p| p.clone())?;
        if !profiles.is_empty() {
            merged.components.insert(path.clone(), profiles);
        }
    }
    merged.skills = merge_entries(&base.skills, &ours.skills, &theirs.skills, |s| {
        format!("skill {} at {}", s.name, s.path)
    })?;
    merged.plugins = merge_entries(&base.plugins, &ours.plugins, &theirs.plugins, |p| {
        format!("plugin {} for {}", p.id, p.agent)
    })?;
    let harnesses = |m: &Manifest| vec![m.harnesses.clone()];
    merged.harnesses = merge_entries(&harnesses(base), &harnesses(ours), &harnesses(theirs), |_| {
        "harnesses".to_string()
    })?
    .into_iter()
    .next()
    .flatten();
    validate_manifest(&merged, false)?;
    Ok(merged)
}

fn read_manifest(root: &Path, on_disk: &Snapshot) -> Result<(Manifest, bool), ShellError> {
    if !matches!(on_disk, Some(SnapshotEntry::File { .. })) {
        return Err(ShellError::runtime(format!(
            "No regular file at {SHARED_PATH}; restore it before rebuilding the lock"
        )));
    }
    let text = snap_text(on_disk)?;
    let parsed = serde_json::from_str::<Value>(&text);
    if let Ok(value) = &parsed {
        return Ok((validate_manifest_value(value, false)?, false));
    }
    let stage = |n: &str| {
        git_json(root, n, SHARED_PATH).and_then(|v| validate_manifest_value(&v, false).ok())
    };
    if has_conflict_markers(&text)
        && let (Some(ours), Some(theirs)) = (stage(":2"), stage(":3")) {
            let base = stage(":1").unwrap_or_else(Manifest::empty);
            return Ok((merge_manifests(&base, &ours, &theirs)?, true));
        }
    Err(ShellError::runtime_with_help(
        format!("{SHARED_PATH} is not valid JSON"),
        "Resolve its conflict markers or syntax error by hand, then run `agent-env apply --rebuild-lock` again",
    ))
}

fn declares_same(a: &Manifest, b: &Manifest, path: &str) -> bool {
    let skills = |m: &Manifest| -> Vec<DeclaredSkill> {
        m.skills.iter().filter(|s| s.path == path).cloned().collect()
    };
    a.components.get(path) == b.components.get(path) && skills(a) == skills(b)
}

/// Reuse every pinned scope that a side already resolved for the same declarations; the rest is
/// resolved from the active catalog, as when a profile is installed.
fn merged_recipe(
    catalog: &Catalog,
    manifest: &Manifest,
    sides: &[Side],
) -> Result<Recipe, ShellError> {
    if let Some(same) = sides.iter().find(|s| s.manifest == *manifest) {
        return Ok(same.recipe.clone());
    }
    let mut known = Manifest::empty();
    let mut recipe = sides[0].recipe.clone();
    recipe.scopes.clear();
    recipe.plugins.clear();
    let paths: BTreeSet<&String> = manifest
        .components
        .keys()
        .chain(manifest.skills.iter().map(|s| &s.path))
        .collect();
    for path in paths {
        let found = sides.iter().find_map(|s| {
            let scope = s.recipe.scopes.iter().find(|scope| scope.path == **path)?;
            declares_same(&s.manifest, manifest, path).then_some((s, scope))
        });
        let Some((side, scope)) = found else { continue };
        recipe.scopes.push(scope.clone());
        if let Some(profiles) = side.manifest.components.get(path) {
            known.components.insert(path.clone(), profiles.clone());
        }
        let skills = side.manifest.skills.iter().filter(|s| s.path == **path);
        known.skills.extend(skills.cloned());
    }
    let absent = |list: &[NativePlugin], p: &NativePlugin| {
        !list.iter().any(|known| known.agent == p.agent && known.id == p.id)
    };
    for s in sides {
        for p in &s.manifest.plugins {
            if absent(&known.plugins, p) {
                known.plugins.push(p.clone());
            }
        }
        for p in &s.recipe.plugins {
            if absent(&recipe.plugins, p) {
                recipe.plugins.push(p.clone());
            }
        }
    }
    // `resolve_recipe` returns a recipe untouched when the declarations match, but this one still
    // needs its plugins and harnesses settled. Only a difference in harnesses is never carried over.
    known.harnesses = match manifest.harnesses {
        None => Some(vec!["claude".to_string()]),
        Some(_) => None,
    };
    let value = serde_json::to_value(&recipe).map_err(|e| ShellError::runtime(e.to_string()))?;
    let lock = seal_lock(stable_key(&known)?, Some(value), BTreeMap::new())?;
    resolve_recipe(catalog, manifest, &lock, false, false, Some(&known))
}

/// Whether a merge left conflict markers in generated content. Markers in content that belongs to
/// the user are an error, because only the user can resolve them.
fn garbled(root: &Path, path: &str, receipt: &Receipt) -> Result<bool, ShellError> {
    let OnDisk::Entry(entry @ Some(SnapshotEntry::File { .. })) = on_disk(root, path)? else {
        return Ok(false);
    };
    let text = snap_text(&entry)?;
    if !has_conflict_markers(&text) {
        return Ok(false);
    }
    if receipt.is_kept() {
        return Err(ShellError::runtime_with_help(
            format!("Unresolved merge conflict in a file you keep yourself: {path}"),
            "Resolve its conflict markers, then run `agent-env apply --rebuild-lock` again",
        ));
    }
    if receipt.kind != "block" {
        return Ok(true);
    }
    let Some(block) = block_range(&text).map_err(|e| in_file(e, path))? else {
        return Ok(false);
    };
    let marker = |part: &str| {
        part.lines()
            .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
    };
    if marker(&text[..block.start]) || marker(&text[block.stop..]) {
        return Err(ShellError::runtime_with_help(
            format!("Unresolved merge conflict outside the AgentEnv block: {path}"),
            "Resolve the conflict markers around the block, then run `agent-env apply --rebuild-lock` again",
        ));
    }
    Ok(true)
}

/// Combine what the sides recorded, preferring for each file the record that matches the disk.
fn merged_files(
    root: &Path,
    sides: &Sides,
    regenerate: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, Receipt>, ShellError> {
    let mut files = BTreeMap::new();
    let paths: BTreeSet<&String> = sides.all.iter().flat_map(|s| s.lock.files.keys()).collect();
    for path in paths {
        let records: Vec<&Receipt> =
            sides.all.iter().filter_map(|s| s.lock.files.get(path)).collect();
        let mut chosen = records[0];
        let mut settled = false;
        for r in &records {
            if r.is_kept() || unchanged(root, path, r)? != Some(false) {
                (chosen, settled) = (r, true);
                break;
            }
        }
        if garbled(root, path, chosen)? {
            regenerate.insert(path.clone());
        } else if !settled && sides.merging && records.iter().any(|r| r.hash != chosen.hash) {
            // Both sides wrote this file and Git combined them.
            regenerate.insert(path.clone());
        }
        let mut receipt = chosen.clone();
        receipt.owned = records.iter().any(|r| r.owned);
        if records.iter().any(|r| r.created == Some(true)) {
            receipt.created = Some(true);
        }
        receipt.bundle = None;
        files.insert(path.clone(), receipt);
    }

    // A bundle may only be reused as a whole, so restore its identity only when every file that a
    // side recorded for it is on disk as recorded.
    for s in &sides.all {
        let mut bundles: BTreeMap<&str, Vec<(&String, &Receipt)>> = BTreeMap::new();
        for (path, r) in &s.lock.files {
            if let Some(id) = r.bundle.as_deref() {
                bundles.entry(id).or_default().push((path, r));
            }
        }
        for (id, members) in bundles {
            let mut intact = true;
            for (path, r) in &members {
                let free = files[*path].bundle.as_deref().is_none_or(|other| other == id);
                let as_recorded = files[*path].is_kept() || unchanged(root, path, r)? == Some(true);
                intact &= free && as_recorded;
            }
            if intact {
                for (path, _) in members {
                    files.get_mut(path).expect("path was merged above").bundle = Some(id.to_string());
                }
            }
        }
    }
    Ok(files)
}

pub fn recover_shared_lock(root: &Path, catalog: &Catalog) -> Result<RecoveredLock, ShellError> {
    let mut inputs = BTreeMap::new();
    for path in [SHARED_PATH, SHARED_LOCK] {
        inputs.insert(path.to_string(), snapshot(root, path)?);
    }
    let (manifest, merged) = read_manifest(root, &inputs[SHARED_PATH])?;
    let sides = find_sides(root);
    if sides.all.is_empty() {
        return Err(ShellError::runtime_with_help(
            format!("No commit in this branch's recent history has a valid {SHARED_LOCK}"),
            format!("Restore {SHARED_LOCK} from a backup or another branch that has it"),
        ));
    }
    let recipe = merged_recipe(catalog, &manifest, &sides.all)?;
    let mut regenerate = BTreeSet::new();
    let files = merged_files(root, &sides, &mut regenerate)?;
    let value = serde_json::to_value(&recipe).map_err(|e| ShellError::runtime(e.to_string()))?;
    let labels: Vec<&str> = sides
        .all
        .iter()
        .map(|s| match s.label.as_str() {
            ":2" => "the current branch",
            ":3" => "the incoming changes",
            other => other,
        })
        .collect();
    let summary = format!(
        "{}Lock rebuilt from {}. Review the result, then stage and commit it.",
        if merged {
            format!("Combined both branches' declarations in {SHARED_PATH}. ")
        } else {
            String::new()
        },
        labels.join(" and ")
    );
    Ok(RecoveredLock {
        lock: seal_lock(stable_key(&manifest)?, Some(value), files)?,
        manifest,
        inputs,
        regenerate,
        summary,
    })
}
