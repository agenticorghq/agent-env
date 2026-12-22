use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

use agent_env::engine::conflicts::{ConflictKind, Resolution, render_diff};
use agent_env::engine::mcp::McpServer;
use agent_env::engine::model::{Catalog, built_in_catalog};
use agent_env::engine::project::{
    ApplyFlags, ApplyOutput, ApplyProjectOptions, InstallExternalSkillArgs, SHARED_LOCK,
    SHARED_PATH, add_mcp_server, apply_project, check_project, diff_project, install_external_skill,
    install_project_profile, read_project, remove_mcp_server, remove_project_profile,
    set_project_harnesses,
};
use agent_env::engine::render::{BEGIN_MARKER, END_MARKER};
use agent_env::engine::sources::Sources;
use agent_env::shell::error::ShellError;
use agent_env::shell::fs_tx::{Move, Op, link_snap, recover, transaction_with_moves};

const RULES: &str = ".agents/skills/architecture-rules/SKILL.md";

fn try_git(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git must run");
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).trim().to_string())
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (ok, text) = try_git(dir, args);
    assert!(ok, "git {args:?} failed: {text}");
    text
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn repo() -> TempDir {
    let tmp = TempDir::new().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    git(tmp.path(), &["config", "user.name", "Test"]);
    git(tmp.path(), &["config", "user.email", "test@agent-env.local"]);
    write(tmp.path(), "README.md", "# Repo\n");
    commit(tmp.path(), "initial");
    tmp
}

fn write(root: &Path, rel: &str, text: &str) {
    let full = root.join(rel);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, text).unwrap();
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn edit(root: &Path, rel: &str) {
    let text = read(root, rel);
    write(root, rel, &format!("{text}\nMy own line.\n"));
}

/// The built-in catalog with every skill inline, so that no test needs the network.
fn offline_catalog() -> Catalog {
    let mut base = built_in_catalog();
    for (name, spec) in base.skills.iter_mut() {
        spec.git = None;
        spec.files = Some(BTreeMap::from([(
            "SKILL.md".to_string(),
            format!("---\nname: {name}\ndescription: Test skill {name}\n---\nBody for {name}.\n"),
        )]));
    }
    base
}

fn set_body(cat: &mut Catalog, skill: &str, body: &str) {
    cat.skills.get_mut(skill).unwrap().files = Some(BTreeMap::from([(
        "SKILL.md".to_string(),
        format!("---\nname: {skill}\ndescription: Test\n---\n{body}\n"),
    )]));
}

fn flags(root: &Path, keep: Option<&[&str]>, overwrite: Option<&[&str]>) -> ApplyFlags {
    let own = |l: Option<&[&str]>| l.map(|l| l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    ApplyFlags {
        no_hooks: true,
        resolution: Resolution::new(root, own(keep).as_deref(), own(overwrite).as_deref()).unwrap(),
    }
}

fn apply_with(
    root: &Path,
    cat: &Catalog,
    keep: Option<&[&str]>,
    overwrite: Option<&[&str]>,
) -> Result<ApplyOutput, ShellError> {
    let options = ApplyProjectOptions {
        resolution: flags(root, keep, overwrite).resolution,
        ..Default::default()
    };
    apply_project(root, cat, options, &mut Sources::default())
}

fn update(root: &Path, cat: &Catalog) -> Result<ApplyOutput, ShellError> {
    let options = ApplyProjectOptions {
        update: true,
        ..Default::default()
    };
    apply_project(root, cat, options, &mut Sources::default())
}

fn rebuild(root: &Path, cat: &Catalog, sources: &mut Sources) -> Result<ApplyOutput, ShellError> {
    let options = ApplyProjectOptions {
        rebuild_lock: true,
        ..Default::default()
    };
    apply_project(root, cat, options, sources)
}

fn install(root: &Path, cat: &Catalog, profile: &str) {
    install_with(root, cat, profile, true).unwrap();
}

fn install_with(
    root: &Path,
    cat: &Catalog,
    profile: &str,
    flags: impl Into<ApplyFlags>,
) -> Result<ApplyOutput, ShellError> {
    install_project_profile(root, cat, profile, ".", flags, None, &mut Sources::default())
}

fn assert_clean(root: &Path, cat: &Catalog) {
    let result = check_project(root, cat, false).unwrap();
    assert!(result.clean, "unexpected drift: {:?}", result.drift);
}

/// The one saved copy of a replaced file.
fn saved_copy(root: &Path, rel: &str) -> PathBuf {
    let found: Vec<PathBuf> = fs::read_dir(root.join(".agents/.state/replaced"))
        .unwrap()
        .map(|e| e.unwrap().path().join(rel))
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .collect();
    assert_eq!(found.len(), 1, "expected one saved copy of {rel}: {found:?}");
    found[0].clone()
}

fn help_of(err: ShellError) -> String {
    match err {
        ShellError::Runtime { help: Some(help), .. } => help,
        other => panic!("no help on: {other}"),
    }
}

#[test]
fn edited_files_block_every_command_and_are_all_named() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    edit(root, RULES);
    let agents = read(root, "AGENTS.md").replace(END_MARKER, &format!("My rule.\n{END_MARKER}"));
    write(root, "AGENTS.md", &agents);
    let lock = read(root, SHARED_LOCK);

    let remove = remove_project_profile(root, &cat, "rust-backend", ".", true, &mut Sources::default());
    for result in [apply_with(root, &cat, None, None), update(root, &cat), remove] {
        let err = result.err().expect("an edited file must block");
        let text = err.to_string();
        assert!(text.contains("2 files differ"), "{text}");
        assert!(text.contains(&format!("{RULES} (edited)")), "{text}");
        assert!(text.contains("AGENTS.md (edited)"), "{text}");
        let help = help_of(err);
        for word in ["agent-env diff", "--keep", "--overwrite"] {
            assert!(help.contains(word), "{help}");
        }
    }
    assert_eq!(read(root, SHARED_LOCK), lock);
    assert!(read(root, RULES).contains("My own line."));
}

#[test]
fn a_kept_file_stays_through_apply_update_and_profile_removal() {
    let tmp = repo();
    let root = tmp.path();
    let mut cat = offline_catalog();
    install(root, &cat, "rust-backend");
    edit(root, RULES);
    let mine = read(root, RULES);

    let out = apply_with(root, &cat, Some(&[RULES]), None).unwrap();
    assert!(out.file_lines.contains(&format!("[=] {RULES} (kept yours)")), "{:?}", out.file_lines);
    assert_clean(root, &cat);

    set_body(&mut cat, "architecture-rules", "New upstream text.");
    set_body(&mut cat, "engineering-protocol", "Also new.");
    update(root, &cat).unwrap();
    assert_eq!(read(root, RULES), mine);
    assert!(read(root, ".agents/skills/engineering-protocol/SKILL.md").contains("Also new."));
    assert_clean(root, &cat);

    // More edits to a kept file are the user's business, and a bare --overwrite leaves it alone.
    edit(root, RULES);
    assert_clean(root, &cat);
    apply_with(root, &cat, None, Some(&[])).unwrap();
    assert_eq!(read(root, RULES).matches("My own line.").count(), 2);

    let found = diff_project(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, ConflictKind::Kept);
    assert!(render_diff(&found, false).unwrap().contains("-New upstream text."));

    remove_project_profile(root, &cat, "rust-backend", ".", true, &mut Sources::default()).unwrap();
    assert!(read(root, RULES).contains("My own line."));
    assert!(!root.join(".agents/skills/engineering-protocol").exists());
    assert_clean(root, &cat);
}

#[test]
fn naming_a_kept_file_in_overwrite_hands_it_back_and_saves_a_copy() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    let original = read(root, RULES);
    edit(root, RULES);
    let mine = read(root, RULES);
    apply_with(root, &cat, Some(&[]), None).unwrap();

    apply_with(root, &cat, None, Some(&[".agents/skills/architecture-rules/"])).unwrap();
    assert_eq!(read(root, RULES), original);
    assert_eq!(fs::read_to_string(saved_copy(root, RULES)).unwrap(), mine);
    assert!(!read(root, SHARED_LOCK).contains("\"kept\""));
    assert_clean(root, &cat);
    let status = git(root, &["status", "--porcelain", "-uall"]);
    assert!(!status.contains(".state"), "saved copies must stay out of Git: {status}");
}

#[test]
fn undoing_an_edit_by_hand_releases_a_kept_file() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    let original = read(root, RULES);
    edit(root, RULES);
    apply_with(root, &cat, Some(&[]), None).unwrap();

    write(root, RULES, &original);
    apply_with(root, &cat, None, None).unwrap();
    assert!(!read(root, SHARED_LOCK).contains("\"kept\""));

    // Deleting a kept file brings AgentEnv's version back.
    edit(root, RULES);
    apply_with(root, &cat, Some(&[]), None).unwrap();
    fs::remove_file(root.join(RULES)).unwrap();
    assert!(!check_project(root, &cat, false).unwrap().clean);
    apply_with(root, &cat, None, None).unwrap();
    assert_eq!(read(root, RULES), original);
}

#[test]
fn a_path_without_a_conflict_is_rejected() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    edit(root, RULES);
    let err = apply_with(root, &cat, Some(&["skills/architecture-rules"]), None).err().unwrap();
    assert!(err.to_string().contains("No conflicting file at: skills/architecture-rules"), "{err}");
    assert!(help_of(err).contains(RULES));
}

#[test]
fn dry_run_previews_choices_without_writing() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    edit(root, RULES);
    let mine = read(root, RULES);
    let options = ApplyProjectOptions {
        dry_run: true,
        resolution: flags(root, None, Some(&[])).resolution,
        ..Default::default()
    };
    let out = apply_project(root, &cat, options, &mut Sources::default()).unwrap();
    assert!(out.file_lines.contains(&format!("[~] {RULES}")), "{:?}", out.file_lines);
    assert_eq!(read(root, RULES), mine);
    assert!(!root.join(".agents/.state/replaced").exists());
}

#[test]
fn instruction_block_edits_can_be_kept_or_overwritten_without_touching_other_text() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    write(root, "AGENTS.md", "# House rules\n");
    install(root, &cat, "rust-backend");
    let original = read(root, "AGENTS.md");
    let edited = original.replace(END_MARKER, &format!("My rule.\n{END_MARKER}"));
    write(root, "AGENTS.md", &edited);

    apply_with(root, &cat, Some(&["AGENTS.md"]), None).unwrap();
    assert_eq!(read(root, "AGENTS.md"), edited);
    assert_clean(root, &cat);

    apply_with(root, &cat, None, Some(&["AGENTS.md"])).unwrap();
    assert_eq!(read(root, "AGENTS.md"), original);
}

#[test]
fn a_linked_instruction_file_can_be_kept() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    write(root, "AGENTS.md", "# House rules\n");
    symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();

    let err = install_with(root, &cat, "rust-backend", true).err().unwrap();
    assert!(err.to_string().contains("CLAUDE.md (existing)"), "{err}");
    assert!(!root.join(SHARED_PATH).exists());

    install_with(root, &cat, "rust-backend", flags(root, Some(&[]), None)).unwrap();
    assert_eq!(fs::read_link(root.join("CLAUDE.md")).unwrap(), Path::new("AGENTS.md"));
    assert!(read(root, "CLAUDE.md").contains(BEGIN_MARKER));
    assert_clean(root, &cat);
}

