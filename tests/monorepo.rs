//! Skill placement in repositories with several components.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

use agent_env::engine::conflicts::Resolution;
use agent_env::engine::model::{
    Catalog, GitSource, Recipe, RecipeScope, Skill, SkillLayout, built_in_catalog, stable_key,
};
use agent_env::engine::project::{
    ApplyProjectOptions, SHARED_LOCK, ShadowedSkill, apply_project, check_project, install_project_profile,
    read_project, remove_project_profile, shadow_warning,
};
use agent_env::engine::render::{compile_repo, seal_lock};
use agent_env::engine::sources::Sources;
use agent_env::shell::error::ShellError;
use agent_env::shell::fs_tx::format_json_pretty;

fn repo(components: &[&str]) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let ok = Command::new("git").args(["init", "-q"]).current_dir(tmp.path()).status().unwrap();
    assert!(ok.success());
    for c in components {
        fs::create_dir_all(tmp.path().join(c)).unwrap();
    }
    tmp
}

fn inline_catalog() -> Catalog {
    let mut cat = built_in_catalog();
    for (name, spec) in cat.skills.iter_mut().filter(|(_, s)| s.git.is_some()) {
        spec.git = None;
        spec.files = Some(BTreeMap::from([(
            "SKILL.md".to_string(),
            format!("---\nname: {name}\ndescription: Test {name}\n---\nBody.\n"),
        )]));
    }
    cat
}

fn edit_skill(cat: &mut Catalog, name: &str) {
    let files = cat.skills.get_mut(name).unwrap().files.as_mut().unwrap();
    files.get_mut("SKILL.md").unwrap().push_str("Newer text.\n");
}

fn install(root: &Path, cat: &Catalog, profile: &str, path: &str) {
    install_project_profile(root, cat, profile, path, true, None, &mut Sources::default()).unwrap();
}

fn update(root: &Path, cat: &Catalog, update: bool) {
    let opts = ApplyProjectOptions { update, ..Default::default() };
    apply_project(root, cat, opts, &mut Sources::default()).unwrap();
}

fn lock(root: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(root.join(SHARED_LOCK)).unwrap()).unwrap()
}

/// Rewrite the repository as an earlier version would have left it, with a copy per component.
fn make_legacy(root: &Path, cat: &Catalog) {
    let cur = read_project(root).unwrap();
    let mut recipe: Recipe = serde_json::from_value(cur.shared_lock.recipe.clone().unwrap()).unwrap();
    recipe.skill_layout = None;
    let sealed = seal_lock(
        stable_key(&cur.shared).unwrap(),
        Some(serde_json::to_value(&recipe).unwrap()),
        cur.shared_lock.files.clone(),
    )
    .unwrap();
    fs::write(root.join(SHARED_LOCK), format_json_pretty(&sealed).unwrap()).unwrap();
    update(root, cat, false);
}

/// Agent files in a component. Git does not track the empty directories that a move leaves behind.
fn holds_files(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let is_dir = e.file_type().unwrap().is_dir();
            !is_dir || holds_files(&e.path())
        })
    })
}

