mod choose;
mod cli;
mod hook;
mod kill;
mod list;
mod os;
mod output;
mod pause;
mod session;
mod skill;
mod tasks;
mod units;
mod upgrade;

use anyhow::Result;
use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use std::ffi::OsString;
use std::process::ExitCode;

use cli::{Cli, Command};

/// What a command line asks for.
enum Asked {
    Command(Box<Cli>),
    /// The words after `--skill`, and whether `--json` came with them.
    Skill(Vec<String>, bool),
}

/// Parse a command line, on which `--skill` stands in for the command.
fn parse(argv: impl IntoIterator<Item = OsString>) -> Result<Asked, clap::Error> {
    let argv: Vec<OsString> = argv.into_iter().collect();
    match Cli::try_parse_from(&argv) {
        Ok(cli) if cli.skill.is_none() => Ok(Asked::Command(Box::new(cli))),
        Ok(_) => Err(Cli::command().error(
            ErrorKind::ArgumentConflict,
            "--skill cannot be used with a command",
        )),
        // Clap requires a command, so --skill is read from a parse that requires none.
        Err(e) if e.kind() == ErrorKind::MissingSubcommand => {
            let lenient = Cli::command().subcommand_required(false);
            match lenient.try_get_matches_from(&argv) {
                Ok(found) if found.contains_id("skill") => {
                    let request = found.get_many::<String>("skill");
                    Ok(Asked::Skill(
                        request.unwrap_or_default().cloned().collect(),
                        found.get_flag("json"),
                    ))
                }
                _ => Err(e),
            }
        }
        Err(e) => Err(e),
    }
}

fn main() -> ExitCode {
    // Exit quietly when stdout closes early, as when piped into head, instead of panicking.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    let result = match parse(std::env::args_os()) {
        Ok(Asked::Command(cli)) => run(*cli),
        Ok(Asked::Skill(request, json)) => skill::run(&request, json).map(|()| ExitCode::SUCCESS),
        Err(e) => e.exit(),
    };
    result.unwrap_or_else(|e| {
        eprintln!("error: {e:#}");
        ExitCode::FAILURE
    })
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Pause(args) => pause::run(&args, cli.json),
        Command::List(args) => list::run(&args, cli.json).map(|()| ExitCode::SUCCESS),
        Command::Kill(args) if !args.choose.names_some() => Cli::command()
            .error(
                ErrorKind::MissingRequiredArgument,
                "kill needs a PATTERN, --pid, --under, --children, or --orphans",
            )
            .exit(),
        Command::Kill(args) => kill::run(&args, cli.json),
        Command::Hook => hook::run().map(|()| ExitCode::SUCCESS),
        Command::Status => pause::status(cli.json).map(|()| ExitCode::SUCCESS),
        Command::Resume(args) => pause::resume(&args, cli.json).map(|()| ExitCode::SUCCESS),
        Command::Upgrade(args) => upgrade::run(&args, cli.json).map(|()| ExitCode::SUCCESS),
    }
}

fn failed_to_run(program: &str, error: &std::io::Error) -> ExitCode {
    eprintln!("error: Failed to run {program}: {error}");
    // The statuses a shell gives a command it cannot find or cannot run.
    match error.kind() {
        std::io::ErrorKind::NotFound => ExitCode::from(127),
        _ => ExitCode::from(126),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_skill_request_stands_in_for_the_command() {
        let parse = |line: &str| parse(line.split(' ').map(OsString::from));
        assert!(matches!(
            parse("process-arriba --skill list --json"),
            Ok(Asked::Skill(words, true)) if words == ["list"]
        ));
        assert!(parse("process-arriba resume --skill").is_err());
        assert!(parse("process-arriba").is_err());
    }
}
