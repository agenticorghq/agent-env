//! Project MCP servers, and the Cursor and Copilot adapters.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

use agent_env::engine::global::global_apply;
use agent_env::engine::mcp::McpServer;
use agent_env::engine::model::{Catalog, built_in_catalog, parse_harness_list, stable_key};
use agent_env::engine::project::{
    SHARED_LOCK, check_project, install_project_profile, set_project_harnesses,
};
use agent_env::engine::render::validate_lock_value;
use agent_env::engine::sources::Sources;

struct Repo {
    dir: TempDir,
    home: TempDir,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success());
        Self {
            dir,
            home: TempDir::new().unwrap(),
        }
    }

    fn run(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        cargo_bin_cmd!("agent-env")
            .current_dir(self.dir.path())
            .env("HOME", self.home.path())
            .args(args)
            .assert()
    }

    /// Runs a mutating command without the optional Gortex hook.
    fn mcp(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        let mut all = vec!["mcp", args[0], "--no-hooks"];
        all.extend(&args[1..]);
        self.run(&all)
    }

    fn select(&self, harnesses: &str) {
        self.run(&["apply", "--no-hooks", "--harnesses", harnesses]).success();
    }

    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.dir.path().join(path)).unwrap()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.text(path)).unwrap()
    }

    fn write(&self, path: &str, text: &str) {
        let full = self.dir.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }

    fn exists(&self, path: &str) -> bool {
        self.dir.path().join(path).exists()
    }
}

const REMOTE: [&str; 9] = [
    "add",
    "issues",
    "--url",
    "https://mcp.example.com/mcp",
    "--bearer-env",
    "ISSUES_TOKEN",
    "--header-env=X-Org=ORG_ID",
    "--header",
    "X-Region=us",
];
const LOCAL: [&str; 12] = [
    "add",
    "db",
    "--env-var",
    "DATABASE_URL",
    "--env",
    "LOG=info",
    "--",
    "npx",
    "-y",
    "@example/db-mcp",
    "--api-key-file",
    "keys.txt",
];

#[test]
fn writes_each_agents_own_format_and_removes_it_again() {
    let repo = Repo::new();
    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).success();
    repo.select("all");
    repo.mcp(&LOCAL).success();
    repo.mcp(&REMOTE)
        .success()
        .stderr(predicate::str::contains("Not written for antigravity"));

    assert_eq!(
        repo.json(".mcp.json"),
        json!({"mcpServers": {
            "docs": {"type": "http", "url": "https://docs.example.com/mcp"},
            "db": {
                "type": "stdio",
                "command": "npx",
                "args": ["-y", "@example/db-mcp", "--api-key-file", "keys.txt"],
                "env": {"DATABASE_URL": "${DATABASE_URL}", "LOG": "info"}
            },
            "issues": {
                "type": "http",
                "url": "https://mcp.example.com/mcp",
                "headers": {
                    "Authorization": "Bearer ${ISSUES_TOKEN}",
                    "X-Org": "${ORG_ID}",
                    "X-Region": "us"
                }
            }
        }})
    );
    let cursor = repo.json(".cursor/mcp.json");
    assert_eq!(
        cursor["mcpServers"]["db"]["env"]["DATABASE_URL"],
        "${env:DATABASE_URL}"
    );
    assert_eq!(cursor["mcpServers"]["db"]["type"], "stdio");
    assert_eq!(
        cursor["mcpServers"]["issues"]["headers"]["Authorization"],
        "Bearer ${env:ISSUES_TOKEN}"
    );
    // Antigravity cannot read variables, so only the server without any is written.
    assert_eq!(
        repo.json(".agents/mcp_config.json"),
        json!({"mcpServers": {"docs": {"serverUrl": "https://docs.example.com/mcp"}}})
    );
    assert_eq!(
        repo.text(".codex/config.toml"),
        r#"[mcp_servers.docs]
url = "https://docs.example.com/mcp"

[mcp_servers.db]
command = "npx"
args = ["-y", "@example/db-mcp", "--api-key-file", "keys.txt"]
env_vars = ["DATABASE_URL"]
env = { LOG = "info" }

[mcp_servers.issues]
url = "https://mcp.example.com/mcp"
bearer_token_env_var = "ISSUES_TOKEN"
http_headers = { X-Region = "us" }
env_http_headers = { X-Org = "ORG_ID" }
"#
    );
    // Servers alone do not add project instructions.
    assert!(!repo.exists("AGENTS.md"));
    repo.run(&["apply", "--check"]).success();
    repo.run(&["mcp", "list", "--json"])
        .success()
        .stdout(predicate::str::contains("ISSUES_TOKEN"));

    for name in ["docs", "db", "issues"] {
        repo.mcp(&["remove", name]).success();
    }
    for path in [
        ".mcp.json",
        ".cursor/mcp.json",
        ".codex/config.toml",
        ".agents/mcp_config.json",
    ] {
        assert!(!repo.exists(path), "{path} must be gone");
    }
    repo.run(&["apply", "--check"]).success();
}

