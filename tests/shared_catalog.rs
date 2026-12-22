//! Repositories that pin a team catalog, driven through the CLI. A stand-in for `ssh` serves the
//! catalog from a local directory, so no test needs the network.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;

const SOURCE: &str = "git@git.example.test:acme/catalog.git";

struct World {
    tmp: TempDir,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn conflicting_merge(repo: &Path) {
    let merge = Command::new("git").args(["merge", "other"]).current_dir(repo).output().unwrap();
    let text = String::from_utf8_lossy(&merge.stdout);
    assert!(!merge.status.success() && text.contains("CONFLICT"), "{text}");
}

fn skill_md(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Test {name}\n---\n{body}\n")
}

fn catalog(description: &str) -> Value {
    json!({
        "schema": 1,
        "global": { "tools": [["sl", "sl"]] },
        "skills": { "billing-rules": { "policy": "auto", "path": "skills/billing-rules" } },
        "specialists": {
            "billing-reviewer": { "description": "Reviews billing", "skills": ["billing-rules"] }
        },
        "profiles": {
            "acme": {
                "description": description,
                "skills": ["billing-rules"],
                "agents": ["billing-reviewer"]
            }
        }
    })
}

impl World {
    fn new() -> Self {
        let world = Self { tmp: TempDir::new().unwrap() };
        for dir in ["catalog/team/skills/billing-rules", "home-a", "home-b", "repo"] {
            fs::create_dir_all(world.path(dir)).unwrap();
        }
        let ssh = world.path("ssh");
        // Arguments end with the remote command, e.g. `git-upload-pack 'acme/catalog.git'`.
        let script = format!(
            "#!/bin/sh\n[ -e '{0}/offline' ] && exit 1\nexec git upload-pack '{0}/catalog'\n",
            world.tmp.path().display()
        );
        fs::write(&ssh, script).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        git(&world.path("catalog"), &["init", "-q", "-b", "main"]);
        git(&world.path("catalog"), &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        world.publish("Acme stack", "Use integer cents.");
        git(&world.path("repo"), &["init", "-q"]);
        git(&world.path("repo"), &["config", "user.name", "T"]);
        git(&world.path("repo"), &["config", "user.email", "t@example.test"]);
        world
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn publish(&self, description: &str, rule: &str) -> String {
        let dir = self.path("catalog");
        fs::write(dir.join("team/catalog.json"), catalog(description).to_string()).unwrap();
        fs::write(
            dir.join("team/skills/billing-rules/SKILL.md"),
            skill_md("billing-rules", rule),
        )
        .unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "catalog"]);
        git(&dir, &["rev-parse", "HEAD"])
    }

    fn set_offline(&self) {
        fs::write(self.path("offline"), "").unwrap();
    }

