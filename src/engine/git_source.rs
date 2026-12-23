//! Git source identifiers, web-URL parsing, and network access with user credentials.
//!
//! A source is stored either as GitHub `owner/repo` shorthand or as a full `https://`, `ssh://`,
//! or `user@host:path` Git URL. Credentials are never accepted in, or written to, a source.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, OnceLock};

use regex::Regex;

use crate::engine::model::validate_revision;
use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, run_command};
use crate::shell::fs_tx::validate_relative;

pub type GitUrlResolver = Arc<dyn Fn(&str) -> String + Send + Sync>;

static SHORTHAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*$").unwrap()
});
static HTTPS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://[A-Za-z0-9][A-Za-z0-9.-]*(?::[0-9]{1,5})?((?:/[A-Za-z0-9_~%+.-]+)+)$").unwrap()
});
static SSH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^ssh://(?:[A-Za-z0-9_][A-Za-z0-9_.-]*@)?[A-Za-z0-9][A-Za-z0-9.-]*(?::[0-9]{1,5})?((?:/[A-Za-z0-9_~%+.-]+)+)$").unwrap()
});
static SCP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9.-]*:(/?[A-Za-z0-9_~%+.][A-Za-z0-9_~%+.-]*(?:/[A-Za-z0-9_~%+.-]+)*)$").unwrap()
});
static ENCODED_CONTROL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)%(?:[01][0-9a-f]|7f|2e|2f|5c)").unwrap());
static REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_./+@#=-]{0,254}$").unwrap());

const SOURCE_HELP: &str = "Use owner/repo for GitHub, or a full Git URL such as https://gitlab.com/group/repo.git or git@host:group/repo.git";

pub fn is_github_shorthand(repo: &str) -> bool {
    SHORTHAND_RE.is_match(repo)
}

/// Validate a stored source identifier (manifest, lock, or catalog overlay).
pub fn validate_source(v: &str) -> Result<String, ShellError> {
    if is_github_shorthand(v) {
        return Ok(v.to_string());
    }
    let path = HTTPS_RE
        .captures(v)
        .or_else(|| SSH_RE.captures(v))
        .or_else(|| SCP_RE.captures(v))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str());
    match path {
        Some(p)
            if !p.split('/').any(|s| s == "." || s == "..") && !ENCODED_CONTROL_RE.is_match(p) =>
        {
            Ok(v.to_string())
        }
        _ => Err(ShellError::runtime_with_help(
            "Unsupported Git source",
            SOURCE_HELP,
        )),
    }
}

/// A branch or tag name to follow, or a full commit SHA, which means "stay on this commit".
pub fn validate_ref(v: &str) -> Result<String, ShellError> {
    let ok = REF_RE.is_match(v)
        && !v.contains("..")
        && !v.contains("//")
        && !v.contains("/.")
        && !v.ends_with('/')
        && !v.ends_with('.')
        && !v.ends_with(".lock");
    if !ok {
        return Err(ShellError::runtime(format!("Invalid Git branch or tag: {v}")));
    }
    Ok(v.to_string())
}

pub fn is_revision(v: &str) -> bool {
    validate_revision(v).is_ok()
}

/// What the user typed: a repository, optionally with the `<ref>/<path>` tail of a web URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRequest {
    pub repo: String,
    pub tree: Option<String>,
}

fn percent_decode(raw: &str) -> Result<String, ShellError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| ShellError::usage("Invalid percent-encoding in source URL"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ShellError::usage("Source URL is not valid UTF-8"))
}

