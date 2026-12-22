//! Checks on the built-in catalog itself: skill files, stack profiles and persona settings.

use std::collections::BTreeMap;

use regex::Regex;
use serde_json::json;
use tempfile::TempDir;

use agent_env::engine::catalog::{
    apply_catalog_patch, load_catalog, read_catalog_overlay, upsert_profile, upsert_specialist,
};
use agent_env::engine::model::{
    Manifest, built_in_catalog, build_recipe, parse_frontmatter, validate_recipe_value,
};
use agent_env::engine::persona::PERSONA_SETTING_FIELDS;
use agent_env::engine::render::{compile_repo, empty_lock};
use agent_env::engine::sources::Sources;

fn manifest(profile: &str) -> Manifest {
    let mut m = Manifest::empty();
    m.components
        .insert(".".to_string(), vec![profile.to_string()]);
    m
}

#[test]
fn bundled_skills_are_valid_and_not_stubs() {
    let catalog = built_in_catalog();
    let sibling = Regex::new(r"`([a-z0-9]+(?:-[a-z0-9]+)*-engineering)`").unwrap();
    for (name, skill) in &catalog.skills {
        let Some(files) = &skill.files else { continue };
        let fm = parse_frontmatter(&files["SKILL.md"]).unwrap_or_else(|| panic!("{name}: frontmatter"));
        let meta: BTreeMap<String, String> = serde_yaml::from_str(&fm.header)
            .unwrap_or_else(|e| panic!("{name}: frontmatter is not valid YAML: {e}"));
        assert_eq!(meta["name"], *name);
        let description = &meta["description"];
        assert!(
            (1..=1024).contains(&description.chars().count()),
            "{name}: description length"
        );
        let words = fm.body.split_whitespace().count();
        assert!(words >= 60, "{name}: only {words} words, too thin to be useful");
        for cap in sibling.captures_iter(&fm.body) {
            assert!(
                catalog.skills.contains_key(&cap[1]),
                "{name} points to missing skill {}",
                &cap[1]
            );
        }
    }
}

#[test]
fn every_profile_builds_a_valid_recipe() {
    let catalog = built_in_catalog();
    for stack in ["python", "node", "go", "java"] {
        let profile = &catalog.profiles[stack];
        assert_eq!(profile.agents, [format!("{stack}-developer")]);
    }
    for name in catalog.profiles.keys() {
        let recipe = build_recipe(&catalog, &manifest(name), false)
            .unwrap_or_else(|e| panic!("profile {name}: {e}"));
        validate_recipe_value(&serde_json::to_value(&recipe).unwrap(), false)
            .unwrap_or_else(|e| panic!("profile {name}: {e}"));
    }
}

#[test]
fn built_in_persona_keys_are_all_known() {
    // The settings struct is flattened, so serde cannot reject a misspelled key itself.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/catalog/agent-env.yml");
    let raw: serde_json::Value =
        serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for (name, spec) in raw["specialists"].as_object().unwrap() {
        for key in spec.as_object().unwrap().keys() {
            assert!(
                ["description", "skills", "body"].contains(&key.as_str())
                    || PERSONA_SETTING_FIELDS.contains(&key.as_str()),
                "{name}: unknown key {key}"
            );
        }
    }
    let catalog = built_in_catalog();
    for name in ["architecture-reviewer", "api-security-reviewer"] {
        assert_eq!(
            catalog.specialists[name].settings.disallowed_tools["claude"],
            ["Edit", "Write", "NotebookEdit"]
        );
    }
}

#[test]
fn profiles_written_for_the_previous_release_still_load() {
    // These users list the skills themselves, so a built-in persona must not start needing more.
    let tmp = TempDir::new().unwrap();
    let base = built_in_catalog();
    for (persona, skills) in [
        ("rust-developer", vec!["rust-cli-vsa", "backend-engineering"]),
        ("dotnet-developer", vec!["dotnet-engineering", "backend-engineering"]),
        ("database-engineer", vec!["database-engineering"]),
        ("architecture-reviewer", vec!["architecture-rules"]),
        ("api-security-reviewer", vec!["api-security"]),
    ] {
        upsert_profile(
            tmp.path(),
            &base,
            &format!("my-{persona}"),
            &json!({"description": "p", "skills": skills, "agents": [persona]}),
        )
        .unwrap_or_else(|e| panic!("{persona}: {e}"));
    }
    load_catalog(tmp.path(), &base).unwrap();
}

