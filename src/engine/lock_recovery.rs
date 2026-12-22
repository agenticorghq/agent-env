//! Rebuild `.agents/env.lock.json` from Git after a branch merge or accidental damage.
//!
//! The lock is sealed, so Git cannot merge it. Each side of the merge has a valid lock though, and
//! together with their common ancestor they say which files AgentEnv wrote, which content was
//! pinned, and which branch changed it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::engine::conflicts::{Decision, OnDisk, Resolution, on_disk, unchanged};
use crate::engine::mcp::{MCP_RECEIPT_KIND, merge_mcp_receipts, settle_mcp_conflict};
use crate::engine::model::{
    Catalog, DeclaredSkill, GitSource, Manifest, NativePlugin, Recipe, RecipeScope, Skill, SkillLayout,
    expand, skill_layout_for, stable_key, validate_manifest, validate_manifest_value,
};
use crate::engine::shared_catalog::SHARED_CATALOG_PATH;
use crate::engine::project::{SHARED_LOCK, SHARED_PATH, resolve_recipe};
use crate::engine::render::{
    BEGIN_MARKER, END_MARKER, Lock, Receipt, block_range, empty_lock, receipt_hash,
    seal_lock, validate_lock_value,
};
use crate::engine::sources::repo_git;
use crate::shell::error::ShellError;
use crate::shell::exec::resolve_executable;
use crate::shell::platform::EXACT_CHECKOUT;
use crate::shell::fs_tx::{
    Snapshot, SnapshotEntry, file_snap, link_snap, snap_text, snapshot,
};

const HISTORY_LIMIT: usize = 50;
const REBUILD: &str = "`agent-env apply --rebuild-lock`";

/// The files of a revision, or those staged under `:<stage>`, with their mode and object.
#[derive(Default)]
struct Tree {
    revision: String,
    entries: BTreeMap<String, (String, String)>,
}

/// What AgentEnv recorded on one branch.
struct Side {
    /// Empty for the working tree.
    tree: Tree,
    /// How to call this side in messages.
    name: String,
    /// `None` when the lock was written for a declaration that can no longer be found.
    manifest: Option<Manifest>,
    lock: Lock,
    recipe: Option<Recipe>,
}

struct Merge {
    base: Option<Side>,
    base_tree: Tree,
    ours: Side,
    theirs: Option<Side>,
    /// The result of an earlier rebuild that is not committed yet.
    applied: Option<Side>,
}

pub struct RecoveredLock {
    pub manifest: Manifest,
    pub lock: Lock,
    /// The files this was computed from, to be re-checked before anything is written.
    pub inputs: BTreeMap<String, Snapshot>,
    /// Generated files that the merge combined or left conflicts in. For an instruction file whose
    /// block the merge duplicated, the value is its text with one block left.
    pub regenerate: BTreeMap<String, Option<String>>,
    /// Files that neither branch has: Git moved them along with a renamed folder.
    pub arrived: BTreeSet<String>,
    /// What each branch had installed.
    pub recipes: Vec<Recipe>,
    pub summary: String,
    /// Whether only one side of a possible merge was found, so that records may be missing.
    pub one_sided: bool,
}

fn is_marker(line: &str) -> bool {
    ["<<<<<<< ", ">>>>>>> "].iter().any(|m| line.starts_with(m))
}

pub fn has_conflict_markers(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("<<<<<<< ")) && text.lines().any(|l| l.starts_with(">>>>>>> "))
}

// --- Reading from Git ---

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    repo_git(args, root)
        .ok()
        .map(|out| String::from_utf8_lossy(&out).into_owned())
}

fn git_json(root: &Path, revision: &str, path: &str) -> Option<Value> {
    serde_json::from_str(&git_text(root, &["show", &format!("{revision}:{path}")])?).ok()
}

fn exists(root: &Path, object: &str) -> bool {
    git_text(root, &["rev-parse", "--verify", "--quiet", object]).is_some()
}

fn read_tree(root: &Path, revision: &str) -> Tree {
    let stage = revision.strip_prefix(':');
    let listing = match stage {
        Some(_) => git_text(root, &["ls-files", "--stage", "-z"]),
        None => git_text(root, &["ls-tree", "-r", "-z", "--full-tree", revision]),
    };
    // `<mode> <object> <stage>` or `<mode> <type> <object>`, then a tab and the path.
    let entries = listing
        .unwrap_or_default()
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let parts: Vec<&str> = meta.split(' ').collect();
            let [mode, second, third] = parts[..] else { return None };
            let object = match stage {
                Some(n) if n != third => return None,
                Some(_) => second,
                None => third,
            };
            Some((path.to_string(), (mode.to_string(), object.to_string())))
        })
        .collect();
    Tree {
        revision: revision.to_string(),
        entries,
    }
}

/// A file as committed or staged.
fn committed(root: &Path, tree: &Tree, path: &str) -> Result<Snapshot, ShellError> {
    let Some((mode, object)) = tree.entries.get(path) else {
        let folder = format!("{path}/");
        let is_folder = tree.entries.keys().any(|p| p.starts_with(&folder));
        // A folder is certainly not something AgentEnv wrote as this file.
        return Ok(if is_folder { file_snap(b"", 0o644) } else { None });
    };
    if mode == "160000" {
        return Ok(file_snap(b"", 0o644));
    }
    let bytes = repo_git(&["cat-file", "blob", object], root)?;
    Ok(match mode.as_str() {
        "120000" => link_snap(String::from_utf8_lossy(&bytes)),
        "100755" => file_snap(&bytes, 0o755),
        _ => file_snap(&bytes, 0o644),
    })
}

fn parse_manifest(value: Option<Value>) -> Option<Manifest> {
    validate_manifest_value(&value?, false).ok()
}

/// The declaration that a lock was written for. A merge can leave it only in history.
fn manifest_for(root: &Path, revision: &str, lock: &Lock) -> Option<Manifest> {
    let matching = |rev: &str| {
        parse_manifest(git_json(root, rev, SHARED_PATH))
            .filter(|m| stable_key(m).is_ok_and(|k| k == lock.manifest))
    };
    if let Some(found) = matching(revision) {
        return Some(found);
    }
    if !revision.starts_with(':') {
        return None;
    }
    if let Some(found) = matching(":0") {
        return Some(found);
    }
    let limit = HISTORY_LIMIT.to_string();
    git_text(root, &["log", "--all", "-n", &limit, "--format=%H", "--", SHARED_PATH])?
        .lines()
        .find_map(matching)
}

