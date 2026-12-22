//! Fixtures shared by the test binaries. Not every binary uses all of them.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::Value;

use agent_env::engine::model::{
    Catalog, GlobalCatalogSection, Manifest, NativePlugin, OverlayMeta, ProfileSpec, Skill,
};
use agent_env::shell::exec::resolve_executable;

/// Git sets variables such as `GIT_DIR` while it runs hooks. Left in place they would point both the
/// tests and the code under test at the developer's own repository.
pub fn clear_git_env() {
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            // SAFETY: callers hold ENV_LOCK or belong to a suite that runs with --test-threads=1.
            unsafe { std::env::remove_var(name) }
        }
    }
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Replaces `PATH` for one test. Tests in one binary share a process, so the guard also serializes
/// them when the suite is run without `--test-threads=1`.
pub struct PathGuard {
    original: Option<OsString>,
    _lock: MutexGuard<'static, ()>,
}

impl PathGuard {
    pub fn new() -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        clear_git_env();
        Self {
            original: std::env::var_os("PATH"),
            _lock: lock,
        }
    }

    /// Points `PATH` at a new directory that holds only Git, and returns that directory.
    pub fn isolate(&self, base: &Path) -> PathBuf {
        let git = resolve_executable("git", std::env::var("PATH").ok().as_deref())
            .expect("git must be installed");
        let bin = base.join("bin");
        fs::create_dir(&bin).unwrap();
        write_script(
            &bin.join("git"),
            &format!("#!/bin/sh\nexec '{}' \"$@\"\n", git.display()),
        );
        // SAFETY: ENV_LOCK is held, and every test in this binary holds it while running.
        unsafe { std::env::set_var("PATH", &bin) }
        bin
    }
}

impl Drop for PathGuard {
    fn drop(&mut self) {
        // SAFETY: as in `isolate`; the lock field is dropped after this body.
        unsafe {
            match &self.original {
                Some(path) => std::env::set_var("PATH", path),
                None => std::env::remove_var("PATH"),
            }
        }
    }
}

pub fn write(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, content).unwrap();
}

pub fn write_script(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

pub fn read_json(root: &Path, rel: &str) -> Value {
    serde_json::from_str(&fs::read_to_string(root.join(rel)).unwrap()).unwrap()
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@agent-env.local",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git must run");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub fn commit(repo: &Path) -> String {
    run_git(repo, &["add", "-A"]);
    run_git(repo, &["commit", "-q", "-m", "fixture"]);
    run_git(repo, &["rev-parse", "HEAD"])
}

pub fn fixture_catalog() -> Catalog {
    let profile = |description: &str| ProfileSpec {
        description: description.to_string(),
        extends: Vec::new(),
        skills: vec!["example".to_string()],
        agents: Vec::new(),
        plugins: Vec::new(),
    };
    Catalog {
        schema: None,
        version: "fixture".to_string(),
        protocol: Some("Protocol fixture".to_string()),
        architecture: Some("Architecture fixture".to_string()),
        global: GlobalCatalogSection {
            harnesses: None,
            skills: vec!["example".to_string()],
            plugins: Vec::new(),
            tools: Vec::new(),
        },
        skills: BTreeMap::from([(
            "example".to_string(),
            Skill {
                name: "example".to_string(),
                policy: "auto".to_string(),
                git: None,
                files: Some(BTreeMap::from([
                    (
                        "SKILL.md".to_string(),
                        "---\nname: example\ndescription: Fixture\n---\nFixture\n".to_string(),
                    ),
                    ("references/details.md".to_string(), "Details\n".to_string()),
                ])),
            },
        )]),
        plugins: BTreeMap::new(),
        specialists: BTreeMap::new(),
        profiles: BTreeMap::from([("example".to_string(), profile("Fixture"))]),
        overlay: OverlayMeta::default(),
    }
}

/// A repository with the fixture profile and these plugins.
pub fn manifest(plugins: Vec<NativePlugin>) -> Manifest {
    Manifest {
        components: BTreeMap::from([(".".to_string(), vec!["example".to_string()])]),
        plugins,
        ..Manifest::empty()
    }
}
