use super::error::ShellError;
use super::terminal::sanitize;

pub fn sync_color(choice: anstream::ColorChoice) {
    match choice {
        anstream::ColorChoice::Never => {
            console::set_colors_enabled(false);
            console::set_colors_enabled_stderr(false);
        }
        anstream::ColorChoice::Always | anstream::ColorChoice::AlwaysAnsi => {
            console::set_colors_enabled(true);
            console::set_colors_enabled_stderr(true);
        }
        anstream::ColorChoice::Auto => {}
    }
}

pub fn multiselect_harnesses(detected: &[String]) -> Result<Vec<String>, ShellError> {
    let options = [
        ("claude", "Claude Code", "Generates .claude/skills, .claude/agents, CLAUDE.md"),
        ("codex", "OpenAI Codex", "Generates .codex/agents, .agents/skills, AGENTS.md"),
        (
            "antigravity",
            "Google Antigravity",
            "Generates .agents/agents, .gemini/config/skills, GEMINI.md",
        ),
        ("cursor", "Cursor", "Generates .cursor/agents, .agents/skills, AGENTS.md"),
        (
            "copilot",
            "GitHub Copilot",
            "Generates .github/agents, .agents/skills, copilot-instructions.md",
        ),
    ];

    let initial: Vec<&str> = if detected.is_empty() {
        vec!["claude", "codex", "antigravity"]
    } else {
        options
            .iter()
            .filter(|(k, _, _)| detected.iter().any(|d| d == k))
            .map(|(k, _, _)| *k)
            .collect()
    };

    cliclack::intro("AgentEnv Machine Setup").map_err(ShellError::from)?;
    let chosen: Vec<&str> = cliclack::multiselect("Select coding agent harnesses to configure")
        .items(&options)
        .initial_values(initial)
        .required(true)
        .interact()
        .map_err(ShellError::from)?;
    cliclack::outro(format!(
        "Configured harnesses: {}",
        sanitize(&chosen.join(", "))
    ))
    .map_err(ShellError::from)?;

    Ok(chosen.into_iter().map(String::from).collect())
}