/// Read one side; `None` when its lock is damaged. A side without any AgentEnv files is an empty one.
fn side_at(root: &Path, revision: &str) -> Option<Side> {
    let side = |manifest, lock: Lock| Side {
        tree: read_tree(root, revision),
        name: match revision {
            ":2" => "the current branch".to_string(),
            ":3" => "the incoming changes".to_string(),
            other => other.to_string(),
        },
        manifest,
        recipe: lock.recipe.clone().and_then(|r| serde_json::from_value(r).ok()),
        lock,
    };
    if !exists(root, &format!("{revision}:{SHARED_LOCK}")) {
        return Some(side(Some(Manifest::empty()), empty_lock()));
    }
    let lock = validate_lock_value(&git_json(root, revision, SHARED_LOCK)?, false).ok()?;
    Some(side(manifest_for(root, revision, &lock), lock))
}

/// What was last applied here, committed or not.
fn working_side(root: &Path) -> Option<Side> {
    let read = |path: &str| -> Option<Value> {
        serde_json::from_str(&snap_text(&snapshot(root, path).ok()?).ok()?).ok()
    };
    let manifest = parse_manifest(read(SHARED_PATH))?;
    let lock = validate_lock_value(&read(SHARED_LOCK)?, false).ok()?;
    (lock.manifest == stable_key(&manifest).ok()?).then(|| Side {
        tree: Tree::default(),
        name: "the working tree".to_string(),
        recipe: lock.recipe.clone().and_then(|r| serde_json::from_value(r).ok()),
        manifest: Some(manifest),
        lock,
    })
}

fn rebasing(root: &Path) -> bool {
    ["rebase-merge", "rebase-apply"].iter().any(|dir| {
        git_text(root, &["rev-parse", "--git-path", dir])
            .is_some_and(|path| root.join(path.trim()).is_dir())
    })
}

fn merge_base(root: &Path, a: &str, b: &str) -> Option<String> {
    git_text(root, &["merge-base", a, b]).map(|s| s.trim().to_string())
}

fn find_merge(root: &Path) -> Result<Merge, ShellError> {
    let damaged = |message: String, help: String| ShellError::runtime_with_help(message, help);
    let three_way = |base: Option<String>, ours: &str, theirs: &str| -> Result<Merge, ShellError> {
        let current = side_at(root, ours).ok_or_else(|| {
            damaged(
                format!("The lock was already damaged on the current branch before this merge ({ours})"),
                format!("Abort the merge, run {REBUILD}, commit the result, then merge again"),
            )
        })?;
        let incoming = side_at(root, theirs).ok_or_else(|| {
            damaged(
                format!("The lock on the incoming side of this merge is damaged ({theirs})"),
                format!("Abort the merge, check out that branch, run {REBUILD} there and commit it, then merge again"),
            )
        })?;
        Ok(Merge {
            base_tree: base.as_ref().map(|b| read_tree(root, b)).unwrap_or_default(),
            // Without a usable ancestor, every difference counts as a change on both sides.
            base: base.and_then(|b| side_at(root, &b)),
            ours: current,
            theirs: Some(incoming),
            applied: working_side(root),
        })
    };
    if exists(root, "MERGE_HEAD") {
        return three_way(merge_base(root, "HEAD", "MERGE_HEAD"), "HEAD", "MERGE_HEAD");
    }
    if exists(root, "CHERRY_PICK_HEAD") {
        return three_way(Some("CHERRY_PICK_HEAD^".into()), "HEAD", "CHERRY_PICK_HEAD");
    }
    if exists(root, "REVERT_HEAD") {
        return three_way(Some("REVERT_HEAD".into()), "HEAD", "REVERT_HEAD^");
    }
    if rebasing(root) && exists(root, "REBASE_HEAD") {
        return three_way(Some("REBASE_HEAD^".into()), "HEAD", "REBASE_HEAD");
    }
    // `git merge --squash` and `git stash pop` leave the sides only in the index.
    if exists(root, &format!(":2:{SHARED_LOCK}")) || exists(root, &format!(":3:{SHARED_LOCK}")) {
        return three_way(Some(":1".into()), ":2", ":3");
    }
    let single = |ours: Side| Merge {
        base: None,
        base_tree: Tree::default(),
        ours,
        theirs: None,
        applied: None,
    };
    if let Some(applied) = working_side(root) {
        return Ok(single(applied));
    }
    // The damage is already committed: go back to the last good lock, or to the merge that broke it.
    let lock_at = |commit: &str| {
        git_text(root, &["rev-parse", "--verify", "--quiet", &format!("{commit}:{SHARED_LOCK}")])
    };
    let mut commit = "HEAD".to_string();
    for _ in 0..HISTORY_LIMIT {
        let Some(id) = git_text(root, &["rev-parse", "--verify", "--quiet", &commit]) else {
            break;
        };
        commit = id.trim().to_string();
        if lock_at(&commit).is_some()
            && let Some(side) = side_at(root, &commit)
                && side.manifest.is_some() {
                    let name = commit[..commit.len().min(10)].to_string();
                    return Ok(single(Side { name, ..side }));
                }
        let (first, second) = (format!("{commit}^1"), format!("{commit}^2"));
        if !exists(root, &second) {
            commit = first;
            continue;
        }
        // A merge that took a parent's lock did not break it, and neither did one whose parent was
        // damaged before; follow that parent.
        let inherited = [&first, &second]
            .into_iter()
            .find(|p| lock_at(p).is_some() && lock_at(p) == lock_at(&commit))
            .or_else(|| [&first, &second].into_iter().find(|p| side_at(root, p).is_none()));
        if let Some(parent) = inherited {
            commit = parent.clone();
            continue;
        }
        let short = |p: &str| git_text(root, &["rev-parse", "--short=10", p]).unwrap_or_default();
        let mut merge = three_way(merge_base(root, &first, &second), &first, &second)?;
        merge.ours.name = short(&first).trim().to_string();
        if let Some(theirs) = &mut merge.theirs {
            theirs.name = short(&second).trim().to_string();
        }
        return Ok(merge);
    }
    Err(ShellError::runtime_with_help(
        format!("No commit in this branch's recent history has a valid {SHARED_LOCK}"),
        format!("Restore {SHARED_LOCK} from a backup or another branch that has it"),
    ))
}

