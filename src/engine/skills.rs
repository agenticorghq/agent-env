//! Finding, installing, and updating individual skills.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;

use crate::engine::catalog::{preview_overlay_skills, replace_overlay_skills};
use crate::engine::git_source::{
    is_revision, parse_source_request, resolve_ref, split_tree, validate_ref,
};
use crate::engine::model::{
    Catalog, DeclaredSkill, GitSource, Skill, built_in_catalog, stable_key, validate_component,
    validate_id, validate_revision,
};
use crate::engine::project::{
    ApplyFlags, ApplyOutput, ApplyProjectOptions, apply_project_with_hooks, declare_skill,
    profile_skill_policies, read_project, resolve_recipe,
};
use crate::engine::sources::{Blob, DiscoveredSkill, Sources};
use crate::shell::error::ShellError;
use crate::shell::fs_tx::validate_relative;

/// What to install, as typed by the user.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillRequest<'a> {
    /// Catalog skill name, `owner/repo`, Git URL, or a web page of a skill directory.
    pub source: &'a str,
    pub skill: Option<&'a str>,
    pub source_path: Option<&'a str>,
    pub revision: Option<&'a str>,
    pub git_ref: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedSkill {
    Catalog { name: String },
    Git { name: String, git: GitSource },
}

fn is_catalog_name(source: &str) -> bool {
    !source.contains(['/', ':'])
}

pub(crate) struct ResolvedSource {
    pub repo: String,
    pub revision: String,
    pub git_ref: Option<String>,
    pub path: Option<String>,
}

pub(crate) fn resolve_source(
    req: &SkillRequest<'_>,
    sources: &Sources,
) -> Result<ResolvedSource, ShellError> {
    let parsed = parse_source_request(req.source)?;
    let resolver = sources.url_resolver();
    if let Some(tree) = &parsed.tree {
        if req.source_path.is_some() || req.revision.is_some() || req.git_ref.is_some() {
            return Err(ShellError::usage(
                "The URL already selects a branch and folder; use the repository URL with --ref, --revision or --source-path",
            ));
        }
        let (git_ref, revision, path) = split_tree(&parsed.repo, tree, &resolver)?;
        return Ok(ResolvedSource {
            repo: parsed.repo,
            revision,
            git_ref: Some(git_ref),
            path: Some(path),
        });
    }
    if let Some(p) = req.source_path {
        validate_relative(p, true)?;
    }
    let git_ref = req.git_ref.map(validate_ref).transpose()?;
    let revision = match req.revision {
        Some(r) => validate_revision(r)?,
        None => resolve_ref(&parsed.repo, git_ref.as_deref(), &resolver)?,
    };
    Ok(ResolvedSource {
        repo: parsed.repo,
        // An explicit commit with nothing to follow means "stay here".
        git_ref: git_ref.or_else(|| req.revision.map(str::to_string)),
        revision,
        path: req.source_path.map(str::to_string),
    })
}

fn within(path: &str, folder: &str) -> bool {
    folder == "." || path == folder || path.starts_with(&format!("{folder}/"))
}

/// Repositories often carry copies of a skill for several agents. Prefer `skills/`, then ordinary
/// folders, then hidden ones such as `.claude/`, and the shallowest path within each group.
fn preference(path: &str) -> (u8, usize) {
    let group = if within(path, "skills") {
        0
    } else if path != "." && path.split('/').any(|s| s.starts_with('.')) {
        2
    } else {
        1
    };
    (group, path.split('/').count())
}