#[test]
fn keeps_hand_written_config_and_restores_it_exactly() {
    let repo = Repo::new();
    let codex = "# my settings\nmodel = \"x\"\n\n[mcp_servers.mine] # keep\ncommand = \"mine\"\n";
    let claude = "{\n  \"mcpServers\": {\n    \"mine\": {\n      \"command\": \"mine\"\n    }\n  },\n  \"other\": 1.50\n}\n";
    repo.write(".codex/config.toml", codex);
    repo.write(".mcp.json", claude);

    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).success();
    assert!(repo.text(".codex/config.toml").starts_with(codex));
    assert_eq!(repo.json(".mcp.json")["mcpServers"]["mine"]["command"], "mine");

    // Your own entries can change without counting as drift.
    repo.write(
        ".codex/config.toml",
        &repo.text(".codex/config.toml").replace("\"x\"", "\"y\""),
    );
    repo.run(&["apply", "--check"]).success();

    repo.mcp(&["remove", "docs"]).success();
    assert_eq!(repo.text(".codex/config.toml"), codex.replace("\"x\"", "\"y\""));
    assert_eq!(repo.json(".mcp.json"), serde_json::from_str::<Value>(claude).unwrap());
}

#[test]
fn refuses_to_replace_entries_it_does_not_own() {
    let repo = Repo::new();
    let mine = r#"{"mcpServers":{"docs":{"command":"mine"}}}"#;
    // Claude Code treats a remote server without a type as broken, so it is not equivalent.
    repo.write(".mcp.json", r#"{"mcpServers":{"docs":{"url":"https://docs.example.com/mcp"}}}"#);
    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).failure();
    repo.write(".mcp.json", mine);
    let add = ["add", "docs", "--url", "https://docs.example.com/mcp"];
    repo.mcp(&add)
        .failure()
        .stderr(predicate::str::contains("already has a different MCP server named docs"));
    assert_eq!(repo.text(".mcp.json"), mine);
    assert!(!repo.exists(".agents/env.json"));

    // An identical entry is accepted, stays yours, and survives removal.
    let same = r#"{"mcpServers":{"docs":{"url":"https://docs.example.com/mcp","type":"http"}}}"#;
    repo.write(".mcp.json", same);
    repo.mcp(&add).success();
    repo.mcp(&["remove", "docs"])
        .success()
        .stderr(predicate::str::contains("docs is still in .mcp.json"));
    assert_eq!(repo.text(".mcp.json"), same);

    // So are other spellings of the same server.
    for same in [
        r#"{"mcpServers":{"pw":{"type":"stdio","command":"npx","args":["x"],"env":{}}}}"#,
        r#"{"mcpServers":{"pw":{"command":"npx","args":["x"],"timeout":5}}}"#,
    ] {
        repo.write(".mcp.json", same);
        repo.mcp(&["add", "pw", "--", "npx", "x"]).success();
        repo.mcp(&["remove", "pw"]).success();
        assert_eq!(repo.text(".mcp.json"), same);
    }
}