// --- Merging declarations and pinned content ---

/// Three-way merge of keyed entries, keeping our order and appending what they added. `diverged`
/// decides about an entry that both sides changed.
fn merge_entries<T: Clone + PartialEq>(
    base: &[T],
    ours: &[T],
    theirs: &[T],
    key: impl Fn(&T) -> String,
    mut diverged: impl FnMut(&str, Option<T>, Option<T>) -> Result<Option<T>, ShellError>,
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
        merged.extend(if o == t || t == b {
            o
        } else if o == b {
            t
        } else {
            diverged(&k, o, t)?
        });
    }
    Ok(merged)
}

fn undecided<T>(k: &str, _: Option<T>, _: Option<T>) -> Result<Option<T>, ShellError> {
    Err(ShellError::runtime_with_help(
        format!("Both branches changed {k} in {SHARED_PATH}"),
        format!("Edit {SHARED_PATH} to the version you want, then run {REBUILD} again"),
    ))
}

fn merge_manifests(base: &Manifest, ours: &Manifest, theirs: &Manifest) -> Result<Manifest, ShellError> {
    let mut merged = Manifest::empty();
    let paths: BTreeSet<&String> = ours.components.keys().chain(theirs.components.keys()).collect();
    for path in paths {
        let list = |m: &Manifest| m.components.get(path).cloned().unwrap_or_default();
        let profiles = merge_entries(&list(base), &list(ours), &list(theirs), |p| p.clone(), undecided)?;
        if !profiles.is_empty() {
            merged.components.insert(path.clone(), profiles);
        }
    }
    merged.skills = merge_entries(&base.skills, &ours.skills, &theirs.skills, |s| {
        format!("skill {} at {}", s.name, s.path)
    }, undecided)?;
    merged.catalog = merge_entries(
        base.catalog.as_slice(),
        ours.catalog.as_slice(),
        theirs.catalog.as_slice(),
        |_| "the shared catalog".to_string(),
        undecided,
    )?
    .into_iter()
    .next();
    merged.mcp = merge_entries(&base.mcp, &ours.mcp, &theirs.mcp, |s| {
        format!("MCP server {}", s.name)
    }, undecided)?;
    merged.mcp.sort_by(|a, b| a.name.cmp(&b.name));
    merged.plugins = merge_entries(&base.plugins, &ours.plugins, &theirs.plugins, |p| {
        format!("plugin {} for {}", p.id, p.agent)
    }, undecided)?;
    let harnesses = |m: &Manifest| vec![m.harnesses.clone()];
    merged.harnesses = merge_entries(&harnesses(base), &harnesses(ours), &harnesses(theirs), |_| {
        "harnesses".to_string()
    }, undecided)?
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
    let stage = |n: &str| parse_manifest(git_json(root, n, SHARED_PATH));
    if has_conflict_markers(&text)
        && let (Some(ours), Some(theirs)) = (stage(":2"), stage(":3")) {
            let base = stage(":1").unwrap_or_else(Manifest::empty);
            return Ok((merge_manifests(&base, &ours, &theirs)?, true));
        }
    Err(ShellError::runtime_with_help(
        format!("{SHARED_PATH} is not valid JSON"),
        format!("Resolve its conflict markers or syntax error by hand, then run {REBUILD} again"),
    ))
}

/// Everything a declaration says about one folder.
fn declared_at(m: &Manifest, path: &str) -> (Vec<String>, Vec<DeclaredSkill>) {
    (
        m.components.get(path).cloned().unwrap_or_default(),
        m.skills.iter().filter(|s| s.path == path).cloned().collect(),
    )
}

fn scope_at<'a>(side: Option<&'a Side>, path: &str) -> Option<&'a RecipeScope> {
    side?.recipe.as_ref()?.scopes.iter().find(|s| s.path == path)
}

/// Whether locked content is what a declaration asks for. One by name accepts any version.
fn has_source(skill: &Skill, declared: &DeclaredSkill) -> bool {
    match (&declared.git, &skill.git) {
        (None, _) => true,
        (Some(wanted), Some(found)) => wanted.same_content(found),
        (Some(_), None) => false,
    }
}

