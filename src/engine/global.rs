use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use toml_edit::DocumentMut;

use crate::engine::catalog::CATALOG_OVERLAY_PATH;
use crate::engine::model::{
    DEFAULT_HARNESSES, Catalog, GlobalRecipe, GlobalSkill, NativePlugin, active_harness_set, is_default_harnesses,
    normalize_harnesses, stable_key, validate_global_recipe,
};
use crate::engine::plugins::{
    LivePluginEntry, apply_global_plugins, assert_global_workspace_payloads, global_plugin_pending,
    global_workspace_pending, live_plugins, preflight_global_plugins,
    prune_global_workspace_validations, validate_global_workspace_plugins,
    verify_global_plugin_sources,
};
use crate::engine::render::{
    DriftEntry, Lock, compile_global, drift, empty_lock, reconcile, seal_lock, validate_lock_value,
};
use crate::engine::sources::Sources;
use crate::shell::platform::canonicalize;
use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, available, run_command};
use crate::shell::fs_tx::{
    Op, Snapshot, SnapshotEntry, assert_snapshots, check_pending, file_snap, format_json_pretty,
    lstat, private_json, read_json_or, resolve_realish, safe_path, same_snap, snap_text, snapshot,
    transaction, with_lock,
};
use crate::shell::paths::home_dir;

pub const GLOBAL_STATE: &str = ".agent-env/.state";
pub const GLOBAL_LOCK_PATH: &str = ".agent-env/global.lock.json";
const TOOLS_PATH: &str = ".agent-env/.state/tools.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsReceipt {
    pub schema: u32,
    pub owned: BTreeMap<String, String>,
    pub setup: BTreeMap<String, bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools_skipped: Option<bool>,
}

impl Default for ToolsReceipt {
    fn default() -> Self {
        Self {
            schema: 1,
            owned: BTreeMap::new(),
            setup: BTreeMap::new(),
            tools_skipped: None,
        }
    }
}

pub fn global_root() -> Result<PathBuf, ShellError> {
    let raw = home_dir()?;
    canonicalize(&raw).or(Ok(raw))
}

pub fn has_machine_setup(root: &Path) -> Result<bool, ShellError> {
    Ok(lstat(&safe_path(root, GLOBAL_LOCK_PATH)?)?.is_some())
}

pub fn detect_installed_harnesses(root: &Path) -> Vec<String> {
    let mut detected = Vec::new();
    if available("claude") || lstat(&root.join(".claude")).ok().flatten().is_some() {
        detected.push("claude".to_string());
    }
    if available("codex") || lstat(&root.join(".codex")).ok().flatten().is_some() {
        detected.push("codex".to_string());
    }
    if available("agy")
        || lstat(&root.join(".gemini/antigravity-cli"))
            .ok()
            .flatten()
            .is_some()
        || lstat(&root.join(".gemini/config")).ok().flatten().is_some()
    {
        detected.push("antigravity".to_string());
    }
    if available("cursor")
        || available("cursor-agent")
        || lstat(&root.join(".cursor")).ok().flatten().is_some()
    {
        detected.push("cursor".to_string());
    }
    if available("copilot") || lstat(&root.join(".copilot")).ok().flatten().is_some() {
        detected.push("copilot".to_string());
    }
    detected
}