#[test]
fn an_existing_skill_with_extra_files_can_be_adopted_as_it_is() {
    let tmp = repo();
    let root = tmp.path();
    let mut cat = offline_catalog();
    write(root, RULES, "---\nname: architecture-rules\ndescription: Ours\n---\nHouse style.\n");
    write(root, ".agents/skills/architecture-rules/refs/notes.md", "Notes\n");

    let err = install_with(root, &cat, "rust-backend", true).err().unwrap();
    assert!(err.to_string().contains(&format!("{RULES} (existing)")), "{err}");
    assert!(err.to_string().contains("refs/notes.md (extra)"), "{err}");

    let skill: &[&str] = &[".agents/skills/architecture-rules"];
    install_with(root, &cat, "rust-backend", flags(root, Some(skill), None)).unwrap();
    assert!(read(root, RULES).contains("House style."));
    assert_clean(root, &cat);

    set_body(&mut cat, "architecture-rules", "New upstream text.");
    update(root, &cat).unwrap();
    assert!(read(root, RULES).contains("House style."));
    assert!(root.join(".agents/skills/architecture-rules/refs/notes.md").exists());
    assert_clean(root, &cat);

    // A file added later is still reported.
    write(root, ".agents/skills/architecture-rules/refs/more.md", "More\n");
    assert!(!check_project(root, &cat, false).unwrap().clean);
}

#[test]
fn an_existing_skill_can_be_replaced_with_a_copy_saved() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    let notes = ".agents/skills/architecture-rules/refs/notes.md";
    write(root, RULES, "House style.\n");
    write(root, notes, "Notes\n");

    install_with(root, &cat, "rust-backend", flags(root, None, Some(&[]))).unwrap();
    assert!(read(root, RULES).contains("Body for architecture-rules."));
    assert!(!root.join(notes).exists());
    assert_eq!(fs::read_to_string(saved_copy(root, RULES)).unwrap(), "House style.\n");
    assert_eq!(fs::read_to_string(saved_copy(root, notes)).unwrap(), "Notes\n");
    assert_clean(root, &cat);

    // It is AgentEnv's now, so removing the profile removes it.
    remove_project_profile(root, &cat, "rust-backend", ".", true, &mut Sources::default()).unwrap();
    assert!(!root.join(".agents/skills/architecture-rules").exists());
}

#[test]
fn a_skill_folder_in_the_claude_directory_can_be_kept_or_replaced() {
    let dir = ".claude/skills/architecture-rules";
    let file = ".claude/skills/architecture-rules/SKILL.md";
    let cat = offline_catalog();

    let tmp = repo();
    let root = tmp.path();
    write(root, file, "Mine\n");
    let err = install_with(root, &cat, "rust-backend", true).err().unwrap();
    assert!(err.to_string().contains(&format!("{dir} (existing)")), "{err}");
    install_with(root, &cat, "rust-backend", flags(root, Some(&[dir]), None)).unwrap();
    assert_eq!(read(root, file), "Mine\n");
    assert!(root.join(RULES).exists());
    assert_clean(root, &cat);
    apply_with(root, &cat, None, None).unwrap();
    let found = diff_project(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!((found[0].path.as_str(), found[0].kind), (dir, ConflictKind::Kept));
    assert_eq!(render_diff(&found, false).unwrap(), "");

    apply_with(root, &cat, None, Some(&[dir])).unwrap();
    assert!(fs::symlink_metadata(root.join(dir)).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(saved_copy(root, file)).unwrap(), "Mine\n");
    assert_clean(root, &cat);
}

#[test]
fn moved_directories_return_after_a_failure_or_an_interruption() {
    let dir = ".claude/skills/mine";
    let file = ".claude/skills/mine/SKILL.md";
    let state = ".agents/.state";
    let tmp = repo();
    let root = tmp.path();
    write(root, file, "Mine\n");
    let to = ".agents/.state/replaced/1/.claude/skills/mine";
    let moves = [Move { from: dir.to_string(), to: to.to_string() }];
    let ops = [Op { path: dir.to_string(), before: None, after: link_snap("../elsewhere") }];

    let failed = transaction_with_moves(root, state, &ops, &moves, &BTreeMap::new(), || {
        assert!(fs::symlink_metadata(root.join(dir)).unwrap().file_type().is_symlink());
        Err(ShellError::runtime("forced"))
    });
    assert!(failed.err().unwrap().to_string().contains("forced; file transaction rolled back"));
    assert_eq!(read(root, file), "Mine\n");

    // Killed after the move, and killed before it.
    let journal = serde_json::json!({
        "schema": 1, "root": root, "operations": ops, "moves": moves,
    });
    for moved in [true, false] {
        write(root, ".agents/.state/pending.json", &journal.to_string());
        if moved {
            fs::create_dir_all(root.join(to).parent().unwrap()).unwrap();
            fs::rename(root.join(dir), root.join(to)).unwrap();
        }
        recover(root, state).unwrap();
        assert_eq!(read(root, file), "Mine\n");
        assert!(!root.join(".agents/.state/pending.json").exists());
    }
}

#[test]
fn a_directory_where_a_skill_file_belongs_can_be_replaced() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    write(root, &format!("{RULES}/odd"), "x\n");
    install_with(root, &cat, "rust-backend", flags(root, None, Some(&[]))).unwrap();
    assert!(read(root, RULES).contains("Body for"));
    assert_eq!(fs::read_to_string(saved_copy(root, &format!("{RULES}/odd"))).unwrap(), "x\n");
    assert_clean(root, &cat);
}

#[test]
fn a_skill_file_that_cannot_be_managed_says_what_to_do() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    write(root, ".agents/skills/architecture-rules/a\\b.md", "x\n");
    let err = apply_with(root, &cat, Some(&[]), None).err().unwrap();
    assert!(err.to_string().contains("a\\b.md"), "{err}");
    assert!(help_of(err).contains("Move it out"));
}

#[test]
fn diff_is_only_suggested_where_it_can_help() {
    let tmp = repo();
    let root = tmp.path();
    let mut cat = offline_catalog();
    write(root, RULES, "Mine\n");
    write(root, ".agents/skills/architecture-rules/notes.md", "Notes\n");
    let err = install_with(root, &cat, "rust-backend", true).err().unwrap();
    assert!(!help_of(err).contains("agent-env diff"));

    fs::remove_dir_all(root.join(".agents")).unwrap();
    install(root, &cat, "rust-backend");
    let files = cat.skills.get_mut("architecture-rules").unwrap().files.as_mut().unwrap();
    files.insert("new.md".to_string(), "New\n".to_string());
    write(root, ".agents/skills/architecture-rules/new.md", "Mine\n");
    let err = update(root, &cat).err().unwrap();
    assert!(err.to_string().contains("new.md (existing)"), "{err}");
    assert!(!help_of(err).contains("agent-env diff"));
}

// --- Skills from Git ---

struct Upstream {
    dir: TempDir,
}

impl Upstream {
    fn new() -> Self {
        let dir = repo();
        write(dir.path(), "skills/ext/SKILL.md", "---\nname: ext\ndescription: Ext\n---\nOne.\n");
        write(dir.path(), "skills/ext/refs/same.md", "Same in every version\n");
        commit(dir.path(), "one");
        Self { dir }
    }

    fn head(&self) -> String {
        git(self.dir.path(), &["rev-parse", "HEAD"])
    }

    fn release(&self, body: &str) -> String {
        write(
            self.dir.path(),
            "skills/ext/SKILL.md",
            &format!("---\nname: ext\ndescription: Ext\n---\n{body}\n"),
        );
        commit(self.dir.path(), body);
        self.head()
    }

    fn sources(&self) -> Sources {
        let url = format!("file://{}", self.dir.path().display());
        Sources::new(Some(Arc::new(move |_: &str| url.clone())))
    }
}

fn unreachable_sources() -> Sources {
    Sources::new(Some(Arc::new(|_: &str| "file:///nonexistent/agent-env".to_string())))
}

fn install_ext(root: &Path, cat: &Catalog, up: &Upstream, skill: &str) -> Result<ApplyOutput, ShellError> {
    install_external_skill(
        root,
        cat,
        InstallExternalSkillArgs {
            repo: "example/skills",
            skill,
            source_path: "skills/ext",
            revision: Some(&up.head()),
            path: ".",
            manual: false,
            local: false,
            no_hooks: true,
        },
        &mut up.sources(),
    )
}

#[test]
fn keeping_an_edited_git_skill_needs_no_network() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    let up = Upstream::new();
    install_ext(root, &cat, &up, "ext").unwrap();
    let file = ".agents/skills/ext/SKILL.md";
    edit(root, file);

    let apply = |keep: Option<&[&str]>, sources: &mut Sources| {
        let options = ApplyProjectOptions {
            resolution: flags(root, keep, None).resolution,
            ..Default::default()
        };
        apply_project(root, &cat, options, sources)
    };
    let err = apply(None, &mut unreachable_sources()).err().unwrap();
    assert!(err.to_string().contains(&format!("{file} (edited)")), "{err}");
    apply(Some(&[]), &mut unreachable_sources()).unwrap();
    apply(None, &mut unreachable_sources()).unwrap();
    assert_clean(root, &cat);

    let found = diff_project(root, &cat, &mut up.sources()).unwrap();
    assert!(render_diff(&found, false).unwrap().contains("+My own line."));
}

#[test]
fn a_wrong_skill_name_is_answered_with_the_right_one() {
    let tmp = repo();
    let up = Upstream::new();
    let err = install_ext(tmp.path(), &offline_catalog(), &up, "extra").err().unwrap();
    assert!(err.to_string().contains("expected `extra`"), "{err}");
    assert!(err.to_string().contains("name: ext`"), "{err}");
    assert!(help_of(err).contains("Use `ext`"));
}

// --- Branch merges ---

/// Two branches that each install one profile, merged with conflicts.
fn merged_profiles(cat: &Catalog, first: &str, second: &str) -> TempDir {
    let tmp = repo();
    let root = tmp.path();
    git(root, &["checkout", "-q", "-b", "other"]);
    install(root, cat, second);
    commit(root, "second");
    git(root, &["checkout", "-q", "main"]);
    install(root, cat, first);
    commit(root, "first");
    let (ok, text) = try_git(root, &["merge", "other"]);
    assert!(!ok && text.contains("CONFLICT"), "the merge must conflict: {text}");
    tmp
}

fn profiles(root: &Path) -> Vec<String> {
    let manifest: Value = serde_json::from_str(&read(root, SHARED_PATH)).unwrap();
    let list = manifest["components"]["."].as_array().unwrap();
    list.iter().map(|v| v.as_str().unwrap().to_string()).collect()
}

#[test]
fn rebuild_lock_finishes_a_merge_of_two_profiles() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();

    let err = read_project(root).err().unwrap();
    assert!(err.to_string().contains("Unresolved merge conflict"), "{err}");
    assert!(help_of(err).contains("--rebuild-lock"));

    let out = rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert!(out.summary.contains("HEAD and MERGE_HEAD"), "{}", out.summary);
    assert_eq!(profiles(root), ["rust-backend", "react"]);
    let agents = read(root, "AGENTS.md");
    assert!(!agents.contains("<<<<<<<") && !agents.contains(">>>>>>>"), "{agents}");
    assert_clean(root, &cat);
    commit(root, "merge");

    // The result is the same as installing both profiles in one place.
    let plain = repo();
    install(plain.path(), &cat, "rust-backend");
    install(plain.path(), &cat, "react");
    assert_eq!(agents, read(plain.path(), "AGENTS.md"));
    assert_eq!(read(root, SHARED_LOCK), read(plain.path(), SHARED_LOCK));

    // AgentEnv still owns everything: removing both profiles leaves nothing behind.
    for p in ["rust-backend", "react"] {
        remove_project_profile(root, &cat, p, ".", true, &mut Sources::default()).unwrap();
    }
    assert!(!root.join("AGENTS.md").exists());
    assert_eq!(fs::read_dir(root.join(".agents/skills")).map(|d| d.count()).unwrap_or(0), 0);
}

