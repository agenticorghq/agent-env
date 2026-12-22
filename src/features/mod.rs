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

use crate::engine::catalog::load_catalog;
use crate::engine::conflicts::Resolution;
use crate::engine::global::global_root;
use crate::engine::model::{Catalog, built_in_catalog, validate_id};
use crate::engine::project::{ApplyFlags, ApplyOutput, git_root};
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

pub fn refresh_completion_caches(catalog: &Catalog) {
    let profiles: Vec<CachedCandidate> = catalog
        .profiles
        .iter()
        .map(|(name, spec)| CachedCandidate {
            name: name.clone(),
            help: spec.description.clone(),
        })
        .collect();
    write_candidates("profiles", &profiles);

    let personas: Vec<CachedCandidate> = catalog
        .specialists
        .iter()
        .map(|(name, spec)| CachedCandidate {
            name: name.clone(),
            help: spec.description.clone(),
        })
        .collect();
    write_candidates("personas", &personas);

    let skills: Vec<CachedCandidate> = catalog
        .skills
        .iter()
        .map(|(name, spec)| CachedCandidate {
            name: name.clone(),
            help: format!("[{}]", spec.policy),
        })
        .collect();
    write_candidates("skills", &skills);
}

// --- Zero-network dynamic completion candidates (cache-backed + built-in fallback) ---

pub fn complete_profiles() -> Vec<CompletionCandidate> {
    let cached = read_candidates("profiles");
    if !cached.is_empty() {
        return cached
            .into_iter()
            .map(|c| CompletionCandidate::new(c.name).help(Some(c.help.into())))
            .collect();
    }
    built_in_catalog()
        .profiles
        .into_iter()
        .map(|(name, spec)| CompletionCandidate::new(name).help(Some(spec.description.into())))
        .collect()
}

pub fn complete_personas() -> Vec<CompletionCandidate> {
    let cached = read_candidates("personas");
    if !cached.is_empty() {
        return cached
            .into_iter()
            .map(|c| CompletionCandidate::new(c.name).help(Some(c.help.into())))
            .collect();
    }
    built_in_catalog()
        .specialists
        .into_iter()
        .map(|(name, spec)| CompletionCandidate::new(name).help(Some(spec.description.into())))
        .collect()
}

pub fn complete_skills() -> Vec<CompletionCandidate> {
    let cached = read_candidates("skills");
    if !cached.is_empty() {
        return cached
            .into_iter()
            .map(|c| CompletionCandidate::new(c.name).help(Some(c.help.into())))
            .collect();
    }
    built_in_catalog()
        .skills
        .into_iter()
        .map(|(name, spec)| CompletionCandidate::new(name).help(Some(format!("[{}]", spec.policy).into())))
        .collect()
}
