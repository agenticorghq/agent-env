//! Installing, updating, and shadowing of individual skills, driven through the real binary.
//!
//! A stand-in for `ssh` serves local repositories as `git@skills.test:<name>.git`, so these tests
//! cover the same SSH path that a private host uses, without a network.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use predicates::str::contains;
use serde_json::Value;
use tempfile::TempDir;

struct World {
    tmp: TempDir,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@agent-env.local"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn skill_md(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: About {name}\n---\n{body}\n")
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        for dir in ["home", "repo", "remotes"] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        let ssh = tmp.path().join("fake-ssh");
        fs::write(
            &ssh,
            format!(
                "#!/bin/sh\n[ \"$1\" = -G ] && exit 1\n[ -n \"$FAKE_OLD_SERVER\" ] && unset GIT_PROTOCOL\ncd '{}' && eval \"$2\"\n",
                tmp.path().join("remotes").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let world = Self { tmp };
        git(&world.repo(), &["init", "-q"]);
        world
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn repo(&self) -> PathBuf {
        self.tmp.path().join("repo")
    }

    /// Commit files to a remote and return the new commit.
    fn commit(&self, remote: &str, files: &[(&str, &str)]) -> String {
        let dir = self.tmp.path().join("remotes").join(format!("{remote}.git"));
        if !dir.exists() {
            fs::create_dir(&dir).unwrap();
            git(&dir, &["init", "-q", "-b", "main"]);
        }
        for (rel, body) in files {
            let full = dir.join(rel);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, body).unwrap();
        }
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "change"]);
        git(&dir, &["rev-parse", "HEAD"])
    }

    fn remote(&self, remote: &str, args: &[&str]) -> String {
        git(&self.tmp.path().join("remotes").join(format!("{remote}.git")), args)
    }

    fn run(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        self.command(args).assert()
    }

    fn command(&self, args: &[&str]) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("agent-env");
        cmd.current_dir(self.repo())
            .env("HOME", self.home())
            .env("AGENT_ENV_CACHE_DIR", self.home().join(".cache"))
            .env("GIT_SSH_COMMAND", self.tmp.path().join("fake-ssh"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .args(args);
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args).success().get_output().stdout.clone();
        serde_json::from_slice(&out).unwrap()
    }

    fn manifest(&self) -> Value {
        let raw = fs::read_to_string(self.repo().join(".agents/env.json")).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    fn installed(&self, name: &str) -> String {
        fs::read_to_string(self.repo().join(format!(".agents/skills/{name}/SKILL.md"))).unwrap()
    }
}

const PACK: &str = "git@skills.test:pack.git";

#[test]
fn installs_a_catalog_skill_by_name() {
    let w = World::new();
    w.run(&["skill", "install", "svelte-5", "--no-hooks"]).success();
    assert!(w.installed("svelte-5").contains("name: svelte-5"));
    let declared = &w.manifest()["skills"][0];
    assert_eq!(declared["name"], "svelte-5");
    assert!(declared.get("git").is_none());
    w.run(&["apply", "--check"]).success();

    // A second install changes nothing, and the skill can be removed again.
    w.run(&["skill", "install", "svelte-5", "--no-hooks"]).success();
    assert_eq!(w.manifest()["skills"].as_array().unwrap().len(), 1);
    w.run(&["skill", "remove", "svelte-5", "--no-hooks"]).success();
    assert!(!w.repo().join(".agents/skills/svelte-5").exists());

    w.run(&["skill", "install", "svelte-6", "--no-hooks"])
        .code(2)
        .stderr(contains("Unknown skill: svelte-6").and(contains("skill list")));
    w.run(&["skill", "install", "svelte-5", "--ref", "main", "--no-hooks"])
        .code(2)
        .stderr(contains("need a repository"));
}

#[test]
fn private_catalog_skills_become_discoverable_when_installed_by_name() {
    let w = World::new();
    w.run(&["skill", "install", "native-ios", "--no-hooks"]).success();
    assert!(w.repo().join(".claude/skills/native-ios/SKILL.md").exists());
    assert_eq!(w.manifest()["skills"][0]["policy"], "auto");
}

