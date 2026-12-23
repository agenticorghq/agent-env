use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use agent_env::engine::catalog::{
    CatalogRemoveKind, apply_catalog_patch, load_catalog, remove_catalog_entry,
    set_global_harnesses, upsert_profile, upsert_specialist,
};
use agent_env::engine::global::{
    cargo_operation, cargo_operation_with_options, detect_installed_harnesses, global_apply,
    global_check, is_tool_applicable_for_os,
};
use agent_env::engine::model::{
    Catalog, GitSource, Manifest, NativePlugin, Skill, built_in_catalog, stable_key,
};
use agent_env::engine::project::{
    ApplyProjectOptions, SHARED_LOCK, SHARED_PATH, apply_project, check_project,
    install_external_skill, install_project_plugin, install_project_profile, read_project,
    remove_external_skill, remove_project_profile,
};
use agent_env::engine::render::{BEGIN_MARKER, END_MARKER, empty_lock, seal_lock, validate_lock_value};
use agent_env::engine::sources::{GitUrlResolver, Sources};
use agent_env::engine::updater::{RELEASE_TAG_RE, activate_candidate_bytes, restore_previous};
use agent_env::shell::error::ShellError;
use agent_env::shell::fs_tx::{
    Op, file_snap, format_json_pretty, recover, sha256_hex, snapshot, transaction, with_lock,
};

mod support;

fn init_git_repo(dir: &Path) {
    support::clear_git_env();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["init", "-q"]);
    run(&["config", "user.name", "AgentEnv Test"]);
    run(&["config", "user.email", "test@agent-env.local"]);
    fs::write(dir.join("README.md"), "# Test Repo\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "initial"]);
}

fn create_local_git_source(base: &Path, files: &[(&str, &str)], sha256_repo: bool) -> (PathBuf, String) {
    support::clear_git_env();
    let repo_dir = base.join(if sha256_repo { "src-sha256" } else { "src-sha1" });
    fs::create_dir_all(&repo_dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    if sha256_repo {
        run(&["init", "-q", "--object-format=sha256"]);
    } else {
        run(&["init", "-q"]);
    }
    run(&["config", "user.name", "Upstream"]);
    run(&["config", "user.email", "up@agent-env.local"]);
    for (rel, content) in files {
        let full = repo_dir.join(rel);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(&full, content).unwrap();
    }
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "seed"]);
    let sha = run(&["rev-parse", "HEAD"]);
    (repo_dir, sha)
}

fn resolver_for(repo_dir: PathBuf) -> GitUrlResolver {
    Arc::new(move |_repo: &str| format!("file://{}", repo_dir.display()))
}

fn minimal_inline_catalog() -> Catalog {
    let mut base = built_in_catalog();
    // Keep all profiles/specialists self-contained with inline skills for fast offline tests
    for (name, spec) in base.skills.iter_mut() {
        if spec.git.is_some() {
            spec.git = None;
            let mut files = BTreeMap::new();
            files.insert(
                "SKILL.md".to_string(),
                format!("---\nname: {name}\ndescription: Test skill {name}\n---\nBody for {name}.\n"),
            );
            spec.files = Some(files);
        }
    }
    base
}

#[test]
fn f01_missing_declaration_with_lock_is_blocked() {
    let tmp = TempDir::new().unwrap();
    init_git_repo(tmp.path());
    let cat = minimal_inline_catalog();
    let mut sources = Sources::default();

    install_project_profile(tmp.path(), &cat, "rust-backend", ".", true, None, &mut sources)
        .expect("profile install should succeed");
    assert!(tmp.path().join(SHARED_PATH).exists());
    assert!(tmp.path().join(SHARED_LOCK).exists());

    // Delete .agents/env.json while keeping lock — must fail closed (F01)
    fs::remove_file(tmp.path().join(SHARED_PATH)).unwrap();
    let err = read_project(tmp.path()).err().expect("must fail when env.json is missing");
    assert!(
        err.to_string().contains("Missing shared declaration with existing lock"),
        "unexpected error: {err}"
    );
}

