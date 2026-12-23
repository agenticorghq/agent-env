use etcetera::{BaseStrategy, choose_base_strategy};
use std::env;
use std::path::PathBuf;

use super::error::ShellError;
use super::platform::canonicalize;

fn env_path(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn home_dir() -> Result<PathBuf, ShellError> {
    let raw = env_path("HOME")
        .or_else(|| choose_base_strategy().ok().map(|s| s.home_dir().to_path_buf()))
        .ok_or_else(|| ShellError::runtime("Could not determine HOME directory"))?;
    canonicalize(&raw).map_err(|e| ShellError::runtime(format!("Invalid HOME directory {}: {e}", raw.display())))
}

pub fn cache_dir() -> Option<PathBuf> {
    env_path("AGENT_ENV_CACHE_DIR").or_else(|| {
        choose_base_strategy()
            .ok()
            .map(|s| s.cache_dir().join("agent-env"))
    })
}
