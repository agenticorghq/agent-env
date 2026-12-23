//! Regression coverage for native plugin safety: F04 (staged workspace validation),
//! F05 (interrupted native operations) and F06 (native identity).
//!
//! Plugin sources are real local Git repositories. `claude` and `agy` are small shell fakes that
//! keep their state in the fixture directory. `PATH` holds only those fakes and Git, so a real
//! agent CLI on the developer's machine can never run.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tempfile::TempDir;

use agent_env::engine::global::{global_apply, global_check, inspect_global};
use agent_env::engine::model::{Catalog, Manifest, NativePlugin, ProfileSpec};
use agent_env::engine::plugins::{live_plugins, workspace_pending};
use agent_env::engine::project::{
    ApplyProjectOptions, SHARED_LOCK, SHARED_PATH, apply_project, check_project,
};
use agent_env::engine::sources::Sources;

mod support;
use support::{
    PathGuard, commit, fixture_catalog, manifest, read_json, run_git, write, write_script,
};

const CLAUDE_ID: &str = "example@review";
const CLAUDE_KEY: &str = "project:example@review";
const AGY_KEY: &str = "project:example";
const AGY_BASE: &str = ".agents/plugins/example";
const AGY_DESCRIPTOR: &str = ".agents/plugins/example/.antigravity-plugin/plugin.json";
const CLAUDE_DESCRIPTOR: &str = "{\"name\":\"example\",\"version\":\"1.0\"}\n";
const NATIVE_RECEIPTS: &str = ".agents/.state/native-plugins.json";
const NATIVE_ACTIONS: &str = ".agents/.state/plugin-actions.json";
const VALIDATIONS: &str = ".agents/.state/plugin-validations.json";

/// Fake Claude Code CLI. `plugins.json` and `markets.json` are its inventory, `payload/` is what an
/// install writes to the native cache, and `break-list-after-*` corrupts the first inventory read
/// after that operation, which is how an interruption looks to AgentEnv. `fail-after-install` makes
/// the install command itself fail once the plugin is in place, `refuse-install` makes it fail before
/// that, and `ignore-uninstall` makes an uninstall report success without doing anything.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
set -eu
PATH=/usr/bin:/bin
S='@STATE@'
printf '%s\n' "$*" >> "$S/calls"
scope=
prev=
for a in "$@"; do
  if [ "$prev" = --scope ]; then scope=$a; fi
  prev=$a
done
settings() {
  file=.claude/settings.json
  if [ "$scope" = local ]; then file=.claude/settings.local.json; fi
  mkdir -p .claude
  printf '%s\n' "$1" > "$file"
}
arm() {
  if [ -e "$S/break-list-after-$1" ]; then mv "$S/break-list-after-$1" "$S/break-list"; fi
}
[ "$1" = plugin ]
case "$2" in
  marketplace)
    case "$3" in
      list) cat "$S/markets.json" ;;
      add) printf '[{"name":"review","source":"github","repo":"%s","ref":"%s"}]' "${4%#*}" "${4##*#}" > "$S/markets.json" ;;
      *) exit 2 ;;
    esac ;;
  list)
    if [ -e "$S/break-list" ]; then rm "$S/break-list"; echo 'bad inventory'; exit 0; fi
    cat "$S/plugins.json" ;;
  install)
    [ "$3" = example@review ]
    if [ -e "$S/refuse-install" ]; then rm "$S/refuse-install"; echo 'install refused' >&2; exit 1; fi
    rm -rf "$S/native-plugin"
    cp -R "$S/payload" "$S/native-plugin"
    printf '[{"id":"%s","scope":"%s","projectPath":"%s","version":"1.0","enabled":true,"installPath":"%s","errors":%s}]' \
      "$3" "$scope" "$(pwd -P)" "$S/native-plugin" "$(cat "$S/install-errors.json")" > "$S/plugins.json"
    settings '{"enabledPlugins":{"example@review":true}}'
    if [ -e "$S/fail-after-install" ]; then rm "$S/fail-after-install"; echo 'install interrupted' >&2; exit 1; fi
    arm install ;;
  uninstall)
    case "$*" in *--keep-data*) ;; *) exit 4 ;; esac
    if [ -e "$S/ignore-uninstall" ]; then exit 0; fi
    grep -q "\"id\":\"$3\",\"scope\":\"$scope\"" "$S/plugins.json"
    printf '[]' > "$S/plugins.json"
    settings '{"enabledPlugins":{}}'
    arm uninstall ;;
  enable)
    sed 's/"enabled":false/"enabled":true/' "$S/plugins.json" > "$S/plugins.next"
    mv "$S/plugins.next" "$S/plugins.json"
    settings '{"enabledPlugins":{"example@review":true}}' ;;
  *) exit 2 ;;
esac
"#;