#[test]
fn f02_concurrent_edit_toctou_is_rejected() {
    let tmp = TempDir::new().unwrap();
    init_git_repo(tmp.path());
    let cat = minimal_inline_catalog();
    let mut sources = Sources::default();

    install_project_profile(tmp.path(), &cat, "rust-backend", ".", true, None, &mut sources)
        .unwrap();
    let cur = read_project(tmp.path()).unwrap();

    // Mutate .agents/env.json outside the transaction after snapshot was captured
    fs::write(tmp.path().join(SHARED_PATH), "{\"schema\":1,\"components\":{},\"skills\":[],\"plugins\":[]}\n").unwrap();

    let err = apply_project(
        tmp.path(),
        &cat,
        ApplyProjectOptions {
            shared: Some(cur.shared.clone()),
            expected_inputs: Some(cur.inputs),
            no_hooks: true,
            ..Default::default()
        },
        &mut sources,
    )
    .err()
    .expect("must detect concurrent edit");
    assert!(
        err.to_string().contains("Changed since observation"),
        "unexpected error: {err}"
    );
}

#[test]
fn f03_local_skills_use_reserved_prefix_and_git_exclude_without_hiding_shared() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    let (src_dir, sha) = create_local_git_source(
        tmp.path(),
        &[(
            "skills/my-ext/SKILL.md",
            "---\nname: my-ext\ndescription: External test skill\n---\nInstructions.\n",
        )],
        false,
    );
    let cat = minimal_inline_catalog();
    let mut sources = Sources::new(Some(resolver_for(src_dir)));

    install_project_profile(&repo, &cat, "rust-backend", ".", true, None, &mut sources).unwrap();
    install_external_skill(
        &repo,
        &cat,
        agent_env::engine::project::InstallExternalSkillArgs {
            repo: "example/skills",
            skill: "my-ext",
            source_path: "skills/my-ext",
            revision: Some(&sha),
            path: ".",
            manual: false,
            local: true,
            no_hooks: true,
        },
        &mut sources,
    )
    .unwrap();

    // Local alias uses reserved agent-env-local- prefix
    let alias = repo.join(".agents/skills/agent-env-local-my-ext");
    assert!(fs::symlink_metadata(&alias).unwrap().file_type().is_symlink());

    // git status --ignored check: local files ignored, shared files visible
    let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".agents/env.local.json"));
    assert!(exclude.contains(".agents/.local/"));
    assert!(exclude.contains("agent-env-local-*"));

    // Clean drift check passes
    let chk = check_project(&repo, &cat, false).unwrap();
    assert!(chk.clean, "drift should be empty: {:?}", chk.drift);

    // Removing external skill cleans up local alias
    remove_external_skill(&repo, &cat, "my-ext", ".", true, true, &mut sources).unwrap();
    assert!(fs::symlink_metadata(&alias).is_err());
}

#[test]
fn f07_lock_integrity_rejects_tampering_and_sha256_git_sources_work() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    // Test 64-hex SHA-256 Git upstream repository support!
    let (src_sha256, sha64) = create_local_git_source(
        tmp.path(),
        &[
            (
                "skills/sha256-skill/SKILL.md",
                "---\nname: sha256-skill\ndescription: SHA256 git skill\n---\nHello from SHA-256 repo.\n",
            ),
            ("LICENSE", "MIT License\n"),
        ],
        true,
    );
    assert_eq!(sha64.len(), 64);

    let cat = minimal_inline_catalog();
    let mut sources = Sources::new(Some(resolver_for(src_sha256)));
    install_external_skill(
        &repo,
        &cat,
        agent_env::engine::project::InstallExternalSkillArgs {
            repo: "agenticorghq/sha256-skills",
            skill: "sha256-skill",
            source_path: "skills/sha256-skill",
            revision: Some(&sha64),
            path: ".",
            manual: true,
            local: false,
            no_hooks: true,
        },
        &mut sources,
    )
    .unwrap();

    // Verify manual policy adaptation + UPSTREAM-LICENSE + AGENTENV-PROVENANCE.json
    let skill_md = fs::read_to_string(repo.join(".agents/skills/sha256-skill/SKILL.md")).unwrap();
    assert!(skill_md.contains("disable-model-invocation: true"));
    assert!(repo.join(".agents/skills/sha256-skill/UPSTREAM-LICENSE").exists());
    assert!(repo.join(".agents/skills/sha256-skill/AGENTENV-PROVENANCE.json").exists());
    assert!(repo.join(".agents/skills/sha256-skill/agents/openai.yaml").exists());

    // Tamper with lock integrity -> must be rejected (F07)
    let lock_path = repo.join(SHARED_LOCK);
    let mut lock_val: Value = serde_json::from_str(&fs::read_to_string(&lock_path).unwrap()).unwrap();
    lock_val["integrity"] = json!("0".repeat(64));
    fs::write(&lock_path, format_json_pretty(&lock_val).unwrap()).unwrap();
    let err = read_project(&repo).err().expect("tampered lock must fail");
    assert!(
        err.to_string().contains("Lock integrity mismatch"),
        "unexpected error: {err}"
    );
}

