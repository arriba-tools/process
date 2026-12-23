use clap::{Args, Parser, Subcommand};
use std::time::Duration;

use crate::units;

#[derive(Parser)]
#[command(
    name = "process-arriba",
    about = "Pause the jobs that keep a machine busy while a command runs, without losing any",
    version,
    after_help = EXIT_STATUS
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Print a guide for AI agents, or the bundled skills with `list`, `show ID`, or `export ID`
    #[arg(long, num_args = 0..=2, value_names = ["REQUEST", "ID"])]
    pub skill: Option<Vec<String>>,

    /// Print machine-readable JSON
    #[arg(long, global = true)]
    pub json: bool,
}

/// What each exit status means, after the top-level help since scripts branch on it.
const EXIT_STATUS: &str = "\
Exit status:
  0  Done
  1  process-arriba failed
  2  Bad arguments

A pause ends with the status of the command after --.";

#[derive(Subcommand)]
pub enum Command {
    /// Pause this user's busy jobs while a command runs, then resume them
    Pause(PauseArgs),
    /// Resume the jobs a pause stopped, to end it early or after it was killed
    Resume(ResumeArgs),
    /// Replace process-arriba with its latest release, then export the installed skills again
    Upgrade(UpgradeArgs),
}

#[derive(Args)]
pub struct PauseArgs {
    /// Regular expression a job's name must match, or its command line with --full. Every busy job
    /// unless given
    pub pattern: Option<String>,

    /// Leave jobs matching this running
    #[arg(long, value_name = "PATTERN")]
    pub except: Vec<String>,

    /// Match patterns against whole command lines, not only names
    #[arg(long)]
    pub full: bool,

    /// Pause only jobs using more than this share of one CPU
    #[arg(long, value_name = "PERCENT", default_value = "20%", value_parser = units::percent)]
    pub above: f64,

    /// Resume the jobs after this long even if the command still runs
    #[arg(long, value_name = "DURATION", default_value = "2h", value_parser = units::duration)]
    pub at_most: Duration,

    /// Print the jobs a pause would stop, and stop none
    #[arg(long)]
    pub dry_run: bool,

    /// The command to run while the jobs are paused, whose status becomes process-arriba's
    #[arg(
        last = true,
        value_name = "COMMAND",
        required_unless_present = "dry_run"
    )]
    pub command: Vec<String>,
}

#[derive(Args)]
pub struct ResumeArgs {
    /// Resume them once the pause that stopped them dies
    #[arg(long, hide = true)]
    pub watch: bool,
}

#[derive(Args)]
pub struct UpgradeArgs {
    /// Only report whether a newer release is out
    #[arg(long)]
    pub check: bool,
}