/// Fake Antigravity CLI. `agy-mode` selects the verdict for a staged candidate.
const FAKE_AGY: &str = r#"#!/bin/sh
set -eu
PATH=/usr/bin:/bin
S='@STATE@'
printf '%s\n' "$*" >> "$S/agy-calls"
if [ "$1" = --version ]; then echo 'agy fixture 1'; exit 0; fi
[ "$1 $2" = 'plugin validate' ]
case "$3" in
  "$(pwd -P)"/*) echo 'candidate validated inside the live root' >&2; exit 3 ;;
esac
[ -f "$3/.antigravity-plugin/plugin.json" ]
candidate=$3
# The live directory of the plugin under validation.
active() {
  name=$(sed 's/.*"name":"\([^"]*\)".*/\1/' "$candidate/.antigravity-plugin/plugin.json")
  mkdir -p ".agents/plugins/$name"
  printf '%s' ".agents/plugins/$name"
}
case "$(cat "$S/agy-mode")" in
  accept) ;;
  reject) echo 'invalid candidate' >&2; exit 1 ;;
  modify-candidate) echo changed > "$3/mcp_config.json" ;;
  inject-active) printf external > "$(active)/unexpected.json" ;;
  reject-unicode) i=0; while [ $i -lt 600 ]; do printf '✗' >&2; i=$((i+1)); done; printf a >&2; exit 1 ;;
  *) exit 2 ;;
esac
"#;

struct Fixture {
    root: PathBuf,
    bin: PathBuf,
    state: PathBuf,
    upstream: PathBuf,
    revision: String,
    catalog: Catalog,
    _path: PathGuard,
    _tmp: TempDir,
}

impl Fixture {
    /// Has a fake `claude` but no `agy`; tests that need the validator call `agy_mode`.
    fn new() -> Self {
        let path = PathGuard::new();
        let tmp = TempDir::new().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let bin = path.isolate(&base);
        let [root, state, upstream] = ["repo", "state", "upstream"].map(|name| base.join(name));
        for dir in [&root, &state, &upstream] {
            fs::create_dir(dir).unwrap();
        }

        run_git(&root, &["init", "-q"]);
        run_git(&upstream, &["init", "-q"]);
        write(
            &upstream,
            ".claude-plugin/marketplace.json",
            &json!({
                "name": "review",
                "plugins": [
                    { "name": "example", "source": "./plugins/example" },
                    { "name": "remote", "source": "https://plugins.invalid/remote.git" },
                    { "name": "mismatch", "source": "./plugins/mismatch" },
                ],
            })
            .to_string(),
        );
        write(
            &upstream,
            "plugins/example/.claude-plugin/plugin.json",
            CLAUDE_DESCRIPTOR,
        );
        write(
            &upstream,
            "plugins/mismatch/.claude-plugin/plugin.json",
            "{\"name\":\"other\"}\n",
        );
        write(
            &upstream,
            "agy/example/.antigravity-plugin/plugin.json",
            "{\"name\":\"example\"}\n",
        );
        write(&upstream, "agy/example/mcp_config.json", "{}\n");
        write(
            &upstream,
            "agy/other/.antigravity-plugin/plugin.json",
            "{\"name\":\"other\"}\n",
        );
        let revision = commit(&upstream);

        write(
            &state,
            "payload/.claude-plugin/plugin.json",
            CLAUDE_DESCRIPTOR,
        );
        write(&state, "plugins.json", "[]");
        write(&state, "markets.json", "[]");
        write(&state, "install-errors.json", "[]");
        write(&state, "calls", "");
        write_script(&bin.join("claude"), &fake(FAKE_CLAUDE, &state));

        Self {
            root,
            bin,
            state,
            upstream,
            revision,
            catalog: fixture_catalog(),
            _path: path,
            _tmp: tmp,
        }
    }

    fn with_agy(mode: &str) -> Self {
        let f = Self::new();
        f.agy_mode(mode);
        f
    }

    fn agy_mode(&self, mode: &str) {
        write(&self.state, "agy-mode", mode);
        write_script(&self.bin.join("agy"), &fake(FAKE_AGY, &self.state));
    }

    fn sources(&self) -> Sources {
        let url = format!("file://{}", self.upstream.display());
        Sources::new(Some(Arc::new(move |_: &str| url.clone())))
    }

    fn claude_plugin(&self) -> NativePlugin {
        self.claude_plugin_named(CLAUDE_ID)
    }

    fn claude_plugin_named(&self, id: &str) -> NativePlugin {
        NativePlugin {
            agent: "claude".to_string(),
            id: id.to_string(),
            repo: "example/plugins".to_string(),
            revision: self.revision.clone(),
            path: None,
        }
    }

    fn agy_plugin(&self) -> NativePlugin {
        NativePlugin {
            agent: "antigravity".to_string(),
            id: "example".to_string(),
            repo: "example/plugins".to_string(),
            revision: self.revision.clone(),
            path: Some("agy/example".to_string()),
        }
    }

