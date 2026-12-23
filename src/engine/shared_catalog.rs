//! A team catalog that a repository pins in `.agents/env.json`.
//!
//! The pinned catalog is saved in the repository as `.agents/catalog.json`, so everyone resolves the
//! same profiles, offline and without access to the catalog's own repository. The saved copy is
//! only used when it matches both the lock and the pin; otherwise it is fetched again.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::catalog::merge_catalog;
use crate::engine::git_source::{is_revision, resolve_ref, validate_ref};
use crate::engine::lock_recovery::merged_catalog;
use crate::engine::model::{Catalog, GitSource, posix_join, validate_revision};
use crate::engine::project::{
    ApplyFlags, ApplyOutput, ApplyProjectOptions, ProjectState, apply_project_with_hooks, read_project,
};
use crate::engine::render::{Wanted, receipt_actual};
use crate::engine::skills::{SkillRequest, resolve_source};
use crate::engine::sources::Sources;
use crate::shell::error::ShellError;
use crate::shell::fs_tx::{
    SnapshotEntry, file_snap, format_json_pretty, parse_json_file, snap_text, snapshot,
};

pub const SHARED_CATALOG_PATH: &str = ".agents/catalog.json";
const CATALOG_FILE: &str = "catalog.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedCatalog {
    pub schema: u32,
    pub source: GitSource,
    pub catalog: Value,
}

/// What a catalog resolved for a repository knows about its pin.
#[derive(Debug)]
pub struct SharedContext {
    pub saved: SharedCatalog,
    /// The shared catalog plus the user's own, for ignored personal (`--local`) declarations.
    pub personal: Catalog,
}

impl SharedCatalog {
    fn fetch(source: &GitSource, sources: &mut Sources) -> Result<Self, ShellError> {
        source.validate()?;
        let file = posix_join(&source.path, CATALOG_FILE);
        let blob = sources.file(&source.repo, &source.revision, &file)?.ok_or_else(|| {
            ShellError::runtime_with_help(
                format!("No {file} in {} at {}", source.repo, short(&source.revision)),
                "A shared catalog is a repository folder with a catalog.json; create one from your own with `agent-env catalog show --json > catalog.json`",
            )
        })?;
        let label = format!("{}:{file}", source.repo);
        let text = String::from_utf8(blob.data)
            .map_err(|_| ShellError::runtime(format!("{label} is not valid UTF-8")))?;
        let mut catalog: Value = parse_json_file(&text, &label)?;
        // A repository must not change what is installed on the machine.
        if let Some(obj) = catalog.as_object_mut() {
            obj.remove("global");
        }
        pin_local_skills(&mut catalog, source)?;
        Ok(Self {
            schema: 1,
            source: source.clone(),
            catalog,
        })
    }

    pub fn wanted(&self) -> Result<Wanted, ShellError> {
        let text = format_json_pretty(self)?;
        let value = file_snap(text.as_bytes(), 0o644)
            .ok_or_else(|| ShellError::runtime("Cannot save the shared catalog"))?;
        Ok(Wanted {
            value,
            block: false,
            bundle: None,
        })
    }

    pub fn describe(&self) -> String {
        describe(&self.source)
    }
}

pub fn short(revision: &str) -> &str {
    revision.get(..8).unwrap_or(revision)
}

pub fn describe(source: &GitSource) -> String {
    let folder = if source.path == "." {
        String::new()
    } else {
        format!(" ({})", source.path)
    };
    format!("{}{folder} at {}", source.repo, short(&source.revision))
}

/// `"path": "skills/x"` names a folder next to catalog.json. A catalog cannot contain the hash of
/// its own commit, so the pin supplies it.
fn pin_local_skills(catalog: &mut Value, source: &GitSource) -> Result<(), ShellError> {
    let Some(skills) = catalog.get_mut("skills").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    for (name, skill) in skills {
        let Some(obj) = skill.as_object_mut() else {
            continue;
        };
        let Some(path) = obj.remove("path") else {
            continue;
        };
        let Some(path) = path.as_str() else {
            return Err(ShellError::runtime(format!("Skill {name}: path must be a string")));
        };
        if obj.contains_key("git") || obj.contains_key("files") {
            return Err(ShellError::runtime(format!(
                "Skill {name}: use only one of path, git or files"
            )));
        }
        obj.insert(
            "git".to_string(),
            json!({
                "repo": source.repo,
                "revision": source.revision,
                "path": posix_join(&source.path, path),
            }),
        );
    }
    Ok(())
}