fn describe(found: &[DiscoveredSkill]) -> String {
    let names: BTreeSet<&str> = found.iter().map(|s| s.name.as_str()).collect();
    let shown: Vec<&str> = names.iter().copied().take(30).collect();
    let more = names.len() - shown.len();
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

fn choose(
    repo: &str,
    found: Vec<DiscoveredSkill>,
    skill: Option<&str>,
    folder: Option<&str>,
) -> Result<DiscoveredSkill, ShellError> {
    let mut candidates: Vec<DiscoveredSkill> = match folder {
        Some(f) => {
            let exact: Vec<_> = found.iter().filter(|s| s.path == f).cloned().collect();
            if exact.is_empty() {
                found.into_iter().filter(|s| within(&s.path, f)).collect()
            } else {
                exact
            }
        }
        None => found,
    };
    let place = match folder {
        Some(f) if f != "." => format!("{repo} ({f})"),
        _ => repo.to_string(),
    };
    if candidates.is_empty() {
        return Err(ShellError::runtime_with_help(
            format!("No skills found in {place}"),
            "A skill is a folder with a SKILL.md whose frontmatter has a lowercase `name`",
        ));
    }
    match skill {
        Some(name) => {
            let available = describe(&candidates);
            candidates.retain(|s| s.name == name);
            if candidates.is_empty() {
                return Err(ShellError::runtime_with_help(
                    format!("No skill named '{name}' in {place}"),
                    format!("Available: {available}"),
                ));
            }
        }
        None => {
            let names: BTreeSet<&str> = candidates.iter().map(|s| s.name.as_str()).collect();
            if names.len() > 1 {
                return Err(ShellError::runtime_with_help(
                    format!("{place} has {} skills; choose one with --skill", names.len()),
                    format!("Available: {}", describe(&candidates)),
                ));
            }
        }
    }
    candidates.sort_by_key(|s| preference(&s.path));
    if candidates.len() > 1 && preference(&candidates[0].path) == preference(&candidates[1].path) {
        let paths: Vec<&str> = candidates.iter().map(|s| s.path.as_str()).collect();
        return Err(ShellError::runtime_with_help(
            format!("Skill '{}' exists in several folders of {place}", candidates[0].name),
            format!("Choose one with --source-path: {}", paths.join(", ")),
        ));
    }
    Ok(candidates.remove(0))
}

/// List the skills a repository offers.
pub fn list_source_skills(
    req: &SkillRequest<'_>,
    sources: &mut Sources,
) -> Result<Vec<DiscoveredSkill>, ShellError> {
    if is_catalog_name(req.source) {
        return Err(ShellError::usage(
            "--list needs a repository; use `agent-env skill list` for the catalog",
        ));
    }
    let src = resolve_source(req, sources)?;
    let mut found = sources.discover(&src.repo, &src.revision)?;
    if let Some(folder) = &src.path {
        found.retain(|s| within(&s.path, folder));
    }
    found.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    Ok(found)
}

pub fn resolve_skill_request(
    req: &SkillRequest<'_>,
    catalog: &Catalog,
    sources: &mut Sources,
) -> Result<ResolvedSkill, ShellError> {
    if is_catalog_name(req.source) {
        if req.skill.is_some()
            || req.source_path.is_some()
            || req.revision.is_some()
            || req.git_ref.is_some()
        {
            return Err(ShellError::usage(
                "--skill, --source-path, --revision and --ref need a repository, not a catalog skill name",
            ));
        }
        let name = validate_id(req.source)?;
        if !catalog.skills.contains_key(&name) && catalog.for_scope(true).skills.contains_key(&name) {
            return Err(ShellError::runtime_with_help(
                format!("Skill {name} is only in your personal catalog"),
                "This repository uses a shared catalog. Add --local to install the skill for yourself, or add it to the shared catalog",
            ));
        }
        if !catalog.skills.contains_key(&name) {
            return Err(ShellError::runtime_with_help(
                format!("Unknown skill: {name}"),
                "Run `agent-env skill list` to see the catalog, or install from a repository with `agent-env skill install owner/repo`",
            ));
        }
        return Ok(ResolvedSkill::Catalog { name });
    }
    let skill = req.skill.map(validate_id).transpose()?;
    let src = resolve_source(req, sources)?;
    let (name, path) = match (skill, src.path) {
        (Some(name), Some(path)) if req.source_path.is_some() => (name, path),
        (skill, folder) => {
            let found = sources.discover(&src.repo, &src.revision)?;
            let picked = choose(&src.repo, found, skill.as_deref(), folder.as_deref())?;
            (picked.name, picked.path)
        }
    };
    Ok(ResolvedSkill::Git {
        name,
        git: GitSource {
            repo: src.repo,
            revision: src.revision,
            path,
            git_ref: src.git_ref,
        },
    })
}

pub struct InstallSkillArgs<'a, F: Into<ApplyFlags> = bool> {
    pub request: SkillRequest<'a>,
    pub path: &'a str,
    pub manual: bool,
    pub local: bool,
    /// `true` to skip hooks, or `ApplyFlags` to also settle conflicting files.
    pub no_hooks: F,
}

