use clap::{Args, ValueEnum};

use crate::engine::global::global_root;
use crate::engine::updater::{
    ActivationMetadata, RELEASE_TAG_RE, activate_candidate_file, probe_executable,
};
use crate::error::CliError;
use crate::shell::context::ExecutionContext;
use crate::shell::error::ShellError;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Debug, Args)]
pub struct CompletionArgs {
    /// Target shell to emit completion setup for
    pub shell: CompletionShell,
}

#[derive(Debug, Args)]
pub struct SelfInstallArgs {
    /// Expected SHA-256 hex digest of this executable
    pub checksum: String,

    /// Release channel metadata recorded by installer
    #[arg(long, value_name = "stable|preview")]
    pub channel: Option<String>,

    /// Release tag metadata recorded by installer
    #[arg(long)]
    pub tag: Option<String>,
}

pub fn version_string() -> String {
    let version = std::env::var("AGENT_ENV_VERSION")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("AGENT_ENV_BUILD_VERSION").to_string());
    let release = std::env::var("AGENT_ENV_RELEASE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("AGENT_ENV_BUILD_RELEASE").to_string());
    format!("agent-env {version} ({release})")
}

pub fn run_version(ctx: &mut ExecutionContext) -> Result<(), CliError> {
    ctx.println_out(&version_string())?;
    Ok(())
}

pub fn run_bootstrap_protocol(ctx: &mut ExecutionContext) -> Result<(), CliError> {
    ctx.println_out("agent-env-bootstrap-1")?;
    Ok(())
}

pub fn run_self_install(args: &SelfInstallArgs) -> Result<(), CliError> {
    let is_hex64 =
        args.checksum.len() == 64 && args.checksum.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !is_hex64 {
        return Err(ShellError::usage("Invalid installer checksum").into());
    }
    let channel = args
        .channel
        .as_deref()
        .filter(|c| *c == "stable" || *c == "preview")
        .map(String::from);
    let tag = args
        .tag
        .as_deref()
        .filter(|t| RELEASE_TAG_RE.is_match(t))
        .map(String::from);
    let root = global_root()?;
    let exe = std::env::current_exe().map_err(ShellError::from)?;
    let meta = ActivationMetadata { channel, tag };
    activate_candidate_file(&root, &exe, &args.checksum, probe_executable, Some(&meta))?;
    Ok(())
}

pub fn run_completion(ctx: &mut ExecutionContext, args: &CompletionArgs) -> Result<(), CliError> {
    let snippet = match args.shell {
        CompletionShell::Bash => "source <(COMPLETE=bash agent-env)",
        CompletionShell::Zsh => "source <(COMPLETE=zsh agent-env)",
        CompletionShell::Fish => "COMPLETE=fish agent-env | source",
    };
    ctx.println_out(snippet)?;
    Ok(())
}
