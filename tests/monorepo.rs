//! Skill placement in repositories with several components.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;

use agent_env::engine::model::{
    Catalog, GitSource, Recipe, RecipeScope, Skill, SkillLayout, built_in_catalog, stable_key,
};
use agent_env::engine::project::{
    ApplyProjectOptions, SHARED_LOCK, ShadowedSkill, apply_project, check_project, install_project_profile,
    read_project, remove_project_profile, shadow_warning,
};
use agent_env::engine::render::{compile_repo, seal_lock};
use agent_env::engine::sources::Sources;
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