#[test]
fn components_share_one_copy_at_the_root() {
    let tmp = repo(&["apps/web", "apps/admin"]);
    let root = tmp.path();
    let cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    install(root, &cat, "react", "apps/admin");

    assert!(root.join(".agents/skills/svelte-5/SKILL.md").is_file());
    assert!(root.join(".agents/skills/web-engineering/SKILL.md").is_file());
    assert!(root.join(".claude/skills/svelte-5/SKILL.md").is_file());
    for c in ["apps/web", "apps/admin"] {
        assert!(!holds_files(&root.join(c).join(".agents")));
        assert!(!holds_files(&root.join(c).join(".claude")));
    }
    let doc = fs::read_to_string(root.join("apps/web/AGENTS.md")).unwrap();
    assert!(doc.contains("svelte-5"), "{doc}");
    let agents = fs::read_dir(root.join(".claude/agents")).unwrap();
    for entry in agents {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in text.lines().filter_map(|l| l.strip_prefix("- ")).filter(|l| l.ends_with("/SKILL.md")) {
            assert!(root.join(line).is_file(), "dangling reference {line}");
        }
    }
    assert!(check_project(root, &cat, false).unwrap().clean);

    // Removing one component keeps what the other still uses.
    remove_project_profile(root, &cat, "svelte", "apps/web", true, &mut Sources::default()).unwrap();
    assert!(!root.join(".agents/skills/svelte-5").exists());
    assert!(root.join(".agents/skills/web-engineering/SKILL.md").is_file());
    assert!(check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn components_with_different_versions_keep_their_own_copy() {
    let tmp = repo(&["apps/web", "apps/admin"]);
    let root = tmp.path();
    let mut cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    edit_skill(&mut cat, "web-engineering");
    install(root, &cat, "react", "apps/admin");

    let read = |p: &str| fs::read_to_string(root.join(p).join(".agents/skills/web-engineering/SKILL.md"));
    assert!(!read("apps/web").unwrap().contains("Newer"));
    assert!(read("apps/admin").unwrap().contains("Newer"));
    assert!(read(".").is_err());
    assert!(root.join("apps/web/.claude/skills/web-engineering/SKILL.md").is_file());

    // `update` brings every component to the same version, so one copy is enough again.
    update(root, &cat, true);
    assert!(read(".").unwrap().contains("Newer"));
    assert!(!holds_files(&root.join("apps/web/.agents")));
}

#[test]
fn root_version_wins_the_root_directory() {
    let tmp = repo(&["apps/web"]);
    let root = tmp.path();
    let mut cat = inline_catalog();
    install(root, &cat, "svelte", ".");
    assert!(lock(root)["recipe"].get("skillLayout").is_none());
    edit_skill(&mut cat, "web-engineering");
    install(root, &cat, "react", "apps/web");

    assert_eq!(lock(root)["recipe"]["skillLayout"], "root");
    let read = |p: &str| fs::read_to_string(root.join(p).join(".agents/skills/web-engineering/SKILL.md"));
    assert!(!read(".").unwrap().contains("Newer"));
    assert!(read("apps/web").unwrap().contains("Newer"));
}

#[test]
fn older_locks_keep_their_layout_until_update() {
    let tmp = repo(&["apps/web", "apps/admin"]);
    let root = tmp.path();
    let cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    make_legacy(root, &cat);
    assert!(root.join("apps/web/.agents/skills/svelte-5/SKILL.md").is_file());
    let doc = fs::read_to_string(root.join("apps/web/AGENTS.md")).unwrap();
    assert!(doc.contains("the relevant local skills"), "{doc}");

    install(root, &cat, "react", "apps/admin");
    assert!(root.join("apps/admin/.agents/skills/web-engineering/SKILL.md").is_file());
    assert!(!holds_files(&root.join(".agents/skills")));

    update(root, &cat, true);
    assert!(root.join(".agents/skills/svelte-5/SKILL.md").is_file());
    assert!(!holds_files(&root.join("apps/web/.agents")));
    assert!(!holds_files(&root.join("apps/admin/.claude")));
    assert!(check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn personal_component_skills_are_linked_from_the_root() {
    let tmp = repo(&["apps/web"]);
    let cat = inline_catalog();
    let mut manifest = agent_env::engine::model::Manifest::empty();
    manifest.components.insert("apps/web".to_string(), vec!["svelte".to_string()]);
    let recipe = agent_env::engine::model::build_recipe(&cat, &manifest, false).unwrap();
    let prior = agent_env::engine::render::empty_lock();
    let wanted =
        compile_repo(tmp.path(), &recipe, &prior, &mut Sources::default(), true, None).unwrap();
    assert!(wanted.contains_key(".agents/skills/agent-env-local-svelte-5"));
    assert!(wanted.contains_key(".claude/skills/agent-env-local-svelte-5"));
    assert!(wanted.keys().all(|k| !k.starts_with("apps/")), "{:?}", wanted.keys());
}

#[test]
fn only_different_content_in_the_same_directory_keeps_a_skill_in_its_component() {
    let skill = |policy: &str, git_ref: &str| Skill {
        name: "s".to_string(),
        policy: policy.to_string(),
        git: Some(GitSource {
            repo: "acme/s".to_string(),
            revision: "a".repeat(40),
            path: ".".to_string(),
            git_ref: Some(git_ref.to_string()),
        }),
        files: None,
    };
    let homes = |web: Skill, admin: Skill| {
        let scope = |path: &str, skill: Skill| RecipeScope {
            path: path.to_string(),
            profiles: vec![],
            profile_skills: None,
            skills: vec![skill],
            agents: vec![],
        };
        let recipe = Recipe {
            version: "1".to_string(),
            architecture: String::new(),
            harnesses: None,
            skill_layout: Some(SkillLayout::Root),
            scopes: vec![scope("web", web), scope("admin", admin)],
            plugins: vec![],
        };
        let home = |i: usize| {
            let scope: &RecipeScope = &recipe.scopes[i];
            recipe.skill_home(scope, &scope.skills[0]).to_string()
        };
        [home(0), home(1)]
    };
    // The same commit reached through another branch, and a private copy next to a visible one.
    assert_eq!(homes(skill("auto", "main"), skill("auto", "v1")), [".", "."]);
    assert_eq!(homes(skill("auto", "main"), skill("private", "main")), [".", "."]);
    assert_eq!(homes(skill("auto", "main"), skill("manual", "main")), ["web", "admin"]);
}

#[test]
fn switching_harnesses_keeps_an_older_layout() {
    let tmp = repo(&["apps/web"]);
    let root = tmp.path();
    let cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    make_legacy(root, &cat);
    // An edited manifest no longer matches the lock.
    let path = root.join(".agents/env.json");
    let mut manifest: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    manifest["harnesses"] = serde_json::json!(["codex"]);
    fs::write(&path, manifest.to_string()).unwrap();
    update(root, &cat, false);
    assert!(root.join("apps/web/.agents/skills/svelte-5/SKILL.md").is_file());
    assert!(!holds_files(&root.join(".agents/skills")));
}

#[test]
fn a_personal_copy_is_named_once_for_several_components() {
    let shadowed = |path: &str| ShadowedSkill {
        name: "br".to_string(),
        path: format!("{path}/.agents/skills/br"),
        personal_path: "/home/me/.claude/skills/br".to_string(),
    };
    let text = shadow_warning(&[shadowed("web"), shadowed("admin")]).unwrap();
    assert_eq!(text.matches("skills/br)").count(), 1, "{text}");
}

fn git(root: &Path, args: &[&str]) -> bool {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    out.status.success()
}

fn commit(root: &Path, message: &str) {
    assert!(git(root, &["add", "-A"]) && git(root, &["commit", "-q", "-m", message]));
}

fn rebuild(root: &Path, cat: &Catalog) {
    let opts = ApplyProjectOptions { rebuild_lock: true, ..Default::default() };
    apply_project(root, cat, opts, &mut Sources::default()).unwrap();
}

fn resolution(root: &Path, keep: Option<&[&str]>, overwrite: Option<&[&str]>) -> Resolution {
    let own = |l: Option<&[&str]>| l.map(|l| l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    Resolution::new(root, own(keep).as_deref(), own(overwrite).as_deref()).unwrap()
}

#[test]
fn a_kept_file_stops_its_skill_from_moving_away() {
    let old = "apps/web/.agents/skills/svelte-5/SKILL.md";
    let new = ".agents/skills/svelte-5/SKILL.md";
    for drop_it in [false, true] {
        let tmp = repo(&["apps/web"]);
        let root = tmp.path();
        let cat = inline_catalog();
        install(root, &cat, "svelte", "apps/web");
        make_legacy(root, &cat);
        fs::write(root.join(old), "Mine.\n").unwrap();
        let apply = |update: bool, resolution: Resolution| {
            let opts = ApplyProjectOptions { update, resolution, ..Default::default() };
            apply_project(root, &cat, opts, &mut Sources::default())
        };
        apply(false, resolution(root, Some(&[]), None)).unwrap();
        // The choice also counts when it is made in the same command, or was made before.
        for choice in [resolution(root, Some(&[]), None), Resolution::default()] {
            let err = apply(true, choice).err().unwrap().to_string();
            assert!(err.contains(old) && err.contains(&format!("{old} -> {new}")), "{err}");
            assert_eq!(fs::read_to_string(root.join(old)).unwrap(), "Mine.\n");
            assert!(!holds_files(&root.join(".agents/skills")));
        }
        if drop_it {
            fs::remove_file(root.join(old)).unwrap();
            apply(true, Resolution::default()).unwrap();
            assert_ne!(fs::read_to_string(root.join(new)).unwrap(), "Mine.\n");
        } else {
            fs::create_dir_all(root.join(new).parent().unwrap()).unwrap();
            fs::rename(root.join(old), root.join(new)).unwrap();
            apply(true, resolution(root, Some(&[new]), None)).unwrap();
            assert_eq!(fs::read_to_string(root.join(new)).unwrap(), "Mine.\n");
            assert_eq!(lock(root)["files"][new]["kept"], true);
        }
        assert!(!holds_files(&root.join("apps/web/.agents")));
        assert!(!holds_files(&root.join("apps/web/.claude")));
        assert!(check_project(root, &cat, false).unwrap().clean);
    }
}

#[test]
fn a_kept_file_stops_components_from_getting_their_own_copies() {
    let tmp = repo(&["apps/web", "apps/admin"]);
    let root = tmp.path();
    let mut cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    install(root, &cat, "svelte", "apps/admin");
    let file = ".agents/skills/svelte-5/SKILL.md";
    fs::write(root.join(file), "Mine.\n").unwrap();
    edit_skill(&mut cat, "svelte-5");
    let opts = ApplyProjectOptions {
        resolution: resolution(root, Some(&[]), None),
        refresh_shared: vec![("apps/web".to_string(), "svelte-5".to_string())],
        ..Default::default()
    };
    let err = apply_project(root, &cat, opts, &mut Sources::default()).err().unwrap().to_string();
    assert!(
        err.contains(&format!("{file} -> apps/admin/{file} and apps/web/{file}")),
        "{err}"
    );
    assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "Mine.\n");
    // Removing the skill is not a move: the file stays, as documented.
    let opts = || ApplyProjectOptions { resolution: resolution(root, Some(&[]), None), ..Default::default() };
    apply_project(root, &cat, opts(), &mut Sources::default()).unwrap();
    for path in ["apps/web", "apps/admin"] {
        remove_project_profile(root, &cat, "svelte", path, true, &mut Sources::default()).unwrap();
    }
    assert_eq!(fs::read_to_string(root.join(file)).unwrap(), "Mine.\n");
}

#[test]
fn rebuild_lock_owns_what_git_moved_along_with_a_migrated_layout() {
    for migration_is_ours in [false, true] {
        let tmp = repo(&["apps/web"]);
        let root = tmp.path();
        let cat = inline_catalog();
        install(root, &cat, "svelte", "apps/web");
        make_legacy(root, &cat);
        commit(root, "base");
        assert!(git(root, &["branch", "-M", "main"]) && git(root, &["checkout", "-q", "-b", "other"]));
        if migration_is_ours { install(root, &cat, "react", "apps/web") } else { update(root, &cat, true) }
        commit(root, "theirs");
        assert!(git(root, &["checkout", "-q", "main"]));
        if migration_is_ours { update(root, &cat, true) } else { install(root, &cat, "react", "apps/web") }
        commit(root, "ours");
        assert!(!git(root, &["merge", "other"]));

        rebuild(root, &cat);
        assert!(root.join(".agents/skills/react-web-engineering/SKILL.md").is_file());
        assert!(!holds_files(&root.join("apps/web/.claude")));
        commit(root, "merged");
        assert!(check_project(root, &cat, false).unwrap().clean);
        remove_project_profile(root, &cat, "react", "apps/web", true, &mut Sources::default()).unwrap();
        for dir in [".agents/skills", ".claude/skills"] {
            let left = root.join(dir).join("react-web-engineering");
            assert!(fs::symlink_metadata(&left).is_err(), "{} stays", left.display());
        }
    }
}

#[test]
fn rebuild_lock_does_not_migrate_an_older_layout() {
    let tmp = repo(&["apps/web"]);
    let root = tmp.path();
    let cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    make_legacy(root, &cat);
    commit(root, "base");
    assert!(git(root, &["branch", "-M", "main"]) && git(root, &["checkout", "-q", "-b", "other"]));
    install(root, &cat, "react", "apps/web");
    commit(root, "theirs");
    assert!(git(root, &["checkout", "-q", "main"]));
    install(root, &cat, "rust", "apps/web");
    commit(root, "ours");
    assert!(!git(root, &["merge", "other"]));
    // Neither branch has this set, so nothing of the component can be reused.
    let manifest = serde_json::json!({ "schema": 1, "components": { "apps/web": ["react", "rust"] },
        "skills": [], "plugins": [] });
    fs::write(root.join(".agents/env.json"), manifest.to_string()).unwrap();
    rebuild(root, &cat);
    assert!(lock(root)["recipe"].get("skillLayout").is_none());
    assert!(root.join("apps/web/.agents/skills/react-web-engineering/SKILL.md").is_file());
    assert!(!holds_files(&root.join(".agents/skills")));
    assert!(check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn kept_files_from_several_components_are_moved_together() {
    let tmp = repo(&["apps/web", "apps/admin"]);
    let root = tmp.path();
    let cat = inline_catalog();
    install(root, &cat, "svelte", "apps/web");
    install(root, &cat, "svelte", "apps/admin");
    make_legacy(root, &cat);
    let new = ".agents/skills/svelte-5/SKILL.md";
    for path in ["apps/web", "apps/admin"] {
        fs::write(root.join(path).join(new), format!("Mine in {path}.\n")).unwrap();
    }
    let apply = |update: bool, resolution: Resolution| {
        let opts = ApplyProjectOptions { update, resolution, ..Default::default() };
        apply_project(root, &cat, opts, &mut Sources::default())
    };
    apply(false, resolution(root, Some(&[]), None)).unwrap();
    let Err(ShellError::Runtime { message, help: Some(help) }) = apply(true, Resolution::default()) else {
        panic!("the update should stop");
    };
    assert!(message.contains(&format!("apps/admin/{new} -> {new}")), "{message}");
    assert!(message.contains(&format!("apps/web/{new} -> {new}")), "{message}");
    assert!(help.contains(&format!("More than one file belongs at {new}: combine")), "{help}");

    // A file at the new place that is exactly what AgentEnv writes there is fine to name.
    let plain = &cat.skills["svelte-5"].files.as_ref().unwrap()["SKILL.md"];
    fs::create_dir_all(root.join(new).parent().unwrap()).unwrap();
    fs::write(root.join(new), plain).unwrap();
    for path in ["apps/web", "apps/admin"] {
        fs::remove_file(root.join(path).join(new)).unwrap();
    }
    assert!(apply(true, resolution(root, Some(&["nonsense"]), None)).is_err());
    apply(true, resolution(root, Some(&[new]), None)).unwrap();
    assert!(check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn a_component_that_stops_sharing_a_kept_file_is_named() {
    let tmp = repo(&["apps/web"]);
    let root = tmp.path();
    let mut cat = inline_catalog();
    install(root, &cat, "svelte", ".");
    install(root, &cat, "svelte", "apps/web");
    let file = ".agents/skills/svelte-5/SKILL.md";
    fs::write(root.join(file), "Mine.\n").unwrap();
    edit_skill(&mut cat, "svelte-5");
    let opts = ApplyProjectOptions {
        resolution: resolution(root, Some(&[]), None),
        refresh_shared: vec![("apps/web".to_string(), "svelte-5".to_string())],
        ..Default::default()
    };
    let out = apply_project(root, &cat, opts, &mut Sources::default()).unwrap();
    let own = format!("apps/web/{file}");
    assert!(out.warning.unwrap().contains(&format!("{file} -> {own}")));
    // The advice works, and is not given again.
    fs::copy(root.join(file), root.join(&own)).unwrap();
    let opts = ApplyProjectOptions { resolution: resolution(root, Some(&[&own]), None), ..Default::default() };
    let out = apply_project(root, &cat, opts, &mut Sources::default()).unwrap();
    assert!(out.warning.is_none());
    assert!(check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn a_component_that_brings_its_own_kept_file_is_not_told_to_copy_one() {
    let tmp = repo(&["apps/web"]);
    let root = tmp.path();
    let mut cat = inline_catalog();
    install(root, &cat, "svelte", ".");
    install(root, &cat, "svelte", "apps/web");
    let file = ".agents/skills/svelte-5/SKILL.md";
    let own = format!("apps/web/{file}");
    fs::write(root.join(file), "Mine.\n").unwrap();
    fs::create_dir_all(root.join(&own).parent().unwrap()).unwrap();
    fs::write(root.join(&own), "Web.\n").unwrap();
    edit_skill(&mut cat, "svelte-5");
    let opts = ApplyProjectOptions {
        resolution: resolution(root, Some(&[]), None),
        refresh_shared: vec![("apps/web".to_string(), "svelte-5".to_string())],
        ..Default::default()
    };
    let out = apply_project(root, &cat, opts, &mut Sources::default()).unwrap();
    assert_eq!(out.warning, None);
    assert_eq!(fs::read_to_string(root.join(&own)).unwrap(), "Web.\n");
}