#[test]
fn rebuild_lock_repairs_a_bad_merge_that_was_already_committed() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    git(root, &["checkout", "-q", "--ours", "--", "."]);
    let manifest = read(root, SHARED_PATH).replace("\"rust-backend\"", "\"rust-backend\", \"react\"");
    write(root, SHARED_PATH, &manifest);
    write(root, SHARED_LOCK, &read(root, SHARED_LOCK).replacen("\"owned\": true", "\"owned\": false", 1));
    commit(root, "bad merge");

    let err = read_project(root).err().unwrap();
    assert!(err.to_string().contains("Lock integrity mismatch"), "{err}");
    assert!(help_of(err).contains("--rebuild-lock"));
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!(profiles(root), ["rust-backend", "react"]);
    assert_clean(root, &cat);
}

#[test]
fn rebuild_lock_uses_the_index_after_a_squash_merge() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    git(root, &["merge", "--abort"]);
    assert!(!try_git(root, &["merge", "--squash", "other"]).0);
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!(profiles(root), ["rust-backend", "react"]);
    assert_clean(root, &cat);
}

#[test]
fn rebuild_lock_restores_a_damaged_lock_and_still_reports_edits() {
    let tmp = repo();
    let root = tmp.path();
    let cat = offline_catalog();
    install(root, &cat, "rust-backend");
    commit(root, "install");
    let lock = read(root, SHARED_LOCK);
    write(root, SHARED_LOCK, "{");
    edit(root, RULES);

    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("{RULES} (edited)")), "{err}");
    git(root, &["checkout", "--", RULES]);
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!(read(root, SHARED_LOCK), lock);
}

#[test]
fn rebuild_lock_leaves_conflicts_in_the_users_own_text_alone() {
    let cat = offline_catalog();
    let tmp = repo();
    let root = tmp.path();
    write(root, "AGENTS.md", "# House rules\n");
    install(root, &cat, "rust-backend");
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    write(root, "AGENTS.md", &read(root, "AGENTS.md").replace("House", "Their"));
    commit(root, "theirs");
    git(root, &["checkout", "-q", "main"]);
    write(root, "AGENTS.md", &read(root, "AGENTS.md").replace("House", "Our"));
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);

    let conflicted = read(root, "AGENTS.md");
    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("Unresolved merge conflict in AGENTS.md"), "{err}");
    assert_eq!(read(root, "AGENTS.md"), conflicted);
}

#[test]
fn rebuild_lock_never_reuses_half_of_a_git_skill() {
    let cat = offline_catalog();
    let up = Upstream::new();
    let tmp = repo();
    let root = tmp.path();
    install_ext(root, &cat, &up, "ext").unwrap();
    commit(root, "base");

    // Each branch moves the skill to a different commit, as `skill update` does.
    let pin = |revision: &str| {
        let cur = read_project(root).unwrap();
        let mut shared = cur.shared.clone();
        shared.skills[0].git.as_mut().unwrap().revision = revision.to_string();
        let options = ApplyProjectOptions {
            shared: Some(shared),
            ..Default::default()
        };
        apply_project(root, &cat, options, &mut up.sources()).unwrap();
    };
    let (two, three) = (up.release("Two."), up.release("Three."));
    git(root, &["checkout", "-q", "-b", "other"]);
    pin(&two);
    commit(root, "two");
    git(root, &["checkout", "-q", "main"]);
    pin(&three);
    commit(root, "three");
    assert!(!try_git(root, &["merge", "other"]).0);

    let err = rebuild(root, &cat, &mut up.sources()).err().unwrap();
    assert!(err.to_string().contains("Both branches changed skill ext"), "{err}");

    git(root, &["checkout", "-q", "--theirs", "--", SHARED_PATH]);
    rebuild(root, &cat, &mut up.sources()).unwrap();
    assert!(read(root, ".agents/skills/ext/SKILL.md").contains("Two."));
    assert!(root.join(".agents/skills/ext/refs/same.md").exists());
    assert_clean(root, &cat);
}

const PROTOCOL: &str = ".agents/skills/engineering-protocol/SKILL.md";

/// A repository with one profile, and a branch `other` that only refreshed a skill to "Version two".
fn updated_on_other() -> (TempDir, Catalog, Catalog) {
    let (tmp, old) = (repo(), offline_catalog());
    let root = tmp.path();
    install(root, &old, "rust-backend");
    commit(root, "base");
    let mut new = old.clone();
    set_body(&mut new, "engineering-protocol", "Version two.");
    git(root, &["checkout", "-q", "-b", "other"]);
    update(root, &new).unwrap();
    commit(root, "update");
    git(root, &["checkout", "-q", "main"]);
    (tmp, old, new)
}

fn install_at(root: &Path, cat: &Catalog, profile: &str, path: &str) {
    write(root, &format!("{path}/README.md"), "App\n");
    install_project_profile(root, cat, profile, path, true, None, &mut Sources::default()).unwrap();
}

#[test]
fn rebuild_lock_keeps_an_update_from_the_other_branch() {
    for command in ["merge", "squash", "rebase", "cherry-pick"] {
        let (tmp, old, _) = updated_on_other();
        let root = tmp.path();
        install_at(root, &old, "react", "apps/web");
        commit(root, "app");
        let args: &[&str] = match command {
            "merge" => &["merge", "other"],
            "squash" => &["merge", "--squash", "other"],
            "rebase" => &["rebase", "main", "other"],
            _ => &["cherry-pick", "other"],
        };
        let (ok, text) = try_git(root, args);
        assert!(!ok && text.contains("CONFLICT"), "{command}: {text}");

        rebuild(root, &old, &mut Sources::default()).unwrap_or_else(|e| panic!("{command}: {e}"));
        assert!(read(root, PROTOCOL).contains("Version two."), "{command}");
        assert!(root.join("apps/web/.agents/skills").exists(), "{command}");
        assert_clean(root, &old);

        // Running it again changes nothing.
        let lock = read(root, SHARED_LOCK);
        rebuild(root, &old, &mut Sources::default()).unwrap();
        assert_eq!(read(root, SHARED_LOCK), lock, "{command}");
    }
}

#[test]
fn rebuild_lock_uses_pinned_content_instead_of_the_active_catalog() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    let mut elsewhere = cat.clone();
    set_body(&mut elsewhere, "engineering-protocol", "Version nine.");
    elsewhere.profiles.remove("react");
    rebuild(root, &elsewhere, &mut Sources::default()).unwrap();
    assert_eq!(profiles(root), ["rust-backend", "react"]);
    assert!(!read(root, PROTOCOL).contains("Version nine."));
}

#[test]
fn rebuild_lock_says_when_both_branches_updated_the_same_skill() {
    let (tmp, old, _) = updated_on_other();
    let root = tmp.path();
    let mut three = old.clone();
    set_body(&mut three, "engineering-protocol", "Version three.");
    update(root, &three).unwrap();
    commit(root, "our update");
    assert!(!try_git(root, &["merge", "other"]).0);
    let out = rebuild(root, &old, &mut Sources::default()).unwrap();
    assert!(read(root, PROTOCOL).contains("Version three."));
    assert!(out.summary.contains("HEAD's version was used: skill engineering-protocol"), "{}", out.summary);
}

#[test]
fn rebuild_lock_does_not_replace_a_skill_the_user_wrote() {
    let cat = offline_catalog();
    let tmp = repo();
    let root = tmp.path();
    git(root, &["checkout", "-q", "-b", "other"]);
    install(root, &cat, "rust-backend");
    commit(root, "install");
    git(root, &["checkout", "-q", "main"]);
    write(root, RULES, "House style.\n");
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);

    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("Unresolved merge conflict in {RULES}")), "{err}");

    git(root, &["checkout", "-q", "--ours", "--", RULES]);
    git(root, &["add", RULES]);
    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(RULES), "{err}");
    let options = ApplyProjectOptions {
        rebuild_lock: true,
        resolution: flags(root, Some(&[RULES]), None).resolution,
        ..Default::default()
    };
    apply_project(root, &cat, options, &mut Sources::default()).unwrap();
    assert_clean(root, &cat);
    remove_project_profile(root, &cat, "rust-backend", ".", true, &mut Sources::default()).unwrap();
    assert_eq!(read(root, RULES), "House style.\n");
}

#[test]
fn rebuild_lock_combines_the_mcp_servers_of_both_branches() {
    let cat = offline_catalog();
    let add = |root: &Path, name: &str| add_server(root, &cat, name);
    let merged = |settings: Option<&str>, conflict: bool| {
        let tmp = repo();
        let root = tmp.path().to_path_buf();
        if let Some(text) = settings {
            write(&root, ".codex/config.toml", text);
            write(&root, ".mcp.json", "{\n  \"mine\": true\n}\n");
        }
        install(&root, &cat, "rust-backend");
        commit(&root, "base");
        git(&root, &["checkout", "-q", "-b", "other"]);
        add(&root, "beta");
        if conflict {
            write(&root, ".mcp.json", &read(&root, ".mcp.json").replace("true", "\"theirs\""));
        }
        commit(&root, "beta");
        git(&root, &["checkout", "-q", "main"]);
        add(&root, "alpha");
        if conflict {
            write(&root, ".mcp.json", &read(&root, ".mcp.json").replace("true", "\"ours\""));
        }
        commit(&root, "alpha");
        assert!(!try_git(&root, &["merge", "other"]).0);
        assert!(read(&root, ".mcp.json").contains("<<<<<<<"));
        (tmp, root)
    };

    for settings in [None, Some("model = \"mine\"\n")] {
        let (_tmp, root) = merged(settings, false);
        rebuild(&root, &cat, &mut Sources::default()).unwrap();
        for file in [".mcp.json", ".codex/config.toml", SHARED_PATH] {
            let text = read(&root, file);
            assert!(text.contains("alpha") && text.contains("beta") && !text.contains("<<<<<<<"), "{text}");
        }
        assert_eq!(read(&root, ".mcp.json").contains("mine"), settings.is_some());
        assert_clean(&root, &cat);
        let lock = read(&root, SHARED_LOCK);
        rebuild(&root, &cat, &mut Sources::default()).unwrap();
        assert_eq!(read(&root, SHARED_LOCK), lock);

        // Both entries are still AgentEnv's to remove.
        for name in ["alpha", "beta"] {
            remove_mcp_server(&root, &cat, name, true, &mut Sources::default()).unwrap();
        }
        match settings {
            Some(text) => {
                assert_eq!(read(&root, ".codex/config.toml").trim(), text.trim());
                assert!(read(&root, ".mcp.json").contains("mine"));
            }
            None => assert!(!root.join(".mcp.json").exists() && !root.join(".codex/config.toml").exists()),
        }
    }

    // The user's own settings conflict as well.
    let (_tmp, root) = merged(Some("model = \"mine\"\n"), true);
    let before = read(&root, ".mcp.json");
    let err = rebuild(&root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("Unresolved merge conflict in .mcp.json"), "{err}");
    assert_eq!(read(&root, ".mcp.json"), before);
    git(&root, &["checkout", "-q", "--theirs", "--", ".mcp.json"]);
    rebuild(&root, &cat, &mut Sources::default()).unwrap();
    let text = read(&root, ".mcp.json");
    assert!(text.contains("alpha") && text.contains("beta") && text.contains("theirs"), "{text}");
    assert_clean(&root, &cat);
}

