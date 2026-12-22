//! Regression coverage for reconciliation safety listed in `docs/hardening.md`: missing
//! declarations (F01), concurrent edits (F02), local content (F03), lock integrity (F07), update
//! rollback (F08), block ownership (F10), the shared Gortex hook and the follow-up hardening.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use agent_env::engine::model::{Catalog, DeclaredSkill, GitSource, Manifest};
use agent_env::engine::project::{
    ApplyProjectOptions, LOCAL_PATH, SHARED_LOCK, SHARED_PATH, apply_project,
    apply_project_with_hooks, check_project, install_project_profile, remove_project_profile,
};
use agent_env::engine::render::{BEGIN_MARKER, END_MARKER};
use agent_env::engine::sources::{GitUrlResolver, Sources};
use agent_env::engine::updater::{activate_candidate_bytes, restore_previous};
use agent_env::shell::error::ShellError;
use agent_env::shell::fs_tx::{Op, file_snap, recover, sha256_hex, snapshot, transaction, with_lock};

mod support;
use support::{
    PathGuard, commit, fixture_catalog, manifest, read_json, run_git, write, write_script,
};

const STATE: &str = ".agents/.state";
const PENDING: &str = ".agents/.state/pending.json";
const DETAILS: &str = ".agents/skills/example/references/details.md";
const BINARY: &str = ".local/bin/agent-env";
const PREVIOUS: &str = ".local/bin/agent-env.previous";
const UPDATE_JOURNAL: &str = ".agent-env/.state/updater/pending.json";

struct Repo {
    root: PathBuf,
    base: PathBuf,
    catalog: Catalog,
    path: PathGuard,
    _tmp: TempDir,
}

impl Repo {
    fn new() -> Self {
        let path = PathGuard::new();
        let tmp = TempDir::new().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("repo");
        fs::create_dir(&root).unwrap();
        run_git(&root, &["init", "-q"]);
        Self {
            root,
            base,
            catalog: fixture_catalog(),
            path,
            _tmp: tmp,
        }
    }