#[test]
fn finds_skills_in_a_repository() {
    let w = World::new();
    w.commit(
        "pack",
        &[
            ("skills/alpha/SKILL.md", &skill_md("alpha", "A")),
            ("skills/group/beta/SKILL.md", &skill_md("beta", "B")),
            (".claude/skills/alpha/SKILL.md", &skill_md("alpha", "copy")),
            ("docs/broken/SKILL.md", "no frontmatter"),
        ],
    );
    let listed = w.json(&["skill", "install", PACK, "--list", "--json"]);
    let paths: Vec<&str> = listed.as_array().unwrap().iter().map(|s| s["path"].as_str().unwrap()).collect();
    assert_eq!(paths, [".claude/skills/alpha", "skills/alpha", "skills/group/beta"]);
    assert_eq!(listed[1]["description"], "About alpha");

    w.run(&["skill", "install", PACK, "--no-hooks"])
        .code(2)
        .stderr(contains("choose one with --skill").and(contains("alpha, beta")));
    w.run(&["skill", "install", PACK, "--skill", "gamma", "--no-hooks"])
        .code(2)
        .stderr(contains("Available: alpha, beta"));
    assert!(!w.repo().join(".agents").exists());

    // `skills/` wins over the hidden copy.
    w.run(&["skill", "install", PACK, "--skill", "alpha", "--no-hooks"]).success();
    assert_eq!(w.manifest()["skills"][0]["git"]["path"], "skills/alpha");
    // A folder narrows the search.
    w.run(&["skill", "install", PACK, "--source-path", "skills/group", "--no-hooks"]).success();
    assert!(w.installed("beta").contains('B'));
}

#[test]
fn installs_a_repository_that_is_itself_a_skill() {
    let w = World::new();
    w.commit("solo", &[("SKILL.md", &skill_md("solo", "S")), ("ref/a.md", "extra")]);
    w.run(&["skill", "install", "git@skills.test:solo.git", "--no-hooks"]).success();
    assert_eq!(w.manifest()["skills"][0]["git"]["path"], ".");
    assert!(w.repo().join(".agents/skills/solo/ref/a.md").exists());
    w.run(&["apply", "--check"]).success();
}

#[test]
fn ambiguous_folders_are_reported() {
    let w = World::new();
    w.commit(
        "pack",
        &[
            ("one/alpha/SKILL.md", &skill_md("alpha", "1")),
            ("two/alpha/SKILL.md", &skill_md("alpha", "2")),
        ],
    );
    w.run(&["skill", "install", PACK, "--no-hooks"])
        .code(2)
        .stderr(contains("--source-path: one/alpha, two/alpha"));
}

#[test]
fn updates_only_the_skill_that_changed() {
    let w = World::new();
    let first = w.commit(
        "pack",
        &[
            ("skills/alpha/SKILL.md", &skill_md("alpha", "one")),
            ("skills/beta/SKILL.md", &skill_md("beta", "one")),
        ],
    );
    for name in ["alpha", "beta"] {
        w.run(&["skill", "install", PACK, "--skill", name, "--no-hooks"]).success();
    }
    w.run(&["skill", "outdated", "--check"]).success();

    // A commit that touches neither skill is not an update.
    w.commit("pack", &[("README.md", "hello")]);
    w.run(&["skill", "outdated", "--check"]).success();

    let third = w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    w.run(&["skill", "outdated", "--check"]).code(1).stdout(contains("alpha").and(contains("beta").not()));
    w.run(&["skill", "outdated"]).success();
    let rows = w.json(&["skill", "outdated", "--json"]);
    assert_eq!(rows[0]["status"], "outdated");
    assert_eq!(rows[0]["latest"], third.as_str());
    assert_eq!(rows[1]["status"], "current");

    w.run(&["skill", "update", "--dry-run", "--no-hooks"]).success().stdout(contains(&third[..8]));
    assert!(w.installed("alpha").contains("one"));
    w.run(&["skill", "update", "--no-hooks"]).success();
    assert!(w.installed("alpha").contains("two"));
    let skills = w.manifest()["skills"].clone();
    assert_eq!(skills[0]["git"]["revision"], third.as_str());
    assert_eq!(skills[1]["git"]["revision"], first.as_str());
    w.run(&["apply", "--check"]).success();
    w.run(&["skill", "update", "--no-hooks"]).success().stdout("");

    w.run(&["skill", "update", "nope", "--no-hooks"]).code(2).stderr(contains("not declared: nope"));
}