/// Parse user input. Accepts everything `validate_source` does, plus GitHub, GitLab and Bitbucket
/// page URLs that point at a directory or a `SKILL.md` file.
pub fn parse_source_request(raw: &str) -> Result<SourceRequest, ShellError> {
    let Some(rest) = raw.strip_prefix("https://") else {
        return Ok(SourceRequest {
            repo: validate_source(raw)?,
            tree: None,
        });
    };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = match authority.rsplit_once('@') {
        // Never echo or store the credentials.
        Some((user, _)) if user.contains(':') => {
            return Err(ShellError::runtime_with_help(
                "Remove the credentials from the source URL",
                "agent-env uses your Git credential helper or SSH agent, and never stores secrets in .agents/env.json",
            ));
        }
        Some((_, host)) => host,
        None => authority,
    }
    .to_ascii_lowercase();
    let host = match host.strip_prefix("www.") {
        Some(bare @ ("github.com" | "gitlab.com" | "bitbucket.org")) => bare.to_string(),
        _ => host,
    };
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    // GitLab uses `/-/tree/`; GitHub (and GitHub Enterprise) `/owner/repo/tree/`; Bitbucket `/src/`.
    let marker = segs
        .windows(2)
        .position(|w| w[0] == "-" && matches!(w[1], "tree" | "blob"))
        .map(|i| (i, i + 2))
        .or_else(|| {
            let third = segs.get(2).copied();
            let is_page = matches!(third, Some("tree" | "blob"))
                || (host == "bitbucket.org" && third == Some("src"));
            is_page.then_some((2, 3))
        });
    let (repo_segs, tree) = match marker {
        Some((end, start)) if start < segs.len() => {
            (&segs[..end], Some(percent_decode(&segs[start..].join("/"))?))
        }
        Some((end, _)) => (&segs[..end], None),
        None => (&segs[..], None),
    };

    let repo = if host == "github.com" {
        if repo_segs.len() != 2 {
            return Err(ShellError::runtime_with_help(
                "Unsupported GitHub URL",
                "Use the repository page, or a folder inside it such as https://github.com/owner/repo/tree/main/skills/example",
            ));
        }
        let name = repo_segs[1].strip_suffix(".git").unwrap_or(repo_segs[1]);
        format!("{}/{name}", repo_segs[0])
    } else {
        format!("https://{host}/{}", repo_segs.join("/"))
    };
    Ok(SourceRequest {
        repo: validate_source(&repo)?,
        tree,
    })
}

pub fn default_git_url_resolver() -> GitUrlResolver {
    Arc::new(|repo: &str| {
        if is_github_shorthand(repo) {
            format!("https://github.com/{repo}.git")
        } else {
            repo.to_string()
        }
    })
}

/// Run Git without system or global configuration, hooks, or prompts.
pub fn git_isolated(
    args: &[&str],
    cwd: &Path,
    input: Option<&[u8]>,
) -> Result<Vec<u8>, ShellError> {
    git_with_env(args, cwd, input, BTreeMap::new())
}

