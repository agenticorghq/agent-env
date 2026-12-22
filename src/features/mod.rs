pub mod catalog;
pub mod completion;
pub mod machine;
pub mod mcp;
pub mod persona;
pub mod plugin;
pub mod profile;
pub mod repo;
pub mod skill;

use std::io::Read;
use std::path::{Path, PathBuf};

use clap::Args;
use clap_complete::engine::CompletionCandidate;
use serde_json::{Map, Value};

use crate::engine::catalog::{load_catalog, read_catalog_overlay};
use crate::engine::conflicts::Resolution;
use crate::engine::global::global_root;
use crate::engine::model::{Catalog, built_in_catalog, validate_id};
use crate::engine::project::{ApplyFlags, ApplyOutput, git_root, read_project};
use crate::engine::shared_catalog::{SHARED_CATALOG_PATH, rebuild_catalog, repo_catalog};
use crate::engine::sources::Sources;
use crate::shell::cache::{CachedCandidate, read_candidates, write_candidates};
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;

/// Options shared by every command that changes repository files.
#[derive(Debug, Args)]
pub struct ChangeArgs {
    /// Keep your version of conflicting files (all of them, or only these paths or folders)
    #[arg(long, value_name = "path", num_args = 0..)]
    pub keep: Option<Vec<String>>,

    /// Replace conflicting files with AgentEnv's version after saving a copy (all, or only these paths or folders)
    #[arg(long, value_name = "path", num_args = 0..)]
    pub overwrite: Option<Vec<String>>,

    /// Skip post-apply Gortex tracking hook
    #[arg(long)]
    pub no_hooks: bool,
}

impl ChangeArgs {
    pub fn flags(&self, root: &Path) -> Result<ApplyFlags, ShellError> {
        Ok(ApplyFlags {
            no_hooks: self.no_hooks,
            resolution: Resolution::new(root, self.keep.as_deref(), self.overwrite.as_deref())?,
        })
    }
}

pub fn load_active_catalog() -> Result<Catalog, ShellError> {
    let root = global_root()?;
    let base = built_in_catalog();
    load_catalog(&root, &base)
}

/// The catalog for changing this repository, fetching a pinned shared catalog when it is not saved.
pub fn load_repo_catalog(root: &Path, sources: &mut Sources) -> Result<Catalog, ShellError> {
    let overlay = read_catalog_overlay(&global_root()?)?;
    repo_catalog(root, &built_in_catalog(), overlay.as_ref(), Some(sources))?
        .ok_or_else(|| ShellError::runtime("Shared catalog is not available"))
}

/// The catalog for `apply --rebuild-lock`, when the saved declarations or lock cannot be read.
pub fn load_rebuild_catalog(root: &Path, sources: &mut Sources) -> Result<Catalog, ShellError> {
    let overlay = read_catalog_overlay(&global_root()?)?;
    rebuild_catalog(root, &built_in_catalog(), overlay.as_ref(), sources)
}

/// The catalog for reporting on this repository, without network access. Installed content comes
/// from the lock, so a missing or edited saved catalog is reported as drift, not as an error here.
pub fn load_saved_repo_catalog(root: &Path) -> Result<Catalog, ShellError> {
    let overlay = read_catalog_overlay(&global_root()?)?;
    match repo_catalog(root, &built_in_catalog(), overlay.as_ref(), None)? {
        Some(catalog) => Ok(catalog),
        None => load_active_catalog(),
    }
}

/// The catalog of the current repository, if it pins a shared one.
fn pinned_catalog() -> Result<Option<Catalog>, ShellError> {
    let pinned = std::env::current_dir()
        .ok()
        .and_then(|cwd| git_root(&cwd).ok())
        .filter(|root| read_project(root).is_ok_and(|p| p.shared.catalog.is_some()));
    let Some(root) = pinned else {
        return Ok(None);
    };
    let overlay = read_catalog_overlay(&global_root()?)?;
    repo_catalog(&root, &built_in_catalog(), overlay.as_ref(), None)?
        .map(Some)
        .ok_or_else(|| {
            ShellError::runtime_with_help(
                format!("The shared catalog is missing or was changed: {SHARED_CATALOG_PATH}"),
                "Run `agent-env apply` to restore it. If the file was edited, delete it first",
            )
        })
}

/// What can be installed here: the shared catalog in a repository that pins one, and otherwise the
/// personal catalog.
pub fn load_listing_catalog() -> Result<Catalog, ShellError> {
    match pinned_catalog()? {
        Some(catalog) => Ok(catalog),
        None => load_active_catalog(),
    }
}

/// Label for a catalog entry that is not built in.
pub fn custom_label(catalog: &Catalog) -> &'static str {
    if catalog.shared.is_some() { "shared" } else { "custom" }
}