#[test]
fn follows_branches_tags_and_moved_folders_and_respects_pins() {
    let w = World::new();
    let first = w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    w.remote("pack", &["tag", "-a", "v1", "-m", "v1"]);
    w.remote("pack", &["checkout", "-q", "-b", "feat/next"]);
    let next = w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "next"))]);
    w.remote("pack", &["checkout", "-q", "main"]);

    // An annotated tag resolves to its commit.
    w.run(&["skill", "install", PACK, "--ref", "v1", "--no-hooks"]).success();
    assert_eq!(w.manifest()["skills"][0]["git"]["revision"], first.as_str());
    assert_eq!(w.manifest()["skills"][0]["git"]["ref"], "v1");

    w.run(&["skill", "update", "alpha", "--ref", "feat/next", "--no-hooks"]).success();
    assert_eq!(w.manifest()["skills"][0]["git"]["revision"], next.as_str());
    w.run(&["skill", "update", "alpha", "--ref", "missing", "--no-hooks"])
        .code(2)
        .stderr(contains("No branch or tag 'missing'"));
    w.run(&["skill", "update", "--ref", "main", "--no-hooks"]).code(2).stderr(contains("exactly one"));

    // An exact commit stays put.
    w.run(&["skill", "update", "alpha", "--revision", &first, "--no-hooks"]).success();
    assert!(w.installed("alpha").contains("one"));
    w.remote("pack", &["mv", "skills/alpha", "skills/renamed"]);
    let moved = w.commit("pack", &[("skills/renamed/SKILL.md", &skill_md("alpha", "moved"))]);
    w.run(&["skill", "update", "alpha", "--ref", "main", "--dry-run", "--no-hooks"])
        .success()
        .stdout(contains(&moved[..8]));
    assert_eq!(w.json(&["skill", "outdated", "--json"])[0]["status"], "pinned");
    w.run(&["skill", "update", "--no-hooks"]).success();
    assert!(w.installed("alpha").contains("one"));

    // Reinstalling from the same source replaces the declaration; the folder is found again.
    w.run(&["skill", "install", PACK, "--ref", "feat/next", "--no-hooks"]).success();
    w.remote("pack", &["branch", "-f", "feat/next", "main"]);
    w.run(&["skill", "update", "--no-hooks"]).success();
    let git = w.manifest()["skills"][0]["git"].clone();
    assert_eq!(git["path"], "skills/renamed");
    assert_eq!(git["revision"], moved.as_str());
}

#[test]
fn an_unreachable_source_does_not_block_other_updates() {
    let w = World::new();
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    w.commit("gone", &[("skills/beta/SKILL.md", &skill_md("beta", "one"))]);
    w.run(&["skill", "install", PACK, "--no-hooks"]).success();
    w.run(&["skill", "install", "git@skills.test:gone.git", "--no-hooks"]).success();
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    fs::remove_dir_all(w.tmp.path().join("remotes/gone.git")).unwrap();

    w.run(&["skill", "update", "--no-hooks"])
        .code(2)
        .stderr(contains("Could not check 1 skill(s): beta"));
    assert!(w.installed("alpha").contains("two"));
    assert!(w.installed("beta").contains("one"));
}