/// Combine what both sides had pinned for a folder.
fn merge_scope(
    catalog: &Catalog,
    manifest: &Manifest,
    merge: &Merge,
    path: &str,
    notes: &mut BTreeSet<String>,
) -> Result<Option<RecipeScope>, ShellError> {
    let (base, ours, theirs) = (
        scope_at(merge.base.as_ref(), path),
        scope_at(Some(&merge.ours), path),
        scope_at(merge.theirs.as_ref(), path),
    );
    let Some(mut scope) = ours.or(theirs).cloned() else {
        return Ok(None);
    };
    fn list<T: Clone>(scope: Option<&RecipeScope>, get: impl Fn(&RecipeScope) -> &Vec<T>) -> Vec<T> {
        scope.map(|s| get(s).clone()).unwrap_or_default()
    }
    let (profiles, declared) = declared_at(manifest, path);
    let base_skills = list(base, |s| &s.skills);
    let mut pick = |what: &str, name: &str| {
        notes.insert(format!("{what} {name}"));
    };

    scope.profiles = merge_entries(
        &list(base, |s| &s.profiles),
        &list(ours, |s| &s.profiles),
        &list(theirs, |s| &s.profiles),
        |p| p.clone(),
        |_, o, _| Ok(o),
    )?;
    scope.skills = merge_entries(
        &base_skills,
        &list(ours, |s| &s.skills),
        &list(theirs, |s| &s.skills),
        |s| s.name.clone(),
        |name, o, t| {
            let (Some(o), Some(t)) = (o, t) else { return Ok(None) };
            if let Some(d) = declared.iter().find(|d| d.name == name) {
                let same = o.git == t.git && o.files == t.files;
                if d.git.is_some() || same {
                    return Ok([o, t].into_iter().find(|s| has_source(s, d)));
                }
            }
            // One branch may have updated the skill while the other changed how it is loaded.
            let same_content = |a: &Skill, b: &Skill| a.git == b.git && a.files == b.files;
            if let Some(b) = base_skills.iter().find(|b| b.name == name) {
                let updated = if same_content(&t, b) || same_content(&o, &t) {
                    Some(&o)
                } else {
                    same_content(&o, b).then_some(&t)
                };
                if let Some(updated) = updated {
                    let policy = if o.policy == b.policy { &t.policy } else { &o.policy };
                    return Ok(Some(Skill { policy: policy.clone(), ..updated.clone() }));
                }
            }
            pick("skill", name);
            Ok(Some(o))
        },
    )?;
    for skill in &mut scope.skills {
        // A declared skill takes its loading policy from there, whichever branch's entry was used.
        if let Some(d) = declared.iter().find(|d| d.name == skill.name && has_source(skill, d)) {
            skill.policy = d.policy.clone();
        }
    }
    // Locks from older versions do not have this. Then it is worked out again when needed.
    let provided = |s: Option<&RecipeScope>| -> Option<Vec<(String, String)>> {
        match s {
            Some(s) if !s.profiles.is_empty() => Some(s.profile_skills.clone()?.into_iter().collect()),
            _ => Some(Vec::new()),
        }
    };
    scope.profile_skills = match (provided(base), provided(ours), provided(theirs)) {
        (Some(b), Some(o), Some(t)) if !scope.profiles.is_empty() => {
            let merged = merge_entries(&b, &o, &t, |(name, _)| name.clone(), |_, o, _| Ok(o))?;
            Some(merged.into_iter().collect())
        }
        _ => None,
    };
    scope.agents = merge_entries(
        &list(base, |s| &s.agents),
        &list(ours, |s| &s.agents),
        &list(theirs, |s| &s.agents),
        |a| a.name.clone(),
        |name, o, t| {
            if o.is_none() || t.is_none() {
                return Ok(None);
            }
            pick("persona", name);
            Ok(o)
        },
    )?;

    let is_declared = |name: &str| declared.iter().any(|d| d.name == name);
    let in_catalog = |list: Vec<String>, except: &[String]| -> Vec<String> {
        list.into_iter()
            .filter(|p| !except.contains(p) && catalog.profiles.contains_key(p))
            .collect()
    };
    let dropped = |side: Option<&RecipeScope>| {
        in_catalog(list(base, |s| &s.profiles), &list(side, |s| &s.profiles))
    };
    let (ours_dropped, theirs_dropped) = (dropped(ours), dropped(theirs));
    let any_dropped = !(ours_dropped.is_empty() && theirs_dropped.is_empty());
    // One branch may have lost something, with a profile or an update, that a profile from the
    // other still needs. Keep the version which that branch had.
    for side in [ours, theirs].into_iter().flatten() {
        let before = if any_dropped { Vec::new() } else { list(base, |s| &s.profiles) };
        let mut needing = in_catalog(side.profiles.clone(), &before);
        needing.retain(|p| profiles.contains(p));
        let brought = expand(catalog, &needing)?;
        for skill in side.skills.iter().filter(|s| brought.skills.contains(&s.name)) {
            if !scope.skills.iter().any(|s| s.name == skill.name) {
                let mut skill = skill.clone();
                // It may have been loaded as a declaration said that is gone now.
                if !is_declared(&skill.name) && let Some(spec) = catalog.skills.get(&skill.name) {
                    skill.policy = spec.policy.clone();
                }
                scope.skills.push(skill);
            }
            if let (Some(merged), Some(own)) = (&mut scope.profile_skills, &side.profile_skills)
                && let Some(policy) = own.get(&skill.name)
            {
                merged.entry(skill.name.clone()).or_insert_with(|| policy.clone());
            }
        }
        for agent in side.agents.iter().filter(|a| brought.agents.contains(&a.name)) {
            if !scope.agents.iter().any(|a| a.name == agent.name) {
                scope.agents.push(agent.clone());
            }
        }
    }

    // Each branch may have dropped one of two things that provided the same skill.
    if profiles.is_empty() {
        scope.skills.retain(|s| is_declared(&s.name));
    } else if let Some(provided) = &scope.profile_skills {
        scope.skills.retain(|s| provided.contains_key(&s.name) || is_declared(&s.name));
        for skill in scope.skills.iter_mut().filter(|s| !is_declared(&s.name)) {
            skill.policy = provided[&skill.name].clone();
        }
    }

    // Both branches still had a skill or persona whose two profiles they dropped one each.
    if !ours_dropped.is_empty() && !theirs_dropped.is_empty() {
        let (a, b) = (expand(catalog, &ours_dropped)?, expand(catalog, &theirs_dropped)?);
        let needed = expand(catalog, &in_catalog(profiles.clone(), &[]))?;
        let skill_left = |n: &String| {
            a.skills.contains(n) && b.skills.contains(n) && !needed.skills.contains(n)
        };
        let agent_left = |n: &String| {
            a.agents.contains(n) && b.agents.contains(n) && !needed.agents.contains(n)
        };
        scope.agents.retain(|a| !agent_left(&a.name));
        if let Some(provided) = &mut scope.profile_skills {
            provided.retain(|name, _| !skill_left(name));
        }
        scope.skills.retain(|s| is_declared(&s.name) || !skill_left(&s.name));
    }
    let complete = declared
        .iter()
        .all(|d| scope.skills.iter().any(|s| s.name == d.name && s.policy == d.policy && has_source(s, d)))
        && scope
            .agents
            .iter()
            .flat_map(|a| &a.skills)
            .all(|dep| scope.skills.iter().any(|s| s.name == *dep));
    Ok(complete.then_some(scope))
}