pub fn desired_global(catalog: &Catalog) -> Result<GlobalRecipe, ShellError> {
    let harnesses = if is_default_harnesses(catalog.global.harnesses.as_deref()) {
        None
    } else {
        Some(normalize_harnesses(
            catalog.global.harnesses.as_deref().unwrap(),
        )?)
    };
    let enabled = active_harness_set(harnesses.as_deref());
    let mut plugins = Vec::new();
    for p_key in &catalog.global.plugins {
        let spec = catalog
            .plugins
            .get(p_key)
            .ok_or_else(|| ShellError::runtime(format!("Unknown global plugin: {p_key}")))?;
        if enabled.contains(&spec.agent) {
            plugins.push(spec.clone());
        }
    }
    let mut skills = Vec::new();
    for s in &catalog.global.skills {
        let spec = catalog
            .skills
            .get(s)
            .ok_or_else(|| ShellError::runtime(format!("Unknown global skill in catalog: {s}")))?;
        skills.push(GlobalSkill {
            skill: spec.clone(),
            // Only Claude Code prefers a personal skill, and Cursor has no global instructions
            // that could point to the library.
            library: enabled.contains("claude")
                && catalog.global.library.contains(s)
                && !catalog.overlay.global_skills.contains(s),
        });
    }
    Ok(GlobalRecipe {
        version: catalog.version.clone(),
        protocol: catalog.protocol.clone().unwrap_or_default(),
        architecture: catalog.architecture.clone().unwrap_or_default(),
        harnesses,
        skills,
        plugins,
        tools: catalog.global.tools.clone(),
    })
}

fn read_global_lock(root: &Path) -> Result<Lock, ShellError> {
    let raw: Option<Value> = read_json_or(root, GLOBAL_LOCK_PATH, None)?;
    match raw {
        Some(v) => validate_lock_value(&v, true),
        None => Ok(empty_lock()),
    }
}

fn read_tools(root: &Path) -> Result<ToolsReceipt, ShellError> {
    let raw: Value = read_json_or(
        root,
        TOOLS_PATH,
        json!({ "schema": 1, "owned": {}, "setup": {} }),
    )?;
    let obj = raw
        .as_object()
        .ok_or_else(|| ShellError::runtime(format!("Invalid global tool receipt: {TOOLS_PATH}")))?;
    let ok = obj.get("schema").and_then(|v| v.as_u64()) == Some(1)
        && obj.get("owned").is_some_and(|v| v.is_object())
        && obj.get("setup").is_some_and(|v| v.is_object())
        && obj
            .get("toolsSkipped")
            .is_none_or(|v| v.is_boolean());
    if !ok {
        return Err(ShellError::runtime(format!(
            "Invalid global tool receipt: {TOOLS_PATH}"
        )));
    }
    serde_json::from_value(raw)
        .map_err(|_| ShellError::runtime(format!("Invalid global tool receipt: {TOOLS_PATH}")))
}

fn declared_native_setups(want: &GlobalRecipe) -> Vec<&'static str> {
    let bins: BTreeSet<&str> = want.tools.iter().map(|[b, _]| b.as_str()).collect();
    let mut out = Vec::new();
    if bins.contains("gortex") {
        out.push("gortex");
    }
    if bins.contains("agent-browser") {
        out.push("agent-browser");
    }
    out
}

const LINUX_MOLD_TARGET_KEY: &str = "cfg(target_os = \"linux\")";
/// Machine tools come from Homebrew, which does not run on Windows.
const SUPPORTS_MACHINE_TOOLS: bool = cfg!(not(windows));
const MOLD_LINK_ARG: &str = "link-arg=-fuse-ld=mold";

/// Returns whether a global tool is applicable on the given OS (`std::env::consts::OS`).
/// `mold` is a Linux ELF linker (macOS uses Apple's native `ld_prime`).
pub fn is_tool_applicable_for_os(binary: &str, os: &str) -> bool {
    match binary {
        "mold" => os == "linux",
        _ => true,
    }
}

fn is_tool_applicable(binary: &str) -> bool {
    is_tool_applicable_for_os(binary, env::consts::OS)
}

fn has_linux_mold_flag(flags: &toml_edit::Array) -> Option<Result<(), ShellError>> {
    let mut saw_mold = false;
    let mut saw_other_linker = false;
    for item in flags.iter() {
        let Some(s) = item.as_str() else {
            continue;
        };
        if s.contains("-fuse-ld=mold") {
            saw_mold = true;
        } else if s.contains("-fuse-ld=") {
            saw_other_linker = true;
        }
    }
    if saw_mold {
        Some(Ok(()))
    } else if saw_other_linker {
        Some(Err(ShellError::runtime(
            "Another Cargo Linux linker is configured; not overwritten",
        )))
    } else {
        None
    }
}