#[test]
fn installs_an_old_commit_from_a_host_that_refuses_fetching_by_sha() {
    let w = World::new();
    let first = w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    w.command(&["skill", "install", PACK, "--revision", &first, "--no-hooks"])
        .env("FAKE_OLD_SERVER", "1")
        .assert()
        .success();
    assert!(w.installed("alpha").contains("one"));
}

#[test]
fn changing_one_skill_keeps_the_rest_of_the_lock() {
    let w = World::new();
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    let catalog = |body: &str| {
        serde_json::json!({
            "schema": 1,
            "skills": {
                "team-rules": { "policy": "auto", "files": { "SKILL.md": skill_md("team-rules", body) } },
                "team-extra": { "policy": "auto", "files": { "SKILL.md": skill_md("team-extra", body) } }
            },
            "profiles": { "team": { "description": "Team", "skills": ["team-rules"] } }
        })
        .to_string()
    };
    let overlay = w.home().join(".agent-env/catalog.json");
    fs::create_dir_all(overlay.parent().unwrap()).unwrap();
    fs::write(&overlay, catalog("locked")).unwrap();
    w.run(&["profile", "install", "team", "--no-hooks"]).success();
    w.run(&["skill", "install", "team-extra", "--no-hooks"]).success();
    w.run(&["skill", "install", "team-rules", "--no-hooks"])
        .code(2)
        .stderr(contains("already installed at . by a profile"));

    // The catalog moves on, but adding a skill does not refresh what is locked.
    fs::write(&overlay, catalog("newer")).unwrap();
    w.run(&["skill", "install", PACK, "--no-hooks"]).success();
    assert!(w.installed("team-rules").contains("locked"));
    assert_eq!(w.json(&["skill", "outdated", "team-extra", "--json"])[0]["status"], "outdated");
    w.run(&["skill", "update", "team-extra", "--no-hooks"]).success();
    assert!(w.installed("team-extra").contains("newer"));
    assert!(w.installed("team-rules").contains("locked"));
    assert_eq!(w.json(&["skill", "outdated", "team-extra", "--json"])[0]["status"], "current");

    // A teammate without the custom profile can still change skills.
    fs::remove_file(&overlay).unwrap();
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    w.run(&["skill", "update", "alpha", "--no-hooks"]).success();
    w.run(&["skill", "remove", "alpha", "--no-hooks"]).success();
    assert!(!w.repo().join(".agents/skills/alpha").exists());
    assert!(w.installed("team-rules").contains("locked"));
    w.run(&["apply", "--check"]).success();
}

#[test]
fn removing_a_declaration_keeps_what_the_profile_provides() {
    let w = World::new();
    let sha = w.commit(
        "pack",
        &[
            ("skills/alpha/SKILL.md", &skill_md("alpha", "one")),
            ("skills/beta/SKILL.md", &skill_md("beta", "one")),
        ],
    );
    let overlay = w.home().join(".agent-env/catalog.json");
    fs::create_dir_all(overlay.parent().unwrap()).unwrap();
    let catalog = serde_json::json!({
        "schema": 1,
        "skills": {
            "alpha": { "policy": "auto", "git": { "repo": PACK, "revision": sha, "path": "skills/alpha" } },
            "team": { "policy": "auto", "files": { "SKILL.md": skill_md("team", "T") } }
        },
        "profiles": { "t": { "description": "T", "skills": ["alpha", "team"] } }
    });
    fs::write(&overlay, catalog.to_string()).unwrap();
    w.run(&["skill", "install", PACK, "--skill", "alpha", "--no-hooks"]).success();
    w.run(&["skill", "install", PACK, "--skill", "beta", "--no-hooks"]).success();
    w.run(&["profile", "install", "t", "--no-hooks"]).success();
    w.run(&["skill", "install", "team", "--manual", "--no-hooks"]).success();
    assert!(w.installed("team").contains("disable-model-invocation"));

    // The profile decides alpha's version, and that does not hold beta back.
    w.commit(
        "pack",
        &[
            ("skills/alpha/SKILL.md", &skill_md("alpha", "two")),
            ("skills/beta/SKILL.md", &skill_md("beta", "two")),
        ],
    );
    w.run(&["skill", "update", "--no-hooks"]).success().stderr(contains("alpha is also provided by a profile"));
    assert!(w.installed("alpha").contains("one"));
    assert!(w.installed("beta").contains("two"));
    w.run(&["skill", "update", "alpha", "--ref", "main", "--no-hooks"]).code(2);
    let mut moved = catalog.clone();
    moved["skills"]["alpha"]["git"]["revision"] = w.remote("pack", &["rev-parse", "HEAD"]).into();
    fs::write(&overlay, moved.to_string()).unwrap();
    w.run(&["update", "--no-hooks"]).code(2).stderr(contains("skill remove alpha --path ."));

    // Without the profile's catalog, removing the declarations leaves the profile's skills.
    fs::remove_file(&overlay).unwrap();
    for name in ["alpha", "beta", "team"] {
        w.run(&["skill", "remove", name, "--no-hooks"]).success();
    }
    assert!(w.installed("alpha").contains("one"));
    assert!(!w.installed("team").contains("disable-model-invocation"));
    assert!(!w.repo().join(".agents/skills/beta").exists());
    w.run(&["apply", "--check"]).success();
}