#[test]
fn keeps_settings_that_agents_save_inside_a_managed_entry() {
    let repo = Repo::new();
    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).success();
    // Codex stores "always allow" in the project config that defines the server.
    let approval = "\n[mcp_servers.docs.tools.search]\napproval_mode = \"approve\"\n";
    let approved = repo.text(".codex/config.toml") + approval;
    repo.write(".codex/config.toml", &approved);
    repo.run(&["apply", "--check"]).success();
    repo.mcp(&["add", "docs", "--replace", "--url", "https://new.example.com/mcp"]).success();
    assert_eq!(
        repo.text(".codex/config.toml"),
        approved.replace("docs.example", "new.example")
    );
    repo.mcp(&["remove", "docs"]).success();
    assert!(!repo.exists(".codex/config.toml"));
}

#[test]
fn replacing_a_server_keeps_toml_comments() {
    let repo = Repo::new();
    repo.mcp(&["add", "x", "--env", "A=b", "--", "npx", "a"]).success();
    let styled = "# top\n[mcp_servers.x]\n# why\ncommand = \"npx\" # c2\nargs = [\n  \"a\", # c3\n]\n# note\nenv = { A = \"b\" } # c4\n";
    repo.write(".codex/config.toml", styled);
    repo.mcp(&["add", "x", "--replace", "--env", "A=c", "--", "npx", "a"]).success();
    assert_eq!(repo.text(".codex/config.toml"), styled.replace("\"b\"", "\"c\""));

    let head = "[mcp_servers.x]\ncommand = \"npx\"\nargs = [\"a\"]\n";
    repo.write(".codex/config.toml", &format!("{head}\n[mcp_servers.x.env]\nA = \"c\"\n"));
    repo.run(&["apply", "--check"]).success();
    repo.mcp(&["add", "x", "--replace", "--env", "A=d", "--", "npx", "a"]).success();
    assert_eq!(repo.text(".codex/config.toml"), format!("{head}env = {{ A = \"d\" }}\n"));
}