/// The saved copy, if it is the one that the lock and the pin describe.
fn saved_copy(
    root: &Path,
    cur: &ProjectState,
    pin: &GitSource,
) -> Result<Option<SharedCatalog>, ShellError> {
    let Some(receipt) = cur.shared_lock.files.get(SHARED_CATALOG_PATH) else {
        return Ok(None);
    };
    let snap = snapshot(root, SHARED_CATALOG_PATH)?;
    if !matches!(snap, Some(SnapshotEntry::File { .. }))
        || receipt_actual(root, SHARED_CATALOG_PATH, receipt)?.as_deref()
            != Some(receipt.hash.as_str())
    {
        return Ok(None);
    }
    let saved: SharedCatalog = serde_json::from_str(&snap_text(&snap)?)
        .map_err(|e| ShellError::runtime(format!("Invalid {SHARED_CATALOG_PATH}: {e}")))?;
    Ok((saved.schema == 1 && saved.source == *pin).then_some(saved))
}

fn activate(
    base: &Catalog,
    overlay: Option<&Value>,
    saved: SharedCatalog,
) -> Result<Catalog, ShellError> {
    let mut catalog = merge_catalog(base, Some(&saved.catalog)).map_err(|e| {
        ShellError::runtime_with_help(
            format!("Shared catalog {}: {e}", saved.describe()),
            "Fix the shared catalog and run `agent-env catalog update`, or update agent-env if the catalog needs a newer version",
        )
    })?;
    let personal =
        merge_catalog(&catalog, overlay).or_else(|_| merge_catalog(base, overlay))?;
    catalog.shared = Some(Arc::new(SharedContext { saved, personal }));
    Ok(catalog)
}

/// The catalog that a repository's shared declarations use: built-in plus shared when it pins one,
/// and otherwise built-in plus personal. Without `sources`, an unusable saved copy gives `None`.
pub fn repo_catalog(
    root: &Path,
    base: &Catalog,
    overlay: Option<&Value>,
    sources: Option<&mut Sources>,
) -> Result<Option<Catalog>, ShellError> {
    let cur = read_project(root)?;
    let Some(pin) = &cur.shared.catalog else {
        return merge_catalog(base, overlay).map(Some);
    };
    let saved = match (saved_copy(root, &cur, pin)?, sources) {
        (Some(saved), _) => saved,
        (None, Some(sources)) => SharedCatalog::fetch(pin, sources)?,
        (None, None) => return Ok(None),
    };
    activate(base, overlay, saved).map(Some)
}

/// Like `repo_catalog`, for a repository whose declarations or lock a branch merge left broken.
pub fn rebuild_catalog(
    root: &Path,
    base: &Catalog,
    overlay: Option<&Value>,
    sources: &mut Sources,
) -> Result<Catalog, ShellError> {
    let (pin, copies) = merged_catalog(root)?;
    let Some(pin) = pin else {
        return merge_catalog(base, overlay);
    };
    let saved = copies
        .iter()
        .filter_map(|copy| serde_json::from_str::<SharedCatalog>(&snap_text(copy).ok()?).ok())
        .find(|saved| saved.schema == 1 && saved.source == pin);
    let saved = match saved {
        Some(saved) => saved,
        None => SharedCatalog::fetch(&pin, sources)?,
    };
    activate(base, overlay, saved)
}

/// Turn what the user typed into a pin.
pub fn resolve_catalog_request(
    req: &SkillRequest<'_>,
    sources: &Sources,
) -> Result<GitSource, ShellError> {
    let src = resolve_source(req, sources)?;
    let path = src.path.unwrap_or_else(|| ".".to_string());
    let path = match path.strip_suffix(CATALOG_FILE) {
        Some("") => ".".to_string(),
        Some(dir) if dir.ends_with('/') => dir.trim_end_matches('/').to_string(),
        _ => path,
    };
    Ok(GitSource {
        repo: src.repo,
        revision: src.revision,
        path,
        git_ref: src.git_ref,
    })
}