#[test]
fn f08_updater_activation_probe_failure_and_rollback() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let v1 = b"#!/bin/sh\necho 'agent-env 0.1.0 (v1)'\n";
    let h1 = sha256_hex(v1);
    let ok_probe = |_bin: &Path, _root: &Path| -> Result<(), ShellError> { Ok(()) };

    assert!(activate_candidate_bytes(root, v1, &h1, ok_probe).unwrap());
    // Idempotent second activation returns false
    assert!(!activate_candidate_bytes(root, v1, &h1, ok_probe).unwrap());

    // Activate v2 successfully
    let v2 = b"#!/bin/sh\necho 'agent-env 0.2.0 (v2)'\n";
    let h2 = sha256_hex(v2);
    assert!(activate_candidate_bytes(root, v2, &h2, ok_probe).unwrap());
    assert_eq!(fs::read(root.join(".local/bin/agent-env")).unwrap(), v2);
    assert_eq!(fs::read(root.join(".local/bin/agent-env.previous")).unwrap(), v1);

    // Failed probe on v3 leaves v2 untouched
    let v3 = b"#!/bin/sh\nexit 1\n";
    let h3 = sha256_hex(v3);
    let bad_probe = |_bin: &Path, _root: &Path| -> Result<(), ShellError> {
        Err(ShellError::runtime("Candidate failed startup"))
    };
    assert!(activate_candidate_bytes(root, v3, &h3, bad_probe).is_err());
    assert_eq!(fs::read(root.join(".local/bin/agent-env")).unwrap(), v2);

    // Rollback restores v1
    restore_previous(root, ok_probe).unwrap();
    assert_eq!(fs::read(root.join(".local/bin/agent-env")).unwrap(), v1);

    // Second rollback cleanly reports no further backup
    let err = restore_previous(root, ok_probe).err().unwrap();
    assert!(err.to_string().contains("No previous executable backup"));

    // Release tag regex supports SemVer + prerelease + 40/64-hex SHA tags
    assert!(RELEASE_TAG_RE.is_match("v0.1.0"));
    assert!(RELEASE_TAG_RE.is_match("v1.2.3-rc.1"));
    assert!(RELEASE_TAG_RE.is_match(&format!("agent-env-{}", "a".repeat(40))));
    assert!(RELEASE_TAG_RE.is_match(&format!("agent-env-{}", "b".repeat(64))));
    assert!(!RELEASE_TAG_RE.is_match("v0.1.0;rm -rf /"));
}

