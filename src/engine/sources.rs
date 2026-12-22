use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

pub use crate::engine::git_source::GitUrlResolver;
use crate::engine::git_source::{default_git_url_resolver, git_isolated, git_remote, resolve_ref};
use crate::engine::model::{
    GitSource, NativePlugin, Skill, parse_frontmatter, posix_dirname, validate_id,
    validate_revision, validate_source,
};
use crate::shell::error::ShellError;
use crate::shell::exec::{CommandOptions, run_command};
use crate::shell::fs_tx::{
    CleanupGuard, format_json_pretty, parse_json_file, register_process_cleanup, validate_relative,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub data: Vec<u8>,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveredSkill {
    pub name: String,
    pub path: String,
    pub description: String,
}

#[derive(Debug, Clone)]
struct TreeRow {
    mode: String,
    kind: String,
    oid: String,
    name: String,
}

/// Commit under which a fetched source is recorded in its temporary repository.
const PIN_REF: &str = "refs/agent-env/pin";

static DESCRIPTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^description:[ \t]*([^\s>|][^\r\n]*)$").unwrap());
static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[ \t]{0,3}(`{3,}|~{3,})").unwrap());
static CLOSING_REST_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[ \t]*\r?\n?$").unwrap());
static SKILL_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:call|Call) the Skill tool with ["`“]([a-z0-9][a-z0-9_-]{0,95})["`”]"#).unwrap()
});
static MANUAL_HEADER_STRIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(disable-model-invocation|user-invocable):[^\r\n]*\r?\n?").unwrap()
});
static CODEX_DEPS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^dependencies:").unwrap());

