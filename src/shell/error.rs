use std::io::{self, Write};
use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme};
use serde::Serialize;
use thiserror::Error;

use super::terminal::{StdoutClosed, escape_json_controls, sanitize};

#[derive(Debug, Error, Diagnostic)]
pub enum ShellError {
    #[error("{message}")]
    #[diagnostic(code(cli::usage::invalid))]
    Usage {
        message: String,
        #[help]
        help: Option<String>,
    },

    #[error("{message}")]
    #[diagnostic(code(cli::runtime::error))]
    Runtime {
        message: String,
        #[help]
        help: Option<String>,
    },

    #[error("operation cancelled")]
    #[diagnostic(code(cli::cancelled))]
    Cancelled,

    #[error("stdout closed")]
    #[diagnostic(code(cli::stdout_closed))]
    StdoutClosed,

    #[error("I/O error: {0}")]
    #[diagnostic(code(cli::io::error))]
    Io(#[source] io::Error),
}

impl ShellError {
    pub fn usage(msg: impl Into<String>) -> Self {
        Self::Usage {
            message: msg.into(),
            help: None,
        }
    }

    pub fn runtime(msg: impl Into<String>) -> Self {
        Self::Runtime {
            message: msg.into(),
            help: None,
        }
    }

    pub fn runtime_with_help(msg: impl Into<String>, help: impl Into<String>) -> Self {
        Self::Runtime {
            message: msg.into(),
            help: Some(help.into()),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::StdoutClosed => 0,
            Self::Cancelled => 130,
            Self::Usage { .. } | Self::Runtime { .. } | Self::Io(_) => 2,
        }
    }
}

impl From<io::Error> for ShellError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::Interrupted {
            return Self::Cancelled;
        }
        if err.kind() == io::ErrorKind::BrokenPipe
            && err.get_ref().is_some_and(|e| e.is::<StdoutClosed>())
        {
            return Self::StdoutClosed;
        }
        Self::Io(err)
    }
}

#[derive(Serialize)]
struct JsonErrorEnvelope {
    error: JsonErrorBody,
}

#[derive(Serialize)]
struct JsonErrorBody {
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    help: Option<String>,
    exit_code: u8,
}

#[derive(Debug, Error)]
#[error("{message}")]
struct SanitizedDiagnostic {
    code: String,
    message: String,
    help: Option<String>,
}

impl Diagnostic for SanitizedDiagnostic {
    fn code<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        Some(Box::new(self.code.clone()))
    }
    fn help<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        self.help.as_ref().map(|h| Box::new(h.clone()) as Box<dyn std::fmt::Display>)
    }
}

pub fn render_error(err: &dyn Diagnostic, exit_code: u8, json_mode: bool, plain: bool) {
    if exit_code == 0 {
        return;
    }
    let code = err
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "cli::error".to_string());
    let message = err.to_string();
    let help = err.help().map(|h| h.to_string());

    let mut stderr = anstream::stderr();
    if json_mode {
        let env = JsonErrorEnvelope {
            error: JsonErrorBody {
                code,
                message,
                help,
                exit_code,
            },
        };
        if let Ok(raw) = serde_json::to_string(&env) {
            let _ = writeln!(stderr, "{}", escape_json_controls(raw));
        }
        return;
    }

    if plain {
        let _ = writeln!(stderr, "ERROR: {}", sanitize(&message));
        if let Some(h) = help {
            let _ = writeln!(stderr, "help: {}", sanitize(&h));
        }
        return;
    }

    let diag = SanitizedDiagnostic {
        code: sanitize(&code).into_owned(),
        message: sanitize(&message).into_owned(),
        help: help.map(|h| sanitize(&h).into_owned()),
    };
    let handler = if anstream::ColorChoice::global() == anstream::ColorChoice::Never {
        GraphicalReportHandler::new_themed(GraphicalTheme::none())
    } else {
        GraphicalReportHandler::new()
    };
    let mut rendered = String::new();
    if handler.render_report(&mut rendered, &diag).is_ok() {
        let _ = write!(stderr, "{rendered}");
    } else {
        let _ = writeln!(stderr, "ERROR: {}", sanitize(&message));
    }
}