#[test]
fn f10_instruction_block_preserves_user_content_and_restores_cleanly() {
    let tmp = TempDir::new().unwrap();
    init_git_repo(tmp.path());
    fs::write(tmp.path().join("AGENTS.md"), "# My Repo Rules\n\nKeep me intact.\n").unwrap();

    let cat = minimal_inline_catalog();
    let mut sources = Sources::default();
    install_project_profile(tmp.path(), &cat, "rust-backend", ".", true, None, &mut sources).unwrap();

    let agents_md = fs::read_to_string(tmp.path().join("AGENTS.md")).unwrap();
    assert!(agents_md.contains("# My Repo Rules\n\nKeep me intact."));
    assert!(agents_md.contains(BEGIN_MARKER));
    assert!(agents_md.contains(END_MARKER));

    // Removing the profile strips ONLY the managed block and keeps user content intact
    remove_project_profile(tmp.path(), &cat, "rust-backend", ".", true, &mut sources).unwrap();
    let after = fs::read_to_string(tmp.path().join("AGENTS.md")).unwrap();
    assert!(after.contains("# My Repo Rules\n\nKeep me intact."));
    assert!(!after.contains(BEGIN_MARKER));
    assert!(!after.contains(END_MARKER));
}

#[test]
fn harnesses_filtering_generates_only_selected_harness_files() {
    let tmp = TempDir::new().unwrap();
    init_git_repo(tmp.path());
    let cat = minimal_inline_catalog();
    let mut sources = Sources::default();

    let only_codex = vec!["codex".to_string()];
    install_project_profile(
        tmp.path(),
        &cat,
        "rust-backend",
        ".",
        true,
        Some(&only_codex),
        &mut sources,
    )
    .unwrap();

    assert!(tmp.path().join("AGENTS.md").exists());
    assert!(tmp.path().join(".codex/agents").exists());
    assert!(!tmp.path().join("CLAUDE.md").exists());
    assert!(!tmp.path().join(".claude").exists());
    assert!(!tmp.path().join(".agents/agents").exists());
}

#[test]
fn cargo_toml_edit_lossless_merge_handles_comments_multiline_and_conflicts() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let cargo_dir = home.join(".cargo");
    fs::create_dir_all(&cargo_dir).unwrap();

    // SAFETY: single-threaded check using scoped CARGO_HOME inside temp home
    unsafe {
        std::env::set_var("CARGO_HOME", &cargo_dir);
    }

    // Multiline string containing fake `[build]` header + comments must be preserved losslessly
    let initial = r#"# Top comment
[env]
NOTE = """
[build]
not-a-header = true
"""

