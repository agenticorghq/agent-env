use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::error::ShellError;
use super::platform::{ExitStatusExt, EXACT_CHECKOUT, PATH_LIST_SEPARATOR, PermissionsExt};

pub fn sanitize_path_env(raw_path: Option<&str>) -> String {
    raw_path
        .unwrap_or("")
        .split(PATH_LIST_SEPARATOR)
        .filter(|entry| !entry.is_empty() && Path::new(entry).is_absolute())
        .collect::<Vec<_>>()
        .join(&PATH_LIST_SEPARATOR.to_string())
}

const EXECUTABLE_EXTENSIONS: &[&str] = if cfg!(windows) {
    &[".exe", ".cmd", ".bat"]
} else {
    &[""]
};

fn is_path(name: &str) -> bool {
    name.contains('/') || (cfg!(windows) && name.contains('\\'))
}

fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (!EXACT_CHECKOUT || meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

pub fn resolve_executable(name: &str, raw_path: Option<&str>) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if is_path(name) {
        let p = PathBuf::from(name);
        return if is_executable_file(&p) { Some(p) } else { None };
    }
    let clean = sanitize_path_env(raw_path);
    for dir in clean.split(PATH_LIST_SEPARATOR).filter(|d| !d.is_empty()) {
        for extension in EXECUTABLE_EXTENSIONS {
            let candidate = Path::new(dir).join(format!("{name}{extension}"));
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn available(name: &str) -> bool {
    let raw = env::var("PATH").ok();
    resolve_executable(name, raw.as_deref()).is_some()
}

#[derive(Default)]
pub struct CommandOptions<'a> {
    pub env_overrides: Option<BTreeMap<String, String>>,
    pub clear_git_env: bool,
    pub input: Option<&'a [u8]>,
    pub interactive: bool,
    pub timeout_ms: Option<u64>,
}

pub fn run_command(args: &[&str], cwd: &Path, opts: CommandOptions<'_>) -> Result<Vec<u8>, ShellError> {
    if args.is_empty() {
        return Err(ShellError::runtime("Empty command"));
    }

    let mut env_map: BTreeMap<String, String> = env::vars()
        .map(|(k, v)| {
            // Windows variable names ignore case, and PATH is usually spelled `Path`.
            (if cfg!(windows) { k.to_ascii_uppercase() } else { k }, v)
        })
        .collect();
    if opts.clear_git_env {
        env_map.retain(|k, _| !k.starts_with("GIT_"));
    }
    if let Some(overrides) = opts.env_overrides {
        for (k, v) in overrides {
            env_map.insert(k, v);
        }
    }
    let sanitized_path = sanitize_path_env(env_map.get("PATH").map(|s| s.as_str()));
    env_map.insert("PATH".to_string(), sanitized_path.clone());

    let bin = if is_path(args[0]) {
        PathBuf::from(args[0])
    } else {
        resolve_executable(args[0], Some(&sanitized_path)).unwrap_or_else(|| PathBuf::from(args[0]))
    };

    let mut cmd = Command::new(&bin);
    cmd.args(&args[1..]).current_dir(cwd).env_clear().envs(&env_map);

    if opts.interactive {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let status = cmd
            .status()
            .map_err(|e| ShellError::runtime(format!("{} failed to start: {e}", args[0])))?;
        if !status.success() {
            return Err(format_exit_error(args, status, b""));
        }
        return Ok(Vec::new());
    }

    cmd.stdin(if opts.input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| ShellError::runtime(format!("{} failed to start: {e}", args[0])))?;

    if let Some(input_bytes) = opts.input
        && let Some(mut stdin) = child.stdin.take() {
            let owned = input_bytes.to_vec();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&owned);
            });
        }

    // Drain stdout and stderr concurrently to avoid pipe deadlocks on large git cat-file batches.
    let stdout_handle = child.stdout.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });

    let timeout = Duration::from_millis(opts.timeout_ms.unwrap_or(180_000));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ShellError::runtime(format!(
                        "{} timed out after {}ms",
                        args.iter().take(2).copied().collect::<Vec<_>>().join(" "),
                        timeout.as_millis()
                    )));
                }
                let step = if start.elapsed() < Duration::from_millis(25) {
                    Duration::from_millis(1)
                } else {
                    Duration::from_millis(5)
                };
                std::thread::sleep(step);
            }
            Err(e) => return Err(ShellError::runtime(format!("{} wait failed: {e}", args[0]))),
        }
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if !status.success() {
        return Err(format_exit_error(args, status, &stderr_bytes));
    }
    Ok(stdout_bytes)
}

fn format_exit_error(args: &[&str], status: std::process::ExitStatus, stderr: &[u8]) -> ShellError {
    let label = args.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    let detail = if let Some(sig) = status.signal() {
        format!(" (signal {sig})")
    } else if let Some(code) = status.code() {
        format!(" (exit {code})")
    } else {
        String::new()
    };
    let err_str = String::from_utf8_lossy(stderr);
    let mut start = err_str.len().saturating_sub(1500);
    while !err_str.is_char_boundary(start) {
        start += 1;
    }
    let tail = &err_str[start..];
    let suffix = if tail.trim().is_empty() {
        String::new()
    } else {
        format!(": {tail}")
    };
    ShellError::runtime(format!("{label} failed{detail}{suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt as _;

    #[test]
    fn long_non_ascii_errors_are_cut_between_characters() {
        let status = std::process::ExitStatus::from_raw(1 << 8);
        let stderr = format!("{}x", "é".repeat(1000));
        let err = format_exit_error(&["git"], status, stderr.as_bytes()).to_string();
        assert!(err.ends_with("éx"));
    }
}
