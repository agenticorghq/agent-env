//! What to do with files on disk that differ from what AgentEnv would write.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Serialize;

use crate::engine::mcp::MCP_RECEIPT_KIND;
use crate::engine::shared_catalog::SHARED_CATALOG_PATH;
use crate::engine::render::{Lock, Receipt, receipt_actual};
use crate::shell::error::ShellError;
use crate::shell::exec::resolve_executable;
use crate::shell::platform::EXACT_CHECKOUT;
use crate::shell::fs_tx::{
    Snapshot, SnapshotEntry, below_file, lstat, replace, safe_path, snapshot, unique_suffix,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConflictKind {
    /// AgentEnv wrote this file and someone changed it since.
    Edited,
    /// The file was there before AgentEnv wanted to write to its path.
    Existing,
    /// A file inside a managed skill that AgentEnv does not write.
    Extra,
    /// A differing file that an earlier `--keep` left alone. Only reported by `diff`.
    Kept,
}

impl ConflictKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Edited => "edited",
            Self::Existing => "existing",
            Self::Extra => "extra",
            Self::Kept => "kept",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Conflict {
    pub path: String,
    pub kind: ConflictKind,
    /// What AgentEnv would have here; `None` when it would have nothing.
    pub expected: Snapshot,
    /// What is on disk, limited to the marked block for instruction files. `None` for a directory.
    pub actual: Snapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Ask,
    Keep,
    Overwrite,
}

/// The user's `--keep` and `--overwrite` choices. An empty list means every conflicting file.
#[derive(Debug, Clone, Default)]
pub struct Resolution {
    keep: Option<Vec<String>>,
    overwrite: Option<Vec<String>>,
    /// Generated files that a branch merge garbled; replaced unless the user names them.
    regenerate: BTreeMap<String, Option<String>>,
}

/// Files that only work unchanged: plugin packages are validated as a whole, and the saved shared
/// catalog has to be the pinned one.
fn must_match(path: &str) -> bool {
    path == SHARED_CATALOG_PATH
        || path.starts_with(".agents/plugins/")
        || path.starts_with(".agents/.local/plugins/")
}

fn normalize_selector(root: &Path, raw: &str) -> Result<String, ShellError> {
    let relative = match Path::new(raw).strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().into_owned(),
        Err(_) => raw.to_string(),
    };
    let relative = if cfg!(windows) { relative.replace('\\', "/") } else { relative };
    let trimmed = relative.trim_start_matches("./").trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." || trimmed.starts_with('/') || Path::new(trimmed).is_absolute() {
        return Err(ShellError::usage(format!(
            "Not a path inside the repository: {raw}. Leave out the path to select every conflicting file."
        )));
    }
    Ok(trimmed.to_string())
}

