use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use crate::shell::error::ShellError;
use crate::shell::fs_tx::{describe_pid_file, lstat, register_process_cleanup, unique_suffix};

use super::sources::repo_git;

const LOCAL_IGNORES: [&str; 7] = [
    "/.agents/.state/",
    "/.agents/.local/",
    "/.agents/env.local.json",
    "/.claude/settings.local.json",
    "**/.agents/skills/agent-env-local-*",
    "**/.claude/skills/agent-env-local-*",
    "/.agents/plugins/agent-env-local-*",
];

fn ignore_pattern(p: &str) -> String {
    let mut out = String::with_capacity(p.len() + 4);
    out.push('/');
    for ch in p.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']' | '#' | '!' | ' ') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn ensure_ignored(
    root: &Path,
    local_manifest_path: &str,
    local_paths: &[String],
    shared_paths: &[String],
    old_local_paths: &[String],
) -> Result<(), ShellError> {
    let mut ls_args: Vec<&str> = vec![
        "ls-files",
        "-z",
        "--",
        ".agents/.state",
        ".agents/.local",
        local_manifest_path,
        ".claude/settings.local.json",
    ];
    for p in local_paths {
        if !p.starts_with(".agents/.local/") {
            ls_args.push(p.as_str());
        }
    }
    let tracked_raw = repo_git(&ls_args, root)?;
    let tracked: Vec<String> = String::from_utf8_lossy(&tracked_raw)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if !tracked.is_empty() {
        let sample = tracked.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(ShellError::runtime(format!(
            "Local-only path is tracked in Git: {sample}"
        )));
    }

    let absolute = if std::env::var_os("GIT_DIR").is_none()
        && fs::symlink_metadata(root.join(".git"))
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        root.join(".git/info/exclude")
    } else {
        let exclude_rel = String::from_utf8_lossy(&repo_git(
            &["rev-parse", "--git-path", "info/exclude"],
            root,
        )?)
        .trim()
        .to_string();
        root.join(exclude_rel)
    };
    if let Some(parent) = absolute.parent() {
        fs::create_dir_all(parent)?;
    }

    let lock = absolute.with_file_name(format!(
        "{}.agent-env.lock",
        absolute.file_name().unwrap().to_string_lossy()
    ));
    let mut lock_file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&lock)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ShellError::runtime(format!(
                "Git exclusion update is locked ({}); inspect {} before retrying",
                describe_pid_file(&lock),
                lock.display()
            )));
        }
        Err(e) => return Err(ShellError::from(e)),
    };

    let cleanup_lock = lock.clone();
    let _guard = register_process_cleanup(move || {
        let _ = fs::remove_file(&cleanup_lock);
    });

    let res = (|| -> Result<(), ShellError> {
        write!(lock_file, "{}", std::process::id())?;
        drop(lock_file);

        let st = lstat(&absolute)?;
        if let Some(meta) = &st
            && (!meta.is_file() || meta.file_type().is_symlink()) {
                return Err(ShellError::runtime("Unsafe Git exclude file"));
            }
        let original = if st.is_some() {
            fs::read_to_string(&absolute)?
        } else {
            String::new()
        };

        let old: BTreeSet<String> = old_local_paths
            .iter()
            .filter(|p| !p.starts_with(".agents/.local/") && !p.contains("/agent-env-local-"))
            .map(|p| ignore_pattern(p))
            .collect();

        let mut managed = false;
        let filtered_lines: Vec<&str> = original
            .lines()
            .filter(|line| {
                if *line == "# AgentEnv machine-local files" {
                    managed = true;
                    return true;
                }
                if line.starts_with('#') && *line != "# AgentEnv machine-local files" {
                    managed = false;
                }
                !(managed && old.contains(*line))
            })
            .collect();
        let text = filtered_lines.join("\n");
        let lines: BTreeSet<&str> = text.lines().collect();

        let additions: Vec<&str> = LOCAL_IGNORES
            .iter()
            .copied()
            .filter(|p| !lines.contains(p))
            .collect();

        let mut next = text.clone();
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        if !additions.is_empty() {
            if !text.is_empty() {
                next.push('\n');
            }
            next.push_str("# AgentEnv reserved local namespaces\n");
            next.push_str(&additions.join("\n"));
            next.push('\n');
        }

        let stale: Vec<String> = shared_paths
            .iter()
            .filter(|p| lines.contains(ignore_pattern(p).as_str()))
            .cloned()
            .collect();
        if !stale.is_empty() {
            let sample = stale.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            return Err(ShellError::runtime(format!(
                "Shared output is hidden by a legacy per-file Git exclusion. Remove that exclusion explicitly: {sample}"
            )));
        }

        if st.is_none() || next != original {
            let parent = absolute.parent().unwrap_or(root);
            fs::create_dir_all(parent)?;
            let temp = parent.join(format!(
                "{}.agent-env-{}",
                absolute.file_name().unwrap().to_string_lossy(),
                unique_suffix()
            ));
            let target_mode = st
                .as_ref()
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o600);
            let current_now = if lstat(&absolute)?.is_some() {
                fs::read_to_string(&absolute)?
            } else {
                String::new()
            };
            if current_now != original {
                return Err(ShellError::runtime("Git exclusions changed during planning"));
            }
            let write_res = (|| -> Result<(), ShellError> {
                let mut tf = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(target_mode)
                    .open(&temp)?;
                tf.set_permissions(fs::Permissions::from_mode(target_mode))?;
                tf.write_all(next.as_bytes())?;
                tf.sync_data()?;
                drop(tf);
                fs::rename(&temp, &absolute)?;
                Ok(())
            })();
            if write_res.is_err() {
                let _ = fs::remove_file(&temp);
            }
            write_res?;
        }
        Ok(())
    })();

    let _ = fs::remove_file(&lock);
    res
}