    fn try_apply(&self, shared: Option<Manifest>, local: Option<Manifest>) -> Result<(), String> {
        apply_project(
            &self.root,
            &self.catalog,
            ApplyProjectOptions {
                shared,
                local,
                no_hooks: true,
                ..Default::default()
            },
            &mut self.sources(),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn apply(&self, shared: Manifest) {
        self.try_apply(Some(shared), None)
            .expect("apply should succeed");
    }

    fn apply_local(&self, local: Manifest) {
        self.try_apply(None, Some(local))
            .expect("local apply should succeed");
    }

    fn reapply(&self) {
        self.try_apply(None, None)
            .expect("repeat apply should succeed");
    }

    #[track_caller]
    fn apply_fails(&self, shared: Manifest, expected: &str) {
        assert_error(self.try_apply(Some(shared), None), expected);
    }

    #[track_caller]
    fn reapply_fails(&self, expected: &str) {
        assert_error(self.try_apply(None, None), expected);
    }

    fn drift(&self) -> Vec<String> {
        check_project(&self.root, &self.catalog, false)
            .unwrap()
            .drift
            .into_iter()
            .map(|d| d.path)
            .collect()
    }

    #[track_caller]
    fn assert_clean(&self) {
        assert_eq!(self.drift(), Vec::<String>::new());
    }

    #[track_caller]
    fn assert_drift(&self, expected: &str) {
        let drift = self.drift();
        assert!(
            drift.iter().any(|d| d.contains(expected)),
            "expected {expected:?} in {drift:?}"
        );
    }

    fn native_plugins(&self) -> Vec<Value> {
        read_json(&self.state, "plugins.json")
            .as_array()
            .unwrap()
            .clone()
    }

    fn set_native_plugins(&self, rows: Value) {
        write(&self.state, "plugins.json", &rows.to_string());
    }

    /// Puts a plugin in the native inventory before AgentEnv has seen it.
    fn preinstall(&self, descriptor: &str) {
        write(
            &self.state,
            "native-plugin/.claude-plugin/plugin.json",
            descriptor,
        );
        self.set_native_plugins(json!([{
            "id": CLAUDE_ID,
            "scope": "project",
            "projectPath": self.root,
            "version": "1.0",
            "enabled": true,
            "installPath": self.state.join("native-plugin"),
        }]));
        write(
            &self.root,
            ".claude/settings.json",
            &json!({ "enabledPlugins": { CLAUDE_ID: true } }).to_string(),
        );
    }

    fn break_list_after(&self, operation: &str) {
        write(&self.state, &format!("break-list-after-{operation}"), "");
    }

    fn calls(&self, prefix: &str) -> usize {
        fs::read_to_string(self.state.join("calls"))
            .unwrap()
            .lines()
            .filter(|line| line.starts_with(prefix))
            .count()
    }

    fn receipt(&self, key: &str) -> Value {
        read_json(&self.root, NATIVE_RECEIPTS)["entries"][key].clone()
    }

    fn action(&self, key: &str) -> Value {
        read_json(&self.root, NATIVE_ACTIONS)["entries"][key].clone()
    }

    fn validation(&self, key: &str) -> Value {
        read_json(&self.root, VALIDATIONS)["entries"][key].clone()
    }

    fn exists(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.root.join(rel)).is_ok()
    }
}

#[track_caller]
fn assert_error(result: Result<(), String>, expected: &str) {
    let err = result.expect_err("apply must fail");
    assert!(err.contains(expected), "expected {expected:?} in {err:?}");
}

fn fake(script: &str, state: &Path) -> String {
    script.replace("@STATE@", &state.to_string_lossy())
}

/// Only plugins, without a profile.
fn only(plugins: Vec<NativePlugin>) -> Manifest {
    Manifest {
        plugins,
        ..Manifest::empty()
    }
}

// --- F04: workspace validation before activation ---

#[test]
fn f04_rejected_candidate_is_not_activated_and_stays_visible() {
    let f = Fixture::with_agy("reject");
    f.apply(manifest(vec![]));
    let declared = fs::read(f.root.join(SHARED_PATH)).unwrap();

    f.apply_fails(manifest(vec![f.agy_plugin()]), "invalid candidate");

    assert!(!f.exists(AGY_BASE));
    assert_eq!(fs::read(f.root.join(SHARED_PATH)).unwrap(), declared);
    assert_eq!(f.validation(AGY_KEY)["status"], "failed");
    f.assert_drift("failed/unverified candidate requires reconciliation");
    let pending = workspace_pending(&f.root, &[f.agy_plugin()], &[]).unwrap();
    assert_eq!(pending, ["project:example workspace validation failed"]);
}

#[test]
fn f04_rejected_update_keeps_the_previous_package() {
    let f = Fixture::with_agy("accept");
    f.apply(manifest(vec![f.agy_plugin()]));
    f.assert_clean();
    let active = f.root.join(AGY_BASE).join("mcp_config.json");
    let before = fs::read(&active).unwrap();

    write(
        &f.upstream,
        "agy/example/mcp_config.json",
        "{\"newer\":true}\n",
    );
    let newer = NativePlugin {
        revision: commit(&f.upstream),
        ..f.agy_plugin()
    };
    f.agy_mode("reject");
    f.apply_fails(manifest(vec![newer.clone()]), "invalid candidate");
    assert_eq!(fs::read(&active).unwrap(), before);
    f.assert_drift("workspace validation failed");

    // The old declaration still applies once the validator accepts it, and so does the update.
    f.agy_mode("accept");
    f.reapply();
    f.assert_clean();
    f.apply(manifest(vec![newer]));
    f.assert_clean();
    assert_eq!(fs::read_to_string(&active).unwrap(), "{\"newer\":true}\n");
}

#[test]
fn f04_missing_validator_leaves_the_package_unverified_and_inactive() {
    let f = Fixture::new();
    f.apply(manifest(vec![]));

    f.apply_fails(manifest(vec![f.agy_plugin()]), "validator unavailable");

    assert!(!f.exists(AGY_BASE));
    assert_eq!(f.validation(AGY_KEY)["status"], "unverified");
    f.assert_drift("failed/unverified candidate requires reconciliation");
}

#[test]
fn f04_validator_that_changes_the_candidate_blocks_activation() {
    let f = Fixture::with_agy("modify-candidate");

    f.apply_fails(
        manifest(vec![f.agy_plugin()]),
        "Validator modified the staged plugin",
    );

    assert!(!f.exists(AGY_BASE));
    assert_eq!(f.validation(AGY_KEY)["status"], "failed");
}

#[test]
fn f04_unmanaged_files_block_first_activation() {
    let f = Fixture::with_agy("accept");
    write(&f.root, ".agents/plugins/example/hooks.json", "mine");

    f.apply_fails(
        manifest(vec![f.agy_plugin()]),
        "Unmanaged files in active plugin",
    );

    let kept = fs::read_to_string(f.root.join(AGY_BASE).join("hooks.json")).unwrap();
    assert_eq!(kept, "mine");
    assert!(!f.exists(AGY_DESCRIPTOR));
}

#[test]
fn f04_unmanaged_file_in_an_active_package_keeps_the_verified_receipt() {
    let f = Fixture::with_agy("accept");
    f.apply(manifest(vec![f.agy_plugin()]));
    write(&f.root, ".agents/plugins/example/stray.txt", "mine");

    f.reapply_fails("Unmanaged files in active plugin");

    assert!(f.exists(".agents/plugins/example/stray.txt"));
    assert_eq!(f.validation(AGY_KEY)["status"], "verified");
}

#[test]
fn f04_active_content_added_during_validation_rolls_back() {
    let f = Fixture::with_agy("inject-active");
    f.apply(manifest(vec![]));

    f.apply_fails(manifest(vec![f.agy_plugin()]), "rolled back");

    assert!(!f.exists(AGY_DESCRIPTOR));
    let external = f.root.join(AGY_BASE).join("unexpected.json");
    assert_eq!(fs::read_to_string(external).unwrap(), "external");
    assert!(!f.exists(".agents/.state/pending.json"));
    f.assert_drift("failed/unverified candidate requires reconciliation");
}

#[test]
fn f04_verified_package_is_not_validated_again() {
    let f = Fixture::with_agy("accept");
    f.apply(manifest(vec![f.agy_plugin()]));

    f.agy_mode("reject");
    f.reapply();

    f.assert_clean();
}

#[test]
fn f04_blocked_removal_keeps_the_package() {
    let f = Fixture::with_agy("accept");
    f.apply(manifest(vec![f.agy_plugin()]));
    write(&f.root, ".agents/skills/example/SKILL.md", "external edit");

    f.apply_fails(Manifest::empty(), ".agents/skills/example/SKILL.md");

    assert!(f.exists(AGY_DESCRIPTOR));
    assert_eq!(f.validation(AGY_KEY)["status"], "verified");
}

#[test]
fn f04_rolled_back_removal_restores_the_package_and_its_receipt() {
    let f = Fixture::with_agy("accept");
    f.apply(manifest(vec![f.agy_plugin()]));
    let other = NativePlugin {
        id: "other".to_string(),
        path: Some("agy/other".to_string()),
        ..f.agy_plugin()
    };

    // Replacing `example` with `other` removes the first inside a transaction that then fails.
    f.agy_mode("inject-active");
    f.apply_fails(manifest(vec![other]), "rolled back");

    assert!(f.exists(AGY_DESCRIPTOR));
    assert_eq!(f.validation(AGY_KEY)["status"], "verified");
}

#[test]
fn f04_long_unicode_validator_output_is_a_normal_failure() {
    let f = Fixture::with_agy("reject-unicode");

    f.apply_fails(manifest(vec![f.agy_plugin()]), "✗✗✗a");

    assert_eq!(f.validation(AGY_KEY)["status"], "failed");
    f.agy_mode("accept");
    f.apply(manifest(vec![f.agy_plugin()]));
}

// --- F05: interrupted native operations ---

#[test]
fn f05_interrupted_install_keeps_ownership_on_retry_and_removal() {
    let f = Fixture::new();
    f.break_list_after("install");
    f.apply_fails(only(vec![f.claude_plugin()]), "claude plugin list");
    assert_eq!(f.native_plugins().len(), 1);
    let intent = f.action(CLAUDE_KEY);
    assert_eq!(intent["operation"], "install");
    assert_eq!(intent["status"], "pending");
    assert_eq!(intent["beforeAbsent"], true);
    f.assert_drift("native install verification pending");

    f.reapply();
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], true);
    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "verified");
    f.assert_clean();

    f.apply(Manifest::empty());
    assert_eq!(f.native_plugins().len(), 0);
    assert_eq!(f.calls("plugin install"), 1);
}

