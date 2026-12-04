use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn emit_rerun_tree(dir: &Path) {
    println!("cargo:rerun-if-changed={}", dir.display());
    if let Ok(entries) = fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                emit_rerun_tree(&p);
            } else {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
}

fn validate_rel(rel: &str) -> String {
    let clean = rel.replace('\\', "/");
    let parts: Vec<&str> = clean.split('/').collect();
    assert!(
        !clean.is_empty()
            && !clean.starts_with('/')
            && !clean.ends_with('/')
            && parts.iter().all(|p| !p.is_empty() && *p != "." && *p != ".."),
        "Invalid relative catalog path: {rel}"
    );
    clean
}

fn read_skill_dir(catalog_dir: &Path, rel_dir: &str) -> BTreeMap<String, String> {
    let clean = validate_rel(rel_dir);
    let abs_root = fs::canonicalize(catalog_dir).expect("canonicalize catalog dir");
    let abs_dir = abs_root.join(&clean);
    let st = fs::symlink_metadata(&abs_dir).expect("lstat skill dir");
    assert!(
        st.is_dir() && !st.file_type().is_symlink(),
        "Catalog skill path must be a regular directory: {rel_dir}"
    );
    let canon = fs::canonicalize(&abs_dir).expect("canonicalize skill dir");
    assert!(
        canon.starts_with(&abs_root),
        "Catalog skill path escapes catalog directory: {rel_dir}"
    );

    let mut files = BTreeMap::new();
    fn walk(base: &Path, sub: &str, out: &mut BTreeMap<String, String>) {
        let dir = if sub.is_empty() {
            base.to_path_buf()
        } else {
            base.join(sub)
        };
        let mut names: Vec<String> = fs::read_dir(&dir)
            .expect("readdir skill dir")
            .map(|e| e.expect("dirent").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let rel = if sub.is_empty() {
                name.clone()
            } else {
                format!("{sub}/{name}")
            };
            let full = base.join(&rel);
            let meta = fs::symlink_metadata(&full).expect("lstat skill file");
            assert!(
                !meta.file_type().is_symlink(),
                "Symlinks are not allowed inside catalog skill directory: {rel}"
            );
            if meta.is_dir() {
                walk(base, &rel, out);
            } else {
                assert!(
                    meta.is_file(),
                    "Non-file entry inside catalog skill directory: {rel}"
                );
                let text = fs::read_to_string(&full).expect("read skill file utf8");
                out.insert(validate_rel(&rel), text);
            }
        }
    }
    walk(&abs_dir, "", &mut files);
    assert!(
        files.contains_key("SKILL.md"),
        "Catalog skill directory missing SKILL.md: {rel_dir}"
    );
    files
}

fn main() {
    println!("cargo:rerun-if-env-changed=AGENT_ENV_VERSION");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_TYPE");
    println!("cargo:rerun-if-env-changed=GITHUB_REF_NAME");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let catalog_dir = manifest_dir.join("catalog");
    emit_rerun_tree(&catalog_dir);

    let yml_raw =
        fs::read_to_string(catalog_dir.join("agent-env.yml")).expect("read catalog/agent-env.yml");
    let mut root: serde_json::Value =
        serde_yaml::from_str(&yml_raw).expect("parse catalog/agent-env.yml");

    let obj = root
        .as_object_mut()
        .expect("catalog/agent-env.yml root must be an object");

    // Resolve build version (env override -> v* tag -> catalog version)
    let raw_ref_ver = env::var("AGENT_ENV_VERSION").ok().filter(|s| !s.is_empty()).or_else(|| {
        if env::var("GITHUB_REF_TYPE").ok().as_deref() == Some("tag") {
            env::var("GITHUB_REF_NAME")
                .ok()
                .and_then(|t| t.strip_prefix('v').map(|s| s.to_string()))
        } else {
            None
        }
    });
    let catalog_ver = obj
        .get("version")
        .and_then(|v| v.as_str())
        .expect("catalog version string")
        .to_string();
    let build_ver = raw_ref_ver.unwrap_or(catalog_ver);
    obj.insert("version".into(), serde_json::Value::String(build_ver.clone()));

    let release_sha = env::var("GITHUB_SHA")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(12).collect::<String>())
        .unwrap_or_else(|| "development".to_string());

    println!("cargo:rustc-env=AGENT_ENV_BUILD_VERSION={build_ver}");
    println!("cargo:rustc-env=AGENT_ENV_BUILD_RELEASE={release_sha}");

    // Resolve inline skill directories
    if let Some(skills) = obj.get_mut("skills").and_then(|v| v.as_object_mut()) {
        for (name, entry) in skills.iter_mut() {
            let eobj = entry
                .as_object_mut()
                .unwrap_or_else(|| panic!("Invalid catalog skill entry: {name}"));
            if let Some(path_val) = eobj.remove("path") {
                let rel = path_val
                    .as_str()
                    .unwrap_or_else(|| panic!("Skill path must be string: {name}"));
                assert!(
                    !eobj.contains_key("git") && !eobj.contains_key("files"),
                    "Skill cannot mix path with git/files: {name}"
                );
                let files = read_skill_dir(&catalog_dir, rel);
                let mut fobj = serde_json::Map::new();
                for (k, v) in files {
                    fobj.insert(k, serde_json::Value::String(v));
                }
                eobj.insert("files".into(), serde_json::Value::Object(fobj));
            }
        }
    }

    // Normalize global.tools from map to [[bin, formula], ...]
    if let Some(global) = obj.get_mut("global").and_then(|v| v.as_object_mut()) {
        if let Some(tools) = global.get("tools").and_then(|v| v.as_object()).cloned() {
            let pairs: Vec<serde_json::Value> = tools
                .into_iter()
                .map(|(bin, formula)| serde_json::Value::Array(vec![serde_json::Value::String(bin), formula]))
                .collect();
            global.insert("tools".into(), serde_json::Value::Array(pairs));
        }
        if !global.contains_key("plugins") {
            global.insert("plugins".into(), serde_json::Value::Array(vec![]));
        }
    }
    if !obj.contains_key("plugins") {
        obj.insert("plugins".into(), serde_json::Value::Object(serde_json::Map::new()));
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let json = serde_json::to_string(&root).expect("serialize embedded catalog json");
    fs::write(out_dir.join("built_in_catalog.json"), json).expect("write built_in_catalog.json");
}
