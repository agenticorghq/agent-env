use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use clap::{CommandFactory, Parser};
use clap_complete::CompleteEnv;

use agent_env::cli::{Cli, Command};
use agent_env::features;
use agent_env::shell::context::{ExecutionContext, resolve_color_choice};
use agent_env::shell::error::render_error;
use agent_env::shell::fs_tx::run_process_cleanups;
use agent_env::shell::prompt::sync_color;

fn main() -> ExitCode {
    // Handle dynamic shell completions before running any application logic (zero network).
    CompleteEnv::with_factory(Cli::command).complete();

    // Register SIGINT handler to restore cursor and clean temporary directories cleanly.
    let _ = ctrlc::set_handler(|| {
        let _ = console::Term::stderr().show_cursor();
        run_process_cleanups();
        std::process::exit(130);
    });

    let cli = match Cli::try_parse() {
        Ok(parsed) => parsed,
        Err(err) => {
            use clap::error::ErrorKind;
            match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    return ExitCode::SUCCESS;
                }
                _ => {
                    let clean = err
                        .to_string()
                        .trim_start_matches("error: ")
                        .trim()
                        .to_string();
                    let mut stderr = anstream::stderr();
                    let _ = writeln!(stderr, "ERROR: {clean}");
                    return ExitCode::from(2);
                }
            }
        }
    };

    if cli.version {
        let mut ctx = ExecutionContext::new(cli.json, cli.quiet, cli.no_input, false);
        let _ = features::completion::run_version(&mut ctx);
        return ExitCode::SUCCESS;
    }

    let Some(command) = cli.command else {
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        let _ = writeln!(std::io::stdout());
        return ExitCode::SUCCESS;
    };

    let color_choice = resolve_color_choice(&cli.color, cli.no_color, cli.json);
    color_choice.write_global();
    sync_color(color_choice);

    let mut ctx = ExecutionContext::new(cli.json, cli.quiet, cli.no_input, false);

    let result = match command {
        Command::Version => features::completion::run_version(&mut ctx),
        Command::BootstrapProtocol => features::completion::run_bootstrap_protocol(&mut ctx),
        Command::SelfInstall(args) => features::completion::run_self_install(&args),
        Command::Completion(args) => features::completion::run_completion(&mut ctx, &args),
        Command::Apply(args) => features::repo::run_apply(&mut ctx, &args),
        Command::Diff(args) => features::repo::run_diff(&mut ctx, &args),
        Command::Update(args) => features::repo::run_update(&mut ctx, &args),
        Command::Info(args) => features::repo::run_info(&mut ctx, &args),
        Command::Recover => features::repo::run_recover(&mut ctx),
        Command::Profile(args) => features::profile::run(&mut ctx, &args),
        Command::Specialist(args) => features::persona::run(&mut ctx, &args),
        Command::Skill(args) => features::skill::run(&mut ctx, &args),
        Command::Plugin(args) => features::plugin::run(&mut ctx, &args),
        Command::Mcp(args) => features::mcp::run(&mut ctx, &args),
        Command::Catalog(args) => features::catalog::run(&mut ctx, &args),
        Command::Machine(args) => features::machine::run(&mut ctx, &args),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let code = err.exit_code();
            if !err.is_silent() {
                let plain = !std::io::stderr().is_terminal();
                render_error(&err, code, cli.json, plain);
            }
            ExitCode::from(code)
        }
    }
}