/// The saved intent alone must establish ownership when no usable receipt was written.
#[test]
fn f05_saved_intent_establishes_ownership_without_a_receipt() {
    for killed in [false, true] {
        for retry_first in [false, true] {
            let f = Fixture::new();
            write(&f.state, "fail-after-install", "");
            f.apply_fails(only(vec![f.claude_plugin()]), "install interrupted");
            assert_eq!(f.native_plugins().len(), 1);
            if killed {
                // A killed process leaves the intent but never reaches the receipt.
                fs::remove_file(f.root.join(NATIVE_RECEIPTS)).unwrap();
            } else {
                assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);
            }

            if retry_first {
                f.reapply();
                assert_eq!(f.receipt(CLAUDE_KEY)["owned"], true);
                f.assert_clean();
            }
            f.apply(Manifest::empty());
            assert_eq!(f.native_plugins().len(), 0);
            assert_eq!(f.calls("plugin install"), 1);
        }
    }
}

#[test]
fn f05_interrupted_install_can_be_retired_immediately() {
    let f = Fixture::new();
    f.break_list_after("install");
    f.apply_fails(only(vec![f.claude_plugin()]), "claude plugin list");

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 0);
    assert_eq!(f.calls("plugin uninstall"), 1);
    f.assert_clean();
}