pub fn require_git_root() -> Result<PathBuf, ShellError> {
    let cwd = std::env::current_dir()?;
    git_root(&cwd).map_err(|e| {
        let msg = e.to_string();
        if msg.to_ascii_lowercase().contains("not a git repository") {
            ShellError::runtime(
                "No Git repository found. For your machine use agent-env machine apply.",
            )
        } else {
            e
        }
    })
}

pub fn parse_csv_list(raw: Option<&str>, allow_empty: bool) -> Result<Option<Vec<String>>, ShellError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        if !allow_empty {
            return Err(ShellError::usage(
                "Expected at least one comma-separated identifier (pass --replace with \"\" to clear)",
            ));
        }
        return Ok(Some(Vec::new()));
    }
    let items: Vec<String> = trimmed
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if items.is_empty() {
        return Err(ShellError::usage(
            "Expected at least one comma-separated identifier",
        ));
    }
    Ok(Some(items))
}

pub fn read_stdin_json(ctx: &ExecutionContext) -> Result<Map<String, Value>, ShellError> {
    if ctx.stdin_is_tty {
        return Err(ShellError::usage(
            "No piped input on stdin; pipe JSON via `<<'EOF' ... EOF` or run with `--prompt`",
        ));
    }
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ShellError::usage("Expected JSON on stdin"));
    }
    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|e| ShellError::usage(format!("Invalid JSON on stdin: {e}")))?;
    parsed
        .as_object()
        .cloned()
        .ok_or_else(|| ShellError::usage("Stdin payload must be a JSON object"))
}

pub fn resolve_name_with_stdin(
    positional: Option<&str>,
    payload: &Map<String, Value>,
    label: &str,
) -> Result<String, ShellError> {
    let from_json = match payload.get("name") {
        None => None,
        Some(v) => Some(v.as_str().ok_or_else(|| {
            ShellError::usage(format!("{label} JSON \"name\" must be a string"))
        })?),
    };
    if let (Some(pos), Some(j)) = (positional, from_json)
        && pos != j {
            return Err(ShellError::usage(format!(
                "{label} name mismatch between argument '{pos}' and JSON '{j}'"
            )));
        }
    let target = positional.or(from_json).ok_or_else(|| {
        ShellError::usage(format!(
            "{label} name is required (pass <name> or include \"name\" in JSON)"
        ))
    })?;
    validate_id(target)
}

pub fn print_apply_output(ctx: &mut ExecutionContext, out: &ApplyOutput) -> Result<(), ShellError> {
    if !ctx.quiet {
        for line in &out.file_lines {
            ctx.println_out(line)?;
        }
        for line in &out.plugin_lines {
            ctx.println_out(line)?;
        }
        ctx.println_out(&out.summary)?;
        if let Some(ref hook) = out.hook_line {
            ctx.println_out(hook)?;
        }
    }
    if let Some(ref warn) = out.warning {
        ctx.note(warn);
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum CandidateKind {
    Profiles,
    Personas,
    Skills,
}

impl CandidateKind {
    fn cache_name(self) -> &'static str {
        match self {
            Self::Profiles => "profiles",
            Self::Personas => "personas",
            Self::Skills => "skills",
        }
    }

    fn of(self, catalog: &Catalog) -> Vec<CachedCandidate> {
        let entry = |name: &String, help: String| CachedCandidate {
            name: name.clone(),
            help,
        };
        match self {
            Self::Profiles => {
                let all = catalog.profiles.iter();
                all.map(|(n, p)| entry(n, p.description.clone())).collect()
            }
            Self::Personas => {
                let all = catalog.specialists.iter();
                all.map(|(n, p)| entry(n, p.description.clone())).collect()
            }
            Self::Skills => {
                let all = catalog.skills.iter();
                all.map(|(n, s)| entry(n, format!("[{}]", s.policy))).collect()
            }
        }
    }
}

/// The cache serves every directory, so a repository's own catalog never goes into it.
pub fn refresh_completion_caches(catalog: &Catalog) {
    if catalog.shared.is_some() {
        return;
    }
    for kind in [CandidateKind::Profiles, CandidateKind::Personas, CandidateKind::Skills] {
        write_candidates(kind.cache_name(), &kind.of(catalog));
    }
}

/// Zero-network completion: the repository's shared catalog, the cache, or the built-in catalog.
fn complete(kind: CandidateKind) -> Vec<CompletionCandidate> {
    let found = match pinned_catalog() {
        Ok(Some(catalog)) => kind.of(&catalog),
        _ => read_candidates(kind.cache_name()),
    };
    let found = if found.is_empty() { kind.of(&built_in_catalog()) } else { found };
    found
        .into_iter()
        .map(|c| CompletionCandidate::new(c.name).help(Some(c.help.into())))
        .collect()
}

pub fn complete_profiles() -> Vec<CompletionCandidate> {
    complete(CandidateKind::Profiles)
}

pub fn complete_personas() -> Vec<CompletionCandidate> {
    complete(CandidateKind::Personas)
}

pub fn complete_skills() -> Vec<CompletionCandidate> {
    complete(CandidateKind::Skills)
}