[build]
# Keep this comment!
jobs = 4
"#;
    fs::write(cargo_dir.join("config.toml"), initial).unwrap();

    let op = cargo_operation(home).unwrap().expect("should plan sccache addition");
    let after_bytes = agent_env::shell::fs_tx::snap_bytes(&op.after).unwrap();
    let after = String::from_utf8(after_bytes).unwrap();
    assert!(after.contains("# Top comment"));
    assert!(after.contains("# Keep this comment!"));
    assert!(after.contains("jobs = 4"));
    assert!(after.contains("rustc-wrapper = \"sccache\""));
    assert!(after.contains("not-a-header = true"));

    // Apply and re-check -> idempotent None
    fs::write(cargo_dir.join("config.toml"), &after).unwrap();
    assert!(cargo_operation(home).unwrap().is_none());

    // Conflicting wrapper -> must refuse to overwrite
    fs::write(cargo_dir.join("config.toml"), "[build]\nrustc-wrapper = \"mold\"\n").unwrap();
    let err = cargo_operation(home).expect_err("conflicting wrapper must fail");
    assert!(err.to_string().contains("Another Cargo rustc-wrapper"));

    // Linux mold linker merge: adds both sccache and [target.'cfg(target_os = "linux")'] mold flags
    assert!(is_tool_applicable_for_os("mold", "linux"));
    assert!(!is_tool_applicable_for_os("mold", "macos"));
    assert!(is_tool_applicable_for_os("sccache", "macos"));
    assert!(
        built_in_catalog()
            .global
            .tools
            .iter()
            .any(|[bin, formula]| bin == "mold" && formula == "mold")
    );

    fs::write(cargo_dir.join("config.toml"), initial).unwrap();
    let op = cargo_operation_with_options(home, true)
        .unwrap()
        .expect("should plan sccache + mold addition on linux");
    let after = String::from_utf8(agent_env::shell::fs_tx::snap_bytes(&op.after).unwrap()).unwrap();
    assert!(after.contains("# Top comment"));
    assert!(after.contains("# Keep this comment!"));
    assert!(after.contains("rustc-wrapper = \"sccache\""));
    assert!(after.contains("[target.'cfg(target_os = \"linux\")']"));
    assert!(after.contains("link-arg=-fuse-ld=mold"));

    // Idempotent once both are present
    fs::write(cargo_dir.join("config.toml"), &after).unwrap();
    assert!(cargo_operation_with_options(home, true).unwrap().is_none());

    // Appends to existing Linux rustflags without clobbering
    fs::write(
        cargo_dir.join("config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n\n[target.'cfg(target_os = \"linux\")']\n# Keep linux flag\nrustflags = [\"-C\", \"target-cpu=native\"]\n",
    )
    .unwrap();
    let op = cargo_operation_with_options(home, true)
        .unwrap()
        .expect("should append mold flag to existing rustflags");
    let after = String::from_utf8(agent_env::shell::fs_tx::snap_bytes(&op.after).unwrap()).unwrap();
    assert!(after.contains("# Keep linux flag"));
    assert!(after.contains("target-cpu=native"));
    assert!(after.contains("link-arg=-fuse-ld=mold"));

    // Existing explicit Linux target triple with mold is treated as already configured
    fs::write(
        cargo_dir.join("config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n\n[target.x86_64-unknown-linux-gnu]\nrustflags = [\"-C\", \"link-arg=-fuse-ld=mold\"]\n",
    )
    .unwrap();
    assert!(cargo_operation_with_options(home, true).unwrap().is_none());

    // Conflicting Linux linker -> must fail closed and refuse to overwrite
    fs::write(
        cargo_dir.join("config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n\n[target.'cfg(target_os = \"linux\")']\nrustflags = [\"-C\", \"link-arg=-fuse-ld=lld\"]\n",
    )
    .unwrap();
    let err = cargo_operation_with_options(home, true)
        .expect_err("conflicting linux linker must fail");
    assert!(err.to_string().contains("Another Cargo Linux linker"));

    unsafe {
        std::env::remove_var("CARGO_HOME");
    }
}

#[test]
fn catalog_overlay_crud_and_global_apply_no_tools() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let base = minimal_inline_catalog();

    // Create custom skill + persona + profile atomically
    let patch = json!({
        "schema": 1,
        "skills": {
            "my-custom-skill": {
                "policy": "auto",
                "files": {
                    "SKILL.md": "---\nname: my-custom-skill\ndescription: Custom\n---\nDo custom things.\n"
                }
            }
        },
        "specialists": {
            "my-custom-persona": {
                "description": "Owns custom domain",
                "skills": ["my-custom-skill"],
                "body": "Follow domain rules."
            }
        },
        "profiles": {
            "my-custom-profile": {
                "description": "Custom stack",
                "extends": ["rust-backend"],
                "skills": ["my-custom-skill"],
                "agents": ["my-custom-persona"]
            }
        }
    });
    let res = apply_catalog_patch(home, &base, &patch).unwrap();
    assert!(res.catalog.profiles.contains_key("my-custom-profile"));
    assert!(res.catalog.overlay.custom_profiles.contains("my-custom-profile"));

    // Enrich profile and specialist
    upsert_profile(home, &base, "my-custom-profile", &json!({ "description": "Updated stack" })).unwrap();
    upsert_specialist(home, &base, "my-custom-persona", &json!({ "body": "Updated body." })).unwrap();

    // Set global harnesses and run global_apply --no-tools
    let h_res = set_global_harnesses(home, &base, &["claude".to_string()]).unwrap();
    let mut sources = Sources::default();
    global_apply(home, &h_res.catalog, true, false, false, &mut sources).unwrap();
    assert!(home.join(".claude/CLAUDE.md").exists());
    assert!(!home.join(".codex/AGENTS.md").exists());
    assert!(!home.join(".gemini/GEMINI.md").exists());

    // Global check is clean with --no-tools
    let chk = global_check(home, &h_res.catalog, false, true).unwrap();
    assert!(chk.clean, "global drift: {:?}", chk.drift);

    // Detect installed harnesses sees .claude
    let detected = detect_installed_harnesses(home);
    assert!(detected.contains(&"claude".to_string()));

    // Cleanly remove overlay entries
    remove_catalog_entry(home, &base, CatalogRemoveKind::Profile, "my-custom-profile", false).unwrap();
    remove_catalog_entry(home, &base, CatalogRemoveKind::Specialist, "my-custom-persona", false).unwrap();
    remove_catalog_entry(home, &base, CatalogRemoveKind::Skill, "my-custom-skill", false).unwrap();
    let reloaded = load_catalog(home, &base).unwrap();
    assert!(!reloaded.profiles.contains_key("my-custom-profile"));
}

#[test]
fn transaction_rollback_and_recover_restore_original_files() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.txt"), "original-a").unwrap();

    let ops = vec![
        Op {
            path: "a.txt".to_string(),
            before: snapshot(root, "a.txt").unwrap(),
            after: file_snap(b"modified-a", 0o644),
        },
        Op {
            path: "b.txt".to_string(),
            before: None,
            after: file_snap(b"new-b", 0o644),
        },
    ];
    let inputs = BTreeMap::new();
    let err = with_lock(root, ".agents/.state", || {
        transaction(root, ".agents/.state", &ops, &inputs, || {
            Err(ShellError::runtime("simulated verify failure"))
        })
    })
    .expect_err("transaction must roll back on verify error");
    assert!(err.to_string().contains("simulated verify failure"));
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "original-a");
    assert!(!root.join("b.txt").exists());

    // Recover when no pending transaction exists reports no matching pending transaction
    let rec_err = with_lock(root, ".agents/.state", || recover(root, ".agents/.state"))
        .expect_err("recover with no pending tx should report error");
    assert!(rec_err.to_string().contains("No matching pending transaction"));

    // Empty lock roundtrip validates cleanly
    let lock = empty_lock();
    let val = serde_json::to_value(&lock).unwrap();
    validate_lock_value(&val, false).unwrap();
    assert_eq!(stable_key(&Manifest::empty()).unwrap().len(), 64);

    // Silence unused imports in edge builds
    let _ = (
        std::any::type_name::<GitSource>(),
        std::any::type_name::<NativePlugin>(),
        std::any::type_name::<Skill>(),
        seal_lock,
        install_project_plugin::<bool>,
    );
}