fn git_with_env(
    args: &[&str],
    cwd: &Path,
    input: Option<&[u8]>,
    extra_env: BTreeMap<String, String>,
) -> Result<Vec<u8>, ShellError> {
    let mut env_overrides: BTreeMap<String, String> = [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_TERMINAL_PROMPT", "0"),
        // An empty value stops Git from falling back to SSH_ASKPASS for HTTPS prompts.
        ("GIT_ASKPASS", ""),
        ("GCM_INTERACTIVE", "never"),
        // Callers look for specific messages, so keep them untranslated.
        ("LC_ALL", "C"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    env_overrides.extend(extra_env);

    let mut full: Vec<&str> = vec![
        "git",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ];
    full.extend_from_slice(args);
    run_command(
        &full,
        cwd,
        CommandOptions {
            env_overrides: Some(env_overrides),
            clear_git_env: true,
            input,
            interactive: false,
            timeout_ms: None,
        },
    )
}

/// Only settings that decide how to reach and authenticate to a host are carried over.
fn is_access_setting(key: &str) -> bool {
    if is_windows_tls_setting(key) {
        return true;
    }
    if key.starts_with("credential.") {
        return key != "credential.interactive";
    }
    if matches!(key, "core.sshcommand" | "ssh.variant") {
        return true;
    }
    if key.starts_with("url.") {
        return key.ends_with(".insteadof");
    }
    let Some(rest) = key.strip_prefix("http.") else {
        return false;
    };
    match rest.rsplit_once('.') {
        // An unscoped extraHeader would be sent to every host, so only URL-scoped ones are used.
        Some((_, name)) => matches!(
            name,
            "extraheader" | "sslcainfo" | "sslcapath" | "sslcert" | "sslkey" | "proxy" | "proxyauthmethod"
        ),
        None => matches!(rest, "sslcainfo" | "sslcapath" | "proxy" | "proxyauthmethod"),
    }
}

/// Git for Windows can use the Windows certificate store, which company proxies often rely on.
fn is_windows_tls_setting(key: &str) -> bool {
    cfg!(windows) && matches!(key, "http.sslbackend" | "http.schannelcheckrevoke")
}

/// The subset that is needed to reach a host at all and says nothing about who is asking.
fn is_transport_setting(key: &str) -> bool {
    is_windows_tls_setting(key)
        || key.starts_with("http.")
        && key.rsplit('.').next().is_some_and(|name| {
            matches!(name, "sslcainfo" | "sslcapath" | "proxy" | "proxyauthmethod")
        })
}

/// Add `BatchMode` to OpenSSH commands so that they fail instead of asking on the terminal.
fn without_prompts(ssh_command: &str) -> String {
    let program = ssh_command.split_whitespace().next().unwrap_or("");
    if matches!(program.rsplit(['/', '\\']).next(), Some("ssh" | "ssh.exe")) {
        format!("{ssh_command} -oBatchMode=yes")
    } else {
        ssh_command.to_string()
    }
}

fn parse_access_settings(raw: &[u8]) -> Vec<(String, String)> {
    String::from_utf8_lossy(raw)
        .split('\0')
        .filter_map(|row| row.split_once('\n'))
        .filter(|(k, _)| is_access_setting(k))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The user's own access settings, read from their system and global Git configuration.
fn user_access_settings() -> &'static [(String, String)] {
    static CACHE: OnceLock<Vec<(String, String)>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let overrides = BTreeMap::from([("GIT_DIR".to_string(), "/dev/null".to_string())]);
        run_command(
            &["git", "config", "--includes", "--null", "--list"],
            &std::env::temp_dir(),
            CommandOptions {
                env_overrides: Some(overrides),
                ..Default::default()
            },
        )
        .map(|raw| parse_access_settings(&raw))
        .unwrap_or_default()
    })
}

fn config_env(settings: &[(String, String)]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([(
        "GIT_CONFIG_COUNT".to_string(),
        settings.len().to_string(),
    )]);
    for (i, (k, v)) in settings.iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{i}"), k.clone());
        env.insert(format!("GIT_CONFIG_VALUE_{i}"), v.clone());
    }
    env
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Environments to try in order: without credentials, then with the user's Git access settings,
/// then with `GH_TOKEN`/`GITHUB_TOKEN` for github.com. Attempts stay separate so that a token taken
/// from the environment is never saved by the user's credential helper.
fn access_attempts(
    url: &str,
    settings: &[(String, String)],
    ssh_command: Option<String>,
    github_token: Option<String>,
) -> Vec<BTreeMap<String, String>> {
    let transport: Vec<(String, String)> = settings
        .iter()
        .filter(|(k, _)| is_transport_setting(k))
        .cloned()
        .collect();
    let mut attempts = Vec::new();
    let is_https = url.starts_with("https://");
    if is_https {
        attempts.push(config_env(&transport));
    }
    if !is_https || settings.len() > transport.len() {
        let mut env = config_env(settings);
        let configured = settings
            .iter()
            .rev()
            .find(|(k, _)| k == "core.sshcommand")
            .map(|(_, v)| v.clone());
        let ssh = ssh_command.or(configured).unwrap_or_else(|| "ssh".to_string());
        env.insert("GIT_SSH_COMMAND".to_string(), without_prompts(&ssh));
        attempts.push(env);
    }
    if url.starts_with("https://github.com/")
        && let Some(token) = github_token
    {
        let helper = r#"!f() { test "$1" = get && printf 'username=x-access-token\npassword=%s\n' "$AGENT_ENV_GITHUB_TOKEN"; }; f"#;
        let mut config = transport;
        config.push((
            "credential.https://github.com.helper".to_string(),
            helper.to_string(),
        ));
        let mut env = config_env(&config);
        env.insert("AGENT_ENV_GITHUB_TOKEN".to_string(), token);
        attempts.push(env);
    }
    attempts
}