/// Reuse the content that the branches had pinned. Only a folder whose declarations are not the
/// combination of both sides is resolved from the active catalog, as when a profile is installed.
fn merged_recipe(
    catalog: &Catalog,
    manifest: &Manifest,
    merge: &Merge,
    notes: &mut BTreeSet<String>,
) -> Result<Recipe, ShellError> {
    let sides: Vec<&Side> = std::iter::once(&merge.ours).chain(&merge.theirs).collect();
    if let ([only], None) = (sides.as_slice(), &merge.theirs)
        && only.manifest.as_ref() == Some(manifest)
        && let Some(recipe) = &only.recipe {
            return Ok(recipe.clone());
        }
    let empty = Manifest::empty();
    let base_manifest = match &merge.base {
        Some(b) => b.manifest.as_ref(),
        None => Some(&empty),
    };
    let agreed = match (base_manifest, &merge.ours.manifest, &merge.theirs) {
        (Some(b), Some(o), Some(Side { manifest: Some(t), .. })) => Some((b, o, t)),
        _ => None,
    };
    let paths: BTreeSet<&String> = manifest
        .components
        .keys()
        .chain(manifest.skills.iter().map(|s| &s.path))
        .collect();
    let mut known = Manifest::empty();
    let mut scopes = Vec::new();
    let mut unresolved = false;
    for path in paths {
        let wanted = declared_at(manifest, path);
        let combined = agreed.and_then(|(b, o, t)| {
            let (b, o, t) = (declared_at(b, path), declared_at(o, path), declared_at(t, path));
            let profiles = merge_entries(&b.0, &o.0, &t.0, |p| p.clone(), undecided).ok()?;
            // Where both sides moved a skill, the declaration already says which one was chosen.
            let chosen = |_: &str, o: Option<DeclaredSkill>, t: Option<DeclaredSkill>| {
                Ok([o, t].into_iter().flatten().find(|s| wanted.1.contains(s)))
            };
            let skills = merge_entries(&b.1, &o.1, &t.1, |s| s.name.clone(), chosen).ok()?;
            Some((profiles, skills))
        });
        let same_set = |(profiles, skills): &(Vec<String>, Vec<DeclaredSkill>)| {
            profiles.iter().collect::<BTreeSet<_>>() == wanted.0.iter().collect::<BTreeSet<_>>()
                && skills.len() == wanted.1.len()
                && skills.iter().all(|s| wanted.1.contains(s))
        };
        let mut scope = None;
        if combined.as_ref().is_some_and(same_set) {
            scope = merge_scope(catalog, manifest, merge, path, notes)?;
        }
        if scope.is_none() {
            scope = sides
                .iter()
                .find(|s| s.manifest.as_ref().is_some_and(|m| declared_at(m, path) == wanted))
                .and_then(|s| scope_at(Some(s), path))
                .cloned();
        }
        let Some(scope) = scope else {
            unresolved = true;
            continue;
        };
        scopes.push(scope);
        if !wanted.0.is_empty() {
            known.components.insert(path.clone(), wanted.0);
        }
        known.skills.extend(wanted.1);
    }

    let recipe_of = |side: Option<&Side>| side.and_then(|s| s.recipe.clone());
    let (base, ours, theirs) = (
        recipe_of(merge.base.as_ref()),
        recipe_of(Some(&merge.ours)),
        recipe_of(merge.theirs.as_ref()),
    );
    let plugins = |r: &Option<Recipe>| r.as_ref().map(|r| r.plugins.clone()).unwrap_or_default();
    let plugin_key = |p: &NativePlugin| format!("{}:{}", p.agent, p.id);
    let mut merged_plugins = merge_entries(
        &plugins(&base),
        &plugins(&ours),
        &plugins(&theirs),
        plugin_key,
        |name, o, t| {
            let declared = manifest.plugins.iter().find(|p| plugin_key(p) == name);
            if declared.is_none() && o.is_some() && t.is_some() {
                notes.insert(format!("plugin {name}"));
            }
            Ok(declared.cloned().or(o))
        },
    )?;
    merged_plugins.sort_by_key(plugin_key);
    let text = |get: fn(&Recipe) -> &String| {
        let value = |r: &Option<Recipe>| r.as_ref().map(get).filter(|s| !s.is_empty()).cloned();
        let (b, o, t) = (value(&base), value(&ours), value(&theirs));
        if o.is_none() || (o == b && t.is_some()) { t } else { o }.unwrap_or_default()
    };
    // Without a component there is no layout to speak of.
    let layout = |r: &Option<Recipe>| {
        r.as_ref().filter(|r| skill_layout_for(&r.scopes).is_some()).map(|r| r.skill_layout)
    };
    let has_component = manifest
        .components
        .keys()
        .chain(manifest.skills.iter().map(|s| &s.path))
        .any(|path| path != ".");
    let skill_layout = match (has_component, layout(&base), layout(&ours), layout(&theirs)) {
        (false, ..) => None,
        (_, _, None, None) => Some(SkillLayout::Root),
        (_, _, Some(only), None) | (_, _, None, Some(only)) => only,
        (_, b, Some(o), Some(t)) => if b == Some(o) { t } else { o },
    };
    let recipe = Recipe {
        version: text(|r| &r.version),
        architecture: text(|r| &r.architecture),
        harnesses: manifest.harnesses.clone(),
        skill_layout,
        scopes,
        plugins: merged_plugins,
    };
    let settled = !unresolved
        && sides
            .iter()
            .filter_map(|s| s.recipe.as_ref())
            .all(|r| r.harnesses == manifest.harnesses)
        && manifest.plugins.iter().all(|p| recipe.plugins.contains(p));
    if settled {
        return Ok(recipe);
    }

    // `resolve_recipe` returns a recipe untouched when the declarations match, but this one still
    // needs its plugins and harnesses settled. Only a difference in harnesses is never carried over.
    known.plugins = manifest.plugins.clone();
    known.harnesses = match manifest.harnesses {
        None => Some(vec!["claude".to_string()]),
        Some(_) => None,
    };
    let value = serde_json::to_value(&recipe).map_err(|e| ShellError::runtime(e.to_string()))?;
    let lock = seal_lock(stable_key(&known)?, Some(value), BTreeMap::new())?;
    let resolved = resolve_recipe(catalog, manifest, &lock, false, false, Some(&known)).map_err(|e| match e {
        // The usual advice is a command that cannot run before the lock is rebuilt.
        ShellError::Runtime { message, .. } if message.starts_with("External skill conflicts") => {
            ShellError::runtime_with_help(
                message,
                format!("The profile provides another version. Remove the skill or the profile from {SHARED_PATH}, then run {REBUILD} again"),
            )
        }
        other => other,
    })?;
    Ok(Recipe { skill_layout, ..resolved })
}