fn add_server(root: &Path, cat: &Catalog, name: &str) {
    let server = McpServer {
        name: name.to_string(),
        command: Some("npx".to_string()),
        args: vec!["-y".to_string(), format!("@example/{name}")],
        ..Default::default()
    };
    add_mcp_server(root, cat, server, false, true, &mut Sources::default()).unwrap();
}

/// A merge of `main`, which added alpha, with `other`, which added beta. `on_other` edits first.
fn merged_servers(harnesses: &[&str], on_main: impl Fn(&Path), on_other: impl Fn(&Path)) -> (TempDir, Catalog) {
    let (tmp, cat) = (repo(), offline_catalog());
    let root = tmp.path();
    let list: Vec<String> = harnesses.iter().map(|h| h.to_string()).collect();
    install_project_profile(root, &cat, "rust-backend", ".", true, Some(&list), &mut Sources::default()).unwrap();
    add_server(root, &cat, "base");
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    add_server(root, &cat, "beta");
    on_other(root);
    commit(root, "beta");
    git(root, &["checkout", "-q", "main"]);
    add_server(root, &cat, "alpha");
    on_main(root);
    commit(root, "alpha");
    assert!(!try_git(root, &["merge", "other"]).0);
    (tmp, cat)
}

#[test]
fn rebuild_lock_never_drops_settings_inside_an_mcp_server() {
    let beta = "[mcp_servers.beta]";
    let edits: [(&str, &str, &str); 3] = [
        (".mcp.json", "\"beta\": {", "\"beta\": {\n      \"timeout\": 99,"),
        (".codex/config.toml", beta, "[mcp_servers.beta]\nenabled_tools = [\"x\"]"),
        (".codex/config.toml", beta, "# Only for reviews\n[mcp_servers.beta]"),
    ];
    for (file, from, to) in edits {
        let change = |root: &Path| {
            let text = read(root, file);
            assert!(text.contains(from), "{text}");
            write(root, file, &text.replace(from, to));
        };
        let (tmp, cat) = merged_servers(&["claude", "codex"], |_| {}, change);
        let root = tmp.path();
        let before = read(root, file);
        let err = rebuild(root, &cat, &mut Sources::default()).err().expect(to);
        assert!(err.to_string().contains(&format!("Unresolved merge conflict in {file}")), "{err}");
        assert_eq!(read(root, file), before);
        // Settling that file by hand is the way on.
        git(root, &["checkout", "-q", "--theirs", "--", file]);
        rebuild(root, &cat, &mut Sources::default()).unwrap();
        let text = read(root, file);
        assert!(text.contains(to.trim_end_matches(',')) && text.contains("alpha"), "{text}");
        assert_clean(root, &cat);
    }

    // Settings that both sides have, or only ours, are no obstacle.
    let (tmp, cat) = merged_servers(
        &["claude"],
        |root| write(root, ".mcp.json", &read(root, ".mcp.json").replace("\"alpha\": {", "\"alpha\": {\n      \"timeout\": 99,")),
        |_| {},
    );
    rebuild(tmp.path(), &cat, &mut Sources::default()).unwrap();
    let text = read(tmp.path(), ".mcp.json");
    assert!(text.contains("99") && text.contains("beta"), "{text}");
}

#[test]
fn rebuild_lock_leaves_the_users_own_mcp_server_theirs() {
    let (tmp, cat) = (repo(), offline_catalog());
    let root = tmp.path();
    let claude = ["claude".to_string()];
    install_project_profile(root, &cat, "rust-backend", ".", true, Some(&claude), &mut Sources::default()).unwrap();
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    add_server(root, &cat, "foo");
    let own = read(root, ".mcp.json");
    commit(root, "foo");
    git(root, &["checkout", "-q", "main"]);
    write(root, ".mcp.json", &own);
    add_server(root, &cat, "foo");
    add_server(root, &cat, "alpha");
    commit(root, "own foo");
    assert!(!try_git(root, &["merge", "other"]).0);
    git(root, &["checkout", "-q", "--ours", "--", ".mcp.json"]);
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    remove_mcp_server(root, &cat, "foo", true, &mut Sources::default()).unwrap();
    assert!(read(root, ".mcp.json").contains("foo"));
}

#[test]
fn rebuild_lock_gets_past_a_broken_mcp_config_in_history() {
    let twice = "{\n  \"mcpServers\": {\n    \"mine\": {\"command\": \"a\"},\n    \"mine\": {\"command\": \"b\"},";
    let start = "{\n  \"mcpServers\": {";
    for (from, to) in [(start, twice), ("{\n", "// Note\n{\n")] {
        for committed in [false, true] {
            let (tmp, cat) = merged_servers(&["claude"], |_| {}, |root| {
                write(root, ".mcp.json", &read(root, ".mcp.json").replacen(from, to, 1));
            });
            let root = tmp.path();
            git(root, &["checkout", "-q", "--ours", "--", ".mcp.json"]);
            if committed {
                git(root, &["checkout", "-q", "--ours", "--", SHARED_PATH]);
                write(root, SHARED_LOCK, "{}\n");
                commit(root, "bad merge");
            }
            rebuild(root, &cat, &mut Sources::default()).unwrap();
            assert!(read(root, ".mcp.json").contains("alpha"));
            assert_clean(root, &cat);
        }
    }
}

#[test]
fn an_mcp_server_that_a_merge_left_twice_is_reported() {
    let (tmp, cat) = (repo(), offline_catalog());
    let root = tmp.path();
    install(root, &cat, "rust-backend");
    let text = r#"{"mcpServers": {"zeta": {"command": "mine"}, "zeta": {"command": "npx"}}}"#;
    write(root, ".mcp.json", text);
    let server = McpServer { name: "eta".into(), command: Some("npx".into()), ..Default::default() };
    let err = add_mcp_server(root, &cat, server.clone(), false, true, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("more than one MCP server named zeta"), "{err}");
    assert_eq!(read(root, ".mcp.json"), text);

    write(root, ".mcp.json", r#"{"mcpServers": {}, "mcpServers": {}}"#);
    let err = add_mcp_server(root, &cat, server, false, true, &mut Sources::default()).err().unwrap();
    assert!(help_of(err).contains("Combine them"));
}

#[test]
fn rebuild_lock_owns_an_mcp_server_that_git_moved_with_its_file() {
    let (tmp, cat) = merged_servers(
        &["claude", "antigravity"],
        |root| {
            let list = ["claude".to_string(), "cursor".to_string()];
            set_project_harnesses(root, &offline_catalog(), &list, false, false, true, &mut Sources::default()).unwrap();
        },
        |_| {},
    );
    let root = tmp.path();
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert!(read(root, ".cursor/mcp.json").contains("beta"));
    remove_mcp_server(root, &cat, "beta", true, &mut Sources::default()).unwrap();
    assert!(!read(root, ".cursor/mcp.json").contains("beta"));
    assert!(!root.join(".agents/mcp_config.json").exists());
    assert_clean(root, &cat);
}

#[test]
fn rebuild_lock_reports_an_edit_that_git_merged_into_an_update() {
    let mut cat = offline_catalog();
    let lines = |first: &str| format!("{first}\n\nA\n\nB\n\nC\n\nD\n\nLast");
    set_body(&mut cat, "engineering-protocol", &lines("One"));
    let tmp = repo();
    let root = tmp.path();
    install(root, &cat, "rust-backend");
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    let mut new = cat.clone();
    set_body(&mut new, "engineering-protocol", &lines("Two"));
    update(root, &new).unwrap();
    commit(root, "update");
    git(root, &["checkout", "-q", "main"]);
    install(root, &cat, "react");
    commit(root, "react");
    edit(root, PROTOCOL);
    commit(root, "hand edit");
    assert!(!try_git(root, &["merge", "other"]).0);
    assert!(!read(root, PROTOCOL).contains("<<<<<<<"));

    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("{PROTOCOL} (edited)")), "{err}");
    assert!(read(root, PROTOCOL).contains("My own line."));
}

#[test]
fn rebuild_lock_refuses_to_guess_when_the_other_side_is_damaged() {
    let cat = offline_catalog();
    let tmp = repo();
    let root = tmp.path();
    git(root, &["checkout", "-q", "-b", "other"]);
    install(root, &cat, "react");
    write(root, SHARED_LOCK, &read(root, SHARED_LOCK).replacen("true", "false", 1));
    commit(root, "damaged");
    git(root, &["checkout", "-q", "main"]);
    install(root, &cat, "rust-backend");
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);
    let err = rebuild(root, &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("MERGE_HEAD"), "{err}");
}

#[test]
fn rebuild_lock_finds_a_bad_merge_below_later_commits() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    commit_bad_merge(root);
    write(root, "later.txt", "later\n");
    commit(root, "later");

    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_clean(root, &cat);
    for p in ["rust-backend", "react"] {
        remove_project_profile(root, &cat, p, ".", true, &mut Sources::default()).unwrap();
    }
    assert_eq!(fs::read_dir(root.join(".agents/skills")).map(|d| d.count()).unwrap_or(0), 0);
}

#[test]
fn rebuild_lock_works_with_the_diff3_conflict_style() {
    let cat = offline_catalog();
    for house_rules in [None, Some("# House rules\n")] {
        let tmp = repo();
        let root = tmp.path();
        git(root, &["config", "merge.conflictStyle", "diff3"]);
        if let Some(text) = house_rules {
            write(root, "AGENTS.md", text);
            commit(root, "rules");
        }
        git(root, &["checkout", "-q", "-b", "other"]);
        install(root, &cat, "react");
        commit(root, "react");
        git(root, &["checkout", "-q", "main"]);
        install(root, &cat, "rust-backend");
        commit(root, "rust");
        assert!(!try_git(root, &["merge", "other"]).0);
        rebuild(root, &cat, &mut Sources::default()).unwrap();
        let agents = read(root, "AGENTS.md");
        assert_eq!(agents.matches(BEGIN_MARKER).count(), 1, "{agents}");
        assert!(!agents.contains("<<<<<<<") && !agents.contains("|||||||"), "{agents}");
        assert!(agents.starts_with(house_rules.unwrap_or(BEGIN_MARKER)), "{agents}");
        assert_clean(root, &cat);
    }
}

/// Commits the merge of two profiles with both declared but a lock that lost one side.
fn commit_bad_merge(root: &Path) {
    git(root, &["checkout", "-q", "--ours", "--", "."]);
    let manifest = read(root, SHARED_PATH).replace("\"rust-backend\"", "\"rust-backend\", \"react\"");
    write(root, SHARED_PATH, &manifest);
    write(root, SHARED_LOCK, "{}\n");
    commit(root, "bad merge");
}

#[test]
fn rebuild_lock_reports_edits_that_have_nothing_to_do_with_the_merge() {
    let cat = offline_catalog();
    let mut base = cat.clone();
    set_body(&mut base, "engineering-protocol", "Base.");
    // Both branches start from a repository that already has the skill.
    let start = || {
        let tmp = repo();
        let root = tmp.path().to_path_buf();
        install(&root, &base, "rust-backend");
        commit(&root, "base");
        git(&root, &["checkout", "-q", "-b", "other"]);
        install(&root, &base, "react");
        commit(&root, "react");
        git(&root, &["checkout", "-q", "main"]);
        install(&root, &base, "supabase");
        commit(&root, "supabase");
        (tmp, root)
    };

    // An edit that was not committed when the merge started.
    let (_tmp, root) = start();
    edit(&root, PROTOCOL);
    assert!(!try_git(&root, &["merge", "other"]).0);
    let err = rebuild(&root, &base, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("{PROTOCOL} (edited)")), "{err}");
    let options = ApplyProjectOptions {
        rebuild_lock: true,
        resolution: flags(&root, Some(&[]), None).resolution,
        ..Default::default()
    };
    apply_project(&root, &base, options, &mut Sources::default()).unwrap();
    assert!(read(&root, PROTOCOL).contains("My own line."));
    assert!(!read(&root, "AGENTS.md").contains("<<<<<<<"));
    assert_clean(&root, &base);

    // An edit that was committed after a bad merge.
    let (_tmp, root) = start();
    assert!(!try_git(&root, &["merge", "other"]).0);
    write(&root, SHARED_LOCK, "{}\n");
    git(&root, &["checkout", "-q", "--ours", "--", SHARED_PATH, "AGENTS.md"]);
    commit(&root, "bad merge");
    edit(&root, PROTOCOL);
    commit(&root, "edit");
    let err = rebuild(&root, &base, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("{PROTOCOL} (edited)")), "{err}");
}