fn is_local_url(url: &str) -> bool {
    // Only reachable through an injected resolver (tests); `validate_source` rejects file URLs.
    url.starts_with("file://")
}

/// Run a Git command that contacts `url`, using credentials only when anonymous access fails.
pub fn git_remote(args: &[&str], cwd: &Path, repo: &str, url: &str) -> Result<Vec<u8>, ShellError> {
    if is_local_url(url) {
        return git_isolated(args, cwd, None);
    }
    let mut full = vec![
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.ssh.allow=always",
    ];
    full.extend_from_slice(args);

    let attempts = access_attempts(
        url,
        user_access_settings(),
        env_nonempty("GIT_SSH_COMMAND"),
        env_nonempty("GH_TOKEN").or_else(|| env_nonempty("GITHUB_TOKEN")),
    );
    let mut last = String::new();
    for env in attempts {
        match git_with_env(&full, cwd, None, env) {
            Ok(out) => return Ok(out),
            Err(e) => {
                last = e.to_string();
                // The host answered, or our own time limit passed; other credentials would not help.
                if ["unadvertised object", "not our ref", "timed out after"]
                    .iter()
                    .any(|m| last.contains(m))
                {
                    break;
                }
            }
        }
    }
    let help = if url.starts_with("https://") {
        "Check that the repository exists. If it is private, sign in with your Git credential helper (for GitHub: `gh auth setup-git`, or set GITHUB_TOKEN)"
    } else {
        "Check that the repository exists, that the host is in ~/.ssh/known_hosts, and that your key is loaded (`ssh-add -l`)"
    };
    // Drop the "git -c failed (exit 128): " prefix, which describes our command line.
    let reason = last.split_once("): ").map_or(last.as_str(), |(_, r)| r).trim();
    Err(ShellError::runtime_with_help(
        format!("Cannot read Git source {repo}: {reason}"),
        help,
    ))
}

fn parse_ls_remote(raw: &[u8]) -> BTreeMap<String, String> {
    String::from_utf8_lossy(raw)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(sha, name)| (name.to_string(), sha.to_string()))
        .collect()
}