fn covers(selector: &str, path: &str) -> bool {
    path.strip_prefix(selector)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Resolution {
    pub fn new(
        root: &Path,
        keep: Option<&[String]>,
        overwrite: Option<&[String]>,
    ) -> Result<Self, ShellError> {
        let parse = |raw: Option<&[String]>| -> Result<Option<Vec<String>>, ShellError> {
            raw.map(|list| list.iter().map(|p| normalize_selector(root, p)).collect())
                .transpose()
        };
        let (keep, overwrite) = (parse(keep)?, parse(overwrite)?);
        if let (Some(k), Some(o)) = (&keep, &overwrite) {
            if k.is_empty() && o.is_empty() {
                return Err(ShellError::usage(
                    "--keep and --overwrite both select every file; name paths for at least one of them",
                ));
            }
            if let Some(both) = k.iter().find(|p| o.contains(p)) {
                return Err(ShellError::usage(format!(
                    "Both --keep and --overwrite name {both}"
                )));
            }
        }
        Ok(Self {
            keep,
            overwrite,
            regenerate: BTreeMap::new(),
        })
    }

    /// Whether the user passed `--keep` or `--overwrite`.
    pub fn is_given(&self) -> bool {
        self.keep.is_some() || self.overwrite.is_some()
    }

    pub fn regenerating(mut self, files: BTreeMap<String, Option<String>>) -> Self {
        self.regenerate = files;
        self
    }

    /// The text to write an instruction block into, when the file on disk holds a conflict.
    pub fn merged_text(&self, path: &str) -> Option<&str> {
        self.regenerate.get(path)?.as_deref()
    }

    /// The most specific path wins; a flag without paths covers whatever is left.
    pub fn decide(&self, path: &str) -> Decision {
        let longest = |list: &Option<Vec<String>>| {
            list.iter()
                .flatten()
                .filter(|s| covers(s, path))
                .map(|s| s.len())
                .max()
        };
        let everything = |list: &Option<Vec<String>>| list.as_ref().is_some_and(Vec::is_empty);
        let choice = match (longest(&self.keep), longest(&self.overwrite)) {
            (Some(k), Some(o)) if k > o => Decision::Keep,
            (_, Some(_)) => Decision::Overwrite,
            (Some(_), None) => Decision::Keep,
            (None, None) if self.regenerate.contains_key(path) => Decision::Overwrite,
            (None, None) if everything(&self.keep) => Decision::Keep,
            (None, None) if everything(&self.overwrite) => Decision::Overwrite,
            (None, None) => Decision::Ask,
        };
        if choice == Decision::Keep && must_match(path) {
            return Decision::Ask;
        }
        choice
    }

    /// Whether `--keep` covers a path, whatever kind of file it is.
    pub fn selects(&self, path: &str) -> bool {
        self.keep.as_ref().is_some_and(Vec::is_empty) || self.names(&self.keep, path)
    }

    pub fn keeps_by_name(&self, path: &str) -> bool {
        self.names(&self.keep, path)
    }

    pub fn overwrites_by_name(&self, path: &str) -> bool {
        self.names(&self.overwrite, path)
    }

    /// Whether the user named this path, as opposed to selecting everything.
    fn names(&self, list: &Option<Vec<String>>, path: &str) -> bool {
        list.iter().flatten().any(|s| covers(s, path))
    }

    /// Selected paths that match none of the files that could be resolved.
    pub fn unmatched(&self, candidates: &BTreeSet<String>) -> Vec<String> {
        self.keep
            .iter()
            .chain(&self.overwrite)
            .flatten()
            .filter(|s| !candidates.iter().any(|c| covers(s, c)))
            .cloned()
            .collect()
    }
}

/// What is at a managed path. Unlike `snapshot`, this accepts a directory.
pub enum OnDisk {
    Entry(Snapshot),
    Directory,
}

pub fn on_disk(root: &Path, path: &str) -> Result<OnDisk, ShellError> {
    if below_file(root, path)? {
        return Ok(OnDisk::Entry(None));
    }
    let full = safe_path(root, path)?;
    if lstat(&full)?.is_some_and(|m| m.is_dir()) {
        return Ok(OnDisk::Directory);
    }
    Ok(OnDisk::Entry(snapshot(root, path)?))
}

/// Whether a recorded file still has its recorded content; `None` when it is gone.
pub fn unchanged(root: &Path, path: &str, receipt: &Receipt) -> Result<Option<bool>, ShellError> {
    match on_disk(root, path)? {
        OnDisk::Directory => Ok(Some(false)),
        OnDisk::Entry(None) => Ok(None),
        OnDisk::Entry(Some(SnapshotEntry::Link { .. })) if receipt.kind == "block" => {
            Ok(Some(false))
        }
        OnDisk::Entry(Some(_)) => {
            Ok(receipt_actual(root, path, receipt)?.map(|hash| hash == receipt.hash))
        }
    }
}

/// Apply the user's choices to the recorded files before anything is compiled, so that a kept file
/// does not force its skill to be downloaded again and an overwritten one does.
pub fn mark_kept(
    root: &Path,
    lock: &Lock,
    resolution: &Resolution,
    candidates: &mut BTreeSet<String>,
) -> Result<Lock, ShellError> {
    let mut lock = lock.clone();
    for (path, receipt) in &mut lock.files {
        // MCP servers are settled one by one, by `reconcile_mcp`.
        if receipt.kind == MCP_RECEIPT_KIND {
            continue;
        }
        if resolution.merged_text(path).is_some() {
            candidates.insert(path.clone());
            continue;
        }
        let was_kept = receipt.is_kept();
        let state = unchanged(root, path, receipt)?;
        // A restored or deleted file has no edit left to keep.
        if state != Some(false) {
            receipt.kept = None;
            if was_kept {
                candidates.insert(path.clone());
            }
            continue;
        }
        candidates.insert(path.clone());
        let decision = resolution.decide(path);
        receipt.kept = match decision {
            Decision::Keep => Some(true),
            Decision::Overwrite if was_kept && !resolution.overwrites_by_name(path) => {
                Some(true)
            }
            Decision::Overwrite => None,
            Decision::Ask => receipt.kept,
        };
    }
    Ok(lock)
}

pub fn conflict_error(conflicts: &[Conflict], can_diff: bool) -> ShellError {
    const SHOWN: usize = 10;
    let mut list: Vec<String> = conflicts
        .iter()
        .take(SHOWN)
        .map(|c| format!("{} ({})", c.path, c.kind.label()))
        .collect();
    if conflicts.len() > SHOWN {
        list.push(format!("and {} more", conflicts.len() - SHOWN));
    }
    let noun = if conflicts.len() == 1 {
        "1 file differs"
    } else {
        &format!("{} files differ", conflicts.len())
    };
    let mut help = String::new();
    if can_diff {
        help.push_str("See the differences with `agent-env diff`. ");
    }
    help.push_str(
        "Run the same command again with `--keep` to keep your files or `--overwrite` to replace them (AgentEnv saves a copy first). Add paths after either flag to choose file by file.",
    );
    if conflicts.iter().any(|c| must_match(&c.path)) {
        help.push_str(" Files inside a plugin and the shared catalog can only be overwritten.");
    }
    ShellError::runtime_with_help(
        format!(
            "{noun} from what AgentEnv would write, so nothing was changed: {}",
            list.join(", ")
        ),
        help,
    )
}

/// Where what `--overwrite` replaces is kept, outside Git under the state directory.
pub struct SavedCopies {
    pub dir: String,
}

impl SavedCopies {
    pub fn new(state: &str) -> Self {
        Self {
            dir: format!("{state}/replaced/{}", unique_suffix()),
        }
    }

    pub fn copy(&self, root: &Path, path: &str, content: &Snapshot) -> Result<(), ShellError> {
        replace(root, &self.location(path), content, Some(0o700))
    }

    pub fn location(&self, path: &str) -> String {
        format!("{}/{path}", self.dir)
    }
}

/// Unified diff from AgentEnv's version to the one on disk, using Git so that binary files,
/// symlinks and modes are handled the usual way. A directory has no content to compare.
pub fn render_diff(conflicts: &[Conflict], color: bool) -> Result<String, ShellError> {
    let temp = tempfile::Builder::new()
        .prefix("agent-env-diff-")
        .tempdir()
        .map_err(ShellError::from)?;
    let (ours, theirs) = ("agent-env", "yours");
    for side in [ours, theirs] {
        fs::create_dir(temp.path().join(side))?;
    }
    for c in conflicts.iter().filter(|c| c.actual.is_some()) {
        for (side, content) in [(ours, &c.expected), (theirs, &c.actual)] {
            if content.is_some() {
                replace(temp.path(), &format!("{side}/{}", c.path), content, None)?;
            }
        }
    }
    let git = resolve_executable("git", std::env::var("PATH").ok().as_deref())
        .ok_or_else(|| ShellError::runtime("git not found on PATH"))?;
    let out = Command::new(git)
        .args(["diff", "--no-index", "--no-ext-diff", "--no-textconv", "--no-prefix"])
        .arg(if color { "--color=always" } else { "--color=never" })
        // Git for Windows checks files out with CRLF, which is not an edit.
        .args((!EXACT_CHECKOUT).then_some("--ignore-cr-at-eol"))
        .args(["--", ours, theirs])
        .current_dir(temp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CEILING_DIRECTORIES", temp.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_EXTERNAL_DIFF")
        .stdin(Stdio::null())
        .output()?;
    // `git diff --no-index` exits 1 when the inputs differ.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(ShellError::runtime(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolution(keep: Option<&[&str]>, overwrite: Option<&[&str]>) -> Resolution {
        let own = |l: Option<&[&str]>| l.map(|l| l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        Resolution::new(Path::new("/repo"), own(keep).as_deref(), own(overwrite).as_deref()).unwrap()
    }

    #[test]
    fn specific_paths_win_over_bare_flags_and_shorter_paths() {
        let r = resolution(Some(&[]), Some(&["./.agents/skills/a/"]));
        assert_eq!(r.decide(".agents/skills/a/SKILL.md"), Decision::Overwrite);
        assert_eq!(r.decide(".agents/skills/ab/SKILL.md"), Decision::Keep);

        let r = resolution(Some(&["/repo/.agents/skills/a/x.md"]), Some(&[".agents/skills/a"]));
        assert_eq!(r.decide(".agents/skills/a/x.md"), Decision::Keep);
        assert_eq!(r.decide(".agents/skills/a/SKILL.md"), Decision::Overwrite);
        assert_eq!(r.decide("AGENTS.md"), Decision::Ask);
    }

    #[test]
    fn plugin_files_are_never_kept() {
        let r = resolution(Some(&[]), None);
        assert_eq!(r.decide(".agents/plugins/p/plugin.json"), Decision::Ask);
    }

    #[test]
    fn contradictory_or_outside_selections_are_rejected() {
        let own = |s: &str| vec![s.to_string()];
        let root = Path::new("/repo");
        assert!(Resolution::new(root, Some(&[]), Some(&[])).is_err());
        assert!(Resolution::new(root, Some(&own("a")), Some(&own("a/"))).is_err());
        assert!(Resolution::new(root, Some(&own("/elsewhere/a")), None).is_err());
        assert!(Resolution::new(root, Some(&own("/repo")), None).is_err());
    }
}