#[test]
fn catalog_patch_can_clear_a_built_in_restriction() {
    let tmp = TempDir::new().unwrap();
    let base = built_in_catalog();
    let clear = json!({"disallowedTools": {"claude": null}});
    let patch = json!({"schema": 1, "specialists": {"architecture-reviewer": clear}});
    apply_catalog_patch(tmp.path(), &base, &patch).unwrap();
    let saved = read_catalog_overlay(tmp.path()).unwrap().unwrap();
    assert_eq!(saved["specialists"]["architecture-reviewer"], clear);
    let settings = &load_catalog(tmp.path(), &base).unwrap().specialists["architecture-reviewer"].settings;
    assert!(settings.disallowed_tools.is_empty());
}

#[test]
fn persona_settings_reach_native_files_and_leave_other_personas_unchanged() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let base = built_in_catalog();
    upsert_specialist(
        &home,
        &base,
        "go-developer",
        &json!({
            "model": {"claude": "sonnet", "codex": "gpt-x", "antigravity": "pro"},
            "tools": {"claude": ["Read", "Bash(go test *)"], "antigravity": ["read_file"]}
        }),
    )
    .unwrap();
    // A second patch must keep what it does not mention, and `null` must clear a built-in value.
    upsert_specialist(&home, &base, "go-developer", &json!({"body": "Custom."})).unwrap();
    upsert_specialist(
        &home,
        &base,
        "api-security-reviewer",
        &json!({"disallowedTools": {"claude": null}}),
    )
    .unwrap();

    // Clearing a value that no built-in sets leaves no trace: older versions reject these fields.
    for name in ["my-auditor", "python-developer"] {
        let set = json!({"description": "d", "skills": ["api-security"], "model": {"claude": "sonnet"}});
        upsert_specialist(&home, &base, name, &set).unwrap();
        upsert_specialist(&home, &base, name, &json!({"model": {"claude": null}})).unwrap();
        let saved = read_catalog_overlay(&home).unwrap().unwrap();
        assert!(saved["specialists"][name].get("model").is_none(), "{saved}");
    }
    upsert_specialist(&home, &base, "node-developer", &json!({"model": {"claude": null}})).unwrap();

    let catalog = load_catalog(&home, &base).unwrap();
    let recipe = build_recipe(&catalog, &manifest("go"), false).unwrap();
    // The lock stores the recipe as JSON, so settings must survive a round trip.
    let raw = serde_json::to_value(&recipe).unwrap();
    validate_recipe_value(&raw, false).unwrap();
    let recipe = serde_json::from_value(raw).unwrap();
    let wanted = compile_repo(
        &repo,
        &recipe,
        &empty_lock(),
        &mut Sources::default(),
        false,
        None,
    )
    .unwrap();
    let text = |path: &str| {
        let entry = &wanted[path].value;
        String::from_utf8(agent_env::engine::render::snap_content_bytes(entry).unwrap()).unwrap()
    };

    let claude = text(".claude/agents/go-developer.md");
    let header: serde_json::Value =
        serde_yaml::from_str(&parse_frontmatter(&claude).unwrap().header).unwrap();
    assert_eq!(header["model"], "sonnet");
    assert_eq!(header["tools"], json!(["Read", "Bash(go test *)"]));
    assert!(claude.contains("Custom."));

    let antigravity = text(".agents/agents/go-developer/agent.md");
    let header: serde_json::Value =
        serde_yaml::from_str(&parse_frontmatter(&antigravity).unwrap().header).unwrap();
    assert_eq!(header["model"], "pro");
    assert_eq!(header["tools"], json!(["read_file"]));

    let codex: toml_edit::DocumentMut = text(".codex/agents/go-developer.toml").parse().unwrap();
    assert_eq!(codex["model"].as_str(), Some("gpt-x"));
    assert!(codex.get("tools").is_none());

    let reviewer = text(".claude/agents/architecture-reviewer.md");
    assert!(reviewer.contains("disallowedTools: [\"Edit\",\"Write\",\"NotebookEdit\"]\n"));
    assert!(!text(".claude/agents/api-security-reviewer.md").contains("disallowedTools"));

    // A persona without settings serializes exactly as before, so existing locks stay valid.
    let plain = serde_json::to_value(&catalog.specialists["database-engineer"]).unwrap();
    let keys: Vec<&String> = plain.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["description", "skills", "body"]);
}
