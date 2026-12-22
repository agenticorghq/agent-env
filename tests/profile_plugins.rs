//! Plugins that profiles bring along stay as locked when something else changes.

use serde_json::{Value, json};

use agent_env::engine::catalog::merge_catalog;
use agent_env::engine::model::{Catalog, Manifest, NativePlugin, Recipe, built_in_catalog, stable_key};
use agent_env::engine::project::resolve_recipe;
use agent_env::engine::render::{Lock, empty_lock, seal_lock};

fn catalog(revision: char) -> Catalog {
    let overlay = json!({
        "schema": 1,
        "plugins": { "tool": plugin("tool", revision), "extra": plugin("extra", revision) },
        "profiles": {
            "team": { "description": "Team", "skills": ["engineering-protocol"], "plugins": ["tool"] },
            "other": { "description": "Other", "skills": ["engineering-protocol"], "plugins": ["extra"] }
        }
    });
    merge_catalog(&built_in_catalog(), Some(&overlay)).unwrap()
}

/// `team` and `other` exist, but without their plugins.
fn catalog_without_plugins() -> Catalog {
    let mut cat = catalog('a');
    for name in ["team", "other"] {
        cat.profiles.get_mut(name).unwrap().plugins.clear();
    }
    cat
}

fn plugin(id: &str, revision: char) -> Value {
    json!({
        "agent": "antigravity", "id": id, "repo": "acme/plugins", "path": id,
        "revision": revision.to_string().repeat(40)
    })
}

fn manifest(components: Value, skills: &[&str]) -> Manifest {
    let mut m = Manifest::empty();
    m.components = serde_json::from_value(components).unwrap();
    for name in skills {
        m.skills.push(serde_json::from_value(json!({ "name": name, "path": ".", "policy": "auto" })).unwrap());
    }
    m
}

fn lock(cat: &Catalog, m: &Manifest) -> Lock {
    let recipe = resolve_recipe(cat, m, &empty_lock(), false, true, None).unwrap();
    seal_lock(stable_key(m).unwrap(), Some(serde_json::to_value(recipe).unwrap()), Default::default()).unwrap()
}

/// Lock `from` with catalog version `a`, change to `to` with `cat`, and list the plugins.
fn change(cat: &Catalog, from: &Manifest, to: &Manifest) -> Vec<(String, char)> {
    let recipe: Recipe =
        resolve_recipe(cat, to, &lock(&catalog('a'), from), false, false, Some(from)).unwrap();
    let mut found: Vec<_> =
        recipe.plugins.iter().map(|p| (p.id.clone(), p.revision.chars().next().unwrap())).collect();
    found.sort();
    found
}

fn list(items: &[(&str, char)]) -> Vec<(String, char)> {
    items.iter().map(|(id, rev)| (id.to_string(), *rev)).collect()
}

#[test]
fn changing_a_skill_leaves_plugins_alone() {
    let from = manifest(json!({ ".": ["team"] }), &[]);
    let to = manifest(json!({ ".": ["team"] }), &["svelte-5"]);
    for cat in [catalog('b'), catalog_without_plugins(), built_in_catalog()] {
        assert_eq!(change(&cat, &from, &to), list(&[("tool", 'a')]));
        assert_eq!(change(&cat, &to, &from), list(&[("tool", 'a')]));
    }
}

#[test]
fn adding_a_profile_keeps_the_plugins_of_the_others() {
    let from = manifest(json!({ "web": ["team"] }), &[]);
    let beside = manifest(json!({ "web": ["team"], "api": ["other"] }), &[]);
    let same_component = manifest(json!({ "web": ["team", "other"] }), &[]);
    for to in [beside, same_component] {
        assert_eq!(change(&catalog('b'), &from, &to), list(&[("extra", 'b'), ("tool", 'a')]));
        assert_eq!(change(&catalog_without_plugins(), &from, &to), list(&[("tool", 'a')]));
    }
    let again = manifest(json!({ "web": ["team"], "api": ["team"] }), &[]);
    assert_eq!(change(&catalog('b'), &from, &again), list(&[("tool", 'a')]));
}

#[test]
fn removing_a_profile_removes_only_its_plugins() {
    let from = manifest(json!({ "web": ["team"], "api": ["other"] }), &[]);
    let to = manifest(json!({ "web": ["team"] }), &[]);
    assert_eq!(change(&catalog('b'), &from, &to), list(&[("tool", 'a')]));
    let everywhere = manifest(json!({ "web": ["team"], "api": ["team"] }), &[]);
    assert_eq!(change(&catalog('b'), &everywhere, &to), list(&[("tool", 'a')]));

    // Without profiles, no profile plugin is left, whatever the catalog says now.
    let none = manifest(json!({}), &["svelte-5"]);
    let last = manifest(json!({ ".": ["team"] }), &["svelte-5"]);
    assert_eq!(change(&catalog_without_plugins(), &last, &none), list(&[]));
}

#[test]
fn a_declared_plugin_that_a_profile_also_provides_outlives_its_declaration() {
    let to = manifest(json!({ ".": ["team"] }), &[]);
    let mut from = to.clone();
    let own: Vec<NativePlugin> = serde_json::from_value(json!([plugin("tool", 'a'), plugin("own", 'a')])).unwrap();
    from.plugins = own;
    assert_eq!(change(&catalog('a'), &from, &to), list(&[("tool", 'a')]));
}

#[test]
fn enabling_an_agent_adds_the_plugins_that_were_left_out() {
    let to = manifest(json!({ ".": ["team"] }), &[]);
    let mut from = to.clone();
    from.harnesses = Some(vec!["claude".to_string()]);
    assert_eq!(change(&catalog('a'), &from, &to), list(&[("tool", 'a')]));
    assert_eq!(change(&catalog('a'), &to, &from), list(&[]));
}

#[test]
fn a_new_profile_cannot_disagree_with_a_declared_plugin() {
    let mut from = manifest(json!({}), &["svelte-5"]);
    from.plugins = serde_json::from_value(json!([plugin("tool", 'a')])).unwrap();
    let mut to = manifest(json!({ ".": ["team"] }), &["svelte-5"]);
    to.plugins = from.plugins.clone();
    let locked = lock(&catalog('a'), &from);
    let result = resolve_recipe(&catalog('b'), &to, &locked, false, false, Some(&from));
    assert!(result.unwrap_err().to_string().contains("conflicts with another declaration"));
    assert_eq!(change(&catalog('a'), &from, &to), list(&[("tool", 'a')]));
}