#[test]
fn rebuild_lock_looks_past_unrelated_merges() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    commit_bad_merge(root);
    for n in ["one", "two"] {
        git(root, &["checkout", "-q", "-b", n]);
        write(root, &format!("{n}.txt"), n);
        commit(root, n);
        git(root, &["checkout", "-q", "main"]);
        git(root, &["merge", "-q", "--no-ff", "-m", n, n]);
    }
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_clean(root, &cat);
    for p in ["rust-backend", "react"] {
        remove_project_profile(root, &cat, p, ".", true, &mut Sources::default()).unwrap();
    }
    assert_eq!(fs::read_dir(root.join(".agents/skills")).map(|d| d.count()).unwrap_or(0), 0);
}

#[test]
fn rebuild_lock_lists_files_whose_record_a_squash_lost() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    git(root, &["merge", "--abort"]);
    assert!(!try_git(root, &["merge", "--squash", "other"]).0);
    commit_bad_merge(root);
    let out = rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert!(out.summary.contains("without a record"), "{}", out.summary);
    assert_clean(root, &cat);
}

#[test]
fn a_file_with_conflict_markers_cannot_be_kept_by_name() {
    let cat = offline_catalog();
    let tmp = merged_profiles(&cat, "rust-backend", "react");
    let root = tmp.path();
    let options = ApplyProjectOptions {
        rebuild_lock: true,
        resolution: flags(root, Some(&["AGENTS.md"]), None).resolution,
        ..Default::default()
    };
    let err = apply_project(root, &cat, options, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("Unresolved merge conflict in AGENTS.md"), "{err}");
}

#[test]
fn an_update_can_turn_a_folder_into_a_file_and_back() {
    let with = |extra: &str| {
        let mut cat = offline_catalog();
        let files = cat.skills.get_mut("architecture-rules").unwrap().files.as_mut().unwrap();
        files.insert(extra.to_string(), "Text\n".to_string());
        cat
    };
    let (folder, file) = (with("refs/a.md"), with("refs"));
    let refs = ".agents/skills/architecture-rules/refs";
    let start = || {
        let tmp = repo();
        install(tmp.path(), &folder, "rust-backend");
        tmp
    };

    let tmp = start();
    let root = tmp.path();
    update(root, &file).unwrap();
    assert_eq!(read(root, refs), "Text\n");
    assert_clean(root, &file);
    update(root, &folder).unwrap();
    assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
    assert_clean(root, &folder);

    // With the user's own file in the folder there is something to decide.
    for keep in [true, false] {
        let tmp = start();
        let root = tmp.path();
        let mine = format!("{refs}/mine.md");
        write(root, &mine, "Mine\n");
        let err = update(root, &file).err().unwrap();
        assert!(err.to_string().contains(&mine), "{err}");
        let all: Option<&[&str]> = Some(&[]);
        let options = ApplyProjectOptions {
            update: true,
            resolution: flags(root, all.filter(|_| keep), all.filter(|_| !keep)).resolution,
            ..Default::default()
        };
        apply_project(root, &file, options, &mut Sources::default()).unwrap();
        if keep {
            assert_eq!(read(root, &mine), "Mine\n");
            assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
        } else {
            assert_eq!(read(root, refs), "Text\n");
            assert_eq!(fs::read_to_string(saved_copy(root, &mine)).unwrap(), "Mine\n");
        }
        assert_clean(root, &file);
        apply_with(root, &file, None, None).unwrap();
        assert_clean(root, &file);
    }

    // Interrupted with the folder still in place.
    let tmp = start();
    let root = tmp.path();
    let before = agent_env::shell::fs_tx::snapshot(root, &format!("{refs}/a.md")).unwrap();
    let ops = [
        Op { path: format!("{refs}/a.md"), before, after: None },
        Op { path: refs.to_string(), before: None, after: link_snap("x") },
    ];
    let journal = serde_json::json!({ "schema": 1, "root": root, "operations": ops });
    write(root, ".agents/.state/pending.json", &journal.to_string());
    recover(root, ".agents/.state").unwrap();
    assert_clean(root, &folder);
}

/// Both branches updated the protocol skill, in different lines or in the same one.
fn updated_on_both(same_line: bool) -> (TempDir, Catalog) {
    let lines = |first: &str, last: &str| format!("{first}\n\nA\n\nB\n\nC\n\nD\n\n{last}");
    let mut cat = offline_catalog();
    set_body(&mut cat, "engineering-protocol", &lines("One", "One"));
    let tmp = repo();
    let root = tmp.path();
    install(root, &cat, "rust-backend");
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    let mut other = cat.clone();
    set_body(&mut other, "engineering-protocol", &lines("Two", "One"));
    update(root, &other).unwrap();
    commit(root, "two");
    git(root, &["checkout", "-q", "main"]);
    set_body(&mut cat, "engineering-protocol", &if same_line { lines("Three", "One") } else { lines("One", "Three") });
    update(root, &cat).unwrap();
    commit(root, "three");
    assert!(!try_git(root, &["merge", "other"]).0);
    assert_eq!(read(root, PROTOCOL).contains("<<<<<<<"), same_line);
    (tmp, cat)
}

#[test]
fn rebuild_lock_tells_an_edit_from_what_git_merged() {
    let assert_edited = |root: &Path, cat: &Catalog, case: &str| {
        let err = rebuild(root, cat, &mut Sources::default()).err().expect(case);
        assert!(err.to_string().contains(&format!("{PROTOCOL} (edited)")), "{case}: {err}");
        let options = ApplyProjectOptions {
            rebuild_lock: true,
            resolution: flags(root, Some(&[]), None).resolution,
            ..Default::default()
        };
        apply_project(root, cat, options, &mut Sources::default()).unwrap();
        assert!(read(root, PROTOCOL).contains("My own line."), "{case}");
        assert_clean(root, cat);
    };

    for same_line in [false, true] {
        let (tmp, cat) = updated_on_both(same_line);
        rebuild(tmp.path(), &cat, &mut Sources::default()).unwrap();
        assert!(read(tmp.path(), PROTOCOL).contains("Three"));
        assert_clean(tmp.path(), &cat);
        // Edited after the rebuild, with Git still calling the file unmerged.
        edit(tmp.path(), PROTOCOL);
        assert_edited(tmp.path(), &cat, "after a rebuild");
    }

    let (tmp, cat) = updated_on_both(false);
    edit(tmp.path(), PROTOCOL);
    git(tmp.path(), &["add", PROTOCOL]);
    assert_edited(tmp.path(), &cat, "staged");

    let (tmp, cat) = updated_on_both(false);
    edit(tmp.path(), PROTOCOL);
    write(tmp.path(), SHARED_LOCK, "{}\n");
    commit(tmp.path(), "bad merge");
    assert_edited(tmp.path(), &cat, "in the merge commit");

    let (tmp, cat) = updated_on_both(true);
    write(tmp.path(), PROTOCOL, "---\nname: engineering-protocol\n---\nMy own line.\n");
    assert_edited(tmp.path(), &cat, "own resolution");

    // An edit next to markers that are still there cannot be kept as it is.
    let (tmp, cat) = updated_on_both(true);
    edit(tmp.path(), PROTOCOL);
    let err = rebuild(tmp.path(), &cat, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains("Unresolved merge conflict"), "{err}");
    assert!(read(tmp.path(), PROTOCOL).contains("My own line."));
}

#[test]
fn a_kept_file_where_an_update_has_a_folder_can_stay_or_be_handed_back() {
    let with = |extra: &str| {
        let mut cat = offline_catalog();
        let files = cat.skills.get_mut("architecture-rules").unwrap().files.as_mut().unwrap();
        files.insert(extra.to_string(), "Text\n".to_string());
        cat
    };
    let (folder, file) = (with("refs/a.md"), with("refs"));
    let refs = ".agents/skills/architecture-rules/refs";
    let update_with = |root: &Path, cat: &Catalog, keep: Option<&[&str]>, overwrite: Option<&[&str]>| {
        let options = ApplyProjectOptions {
            update: true,
            resolution: flags(root, keep, overwrite).resolution,
            ..Default::default()
        };
        apply_project(root, cat, options, &mut Sources::default())
    };

    // Kept before the update, or with it.
    for before in [true, false] {
        let tmp = repo();
        let root = tmp.path();
        install(root, &file, "rust-backend");
        edit(root, refs);
        if before {
            apply_with(root, &file, Some(&[]), None).unwrap();
            update(root, &folder).unwrap();
        } else {
            update_with(root, &folder, Some(&[]), None).unwrap();
        }
        assert!(read(root, refs).contains("My own line."));
        assert_clean(root, &folder);
        update_with(root, &folder, None, Some(&[])).unwrap();
        diff_project(root, &folder, &mut Sources::default()).unwrap();
        apply_with(root, &folder, None, None).unwrap();
        assert!(read(root, refs).contains("My own line."));
        if before {
            apply_with(root, &folder, None, Some(&[refs])).unwrap();
            assert!(fs::read_to_string(saved_copy(root, refs)).unwrap().contains("My own line."));
        } else {
            fs::remove_file(root.join(refs)).unwrap();
            apply_with(root, &folder, None, None).unwrap();
        }
        assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
        assert_clean(root, &folder);
    }

    // A file of the user's own that AgentEnv has no record of.
    for keep in [true, false] {
        let tmp = repo();
        let root = tmp.path();
        install(root, &offline_catalog(), "rust-backend");
        write(root, refs, "Mine\n");
        let all: Option<&[&str]> = Some(&[]);
        update_with(root, &folder, all.filter(|_| keep), all.filter(|_| !keep)).unwrap();
        assert_clean(root, &folder);
        if keep {
            assert_eq!(read(root, refs), "Mine\n");
            apply_with(root, &folder, None, Some(&[refs])).unwrap();
        }
        assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
        assert_eq!(fs::read_to_string(saved_copy(root, refs)).unwrap(), "Mine\n");
        assert_clean(root, &folder);
    }

    // The other way round: a kept file in a folder that has to become a file.
    let tmp = repo();
    let root = tmp.path();
    install(root, &folder, "rust-backend");
    let inner = format!("{refs}/a.md");
    edit(root, &inner);
    apply_with(root, &folder, Some(&[]), None).unwrap();
    let err = update_with(root, &file, None, Some(&[])).err().unwrap();
    assert!(err.to_string().contains(&inner), "{err}");
    assert!(help_of(err).contains(&format!("--overwrite {refs}")));
    update_with(root, &file, None, Some(&[refs])).unwrap();
    assert_eq!(read(root, refs), "Text\n");
    assert!(fs::read_to_string(saved_copy(root, &inner)).unwrap().contains("My own line."));
    assert_clean(root, &file);

    // An empty folder inside is moved away too.
    let tmp = repo();
    let root = tmp.path();
    install(root, &folder, "rust-backend");
    fs::create_dir_all(root.join(refs).join("old/older")).unwrap();
    let err = update(root, &file).err().unwrap();
    assert!(err.to_string().contains(&format!("{refs} (existing)")), "{err}");
    update_with(root, &file, None, Some(&[])).unwrap();
    assert_eq!(read(root, refs), "Text\n");
    assert_clean(root, &file);
}

