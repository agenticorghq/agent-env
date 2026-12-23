use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::error::ShellError;
use super::platform::{
    DirBuilderExt, EXACT_CHECKOUT, OpenOptionsExt, PermissionsExt, canonicalize, link_target,
    pid_alive, remove_file_or_link, rename_over, set_mode, symlink,
};

const MAX_BACKUPS: usize = 20;

static PRUNABLE_MANAGED_DIR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*/)*(?:\.agents/(?:skills|library|agents|plugins|\.local)|\.claude/(?:skills|agents)|\.codex/agents|\.agent-env/library|\.gemini/(?:config/skills|config/plugins|antigravity-cli/skills))/.+$").unwrap()
});

/// A path strictly inside a skill's own folder.
static INSIDE_SKILL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|/)(?:\.agents/(?:skills|library)|\.claude/skills|\.agents/\.local/skills/[^/]+)/[^/]+/.").unwrap()
});

type CleanupEntry = (u64, Box<dyn FnOnce() + Send>);

static CLEANUPS: LazyLock<Mutex<Vec<CleanupEntry>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
static NEXT_CLEANUP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct CleanupGuard(Option<u64>);

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        if let Some(id) = self.0.take()
            && let Ok(mut list) = CLEANUPS.lock() {
                list.retain(|(entry_id, _)| *entry_id != id);
            }
    }
}

pub fn register_process_cleanup(f: impl FnOnce() + Send + 'static) -> CleanupGuard {
    let id = NEXT_CLEANUP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut list) = CLEANUPS.lock() {
        list.push((id, Box::new(f)));
    }
    CleanupGuard(Some(id))
}

pub fn run_process_cleanups() {
    let funcs = if let Ok(mut list) = CLEANUPS.lock() {
        std::mem::take(&mut *list)
    } else {
        Vec::new()
    };
    for (_, f) in funcs.into_iter().rev() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    }
}

// --- Zero-dependency RFC 4648 base64 (exact parity with Buffer.toString("base64")) ---