fn inspect_existing_linux_linker(doc: &DocumentMut) -> Option<Result<(), ShellError>> {
    let target_tbl = doc.get("target")?.as_table_like()?;
    // Check cfg(target_os = "linux") first, then any explicit Linux target triple.
    if let Some(linux_cfg) = target_tbl.get(LINUX_MOLD_TARGET_KEY).and_then(|v| v.as_table_like())
    {
        if let Some(flags) = linux_cfg.get("rustflags").and_then(|v| v.as_array())
            && let Some(res) = has_linux_mold_flag(flags)
        {
            return Some(res);
        }
        if let Some(flags_str) = linux_cfg.get("rustflags").and_then(|v| v.as_str()) {
            if flags_str.contains("-fuse-ld=mold") {
                return Some(Ok(()));
            }
            if flags_str.contains("-fuse-ld=") {
                return Some(Err(ShellError::runtime(
                    "Another Cargo Linux linker is configured; not overwritten",
                )));
            }
        }
    }
    for (key, val) in target_tbl.iter() {
        if key == LINUX_MOLD_TARGET_KEY || !key.contains("linux") {
            continue;
        }
        let Some(tbl) = val.as_table_like() else {
            continue;
        };
        if let Some(flags) = tbl.get("rustflags").and_then(|v| v.as_array())
            && matches!(has_linux_mold_flag(flags), Some(Ok(())))
        {
            return Some(Ok(()));
        }
        if let Some(flags_str) = tbl.get("rustflags").and_then(|v| v.as_str())
            && flags_str.contains("-fuse-ld=mold")
        {
            return Some(Ok(()));
        }
    }
    None
}

/// Lossless Cargo `[build].rustc-wrapper = "sccache"` (and on Linux,
/// `[target.'cfg(target_os = "linux")'].rustflags = ["-C", "link-arg=-fuse-ld=mold"]`)
/// configuration merge using `toml_edit`.
/// Preserves all existing comments, formatting, and multiline strings without corrupting the file.
pub fn cargo_operation(root: &Path) -> Result<Option<Op>, ShellError> {
    cargo_operation_with_options(root, is_tool_applicable("mold"))
}