pub fn repo_git(args: &[&str], cwd: &Path) -> Result<Vec<u8>, ShellError> {
    let mut full: Vec<&str> = Vec::with_capacity(args.len() + 5);
    full.extend_from_slice(&[
        "git",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    full.extend_from_slice(args);
    run_command(&full, cwd, CommandOptions::default())
}

pub fn head(repo: &str, resolve_url: Option<&GitUrlResolver>) -> Result<String, ShellError> {
    let default_resolver = default_git_url_resolver();
    resolve_ref(repo, None, resolve_url.unwrap_or(&default_resolver))
}

fn replace_outside_code_fences<F>(
    markdown: &str,
    pattern: &Regex,
    mut replacer: F,
) -> Result<String, ShellError>
where
    F: FnMut(&str, &str) -> Result<String, ShellError>,
{
    let mut fence: Option<(char, usize)> = None;
    let mut out = String::with_capacity(markdown.len());

    let mut start = 0usize;
    while start < markdown.len() {
        let end = match markdown[start..].find('\n') {
            Some(pos) => start + pos + 1,
            None => markdown.len(),
        };
        let line = &markdown[start..end];
        start = end;

        if let Some(caps) = FENCE_RE.captures(line) {
            let full = caps.get(0).unwrap();
            let marker = caps.get(1).unwrap().as_str();
            let marker_char = marker.chars().next().unwrap();
            let rest = &line[full.end()..];
            if fence.is_none() {
                if marker_char == '`' && rest.contains('`') {
                    out.push_str(&replace_line(line, pattern, &mut replacer)?);
                    continue;
                }
                fence = Some((marker_char, marker.len()));
                out.push_str(line);
                continue;
            }
            if let Some((fc, flen)) = fence
                && marker_char == fc && marker.len() >= flen && CLOSING_REST_RE.is_match(rest) {
                    fence = None;
                    out.push_str(line);
                    continue;
                }
        }

        if fence.is_some() {
            out.push_str(line);
        } else {
            out.push_str(&replace_line(line, pattern, &mut replacer)?);
        }
    }

    Ok(out)
}

fn replace_line<F>(line: &str, pattern: &Regex, replacer: &mut F) -> Result<String, ShellError>
where
    F: FnMut(&str, &str) -> Result<String, ShellError>,
{
    let mut out = String::with_capacity(line.len());
    let mut last = 0usize;
    for caps in pattern.captures_iter(line) {
        let m = caps.get(0).unwrap();
        let dep = caps.get(1).unwrap().as_str();
        out.push_str(&line[last..m.start()]);
        out.push_str(&replacer(m.as_str(), dep)?);
        last = m.end();
    }
    out.push_str(&line[last..]);
    Ok(out)
}

pub struct Sources {
    roots: BTreeMap<String, PathBuf>,
    base: Option<PathBuf>,
    cleanup: Option<CleanupGuard>,
    resolve_url: GitUrlResolver,
}

impl Default for Sources {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Sources {
    pub fn new(resolve_url: Option<GitUrlResolver>) -> Self {
        Self {
            roots: BTreeMap::new(),
            base: None,
            cleanup: None,
            resolve_url: resolve_url.unwrap_or_else(default_git_url_resolver),
        }
    }

    pub fn url_resolver(&self) -> GitUrlResolver {
        Arc::clone(&self.resolve_url)
    }

    pub fn close(&mut self) {
        self.cleanup = None;
        if let Some(dir) = self.base.take() {
            let _ = fs::remove_dir_all(dir);
        }
        self.roots.clear();
    }

    fn checkout(&mut self, repo: &str, rev: &str) -> Result<PathBuf, ShellError> {
        validate_source(repo)?;
        validate_revision(rev)?;
        let cache_key = format!("{repo}@{rev}");
        if let Some(existing) = self.roots.get(&cache_key) {
            return Ok(existing.clone());
        }
        if self.base.is_none() {
            let dir = tempfile::Builder::new()
                .prefix("agent-env-source-")
                .tempdir()
                .map_err(ShellError::from)?
                .keep();
            let dir_for_cleanup = dir.clone();
            self.cleanup = Some(register_process_cleanup(move || {
                let _ = fs::remove_dir_all(dir_for_cleanup);
            }));
            self.base = Some(dir);
        }
        let base = self.base.as_ref().unwrap();
        let root = tempfile::Builder::new()
            .prefix("git-")
            .tempdir_in(base)
            .map_err(ShellError::from)?
            .keep();
        let url = (self.resolve_url)(repo);
        let mut init_args = vec!["init", "-q"];
        if rev.len() == 64 {
            init_args.push("--object-format=sha256");
        }
        git_isolated(&init_args, &root, None)?;

        let fetched = git_remote(
            &["fetch", "-q", "--depth=1", "--no-tags", &url, rev],
            &root,
            repo,
            &url,
        );
        match fetched {
            // Some hosts refuse to serve a commit by SHA; fetch every branch and tag instead.
            Err(e) if e.to_string().contains("unadvertised object") => {
                git_remote(
                    &[
                        "fetch",
                        "-q",
                        "--no-tags",
                        &url,
                        "+refs/heads/*:refs/agent-env/heads/*",
                        "+refs/tags/*:refs/agent-env/tags/*",
                    ],
                    &root,
                    repo,
                    &url,
                )?;
            }
            other => {
                other?;
            }
        }

        let commit = format!("{rev}^{{commit}}");
        let parsed_out = git_isolated(&["rev-parse", "--verify", "-q", &commit], &root, None)
            .map_err(|_| ShellError::runtime(format!("Commit {rev} not found in {repo}")))?;
        let parsed = String::from_utf8_lossy(&parsed_out).trim().to_string();
        if parsed != rev {
            return Err(ShellError::runtime("Git revision mismatch"));
        }
        git_isolated(&["update-ref", PIN_REF, rev], &root, None)?;
        self.roots.insert(cache_key, root.clone());
        Ok(root)
    }

    fn list(
        &self,
        root: &Path,
        paths: &[&str],
        validate_all_paths: bool,
    ) -> Result<Vec<TreeRow>, ShellError> {
        let mut args = vec!["ls-tree", "-r", "-z", PIN_REF, "--"];
        args.extend_from_slice(paths);
        let raw = git_isolated(&args, root, None)?;
        let text = String::from_utf8_lossy(&raw);
        let mut rows = Vec::new();
        for row in text.split('\0').filter(|s| !s.is_empty()) {
            let Some((meta, name)) = row.split_once('\t') else {
                return Err(ShellError::runtime("Malformed git ls-tree output"));
            };
            let mut parts = meta.split(' ');
            let mode = parts.next().unwrap_or("").to_string();
            let kind = parts.next().unwrap_or("").to_string();
            let oid = parts.next().unwrap_or("").to_string();
            if validate_all_paths {
                validate_relative(name, false)?;
            }
            rows.push(TreeRow {
                mode,
                kind,
                oid,
                name: name.to_string(),
            });
        }
        Ok(rows)
    }

    fn blobs(&self, root: &Path, rows: &[TreeRow]) -> Result<BTreeMap<String, Blob>, ShellError> {
        if rows.is_empty() {
            return Ok(BTreeMap::new());
        }
        if rows.len() > 30_000 {
            return Err(ShellError::runtime("Too many source files"));
        }
        for r in rows {
            if r.kind != "blob" || (r.mode != "100644" && r.mode != "100755") {
                return Err(ShellError::runtime(format!(
                    "Links/submodules/special files rejected: {}",
                    r.name
                )));
            }
        }
        let mut oid_input = String::new();
        for r in rows {
            oid_input.push_str(&r.oid);
            oid_input.push('\n');
        }

        let sizes_raw = git_isolated(
            &["cat-file", "--batch-check=%(objecttype) %(objectsize)"],
            root,
            Some(oid_input.as_bytes()),
        )?;
        let sizes_text = String::from_utf8_lossy(&sizes_raw);
        let lines: Vec<&str> = sizes_text.trim().lines().collect();
        if lines.len() != rows.len() {
            return Err(ShellError::runtime("Truncated Git blob metadata"));
        }
        let mut total_size: u64 = 0;
        for line in lines {
            let mut parts = line.split(' ');
            let obj_type = parts.next().unwrap_or("");
            let raw_bytes = parts.next().unwrap_or("");
            let bytes: u64 = raw_bytes
                .parse()
                .map_err(|_| ShellError::runtime("Invalid Git blob metadata"))?;
            if obj_type != "blob" {
                return Err(ShellError::runtime("Invalid Git blob metadata"));
            }
            total_size = total_size.saturating_add(bytes);
            if total_size > 200_000_000 {
                return Err(ShellError::runtime("Source content too large"));
            }
        }

        let out = git_isolated(&["cat-file", "--batch"], root, Some(oid_input.as_bytes()))?;
        if out.len() > 200_000_000 {
            return Err(ShellError::runtime("Source content too large"));
        }
        let mut offset = 0usize;
        let mut result = BTreeMap::new();
        for r in rows {
            let rel_end = out[offset..]
                .iter()
                .position(|&b| b == b'\n')
                .ok_or_else(|| ShellError::runtime("Truncated Git blob"))?;
            let end = offset + rel_end;
            let header = std::str::from_utf8(&out[offset..end])
                .map_err(|_| ShellError::runtime("Invalid Git blob"))?;
            let mut parts = header.split(' ');
            let oid = parts.next().unwrap_or("");
            let kind = parts.next().unwrap_or("");
            let size: usize = parts
                .next()
                .unwrap_or("")
                .parse()
                .map_err(|_| ShellError::runtime("Invalid Git blob"))?;
            if oid != r.oid || kind != "blob" || end + 1 + size >= out.len() {
                return Err(ShellError::runtime("Invalid Git blob"));
            }
            let data = out[end + 1..end + 1 + size].to_vec();
            let mode = if r.mode == "100755" { 0o755 } else { 0o644 };
            result.insert(r.name.clone(), Blob { data, mode });
            offset = end + 2 + size;
        }
        if offset != out.len() {
            return Err(ShellError::runtime("Unexpected Git blob output"));
        }
        Ok(result)
    }

    /// One regular file at a pinned commit, or `None` when it does not exist.
    pub fn file(&mut self, repo: &str, rev: &str, path: &str) -> Result<Option<Blob>, ShellError> {
        validate_relative(path, false)?;
        let root = self.checkout(repo, rev)?;
        let rows: Vec<TreeRow> = self
            .list(&root, &[path], false)?
            .into_iter()
            .filter(|r| r.name == path)
            .collect();
        Ok(self.blobs(&root, &rows)?.remove(path))
    }

    pub fn tree(
        &mut self,
        repo: &str,
        rev: &str,
        subdir: &str,
        include_licenses: bool,
    ) -> Result<BTreeMap<String, Blob>, ShellError> {
        validate_relative(subdir, true)?;
        let root = self.checkout(repo, rev)?;
        let target = if subdir == "." { "." } else { subdir };
        let rows = self.list(&root, &[target], true)?;
        if rows.is_empty() {
            return Err(ShellError::runtime(format!(
                "Missing pinned directory: {subdir}"
            )));
        }
        let mut result = BTreeMap::new();
        let prefix = format!("{subdir}/");
        for (name, b) in self.blobs(&root, &rows)? {
            let rel = if subdir == "." {
                name
            } else {
                if !name.starts_with(&prefix) {
                    return Err(ShellError::runtime(format!(
                        "Pinned source path must be a directory: {subdir}"
                    )));
                }
                name[prefix.len()..].to_string()
            };
            validate_relative(&rel, false)?;
            result.insert(rel, b);
        }
        if include_licenses {
            let license_rows: Vec<TreeRow> = self
                .list(
                    &root,
                    &["LICENSE", "LICENSE.md", "LICENSE.txt", "NOTICE", "NOTICE.md"],
                    false,
                )?
                .into_iter()
                .filter(|r| {
                    r.kind == "blob"
                        && (r.mode == "100644" || r.mode == "100755")
                        && !r.name.contains('/')
                })
                .collect();
            for (n, b) in self.blobs(&root, &license_rows)? {
                result.entry(format!("UPSTREAM-{n}")).or_insert(b);
            }
        }
        Ok(result)
    }

    /// Every installable skill in a repository: a `SKILL.md` whose frontmatter has a valid name.
    pub fn discover(&mut self, repo: &str, rev: &str) -> Result<Vec<DiscoveredSkill>, ShellError> {
        let root = self.checkout(repo, rev)?;
        let rows: Vec<TreeRow> = self
            .list(&root, &["."], false)?
            .into_iter()
            .filter(|r| r.name == "SKILL.md" || r.name.ends_with("/SKILL.md"))
            .filter(|r| r.kind == "blob" && (r.mode == "100644" || r.mode == "100755"))
            .filter(|r| validate_relative(&r.name, false).is_ok())
            .collect();
        let mut found = Vec::new();
        for (file, blob) in self.blobs(&root, &rows)? {
            let Some(fm) = parse_frontmatter(&String::from_utf8_lossy(&blob.data)) else {
                continue;
            };
            let Some(name) = fm.name.as_deref().and_then(|n| validate_id(n).ok()) else {
                continue;
            };
            let description = DESCRIPTION_RE
                .captures(&fm.header)
                .map(|c| c[1].trim().trim_matches(['"', '\'']).to_string())
                .unwrap_or_default();
            found.push(DiscoveredSkill {
                name,
                path: posix_dirname(&file).to_string(),
                description,
            });
        }
        Ok(found)
    }

    pub fn plugin(&mut self, spec: &NativePlugin) -> Result<BTreeMap<String, Blob>, ShellError> {
        let root = self.checkout(&spec.repo, &spec.revision)?;
        let rows = self.list(&root, &[".claude-plugin/marketplace.json"], true)?;
        if rows.len() != 1 || rows[0].name != ".claude-plugin/marketplace.json" {
            return Err(ShellError::runtime("Pinned marketplace descriptor missing"));
        }
        let market_blobs = self.blobs(&root, &rows)?;
        let market_raw = String::from_utf8_lossy(&market_blobs[&rows[0].name].data);
        let market: Value = parse_json_file(&market_raw, ".claude-plugin/marketplace.json")?;
        let Some((name, marketplace)) = spec.id.split_once('@') else {
            return Err(ShellError::runtime("Use plugin@marketplace"));
        };
        let market_obj = market
            .as_object()
            .ok_or_else(|| ShellError::runtime("Pinned marketplace identity mismatch"))?;
        let plugins_arr = market_obj
            .get("plugins")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ShellError::runtime("Pinned marketplace identity mismatch"))?;
        if market_obj.get("name").and_then(|v| v.as_str()) != Some(marketplace) {
            return Err(ShellError::runtime("Pinned marketplace identity mismatch"));
        }
        let matches: Vec<&serde_json::Map<String, Value>> = plugins_arr
            .iter()
            .filter_map(|p| p.as_object())
            .filter(|p| p.get("name").and_then(|v| v.as_str()) == Some(name))
            .collect();
        if matches.len() != 1 {
            return Err(ShellError::runtime(
                "Cannot verify this native plugin source: only pinned same-repository plugin directories are supported",
            ));
        }
        let Some(src) = matches[0].get("source").and_then(|v| v.as_str()) else {
            return Err(ShellError::runtime(
                "Cannot verify this native plugin source: only pinned same-repository plugin directories are supported",
            ));
        };
        if !src.starts_with("./") {
            return Err(ShellError::runtime(
                "Cannot verify this native plugin source: only pinned same-repository plugin directories are supported",
            ));
        }
        let stripped = src.trim_start_matches("./").trim_end_matches('/');
        let folder = if stripped.is_empty() { "." } else { stripped };
        validate_relative(folder, true)?;
        let files = self.tree(&spec.repo, &spec.revision, folder, false)?;
        if let Some(desc) = files.get(".claude-plugin/plugin.json") {
            let parsed: Value = parse_json_file(
                &String::from_utf8_lossy(&desc.data),
                ".claude-plugin/plugin.json",
            )?;
            if parsed.get("name").and_then(|v| v.as_str()) != Some(name) {
                return Err(ShellError::runtime("Pinned plugin identity mismatch"));
            }
        }
        Ok(files)
    }

    pub fn skill(&mut self, spec: &Skill) -> Result<BTreeMap<String, Blob>, ShellError> {
        let mut result: BTreeMap<String, Blob> = if let Some(git_spec) = &spec.git {
            self.tree(&git_spec.repo, &git_spec.revision, &git_spec.path, true)?
        } else {
            let mut map = BTreeMap::new();
            if let Some(files) = &spec.files {
                for (p, c) in files {
                    validate_relative(p, false)?;
                    map.insert(
                        p.clone(),
                        Blob {
                            data: c.as_bytes().to_vec(),
                            mode: 0o644,
                        },
                    );
                }
            }
            map
        };

        let s = result
            .get("SKILL.md")
            .ok_or_else(|| ShellError::runtime(format!("Missing SKILL.md: {}", spec.name)))?;
        let fm = parse_frontmatter(&String::from_utf8_lossy(&s.data)).ok_or_else(|| {
            ShellError::runtime(format!(
                "Skill SKILL.md requires YAML frontmatter: {}",
                spec.name
            ))
        })?;
        if fm.name.as_deref() != Some(spec.name.as_str()) {
            return Err(ShellError::runtime(format!(
                "Upstream skill name mismatch: {} (SKILL.md says {})",
                spec.name,
                fm.name.as_deref().unwrap_or("nothing usable")
            )));
        }

        if let Some(git_spec) = &spec.git {
            let mut visited = BTreeSet::new();
            visited.insert(spec.name.clone());
            let initial = result.clone();
            self.adapt_helpers(git_spec, &spec.name, "", initial, &mut visited, &mut result)?;
            if result.contains_key("AGENTENV-PROVENANCE.json") {
                return Err(ShellError::runtime(
                    "Upstream skill collides with AGENTENV-PROVENANCE.json",
                ));
            }
            let provenance = format_json_pretty(&json!({
                "source": git_spec,
                "adaptation": "Manual invocation policy and private helper references where needed",
            }))?;
            result.insert(
                "AGENTENV-PROVENANCE.json".to_string(),
                Blob {
                    data: provenance.into_bytes(),
                    mode: 0o644,
                },
            );
        }

        if spec.policy == "manual" {
            let raw = String::from_utf8_lossy(&result["SKILL.md"].data).into_owned();
            let parsed = parse_frontmatter(&raw).ok_or_else(|| {
                ShellError::runtime(format!("Manual skill requires frontmatter: {}", spec.name))
            })?;
            let stripped = MANUAL_HEADER_STRIP_RE.replace_all(&parsed.header, "");
            let next_md = format!(
                "---\n{}\ndisable-model-invocation: true\nuser-invocable: true\n---\n{}",
                stripped.trim_end(),
                parsed.body
            );
            result.insert(
                "SKILL.md".to_string(),
                Blob {
                    data: next_md.into_bytes(),
                    mode: 0o644,
                },
            );
            if let Some(yaml) = result.get("agents/openai.yaml").cloned() {
                if CODEX_DEPS_RE.is_match(&String::from_utf8_lossy(&yaml.data)) {
                    return Err(ShellError::runtime(format!(
                        "Manual skill has unsupported Codex dependencies: {}",
                        spec.name
                    )));
                }
                if result.contains_key("agents/openai.upstream.yaml.txt") {
                    return Err(ShellError::runtime(
                        "Upstream skill collides with agents/openai.upstream.yaml.txt",
                    ));
                }
                result.insert("agents/openai.upstream.yaml.txt".to_string(), yaml);
            }
            result.insert(
                "agents/openai.yaml".to_string(),
                Blob {
                    data: b"policy:\n  allow_implicit_invocation: false\n".to_vec(),
                    mode: 0o644,
                },
            );
        }

        Ok(result)
    }

    fn adapt_helpers(
        &mut self,
        git_spec: &GitSource,
        root_skill_name: &str,
        prefix: &str,
        entries: BTreeMap<String, Blob>,
        visited: &mut BTreeSet<String>,
        result: &mut BTreeMap<String, Blob>,
    ) -> Result<(), ShellError> {
        for (p, b) in entries {
            let name = format!("{prefix}{p}");
            let data = if p.ends_with(".md") && !p.starts_with("UPSTREAM-") {
                let text = String::from_utf8_lossy(&b.data).into_owned();
                let mut pending_deps: Vec<String> = Vec::new();
                let replaced = replace_outside_code_fences(&text, &SKILL_CALL_RE, |m, raw_dep| {
                    let dep = validate_id(raw_dep)?;
                    if dep == root_skill_name {
                        return Ok(m.to_string());
                    }
                    if visited.insert(dep.clone()) {
                        pending_deps.push(dep.clone());
                    }
                    Ok(format!(
                        "Read and follow references/_agent-env/{dep}/INSTRUCTIONS.md relative to the original skill's directory, only within this explicitly invoked workflow"
                    ))
                })?;

                for dep in pending_deps {
                    let root = self.checkout(&git_spec.repo, &git_spec.revision)?;
                    let suffix = format!("/{dep}/SKILL.md");
                    let matches: Vec<TreeRow> = self
                        .list(&root, &["skills"], false)?
                        .into_iter()
                        .filter(|r| r.name.ends_with(&suffix))
                        .collect();
                    if matches.len() != 1 {
                        return Err(ShellError::runtime(format!("Unresolved helper: {dep}")));
                    }
                    validate_relative(&matches[0].name, false)?;
                    let folder = posix_dirname(&matches[0].name);
                    let children = self.tree(&git_spec.repo, &git_spec.revision, folder, false)?;
                    if children.contains_key("INSTRUCTIONS.md") {
                        return Err(ShellError::runtime(format!(
                            "Helper skill collides with INSTRUCTIONS.md: {dep}"
                        )));
                    }
                    let mut renamed = BTreeMap::new();
                    for (n, v) in children {
                        let out_name = if n == "SKILL.md" {
                            "INSTRUCTIONS.md".to_string()
                        } else {
                            n
                        };
                        renamed.insert(out_name, v);
                    }
                    let helper_prefix = format!("references/_agent-env/{dep}/");
                    self.adapt_helpers(
                        git_spec,
                        root_skill_name,
                        &helper_prefix,
                        renamed,
                        visited,
                        result,
                    )?;
                }
                replaced.into_bytes()
            } else {
                b.data
            };
            if !prefix.is_empty() && result.contains_key(&name) {
                return Err(ShellError::runtime(format!(
                    "Helper reference path collision: {name}"
                )));
            }
            result.insert(name, Blob { data, mode: b.mode });
        }
        Ok(())
    }
}

impl Drop for Sources {
    fn drop(&mut self) {
        self.close();
    }
}