const B64_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_CHARS[((n >> 18) & 63) as usize] as char);
        out.push(B64_CHARS[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_CHARS[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_CHARS[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(input: &str) -> Result<Vec<u8>, ShellError> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !bytes.len().is_multiple_of(4) {
        return Err(ShellError::runtime("Invalid base64 length"));
    }
    let val = |b: u8| -> Result<u32, ShellError> {
        match b {
            b'A'..=b'Z' => Ok((b - b'A') as u32),
            b'a'..=b'z' => Ok((b - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((b - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(ShellError::runtime("Invalid base64 character")),
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let c = if pad2 { 0 } else { val(chunk[2])? };
        let d = if pad3 { 0 } else { val(chunk[3])? };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad3 {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

pub fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = NEXT_CLEANUP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{nanos}-{seq}", std::process::id())
}

pub fn validate_relative(v: &str, allow_dot: bool) -> Result<(), ShellError> {
    if allow_dot && v == "." {
        return Ok(());
    }
    let ok = !v.is_empty()
        && !v.starts_with('/')
        && !v.contains('\\')
        && !(cfg!(windows) && v.contains(':'))
        && !v.bytes().any(|b| b <= 0x1f || b == 0x7f)
        && v.split('/')
            .all(|s| !s.is_empty() && s != "." && s != ".." && s != ".git");
    if !ok {
        return Err(ShellError::runtime(format!("Unsafe relative path: {v}")));
    }
    Ok(())
}

pub fn lstat(p: &Path) -> Result<Option<Metadata>, ShellError> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ShellError::Io(e)),
    }
}

pub fn resolve_realish(target: &Path) -> PathBuf {
    let abs = if target.is_absolute() {
        target.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(target)
    };
    if let Ok(canon) = canonicalize(&abs) {
        return canon;
    }
    match (abs.parent(), abs.file_name()) {
        (Some(parent), Some(name)) if parent != abs => resolve_realish(parent).join(name),
        _ => abs,
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    resolve_realish(a) == resolve_realish(b)
}

pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf, ShellError> {
    validate_relative(rel, false)?;
    let parts: Vec<&str> = rel.split('/').collect();
    let mut cur = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        cur.push(part);
        if let Some(st) = lstat(&cur)?
            && (!st.is_dir() || st.file_type().is_symlink()) {
                return Err(ShellError::runtime_with_help(
                    format!("Unsafe parent: {}", cur.display()),
                    "This is a link or a file, and AgentEnv only writes inside real directories. Move it out of the way and run the command again",
                ));
            }
    }
    Ok(root.join(rel))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SnapshotEntry {
    File { data: String, mode: u32 },
    Link { target: String },
}

pub type Snapshot = Option<SnapshotEntry>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    pub path: String,
    pub before: Snapshot,
    pub after: Snapshot,
}

pub fn file_snap(bytes: &[u8], mode: u32) -> Snapshot {
    Some(SnapshotEntry::File {
        data: b64_encode(bytes),
        mode,
    })
}

pub fn link_snap(target: impl Into<String>) -> Snapshot {
    Some(SnapshotEntry::Link {
        target: target.into(),
    })
}

pub fn snap_bytes(s: &Snapshot) -> Result<Vec<u8>, ShellError> {
    match s {
        Some(SnapshotEntry::File { data, .. }) => b64_decode(data),
        _ => Err(ShellError::runtime("Expected regular file")),
    }
}

pub fn snap_text(s: &Snapshot) -> Result<String, ShellError> {
    let bytes = snap_bytes(s)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether a parent of this path is a regular file, so that nothing can exist at the path.
pub fn below_file(root: &Path, rel: &str) -> Result<bool, ShellError> {
    validate_relative(rel, false)?;
    for (end, _) in rel.match_indices('/') {
        let parent = &rel[..end];
        match lstat(&root.join(parent))? {
            Some(st) if st.is_file() => return Ok(true),
            Some(st) if st.is_dir() => {}
            // Links count only inside a skill, where one can stand in for a file. Any other link in
            // a managed path is unsafe, which is for `safe_path` to report.
            Some(st) if st.file_type().is_symlink() => return Ok(INSIDE_SKILL_RE.is_match(parent)),
            _ => return Ok(false),
        }
    }
    Ok(false)
}

/// Like `snapshot`, but a folder that these operations fill or empty counts as no file: a file and a
/// folder of the same name replace each other in a transaction.
fn snapshot_among(root: &Path, rel: &str, ops: &[Op]) -> Result<Snapshot, ShellError> {
    let inside = format!("{rel}/");
    if ops.iter().any(|o| o.path.starts_with(&inside))
        && !below_file(root, rel)?
        && Move::is_directory(root, rel)?
    {
        return Ok(None);
    }
    snapshot(root, rel)
}

pub fn snapshot(root: &Path, rel: &str) -> Result<Snapshot, ShellError> {
    if below_file(root, rel)? {
        return Ok(None);
    }
    let p = safe_path(root, rel)?;
    let Some(st) = lstat(&p)? else {
        return Ok(None);
    };
    if st.file_type().is_symlink() {
        return Ok(Some(SnapshotEntry::Link {
            target: link_target(&p)?,
        }));
    }
    if !st.is_file() {
        return Err(ShellError::runtime(format!(
            "Refusing to replace non-file: {}",
            p.display()
        )));
    }
    let bytes = fs::read(&p)?;
    Ok(Some(SnapshotEntry::File {
        data: b64_encode(&bytes),
        mode: st.permissions().mode() & 0o777,
    }))
}

pub fn fingerprint(s: &Snapshot) -> Option<String> {
    match s {
        None => None,
        Some(SnapshotEntry::Link { target }) => Some(sha256_hex(format!("link\0{target}").as_bytes())),
        Some(SnapshotEntry::File { data, mode }) => {
            Some(sha256_hex(format!("file\0{mode}\0{data}").as_bytes()))
        }
    }
}

fn without_mode(s: &Snapshot) -> Snapshot {
    match s {
        Some(SnapshotEntry::File { data, .. }) => Some(SnapshotEntry::File {
            data: data.clone(),
            mode: 0,
        }),
        other => other.clone(),
    }
}

pub fn same_snap(a: &Snapshot, b: &Snapshot) -> bool {
    if EXACT_CHECKOUT {
        fingerprint(a) == fingerprint(b)
    } else {
        without_mode(a) == without_mode(b)
    }
}

pub fn parse_json_file<T: serde::de::DeserializeOwned>(
    raw: &str,
    label: &str,
) -> Result<T, ShellError> {
    serde_json::from_str(raw)
        .map_err(|e| ShellError::runtime(format!("Invalid JSON in {label}: {e}")))
}

pub fn read_json_or<T: serde::de::DeserializeOwned>(
    root: &Path,
    rel: &str,
    fallback: T,
) -> Result<T, ShellError> {
    let p = safe_path(root, rel)?;
    let Some(st) = lstat(&p)? else {
        return Ok(fallback);
    };
    if !st.is_file() || st.file_type().is_symlink() {
        return Err(ShellError::runtime(format!(
            "Not a regular JSON file: {}",
            p.display()
        )));
    }
    let raw = fs::read_to_string(&p)?;
    parse_json_file(&raw, &p.display().to_string())
}

fn mkdir_p(dir: &Path, mode: Option<u32>) -> Result<(), ShellError> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    if let Some(m) = mode {
        b.mode(m);
    }
    b.create(dir).map_err(ShellError::from)
}

pub fn write_file_atomic(
    root: &Path,
    rel: &str,
    data: &[u8],
    mode: u32,
    dir_mode: Option<u32>,
) -> Result<(), ShellError> {
    let p = safe_path(root, rel)?;
    if let Some(parent) = p.parent() {
        mkdir_p(parent, dir_mode)?;
    }
    safe_path(root, rel)?;
    let parent = p.parent().unwrap_or(root);
    let tmp = parent.join(format!(".agent-env-{}", unique_suffix()));
    let write_res = (|| -> Result<(), ShellError> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        set_mode(&f, mode)?;
        f.sync_data()?;
        drop(f);
        rename_over(&tmp, &p)?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

fn prune_empty_managed_parents(root: &Path, rel: &str) -> Result<(), ShellError> {
    let mut cur = match rel.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => return Ok(()),
    };
    while !cur.is_empty() && cur != "." && PRUNABLE_MANAGED_DIR_RE.is_match(&cur) {
        let abs = safe_path(root, &cur)?;
        let Some(st) = lstat(&abs)? else { break };
        if !st.is_dir() || st.file_type().is_symlink() {
            break;
        }
        let mut entries = fs::read_dir(&abs)?;
        if entries.next().is_some() {
            break;
        }
        match fs::remove_dir(&abs) {
            Ok(()) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::DirectoryNotEmpty
                        | io::ErrorKind::AlreadyExists
                        | io::ErrorKind::NotFound
                ) =>
            {
                break;
            }
            Err(e) => return Err(ShellError::from(e)),
        }
        cur = match cur.rsplit_once('/') {
            Some((dir, _)) => dir.to_string(),
            None => break,
        };
    }
    Ok(())
}

pub fn replace(
    root: &Path,
    rel: &str,
    snap: &Snapshot,
    dir_mode: Option<u32>,
) -> Result<(), ShellError> {
    let p = safe_path(root, rel)?;
    match snap {
        None => {
            if lstat(&p)?.is_some() {
                remove_file_or_link(&p)?;
            }
            prune_empty_managed_parents(root, rel)?;
            Ok(())
        }
        Some(SnapshotEntry::File { data, mode }) => {
            let bytes = b64_decode(data)?;
            write_file_atomic(root, rel, &bytes, *mode, dir_mode)
        }
        Some(SnapshotEntry::Link { target }) => {
            if let Some(parent) = p.parent() {
                mkdir_p(parent, dir_mode)?;
            }
            safe_path(root, rel)?;
            let parent = p.parent().unwrap_or(root);
            let tmp = parent.join(format!(".agent-env-{}", unique_suffix()));
            let res = (|| -> Result<(), ShellError> {
                symlink(target, &tmp)?;
                rename_over(&tmp, &p)?;
                Ok(())
            })();
            if res.is_err() {
                let _ = remove_file_or_link(&tmp);
            }
            res
        }
    }
}

pub fn format_json_pretty<T: Serialize>(value: &T) -> Result<String, ShellError> {
    let mut s = serde_json::to_string_pretty(value)
        .map_err(|e| ShellError::runtime(format!("JSON serialization failed: {e}")))?;
    s.push('\n');
    Ok(s)
}

pub fn private_json<T: Serialize>(root: &Path, rel: &str, value: &T) -> Result<(), ShellError> {
    let raw = format_json_pretty(value)?;
    replace(root, rel, &file_snap(raw.as_bytes(), 0o600), Some(0o700))
}

pub fn ensure_dir(root: &Path, rel: &str) -> Result<(), ShellError> {
    let p = safe_path(root, rel)?;
    if let Some(st) = lstat(&p)?
        && (!st.is_dir() || st.file_type().is_symlink()) {
            return Err(ShellError::runtime(format!(
                "Unsafe state directory: {}",
                p.display()
            )));
        }
    mkdir_p(&p, Some(0o700))
}

pub fn check_pending(root: &Path, state: &str) -> Result<(), ShellError> {
    let p = safe_path(root, &format!("{state}/pending.json"))?;
    if lstat(&p)?.is_some() {
        return Err(ShellError::runtime(
            "Pending file transaction; run agent-env recover (or agent-env machine recover)",
        ));
    }
    Ok(())
}

pub fn describe_pid_file(pid_path: &Path) -> String {
    let Ok(Some(st)) = lstat(pid_path) else {
        return "no PID recorded".to_string();
    };
    if !st.is_file() {
        return "no PID recorded".to_string();
    }
    let raw = match fs::read_to_string(pid_path) {
        Ok(s) => s.trim().to_string(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return "lock released concurrently".to_string();
        }
        Err(_) => return "unreadable PID".to_string(),
    };
    match raw.parse::<i32>() {
        Ok(pid) if pid > 0 => {
            match pid_alive(pid) {
                Some(true) => format!("PID {pid} appears active"),
                Some(false) => format!("PID {pid} is not running (likely stale)"),
                None => format!("PID {pid}"),
            }
        }
        _ => format!("unreadable PID '{raw}'"),
    }
}

pub fn with_lock<T>(
    root: &Path,
    state: &str,
    f: impl FnOnce() -> Result<T, ShellError>,
) -> Result<T, ShellError> {
    ensure_dir(root, state)?;
    let dir = safe_path(root, &format!("{state}/lock"))?;
    let mut b = fs::DirBuilder::new();
    b.mode(0o700);
    match b.create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(ShellError::runtime(format!(
                "AgentEnv lock exists: {} ({}). Verify no process is active before removing a stale lock.",
                dir.display(),
                describe_pid_file(&dir.join("pid"))
            )));
        }
        Err(e) => return Err(ShellError::from(e)),
    }

    let pid_file = dir.join("pid");
    let cleanup_dir = dir.clone();
    let cleanup_pid = pid_file.clone();
    let _guard = register_process_cleanup(move || {
        let _ = fs::remove_file(&cleanup_pid);
        let _ = fs::remove_dir(&cleanup_dir);
    });

    let res = (|| -> Result<T, ShellError> {
        let mut pf = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&pid_file)?;
        write!(pf, "{}", std::process::id())?;
        drop(pf);
        f()
    })();

    let _ = fs::remove_file(&pid_file);
    let _ = fs::remove_dir(&dir);
    res
}

pub fn assert_snapshots(
    root: &Path,
    observations: &BTreeMap<String, Snapshot>,
) -> Result<(), ShellError> {
    assert_snapshots_among(root, observations, &[])
}

fn assert_snapshots_among(
    root: &Path,
    observations: &BTreeMap<String, Snapshot>,
    ops: &[Op],
) -> Result<(), ShellError> {
    for (p, expected) in observations {
        if !same_snap(&snapshot_among(root, p, ops)?, expected) {
            return Err(ShellError::runtime(format!(
                "Changed since observation; retry without overwriting edits: {p}"
            )));
        }
    }
    Ok(())
}

fn prune_backups(root: &Path, state: &str) -> Result<(), ShellError> {
    let dir = safe_path(root, &format!("{state}/backups"))?;
    let Some(st) = lstat(&dir)? else {
        return Ok(());
    };
    if !st.is_dir() || st.file_type().is_symlink() {
        return Ok(());
    }
    let mut entries: Vec<(PathBuf, SystemTime)> = Vec::new();
    for item in fs::read_dir(&dir)? {
        let entry = item?;
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".json") {
            continue;
        }
        let full = entry.path();
        if let Some(meta) = lstat(&full)?
            && meta.is_file() {
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                entries.push((full, mtime));
            }
    }
    entries.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (stale, _) in entries.into_iter().skip(MAX_BACKUPS) {
        let _ = fs::remove_file(stale);
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct PendingJournal {
    schema: u32,
    root: String,
    operations: Vec<Op>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    moves: Vec<Move>,
}

/// A directory that has to leave its place before the operations run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub from: String,
    pub to: String,
}

impl Move {
    fn is_directory(root: &Path, rel: &str) -> Result<bool, ShellError> {
        Ok(lstat(&safe_path(root, rel)?)?.is_some_and(|m| m.is_dir()))
    }

    fn run(&self, root: &Path) -> Result<(), ShellError> {
        if !Self::is_directory(root, &self.from)? {
            return Err(ShellError::runtime(format!("Concurrent edit: {}", self.from)));
        }
        let target = safe_path(root, &self.to)?;
        if let Some(parent) = target.parent() {
            mkdir_p(parent, Some(0o700))?;
        }
        fs::rename(safe_path(root, &self.from)?, target)?;
        Ok(())
    }

    fn undo(&self, root: &Path) -> Result<(), ShellError> {
        let original = safe_path(root, &self.from)?;
        if lstat(&original)?.is_some() || !Self::is_directory(root, &self.to)? {
            return Ok(());
        }
        if let Some(parent) = original.parent() {
            mkdir_p(parent, None)?;
        }
        fs::rename(safe_path(root, &self.to)?, original)?;
        Ok(())
    }
}

pub fn transaction(
    root: &Path,
    state: &str,
    ops: &[Op],
    observations: &BTreeMap<String, Snapshot>,
    verify: impl FnOnce() -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    transaction_with_moves(root, state, ops, &[], observations, verify)
}

pub fn transaction_with_moves(
    root: &Path,
    state: &str,
    ops: &[Op],
    moves: &[Move],
    observations: &BTreeMap<String, Snapshot>,
    verify: impl FnOnce() -> Result<(), ShellError>,
) -> Result<(), ShellError> {
    assert_snapshots(root, observations)?;
    check_pending(root, state)?;
    for o in ops.iter().filter(|o| !moves.iter().any(|m| m.from == o.path)) {
        if !same_snap(&snapshot_among(root, &o.path, ops)?, &o.before) {
            return Err(ShellError::runtime(format!(
                "Changed since planning: {}",
                o.path
            )));
        }
    }
    let changes: Vec<Op> = ops
        .iter()
        .filter(|o| !same_snap(&o.before, &o.after))
        .cloned()
        .collect();
    if changes.is_empty() && moves.is_empty() {
        return verify();
    }
    let unique_paths: BTreeSet<&str> = changes.iter().map(|o| o.path.as_str()).collect();
    if unique_paths.len() != changes.len() {
        return Err(ShellError::runtime("Duplicate transaction paths"));
    }

    let pending_rel = format!("{state}/pending.json");
    private_json(
        root,
        &pending_rel,
        &PendingJournal {
            schema: 1,
            root: root.to_string_lossy().into_owned(),
            operations: changes.clone(),
            moves: moves.to_vec(),
        },
    )?;

    let apply_res = (|| -> Result<(), ShellError> {
        for m in moves {
            m.run(root)?;
        }
        for o in &changes {
            if !same_snap(&snapshot_among(root, &o.path, ops)?, &o.before) {
                return Err(ShellError::runtime(format!("Concurrent edit: {}", o.path)));
            }
            replace(root, &o.path, &o.after, None)?;
            if !same_snap(&snapshot_among(root, &o.path, ops)?, &o.after) {
                return Err(ShellError::runtime(format!(
                    "Verification failed: {}",
                    o.path
                )));
            }
        }
        for o in &changes {
            if !same_snap(&snapshot_among(root, &o.path, ops)?, &o.after) {
                return Err(ShellError::runtime(format!(
                    "Changed during apply: {}",
                    o.path
                )));
            }
        }
        let mut final_expected = observations.clone();
        final_expected.retain(|p, _| !ops.iter().any(|o| o.path == *p));
        assert_snapshots_among(root, &final_expected, ops)?;
        for o in ops {
            if !same_snap(&snapshot_among(root, &o.path, ops)?, &o.after) {
                return Err(ShellError::runtime(format!("Changed during apply: {}", o.path)));
            }
        }
        verify()
    })();

    if let Err(err) = apply_res {
        let msg = err.to_string();
        return match recover(root, state) {
            Ok(()) => Err(ShellError::Runtime {
                message: format!("{msg}; file transaction rolled back"),
                help: match err {
                    ShellError::Runtime { help, .. } => help,
                    _ => None,
                },
            }),
            Err(rec) => Err(ShellError::runtime(format!(
                "{msg}; rollback blocked: {rec}; preserve the pending journal"
            ))),
        };
    }

    ensure_dir(root, &format!("{state}/backups"))?;
    fs::rename(
        safe_path(root, &pending_rel)?,
        safe_path(root, &format!("{state}/backups/{}.json", unique_suffix()))?,
    )?;
    prune_backups(root, state)?;
    Ok(())
}

pub fn recover(root: &Path, state: &str) -> Result<(), ShellError> {
    let pending_rel = format!("{state}/pending.json");
    let raw: Option<PendingJournal> = read_json_or(root, &pending_rel, None)?;
    let Some(journal) = raw else {
        return Err(ShellError::runtime("No matching pending transaction"));
    };
    if journal.schema != 1 || !same_path(Path::new(&journal.root), root) {
        return Err(ShellError::runtime("No matching pending transaction"));
    }
    for o in &journal.operations {
        validate_relative(&o.path, false)?;
        if let Some(SnapshotEntry::File { mode, .. }) = &o.before
            && *mode > 0o777 {
                return Err(ShellError::runtime("Invalid pending transaction operation record"));
            }
        if let Some(SnapshotEntry::File { mode, .. }) = &o.after
            && *mode > 0o777 {
                return Err(ShellError::runtime("Invalid pending transaction operation record"));
            }
    }

    for m in &journal.moves {
        validate_relative(&m.from, false)?;
        validate_relative(&m.to, false)?;
    }

    let mut blocked: Vec<Op> = Vec::new();
    let mut revertible: Vec<Op> = Vec::new();
    for o in &journal.operations {
        // The directory never left, so nothing was written in its place.
        if journal.moves.iter().any(|m| m.from == o.path) && Move::is_directory(root, &o.path)?
        {
            continue;
        }
        let actual = match snapshot_among(root, &o.path, &journal.operations) {
            Ok(s) => s,
            Err(_) => {
                blocked.push(o.clone());
                continue;
            }
        };
        if same_snap(&actual, &o.after) {
            revertible.push(o.clone());
        } else if !same_snap(&actual, &o.before) {
            blocked.push(o.clone());
        }
    }

    let mut reverted = 0usize;
    for o in revertible.iter().rev() {
        if same_snap(&snapshot_among(root, &o.path, &journal.operations)?, &o.after) {
            replace(root, &o.path, &o.before, None)?;
            reverted += 1;
        }
    }

    for m in journal.moves.iter().rev() {
        m.undo(root)?;
    }

    if !blocked.is_empty() {
        let paths = blocked
            .iter()
            .map(|o| o.path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        private_json(
            root,
            &pending_rel,
            &PendingJournal {
                schema: 1,
                root: root.to_string_lossy().into_owned(),
                operations: blocked,
                moves: journal.moves,
            },
        )?;
        let suffix = if reverted > 0 {
            format!(" (reverted {reverted} safe operation(s); remaining external edits preserved)")
        } else {
            String::new()
        };
        return Err(ShellError::runtime(format!(
            "External edit blocks recovery: {paths}{suffix}"
        )));
    }

    ensure_dir(root, &format!("{state}/backups"))?;
    fs::rename(
        safe_path(root, &pending_rel)?,
        safe_path(
            root,
            &format!("{state}/backups/{}-recovered.json", unique_suffix()),
        )?,
    )?;
    prune_backups(root, state)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        for sample in [b"".as_slice(), b"a", b"ab", b"abc", b"hello world!\x00\xff"] {
            let enc = b64_encode(sample);
            assert_eq!(b64_decode(&enc).unwrap(), sample);
        }
    }
}