#[test]
fn a_folder_or_link_of_the_users_can_stand_where_an_update_has_a_folder() {
    let with = |extra: &str| {
        let mut cat = offline_catalog();
        let files = cat.skills.get_mut("architecture-rules").unwrap().files.as_mut().unwrap();
        files.insert(extra.to_string(), "Text\n".to_string());
        cat
    };
    let (folder, file, plain) = (with("refs/a.md"), with("refs"), offline_catalog());
    let refs = ".agents/skills/architecture-rules/refs";
    let update_with = |root: &Path, keep: Option<&[&str]>, overwrite: Option<&[&str]>| {
        let options = ApplyProjectOptions {
            update: true,
            resolution: flags(root, keep, overwrite).resolution,
            ..Default::default()
        };
        apply_project(root, &folder, options, &mut Sources::default())
    };
    let (inner, mine) = (format!("{refs}/a.md"), format!("{refs}/mine.md"));

    // The managed file became a folder, and the new version has a folder there as well.
    for case in ["overwrite", "overwrite by name", "keep", "kept before"] {
        let tmp = repo();
        let root = tmp.path();
        install(root, &file, "rust-backend");
        fs::remove_file(root.join(refs)).unwrap();
        write(root, &mine, "Mine\n");
        match case {
            "overwrite" => drop(update_with(root, None, Some(&[])).unwrap()),
            "overwrite by name" => drop(update_with(root, None, Some(&[refs])).unwrap()),
            "keep" => drop(update_with(root, Some(&[]), None).unwrap()),
            _ => {
                apply_with(root, &file, Some(&[]), None).unwrap();
                update_with(root, None, None).unwrap();
            }
        }
        assert_eq!(read(root, &inner), "Text\n", "{case}");
        assert_clean(root, &folder);
        if case.starts_with("ke") {
            assert_eq!(read(root, &mine), "Mine\n", "{case}");
            apply_with(root, &folder, None, Some(&[refs])).unwrap();
        }
        assert!(!root.join(&mine).exists(), "{case}");
        assert_eq!(fs::read_to_string(saved_copy(root, &mine)).unwrap(), "Mine\n");
        assert_clean(root, &folder);
    }

    // A link, in place of a managed file or in addition to them.
    for managed in [true, false] {
        for keep in [true, false] {
            let tmp = repo();
            let root = tmp.path();
            install(root, if managed { &file } else { &plain }, "rust-backend");
            write(root, "docs/a.md", "Docs\n");
            if managed {
                fs::remove_file(root.join(refs)).unwrap();
            }
            symlink("../../../docs", root.join(refs)).unwrap();
            assert!(update_with(root, None, None).err().unwrap().to_string().contains(&format!("{refs} (")));
            let all: Option<&[&str]> = Some(&[]);
            update_with(root, all.filter(|_| keep), all.filter(|_| !keep)).unwrap();
            assert_clean(root, &folder);
            if keep {
                update_with(root, None, None).unwrap();
                assert_eq!(read(root, &inner), "Docs\n");
                apply_with(root, &folder, None, Some(&[refs])).unwrap();
            }
            assert_eq!(read(root, &inner), "Text\n");
            assert_eq!(read(root, "docs/a.md"), "Docs\n", "a link is never followed");
            assert_clean(root, &folder);
        }
    }
}

#[test]
fn every_kind_of_skill_treats_links_and_folders_inside_it_the_same_way() {
    // Each kind lives in a different folder.
    for kind in ["public", "private", "local"] {
        let up = Upstream::new();
        git(up.dir.path(), &["mv", "skills/ext/refs", "skills/ext/other"]);
        write(up.dir.path(), "skills/ext/refs", "A file\n");
        let with_file = up.release("One.");
        fs::remove_file(up.dir.path().join("skills/ext/refs")).unwrap();
        write(up.dir.path(), "skills/ext/refs/a.md", "Text\n");
        let with_folder = up.release("Two.");
        let cat = offline_catalog();

        let put = |root: &Path, revision: &str, keep: Option<&[&str]>, overwrite: Option<&[&str]>| {
            let mut wanted = read_project(root)?;
            let manifest = if kind == "local" { &mut wanted.local } else { &mut wanted.shared };
            manifest.skills[0].git.as_mut().unwrap().revision = revision.to_string();
            if kind == "private" {
                manifest.skills[0].policy = "private".to_string();
            }
            let options = ApplyProjectOptions {
                shared: Some(wanted.shared),
                local: Some(wanted.local),
                resolution: flags(root, keep, overwrite).resolution,
                ..Default::default()
            };
            apply_project(root, &cat, options, &mut up.sources())
        };
        let start = || {
            let tmp = repo();
            let root = tmp.path();
            install_external_skill(
                root,
                &cat,
                InstallExternalSkillArgs {
                    repo: "example/skills",
                    skill: "ext",
                    source_path: "skills/ext",
                    revision: Some(&with_file),
                    path: ".",
                    manual: false,
                    local: kind == "local",
                    no_hooks: true,
                },
                &mut up.sources(),
            )
            .unwrap();
            put(root, &with_file, None, None).unwrap();
            let base = match kind {
                "public" => ".agents/skills/ext".to_string(),
                "private" => ".agents/library/ext".to_string(),
                _ => {
                    let folder = fs::read_dir(root.join(".agents/.local/skills")).unwrap().next().unwrap();
                    let folder = folder.unwrap().file_name().into_string().unwrap();
                    format!(".agents/.local/skills/{folder}/agent-env-local-ext")
                }
            };
            write(root, "docs/a.md", "Docs\n");
            assert_eq!(read(root, &format!("{base}/refs")), "A file\n", "{kind}");
            (tmp, base)
        };
        let all: Option<&[&str]> = Some(&[]);

        for keep in [true, false] {
            let (tmp, base) = start();
            let root = tmp.path();
            let refs = format!("{base}/refs");
            let target = "../".repeat(base.split('/').count()) + "docs";
            fs::remove_file(root.join(&refs)).unwrap();
            symlink(&target, root.join(&refs)).unwrap();
            let err = put(root, &with_folder, None, None).err().unwrap();
            assert!(err.to_string().contains(&format!("{refs} (edited)")), "{kind}: {err}");
            put(root, &with_folder, all.filter(|_| keep), all.filter(|_| !keep)).unwrap();
            if keep {
                assert_eq!(fs::read_link(root.join(&refs)).unwrap(), Path::new(&target), "{kind}");
                put(root, &with_folder, None, Some(&[&refs])).unwrap();
            }
            assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n", "{kind}");
            assert_eq!(read(root, "docs/a.md"), "Docs\n", "{kind}");
            assert_clean(root, &cat);

            // The user's own folder in place of the file is reported and saved as well.
            let (tmp, base) = start();
            let root = tmp.path();
            let (refs, mine) = (format!("{base}/refs"), format!("{base}/refs/mine.md"));
            fs::remove_file(root.join(&refs)).unwrap();
            write(root, &mine, "Mine\n");
            if kind == "local" {
                // Notes in a local-only skill never get in the way.
                put(root, &with_folder, None, None).unwrap();
                assert_eq!(read(root, &mine), "Mine\n");
                assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
                assert_clean(root, &cat);
                continue;
            }
            let err = put(root, &with_folder, None, None).err().unwrap();
            assert!(err.to_string().contains(&format!("{mine} (extra)")), "{kind}: {err}");
            put(root, &with_folder, all.filter(|_| keep), all.filter(|_| !keep)).unwrap();
            assert_eq!(root.join(&mine).exists(), keep, "{kind}");
            if !keep {
                assert_eq!(fs::read_to_string(saved_copy(root, &mine)).unwrap(), "Mine\n");
            }
            assert_clean(root, &cat);
        }

        // A link at the skill's folder or above it is refused, whatever was chosen.
        let depth = start().1.split('/').count();
        for level in 1..=depth {
            let (tmp, base) = start();
            let root = tmp.path();
            let linked = base.split('/').take(level).collect::<Vec<_>>().join("/");
            let outside = TempDir::new().unwrap();
            let moved = outside.path().join("moved");
            fs::rename(root.join(&linked), &moved).unwrap();
            symlink(&moved, root.join(&linked)).unwrap();
            let inside = base[linked.len()..].trim_start_matches('/').to_string();
            for (keep, overwrite) in [(None, None), (all, None), (None, all)] {
                let err = put(root, &with_folder, keep, overwrite).err().unwrap();
                assert!(err.to_string().contains("Unsafe"), "{kind}: {linked}: {err}");
                assert_eq!(read(&moved.join(&inside), "refs"), "A file\n");
                assert!(fs::symlink_metadata(root.join(&linked)).unwrap().is_symlink(), "{kind}: {linked}");
            }
        }
    }
}

/// The catalog with these extra files in the rules skill.
fn with_files(extra: &[&str]) -> Catalog {
    let mut cat = offline_catalog();
    let files = cat.skills.get_mut("architecture-rules").unwrap().files.as_mut().unwrap();
    files.extend(extra.iter().map(|p| (p.to_string(), "Text\n".to_string())));
    cat
}

fn update_all(root: &Path, cat: &Catalog, keep: bool) -> Result<ApplyOutput, ShellError> {
    let all: Option<&[&str]> = Some(&[]);
    let options = ApplyProjectOptions {
        update: true,
        resolution: flags(root, all.filter(|_| keep), all.filter(|_| !keep)).resolution,
        ..Default::default()
    };
    apply_project(root, cat, options, &mut Sources::default())
}

#[test]
fn returning_to_an_earlier_version_restores_the_whole_skill_around_a_kept_file() {
    let base = ".agents/skills/architecture-rules";
    // A kept file that the version in between does not have.
    let tmp = repo();
    let root = tmp.path();
    let (one, two) = (with_files(&["notes.md"]), offline_catalog());
    install(root, &one, "rust-backend");
    edit(root, &format!("{base}/notes.md"));
    apply_with(root, &one, Some(&[]), None).unwrap();
    update(root, &two).unwrap();
    update(root, &one).unwrap();
    assert!(root.join(RULES).exists());
    assert!(read(root, &format!("{base}/notes.md")).contains("My own line."));
    assert_clean(root, &one);

    // A kept folder where the version in between has a file.
    let tmp = repo();
    let root = tmp.path();
    let (one, two) = (with_files(&["refs/same.md"]), with_files(&["refs"]));
    install(root, &one, "rust-backend");
    write(root, &format!("{base}/refs/mine.md"), "Mine\n");
    update_all(root, &two, true).unwrap();
    assert_clean(root, &two);
    update_all(root, &one, true).unwrap();
    assert!(root.join(RULES).exists());
    assert_eq!(read(root, &format!("{base}/refs/same.md")), "Text\n");
    assert_eq!(read(root, &format!("{base}/refs/mine.md")), "Mine\n");
    assert_clean(root, &one);
}