#[test]
fn warns_when_a_personal_skill_hides_the_repository_version() {
    let w = World::new();
    let personal = w.home().join(".claude/skills/svelte-5");
    fs::create_dir_all(&personal).unwrap();
    fs::write(personal.join("SKILL.md"), skill_md("svelte-5", "mine")).unwrap();

    w.run(&["skill", "install", "svelte-5", "--no-hooks"])
        .success()
        .stderr(contains("Claude Code will run your personal copy").and(contains("svelte-5")));
    assert_eq!(w.json(&["info", "--json"])["shadowedSkills"][0]["name"], "svelte-5");
    let check = w.json(&["apply", "--check", "--json"]);
    assert_eq!(check["shadowedSkills"][0]["name"], "svelte-5");
    w.run(&["apply", "--check"]).success().stderr(contains("personal copy"));

    // The same content is no conflict.
    fs::write(personal.join("SKILL.md"), w.installed("svelte-5")).unwrap();
    w.run(&["apply", "--no-hooks"]).success().stderr(contains("personal copy").not());
}

fn seed_machine_with_only(w: &World, skill: &str) {
    // Built-in machine skills come from GitHub; replace them with inline ones to stay offline.
    let names = [
        "agent-browser",
        "grill-me",
        "perfect-docs",
        "codebase-design",
        "improve-codebase-architecture",
        "prototype",
    ];
    let mut skills = serde_json::Map::new();
    for name in names {
        skills.insert(
            name.to_string(),
            serde_json::json!({ "policy": "auto", "files": { "SKILL.md": skill_md(name, skill) } }),
        );
    }
    let overlay = w.home().join(".agent-env/catalog.json");
    fs::create_dir_all(overlay.parent().unwrap()).unwrap();
    fs::write(overlay, serde_json::json!({ "schema": 1, "skills": skills }).to_string()).unwrap();
}

#[test]
fn machine_copies_of_profile_skills_stay_out_of_discovery() {
    let w = World::new();
    seed_machine_with_only(&w, "stub");
    w.run(&["machine", "apply", "--no-refresh", "--no-tools"]).success();
    let home = w.home();
    for name in ["architecture-rules", "engineering-protocol"] {
        assert!(!home.join(".claude/skills").join(name).exists());
        assert!(!home.join(".agents/skills").join(name).exists());
        assert!(home.join(".agent-env/library/skills").join(name).join("SKILL.md").exists());
    }
    assert!(home.join(".claude/skills/grill-me/SKILL.md").exists());
    let instructions = fs::read_to_string(home.join(".claude/CLAUDE.md")).unwrap();
    assert!(instructions.contains("~/.agent-env/library/skills/architecture-rules/SKILL.md"));
    w.run(&["machine", "apply", "--check", "--no-tools"]).success();
    // v0.2.0 rejects private skills here, and has to read this lock after `machine rollback`.
    let raw = fs::read_to_string(home.join(".agent-env/global.lock.json")).unwrap();
    let lock: Value = serde_json::from_str(&raw).unwrap();
    let skills = lock["recipe"]["skills"].as_array().unwrap();
    assert!(skills.iter().all(|s| s["policy"] != "private"));
    assert_eq!(skills.iter().filter(|s| s["library"] == true).count(), 2);

    // Asking for one by name brings it back.
    w.run(&["machine", "skill", "install", "architecture-rules", "--no-tools"]).success();
    assert!(home.join(".claude/skills/architecture-rules/SKILL.md").exists());
    assert!(!home.join(".agent-env/library/skills/architecture-rules").exists());
}