// --- Merging the file inventory ---

/// How a side's committed file relates to what AgentEnv recorded there.
#[derive(PartialEq)]
enum Origin {
    /// Exactly what AgentEnv wrote, or nothing.
    Generated,
    /// Changed after AgentEnv wrote it.
    Edited,
    /// Present although AgentEnv has no record of it.
    Unmanaged,
}

fn origin(root: &Path, side: &Side, path: &str, is_block: bool) -> Result<Origin, ShellError> {
    let content = committed(root, &side.tree, path)?;
    if content.is_none() {
        return Ok(Origin::Generated);
    }
    if !side.tree.entries.contains_key(path) {
        // A folder in place of the file is AgentEnv's when everything in it is.
        let folder = format!("{path}/");
        for inner in side.tree.entries.keys().filter(|p| p.starts_with(&folder)) {
            let recorded = side.lock.files.get(inner).is_some_and(|r| r.owned && !r.is_kept());
            if !recorded || origin(root, side, inner, false)? != Origin::Generated {
                return Ok(Origin::Unmanaged);
            }
        }
        return Ok(Origin::Generated);
    }
    match side.lock.files.get(path) {
        Some(r) => Ok(match receipt_hash(&content, r) {
            Ok(Some(hash)) if hash == r.hash => Origin::Generated,
            Ok(None) => Origin::Generated,
            _ => Origin::Edited,
        }),
        None if is_block => {
            // Text around the block is the user's, and is merged by Git as usual.
            let has_block = snap_text(&content).is_ok_and(|t| t.contains(BEGIN_MARKER));
            let is_file = matches!(content, Some(SnapshotEntry::File { .. }));
            Ok(if has_block || !is_file { Origin::Unmanaged } else { Origin::Generated })
        }
        None => Ok(Origin::Unmanaged),
    }
}

/// Reduce conflicts whose two sides differ only in their AgentEnv blocks to one block, since the
/// block is written again anyway. Git's `diff3` style repeats the whole block on each side.
fn collapse_blocks(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let end = lines[i..].iter().position(|l| l.starts_with(">>>>>>> ")).map(|n| i + n);
        let Some(end) = end.filter(|_| lines[i].starts_with("<<<<<<< ")) else {
            out.push_str(lines[i]);
            i += 1;
            continue;
        };
        let hunk = &lines[i + 1..end];
        let middle = hunk.iter().position(|l| l.trim_end() == "=======");
        let collapsed = middle.and_then(|m| {
            let base = hunk[..m].iter().position(|l| l.starts_with("||||||| ")).unwrap_or(m);
            let (ours, theirs) = (hunk[..base].concat(), hunk[m + 1..].concat());
            let rest = |part: &str| {
                let block = block_range(part).ok()??;
                Some(format!("{}{}", &part[..block.start], &part[block.stop..]).trim().to_string())
            };
            (rest(&ours)? == rest(&theirs)?).then_some(ours)
        });
        match collapsed {
            Some(part) => out.push_str(&part),
            None => out.push_str(&lines[i..=end].concat()),
        }
        i = end + 1;
    }
    out
}

fn is_unmerged(root: &Path, path: &str) -> bool {
    git_text(root, &["ls-files", "--unmerged", "--", path]).is_some_and(|l| !l.trim().is_empty())
}

/// A merged text with every conflict settled for one side and then the other. This ignores how the
/// conflicts are labelled, split up or styled. `None` when the markers do not form whole conflicts.
fn both_readings(text: &str) -> Option<[String; 2]> {
    let mut readings = [String::new(), String::new()];
    // The sides that the current line belongs to; the common ancestor belongs to neither.
    let mut within = [true, true];
    for line in text.split_inclusive('\n') {
        within = match within {
            [true, true] if line.starts_with("<<<<<<< ") => [true, false],
            [true, false] if line.starts_with("||||||| ") => [false, false],
            [_, false] if line.trim_end() == "=======" => [false, true],
            [false, true] if line.starts_with(">>>>>>> ") => [true, true],
            _ => {
                for (reading, _) in readings.iter_mut().zip(within).filter(|(_, belongs)| *belongs) {
                    reading.push_str(line);
                }
                continue;
            }
        };
    }
    (within == [true, true]).then_some(readings)
}