pub fn install_skill<F: Into<ApplyFlags>>(
    root: &Path,
    catalog: &Catalog,
    args: InstallSkillArgs<'_, F>,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let path = validate_component(args.path)?;
    let cur = read_project(root)?;
    let scope_catalog = catalog.for_scope(args.local);
    let resolved = resolve_skill_request(&args.request, scope_catalog, sources)?;
    let (name, git, default_policy) = match resolved {
        ResolvedSkill::Git { name, git } => (name, Some(git), "auto"),
        ResolvedSkill::Catalog { name } => {
            // Asking for a private skill by name means it should be discoverable.
            let policy = match scope_catalog.skills[&name].policy.as_str() {
                "manual" => "manual",
                _ => "auto",
            };
            (name, None, policy)
        }
    };
    let manifest = if args.local { &cur.local } else { &cur.shared };
    let was_manual = manifest
        .skills
        .iter()
        .any(|s| s.name == name && s.path == path && s.policy == "manual");
    let policy = if args.manual || was_manual {
        "manual"
    } else {
        default_policy
    };
    let declared_already = manifest.skills.iter().any(|s| s.name == name && s.path == path);
    if git.is_none() && !args.local && !declared_already {
        let recipe = resolve_recipe(catalog, &cur.shared, &cur.shared_lock, false, false, None)?;
        let provided = recipe
            .scopes
            .iter()
            .filter(|s| s.path == path)
            .flat_map(|s| &s.skills)
            .any(|s| s.name == name && s.policy == policy);
        if provided {
            return Err(ShellError::runtime(format!(
                "Skill {name} is already installed at {path} by a profile"
            )));
        }
    }
    let declared = DeclaredSkill {
        name,
        path,
        policy: policy.to_string(),
        git,
    };
    declare_skill(root, catalog, declared, args.local, args.no_hooks, sources)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateState {
    Current,
    Outdated,
    Pinned,
    Error,
}

impl UpdateState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Pinned => "pinned",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillStatus {
    pub name: String,
    pub scope: String,
    pub path: String,
    pub source: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    pub current: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    pub status: UpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn skill_content(
    sources: &mut Sources,
    name: &str,
    git: &GitSource,
) -> Result<BTreeMap<String, Blob>, ShellError> {
    let mut files = sources.skill(&Skill {
        name: name.to_string(),
        policy: "auto".to_string(),
        git: Some(git.clone()),
        files: None,
    })?;
    files.remove("AGENTENV-PROVENANCE.json");
    Ok(files)
}

/// Fetch a skill at a new commit. If its folder has moved there, find it by name and update `git`.
fn relocate(
    sources: &mut Sources,
    name: &str,
    git: &mut GitSource,
) -> Result<BTreeMap<String, Blob>, ShellError> {
    let first = match skill_content(sources, name, git) {
        Ok(content) => return Ok(content),
        Err(e) => e,
    };
    let found = sources.discover(&git.repo, &git.revision)?;
    if found.iter().any(|s| s.name == name && s.path == git.path) {
        return Err(first);
    }
    git.path = choose(&git.repo, found, Some(name), None)?.path;
    skill_content(sources, name, git)
}

/// The newest version of a Git skill, or `None` when the installed content is already the newest.
fn newer_version(
    sources: &mut Sources,
    name: &str,
    git: &GitSource,
) -> Result<Option<GitSource>, ShellError> {
    let revision = resolve_ref(&git.repo, git.git_ref.as_deref(), &sources.url_resolver())?;
    if revision == git.revision {
        return Ok(None);
    }
    let mut next = GitSource {
        revision,
        ..git.clone()
    };
    let content = relocate(sources, name, &mut next)?;
    // Other commits in the repository are not updates to this skill. An installed commit that can
    // no longer be fetched counts as different.
    let same = skill_content(sources, name, git).is_ok_and(|installed| installed == content);
    Ok((!same).then_some(next))
}

fn git_status(
    sources: &mut Sources,
    name: &str,
    scope: &str,
    path: &str,
    git: &GitSource,
) -> (SkillStatus, Option<GitSource>) {
    let mut row = SkillStatus {
        name: name.to_string(),
        scope: scope.to_string(),
        path: path.to_string(),
        source: git.repo.clone(),
        git_ref: git.git_ref.clone(),
        current: git.revision.clone(),
        latest: None,
        status: UpdateState::Current,
        error: None,
        note: None,
    };
    if git.git_ref.as_deref().is_some_and(is_revision) {
        row.status = UpdateState::Pinned;
        return (row, None);
    }
    match newer_version(sources, name, git) {
        Ok(None) => (row, None),
        Ok(Some(next)) => {
            row.latest = Some(next.revision.clone());
            row.status = UpdateState::Outdated;
            (row, Some(next))
        }
        Err(e) => {
            row.error = Some(e.to_string());
            row.status = UpdateState::Error;
            (row, None)
        }
    }
}

/// Which declared skills to look at. Empty `names` means all of them.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillFilter<'a> {
    pub names: &'a [String],
    pub path: Option<&'a str>,
    pub local: bool,
}

/// Point one skill at a different branch, tag, or commit.
#[derive(Debug, Clone, Copy, Default)]
pub struct Retarget<'a> {
    pub git_ref: Option<&'a str>,
    pub revision: Option<&'a str>,
}