fn lookup_ref(refs: &BTreeMap<String, String>, name: &str) -> Option<String> {
    // Same precedence as Git: tags before branches. `^{}` is the commit behind an annotated tag.
    [
        format!("refs/tags/{name}^{{}}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
    ]
    .iter()
    .find_map(|k| refs.get(k).cloned())
}

/// Resolve the commit for a branch, tag, or full SHA; `None` means the default branch.
pub fn resolve_ref(
    repo: &str,
    git_ref: Option<&str>,
    resolver: &GitUrlResolver,
) -> Result<String, ShellError> {
    validate_source(repo)?;
    let url = resolver(repo);
    let cwd = std::env::temp_dir();
    let Some(name) = git_ref else {
        let refs = parse_ls_remote(&git_remote(&["ls-remote", &url, "HEAD"], &cwd, repo, &url)?);
        let sha = refs
            .get("HEAD")
            .ok_or_else(|| ShellError::runtime(format!("Git source {repo} has no default branch")))?;
        return validate_revision(sha);
    };
    validate_ref(name)?;
    if is_revision(name) {
        return Ok(name.to_string());
    }
    let (tag, peeled, branch) = (
        format!("refs/tags/{name}"),
        format!("refs/tags/{name}^{{}}"),
        format!("refs/heads/{name}"),
    );
    let raw = git_remote(
        &["ls-remote", &url, &tag, &peeled, &branch],
        &cwd,
        repo,
        &url,
    )?;
    let sha = lookup_ref(&parse_ls_remote(&raw), name)
        .ok_or_else(|| ShellError::runtime(format!("No branch or tag '{name}' in {repo}")))?;
    validate_revision(&sha)
}

/// Split the `<ref>/<path>` tail of a web URL. Branch names may contain slashes, so the longest
/// branch or tag that matches wins. Returns `(ref, revision, path)`; the path is `.` at the root.
pub fn split_tree(
    repo: &str,
    tree: &str,
    resolver: &GitUrlResolver,
) -> Result<(String, String, String), ShellError> {
    let segs: Vec<&str> = tree.split('/').filter(|s| !s.is_empty()).collect();
    let finish = |n: usize, sha: String| -> Result<(String, String, String), ShellError> {
        let name = validate_ref(&segs[..n].join("/"))?;
        let mut path = &segs[n..];
        if path.last() == Some(&"SKILL.md") {
            path = &path[..path.len() - 1];
        }
        let path = if path.is_empty() {
            ".".to_string()
        } else {
            path.join("/")
        };
        validate_relative(&path, true)?;
        Ok((name, sha, path))
    };
    if let Some(first) = segs.first()
        && is_revision(first)
    {
        return finish(1, (*first).to_string());
    }
    let url = resolver(repo);
    let raw = git_remote(
        &["ls-remote", "--heads", "--tags", &url],
        &std::env::temp_dir(),
        repo,
        &url,
    )?;
    let refs = parse_ls_remote(&raw);
    for n in (1..=segs.len()).rev() {
        if let Some(sha) = lookup_ref(&refs, &segs[..n].join("/")) {
            return finish(n, validate_revision(&sha)?);
        }
    }
    Err(ShellError::runtime(format!(
        "No branch or tag in {repo} matches '{tree}'"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(repo: &str, tree: Option<&str>) -> SourceRequest {
        SourceRequest {
            repo: repo.to_string(),
            tree: tree.map(str::to_string),
        }
    }

    #[test]
    fn accepts_git_urls_and_rejects_unsafe_sources() {
        for ok in [
            "owner/repo",
            "https://gitlab.com/group/sub/repo.git",
            "https://git.corp.example:8443/team/repo",
            "https://dev.azure.com/org/My%20Project/_git/repo",
            "ssh://git@git.corp.example:2222/team/repo.git",
            "git@github.com:owner/repo.git",
        ] {
            assert!(validate_source(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "repo",
            "http://example.com/a/b",
            "file:///etc/passwd",
            "/tmp/repo",
            "../repo",
            "ext::sh -c id",
            "https://user:pw@example.com/a/b",
            "https://token@example.com/a/b",
            "https://example.com/a/../b",
            "https://example.com/a/%2e%2E/b",
            "https://example.com/a%0ab",
            "https://example.com/a?token=x",
            "ssh://-oProxyCommand=id/a",
            "git@-oProxyCommand=id:a/b",
            "-u@host:a/b",
            "git@host:-a/b",
            "git@host:a b",
            "owner/repo\nx",
        ] {
            assert!(validate_source(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_repository_pages() {
        let cases = [
            ("https://github.com/o/r", req("o/r", None)),
            ("https://www.github.com/o/r.git", req("o/r", None)),
            ("https://github.com/o/r/?tab=readme#x", req("o/r", None)),
            (
                "https://github.com/o/r/tree/main/skills/a",
                req("o/r", Some("main/skills/a")),
            ),
            (
                "https://github.com/o/r/blob/main/my%20skills/SKILL.md",
                req("o/r", Some("main/my skills/SKILL.md")),
            ),
            (
                "https://gitlab.com/g/sub/r/-/tree/main/skills/a",
                req("https://gitlab.com/g/sub/r", Some("main/skills/a")),
            ),
            (
                "https://bitbucket.org/t/r/src/main/skills/a",
                req("https://bitbucket.org/t/r", Some("main/skills/a")),
            ),
            ("https://www.my.test/a/b", req("https://www.my.test/a/b", None)),
            (
                "https://org@dev.azure.com/org/p/_git/r",
                req("https://dev.azure.com/org/p/_git/r", None),
            ),
        ];
        for (raw, want) in cases {
            assert_eq!(parse_source_request(raw).unwrap(), want, "{raw}");
        }
        let err = parse_source_request("https://me:hunter2@github.com/o/r").unwrap_err();
        assert!(!err.to_string().contains("hunter2"));
        assert!(parse_source_request("https://github.com/o/r/issues").is_err());
    }

    #[test]
    fn carries_over_access_settings_only() {
        let raw = b"user.name\nme\0credential.helper\nstore\0credential.https://h.helper\n\0core.hookspath\n/x\0url.git@github.com:.insteadof\nhttps://github.com/\0url.git@github.com:.pushinsteadof\nhttps://github.com/\0http.extraheader\nAuthorization: x\0http.https://h/.extraheader\nAuthorization: y\0http.sslverify\nfalse\0http.proxy\nhttp://p\0alias.x\0";
        let keys: Vec<String> = parse_access_settings(raw).into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            [
                "credential.helper",
                "credential.https://h.helper",
                "url.git@github.com:.insteadof",
                "http.https://h/.extraheader",
                "http.proxy",
            ]
        );
    }

    #[test]
    fn credentials_are_added_only_after_an_attempt_without_them() {
        let setting = |k: &str, v: &str| (k.to_string(), v.to_string());
        let settings = [
            setting("http.proxy", "http://proxy"),
            setting("credential.helper", "store"),
            setting("core.sshcommand", "ssh -i key"),
        ];
        let keys = |env: &BTreeMap<String, String>| -> Vec<String> {
            env.iter()
                .filter(|(k, _)| k.starts_with("GIT_CONFIG_KEY_"))
                .map(|(_, v)| v.clone())
                .collect()
        };
        let tries = access_attempts(
            "https://github.com/o/r.git",
            &settings,
            None,
            Some("tok".to_string()),
        );
        assert_eq!(keys(&tries[0]), ["http.proxy"]);
        assert_eq!(keys(&tries[1]).len(), 3);
        assert_eq!(tries[1]["GIT_SSH_COMMAND"], "ssh -i key -oBatchMode=yes");
        assert_eq!(
            keys(&tries[2]),
            ["http.proxy", "credential.https://github.com.helper"]
        );
        assert!(tries[..2].iter().all(|t| !t.contains_key("AGENT_ENV_GITHUB_TOKEN")));

        // The GitHub token goes nowhere else.
        for url in ["https://gitlab.com/o/r.git", "https://github.com.evil.test/o/r", "git@github.com:o/r"] {
            let tries = access_attempts(url, &settings, Some("/opt/my-ssh".to_string()), Some("tok".to_string()));
            assert!(tries.iter().all(|t| !t.contains_key("AGENT_ENV_GITHUB_TOKEN")), "{url}");
            assert_eq!(tries.last().unwrap()["GIT_SSH_COMMAND"], "/opt/my-ssh");
        }
    }

    #[test]
    fn refs_reject_option_and_revision_syntax() {
        for ok in ["main", "feat/x", "v1.2.0", "release-1", &"a".repeat(40)] {
            assert!(validate_ref(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a..b", "a b", "a^{}", "a~1", "x.lock", "a//b", "*"] {
            assert!(validate_ref(bad).is_err(), "{bad}");
        }
    }
}
