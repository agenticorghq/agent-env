use std::io::{self, IsTerminal, Write};

use serde::Serialize;

use super::error::ShellError;
use super::terminal::{Stdout, escape_json_controls, sanitize, stdout};

pub struct ExecutionContext {
    pub json: bool,
    pub quiet: bool,
    pub no_input: bool,
    pub dry_run: bool,
    pub stdout_is_tty: bool,
    pub stderr_is_tty: bool,
    pub stdin_is_tty: bool,
    pub term_width: usize,
    out: Stdout,
}

impl ExecutionContext {
    pub fn new(json: bool, quiet: bool, no_input: bool, dry_run: bool) -> Self {
        let stdin_is_tty = io::stdin().is_terminal();
        let stdout_is_tty = io::stdout().is_terminal();
        let stderr_is_tty = io::stderr().is_terminal();
        let env_no_input = std::env::var_os("AGENT_ENV_NO_INPUT")
            .is_some_and(|v| !v.is_empty());
        let term_width = terminal_size::terminal_size()
            .map(|(w, _)| w.0 as usize)
            .unwrap_or(100);
        Self {
            json,
            quiet,
            no_input: no_input || env_no_input,
            dry_run,
            stdout_is_tty,
            stderr_is_tty,
            stdin_is_tty,
            term_width,
            out: stdout(),
        }
    }

    pub fn can_prompt(&self) -> bool {
        self.stdin_is_tty
            && self.stdout_is_tty
            && self.stderr_is_tty
            && !self.json
            && !self.quiet
            && !self.no_input
    }

    pub fn out(&mut self) -> &mut Stdout {
        &mut self.out
    }

    pub fn println_out(&mut self, line: &str) -> Result<(), ShellError> {
        writeln!(self.out, "{line}").map_err(ShellError::from)
    }

    pub fn note(&self, line: &str) {
        if self.json || self.quiet {
            return;
        }
        let mut stderr = anstream::stderr();
        let _ = writeln!(stderr, "{}", sanitize(line));
    }

    pub fn write_json<T: Serialize>(&mut self, value: &T) -> Result<(), ShellError> {
        let raw = if self.stdout_is_tty {
            serde_json::to_string_pretty(value)
        } else {
            serde_json::to_string(value)
        }
        .map_err(|e| ShellError::runtime(format!("JSON serialization failed: {e}")))?;
        let safe = escape_json_controls(raw);
        writeln!(self.out, "{safe}").map_err(ShellError::from)
    }
}

pub fn resolve_color_choice(
    flag: &colorchoice_clap::Color,
    no_color_flag: bool,
    json_mode: bool,
) -> anstream::ColorChoice {
    if json_mode || no_color_flag {
        return anstream::ColorChoice::Never;
    }
    match flag.color {
        clap::ColorChoice::Always => anstream::ColorChoice::Always,
        clap::ColorChoice::Never => anstream::ColorChoice::Never,
        clap::ColorChoice::Auto => {
            if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
                anstream::ColorChoice::Never
            } else if std::env::var_os("FORCE_COLOR").is_some_and(|v| !v.is_empty()) {
                anstream::ColorChoice::Always
            } else {
                anstream::ColorChoice::Auto
            }
        }
    }
}