impl Retarget<'_> {
    fn is_set(&self) -> bool {
        self.git_ref.is_some() || self.revision.is_some()
    }

    fn plan(
        &self,
        sources: &mut Sources,
        name: &str,
        scope: &str,
        path: &str,
        git: &GitSource,
    ) -> Result<(SkillStatus, Option<GitSource>), ShellError> {
        let git_ref = self.git_ref.map(validate_ref).transpose()?;
        let revision = match self.revision {
            Some(r) => validate_revision(r)?,
            None => resolve_ref(&git.repo, git_ref.as_deref(), &sources.url_resolver())?,
        };
        let mut next = GitSource {
            revision,
            git_ref: git_ref.or_else(|| self.revision.map(str::to_string)),
            ..git.clone()
        };
        relocate(sources, name, &mut next)?;
        let changed = next != *git;
        let row = SkillStatus {
            name: name.to_string(),
            scope: scope.to_string(),
            path: path.to_string(),
            source: git.repo.clone(),
            git_ref: next.git_ref.clone(),
            current: git.revision.clone(),
            latest: Some(next.revision.clone()),
            status: if changed {
                UpdateState::Outdated
            } else {
                UpdateState::Current
            },
            error: None,
            note: None,
        };
        Ok((row, changed.then_some(next)))
    }

    fn check_names(&self, names: &[String]) -> Result<(), ShellError> {
        if self.is_set() && names.len() != 1 {
            return Err(ShellError::usage("--ref and --revision need exactly one skill name"));
        }
        Ok(())
    }
}

struct PlannedUpdate {
    row: SkillStatus,
    local: bool,
    /// New source for a Git skill; `None` refreshes a catalog skill.
    git: Option<GitSource>,
}

struct UpdatePlan {
    rows: Vec<SkillStatus>,
    updates: Vec<PlannedUpdate>,
}

fn unknown_name(name: &str) -> ShellError {
    ShellError::runtime_with_help(
        format!("Skill is not declared: {name}"),
        "Skills that come from a profile are refreshed with `agent-env update`",
    )
}

