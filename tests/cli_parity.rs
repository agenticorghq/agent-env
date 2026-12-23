use std::fs;
use std::path::Path;
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

mod support;

fn init_git_repo(dir: &Path) {
    support::clear_git_env();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "CLI Test"][..],
        &["config", "user.email", "cli@agent-env.local"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(st.success());
    }
    fs::write(dir.join("README.md"), "# CLI Test\n").unwrap();
    for args in [
        &["add", "README.md"][..],
        &["commit", "-q", "-m", "init"][..],
    ] {
        let st = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(st.success());
    }
}

#[test]
fn cli_help_version_and_bootstrap_protocol() {
    let home = TempDir::new().unwrap();

    // Bare invocation prints help and exits 0
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Set up coding agents the same way in every repository"));

    // version and -v / --version
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .arg("version")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("agent-env "));

    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .arg("-v")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("agent-env "));

    // Hidden bootstrap-protocol contract used by install.sh
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .arg("bootstrap-protocol")
        .assert()
        .success()
        .stdout("agent-env-bootstrap-1\n");

    // Unknown flag exits 2 with ERROR: on stderr
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .arg("--definitely-unknown")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("ERROR:"));
}

#[test]
fn cli_profile_persona_skill_lists_json_and_quiet() {
    let home = TempDir::new().unwrap();

    // profile list --json
    let out = cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["profile", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let profiles: Value = serde_json::from_slice(&out).unwrap();
    assert!(profiles.as_array().unwrap().len() >= 5);

    // profile list -q prints bare IDs
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["profile", "list", "-q"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-backend"));

    // persona alias works
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["persona", "list", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("rust-developer"));

    // skill list --json and skill show
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["skill", "list", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("architecture-rules"));

    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["skill", "show", "architecture-rules", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"policy\""));
}

#[test]
fn cli_catalog_stdin_create_show_remove_and_profile_lifecycle() {
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    init_git_repo(repo.path());

    // Create custom inline skill + persona + profile via catalog create --stdin
    let patch = r#"{
      "schema": 1,
      "skills": {
        "demo-skill": {
          "policy": "auto",
          "files": {
            "SKILL.md": "---\nname: demo-skill\ndescription: Demo\n---\nDemo instructions.\n"
          }
        }
      },
      "specialists": {
        "demo-persona": {
          "description": "Demo specialist",
          "skills": ["demo-skill"],
          "body": "Be concise."
        }
      },
      "profiles": {
        "demo-profile": {
          "description": "Demo profile",
          "extends": [],
          "skills": ["demo-skill"],
          "agents": ["demo-persona"]
        }
      }
    }"#;

    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["catalog", "create", "--stdin"])
        .write_stdin(patch)
        .assert()
        .success();

    // catalog show --json includes demo-profile
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["catalog", "show", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-profile"));

    // Install custom profile in temp git repo (no network!)
    cargo_bin_cmd!("agent-env")
        .current_dir(repo.path())
        .env("HOME", home.path())
        .args(["profile", "install", "demo-profile", "--no-hooks"])
        .assert()
        .success();

    // apply --check exits 0 when clean
    cargo_bin_cmd!("agent-env")
        .current_dir(repo.path())
        .env("HOME", home.path())
        .args(["apply", "--check", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"clean\":true"));

    // Introduce drift -> apply --check exits 1!
    fs::write(
        repo.path().join(".agents/skills/demo-skill/SKILL.md"),
        "tampered",
    )
    .unwrap();
    cargo_bin_cmd!("agent-env")
        .current_dir(repo.path())
        .env("HOME", home.path())
        .args(["apply", "--check", "--json"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("\"clean\":false"));

    // info --json succeeds
    cargo_bin_cmd!("agent-env")
        .current_dir(repo.path())
        .env("HOME", home.path())
        .args(["info", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-profile"));

    // completion zsh prints dynamic registration snippet
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["completion", "zsh"])
        .assert()
        .success()
        .stdout(predicate::str::contains("COMPLETE=zsh agent-env"));

    // Dynamic completion via COMPLETE=zsh works with zero network
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .env("AGENT_ENV_CACHE_DIR", home.path().join(".cache/agent-env"))
        .args(["profile", "list", "-q"])
        .assert()
        .success();
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .env("AGENT_ENV_CACHE_DIR", home.path().join(".cache/agent-env"))
        .env("COMPLETE", "zsh")
        .env("_CLAP_COMPLETE_INDEX", "3")
        .args(["--", "agent-env", "profile", "show", "demo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("demo-profile"));

    // machine apply --check exits 1 before machine setup
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["machine", "apply", "--check", "--no-tools"])
        .assert()
        .code(1);

    // catalog remove cleans up
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["catalog", "remove", "profile", "demo-profile"])
        .assert()
        .success();
}

#[test]
fn cli_persona_model_and_tools_flags() {
    let home = TempDir::new().unwrap();
    let persona = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("agent-env");
        cmd.env("HOME", home.path()).arg("persona").args(args);
        cmd.assert()
    };

    persona(&[
        "create", "auditor", "--description", "Audits", "--skills", "api-security",
        "--model", "claude=sonnet", "--model", "codex=gpt-x",
        "--tools", "claude=Read,Agent(worker, researcher)",
        "--disallowed-tools", " claude = Edit ",
    ])
    .success();
    persona(&["create", "auditor", "--model", "codex="]).success();

    let out = persona(&["show", "auditor", "--json"]).success().get_output().stdout.clone();
    let shown: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(shown["model"], serde_json::json!({"claude": "sonnet"}));
    assert_eq!(
        shown["tools"],
        serde_json::json!({"claude": ["Read", "Agent(worker, researcher)"]})
    );
    persona(&["show", "auditor"])
        .success()
        .stdout(predicate::str::contains("Model: claude=sonnet"))
        .stdout(predicate::str::contains("Disallowed tools: claude=Edit"));

    // Mistakes fail with a message and save nothing.
    persona(&["create", "auditor", "--model", "sonnet"])
        .code(2)
        .stderr(predicate::str::contains("<agent>=<value>"));
    persona(&["create", "auditor", "--tools", "claude=,"])
        .code(2)
        .stderr(predicate::str::contains("use --tools claude= to clear it"));
    persona(&["create", "auditor", "--tools", "codex=shell"])
        .failure()
        .stderr(predicate::str::contains("not supported"));
    let after = persona(&["show", "auditor", "--json"]).success().get_output().stdout.clone();
    assert_eq!(out, after);
}

#[test]
fn cli_clearing_a_setting_of_an_unknown_persona_fails() {
    let home = TempDir::new().unwrap();
    cargo_bin_cmd!("agent-env")
        .env("HOME", home.path())
        .args(["persona", "create", "nobody", "--no-input", "--model", "claude="])
        .assert()
        .failure()
        .stderr(predicate::str::contains("requires description"));
    assert!(!home.path().join(".agent-env/catalog.json").exists());
}
