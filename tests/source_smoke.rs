use agent_env::engine::model::built_in_catalog;
use agent_env::engine::sources::Sources;

/// Real public GitHub source acquisition smoke test.
/// Run in network-enabled CI via: `cargo test --locked --test source_smoke -- --ignored --nocapture`
#[test]
#[ignore]
fn pinned_upstream_sources_verify_and_adapt() {
    let catalog = built_in_catalog();
    let mut sources = Sources::default();
    let mut checked = 0usize;

    for (name, spec) in &catalog.skills {
        if spec.git.is_none() {
            continue;
        }
        let files = sources
            .skill(spec)
            .unwrap_or_else(|e| panic!("Pinned source failed for skill '{name}': {e}"));
        assert!(files.contains_key("SKILL.md"), "Missing SKILL.md for {name}");
        if spec.policy == "manual" {
            let md = String::from_utf8_lossy(&files["SKILL.md"].data);
            assert!(
                md.contains("disable-model-invocation: true"),
                "Manual skill {name} missing disable-model-invocation"
            );
            let openai = String::from_utf8_lossy(&files["agents/openai.yaml"].data);
            assert!(
                openai.contains("allow_implicit_invocation: false"),
                "Manual skill {name} missing allow_implicit_invocation: false"
            );
        }
        println!("Pinned source verified: {name} ({} files)", files.len());
        checked += 1;
    }

    assert!(checked > 0, "Expected at least one Git-pinned skill in catalog");
}