#[test]
fn f05_interrupted_install_with_other_content_is_never_claimed_or_removed() {
    let f = Fixture::new();
    f.break_list_after("install");
    f.apply_fails(only(vec![f.claude_plugin()]), "claude plugin list");
    write(&f.state, "native-plugin/unexpected.json", "{}");

    f.reapply_fails("does not match pinned source");
    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);

    f.apply_fails(Manifest::empty(), "does not match pinned source");
    assert_eq!(f.native_plugins().len(), 1);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f05_interrupted_removal_finishes_on_retry() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    f.break_list_after("uninstall");

    f.apply_fails(Manifest::empty(), "claude plugin list");
    assert_eq!(f.action(CLAUDE_KEY)["operation"], "remove");
    assert_eq!(f.action(CLAUDE_KEY)["status"], "pending");
    f.assert_drift("native remove verification pending");

    f.reapply();
    f.assert_clean();
    assert_eq!(f.receipt(CLAUDE_KEY), Value::Null);
    assert_eq!(f.action(CLAUDE_KEY), Value::Null);
    assert_eq!(f.calls("plugin uninstall"), 1);
}

#[test]
fn f05_install_with_load_errors_can_be_retired_by_identity() {
    let f = Fixture::new();
    write(&f.state, "install-errors.json", "[\"missing dependency\"]");
    f.apply_fails(only(vec![f.claude_plugin()]), "load errors");
    assert_eq!(f.native_plugins().len(), 1);

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 0);
    assert_eq!(f.calls("plugin uninstall"), 1);
}

#[test]
fn f05_interrupted_reinstall_of_an_observed_plugin_is_still_owned() {
    let f = Fixture::new();
    f.preinstall(CLAUDE_DESCRIPTOR);
    f.apply(only(vec![f.claude_plugin()]));
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);
    f.set_native_plugins(json!([]));
    f.break_list_after("install");
    f.reapply_fails("claude plugin list");
    assert_eq!(f.native_plugins().len(), 1);

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 0);
}

#[test]
fn f05_refused_reinstall_gives_up_ownership() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], true);
    f.set_native_plugins(json!([]));
    write(&f.state, "refuse-install", "");
    f.reapply_fails("install refused");
    f.preinstall(CLAUDE_DESCRIPTOR);

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 1);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f05_refused_install_does_not_claim_a_later_manual_install() {
    let f = Fixture::new();
    write(&f.state, "refuse-install", "");
    f.apply_fails(only(vec![f.claude_plugin()]), "install refused");
    f.preinstall(CLAUDE_DESCRIPTOR);

    f.reapply();
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);

    f.apply(Manifest::empty());
    assert_eq!(f.native_plugins().len(), 1);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f05_plugin_can_be_declared_again_after_an_interrupted_removal() {
    for uninstalled in [true, false] {
        let f = Fixture::new();
        f.apply(only(vec![f.claude_plugin()]));
        if uninstalled {
            f.break_list_after("uninstall");
            f.apply_fails(Manifest::empty(), "claude plugin list");
        } else {
            write(&f.state, "ignore-uninstall", "");
            f.apply_fails(Manifest::empty(), "Plugin removal not verified");
            fs::remove_file(f.state.join("ignore-uninstall")).unwrap();
        }
        assert_eq!(f.action(CLAUDE_KEY)["operation"], "remove");

        f.apply(only(vec![f.claude_plugin()]));
        f.assert_clean();
        assert_eq!(f.receipt(CLAUDE_KEY)["owned"], true);

        f.apply(Manifest::empty());
        assert_eq!(f.native_plugins().len(), 0);
    }
}