#[test]
fn f09_antigravity_plugin_json_and_manifest_path_check() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_git_repo(&repo);

    // Build an Antigravity plugin with .antigravity-plugin/plugin.json
    let (src_dir, sha) = create_local_git_source(
        tmp.path(),
        &[(
            "plugins/demo/.antigravity-plugin/plugin.json",
            "{\"name\":\"demo\",\"version\":\"1.0.0\"}\n",
        )],
        false,
    );

    // Create a fake `agy` validator in a temp bin dir
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let fake_agy = bin_dir.join("agy");
    fs::write(
        &fake_agy,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"agy 1.0.0\"; exit 0; fi\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&fake_agy, fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    unsafe {
        std::env::set_var("PATH", format!("{}:{orig_path}", bin_dir.display()));
    }

    let cat = minimal_inline_catalog();
    let mut sources = Sources::new(Some(resolver_for(src_dir)));
    let res = install_project_plugin(
        &repo,
        &cat,
        agent_env::engine::project::InstallProjectPluginArgs {
            id: "demo",
            source: "example/plugins",
            agent: "antigravity",
            source_path: Some("plugins/demo"),
            revision: Some(&sha),
            local: false,
            no_hooks: true,
        },
        &mut sources,
    );

    unsafe {
        std::env::set_var("PATH", orig_path);
    }

    res.expect("Antigravity plugin with .antigravity-plugin/plugin.json should validate and activate");
    assert!(repo.join(".agents/plugins/demo/.antigravity-plugin/plugin.json").exists());
}