#[test]
fn folders_inside_each_other_move_away_together() {
    let tmp = repo();
    let root = tmp.path();
    install(root, &with_files(&["refs/a.md"]), "rust-backend");
    let refs = ".agents/skills/architecture-rules/refs";
    fs::remove_file(root.join(refs).join("a.md")).unwrap();
    let mine = format!("{refs}/a.md/own.md");
    write(root, &mine, "Mine\n");
    let new = with_files(&["refs"]);
    update_all(root, &new, false).unwrap();
    assert_eq!(read(root, refs), "Text\n");
    assert_eq!(fs::read_to_string(saved_copy(root, &mine)).unwrap(), "Mine\n");
    assert_clean(root, &new);
}

#[test]
fn rebuild_lock_never_accepts_markers_in_a_file_that_was_kept() {
    let (tmp, old, _) = updated_on_other();
    let root = tmp.path();
    write(root, PROTOCOL, &read(root, PROTOCOL).replace("Body for", "My body for"));
    apply_with(root, &old, Some(&[]), None).unwrap();
    install_at(root, &old, "react", "apps/web");
    commit(root, "kept");
    assert!(!try_git(root, &["merge", "other"]).0);
    assert!(read(root, PROTOCOL).contains("<<<<<<<"));

    let rebuild_over = |paths: &[&str]| {
        let options = ApplyProjectOptions {
            rebuild_lock: true,
            resolution: flags(root, None, Some(paths)).resolution,
            ..Default::default()
        };
        apply_project(root, &old, options, &mut Sources::default())
    };
    let err = rebuild_over(&[]).err().unwrap();
    assert!(err.to_string().contains(&format!("Unresolved merge conflict in {PROTOCOL}")), "{err}");
    rebuild_over(&[PROTOCOL]).unwrap();
    assert!(read(root, PROTOCOL).contains("Version two."));
    assert_clean(root, &old);

    // The earlier choice does not come back when the rebuild runs once more.
    rebuild(root, &old, &mut Sources::default()).unwrap();
    assert!(!read(root, SHARED_LOCK).contains("\"kept\""));
    edit(root, PROTOCOL);
    let err = rebuild(root, &old, &mut Sources::default()).err().unwrap();
    assert!(err.to_string().contains(&format!("{PROTOCOL} (edited)")), "{err}");
}

#[test]
fn rebuild_lock_can_run_twice_around_a_kept_file_that_is_no_longer_needed() {
    for kept_before in [true, false] {
        let cat = offline_catalog();
        let rust = ".agents/skills/rust-engineering/SKILL.md";
        let tmp = repo();
        let root = tmp.path();
        install(root, &cat, "rust-backend");
        edit(root, rust);
        if kept_before {
            apply_with(root, &cat, Some(&[]), None).unwrap();
        }
        commit(root, "base");
        git(root, &["checkout", "-q", "-b", "other"]);
        let keep = flags(root, Some(&[]), None);
        install_project_profile(root, &cat, "supabase", ".", keep, None, &mut Sources::default()).unwrap();
        commit(root, "supabase");
        git(root, &["checkout", "-q", "main"]);
        let keep = flags(root, Some(&[]), None);
        remove_project_profile(root, &cat, "rust-backend", ".", keep, &mut Sources::default()).unwrap();
        install_at(root, &cat, "react", "apps/web");
        commit(root, "react");
        assert!(!try_git(root, &["merge", "other"]).0);
        let options = || ApplyProjectOptions {
            rebuild_lock: true,
            resolution: flags(root, Some(&[]), None).resolution,
            ..Default::default()
        };
        apply_project(root, &cat, options(), &mut Sources::default()).unwrap();
        assert_clean(root, &cat);
        let lock = read(root, SHARED_LOCK);
        rebuild(root, &cat, &mut Sources::default()).unwrap();
        assert_eq!(read(root, SHARED_LOCK), lock);
        assert!(read(root, rust).contains("My own line."));
    }
}

#[test]
fn rebuild_lock_owns_a_file_that_replaced_a_folder_on_one_branch() {
    let (one, two) = (with_files(&["refs/a.md"]), with_files(&["refs"]));
    let refs = ".agents/skills/architecture-rules/refs";
    let tmp = repo();
    let root = tmp.path();
    install(root, &one, "rust-backend");
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    update(root, &two).unwrap();
    commit(root, "update");
    git(root, &["checkout", "-q", "main"]);
    install_at(root, &one, "react", "apps/web");
    commit(root, "app");
    assert!(!try_git(root, &["merge", "other"]).0);
    rebuild(root, &one, &mut Sources::default()).unwrap();
    assert_eq!(read(root, refs), "Text\n");
    assert_clean(root, &one);
    update(root, &one).unwrap();
    assert_eq!(read(root, &format!("{refs}/a.md")), "Text\n");
    remove_project_profile(root, &one, "rust-backend", ".", true, &mut Sources::default()).unwrap();
    // The component shares the copy at the root.
    remove_project_profile(root, &one, "react", "apps/web", true, &mut Sources::default()).unwrap();
    assert!(!root.join(".agents/skills/architecture-rules").exists());
}

#[test]
fn a_rolled_back_change_keeps_its_advice() {
    let tmp = repo();
    write(tmp.path(), ".claude", "Mine\n");
    let err = install_with(tmp.path(), &offline_catalog(), "rust-backend", true).err().unwrap();
    assert!(err.to_string().contains(".claude"), "{err}");
    assert!(help_of(err).contains("Move it"));
    assert_eq!(read(tmp.path(), ".claude"), "Mine\n");
}

#[test]
fn text_that_shows_conflict_markers_is_not_a_conflict() {
    let cat = offline_catalog();
    let tmp = repo();
    let root = tmp.path();
    let example = "<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n";
    write(root, "AGENTS.md", example);
    install(root, &cat, "rust-backend");
    write(root, RULES, &format!("{}{example}", read(root, RULES)));
    apply_with(root, &cat, Some(&[]), None).unwrap();
    commit(root, "kept");
    let lock = read(root, SHARED_LOCK);
    write(root, SHARED_LOCK, "{}");
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert_eq!(read(root, SHARED_LOCK), lock);
}

// --- Command line ---

fn cli(home: &Path, root: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    cargo_bin_cmd!("agent-env")
        .env("HOME", home)
        .env("XDG_CACHE_HOME", home.join("cache"))
        .current_dir(root)
        .args(args)
        .assert()
}

#[test]
fn cli_diff_keep_and_overwrite() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    cli(home.path(), root, &["profile", "install", "rust-backend", "--no-hooks"]).success();
    cli(home.path(), root, &["diff"])
        .success()
        .stdout(predicate::str::contains("No file differs"));
    edit(root, RULES);

    cli(home.path(), root, &["diff"]).success().stdout(
        predicate::str::contains(format!("[edited] {RULES}"))
            .and(predicate::str::contains(format!("--- agent-env/{RULES}")))
            .and(predicate::str::contains(format!("+++ yours/{RULES}")))
            .and(predicate::str::contains("\n+My own line.\n")),
    );
    let json = cli(home.path(), root, &["diff", "--json", RULES]).success();
    let rows: Value = serde_json::from_slice(&json.get_output().stdout).unwrap();
    assert_eq!(rows["files"][0]["path"], RULES);
    assert_eq!(rows["files"][0]["status"], "edited");

    cli(home.path(), root, &["apply", "--no-hooks"])
        .code(2)
        .stderr(predicate::str::contains("--keep").and(predicate::str::contains("--overwrite")));
    cli(home.path(), root, &["apply", "--no-hooks", "--keep", "--overwrite"]).code(2);
    cli(home.path(), root, &["apply", "--check", "--keep"]).code(2);
    cli(home.path(), root, &["apply", "--no-hooks", "--keep", RULES]).success();
    cli(home.path(), root, &["apply", "--check"]).success();
    cli(home.path(), root, &["info"])
        .success()
        .stdout(predicate::str::contains(format!("kept {RULES}")));
    cli(home.path(), root, &["apply", "--no-hooks", "--overwrite", RULES])
        .success()
        .stdout(predicate::str::contains("saved in .agents/.state/replaced/"));
    assert!(!read(root, RULES).contains("My own line."));
}

#[test]
fn cli_suggests_the_closest_name() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    for (args, expected) in [
        (vec!["profile", "install", "rust-bakcend"], "Did you mean `rust-backend`?"),
        (vec!["profile", "show", "raect"], "Did you mean `react`?"),
        (vec!["skill", "show", "architecture-rule"], "Did you mean `architecture-rules`?"),
    ] {
        cli(home.path(), tmp.path(), &args)
            .code(2)
            .stderr(predicate::str::contains(expected));
    }
    cli(home.path(), tmp.path(), &["profile", "install", "something-else"])
        .code(2)
        .stderr(predicate::str::contains("Did you mean").not());
}

#[test]
fn root_personas_do_not_mention_a_dot() {
    let tmp = repo();
    install(tmp.path(), &offline_catalog(), "rust-backend");
    let agents = read(tmp.path(), "AGENTS.md");
    assert!(!agents.contains("Component: ."), "{agents}");
    for entry in fs::read_dir(tmp.path().join(".claude/agents")).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("Component: .") && !text.contains("for .\n"), "{text}");
        assert!(text.contains("specialist for the whole repository."), "{text}");
    }
}

#[test]
fn a_broken_block_in_the_home_directory_is_named_as_such() {
    let home = TempDir::new().unwrap();
    let args = ["machine", "apply", "--no-tools", "--no-refresh"];
    cli(home.path(), home.path(), &args).success();
    let text = read(home.path(), ".claude/CLAUDE.md");
    write(home.path(), ".claude/CLAUDE.md", &format!("{text}{text}"));
    cli(home.path(), home.path(), &args)
        .failure()
        .stderr(predicate::str::contains("instruction block: ~/.claude/CLAUDE.md"));
}

/// A machine whose own catalog has a profile per letter, each with one skill of that name.
fn machine_catalog(home: &Path, versions: &[(&str, &str)]) {
    let profiles: Vec<_> = versions.iter().map(|(name, _)| (*name, vec![*name])).collect();
    machine_catalog_with(home, versions, &profiles);
}

fn machine_catalog_with(home: &Path, versions: &[(&str, &str)], profiles: &[(&str, Vec<&str>)]) {
    let skill = |(name, body): &(&str, &str)| {
        let text = format!("---\nname: s{name}\ndescription: Test\n---\n{body}\n");
        (format!("s{name}"), serde_json::json!({ "policy": "auto", "files": { "SKILL.md": text } }))
    };
    let profile = |(name, skills): &(&str, Vec<&str>)| {
        let skills: Vec<String> = skills.iter().map(|s| format!("s{s}")).collect();
        (format!("p{name}"), serde_json::json!({ "description": "Test", "skills": skills }))
    };
    let catalog = serde_json::json!({
        "schema": 1,
        "skills": versions.iter().map(skill).collect::<serde_json::Map<_, _>>(),
        "profiles": profiles.iter().map(profile).collect::<serde_json::Map<_, _>>(),
    });
    write(home, ".agent-env/catalog.json", &catalog.to_string());
}

/// Run each list of commands on its own branch and merge, which must leave a conflict.
fn merge_after(home: &Path, root: &Path, theirs: &[&[&str]], ours: &[&[&str]]) {
    let run = |commands: &[&[&str]]| {
        for args in commands {
            cli(home, root, &[args, &["--no-hooks"][..]].concat()).success();
        }
    };
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    run(theirs);
    commit(root, "theirs");
    git(root, &["checkout", "-q", "main"]);
    run(ours);
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);
}

