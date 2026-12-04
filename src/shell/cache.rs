use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::paths::cache_dir;
use super::terminal::sanitize;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedCandidate {
    pub name: String,
    pub help: String,
}

fn candidate_path(kind: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = cache_dir()?;
    Some((
        dir.join(format!("candidates_{kind}.json")),
        dir.join(format!("candidates_{kind}.lock")),
    ))
}

pub fn read_candidates(kind: &str) -> Vec<CachedCandidate> {
    let Some((path, _)) = candidate_path(kind) else {
        return Vec::new();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn write_candidates(kind: &str, items: &[CachedCandidate]) {
    let Some((path, lock_path)) = candidate_path(kind) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(lock_file) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if lock_file.try_lock().is_ok() {
            break;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let sanitized: Vec<CachedCandidate> = items
        .iter()
        .map(|c| CachedCandidate {
            name: sanitize(&c.name).into_owned(),
            help: sanitize(&c.help).into_owned(),
        })
        .collect();
    if let Ok(json) = serde_json::to_string(&sanitized)
        && let Ok(mut tmp) = NamedTempFile::new_in(parent)
            && tmp.write_all(json.as_bytes()).is_ok() {
                let _ = tmp.persist(&path);
            }
}