fn plan_repo(
    root: &Path,
    catalog: &Catalog,
    filter: &SkillFilter<'_>,
    retarget: &Retarget<'_>,
    sources: &mut Sources,
) -> Result<UpdatePlan, ShellError> {
    retarget.check_names(filter.names)?;
    let cur = read_project(root)?;
    let path = filter.path.map(validate_component).transpose()?;
    let names: BTreeSet<String> = filter
        .names
        .iter()
        .map(|n| validate_id(n))
        .collect::<Result<_, _>>()?;
    let mut seen = BTreeSet::new();
    let mut plan = UpdatePlan {
        rows: Vec::new(),
        updates: Vec::new(),
    };
    for (local, manifest, lock) in [
        (false, &cur.shared, &cur.shared_lock),
        (true, &cur.local, &cur.local_lock),
    ] {
        if filter.local && !local {
            continue;
        }
        let selected: Vec<&DeclaredSkill> = manifest
            .skills
            .iter()
            .filter(|s| names.is_empty() || names.contains(&s.name))
            .filter(|s| path.as_ref().is_none_or(|p| *p == s.path))
            .collect();
        if selected.is_empty() {
            continue;
        }
        let scope = if local { "local" } else { "shared" };
        let catalog = catalog.for_scope(local);
        let recipe = resolve_recipe(catalog, manifest, lock, local, false, None)?;
        for skill in selected {
            seen.insert(skill.name.clone());
            let locked_scope = recipe.scopes.iter().find(|s| s.path == skill.path);
            let from_profile = match locked_scope {
                Some(s) => profile_skill_policies(catalog, s)?
                    .is_some_and(|provided| provided.contains_key(&skill.name)),
                None => false,
            };
            let (row, git) = match &skill.git {
                // Both must name the same commit, so only the profile can move it.
                Some(git) if from_profile => {
                    let reason = format!(
                        "{} is also provided by a profile at {}, which decides its version",
                        skill.name, skill.path
                    );
                    if retarget.is_set() {
                        return Err(ShellError::runtime(reason));
                    }
                    let row = SkillStatus {
                        name: skill.name.clone(),
                        scope: scope.to_string(),
                        path: skill.path.clone(),
                        source: git.repo.clone(),
                        git_ref: git.git_ref.clone(),
                        current: git.revision.clone(),
                        latest: None,
                        status: UpdateState::Pinned,
                        error: None,
                        note: Some(reason),
                    };
                    (row, None)
                }
                Some(git) if retarget.is_set() => {
                    retarget.plan(sources, &skill.name, scope, &skill.path, git)?
                }
                Some(git) => git_status(sources, &skill.name, scope, &skill.path, git),
                None if retarget.is_set() => {
                    return Err(ShellError::usage(format!(
                        "{} comes from the catalog; --ref and --revision do not apply",
                        skill.name
                    )));
                }
                None => {
                    let locked = locked_scope
                        .into_iter()
                        .flat_map(|s| &s.skills)
                        .find(|s| s.name == skill.name);
                    (catalog_status(catalog, skill, scope, locked)?, None)
                }
            };
            if row.status == UpdateState::Outdated {
                plan.updates.push(PlannedUpdate {
                    row: row.clone(),
                    local,
                    git,
                });
            }
            plan.rows.push(row);
        }
    }
    if let Some(missing) = names.iter().find(|n| !seen.contains(*n)) {
        return Err(unknown_name(missing));
    }
    Ok(plan)
}

fn catalog_status(
    catalog: &Catalog,
    skill: &DeclaredSkill,
    scope: &str,
    locked: Option<&Skill>,
) -> Result<SkillStatus, ShellError> {
    // The declared policy wins, so only the content is compared.
    let digest = |s: &Skill| stable_key(&(&s.git, &s.files));
    let current = locked.map(digest).transpose()?;
    let latest = catalog.skills.get(&skill.name).map(digest).transpose()?;
    let (status, error) = match &latest {
        None => (
            UpdateState::Error,
            Some("not in the active catalog".to_string()),
        ),
        Some(_) if latest == current => (UpdateState::Current, None),
        Some(_) => (UpdateState::Outdated, None),
    };
    Ok(SkillStatus {
        name: skill.name.clone(),
        scope: scope.to_string(),
        path: skill.path.clone(),
        source: "catalog".to_string(),
        git_ref: None,
        current: current.unwrap_or_default(),
        latest: latest.filter(|_| status == UpdateState::Outdated),
        status,
        error,
        note: None,
    })
}

pub fn outdated_skills(
    root: &Path,
    catalog: &Catalog,
    filter: &SkillFilter<'_>,
    sources: &mut Sources,
) -> Result<Vec<SkillStatus>, ShellError> {
    Ok(plan_repo(root, catalog, filter, &Retarget::default(), sources)?.rows)
}

pub struct UpdateOutput {
    pub rows: Vec<SkillStatus>,
    /// Absent when nothing needed to change.
    pub apply: Option<ApplyOutput>,
}