#[test]
fn cli_previews_a_rebuild_without_changing_anything() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    machine_catalog(home.path(), &[("a", "A"), ("b", "B"), ("c", "C")]);
    cli(home.path(), root, &["profile", "install", "pa", "--no-hooks"]).success();
    merge_after(
        home.path(),
        root,
        &[&["profile", "install", "pb"]],
        &[&["profile", "install", "pc"]],
    );
    let before = git(root, &["status", "--porcelain"]);
    let lock = read(root, SHARED_LOCK);
    cli(home.path(), root, &["apply", "--rebuild-lock", "--dry-run"])
        .success()
        .stderr(predicate::str::contains("Unresolved").not());
    assert_eq!(git(root, &["status", "--porcelain"]), before);
    assert_eq!(read(root, SHARED_LOCK), lock);
    cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"]).success();
    cli(home.path(), root, &["apply", "--check"]).success();
}

#[test]
fn rebuild_lock_keeps_an_update_when_the_other_branch_changed_how_the_skill_loads() {
    for update_is_ours in [false, true] {
        let home = TempDir::new().unwrap();
        let tmp = repo();
        let root = tmp.path();
        machine_catalog(home.path(), &[("a", "First.")]);
        cli(home.path(), root, &["skill", "install", "sa", "--no-hooks"]).success();
        commit(root, "base");
        let update = || {
            machine_catalog(home.path(), &[("a", "Second.")]);
            cli(home.path(), root, &["skill", "update", "--no-hooks"]).success();
        };
        let reload = || {
            machine_catalog(home.path(), &[("a", "First.")]);
            cli(home.path(), root, &["skill", "remove", "sa", "--no-hooks"]).success();
            cli(home.path(), root, &["skill", "install", "sa", "--manual", "--no-hooks"]).success();
        };
        git(root, &["checkout", "-q", "-b", "other"]);
        if update_is_ours { reload() } else { update() }
        commit(root, "theirs");
        git(root, &["checkout", "-q", "main"]);
        if update_is_ours { update() } else { reload() }
        commit(root, "ours");
        assert!(!try_git(root, &["merge", "other"]).0);

        cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"])
            .success()
            .stdout(predicate::str::contains("differently").not());
        let text = read(root, ".agents/skills/sa/SKILL.md");
        assert!(text.contains("Second.") && text.contains("disable-model-invocation"), "{text}");
        cli(home.path(), root, &["apply", "--check"]).success();
    }
}

#[test]
fn rebuild_lock_drops_a_skill_when_each_branch_removed_one_of_its_two_sources() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    machine_catalog(home.path(), &[("a", "A"), ("c", "C")]);
    for args in [["skill", "install", "sa"], ["profile", "install", "pa"], ["profile", "install", "pc"]] {
        cli(home.path(), root, &[&args[..], &["--no-hooks"]].concat()).success();
    }
    merge_after(home.path(), root, &[&["skill", "remove", "sa"]], &[&["profile", "remove", "pa"]]);
    cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"]).success();
    assert!(!root.join(".agents/skills/sa").exists());
    assert!(root.join(".agents/skills/sc").exists());
    cli(home.path(), root, &["apply", "--check"]).success();
}

#[test]
fn rebuild_lock_drops_a_skill_when_each_branch_removed_one_of_its_two_profiles() {
    let cat = offline_catalog();
    let tmp = repo();
    let root = tmp.path();
    for profile in ["python", "go", "ui"] {
        install(root, &cat, profile);
    }
    commit(root, "base");
    let remove = |profile: &str| {
        remove_project_profile(root, &cat, profile, ".", true, &mut Sources::default()).unwrap();
    };
    git(root, &["checkout", "-q", "-b", "other"]);
    remove("python");
    commit(root, "theirs");
    git(root, &["checkout", "-q", "main"]);
    remove("go");
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);
    rebuild(root, &cat, &mut Sources::default()).unwrap();
    assert!(!root.join(".agents/skills/backend-engineering").exists());
    assert!(root.join(".agents/skills/architecture-rules").exists());
    assert!(!read(root, SHARED_LOCK).contains("database-engineer"));
    assert_clean(root, &cat);
}

#[test]
fn skill_update_settles_edited_files_when_nothing_is_newer() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    machine_catalog(home.path(), &[("a", "A")]);
    cli(home.path(), root, &["skill", "install", "sa", "--no-hooks"]).success();
    let file = ".agents/skills/sa/SKILL.md";
    edit(root, file);
    cli(home.path(), root, &["skill", "update", "--no-hooks", "--overwrite", "nonsense"])
        .code(2)
        .stderr(predicate::str::contains("No conflicting file at: nonsense"));
    cli(home.path(), root, &["skill", "update", "--no-hooks", "--overwrite"]).success();
    assert!(!read(root, file).contains("My own line."));
}

#[test]
fn rebuild_lock_keeps_a_skill_that_only_one_branch_stopped_needing() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    let skills = [("a", "A"), ("c", "C"), ("d", "D")];
    machine_catalog_with(home.path(), &skills, &[("a", vec!["a", "c"]), ("q", vec!["a", "d"])]);
    cli(home.path(), root, &["profile", "install", "pa", "--no-hooks"]).success();
    commit(root, "base");
    git(root, &["checkout", "-q", "-b", "other"]);
    cli(home.path(), root, &["profile", "install", "pq", "--no-hooks"]).success();
    commit(root, "theirs");
    git(root, &["checkout", "-q", "main"]);
    machine_catalog_with(home.path(), &skills, &[("a", vec!["c"]), ("q", vec!["a", "d"])]);
    cli(home.path(), root, &["update", "--no-hooks"]).success();
    assert!(!root.join(".agents/skills/sa").exists());
    commit(root, "ours");
    assert!(!try_git(root, &["merge", "other"]).0);
    cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"]).success();
    for skill in ["sa", "sc", "sd"] {
        assert!(root.join(".agents/skills").join(skill).join("SKILL.md").exists(), "{skill}");
    }
    cli(home.path(), root, &["apply", "--check"]).success();
}

#[test]
fn rebuild_lock_keeps_pinned_skills_that_a_newer_catalog_no_longer_lists() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    let skills = [("a", "A"), ("c", "C"), ("d", "D"), ("e", "E"), ("f", "F")];
    machine_catalog_with(home.path(), &skills, &[("a", vec!["a", "c"]), ("q", vec!["a", "d"])]);
    for profile in ["pa", "pq"] {
        cli(home.path(), root, &["profile", "install", profile, "--no-hooks"]).success();
    }
    merge_after(home.path(), root, &[&["profile", "remove", "pa"]], &[&["skill", "install", "se"]]);
    machine_catalog_with(home.path(), &skills, &[("a", vec!["a", "c"]), ("q", vec!["d", "f"])]);
    cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"]).success();
    for (skill, there) in [("sa", true), ("sc", false), ("sd", true), ("se", true), ("sf", false)] {
        assert_eq!(root.join(".agents/skills").join(skill).join("SKILL.md").exists(), there, "{skill}");
    }
    cli(home.path(), root, &["apply", "--check"]).success();
}

#[test]
fn notes_in_a_local_only_skill_are_left_alone() {
    let home = TempDir::new().unwrap();
    let tmp = repo();
    let root = tmp.path();
    machine_catalog(home.path(), &[("a", "A")]);
    cli(home.path(), root, &["skill", "install", "sa", "--local", "--no-hooks"]).success();
    let base = fs::canonicalize(root.join(".agents/skills/agent-env-local-sa")).unwrap();
    write(&base, "notes.md", "Private\n");
    cli(home.path(), root, &["apply", "--check"]).success();
    cli(home.path(), root, &["apply", "--no-hooks", "--overwrite"]).success();
    assert_eq!(read(&base, "notes.md"), "Private\n");
}

#[test]
fn rebuild_lock_loads_a_skill_as_its_profile_says_once_its_declaration_is_gone() {
    let add: &[&str] = &["profile", "install", "pa"];
    let remove: &[&str] = &["skill", "remove", "sa"];
    // In the second case, each branch also drops another profile.
    for (theirs, ours) in [
        (vec![add], vec![remove]),
        (vec![remove], vec![add]),
        (vec![add, &["profile", "remove", "pc"]], vec![remove, &["profile", "remove", "pd"]]),
    ] {
        let home = TempDir::new().unwrap();
        let tmp = repo();
        let root = tmp.path();
        let skills = [("a", "A"), ("c", "C"), ("d", "D"), ("e", "E")];
        machine_catalog_with(
            home.path(),
            &skills,
            &[("a", vec!["a"]), ("c", vec!["c"]), ("d", vec!["a", "d"]), ("e", vec!["e"])],
        );
        cli(home.path(), root, &["skill", "install", "sa", "--manual", "--no-hooks"]).success();
        for profile in ["pc", "pd", "pe"] {
            if profile != "pd" || theirs.len() > 1 {
                cli(home.path(), root, &["profile", "install", profile, "--no-hooks"]).success();
            }
        }
        merge_after(home.path(), root, &theirs, &ours);
        cli(home.path(), root, &["apply", "--rebuild-lock", "--no-hooks"]).success();
        let text = read(root, ".agents/skills/sa/SKILL.md");
        assert!(!text.contains("disable-model-invocation"), "{text}");
        cli(home.path(), root, &["apply", "--check"]).success();
    }
}

#[test]
fn rebuild_lock_loads_a_declared_git_skill_as_declared_in_both_directions() {
    let up = Upstream::new();
    let mut cat = offline_catalog();
    let source = serde_json::json!({ "repo": "example/skills", "revision": up.head(), "path": "skills/ext" });
    cat.skills.insert(
        "ext".to_string(),
        serde_json::from_value(serde_json::json!({ "name": "ext", "policy": "auto", "git": source })).unwrap(),
    );
    cat.profiles.get_mut("tech-spec").unwrap().skills.push("ext".to_string());
    for declared_here in [false, true] {
        let tmp = repo();
        let root = tmp.path();
        install(root, &cat, "rust");
        commit(root, "base");
        let change = |declare: bool| {
            if !declare {
                let sources = &mut up.sources();
                install_project_profile(root, &cat, "tech-spec", ".", true, None, sources).unwrap();
                return;
            }
            let args = InstallExternalSkillArgs {
                repo: "example/skills",
                skill: "ext",
                source_path: "skills/ext",
                revision: Some(&up.head()),
                path: ".",
                manual: true,
                local: false,
                no_hooks: true,
            };
            install_external_skill(root, &cat, args, &mut up.sources()).unwrap();
        };
        git(root, &["checkout", "-q", "-b", "other"]);
        change(!declared_here);
        commit(root, "theirs");
        git(root, &["checkout", "-q", "main"]);
        change(declared_here);
        commit(root, "ours");
        assert!(!try_git(root, &["merge", "other"]).0);
        rebuild(root, &cat, &mut up.sources()).unwrap();
        let text = read(root, ".agents/skills/ext/SKILL.md");
        assert!(text.contains("disable-model-invocation: true"), "{text}");
        assert_clean(root, &cat);
    }

    // A declaration by hand that no profile version fits is explained with a step that works.
    let tmp = repo();
    let root = tmp.path();
    install(root, &cat, "rust");
    commit(root, "base");
    let mut manifest: Value = serde_json::from_str(&read(root, SHARED_PATH)).unwrap();
    manifest["components"]["."] = serde_json::json!(["tech-spec"]);
    manifest["skills"] = serde_json::json!([
        { "name": "ext", "policy": "manual", "path": ".", "git": source }
    ]);
    write(root, SHARED_PATH, &manifest.to_string());
    let err = rebuild(root, &cat, &mut up.sources()).err().unwrap();
    let ShellError::Runtime { message, help: Some(help) } = err else { panic!("{err}") };
    assert!(message.contains("External skill conflicts with profile: ext"), "{message}");
    assert!(help.contains(SHARED_PATH) && !help.contains("skill remove"), "{help}");
}