/// The process can stop after deleting the receipt but before deleting the removal intent.
#[test]
fn f05_removal_intent_without_a_receipt_does_not_block_a_new_revision() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    f.break_list_after("uninstall");
    f.apply_fails(Manifest::empty(), "claude plugin list");
    fs::remove_file(f.root.join(NATIVE_RECEIPTS)).unwrap();
    write(&f.state, "markets.json", "[]");
    write(&f.upstream, "unrelated.txt", "newer");
    let newer = NativePlugin {
        revision: commit(&f.upstream),
        ..f.claude_plugin()
    };

    f.apply(only(vec![newer]));

    f.assert_clean();
}

#[test]
fn f05_pending_install_of_another_revision_blocks_apply() {
    let f = Fixture::new();
    write(&f.state, "fail-after-install", "");
    f.apply_fails(only(vec![f.claude_plugin()]), "install interrupted");
    fs::remove_file(f.root.join(NATIVE_RECEIPTS)).unwrap();
    write(&f.state, "markets.json", "[]");
    write(&f.upstream, "unrelated.txt", "newer");
    let newer = NativePlugin {
        revision: commit(&f.upstream),
        ..f.claude_plugin()
    };

    f.apply_fails(only(vec![newer]), "Conflicting pending native operation");

    assert_eq!(f.calls("plugin install"), 1);
}

// --- F06: native identity ---

#[test]
fn f06_load_errors_are_never_verified() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    f.assert_clean();
    let mut rows = f.native_plugins();
    rows[0]["errors"] = json!(["missing dependency binary"]);
    f.set_native_plugins(json!(rows));

    f.reapply_fails("load errors");

    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");
    f.assert_drift("missing or unverified");
}

#[test]
fn f06_wrong_source_plugin_is_not_adopted_or_replaced() {
    let f = Fixture::new();
    f.preinstall("{\"name\":\"example\",\"version\":\"1.0\",\"unexpected\":\"old-source\"}\n");
    let before = f.native_plugins();

    f.apply_fails(
        only(vec![f.claude_plugin()]),
        "does not match pinned source",
    );

    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);
    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");
    f.assert_drift("missing or unverified");
    assert_eq!(f.native_plugins(), before);
    assert_eq!(f.calls("plugin install"), 0);

    f.apply(Manifest::empty());
    assert_eq!(f.native_plugins(), before);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f06_install_that_delivers_other_content_is_not_owned() {
    let f = Fixture::new();
    write(&f.state, "payload/unexpected.json", "{}");

    f.apply_fails(
        only(vec![f.claude_plugin()]),
        "does not match pinned source",
    );
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);
    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");

    f.apply_fails(Manifest::empty(), "does not match pinned source");
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f06_matching_plugin_is_observed_and_survives_removal() {
    let f = Fixture::new();
    f.preinstall(CLAUDE_DESCRIPTOR);
    f.apply(only(vec![f.claude_plugin()]));
    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "verified");
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], false);
    f.assert_clean();

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 1);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f06_marketplace_with_another_source_or_revision_is_not_overwritten() {
    let f = Fixture::new();
    for (repo, revision) in [
        ("someone/else", f.revision.clone()),
        ("example/plugins", "a".repeat(40)),
    ] {
        let markets =
            json!([{ "name": "review", "source": "github", "repo": repo, "ref": revision }])
                .to_string();
        write(&f.state, "markets.json", &markets);

        f.apply_fails(only(vec![f.claude_plugin()]), "has another source/revision");

        assert_eq!(
            fs::read_to_string(f.state.join("markets.json")).unwrap(),
            markets
        );
        assert!(!f.exists(SHARED_PATH));
    }
    assert_eq!(f.calls("plugin install"), 0);
    assert_eq!(f.calls("plugin marketplace add"), 0);
}

#[test]
fn f06_changed_cache_is_reported_and_blocks_removal() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    write(&f.state, "native-plugin/unexpected.json", "{}");
    f.assert_drift("installed content changed");

    f.apply_fails(Manifest::empty(), "Plugin cache changed; removal blocked");

    assert_eq!(f.native_plugins().len(), 1);
    assert_eq!(f.calls("plugin uninstall"), 0);
}

#[test]
fn f06_changed_cache_is_not_verified_again() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    write(&f.state, "native-plugin/unexpected.json", "{}");

    f.reapply_fails("does not match pinned source");

    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");
}

#[test]
fn f06_symlinked_cache_content_is_not_verified() {
    let f = Fixture::new();
    f.preinstall(CLAUDE_DESCRIPTOR);
    symlink("/dev/null", f.state.join("native-plugin/link")).unwrap();

    f.apply_fails(only(vec![f.claude_plugin()]), "symlinked contents");

    assert_eq!(f.receipt(CLAUDE_KEY)["status"], "unverified");
}

#[test]
fn f06_changed_pin_needs_an_explicit_retirement() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    let declared = fs::read(f.root.join(SHARED_PATH)).unwrap();
    let newer = NativePlugin {
        revision: "a".repeat(40),
        ..f.claude_plugin()
    };

    f.apply_fails(only(vec![newer]), "Plugin pin changed");

    assert_eq!(fs::read(f.root.join(SHARED_PATH)).unwrap(), declared);
    f.assert_clean();
}