/// What Git makes of three versions, with the line matching of plain `git merge-file` and with the
/// one that `git merge` uses. Old versions of Git only have the first.
fn merges_by_git(base: &str, ours: &str, theirs: &str) -> Result<Vec<String>, ShellError> {
    let temp = tempfile::Builder::new().prefix("agent-env-merge-").tempdir()?;
    for (name, text) in [("ours", ours), ("base", base), ("theirs", theirs)] {
        fs::write(temp.path().join(name), text)?;
    }
    let git = resolve_executable("git", std::env::var("PATH").ok().as_deref())
        .ok_or_else(|| ShellError::runtime("git not found on PATH"))?;
    let mut results = Vec::new();
    for algorithm in [None, Some("--diff-algorithm=histogram")] {
        let out = Command::new(&git)
            .args(["merge-file", "-p"])
            .args(algorithm)
            .args(["ours", "base", "theirs"])
            .current_dir(temp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CEILING_DIRECTORIES", temp.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .output()?;
        // The exit code is the number of conflicts, up to 127.
        if out.status.code().is_some_and(|code| code <= 127) {
            results.push(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    Ok(results)
}

/// Whether the content on disk is exactly what Git makes of two changed versions, conflicts
/// included. Any difference is an edit. In an instruction file only AgentEnv's block counts.
fn combined_by_git(root: &Path, merge: &Merge, path: &str, is_block: bool) -> Result<bool, ShellError> {
    let Some(theirs) = &merge.theirs else { return Ok(false) };
    let trees = [&merge.base_tree, &merge.ours.tree, &theirs.tree];
    let entries = trees.map(|t| t.entries.get(path));
    if entries[1] == entries[2] || entries[1..].contains(&entries[0]) {
        return Ok(false);
    }
    let OnDisk::Entry(Some(SnapshotEntry::File { mode, .. })) = on_disk(root, path)? else {
        return Ok(false);
    };
    let (mut texts, mut modes) = (Vec::new(), Vec::new());
    for tree in trees {
        match committed(root, tree, path)? {
            entry @ Some(SnapshotEntry::File { .. }) => {
                let Ok(text) = snap_text(&entry) else { return Ok(false) };
                texts.push(text);
                if let Some(SnapshotEntry::File { mode, .. }) = entry {
                    modes.push(mode);
                }
            }
            // Added on both sides.
            None if texts.is_empty() => texts.push(String::new()),
            _ => return Ok(false),
        }
    }
    if !is_block && EXACT_CHECKOUT && !modes.contains(&mode) {
        return Ok(false);
    }
    let relevant = |text: &str| -> Option<[Option<String>; 2]> {
        // Git stores LF, while a checkout on Windows may have CRLF.
        let text = if EXACT_CHECKOUT { text.to_string() } else { text.replace("\r\n", "\n") };
        let mut parts = [None, None];
        for (part, reading) in parts.iter_mut().zip(both_readings(&text)?) {
            *part = if is_block {
                block_range(&reading).ok()?.map(|b| b.raw.to_string())
            } else {
                Some(reading)
            };
        }
        Some(parts)
    };
    let Some(found) = relevant(&snap_text(&snapshot(root, path)?)?) else { return Ok(false) };
    Ok(merges_by_git(&texts[0], &texts[1], &texts[2])?
        .iter()
        .any(|merged| relevant(merged).as_ref() == Some(&found)))
}

/// Whether Git left a conflict in a file. Text that merely shows conflict markers does not count.
fn is_conflicted(root: &Path, sides: &[&Side], path: &str, text: &str) -> Result<bool, ShellError> {
    if !has_conflict_markers(text) {
        return Ok(false);
    }
    if is_unmerged(root, path) {
        return Ok(true);
    }
    for s in sides.iter().filter(|s| !s.tree.revision.is_empty()) {
        let content = committed(root, &s.tree, path)?;
        if content.is_some() && snap_text(&content).is_ok_and(|t| has_conflict_markers(&t)) {
            return Ok(false);
        }
    }
    // The working tree's own record matches: this text was applied or kept as it is.
    Ok(!sides.iter().any(|s| {
        s.tree.revision.is_empty()
            && s.lock.files.get(path).is_some_and(|r| {
                r.is_kept() || unchanged(root, path, r).is_ok_and(|state| state == Some(true))
            })
    }))
}

fn unresolved(path: &str, detail: &str) -> ShellError {
    ShellError::runtime_with_help(
        format!("Unresolved merge conflict in {path}"),
        format!("{detail}, then run {REBUILD} again"),
    )
}

/// The text of a conflicted instruction file with one block in it, when only the block conflicts.
fn settle_instructions(path: &str, text: &str) -> Result<String, ShellError> {
    let collapsed = collapse_blocks(text);
    let by_hand = format!(
        "Resolve the conflict in your own text and leave one AgentEnv block, from `{BEGIN_MARKER}` to `{END_MARKER}`, as one of the branches had it"
    );
    let block = block_range(&collapsed)
        .map_err(|_| unresolved(path, &by_hand))?
        .ok_or_else(|| unresolved(path, "Resolve its conflict markers"))?;
    let outside = [&collapsed[..block.start], &collapsed[block.stop..]];
    if outside.iter().any(|part| part.lines().any(is_marker)) {
        return Err(unresolved(path, &by_hand));
    }
    Ok(collapsed)
}

/// Combine what the sides recorded, preferring for each file the record that matches the disk.
fn merged_files(
    root: &Path,
    merge: &Merge,
    resolution: &Resolution,
    regenerate: &mut BTreeMap<String, Option<String>>,
) -> Result<BTreeMap<String, Receipt>, ShellError> {
    let sides: Vec<&Side> = std::iter::once(&merge.ours).chain(&merge.theirs).collect();
    let sources: Vec<&Side> = merge.applied.iter().chain(sides.iter().copied()).collect();
    // After an earlier rebuild, only its own record says what the user keeps.
    let rebuilt = merge
        .applied
        .as_ref()
        .filter(|a| sides.iter().all(|s| s.lock.integrity != a.lock.integrity));
    let mut files: BTreeMap<String, Receipt> = BTreeMap::new();
    let paths: BTreeSet<&String> = sources.iter().flat_map(|s| s.lock.files.keys()).collect();
    for path in paths {
        let records: Vec<&Receipt> = sources.iter().filter_map(|s| s.lock.files.get(path)).collect();
        let is_block = records[0].kind == "block";
        let is_kept = |r: &Receipt| match rebuilt {
            Some(a) => a.lock.files.get(path).is_some_and(Receipt::is_kept),
            None => r.is_kept(),
        };
        let text = match on_disk(root, path)? {
            OnDisk::Entry(entry @ Some(SnapshotEntry::File { .. })) => snap_text(&entry)?,
            _ => String::new(),
        };
        if records[0].kind == MCP_RECEIPT_KIND {
            let mut text = text;
            if is_conflicted(root, &sources, path, &text)? {
                let settled = both_readings(&text).and_then(|r| settle_mcp_conflict(path, &r, &records));
                text = settled.ok_or_else(|| unresolved(path, "Resolve its conflict markers, keeping your own settings and servers from both branches (each server once)"))?;
                regenerate.insert(path.clone(), Some(text.clone()));
            }
            let mut branches = Vec::new();
            for s in sides.iter().filter(|s| merge.theirs.is_some() && !s.tree.revision.is_empty()) {
                branches.push((committed(root, &s.tree, path)?, s.lock.files.get(path)));
            }
            let elsewhere: Vec<(&str, &Receipt)> = sources
                .iter()
                .flat_map(|s| &s.lock.files)
                .filter(|(_, r)| r.kind == MCP_RECEIPT_KIND)
                .map(|(p, r)| (p.as_str(), r))
                .collect();
            let receipt = merge_mcp_receipts(path, &text, &records, &branches, &elsewhere)?;
            files.insert(path.clone(), receipt);
            continue;
        }
        let conflicted = is_conflicted(root, &sources, path, &text)?;
        let mut chosen = None;
        if !conflicted {
            for r in &records {
                let state = unchanged(root, path, r)?;
                if state != Some(false) || is_kept(r) {
                    chosen = Some(*r);
                    break;
                }
            }
        }
        let mut origins = Vec::new();
        if merge.theirs.is_some() && (chosen.is_none() || records.len() < sources.len()) {
            for s in &sides {
                origins.push(origin(root, s, path, is_block)?);
            }
        }
        if chosen.is_none() {
            // Both sides hold what AgentEnv wrote there, so what Git made of it has no edit in it.
            let generated = !origins.is_empty()
                && origins.iter().all(|o| *o == Origin::Generated)
                && !records.iter().any(|r| is_kept(r))
                && combined_by_git(root, merge, path, is_block)?;
            if conflicted && resolution.keeps_by_name(path) {
                return Err(unresolved(path, "Resolve its conflict markers before keeping it"));
            }
            if conflicted && is_block && generated {
                regenerate.insert(path.clone(), Some(settle_instructions(path, &text)?));
            } else if generated {
                regenerate.insert(path.clone(), None);
            } else if conflicted
                && resolution.decide(path) == Decision::Overwrite
                // As everywhere, a file that was kept has to be named.
                && (resolution.overwrites_by_name(path) || !records.iter().any(|r| is_kept(r)))
            {
                if is_block {
                    regenerate.insert(path.clone(), Some(settle_instructions(path, &text)?));
                }
            } else if conflicted {
                return Err(unresolved(
                    path,
                    "This file may have your own changes in it. Resolve its conflict markers, or add `--overwrite` with this path to take AgentEnv's version",
                ));
            } else if rebuilt.is_some_and(|a| !a.lock.files.contains_key(path)) {
                // The earlier rebuild left this file to the user.
                continue;
            }
        }
        let mut receipt = chosen.unwrap_or(records[0]).clone();
        receipt.kept = is_kept(&receipt).then_some(true);
        let was_there = origins.contains(&Origin::Unmanaged);
        receipt.owned = !was_there && records.iter().any(|r| r.owned);
        if is_block {
            receipt.created = Some(!was_there && records.iter().any(|r| r.created == Some(true)));
        }
        receipt.bundle = None;
        files.insert(path.clone(), receipt);
    }

    // A bundle may only be reused as a whole, so restore its identity only when every file that a
    // side recorded for it is on disk as recorded.
    for s in &sources {
        let mut bundles: BTreeMap<&str, Vec<(&String, &Receipt)>> = BTreeMap::new();
        for (path, r) in &s.lock.files {
            if let Some(id) = r.bundle.as_deref() {
                bundles.entry(id).or_default().push((path, r));
            }
        }
        for (id, members) in bundles {
            let mut intact = true;
            for (path, r) in &members {
                let Some(merged) = files.get(*path) else {
                    intact = false;
                    break;
                };
                let free = merged.bundle.as_deref().is_none_or(|other| other == id);
                let as_recorded = merged.is_kept() || unchanged(root, path, r)? == Some(true);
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

/// The shared catalog that the merged declarations pin, and the copies of it that the branches saved.
pub fn merged_catalog(root: &Path) -> Result<(Option<GitSource>, Vec<Snapshot>), ShellError> {
    let (manifest, _) = read_manifest(root, &snapshot(root, SHARED_PATH)?)?;
    let Some(pin) = manifest.catalog else {
        return Ok((None, Vec::new()));
    };
    let merge = find_merge(root)?;
    let mut copies = Vec::new();
    for side in merge.applied.iter().chain([&merge.ours]).chain(&merge.theirs) {
        let Some(receipt) = side.lock.files.get(SHARED_CATALOG_PATH) else { continue };
        let copy = if side.tree.revision.is_empty() {
            snapshot(root, SHARED_CATALOG_PATH)?
        } else {
            committed(root, &side.tree, SHARED_CATALOG_PATH)?
        };
        if receipt_hash(&copy, receipt)?.as_deref() == Some(receipt.hash.as_str()) {
            copies.push(copy);
        }
    }
    Ok((Some(pin), copies))
}

pub fn recover_shared_lock(
    root: &Path,
    catalog: &Catalog,
    resolution: &Resolution,
) -> Result<RecoveredLock, ShellError> {
    let mut inputs = BTreeMap::new();
    for path in [SHARED_PATH, SHARED_LOCK] {
        inputs.insert(path.to_string(), snapshot(root, path)?);
    }
    let (manifest, merged) = read_manifest(root, &inputs[SHARED_PATH])?;
    let merge = find_merge(root)?;
    let mut regenerate = BTreeMap::new();
    let files = merged_files(root, &merge, resolution, &mut regenerate)?;
    let mut notes = BTreeSet::new();
    let recipe = merged_recipe(catalog, &manifest, &merge, &mut notes)?;
    let value = serde_json::to_value(&recipe).map_err(|e| ShellError::runtime(e.to_string()))?;

    let sources: Vec<String> =
        std::iter::once(&merge.ours).chain(&merge.theirs).map(|s| s.name.clone()).collect();
    let mut summary = String::new();
    if merged {
        summary.push_str(&format!("Combined both branches' declarations in {SHARED_PATH}. "));
    }
    summary.push_str(&format!("Lock rebuilt from {}. ", sources.join(" and ")));
    if !notes.is_empty() {
        let list: Vec<String> = notes.into_iter().collect();
        summary.push_str(&format!(
            "Both branches had updated these differently, so {}'s version was used: {}. ",
            sources[0],
            list.join(", ")
        ));
    }
    summary.push_str("Review the result, then stage and commit it.");
    let sides: Vec<&Side> = std::iter::once(&merge.ours).chain(&merge.theirs).collect();
    let mut arrived = BTreeSet::new();
    if merge.theirs.is_some() {
        let tracked = git_text(root, &["ls-files", "-z"]).unwrap_or_default();
        arrived.extend(
            tracked
                .split('\0')
                .filter(|p| !p.is_empty() && sides.iter().all(|s| !s.tree.entries.contains_key(*p)))
                .map(str::to_string),
        );
    }
    Ok(RecoveredLock {
        arrived,
        recipes: sides.iter().filter_map(|s| s.recipe.clone()).collect(),
        lock: seal_lock(stable_key(&manifest)?, Some(value), files)?,
        manifest,
        inputs,
        regenerate,
        summary,
        one_sided: merge.theirs.is_none(),
    })
}