pub fn cargo_operation_with_options(
    root: &Path,
    configure_mold: bool,
) -> Result<Option<Op>, ShellError> {
    let real_root = resolve_realish(root);
    let cargo_dir = match env::var("CARGO_HOME").ok().filter(|s| !s.is_empty()) {
        Some(c) => resolve_realish(Path::new(&c)),
        None => resolve_realish(&real_root.join(".cargo")),
    };
    let rel_path = cargo_dir.strip_prefix(&real_root).map_err(|_| {
        ShellError::runtime("CARGO_HOME must be inside HOME for managed caching")
    })?;
    let rel_dir = rel_path.to_string_lossy().replace('\\', "/");
    if rel_dir.is_empty() || rel_dir.starts_with("..") || Path::new(&rel_dir).is_absolute() {
        return Err(ShellError::runtime(
            "CARGO_HOME must be inside HOME for managed caching",
        ));
    }

    if lstat(&safe_path(root, &format!("{rel_dir}/config"))?)?.is_some() {
        return Err(ShellError::runtime(
            "Legacy Cargo config exists; migrate it before applying sccache",
        ));
    }

    let rel = format!("{rel_dir}/config.toml");
    let before = snapshot(root, &rel)?;
    if let Some(ref b) = before
        && !matches!(b, SnapshotEntry::File { .. })
    {
        return Err(ShellError::runtime("Cargo config must be regular"));
    }
    let raw = if before.is_some() {
        snap_text(&before)?
    } else {
        String::new()
    };

    let mut doc: DocumentMut = raw
        .parse()
        .map_err(|e| ShellError::runtime(format!("Invalid Cargo TOML config: {e}")))?;

    let mut need_sccache = true;
    if let Some(build_item) = doc.get("build")
        && let Some(tbl) = build_item.as_table_like()
        && let Some(wrapper) = tbl.get("rustc-wrapper")
    {
        if wrapper.as_str() == Some("sccache") {
            need_sccache = false;
        } else {
            return Err(ShellError::runtime(
                "Another Cargo rustc-wrapper is configured; not overwritten",
            ));
        }
    }

    let need_mold = if configure_mold {
        match inspect_existing_linux_linker(&doc) {
            Some(Ok(())) => false,
            Some(Err(e)) => return Err(e),
            None => true,
        }
    } else {
        false
    };

    if !need_sccache && !need_mold {
        return Ok(None);
    }

    let mut append_sections = String::new();
    let mut mutated_doc = false;

    if need_sccache {
        if let Some(build_item) = doc.get_mut("build") {
            if let Some(tbl) = build_item.as_table_mut() {
                tbl.insert("rustc-wrapper", toml_edit::value("sccache"));
                mutated_doc = true;
            } else {
                return Err(ShellError::runtime(
                    "Nonstandard build table needs manual merge",
                ));
            }
        } else {
            append_sections.push_str("\n[build]\nrustc-wrapper = \"sccache\"\n");
        }
    }

    if need_mold {
        let mut updated_in_place = false;
        if let Some(target_item) = doc.get_mut("target") {
            if let Some(target_tbl) = target_item.as_table_mut() {
                if let Some(linux_item) = target_tbl.get_mut(LINUX_MOLD_TARGET_KEY) {
                    let Some(linux_tbl) = linux_item.as_table_mut() else {
                        return Err(ShellError::runtime(
                            "Nonstandard Linux target table needs manual merge",
                        ));
                    };
                    if let Some(rf_item) = linux_tbl.get_mut("rustflags") {
                        if let Some(arr) = rf_item.as_array_mut() {
                            arr.push("-C");
                            arr.push(MOLD_LINK_ARG);
                        } else {
                            return Err(ShellError::runtime(
                                "Nonstandard Linux rustflags needs manual merge",
                            ));
                        }
                    } else {
                        let mut arr = toml_edit::Array::new();
                        arr.push("-C");
                        arr.push(MOLD_LINK_ARG);
                        linux_tbl.insert("rustflags", toml_edit::value(arr));
                    }
                    mutated_doc = true;
                    updated_in_place = true;
                }
            } else {
                return Err(ShellError::runtime(
                    "Nonstandard target table needs manual merge",
                ));
            }
        }
        if !updated_in_place {
            append_sections.push_str(&format!(
                "\n[target.'{LINUX_MOLD_TARGET_KEY}']\nrustflags = [\"-C\", \"{MOLD_LINK_ARG}\"]\n"
            ));
        }
    }

    let base = if mutated_doc { doc.to_string() } else { raw };
    let next = if append_sections.is_empty() {
        base
    } else if base.is_empty() {
        append_sections.trim_start_matches('\n').to_string()
    } else if base.ends_with('\n') {
        format!("{base}{append_sections}")
    } else {
        format!("{base}\n{append_sections}")
    };

    let validated: DocumentMut = next
        .parse()
        .map_err(|_| ShellError::runtime("Cargo merge validation failed"))?;
    let valid_wrapper = validated
        .get("build")
        .and_then(|b| b.as_table_like())
        .and_then(|t| t.get("rustc-wrapper"))
        .and_then(|v| v.as_str())
        == Some("sccache");
    let valid_mold = !configure_mold
        || matches!(inspect_existing_linux_linker(&validated), Some(Ok(())));
    if !valid_wrapper || !valid_mold {
        return Err(ShellError::runtime("Cargo merge validation failed"));
    }

    let mode = match &before {
        Some(SnapshotEntry::File { mode, .. }) => *mode,
        _ => 0o600,
    };
    Ok(Some(Op {
        path: rel,
        before,
        after: file_snap(next.as_bytes(), mode),
    }))
}