#[test]
fn f06_plugin_updated_outside_agentenv_is_not_removed() {
    for (field, value) in [
        ("version", json!("2.0")),
        ("installPath", json!("/elsewhere")),
    ] {
        let f = Fixture::new();
        f.apply(only(vec![f.claude_plugin()]));
        let mut rows = f.native_plugins();
        rows[0][field] = value;
        f.set_native_plugins(json!(rows));

        f.apply_fails(Manifest::empty(), "Plugin changed outside AgentEnv");

        assert_eq!(f.calls("plugin uninstall"), 0);
    }
}

#[test]
fn f06_only_an_owned_plugin_is_enabled_again() {
    for owned in [true, false] {
        let f = Fixture::new();
        if owned {
            f.apply(only(vec![f.claude_plugin()]));
        } else {
            f.preinstall(CLAUDE_DESCRIPTOR);
        }
        let mut rows = f.native_plugins();
        rows[0]["enabled"] = json!(false);
        f.set_native_plugins(json!(rows));
        write(&f.root, ".claude/settings.json", "{\"enabledPlugins\":{}}");

        if owned {
            f.assert_drift("missing or unverified");
            f.reapply();
            f.assert_clean();
            assert_eq!(f.native_plugins()[0]["enabled"], true);
        } else {
            f.apply_fails(only(vec![f.claude_plugin()]), "not installed and enabled");
            assert_eq!(f.native_plugins()[0]["enabled"], false);
            assert_eq!(f.calls("plugin enable"), 0);
        }
    }
}

#[test]
fn f06_other_scopes_and_projects_are_ignored_but_duplicates_are_refused() {
    let f = Fixture::new();
    f.preinstall(CLAUDE_DESCRIPTOR);
    let row = f.native_plugins()[0].clone();
    let (mut user, mut elsewhere) = (row.clone(), row.clone());
    user["scope"] = json!("user");
    elsewhere["projectPath"] = json!(f.upstream);
    f.set_native_plugins(json!([user, elsewhere]));

    // Neither row is this project's plugin, so AgentEnv installs its own.
    f.apply(only(vec![f.claude_plugin()]));
    assert_eq!(f.calls("plugin install"), 1);
    assert_eq!(f.receipt(CLAUDE_KEY)["owned"], true);

    f.set_native_plugins(json!([row, row]));
    f.reapply_fails("Ambiguous Claude project plugin");
}

#[test]
fn f06_receipts_from_another_checkout_are_refused() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    let mut receipts = read_json(&f.root, NATIVE_RECEIPTS);
    receipts["root"] = json!(f.upstream);
    write(&f.root, NATIVE_RECEIPTS, &receipts.to_string());

    f.apply_fails(Manifest::empty(), "belong to another checkout");

    assert_eq!(f.native_plugins().len(), 1);
}

#[test]
fn f06_unverifiable_sources_fail_before_anything_is_written() {
    let f = Fixture::new();
    for (id, expected) in [
        (
            "remote@review",
            "only pinned same-repository plugin directories",
        ),
        (
            "absent@review",
            "only pinned same-repository plugin directories",
        ),
        ("mismatch@review", "Pinned plugin identity mismatch"),
        ("example@other", "Pinned marketplace identity mismatch"),
    ] {
        f.apply_fails(only(vec![f.claude_plugin_named(id)]), expected);
    }
    for path in [SHARED_PATH, SHARED_LOCK, NATIVE_RECEIPTS, NATIVE_ACTIONS] {
        assert!(!f.exists(path), "{path} must not be written");
    }
    assert_eq!(f.calls("plugin install"), 0);
}

// --- F09: descriptor precedence ---

#[test]
fn f09_provider_descriptor_wins_over_root_metadata() {
    let f = Fixture::with_agy("accept");
    write(
        &f.upstream,
        "agy/example/plugin.json",
        "{\"name\":\"other-tool\"}\n",
    );
    let plugin = NativePlugin {
        revision: commit(&f.upstream),
        ..f.agy_plugin()
    };

    f.apply(manifest(vec![plugin]));

    assert!(f.exists(AGY_DESCRIPTOR));
    f.assert_clean();
}

// --- Plugin lifecycle that the protections above depend on ---

#[test]
fn claude_plugin_scope_is_preserved_on_install_and_removal() {
    let f = Fixture::new();
    f.apply_local(only(vec![f.claude_plugin()]));
    f.assert_clean();
    assert_eq!(f.native_plugins()[0]["scope"], "local");
    assert_eq!(f.receipt("local:example@review")["status"], "verified");
    run_git(&f.root, &["add", "."]);
    assert_eq!(run_git(&f.root, &["ls-files"]), "");
    f.apply_local(Manifest::empty());
    assert_eq!(f.native_plugins().len(), 0);

    f.apply(only(vec![f.claude_plugin()]));
    assert_eq!(f.native_plugins()[0]["scope"], "project");
    let calls = fs::read_to_string(f.state.join("calls")).unwrap();
    assert!(!calls.contains("--scope user"));
}

#[test]
fn claude_plugin_matches_a_symlinked_project_path() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    let alias = f.state.join("repo-alias");
    symlink(&f.root, &alias).unwrap();
    let mut rows = f.native_plugins();
    rows[0]["projectPath"] = json!(alias);
    f.set_native_plugins(json!(rows));

    f.apply(Manifest::empty());

    assert_eq!(f.native_plugins().len(), 0);
}