    fn try_apply_at(
        &self,
        root: &Path,
        shared: Option<Manifest>,
        local: Option<Manifest>,
        sources: &mut Sources,
    ) -> Result<(), String> {
        let options = ApplyProjectOptions {
            shared,
            local,
            no_hooks: true,
            ..Default::default()
        };
        apply_project(root, &self.catalog, options, sources)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn try_apply(&self, shared: Option<Manifest>, local: Option<Manifest>) -> Result<(), String> {
        self.try_apply_at(&self.root, shared, local, &mut Sources::default())
    }

    fn check(&self) -> Result<bool, String> {
        check_project(&self.root, &self.catalog, false)
            .map(|c| c.clean)
            .map_err(|e| e.to_string())
    }

    /// An external skill in a local Git repository, and the resolver that points to it.
    fn external_skill(&self) -> (DeclaredSkill, GitUrlResolver) {
        let upstream = self.base.join("upstream");
        write(
            &upstream,
            "skills/personal/SKILL.md",
            "---\nname: personal\ndescription: Fixture\n---\n",
        );
        run_git(&upstream, &["init", "-q"]);
        let revision = commit(&upstream);
        let url = format!("file://{}", upstream.display());
        let skill = DeclaredSkill {
            name: "personal".to_string(),
            path: ".".to_string(),
            policy: "auto".to_string(),
            git: GitSource {
                repo: "example/skills".to_string(),
                revision,
                path: "skills/personal".to_string(),
            },
        };
        (skill, Arc::new(move |_: &str| url.clone()))
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn write_lock(&self, lock: &Value) {
        write(&self.root, SHARED_LOCK, &lock.to_string());
    }
}

#[track_caller]
fn assert_error<T>(result: Result<T, String>, expected: &str) {
    let err = result.err().expect("operation must fail");
    assert!(err.contains(expected), "expected {expected:?} in {err:?}");
}

fn with_skill(skill: DeclaredSkill) -> Manifest {
    Manifest {
        skills: vec![skill],
        ..Manifest::empty()
    }
}

#[test]
fn f01_missing_declaration_blocks_check_and_apply_without_pruning() {
    for (declaration, expected) in [
        (SHARED_PATH, "Missing shared declaration"),
        (LOCAL_PATH, "Missing local declaration"),
    ] {
        let r = Repo::new();
        let (skill, resolve) = r.external_skill();
        let mut sources = Sources::new(Some(resolve));
        r.try_apply_at(
            &r.root,
            Some(manifest(vec![])),
            Some(with_skill(skill)),
            &mut sources,
        )
        .unwrap();
        fs::remove_file(r.root.join(declaration)).unwrap();

        assert_error(r.check(), expected);
        assert_error(r.try_apply(None, None), expected);

        assert_eq!(r.read(DETAILS), "Details\n");
        assert!(!r.root.join(declaration).exists());
    }
}

#[test]
fn f02_edit_during_source_preparation_survives() {
    let r = Repo::new();
    r.try_apply(Some(manifest(vec![])), None).unwrap();
    let (skill, resolve) = r.external_skill();
    let edited = serde_json::to_string(&Manifest::empty()).unwrap();
    let (root, content) = (r.root.clone(), edited.clone());
    let mut sources = Sources::new(Some(Arc::new(move |repo: &str| {
        write(&root, SHARED_PATH, &content);
        resolve(repo)
    })));

    assert_error(
        r.try_apply_at(&r.root, Some(with_skill(skill)), None, &mut sources),
        "Changed since observation",
    );

    assert_eq!(r.read(SHARED_PATH), edited);
    assert!(!r.root.join(PENDING).exists());
}

#[test]
fn f02_unchanged_outputs_are_checked_inside_the_transaction() {
    let r = Repo::new();
    write(&r.root, "AGENTS.md", "before");
    let observed = [(
        "AGENTS.md".to_string(),
        snapshot(&r.root, "AGENTS.md").unwrap(),
    )]
    .into();
    write(&r.root, "AGENTS.md", "concurrent");

    let result = with_lock(&r.root, STATE, || {
        transaction(&r.root, STATE, &[], &observed, || Ok(()))
    });

    assert_error(
        result.map_err(|e| e.to_string()),
        "Changed since observation",
    );
    assert_eq!(r.read("AGENTS.md"), "concurrent");
}

#[test]
fn f03_new_notes_in_a_local_skill_stay_untracked() {
    let r = Repo::new();
    let (skill, resolve) = r.external_skill();
    let mut sources = Sources::new(Some(resolve));
    r.try_apply_at(&r.root, None, Some(with_skill(skill)), &mut sources)
        .unwrap();
    let alias = r.root.join(".agents/skills/agent-env-local-personal");
    write(
        &fs::canonicalize(alias).unwrap(),
        "private-notes.txt",
        "private",
    );

    run_git(&r.root, &["add", "."]);

    assert_eq!(run_git(&r.root, &["ls-files"]), "");
    assert_eq!(r.check(), Ok(true));
}

#[test]
fn f03_local_exclusions_do_not_hide_a_shared_skill_in_another_worktree() {
    let r = Repo::new();
    let (skill, resolve) = r.external_skill();
    let mut sources = Sources::new(Some(resolve));
    run_git(&r.root, &["commit", "--allow-empty", "-qm", "initial"]);
    let other = r.base.join("other");
    run_git(
        &r.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            &other.to_string_lossy(),
        ],
    );
    r.try_apply_at(&r.root, None, Some(with_skill(skill.clone())), &mut sources)
        .unwrap();
    r.try_apply_at(&other, Some(with_skill(skill)), None, &mut sources)
        .unwrap();

    run_git(&other, &["add", "."]);

    let tracked = run_git(&other, &["ls-files"]);
    for path in [".agents/skills/personal/SKILL.md", SHARED_PATH] {
        assert!(
            tracked.lines().any(|line| line == path),
            "{path} not in {tracked}"
        );
    }
}

#[test]
fn f07_removing_a_file_and_its_receipt_is_detected() {
    let r = Repo::new();
    r.try_apply(Some(manifest(vec![])), None).unwrap();
    let mut lock = read_json(&r.root, SHARED_LOCK);
    lock["files"]
        .as_object_mut()
        .unwrap()
        .remove(DETAILS)
        .unwrap();
    r.write_lock(&lock);
    fs::remove_file(r.root.join(DETAILS)).unwrap();

    assert_error(r.check(), "Lock integrity mismatch");
    assert_error(r.try_apply(None, None), "Lock integrity mismatch");
}

#[test]
fn f07_legacy_lock_rebuilds_content_missing_from_its_receipts() {
    let r = Repo::new();
    r.try_apply(Some(manifest(vec![])), None).unwrap();
    let mut lock = read_json(&r.root, SHARED_LOCK);
    lock["files"]
        .as_object_mut()
        .unwrap()
        .remove(DETAILS)
        .unwrap();
    lock.as_object_mut().unwrap().remove("integrity");
    lock["schema"] = json!(1);
    r.write_lock(&lock);
    fs::remove_file(r.root.join(DETAILS)).unwrap();
    assert_eq!(r.check(), Ok(false));

    r.try_apply(None, None).unwrap();

    assert_eq!(r.read(DETAILS), "Details\n");
    assert_eq!(read_json(&r.root, SHARED_LOCK)["schema"], 2);
    assert_eq!(r.check(), Ok(true));
}

#[test]
fn f07_invalid_legacy_recipe_is_rejected() {
    let r = Repo::new();
    r.try_apply(Some(manifest(vec![])), None).unwrap();
    let manifest_key = read_json(&r.root, SHARED_LOCK)["manifest"].clone();
    r.write_lock(&json!({ "schema": 1, "manifest": manifest_key, "recipe": {}, "files": {} }));

    assert_error(r.check(), "recipe");
    assert_error(r.try_apply(None, None), "recipe");
}

const WORKING: &[u8] = b"working";
const NEXT: &[u8] = b"next";

fn startup_ok(_: &Path, _: &Path) -> Result<(), ShellError> {
    Ok(())
}

#[test]
fn f08_checksum_mismatch_has_no_effect() {
    let r = Repo::new();
    let result = activate_candidate_bytes(&r.root, NEXT, &"a".repeat(64), startup_ok);
    assert_error(result.map_err(|e| e.to_string()), "checksum mismatch");
    assert!(!r.root.join(".agent-env").exists());
    assert!(!r.root.join(".local").exists());
}

#[test]
fn f08_startup_failure_after_activation_restores_the_previous_binary() {
    let r = Repo::new();
    activate_candidate_bytes(&r.root, WORKING, &sha256_hex(WORKING), startup_ok).unwrap();
    // True only if the recovery journal was already on disk when the candidate went live.
    let journaled_while_active = Cell::new(false);
    let fails_once_active = |bin: &Path, _: &Path| {
        if bin.ends_with(BINARY) && fs::read(bin).unwrap() == NEXT {
            journaled_while_active.set(r.root.join(UPDATE_JOURNAL).exists());
            return Err(ShellError::runtime("post-activation startup failed"));
        }
        Ok(())
    };

    let result = activate_candidate_bytes(&r.root, NEXT, &sha256_hex(NEXT), fails_once_active);

    assert_error(result.map_err(|e| e.to_string()), "post-activation");
    assert!(journaled_while_active.get());
    assert_eq!(fs::read(r.root.join(BINARY)).unwrap(), WORKING);
    assert!(!r.root.join(UPDATE_JOURNAL).exists());
}

#[test]
fn f08_failed_restore_is_reported_and_stays_recoverable() {
    let r = Repo::new();
    activate_candidate_bytes(&r.root, WORKING, &sha256_hex(WORKING), startup_ok).unwrap();
    let previous = r.root.join(PREVIOUS);
    let fails_without_backup = |bin: &Path, _: &Path| {
        if bin.ends_with(BINARY) && fs::read(bin).unwrap() == NEXT {
            let _ = fs::remove_file(&previous);
            return Err(ShellError::runtime("startup failed"));
        }
        Ok(())
    };

    let result = activate_candidate_bytes(&r.root, NEXT, &sha256_hex(NEXT), fails_without_backup);

    assert_error(
        result.map_err(|e| e.to_string()),
        "startup failed; restoring the previous executable failed",
    );
    assert!(r.root.join(UPDATE_JOURNAL).exists());

    // With the backup back in place, the next run finishes the rollback.
    write_script(&previous, "working");
    let result =
        activate_candidate_bytes(&r.root, NEXT, &sha256_hex(NEXT), |bin, _| {
            match fs::read(bin).unwrap().as_slice() {
                NEXT => Err(ShellError::runtime("startup failed")),
                _ => Ok(()),
            }
        });
    assert_error(result.map_err(|e| e.to_string()), "startup failed");
    assert_eq!(fs::read(r.root.join(BINARY)).unwrap(), WORKING);
    assert!(!r.root.join(UPDATE_JOURNAL).exists());
}

#[test]
fn same_version_reinstall_repairs_permissions() {
    let r = Repo::new();
    write(&r.root, BINARY, "working");
    let mode = |r: &Repo| {
        fs::metadata(r.root.join(BINARY))
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode(&r) & 0o100, 0);

    assert!(activate_candidate_bytes(&r.root, WORKING, &sha256_hex(WORKING), startup_ok).unwrap());

    assert_eq!(mode(&r) & 0o100, 0o100);
}

#[test]
fn shared_skill_rejects_and_keeps_extra_files() {
    let r = Repo::new();
    r.try_apply(Some(manifest(vec![])), None).unwrap();
    write(&r.root, ".agents/skills/example/notes.md", "mine");
    assert_eq!(r.check(), Ok(false));

    assert_error(r.try_apply(None, None), "Unmanaged files in shared skill");

    assert_eq!(r.read(".agents/skills/example/notes.md"), "mine");
}

#[test]
fn conflicting_edit_blocks_only_its_own_rollback_until_resolved() {
    let r = Repo::new();
    let ops = ["AGENTS.md", "notes.md"].map(|path| {
        write(&r.root, path, "original");
        Op {
            path: path.to_string(),
            before: snapshot(&r.root, path).unwrap(),
            after: file_snap(b"replacement", 0o644),
        }
    });
    let result = with_lock(&r.root, STATE, || {
        transaction(&r.root, STATE, &ops, &BTreeMap::new(), || {
            write(&r.root, "AGENTS.md", "external edit");
            Err(ShellError::runtime("verification failed"))
        })
    });
    assert_error(result.map_err(|e| e.to_string()), "rollback blocked");
    assert_eq!(r.read("AGENTS.md"), "external edit");
    assert_eq!(r.read("notes.md"), "original");
    assert!(r.root.join(PENDING).exists());

    // Once the edit is out of the way, `recover` finishes the rollback.
    write(&r.root, "AGENTS.md", "replacement");
    with_lock(&r.root, STATE, || recover(&r.root, STATE)).unwrap();
    assert_eq!(r.read("AGENTS.md"), "original");
    assert!(!r.root.join(PENDING).exists());
}

#[test]
fn legacy_exclusion_that_hides_shared_output_blocks_apply() {
    let r = Repo::new();
    write(
        &r.root,
        ".git/info/exclude",
        "/.agents/skills/example/SKILL.md\n",
    );

    assert_error(
        r.try_apply(Some(manifest(vec![])), None),
        "hidden by a legacy per-file Git exclusion",
    );

    assert!(!r.root.join(SHARED_PATH).exists());
}

#[test]
fn f08_tampered_backup_is_never_restored() {
    let r = Repo::new();
    for bytes in [WORKING, NEXT] {
        activate_candidate_bytes(&r.root, bytes, &sha256_hex(bytes), startup_ok).unwrap();
    }
    write_script(&r.root.join(PREVIOUS), "tampered");

    let result = restore_previous(&r.root, startup_ok).map_err(|e| e.to_string());
    assert_error(result, "active or backup hash mismatch");
    assert_eq!(fs::read(r.root.join(BINARY)).unwrap(), NEXT);

    // Recovery of an interrupted update has the same rule.
    write(
        &r.root,
        UPDATE_JOURNAL,
        &json!({
            "schema": 1,
            "candidateHash": sha256_hex(NEXT),
            "previousHash": sha256_hex(WORKING),
        })
        .to_string(),
    );
    let fails = |_: &Path, _: &Path| Err(ShellError::runtime("startup failed"));
    let result = restore_previous(&r.root, fails).map_err(|e| e.to_string());
    assert_error(result, "verified previous executable is unavailable");
    assert_eq!(fs::read(r.root.join(BINARY)).unwrap(), NEXT);
    assert!(r.root.join(UPDATE_JOURNAL).exists());
}

#[test]
fn f08_interrupted_bad_activation_rolls_back_before_another_update() {
    let r = Repo::new();
    write_script_in(&r.root, PREVIOUS, "working");
    write_script_in(&r.root, BINARY, "bad");
    write(
        &r.root,
        UPDATE_JOURNAL,
        &json!({
            "schema": 1,
            "candidateHash": sha256_hex(b"bad"),
            "previousHash": sha256_hex(WORKING),
        })
        .to_string(),
    );
    let rejects_bad = |bin: &Path, _: &Path| match fs::read(bin).unwrap().as_slice() {
        b"bad" => Err(ShellError::runtime("startup failed")),
        _ => Ok(()),
    };

    let result = activate_candidate_bytes(&r.root, NEXT, &sha256_hex(NEXT), rejects_bad);

    assert_error(result.map_err(|e| e.to_string()), "startup failed");
    assert_eq!(fs::read(r.root.join(BINARY)).unwrap(), WORKING);
    assert!(!r.root.join(UPDATE_JOURNAL).exists());
}

fn write_script_in(root: &Path, rel: &str, content: &str) {
    write(root, rel, "");
    write_script(&root.join(rel), content);
}

#[test]
fn f10_restored_block_is_owned_and_user_text_is_kept() {
    let r = Repo::new();
    let owned = |r: &Repo| read_json(&r.root, SHARED_LOCK)["files"]["AGENTS.md"]["owned"].clone();
    let install = |r: &Repo| {
        install_project_profile(
            &r.root,
            &r.catalog,
            "example",
            ".",
            true,
            None,
            &mut Sources::default(),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    };
    install(&r).unwrap();
    let text = r.read("AGENTS.md");
    let end = text.find(END_MARKER).unwrap() + END_MARKER.len();
    let block = &text[text.find(BEGIN_MARKER).unwrap()..end];

    // A block that was already there is observed, not owned.
    let observed = format!("User text\n{block}\n");
    drop(r);
    let r = Repo::new();
    write(&r.root, "AGENTS.md", &observed);
    install(&r).unwrap();
    assert_eq!(owned(&r), false);

    // Once the user deletes it and AgentEnv writes it again, AgentEnv owns it.
    write(&r.root, "AGENTS.md", "User text\n");
    r.try_apply(None, None).unwrap();
    assert!(r.read("AGENTS.md").contains(BEGIN_MARKER));
    assert_eq!(owned(&r), true);

    remove_project_profile(
        &r.root,
        &r.catalog,
        "example",
        ".",
        true,
        &mut Sources::default(),
    )
    .unwrap();
    let after = r.read("AGENTS.md");
    assert!(after.starts_with("User text\n"));
    assert!(!after.contains(BEGIN_MARKER));
}

#[test]
fn profile_setup_and_apply_share_the_gortex_hook() {
    let r = Repo::new();
    let bin = r.path.isolate(&r.base);
    let log = r.base.join("tracked");
    write_script(
        &bin.join("gortex"),
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
    );

    install_project_profile(
        &r.root,
        &r.catalog,
        "example",
        ".",
        false,
        None,
        &mut Sources::default(),
    )
    .unwrap();
    apply_project_with_hooks(
        &r.root,
        &r.catalog,
        ApplyProjectOptions::default(),
        &mut Sources::default(),
    )
    .unwrap();

    let expected = format!("track {}\n", r.root.display()).repeat(2);
    assert_eq!(fs::read_to_string(log).unwrap(), expected);
}