/// Where `catalog update` would move the pin.
pub fn newest_pin(
    pin: &GitSource,
    git_ref: Option<&str>,
    revision: Option<&str>,
    sources: &Sources,
) -> Result<GitSource, ShellError> {
    let wanted_ref = match (git_ref, revision) {
        (Some(r), _) => Some(validate_ref(r)?),
        (None, Some(r)) => Some(validate_revision(r)?),
        (None, None) => pin.git_ref.clone(),
    };
    let revision = match (revision, &wanted_ref) {
        (Some(r), _) => validate_revision(r)?,
        (None, Some(r)) if is_revision(r) => r.clone(),
        (None, _) => resolve_ref(&pin.repo, wanted_ref.as_deref(), &sources.url_resolver())?,
    };
    Ok(GitSource {
        revision,
        git_ref: wanted_ref,
        ..pin.clone()
    })
}

pub struct CatalogChange {
    pub dry_run: bool,
    pub flags: ApplyFlags,
}

/// Pin a catalog and refresh every scope from it, so that a profile it lacks is reported now
/// instead of to the next teammate.
pub fn pin_catalog(
    root: &Path,
    base: &Catalog,
    overlay: Option<&Value>,
    pin: GitSource,
    change: &CatalogChange,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let cur = read_project(root)?;
    let catalog = activate(base, overlay, SharedCatalog::fetch(&pin, sources)?)?;
    let mut manifest = cur.shared.clone();
    manifest.catalog = Some(pin);
    let opts = ApplyProjectOptions {
        shared: Some(manifest),
        update: true,
        dry_run: change.dry_run,
        no_hooks: change.flags.no_hooks,
        resolution: change.flags.resolution.clone(),
        expected_inputs: Some(cur.inputs),
        ..Default::default()
    };
    apply_project_with_hooks(root, &catalog, opts, sources)
}

/// Stop using a shared catalog. What is installed stays as it is locked.
pub fn unpin_catalog(
    root: &Path,
    catalog: &Catalog,
    change: &CatalogChange,
    sources: &mut Sources,
) -> Result<ApplyOutput, ShellError> {
    let cur = read_project(root)?;
    let mut manifest = cur.shared.clone();
    if manifest.catalog.take().is_none() {
        return Err(not_pinned());
    }
    let opts = ApplyProjectOptions {
        shared: Some(manifest),
        dry_run: change.dry_run,
        no_hooks: change.flags.no_hooks,
        resolution: change.flags.resolution.clone(),
        expected_inputs: Some(cur.inputs),
        ..Default::default()
    };
    apply_project_with_hooks(root, catalog, opts, sources)
}

pub fn not_pinned() -> ShellError {
    ShellError::runtime_with_help(
        "This repository does not use a shared catalog",
        "Choose one with `agent-env catalog use <owner/repo>`",
    )
}

fn with_help(err: ShellError, help: impl FnOnce(&str) -> Option<String>) -> ShellError {
    match err {
        ShellError::Runtime { message, help: known } => {
            let help = match (help(&message), known) {
                (None, known) => known,
                // A suggested name still helps.
                (Some(more), Some(known)) if known.starts_with("Did you mean") => {
                    let suggestion = known.split_inclusive('?').next().unwrap_or_default();
                    Some(format!("{suggestion} {more}"))
                }
                (more, _) => more,
            };
            ShellError::Runtime { message, help }
        }
        other => other,
    }
}

/// Say where a profile or skill that a shared declaration needs has to be added.
pub fn explain_missing(catalog: &Catalog, err: ShellError) -> ShellError {
    with_help(err, |message| {
        let is_profile = message.starts_with("Unknown profile: ");
        if !is_profile && !message.starts_with("Unknown skill: ") {
            return None;
        }
        Some(match &catalog.shared {
            Some(ctx) => format!(
                "This repository uses the shared catalog {}. Add it there, then run `agent-env catalog update`. Your personal catalog is not used here, because teammates do not have it",
                ctx.saved.describe()
            ),
            None => format!(
                "Run `agent-env {} list` for the names. If it is a teammate's own, they can share it with this repository: `agent-env catalog use <owner/repo>`",
                if is_profile { "profile" } else { "skill" }
            ),
        })
    })
}

pub fn explain_missing_local(err: ShellError) -> ShellError {
    with_help(err, |message| {
        message.starts_with("Unknown skill: ").then(|| {
            "This is a personal declaration in .agents/env.local.json. Put the skill back in ~/.agent-env/catalog.json, or remove the declaration with `agent-env skill remove <name> --local` (add `--path <component>` if it was installed for one)".to_string()
        })
    })
}
