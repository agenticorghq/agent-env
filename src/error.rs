use miette::Diagnostic;
use thiserror::Error;

use crate::shell::error::ShellError;

#[derive(Debug, Error, Diagnostic)]
pub enum CliError {
    #[error(transparent)]
    #[diagnostic(transparent)]
    Shell(#[from] ShellError),

    /// Observed drift on `--check` (exits 1 without printing an error banner).
    #[error("drift detected")]
    #[diagnostic(code(agent_env::drift))]
    Drift,

    /// Pass-through exit code from a re-exec'd refreshed binary.
    #[error("child exited with status {0}")]
    #[diagnostic(code(agent_env::child_exit))]
    ExitCode(u8),
}

impl CliError {
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Shell(e) => e.exit_code(),
            Self::Drift => 1,
            Self::ExitCode(code) => *code,
        }
    }

    pub fn is_silent(&self) -> bool {
        matches!(
            self,
            Self::Drift | Self::ExitCode(_) | Self::Shell(ShellError::StdoutClosed)
        )
    }
}