pub fn update_skills(
    root: &Path,
    catalog: &Catalog,
    filter: &SkillFilter<'_>,
    retarget: &Retarget<'_>,
    dry_run: bool,
    flags: impl Into<ApplyFlags>,
    sources: &mut Sources,
) -> Result<UpdateOutput, ShellError> {
    let cur = read_project(root)?;
    let plan = plan_repo(root, catalog, filter, retarget, sources)?;
    let ApplyFlags { no_hooks, resolution } = flags.into();
    // With a choice about conflicting files there is still something to settle.
    if plan.updates.is_empty() && !resolution.is_given() {
        return Ok(UpdateOutput {
            rows: plan.rows,
            apply: None,
        });
    }
    let (mut shared, mut local) = (cur.shared.clone(), cur.local.clone());
    let mut opts = ApplyProjectOptions {
        expected_inputs: Some(cur.inputs),
        dry_run,
        no_hooks,
        resolution,
        ..Default::default()
    };
    for update in plan.updates {
        let SkillStatus { name, path, .. } = update.row;
        let Some(git) = update.git else {
            let refresh = if update.local {
                &mut opts.refresh_local
            } else {
                &mut opts.refresh_shared
            };
            refresh.push((path, name));
            continue;
        };
        let manifest = if update.local { &mut local } else { &mut shared };
        for skill in &mut manifest.skills {
            if skill.name == name && skill.path == path {
                skill.git = Some(git.clone());
            }
        }
    }
    opts.shared = Some(shared);
    opts.local = Some(local);
    let apply = apply_project_with_hooks(root, catalog, opts, sources)?;
    Ok(UpdateOutput {
        rows: plan.rows,
        apply: Some(apply),
    })
}

/// Machine skills with a Git source that the user declared in `~/.agent-env/catalog.json`. Built-in
/// machine skills move with agent-env releases instead.
fn machine_git_skills(catalog: &Catalog) -> Vec<(&Skill, &GitSource)> {
    catalog
        .global
        .skills
        .iter()
        .filter(|n| {
            catalog.overlay.custom_skills.contains(*n)
                || catalog.overlay.overridden_skills.contains(*n)
        })
        .filter_map(|n| catalog.skills.get(n))
        .filter_map(|s| s.git.as_ref().map(|g| (s, g)))
        .collect()
}

pub struct MachineUpdate {
    pub rows: Vec<SkillStatus>,
    pub specs: Vec<Skill>,
}

pub fn plan_machine_updates(
    catalog: &Catalog,
    names: &[String],
    retarget: &Retarget<'_>,
    sources: &mut Sources,
) -> Result<MachineUpdate, ShellError> {
    retarget.check_names(names)?;
    let declared = machine_git_skills(catalog);
    if let Some(missing) = names
        .iter()
        .find(|n| !declared.iter().any(|(s, _)| s.name == **n))
    {
        return Err(ShellError::runtime_with_help(
            format!("No custom machine skill from a Git source: {missing}"),
            "Built-in machine skills are updated by `agent-env machine apply`",
        ));
    }
    let mut out = MachineUpdate {
        rows: Vec::new(),
        specs: Vec::new(),
    };
    for (skill, git) in declared {
        if !names.is_empty() && !names.contains(&skill.name) {
            continue;
        }
        let (row, next) = if retarget.is_set() {
            retarget.plan(sources, &skill.name, "machine", "~", git)?
        } else {
            git_status(sources, &skill.name, "machine", "~", git)
        };
        if let Some(git) = next {
            out.specs.push(Skill {
                git: Some(git),
                ..skill.clone()
            });
        }
        out.rows.push(row);
    }
    Ok(out)
}

/// The catalog with planned machine updates, to check that they can be applied before saving them.
pub fn preview_machine_updates(root: &Path, specs: &[Skill]) -> Result<Catalog, ShellError> {
    preview_overlay_skills(root, &built_in_catalog(), specs)
}

/// Save planned machine updates; the caller then reconciles the returned catalog.
pub fn save_machine_updates(root: &Path, specs: &[Skill]) -> Result<Catalog, ShellError> {
    Ok(replace_overlay_skills(root, &built_in_catalog(), specs)?.catalog)
}