#[test]
fn machine_skills_install_and_update_from_git() {
    let w = World::new();
    seed_machine_with_only(&w, "stub");
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    w.run(&["machine", "skill", "install", PACK, "--no-tools"]).success();
    let file = w.home().join(".claude/skills/alpha/SKILL.md");
    assert!(fs::read_to_string(&file).unwrap().contains("one"));

    w.run(&["machine", "skill", "outdated", "--check"]).success();
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    w.run(&["machine", "skill", "outdated", "--check"]).code(1).stdout(contains("alpha"));
    w.run(&["machine", "skill", "update", "--dry-run"]).success();
    assert!(fs::read_to_string(&file).unwrap().contains("one"));
    w.run(&["machine", "skill", "update", "alpha", "--no-tools"]).success();
    assert!(fs::read_to_string(&file).unwrap().contains("two"));

    w.remote("pack", &["mv", "skills/alpha", "skills/moved"]);
    w.commit("pack", &[("skills/moved/SKILL.md", &skill_md("alpha", "three"))]);
    w.run(&["machine", "skill", "update", "alpha", "--ref", "main", "--no-tools"]).success();
    assert!(fs::read_to_string(&file).unwrap().contains("three"));

    // A source that cannot be fetched is not saved.
    let before = fs::read_to_string(w.home().join(".agent-env/catalog.json")).unwrap();
    w.run(&["machine", "skill", "install", "git@skills.test:none.git", "--skill", "x", "--source-path", "x", "--no-tools"])
        .code(2);
    assert_eq!(fs::read_to_string(w.home().join(".agent-env/catalog.json")).unwrap(), before);
}

#[test]
fn a_machine_update_that_cannot_be_applied_is_not_saved() {
    let w = World::new();
    seed_machine_with_only(&w, "stub");
    let saved = || fs::read_to_string(w.home().join(".agent-env/catalog.json")).unwrap();
    let file = w.home().join(".agents/skills/alpha/SKILL.md");
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "one"))]);
    w.run(&["machine", "skill", "install", PACK, "--manual", "--no-tools"]).success();
    let before = saved();

    // An edit in the way.
    w.commit("pack", &[("skills/alpha/SKILL.md", &skill_md("alpha", "two"))]);
    let installed = fs::read_to_string(&file).unwrap();
    fs::write(&file, "edited").unwrap();
    w.run(&["machine", "skill", "update", "--no-tools"]).failure();
    assert_eq!(saved(), before);
    fs::write(&file, installed).unwrap();
    w.run(&["machine", "skill", "outdated", "--check"]).code(1);
    w.run(&["machine", "skill", "update", "--no-tools"]).success();
    assert!(fs::read_to_string(&file).unwrap().contains("two"));

    // Content that this policy does not allow.
    let before = saved();
    w.commit("pack", &[("skills/alpha/agents/openai.yaml", "dependencies:\n  tools: []\n")]);
    w.run(&["machine", "skill", "update", "--dry-run", "--no-tools"]).failure();
    w.run(&["machine", "skill", "update", "--no-tools"]).failure().stderr(contains("alpha"));
    assert_eq!(saved(), before);
    w.run(&["machine", "apply", "--no-refresh", "--no-tools"]).success();
}