#[test]
fn a_deleted_or_edited_entry_can_be_resolved() {
    let repo = Repo::new();
    repo.mcp(&["add", "a", "--", "a"]).success();
    repo.mcp(&["add", "b", "--", "b"]).success();
    let both = repo.json(".mcp.json");
    let only_b = r#"{"mcpServers":{"b":{"type":"stdio","command":"b"}}}"#;

    repo.write(".mcp.json", only_b);
    repo.run(&["apply", "--no-hooks"]).success();
    assert_eq!(repo.json(".mcp.json"), both);
    repo.write(".mcp.json", only_b);
    repo.mcp(&["remove", "a"]).success();

    repo.write(".mcp.json", &only_b.replace(r#""b"}"#, r#""b2"}"#));
    repo.mcp(&["remove", "b"])
        .failure()
        .stderr(predicate::str::contains("(MCP server b)"))
        .stderr(predicate::str::contains("delete the b entry"));
    repo.mcp(&["add", "b", "--replace", "--", "b2"]).success();
    repo.run(&["apply", "--check"]).success();
    repo.mcp(&["remove", "b"]).success();
    assert!(!repo.exists(".mcp.json"));
}

#[test]
fn keeps_line_endings_and_refuses_other_encodings() {
    let repo = Repo::new();
    let crlf = "# mine\r\nmodel = \"x\"\r\n";
    repo.write(".codex/config.toml", crlf);
    repo.mcp(&["add", "a", "--", "a"]).success();
    let text = repo.text(".codex/config.toml");
    assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
    repo.mcp(&["remove", "a"]).success();
    assert_eq!(repo.text(".codex/config.toml"), crlf);

    let latin1 = b"# caf\xe9\n";
    fs::write(repo.dir.path().join(".codex/config.toml"), latin1).unwrap();
    repo.mcp(&["add", "a", "--", "a"])
        .failure()
        .stderr(predicate::str::contains("not UTF-8"));
    assert_eq!(fs::read(repo.dir.path().join(".codex/config.toml")).unwrap(), latin1);
}

#[test]
fn reports_edits_restores_missing_entries_and_replaces_on_request() {
    let repo = Repo::new();
    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).success();
    repo.mcp(&["add", "docs", "--url", "https://new.example.com/mcp"])
        .failure()
        .stderr(predicate::str::contains("--replace"));
    repo.mcp(&["add", "docs", "--replace", "--url", "https://new.example.com/mcp"]).success();
    assert!(repo.text(".codex/config.toml").contains("https://new.example.com/mcp"));

    fs::remove_file(repo.dir.path().join(".mcp.json")).unwrap();
    repo.run(&["apply", "--check"]).code(1);
    repo.run(&["apply", "--no-hooks"]).success();
    assert!(repo.exists(".mcp.json"));

    let edited = repo.text(".mcp.json").replace("new.example", "edited.example");
    repo.write(".mcp.json", &edited);
    repo.run(&["apply", "--check"])
        .code(1)
        .stdout(predicate::str::contains("[modified] .mcp.json"));
    repo.run(&["apply", "--no-hooks"])
        .failure()
        .stderr(predicate::str::contains("modified outside AgentEnv: .mcp.json"));
    assert_eq!(repo.text(".mcp.json"), edited);
}

#[test]
fn leaves_unreadable_config_alone() {
    for (path, text) in [
        (".mcp.json", "{ // comment\n}"),
        (".mcp.json", "[]"),
        (".mcp.json", r#"{"mcpServers": []}"#),
        (".codex/config.toml", "mcp_servers = 1"),
        (".codex/config.toml", "not toml"),
    ] {
        let repo = Repo::new();
        repo.write(path, text);
        repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"])
            .failure()
            .stderr(predicate::str::contains(format!("Cannot read {path}")));
        assert_eq!(repo.text(path), text);
    }
}

#[test]
fn never_commits_a_secret_or_an_untranslatable_value() {
    let base = McpServer {
        name: "x".into(),
        ..Default::default()
    };
    let local = |args: &[&str]| McpServer {
        command: Some("npx".into()),
        args: args.iter().map(|a| a.to_string()).collect(),
        ..base.clone()
    };
    let remote = |url: &str| McpServer {
        url: Some(url.into()),
        ..base.clone()
    };
    let map = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
    let ok = "https://example.com/mcp";

    for (server, expected) in [
        (base.clone(), "either a command or a URL"),
        (McpServer { url: Some(ok.into()), ..local(&[]) }, "either a command or a URL"),
        (McpServer { env: map("GITHUB_TOKEN", "v"), ..local(&[]) }, "--env-var GITHUB_TOKEN"),
        (local(&["--api-key", "v"]), "'--api-key' looks like a secret"),
        (local(&["--apiKey=v"]), "'--apiKey' looks like a secret"),
        (local(&["postgres://u:p@host/db"]), "URL with a password"),
        (local(&["run", "-e", "GITHUB_TOKEN=v"]), "GITHUB_TOKEN looks like a secret"),
        (local(&["--header", "Authorization:v"]), "Authorization looks like a secret"),
        (local(&["https://example.com/mcp?token=v"]), "'token' in a URL"),
        (local(&["-t", "ghp_v"]), "looks like a credential"),
        (local(&["Bearer v"]), "looks like a credential"),
        (local(&["--env=API_KEY=v"]), "API_KEY looks like a secret"),
        (local(&["--header=X-API-Key: v"]), "X-API-Key looks like a secret"),
        (McpServer { env: map("PGPASSWORD", "v"), ..local(&[]) }, "--env-var PGPASSWORD"),
        (McpServer { env: map("DB_PASS", "v"), ..local(&[]) }, "--env-var DB_PASS"),
        (McpServer { env: map("MYSQL_PWD", "v"), ..local(&[]) }, "--env-var MYSQL_PWD"),
        (McpServer { env: map("GH_PAT", "v"), ..local(&[]) }, "--env-var GH_PAT"),
        (McpServer { env: map("OPENAI", "sk-proj-v"), ..local(&[]) }, "looks like a credential"),
        (McpServer { headers: map("X-Auth", "v"), ..remote(ok) }, "--header-env"),
        (remote("https://example.com/ghp_v/mcp"), "looks like a credential"),
        (McpServer { name: "workspace".into(), ..local(&[]) }, "Claude Code reserves"),
        (local(&["${HOME}/x"]), "not every agent expands"),
        (local(&["a\nb"]), "one line"),
        (McpServer { headers: map("Authorization", "v"), ..remote(ok) }, "--bearer-env"),
        (McpServer { headers: map("X-Api-Key", "v"), ..remote(ok) }, "--header-env"),
        (
            McpServer {
                header_env: map("authorization", "A"),
                bearer_env: Some("B".into()),
                ..remote(ok)
            },
            "more than once",
        ),
        (McpServer { bearer_env: Some("a-b".into()), ..remote(ok) }, "not a valid environment"),
        (McpServer { env: map("A", "v"), ..remote(ok) }, "need a command"),
        (remote("https://u:p@example.com/"), "must not contain credentials"),
        (remote("ftp://example.com/"), "http:// or https://"),
        (remote("https://example.com/?api_key=v"), "'api_key' in a URL"),
    ] {
        let err = server.validate().expect_err(expected).to_string();
        assert!(err.contains(expected), "{server:?}: {err}");
    }
    for args in [
        &["--token-file", "x", "--verbose"][..],
        &["run", "-e", "GITHUB_TOKEN", "LOG=info", "sk-learn-mcp-server", "host:80"],
        &["https://example.com/a?mode=b", "--env=LOG=info", "PWD=/srv"],
    ] {
        local(args).validate().unwrap();
    }
    remote("https://example.com/@scope/mcp?team=a").validate().unwrap();
}

#[test]
fn lock_cannot_claim_a_whole_config_file() {
    let repo = Repo::new();
    repo.mcp(&["add", "docs", "--url", "https://docs.example.com/mcp"]).success();
    let lock = repo.json(SHARED_LOCK);
    validate_lock_value(&lock, false).unwrap();

    for (path, receipt) in [
        (".codex/config.toml", json!({"hash": "0".repeat(64), "owned": true, "kind": "file"})),
        (".codex/config.toml", json!({"hash": "0".repeat(64), "owned": true, "kind": "mcp"})),
        ("AGENTS.md", json!({"hash": "0".repeat(64), "owned": true, "kind": "mcp", "entries": {"a": {"hash": "0".repeat(64), "owned": true}}})),
    ] {
        let mut forged = lock.clone();
        forged["files"][path] = receipt;
        forged.as_object_mut().unwrap().remove("integrity");
        forged["integrity"] = json!(stable_key(&forged).unwrap());
        let err = validate_lock_value(&forged, false).unwrap_err().to_string();
        assert!(err.contains("Invalid MCP server receipt"), "{err}");
    }
}

fn inline_catalog() -> Catalog {
    let mut catalog = built_in_catalog();
    for (name, spec) in catalog.skills.iter_mut() {
        if spec.git.take().is_some() {
            spec.files = Some(BTreeMap::from([(
                "SKILL.md".to_string(),
                format!("---\nname: {name}\ndescription: Test {name}\n---\nBody.\n"),
            )]));
        }
    }
    catalog
}

fn list(raw: &str) -> Vec<String> {
    parse_harness_list(raw).unwrap()
}

#[test]
fn cursor_and_copilot_are_opt_in_and_clean_up_after_themselves() {
    let repo = Repo::new();
    let root: &Path = repo.dir.path();
    let mut catalog = inline_catalog();
    let settings = json!({
        "model": {"cursor": "gpt-x[effort=high]", "copilot": "gpt-y"},
        "tools": {"copilot": ["read", "docs/*"]}
    });
    catalog.specialists.get_mut("rust-developer").unwrap().settings =
        serde_json::from_value(settings).unwrap();
    let mut sources = Sources::default();
    let persona = |dir: &str, ext: &str| format!("{dir}/rust-developer{ext}");
    let cursor = persona(".cursor/agents", ".md");
    let copilot = persona(".github/agents", ".agent.md");

    install_project_profile(root, &catalog, "rust-backend", ".", true, None, &mut sources).unwrap();
    assert!(repo.exists(&persona(".claude/agents", ".md")));
    assert!(!repo.exists(".cursor") && !repo.exists(".github"));
    assert_eq!(repo.json(".agents/env.json").get("harnesses"), None);

    repo.write(".github/agents/mine.agent.md", "mine");
    set_project_harnesses(root, &catalog, &list("all"), false, false, true, &mut sources).unwrap();
    assert!(repo.text(&cursor).contains("\nmodel: \"gpt-x[effort=high]\"\n---\n"));
    assert!(repo.text(&copilot).contains("\nmodel: \"gpt-y\"\ntools: [\"read\",\"docs/*\"]\n---\n"));
    for path in [&cursor, &copilot] {
        let text = repo.text(path);
        assert!(text.starts_with("---\nname: rust-developer\ndescription: \""), "{text}");
    }
    assert!(check_project(root, &catalog, false).unwrap().clean);

    set_project_harnesses(root, &catalog, &list("copilot"), false, false, true, &mut sources)
        .unwrap();
    assert!(repo.exists(&copilot) && repo.exists("AGENTS.md"));
    assert!(!repo.exists(&cursor) && !repo.exists("CLAUDE.md"));

    // The three original agents are stored as the default, so existing locks keep their meaning.
    set_project_harnesses(
        root,
        &catalog,
        &list("claude,codex,antigravity"),
        false,
        false,
        true,
        &mut sources,
    )
    .unwrap();
    assert!(!repo.exists(&copilot));
    assert_eq!(repo.text(".github/agents/mine.agent.md"), "mine");
    assert_eq!(repo.json(".agents/env.json").get("harnesses"), None);
}

#[test]
fn machine_setup_adds_copilot_instructions_next_to_yours() {
    let home = TempDir::new().unwrap();
    let mut catalog = inline_catalog();
    let mut sources = Sources::default();
    let path = home.path().join(".copilot/copilot-instructions.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "My rules\n").unwrap();

    catalog.global.harnesses = Some(list("cursor,copilot"));
    global_apply(home.path(), &catalog, true, false, false, &mut sources).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("My rules\n") && text.contains("engineering-protocol"));
    assert!(home.path().join(".agents/skills/engineering-protocol/SKILL.md").exists());
    assert!(!home.path().join(".claude").exists());

    catalog.global.harnesses = Some(list("cursor"));
    global_apply(home.path(), &catalog, true, false, false, &mut sources).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "My rules\n");
}

#[test]
fn machine_protocol_moves_to_the_library_only_next_to_claude() {
    let home = TempDir::new().unwrap();
    let mut catalog = inline_catalog();
    let mut sources = Sources::default();
    let visible = home.path().join(".agents/skills/engineering-protocol/SKILL.md");
    let library = ".agent-env/library/skills/engineering-protocol/SKILL.md";
    for (agents, in_library) in [("cursor", false), ("claude,copilot", true), ("cursor,copilot", false)] {
        catalog.global.harnesses = Some(list(agents));
        global_apply(home.path(), &catalog, true, false, false, &mut sources).unwrap();
        assert_eq!(home.path().join(library).exists(), in_library, "{agents}");
        assert_eq!(visible.exists(), !in_library, "{agents}");
        if agents.contains("copilot") {
            let file = home.path().join(".copilot/copilot-instructions.md");
            assert_eq!(fs::read_to_string(file).unwrap().contains(library), in_library, "{agents}");
        }
    }
}
