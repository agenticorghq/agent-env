use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, available, run_command};
use crate::shell::fs_tx::{
    lstat, private_json, read_json_or, register_process_cleanup, replace, safe_path, sha256_hex,
    with_lock, write_file_atomic,
};

const BINARY_PATH: &str = ".local/bin/agent-env";
const PREVIOUS_PATH: &str = ".local/bin/agent-env.previous";
const UPDATE_STATE: &str = ".agent-env/.state/updater";
const JOURNAL_PATH: &str = ".agent-env/.state/updater/pending.json";
const LAST_PATH: &str = ".agent-env/.state/updater/last.json";
const RELEASE_REPO: &str = "agenticorghq/agent-env";

pub static RELEASE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:v\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?|agent-env-(?:[0-9a-f]{40}|[0-9a-f]{64}))$")
        .unwrap()
});
static HEX64_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static VERSION_IDENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^agent-env\s+\S+").unwrap());

#[derive(Debug, Clone, Default)]
pub struct ActivationMetadata {
    pub channel: Option<String>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRecord {
    schema: u32,
    candidate_hash: String,
    previous_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
}

struct BinaryMeta {
    hash: String,
    mode: u32,
}

pub fn hash_file(file_path: &Path) -> Result<String, ShellError> {
    let mut f = File::open(file_path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn inspect_binary(root: &Path, rel: &str, label: &str) -> Result<Option<BinaryMeta>, ShellError> {
    let p = safe_path(root, rel)?;
    let Some(st) = lstat(&p)? else {
        return Ok(None);
    };
    if !st.is_file() || st.file_type().is_symlink() {
        return Err(ShellError::runtime(label));
    }
    Ok(Some(BinaryMeta {
        hash: hash_file(&p)?,
        mode: st.permissions().mode() & 0o777,
    }))
}

fn unique_tag() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{seq}", std::process::id())
}

fn copy_file_atomic(
    src_abs: &Path,
    root: &Path,
    to_rel: &str,
    mode_override: Option<u32>,
) -> Result<(), ShellError> {
    let dst = safe_path(root, to_rel)?;
    let src_stat = lstat(src_abs)?;
    let Some(st) = src_stat else {
        return Err(ShellError::runtime(format!(
            "Unsafe binary source: {}",
            src_abs.display()
        )));
    };
    if !st.is_file() || st.file_type().is_symlink() {
        return Err(ShellError::runtime(format!(
            "Unsafe binary source: {}",
            src_abs.display()
        )));
    }
    let target_mode = mode_override.unwrap_or(st.permissions().mode() & 0o777);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    safe_path(root, to_rel)?;
    let tmp = dst
        .parent()
        .unwrap_or(root)
        .join(format!(".agent-env-bin-{}", unique_tag()));
    let res = (|| -> Result<(), ShellError> {
        let mut src = File::open(src_abs)?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        std::io::copy(&mut src, &mut out)?;
        out.sync_all()?;
        out.set_permissions(fs::Permissions::from_mode(target_mode))?;
        drop(out);
        fs::rename(&tmp, &dst)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn probe_executable(binary: &Path, root: &Path) -> Result<(), ShellError> {
    let bin_str = binary.to_string_lossy().into_owned();
    let ver_out = run_command(
        &[&bin_str, "version"],
        root,
        CommandOptions {
            timeout_ms: Some(30_000),
            ..Default::default()
        },
    )?;
    let version = String::from_utf8_lossy(&ver_out).trim().to_string();
    if !VERSION_IDENT_RE.is_match(&version) {
        return Err(ShellError::runtime(
            "Candidate did not identify itself as agent-env",
        ));
    }
    let help_out = run_command(
        &[&bin_str, "--help"],
        root,
        CommandOptions {
            timeout_ms: Some(30_000),
            ..Default::default()
        },
    )?;
    let help = String::from_utf8_lossy(&help_out);
    if !help.contains("agent-env") || !help.contains("apply") {
        return Err(ShellError::runtime(
            "Candidate failed its basic CLI startup check",
        ));
    }
    Ok(())
}

fn finish_interrupted<F>(root: &Path, probe: &F) -> Result<(), ShellError>
where
    F: Fn(&Path, &Path) -> Result<(), ShellError>,
{
    let raw: Option<Value> = read_json_or(root, JOURNAL_PATH, None)?;
    let Some(val) = raw else {
        return Ok(());
    };
    let obj = val
        .as_object()
        .ok_or_else(|| ShellError::runtime("Invalid update recovery journal"))?;
    let schema_ok = obj.get("schema").and_then(|v| v.as_u64()) == Some(1);
    let cand_hash = obj
        .get("candidateHash")
        .and_then(|v| v.as_str())
        .filter(|h| HEX64_RE.is_match(h));
    let prev_hash_ok = match obj.get("previousHash") {
        Some(Value::Null) => true,
        Some(Value::String(s)) => HEX64_RE.is_match(s),
        _ => false,
    };
    if !schema_ok || cand_hash.is_none() || !prev_hash_ok {
        return Err(ShellError::runtime("Invalid update recovery journal"));
    }
    let j: UpdateRecord = serde_json::from_value(val)
        .map_err(|_| ShellError::runtime("Invalid update recovery journal"))?;

    let active = inspect_binary(root, BINARY_PATH, "Unsafe active executable during recovery")?;
    let backup = inspect_binary(root, PREVIOUS_PATH, "Unsafe backup executable during recovery")?;
    let current_hash = active.as_ref().map(|b| b.hash.as_str());

    if current_hash != Some(j.candidate_hash.as_str())
        && current_hash != j.previous_hash.as_deref()
    {
        return Err(ShellError::runtime(
            "Executable changed outside AgentEnv; update recovery blocked",
        ));
    }

    if current_hash == Some(j.candidate_hash.as_str()) {
        if let Err(err) = probe(&safe_path(root, BINARY_PATH)?, root) {
            let backup_valid = match &j.previous_hash {
                None => true,
                Some(ph) => backup.as_ref().is_some_and(|b| b.hash == *ph),
            };
            if !backup_valid {
                return Err(ShellError::runtime(
                    "Candidate startup failed and a verified previous executable is unavailable",
                ));
            }
            if j.previous_hash.is_none() {
                replace(root, BINARY_PATH, &None, None)?;
            } else {
                copy_file_atomic(&safe_path(root, PREVIOUS_PATH)?, root, BINARY_PATH, None)?;
            }
            replace(root, JOURNAL_PATH, &None, None)?;
            return Err(err);
        }
        let channel = j
            .channel
            .filter(|c| c == "stable" || c == "preview");
        let tag = j.tag.filter(|t| RELEASE_TAG_RE.is_match(t));
        private_json(
            root,
            LAST_PATH,
            &UpdateRecord {
                schema: 1,
                candidate_hash: j.candidate_hash,
                previous_hash: j.previous_hash,
                channel,
                tag,
            },
        )?;
    }

    replace(root, JOURNAL_PATH, &None, None)?;
    Ok(())
}

fn sync_activation_metadata(
    root: &Path,
    expected_hash: &str,
    meta: Option<&ActivationMetadata>,
) -> Result<(), ShellError> {
    let Some(m) = meta else { return Ok(()) };
    if m.channel.is_none() && m.tag.is_none() {
        return Ok(());
    }
    let existing: Option<UpdateRecord> = read_json_or(root, LAST_PATH, None)?;
    if let Some(mut ex) = existing
        && ex.schema == 1 && ex.candidate_hash == expected_hash {
            let next_channel = m.channel.clone().or_else(|| ex.channel.clone());
            let next_tag = m.tag.clone().or_else(|| ex.tag.clone());
            if ex.channel != next_channel || ex.tag != next_tag {
                ex.channel = next_channel;
                ex.tag = next_tag;
                private_json(root, LAST_PATH, &ex)?;
            }
        }
    Ok(())
}

fn activate_staged<W, F>(
    root: &Path,
    expected_hash: &str,
    stage_writer: W,
    probe: &F,
    meta: Option<&ActivationMetadata>,
) -> Result<bool, ShellError>
where
    W: FnOnce(&str) -> Result<(), ShellError>,
    F: Fn(&Path, &Path) -> Result<(), ShellError>,
{
    with_lock(root, UPDATE_STATE, || {
        finish_interrupted(root, probe)?;
        let before = inspect_binary(root, BINARY_PATH, "Refusing an unsafe executable destination")?;
        if let Some(ref b) = before
            && b.hash == expected_hash && (b.mode & 0o100 != 0)
                && probe(&safe_path(root, BINARY_PATH)?, root).is_ok() {
                    sync_activation_metadata(root, expected_hash, meta)?;
                    return Ok(false);
                }

        let stage = format!(".local/bin/.agent-env-candidate-{}", unique_tag());
        let res = (|| -> Result<bool, ShellError> {
            stage_writer(&stage)?;
            let stage_abs = safe_path(root, &stage)?;
            if hash_file(&stage_abs)? != expected_hash {
                return Err(ShellError::runtime("Staged candidate checksum mismatch"));
            }
            probe(&stage_abs, root)?;
            let current =
                inspect_binary(root, BINARY_PATH, "Refusing an unsafe executable destination")?;
            if current.as_ref().map(|c| (&c.hash, c.mode))
                != before.as_ref().map(|b| (&b.hash, b.mode))
            {
                return Err(ShellError::runtime(
                    "Executable changed while validating update",
                ));
            }
            if let Some(ref b) = before {
                copy_file_atomic(
                    &safe_path(root, BINARY_PATH)?,
                    root,
                    PREVIOUS_PATH,
                    Some(b.mode),
                )?;
            }
            let rec = UpdateRecord {
                schema: 1,
                candidate_hash: expected_hash.to_string(),
                previous_hash: before.as_ref().map(|b| b.hash.clone()),
                channel: meta.and_then(|m| m.channel.clone()),
                tag: meta.and_then(|m| m.tag.clone()),
            };
            private_json(root, JOURNAL_PATH, &rec)?;
            fs::rename(&stage_abs, safe_path(root, BINARY_PATH)?)?;
            if let Err(err) = probe(&safe_path(root, BINARY_PATH)?, root) {
                let restored = match before {
                    Some(ref b) => safe_path(root, PREVIOUS_PATH)
                        .and_then(|prev| copy_file_atomic(&prev, root, BINARY_PATH, Some(b.mode))),
                    None => replace(root, BINARY_PATH, &None, None),
                };
                // The journal must outlive a failed restore so that the next run can recover.
                if let Err(restore_err) = restored {
                    return Err(ShellError::runtime(format!(
                        "{err}; restoring the previous executable failed: {restore_err}"
                    )));
                }
                let _ = replace(root, JOURNAL_PATH, &None, None);
                return Err(err);
            }
            private_json(root, LAST_PATH, &rec)?;
            replace(root, JOURNAL_PATH, &None, None)?;
            Ok(true)
        })();
        if let Ok(stage_abs) = safe_path(root, &stage)
            && lstat(&stage_abs).ok().flatten().is_some() {
                let _ = replace(root, &stage, &None, None);
            }
        res
    })
}

pub fn activate_candidate_file<F>(
    root: &Path,
    source_path: &Path,
    expected_hash: &str,
    probe: F,
    meta: Option<&ActivationMetadata>,
) -> Result<bool, ShellError>
where
    F: Fn(&Path, &Path) -> Result<(), ShellError>,
{
    let real_src = fs::canonicalize(source_path)?;
    if !HEX64_RE.is_match(expected_hash) || hash_file(&real_src)? != expected_hash {
        return Err(ShellError::runtime("Release checksum mismatch"));
    }
    activate_staged(
        root,
        expected_hash,
        |stage| copy_file_atomic(&real_src, root, stage, Some(0o755)),
        &probe,
        meta,
    )
}

pub fn activate_candidate_bytes<F>(
    root: &Path,
    bytes: &[u8],
    expected_hash: &str,
    probe: F,
) -> Result<bool, ShellError>
where
    F: Fn(&Path, &Path) -> Result<(), ShellError>,
{
    if !HEX64_RE.is_match(expected_hash) || sha256_hex(bytes) != expected_hash {
        return Err(ShellError::runtime("Release checksum mismatch"));
    }
    activate_staged(
        root,
        expected_hash,
        |stage| write_file_atomic(root, stage, bytes, 0o755, None),
        &probe,
        None,
    )
}

pub fn restore_previous<F>(root: &Path, probe: F) -> Result<(), ShellError>
where
    F: Fn(&Path, &Path) -> Result<(), ShellError>,
{
    with_lock(root, UPDATE_STATE, || {
        finish_interrupted(root, &probe)?;
        let last: Option<UpdateRecord> = read_json_or(root, LAST_PATH, None)?;
        let Some(rec) = last.filter(|r| r.schema == 1) else {
            return Err(ShellError::runtime(
                "No previous executable activation metadata found",
            ));
        };
        let Some(ref prev_hash) = rec.previous_hash.filter(|h| HEX64_RE.is_match(h)) else {
            return Err(ShellError::runtime(
                "No previous executable backup exists to roll back to",
            ));
        };
        let active = inspect_binary(root, BINARY_PATH, "Unsafe active executable during rollback")?;
        let backup = inspect_binary(root, PREVIOUS_PATH, "Unsafe backup executable during rollback")?;
        let hashes_ok = active
            .as_ref()
            .is_some_and(|a| a.hash == rec.candidate_hash)
            && backup.as_ref().is_some_and(|b| b.hash == *prev_hash);
        if !hashes_ok {
            return Err(ShellError::runtime(
                "Cannot safely restore the previous executable (active or backup hash mismatch)",
            ));
        }
        let backup_meta = backup.unwrap();
        probe(&safe_path(root, PREVIOUS_PATH)?, root)?;
        copy_file_atomic(
            &safe_path(root, PREVIOUS_PATH)?,
            root,
            BINARY_PATH,
            Some(backup_meta.mode),
        )?;
        private_json(
            root,
            LAST_PATH,
            &UpdateRecord {
                schema: 1,
                candidate_hash: prev_hash.clone(),
                previous_hash: None,
                channel: None,
                tag: None,
            },
        )?;
        Ok(())
    })
}

pub fn target_name() -> Result<String, ShellError> {
    let platform = match env::consts::OS {
        "macos" => "darwin",
        "linux" => "linux",
        _ => return Err(ShellError::runtime("Unsupported release platform")),
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return Err(ShellError::runtime("Unsupported release platform")),
    };
    Ok(format!("agent-env-{platform}-{arch}"))
}

pub fn resolve_channel(
    preview_flag: bool,
    raw_channel: Option<&str>,
) -> Result<&'static str, ShellError> {
    if let Some(raw) = raw_channel
        && !raw.is_empty() && raw != "stable" && raw != "preview" {
            return Err(ShellError::runtime(format!(
                "Invalid AGENT_ENV_CHANNEL '{raw}'; expected 'stable' or 'preview'"
            )));
        }
    if preview_flag || raw_channel == Some("preview") {
        Ok("preview")
    } else {
        Ok("stable")
    }
}

fn pick_release_tag(raw_json: &str, include_preview: bool) -> String {
    let Ok(parsed) = serde_json::from_str::<Value>(raw_json) else {
        return String::new();
    };
    let items: Vec<&Value> = match &parsed {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![&parsed],
        _ => return String::new(),
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("draft").and_then(|v| v.as_bool()) != Some(false) {
            continue;
        }
        if !include_preview && obj.get("prerelease").and_then(|v| v.as_bool()) != Some(false) {
            continue;
        }
        if let Some(tag) = obj.get("tag_name").and_then(|v| v.as_str())
            && RELEASE_TAG_RE.is_match(tag) {
                return tag.to_string();
            }
    }
    String::new()
}

fn write_curl_api_config(tmp_dir: &Path) -> Result<String, ShellError> {
    let cfg_path = tmp_dir.join("api.cfg");
    let mut lines = vec![
        "header = \"Accept: application/vnd.github+json\"".to_string(),
        "header = \"X-GitHub-Api-Version: 2022-11-28\"".to_string(),
        "header = \"User-Agent: agent-env-updater\"".to_string(),
    ];
    let token = env::var("GITHUB_TOKEN")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| env::var("GH_TOKEN").ok().filter(|s| !s.is_empty()));
    if let Some(tok) = token
        && !tok.contains('\r') && !tok.contains('\n') && !tok.contains('"') && !tok.contains('\\') {
            lines.push(format!("header = \"Authorization: Bearer {tok}\""));
        }
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&cfg_path)?;
    use std::io::Write;
    f.write_all(format!("{}\n", lines.join("\n")).as_bytes())?;
    Ok(cfg_path.to_string_lossy().into_owned())
}

pub fn refresh_installed(
    root: &Path,
    include_preview: bool,
    current_exec: &Path,
    notices: &mut Vec<String>,
) -> Result<bool, ShellError> {
    let bin = root.join(BINARY_PATH);
    let Some(st) = lstat(&bin)? else {
        return Ok(false);
    };
    if !st.is_file() || st.file_type().is_symlink() {
        return Ok(false);
    }
    let real_cur = fs::canonicalize(current_exec)?;
    let real_bin = fs::canonicalize(&bin)?;
    if real_cur != real_bin {
        return Ok(false);
    }
    if !available("curl") {
        return Err(ShellError::runtime(
            "curl is required for release updates; use agent-env machine apply --no-refresh for offline application",
        ));
    }

    let tmp = tempfile::Builder::new()
        .prefix("agent-env-release-")
        .tempdir()
        .map_err(ShellError::from)?
        .keep();
    let tmp_cleanup_dir = tmp.clone();
    let _cleanup = register_process_cleanup(move || {
        let _ = fs::remove_dir_all(tmp_cleanup_dir);
    });

    let res = (|| -> Result<bool, ShellError> {
        let name = target_name()?;
        let channel = if include_preview { "preview" } else { "stable" };
        let api_cfg = write_curl_api_config(&tmp)?;
        let mut tag = String::new();
        if !include_preview {
            let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases/latest");
            if let Ok(out) = run_command(
                &[
                    "curl", "--proto", "=https", "--tlsv1.2", "-fsSL", "-K", &api_cfg, &url,
                ],
                root,
                CommandOptions::default(),
            ) {
                tag = pick_release_tag(&String::from_utf8_lossy(&out), false);
            }
        }
        if tag.is_empty() {
            let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases?per_page=100");
            let out = run_command(
                &[
                    "curl", "--proto", "=https", "--tlsv1.2", "-fsSL", "-K", &api_cfg, &url,
                ],
                root,
                CommandOptions::default(),
            )?;
            tag = pick_release_tag(&String::from_utf8_lossy(&out), include_preview);
        }
        if !RELEASE_TAG_RE.is_match(&tag) {
            return Err(ShellError::runtime(if include_preview {
                "No successfully built AgentEnv release is published yet"
            } else {
                "No stable AgentEnv release is published yet; pass --preview (or set AGENT_ENV_CHANNEL=preview) to use preview builds"
            }));
        }

        let base_url = format!("https://github.com/{RELEASE_REPO}/releases/download/{tag}");
        let sha_path = tmp.join(format!("{name}.sha256"));
        let sha_path_str = sha_path.to_string_lossy().into_owned();
        let sha_url = format!("{base_url}/{name}.sha256");
        run_command(
            &[
                "curl",
                "--proto",
                "=https",
                "--tlsv1.2",
                "-fsSL",
                "-o",
                &sha_path_str,
                &sha_url,
            ],
            root,
            CommandOptions::default(),
        )?;
        let sha_raw = fs::read_to_string(&sha_path)?;
        let expected = sha_raw
            .split_whitespace()
            .next()
            .unwrap_or("");
        if !HEX64_RE.is_match(expected) {
            return Err(ShellError::runtime("Release checksum mismatch"));
        }

        let has_pending = lstat(&safe_path(root, JOURNAL_PATH)?)?.is_some();
        let meta = ActivationMetadata {
            channel: Some(channel.to_string()),
            tag: Some(tag.clone()),
        };
        if !has_pending && (st.permissions().mode() & 0o100 != 0) && hash_file(&bin)? == expected
            && probe_executable(&bin, root).is_ok() {
                with_lock(root, UPDATE_STATE, || {
                    sync_activation_metadata(root, expected, Some(&meta))
                })?;
                return Ok(false);
            }

        let prior_meta: Option<UpdateRecord> = read_json_or(root, LAST_PATH, None)?;
        if let Some(prev_ch) = prior_meta.and_then(|m| m.channel)
            && prev_ch != channel {
                notices.push(format!(
                    "Notice: Switching AgentEnv release channel ({prev_ch} -> {channel}) to {tag}."
                ));
            }
        notices.push(format!("Downloading AgentEnv ({channel}: {tag})..."));
        let dl_path = tmp.join(&name);
        let dl_path_str = dl_path.to_string_lossy().into_owned();
        let dl_url = format!("{base_url}/{name}");
        run_command(
            &[
                "curl",
                "--proto",
                "=https",
                "--tlsv1.2",
                "-fsSL",
                "-o",
                &dl_path_str,
                &dl_url,
            ],
            root,
            CommandOptions::default(),
        )?;
        activate_candidate_file(root, &dl_path, expected, probe_executable, Some(&meta))
    })();

    let _ = fs::remove_dir_all(&tmp);
    res
}