fn global_drift(
    root: &Path,
    old: &Lock,
    want: &GlobalRecipe,
    t: &ToolsReceipt,
    no_tools: bool,
) -> Result<Vec<DriftEntry>, ShellError> {
    let no_tools = no_tools || !SUPPORTS_MACHINE_TOOLS;
    let mut changes = drift(root, old)?;
    if old.schema == 1 {
        changes.push(DriftEntry {
            path: GLOBAL_LOCK_PATH.to_string(),
            status: "legacy lock requires verified apply to migrate".to_string(),
        });
    }
    if old.manifest != stable_key(want)? {
        changes.push(DriftEntry {
            path: GLOBAL_LOCK_PATH.to_string(),
            status: "global catalog needs apply".to_string(),
        });
    }
    for p in global_plugin_pending(root, &want.plugins)?
        .into_iter()
        .chain(global_workspace_pending(root, &want.plugins)?)
    {
        changes.push(DriftEntry {
            path: p,
            status: "native receipt/config pending".to_string(),
        });
    }
    let skip_tools = no_tools || t.tools_skipped == Some(true);
    if !skip_tools {
        for [binary, _] in &want.tools {
            if !is_tool_applicable(binary) {
                continue;
            }
            if !available(binary) {
                changes.push(DriftEntry {
                    path: binary.clone(),
                    status: "missing binary".to_string(),
                });
            }
        }
        for b in declared_native_setups(want) {
            if t.setup.get(b).copied() != Some(true) {
                changes.push(DriftEntry {
                    path: b.to_string(),
                    status: "native setup unverified".to_string(),
                });
            }
        }
        match cargo_operation(root) {
            Ok(Some(_)) => changes.push(DriftEntry {
                path: "Cargo build config".to_string(),
                status: "configuration pending".to_string(),
            }),
            Ok(None) => {}
            Err(e) => changes.push(DriftEntry {
                path: "Cargo config".to_string(),
                status: e.to_string(),
            }),
        }
    }
    Ok(changes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolStatusRow {
    pub binary: String,
    pub formula: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalFileRow {
    pub path: String,
    pub ownership: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalInspection {
    pub root: String,
    pub harnesses: Vec<String>,
    pub detected_harnesses: Vec<String>,
    pub tools_skipped: bool,
    pub tools: Vec<ToolStatusRow>,
    pub skills: Vec<String>,
    pub plugins: Vec<NativePlugin>,
    pub native_pending: Vec<String>,
    pub files: Vec<GlobalFileRow>,
    pub drift: Vec<DriftEntry>,
    pub native: Option<Vec<LivePluginEntry>>,
    pub legacy: bool,
}

pub fn inspect_global(
    root: &Path,
    catalog: &Catalog,
    live: bool,
) -> Result<GlobalInspection, ShellError> {
    check_pending(root, GLOBAL_STATE)?;
    let old = read_global_lock(root)?;
    let want = desired_global(catalog)?;
    let t = read_tools(root)?;
    let mut native_pending = global_plugin_pending(root, &want.plugins)?;
    native_pending.extend(global_workspace_pending(root, &want.plugins)?);

    let tools_rows = catalog
        .global
        .tools
        .iter()
        .map(|[binary, formula]| ToolStatusRow {
            binary: binary.clone(),
            formula: formula.clone(),
            status: if !is_tool_applicable(binary) {
                "n/a (linux)"
            } else if available(binary) {
                if t.owned.contains_key(binary) {
                    "managed"
                } else {
                    "observed"
                }
            } else {
                "missing"
            }
            .to_string(),
        })
        .collect();

    let files = old
        .files
        .iter()
        .map(|(p, r)| GlobalFileRow {
            path: p.clone(),
            ownership: if r.owned { "managed" } else { "observed" }.to_string(),
        })
        .collect();

    Ok(GlobalInspection {
        root: root.to_string_lossy().into_owned(),
        harnesses: want
            .harnesses
            .clone()
            .unwrap_or_else(|| DEFAULT_HARNESSES.iter().map(|h| (*h).to_string()).collect()),
        detected_harnesses: detect_installed_harnesses(root),
        tools_skipped: t.tools_skipped == Some(true),
        tools: tools_rows,
        skills: catalog.global.skills.clone(),
        plugins: want.plugins.clone(),
        native_pending,
        files,
        drift: global_drift(root, &old, &want, &t, false)?,
        native: if live { Some(live_plugins(root)) } else { None },
        legacy: lstat(&root.join(".agent-env"))?.is_some(),
    })
}

pub struct GlobalCheckResult {
    pub root: String,
    pub clean: bool,
    pub drift: Vec<DriftEntry>,
}

pub fn global_check(
    root: &Path,
    catalog: &Catalog,
    validate_only: bool,
    no_tools: bool,
) -> Result<GlobalCheckResult, ShellError> {
    let no_tools = no_tools || !SUPPORTS_MACHINE_TOOLS;
    check_pending(root, GLOBAL_STATE)?;
    let old = read_global_lock(root)?;
    let want = desired_global(catalog)?;
    validate_global_recipe(&want)?;
    let t = read_tools(root)?;
    if validate_only {
        return Ok(GlobalCheckResult {
            root: root.to_string_lossy().into_owned(),
            clean: true,
            drift: Vec::new(),
        });
    }
    let changes = global_drift(root, &old, &want, &t, no_tools)?;
    Ok(GlobalCheckResult {
        root: root.to_string_lossy().into_owned(),
        clean: changes.is_empty(),
        drift: changes,
    })
}

fn ensure_tools(
    root: &Path,
    want: &GlobalRecipe,
    upgrade_tools: bool,
    progress_lines: &mut Vec<String>,
) -> Result<(), ShellError> {
    let mut t = read_tools(root)?;
    let missing: Vec<&str> = want
        .tools
        .iter()
        .filter(|[bin, _]| is_tool_applicable(bin) && !available(bin))
        .map(|[bin, _]| bin.as_str())
        .collect();
    if !missing.is_empty() && !available("brew") {
        return Err(ShellError::runtime(format!(
            "Homebrew must be installed first to install missing tools (or pass --no-tools): {}",
            missing.join(", ")
        )));
    }
    for [binary, formula] in &want.tools {
        if !is_tool_applicable(binary) {
            continue;
        }
        if !available(binary) {
            progress_lines.push(format!("[+] Install {formula}"));
            run_command(
                &["brew", "install", formula],
                root,
                CommandOptions {
                    interactive: true,
                    timeout_ms: Some(900_000),
                    ..Default::default()
                },
            )?;
            if !available(binary) {
                return Err(ShellError::runtime(format!(
                    "Installed binary is not on PATH: {binary}"
                )));
            }
            t.owned.insert(binary.clone(), formula.clone());
            t.tools_skipped = Some(false);
            private_json(root, TOOLS_PATH, &t)?;
        } else if upgrade_tools
            && t.owned.get(binary).map(|s| s.as_str()) == Some(formula.as_str())
            && available("brew")
        {
            progress_lines.push(format!("[~] Check/update owned {formula}"));
            run_command(
                &["brew", "upgrade", formula],
                root,
                CommandOptions {
                    interactive: true,
                    timeout_ms: Some(900_000),
                    ..Default::default()
                },
            )?;
            if !available(binary) {
                return Err(ShellError::runtime(format!(
                    "Tool missing after upgrade: {binary}"
                )));
            }
        }
    }
    let setups: BTreeSet<&str> = declared_native_setups(want).into_iter().collect();
    if setups.contains("gortex") && (upgrade_tools || t.setup.get("gortex").copied() != Some(true)) {
        progress_lines.push("[~] Configure Gortex via its native installer".to_string());
        run_command(
            &["gortex", "install", "--start"],
            root,
            CommandOptions {
                interactive: true,
                timeout_ms: Some(300_000),
                ..Default::default()
            },
        )?;
        t.setup.insert("gortex".to_string(), true);
        t.tools_skipped = Some(false);
        private_json(root, TOOLS_PATH, &t)?;
    }
    if setups.contains("agent-browser")
        && (upgrade_tools || t.setup.get("agent-browser").copied() != Some(true))
    {
        progress_lines.push("[~] Configure agent-browser browser runtime".to_string());
        run_command(
            &["agent-browser", "install"],
            root,
            CommandOptions {
                interactive: true,
                timeout_ms: Some(900_000),
                ..Default::default()
            },
        )?;
        t.setup.insert("agent-browser".to_string(), true);
        t.tools_skipped = Some(false);
        private_json(root, TOOLS_PATH, &t)?;
    }
    if t.tools_skipped == Some(true) {
        t.tools_skipped = Some(false);
        private_json(root, TOOLS_PATH, &t)?;
    }
    Ok(())
}

pub struct GlobalApplyOutput {
    pub lines: Vec<String>,
    pub summary: String,
}

pub fn global_apply(
    root: &Path,
    catalog: &Catalog,
    no_tools: bool,
    upgrade_tools: bool,
    dry_run: bool,
    sources: &mut Sources,
) -> Result<GlobalApplyOutput, ShellError> {
    let no_tools = no_tools || !SUPPORTS_MACHINE_TOOLS;
    check_pending(root, GLOBAL_STATE)?;
    let mut inputs: BTreeMap<String, Snapshot> = BTreeMap::new();
    inputs.insert(GLOBAL_LOCK_PATH.to_string(), snapshot(root, GLOBAL_LOCK_PATH)?);
    inputs.insert(TOOLS_PATH.to_string(), snapshot(root, TOOLS_PATH)?);
    inputs.insert(
        CATALOG_OVERLAY_PATH.to_string(),
        snapshot(root, CATALOG_OVERLAY_PATH)?,
    );

    let old = read_global_lock(root)?;
    let want = desired_global(catalog)?;
    validate_global_recipe(&want)?;
    preflight_global_plugins(root, &want.plugins)?;

    let prefetched = verify_global_plugin_sources(root, &want.plugins, sources)?;
    let generated = compile_global(root, &want, &old, sources)?;
    let p = reconcile(root, &generated, &old, true)?;
    let cargo = if no_tools { None } else { cargo_operation(root)? };

    if dry_run {
        let next_lock = seal_lock(
            stable_key(&want)?,
            Some(serde_json::to_value(&want).map_err(|e| ShellError::runtime(e.to_string()))?),
            p.records,
        )?;
        let mut preview_ops = p.operations;
        preview_ops.push(Op {
            path: GLOBAL_LOCK_PATH.to_string(),
            before: inputs[GLOBAL_LOCK_PATH].clone(),
            after: file_snap(format_json_pretty(&next_lock)?.as_bytes(), 0o600),
        });
        if let Some(c) = cargo {
            preview_ops.push(c);
        }
        let planned: Vec<&Op> = preview_ops
            .iter()
            .filter(|o| !same_snap(&o.before, &o.after))
            .collect();
        let mut tool_actions = Vec::new();
        if !no_tools {
            let t = read_tools(root)?;
            for [binary, formula] in &want.tools {
                if !is_tool_applicable(binary) {
                    continue;
                }
                if !available(binary) {
                    tool_actions.push(format!("install {formula}"));
                } else if upgrade_tools
                    && t.owned.get(binary).map(|s| s.as_str()) == Some(formula.as_str())
                {
                    tool_actions.push(format!("upgrade {formula}"));
                }
            }
            for setup_bin in declared_native_setups(&want) {
                if upgrade_tools || t.setup.get(setup_bin).copied() != Some(true) {
                    tool_actions.push(format!("setup {setup_bin}"));
                }
            }
        }
        let mut plugin_actions = global_plugin_pending(root, &want.plugins)?;
        plugin_actions.extend(global_workspace_pending(root, &want.plugins)?);

        let mut lines = Vec::new();
        for o in &planned {
            let tag = if o.after.is_none() {
                "[-]"
            } else if o.before.is_none() {
                "[+]"
            } else {
                "[~]"
            };
            lines.push(format!("{tag} {}", o.path));
        }
        for a in &tool_actions {
            lines.push(format!("[tool] {a}"));
        }
        for a in &plugin_actions {
            lines.push(format!("[plugin] {a}"));
        }
        let summary = if !planned.is_empty() || !tool_actions.is_empty() || !plugin_actions.is_empty()
        {
            format!(
                "Dry run: {} file change(s), {} tool action(s), and {} plugin action(s) planned; no files were modified.",
                planned.len(),
                tool_actions.len(),
                plugin_actions.len()
            )
        } else {
            "Dry run: global environment already matches desired state.".to_string()
        };
        return Ok(GlobalApplyOutput { lines, summary });
    }

    let mut pre_obs = p.observations.clone();
    pre_obs.extend(inputs.clone());
    assert_snapshots(root, &pre_obs)?;

    let mut progress_lines = Vec::new();
    with_lock(root, GLOBAL_STATE, || {
        assert_snapshots(root, &pre_obs)?;
        if !no_tools {
            ensure_tools(root, &want, upgrade_tools, &mut progress_lines)?;
        }
        let native_instructions: BTreeSet<&str> =
            [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/GEMINI.md"]
                .into_iter()
                .collect();
        let unchanged: BTreeMap<String, Snapshot> = p
            .observations
            .iter()
            .filter(|(name, _)| no_tools || !native_instructions.contains(name.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut guard_obs = unchanged.clone();
        guard_obs.insert(
            GLOBAL_LOCK_PATH.to_string(),
            inputs[GLOBAL_LOCK_PATH].clone(),
        );
        guard_obs.insert(
            CATALOG_OVERLAY_PATH.to_string(),
            inputs[CATALOG_OVERLAY_PATH].clone(),
        );
        assert_snapshots(root, &guard_obs)?;

        let fresh = reconcile(root, &generated, &old, true)?;
        let next_lock = seal_lock(
            stable_key(&want)?,
            Some(serde_json::to_value(&want).map_err(|e| ShellError::runtime(e.to_string()))?),
            fresh.records,
        )?;
        let mut final_ops = fresh.operations;
        final_ops.push(Op {
            path: GLOBAL_LOCK_PATH.to_string(),
            before: inputs[GLOBAL_LOCK_PATH].clone(),
            after: file_snap(format_json_pretty(&next_lock)?.as_bytes(), 0o600),
        });
        if no_tools {
            let mut cur_tools = read_tools(root)?;
            if cur_tools.tools_skipped != Some(true) {
                cur_tools.tools_skipped = Some(true);
                final_ops.push(Op {
                    path: TOOLS_PATH.to_string(),
                    before: inputs[TOOLS_PATH].clone(),
                    after: file_snap(format_json_pretty(&cur_tools)?.as_bytes(), 0o600),
                });
            }
        }
        let fresh_cargo = if no_tools {
            None
        } else {
            cargo_operation(root)?
        };
        if let Some(c) = fresh_cargo {
            final_ops.push(c);
        }

        let removals: BTreeSet<String> = final_ops
            .iter()
            .filter(|o| o.after.is_none())
            .map(|o| o.path.clone())
            .collect();
        validate_global_workspace_plugins(root, &want.plugins, &generated, &removals)?;

        let mut tx_obs = fresh.observations;
        tx_obs.extend(unchanged);
        tx_obs.insert(
            GLOBAL_LOCK_PATH.to_string(),
            inputs[GLOBAL_LOCK_PATH].clone(),
        );
        tx_obs.insert(
            CATALOG_OVERLAY_PATH.to_string(),
            inputs[CATALOG_OVERLAY_PATH].clone(),
        );

        transaction(root, GLOBAL_STATE, &final_ops, &tx_obs, || {
            assert_global_workspace_payloads(root, &want.plugins)?;
            if !drift(root, &next_lock)?.is_empty() {
                return Err(ShellError::runtime(
                    "Global package inventory changed during apply",
                ));
            }
            Ok(())
        })?;

        prune_global_workspace_validations(root, &want.plugins)?;
        apply_global_plugins(root, &want.plugins, &prefetched, sources)?;
        Ok(())
    })?;

    let summary = if no_tools {
        "Global instructions/skills applied; tool installation explicitly skipped.".to_string()
    } else {
        "Global tools and configuration applied; actual agent/daemon sessions not verified."
            .to_string()
    };
    Ok(GlobalApplyOutput {
        lines: progress_lines,
        summary,
    })
}