#[test]
fn verified_claude_plugin_is_reused_offline() {
    let f = Fixture::new();
    f.apply(only(vec![f.claude_plugin()]));
    fs::remove_dir_all(&f.upstream).unwrap();
    let added = f.calls("plugin marketplace add");

    f.reapply();

    f.assert_clean();
    assert_eq!(f.calls("plugin marketplace add"), added);
}

#[test]
fn local_antigravity_plugin_uses_the_reserved_alias() {
    let f = Fixture::with_agy("accept");
    f.apply_local(only(vec![f.agy_plugin()]));

    let alias = f.root.join(".agents/plugins/agent-env-local-example");
    assert!(
        fs::symlink_metadata(alias)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    f.assert_clean();
}

#[test]
fn live_plugins_reads_each_agent_and_reports_bad_inventory() {
    let f = Fixture::new();
    let inventories = [
        (
            "claude",
            json!([{ "id": "p@m", "scope": "project", "projectPath": f.root, "enabled": true }])
                .to_string(),
        ),
        (
            "codex",
            json!({ "installed": [{ "name": "cx-plug", "scope": "user", "enabled": true }] })
                .to_string(),
        ),
        ("agy", "{not-json".to_string()),
    ];
    for (agent, inventory) in inventories {
        write_script(
            &f.bin.join(agent),
            &format!("#!/bin/sh\nprintf '%s' '{inventory}'\n"),
        );
    }

    let live: Vec<_> = live_plugins(&f.root)
        .into_iter()
        .map(|e| (e.agent, e.id, e.scope, e.status))
        .collect();

    let some = |s: &str| Some(s.to_string());
    assert_eq!(
        live,
        [
            ("claude".to_string(), some("p@m"), some("project"), None),
            ("codex".to_string(), some("cx-plug"), some("user"), None),
            ("agy".to_string(), None, None, some("inventory unverified")),
        ]
    );
}

#[test]
fn profile_plugins_survive_a_sibling_scope_and_retire_with_the_profile() {
    let mut f = Fixture::with_agy("accept");
    f.catalog.plugins = BTreeMap::from([
        ("claude-demo".to_string(), f.claude_plugin()),
        ("agy-demo".to_string(), f.agy_plugin()),
    ]);
    f.catalog.profiles.insert(
        "with-plugins".to_string(),
        ProfileSpec {
            description: "Profile with plugins".to_string(),
            extends: vec!["example".to_string()],
            skills: Vec::new(),
            agents: Vec::new(),
            plugins: vec!["claude-demo".to_string(), "agy-demo".to_string()],
        },
    );
    fs::create_dir_all(f.root.join("apps/web")).unwrap();
    let scopes = |scopes: &[(&str, &str)]| Manifest {
        components: scopes
            .iter()
            .map(|(path, profile)| (path.to_string(), vec![profile.to_string()]))
            .collect(),
        ..Manifest::empty()
    };

    for components in [
        &[(".", "with-plugins")][..],
        &[(".", "with-plugins"), ("apps/web", "example")][..],
    ] {
        f.apply(scopes(components));
        f.assert_clean();
        assert_eq!(f.native_plugins().len(), 1);
        assert!(f.exists(AGY_DESCRIPTOR));
    }

    f.apply(scopes(&[("apps/web", "example")]));
    f.assert_clean();
    assert_eq!(f.native_plugins().len(), 0);
    assert!(!f.exists(AGY_BASE));
}

#[test]
fn global_plugins_use_user_scope_and_retire_cleanly() {
    let mut f = Fixture::with_agy("accept");
    let package = ".gemini/config/plugins/example";
    f.catalog.plugins = BTreeMap::from([
        ("claude-global".to_string(), f.claude_plugin()),
        ("agy-global".to_string(), f.agy_plugin()),
    ]);
    f.catalog.global.plugins = vec!["claude-global".to_string(), "agy-global".to_string()];
    let apply = |f: &Fixture| {
        global_apply(&f.root, &f.catalog, true, false, false, &mut f.sources())
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    let clean = |f: &Fixture| {
        global_check(&f.root, &f.catalog, false, true)
            .unwrap()
            .clean
    };

    // F04 applies to the machine scope too.
    f.agy_mode("reject");
    assert_error(apply(&f), "invalid candidate");
    assert!(!f.exists(package));
    assert_eq!(f.native_plugins().len(), 0);

    f.agy_mode("accept");
    apply(&f).unwrap();
    assert!(clean(&f));
    assert_eq!(f.native_plugins()[0]["scope"], "user");
    assert!(f.exists(package));
    let info = inspect_global(&f.root, &f.catalog, false).unwrap();
    assert_eq!(info.plugins.len(), 2);
    assert_eq!(info.native_pending, Vec::<String>::new());

    f.catalog.global.plugins.clear();
    apply(&f).unwrap();
    assert!(clean(&f));
    assert_eq!(f.native_plugins().len(), 0);
    assert!(!f.exists(package));
}