    fn run_in(&self, home: &str, dir: &str, args: &[&str]) -> (bool, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-env"))
            .args(args)
            .current_dir(self.path(dir))
            .env("HOME", self.path(home))
            .env("AGENT_ENV_CACHE_DIR", self.path(home).join("cache"))
            .env("GIT_SSH_COMMAND", self.path("ssh"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8_lossy(&text).into_owned())
    }

    fn ok(&self, home: &str, args: &[&str]) -> String {
        let (ok, text) = self.run_in(home, "repo", args);
        assert!(ok, "{args:?} failed: {text}");
        text
    }

    fn fails(&self, home: &str, args: &[&str]) -> String {
        let (ok, text) = self.run_in(home, "repo", args);
        assert!(!ok, "{args:?} should fail: {text}");
        text
    }

    fn pin(&self) {
        self.ok("home-a", &["catalog", "use", SOURCE, "--source-path", "team", "--no-hooks"]);
    }

    fn json(&self, rel: &str) -> Value {
        serde_json::from_str(&fs::read_to_string(self.path("repo").join(rel)).unwrap()).unwrap()
    }

    fn skill(&self) -> String {
        fs::read_to_string(self.path("repo/.agents/skills/billing-rules/SKILL.md")).unwrap()
    }
}

#[test]
fn teammate_without_the_personal_catalog_can_install_update_and_work_offline() {
    let w = World::new();
    w.pin();
    let pin = &w.json(".agents/env.json")["catalog"];
    assert_eq!(pin["repo"], SOURCE);
    assert_eq!(pin["path"], "team");
    assert!(w.json(".agents/catalog.json")["catalog"].get("global").is_none());

    // From here on, a teammate with an empty home and no access to the catalog's repository.
    w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
    w.set_offline();
    let list = w.ok("home-b", &["profile", "list"]);
    assert!(list.lines().any(|l| l.starts_with("acme") && l.contains("shared")), "{list}");
    fs::create_dir_all(w.path("repo/apps/api")).unwrap();
    w.ok("home-b", &["update", "--no-hooks"]);
    w.ok("home-b", &["profile", "install", "acme", "--path", "apps/api", "--no-hooks"]);
    w.ok("home-b", &["apply", "--check"]);
    assert!(w.ok("home-b", &["info"]).contains("shared catalog: git@git.example.test"));
    assert!(w.skill().contains("integer cents"));
}

#[test]
fn update_moves_the_pin_and_refreshes_profiles() {
    let w = World::new();
    w.pin();
    w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
    let next = w.publish("Acme stack 2", "Use decimal strings.");

    w.ok("home-a", &["update", "--no-hooks"]);
    assert!(w.skill().contains("integer cents"), "update keeps the pin");

    w.ok("home-a", &["catalog", "update", "--dry-run"]);
    assert!(w.skill().contains("integer cents"), "a preview changes nothing");
    w.ok("home-a", &["catalog", "update", "--no-hooks"]);
    assert!(w.skill().contains("decimal strings"));
    assert_eq!(w.json(".agents/env.json")["catalog"]["revision"], next.as_str());
    w.ok("home-b", &["apply", "--check"]);
}

#[test]
fn an_exact_revision_stays_until_another_version_is_chosen() {
    let w = World::new();
    let first = git(&w.path("catalog"), &["rev-parse", "HEAD"]);
    let source = ["catalog", "use", SOURCE, "--source-path", "team", "--no-hooks"];
    w.ok("home-a", &[&source[..], &["--revision", &first]].concat());
    let next = w.publish("Newer", "New.");
    w.ok("home-a", &["catalog", "update", "--no-hooks"]);
    assert_eq!(w.json(".agents/env.json")["catalog"]["revision"], first.as_str());
    w.ok("home-a", &["catalog", "update", "--ref", "main", "--no-hooks"]);
    let pin = w.json(".agents/env.json")["catalog"].clone();
    assert_eq!((pin["revision"].as_str(), pin["ref"].as_str()), (Some(next.as_str()), Some("main")));
}

#[test]
fn personal_profiles_are_kept_out_of_a_shared_repository() {
    let w = World::new();
    w.ok("home-a", &["profile", "create", "mine", "--description", "Mine", "--skills", "engineering-protocol"]);
    let note = w.ok("home-a", &["profile", "install", "mine", "--no-hooks", "--harnesses", "codex"]);
    assert!(note.contains("catalog use"), "{note}");
    let err = w.fails("home-b", &["update", "--no-hooks"]);
    assert!(err.contains("Unknown profile: mine") && err.contains("catalog use"), "{err}");

    // Pinning a catalog that lacks an installed profile fails and changes nothing.
    let err = w.fails("home-a", &["catalog", "use", SOURCE, "--source-path", "team", "--no-hooks"]);
    assert!(err.contains("Unknown profile: mine") && err.contains("shared catalog"), "{err}");
    assert!(w.json(".agents/env.json").get("catalog").is_none());
    assert!(!w.path("repo/.agents/catalog.json").exists());

    w.ok("home-a", &["profile", "remove", "mine", "--no-hooks"]);
    w.pin();
    assert!(w.fails("home-a", &["profile", "install", "mine", "--no-hooks"]).contains("shared catalog"));
}

#[test]
fn personal_skills_still_come_from_the_personal_catalog() {
    let w = World::new();
    w.pin();
    let overlay = json!({
        "schema": 1,
        "skills": { "my-notes": { "policy": "auto", "files": { "SKILL.md": skill_md("my-notes", "x") } } }
    });
    fs::create_dir_all(w.path("home-a/.agent-env")).unwrap();
    fs::write(w.path("home-a/.agent-env/catalog.json"), overlay.to_string()).unwrap();
    w.ok("home-a", &["skill", "install", "my-notes", "--local", "--no-hooks"]);
    w.ok("home-a", &["skill", "install", "billing-rules", "--local", "--no-hooks"]);
    fs::create_dir_all(w.path("repo/apps/api")).unwrap();
    w.ok("home-a", &["skill", "install", "my-notes", "--local", "--path", "apps/api", "--no-hooks"]);
    w.ok("home-a", &["update", "--no-hooks"]);
    let err = w.fails("home-a", &["skill", "install", "my-notes", "--no-hooks"]);
    assert!(err.contains("--local"), "{err}");
    let list = w.ok("home-a", &["skill", "list"]);
    assert!(list.lines().any(|l| l.starts_with("my-notes") && l.contains("personal (--local)")), "{list}");
    assert!(w.ok("home-a", &["skill", "show", "my-notes"]).contains("personal (--local)"));

    // Losing the personal catalog is not a problem with the shared one.
    fs::remove_file(w.path("home-a/.agent-env/catalog.json")).unwrap();
    let err = w.fails("home-a", &["update", "--no-hooks"]);
    assert!(err.contains("Unknown skill: my-notes") && err.contains("skill remove"), "{err}");
    assert!(!err.contains("catalog update") && err.contains("--path"), "{err}");
    w.ok("home-a", &["skill", "remove", "my-notes", "--local", "--no-hooks"]);
    w.ok("home-a", &["skill", "remove", "my-notes", "--local", "--path", "apps/api", "--no-hooks"]);
    w.ok("home-a", &["update", "--no-hooks"]);
}

#[test]
fn a_pin_changed_by_hand_is_reported_as_drift() {
    let w = World::new();
    w.pin();
    w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
    let next = w.publish("Acme stack 2", "Use decimal strings.");
    let mut manifest = w.json(".agents/env.json");
    manifest["catalog"]["revision"] = json!(next);
    fs::write(w.path("repo/.agents/env.json"), manifest.to_string()).unwrap();

    let err = w.fails("home-b", &["apply", "--check"]);
    assert!(!err.contains("Unknown") && err.contains("Repository drift"), "{err}");
    w.ok("home-b", &["info"]);
    w.ok("home-b", &["update", "--no-hooks"]);
    assert!(w.skill().contains("decimal strings"));
    w.ok("home-b", &["apply", "--check"]);
}

#[test]
fn a_built_in_profile_with_a_personal_skill_is_noted() {
    let w = World::new();
    let overlay = json!({
        "schema": 1,
        "skills": { "engineering-protocol": {
            "policy": "auto", "files": { "SKILL.md": skill_md("engineering-protocol", "Mine.") }
        } },
    });
    fs::create_dir_all(w.path("home-a/.agent-env")).unwrap();
    w.ok("home-a", &["profile", "create", "plain", "--description", "P", "--skills", "engineering-protocol"]);
    let file = w.path("home-a/.agent-env/catalog.json");
    let mut saved: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    saved["skills"] = overlay["skills"].clone();
    fs::write(&file, saved.to_string()).unwrap();
    let note = w.ok("home-a", &["profile", "install", "plain", "--no-hooks", "--harnesses", "codex"]);
    assert!(note.contains("personal catalog: engineering-protocol, plain"), "{note}");
}

#[test]
fn completion_follows_the_repository_catalog() {
    let w = World::new();
    w.pin();
    w.ok("home-a", &["profile", "list"]);
    let complete = |dir: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_agent-env"))
            .args(["--", "agent-env", "profile", "install", ""])
            .current_dir(w.path(dir))
            .env("HOME", w.path("home-a"))
            .env("AGENT_ENV_CACHE_DIR", w.path("home-a/cache"))
            .env("COMPLETE", "zsh")
            .env("_CLAP_COMPLETE_INDEX", "3")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert!(complete("repo").contains("acme"));
    let elsewhere = complete("home-b");
    assert!(elsewhere.contains("svelte") && !elsewhere.contains("acme"), "{elsewhere}");
}

#[test]
fn showing_an_absent_personal_catalog_prints_a_usable_one() {
    let w = World::new();
    let shown: Value = serde_json::from_str(&w.ok("home-b", &["catalog", "show", "--json"])).unwrap();
    assert_eq!(shown, json!({ "schema": 1 }));
}

#[test]
fn an_edited_copy_is_never_used_and_a_missing_one_is_restored() {
    let w = World::new();
    w.pin();
    let file = w.path("repo/.agents/catalog.json");
    let original = fs::read_to_string(&file).unwrap();
    fs::write(&file, original.replace("Acme stack", "Tampered")).unwrap();
    assert!(w.fails("home-b", &["apply", "--check"]).contains("catalog.json"));
    assert!(w.fails("home-b", &["profile", "list"]).contains("delete it first"));
    let err = w.fails("home-b", &["profile", "install", "acme", "--no-hooks"]);
    assert!(err.contains(".agents/catalog.json (edited)"), "{err}");

    fs::remove_file(&file).unwrap();
    w.ok("home-b", &["apply", "--no-hooks"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
}

#[test]
fn a_file_that_agent_env_does_not_own_is_not_replaced() {
    let w = World::new();
    fs::create_dir_all(w.path("repo/.agents")).unwrap();
    fs::write(w.path("repo/.agents/catalog.json"), "{}").unwrap();
    let err = w.fails("home-a", &["catalog", "use", SOURCE, "--source-path", "team", "--no-hooks"]);
    assert!(err.contains(".agents/catalog.json (existing)"), "{err}");
    assert_eq!(fs::read_to_string(w.path("repo/.agents/catalog.json")).unwrap(), "{}");
}

#[test]
fn unuse_keeps_what_is_installed() {
    let w = World::new();
    w.pin();
    w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
    w.set_offline();
    w.ok("home-b", &["catalog", "unuse", "--no-hooks"]);
    assert!(!w.path("repo/.agents/catalog.json").exists());
    assert!(w.skill().contains("integer cents"));
    w.ok("home-b", &["apply", "--check"]);
    assert!(w.fails("home-b", &["catalog", "update"]).contains("does not use a shared catalog"));
}

#[test]
fn unusable_catalogs_are_explained() {
    let w = World::new();
    let err = w.fails("home-a", &["catalog", "use", SOURCE, "--no-hooks"]);
    assert!(err.contains("No catalog.json"), "{err}");
    let mut broken = catalog("x");
    broken["profiles"]["acme"]["skills"] = json!(["nope"]);
    fs::write(w.path("catalog/team/catalog.json"), broken.to_string()).unwrap();
    git(&w.path("catalog"), &["commit", "-qam", "broken"]);
    let err = w.fails("home-a", &["catalog", "use", SOURCE, "--source-path", "team"]);
    assert!(err.contains("Unknown skill: nope") && err.contains("Shared catalog"), "{err}");
    assert!(!w.path("repo/.agents").exists());
}

#[test]
fn rebuild_lock_combines_branches_that_use_a_shared_catalog() {
    // The other branch only installs something, or also moves the pin.
    for moves_pin in [false, true] {
        let w = World::new();
        let repo = w.path("repo");
        w.pin();
        w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
        let commit = |message: &str| {
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", message]);
        };
        commit("base");
        let start = git(&repo, &["branch", "--show-current"]);
        git(&repo, &["checkout", "-q", "-b", "other"]);
        if moves_pin {
            let newest = w.publish("Acme stack", "Use integer cents and a currency.");
            w.ok("home-a", &["catalog", "update", "--no-hooks"]);
            assert_eq!(w.json(".agents/env.json")["catalog"]["revision"], newest.as_str());
        }
        w.ok("home-a", &["profile", "install", "rust", "--no-hooks"]);
        commit("other");
        git(&repo, &["checkout", "-q", &start]);
        w.ok("home-a", &["profile", "install", "backend", "--no-hooks"]);
        commit("ours");
            conflicting_merge(&repo);

        // A teammate finishes the merge without the catalog's own repository.
        w.set_offline();
        w.fails("home-b", &["apply", "--no-hooks"]);
        w.ok("home-b", &["apply", "--rebuild-lock", "--no-hooks"]);
        assert_eq!(w.json(".agents/env.json")["components"]["."], json!(["acme", "backend", "rust"]));
        assert_eq!(w.json(".agents/env.json")["catalog"], w.json(".agents/catalog.json")["source"]);
        assert_eq!(w.skill().contains("currency"), moves_pin, "{}", w.skill());
        w.ok("home-b", &["apply", "--check"]);
        w.ok("home-b", &["profile", "remove", "acme", "--no-hooks"]);
        assert!(!repo.join(".agents/skills/billing-rules").exists());
    }
}

#[test]
fn an_edited_shared_catalog_can_be_replaced_but_not_kept() {
    let w = World::new();
    w.pin();
    let file = w.path("repo/.agents/catalog.json");
    let original = fs::read_to_string(&file).unwrap();
    let edited = original.replace("Acme stack", "My stack");
    assert_ne!(original, edited);
    fs::write(&file, &edited).unwrap();
    let text = w.ok("home-a", &["diff"]);
    assert!(text.contains("+") && text.contains("My stack") && text.contains("Acme stack"), "{text}");
    let text = w.fails("home-a", &["apply", "--keep", "--no-hooks"]);
    assert!(text.contains("can only be overwritten"), "{text}");
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
    w.ok("home-a", &["apply", "--overwrite", "--no-hooks"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
}

#[test]
fn rebuild_lock_stops_when_both_branches_moved_the_shared_catalog() {
    let w = World::new();
    let repo = w.path("repo");
    w.pin();
    let commit = |message: &str| {
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", message]);
    };
    commit("base");
    let start = git(&repo, &["branch", "--show-current"]);
    git(&repo, &["checkout", "-q", "-b", "other"]);
    w.publish("Acme stack", "Second.");
    w.ok("home-a", &["catalog", "update", "--no-hooks"]);
    commit("other");
    git(&repo, &["checkout", "-q", &start]);
    let newest = w.publish("Acme stack", "Third.");
    w.ok("home-a", &["catalog", "update", "--no-hooks"]);
    commit("ours");
    conflicting_merge(&repo);

    let before = fs::read_to_string(repo.join(".agents/env.json")).unwrap();
    let text = w.fails("home-b", &["apply", "--rebuild-lock", "--no-hooks"]);
    assert!(text.contains("shared catalog"), "{text}");
    assert_eq!(fs::read_to_string(repo.join(".agents/env.json")).unwrap(), before);

    // Choosing one side by hand is enough, also without the catalog's own repository.
    git(&repo, &["checkout", "--ours", ".agents/env.json"]);
    w.set_offline();
    w.ok("home-b", &["apply", "--rebuild-lock", "--no-hooks"]);
    assert_eq!(w.json(".agents/env.json")["catalog"]["revision"], newest.as_str());
    assert_eq!(w.json(".agents/catalog.json")["source"]["revision"], newest.as_str());
    w.ok("home-b", &["apply", "--check"]);
}

#[test]
fn rebuild_lock_combines_a_skill_added_by_name_with_a_profile_that_has_it() {
    let w = World::new();
    let repo = w.path("repo");
    w.pin();
    let commit = |message: &str| {
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", message]);
    };
    commit("base");
    let start = git(&repo, &["branch", "--show-current"]);
    git(&repo, &["checkout", "-q", "-b", "other"]);
    w.ok("home-a", &["profile", "install", "acme", "--no-hooks"]);
    commit("other");
    git(&repo, &["checkout", "-q", &start]);
    w.ok("home-a", &["skill", "install", "billing-rules", "--manual", "--no-hooks"]);
    commit("ours");
    conflicting_merge(&repo);

    w.ok("home-b", &["apply", "--rebuild-lock", "--no-hooks"]);
    w.ok("home-b", &["apply", "--check"]);
    assert!(w.skill().contains("disable-model-invocation: true"), "{}", w.skill());
    // Without the declaration, the profile still provides the skill, with its own policy.
    w.ok("home-b", &["skill", "remove", "billing-rules", "--no-hooks"]);
    assert!(!w.skill().contains("disable-model-invocation: true"), "{}", w.skill());
    w.ok("home-b", &["apply", "--check"]);
}
