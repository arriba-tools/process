use clap::{Args, Parser, Subcommand};
use std::time::Duration;

use crate::units;

#[derive(Parser)]
#[command(
    name = "process-arriba",
    about = "List processes with who started each, end only your own, and pause a machine's busy jobs",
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
  1  process-arriba failed, or kill could not end something
  2  Bad arguments
  3  kill ended nothing, since it is not this session's or too many match

A pause ends with the status of the command after --.";

#[derive(Subcommand)]
pub enum Command {
    /// List processes, with the Claude session that started each
    List(ListArgs),
    /// End processes this session started, first by asking and then by force
    Kill(KillArgs),
    /// Pause this user's busy jobs while a command runs, then resume them
    Pause(PauseArgs),
    /// Resume the jobs a pause stopped, to end it early or after it was killed
    Resume(ResumeArgs),
    /// Print which processes are paused now, by whom, and for how long at most
    Status,
    /// Read a Claude Code tool call, and turn down pkill, killall, and kill -STOP
    Hook,
    /// Replace process-arriba with its latest release, then export the installed skills again
    Upgrade(UpgradeArgs),
}

const CHOOSING: &str = "Choosing processes";

/// The options that choose processes, the same for every command. Each one narrows the choice.
#[derive(Args)]
#[command(next_help_heading = CHOOSING)]
pub struct ChooseArgs {
    /// Regular expression a process's name must match, or its command line with --full
    #[arg(help_heading = None)]
    pub pattern: Option<String>,

    /// Leave out processes matching this
    #[arg(long, value_name = "PATTERN")]
    pub except: Vec<String>,

    /// Match patterns against whole command lines, not only names
    #[arg(long)]
    pub full: bool,

    /// Only what this Claude session started
    #[arg(long)]
    pub mine: bool,

    /// Only the process with this ID. Can be given more than once
    #[arg(long, value_name = "PID")]
    pub pid: Vec<u32>,

    /// Add everything below each process chosen
    #[arg(long)]
    pub tree: bool,

    /// Only this process and everything below it
    #[arg(long, value_name = "PID", conflicts_with = "children")]
    pub under: Option<u32>,

    /// Stop this many levels below --under: 1 for its children, 2 for its grandchildren
    #[arg(long, value_name = "N", requires = "under")]
    pub depth: Option<usize>,

    /// Only the direct children of this process
    #[arg(long, value_name = "PID")]
    pub children: Option<u32>,

    /// Only what a Claude session started and whose parent has ended since
    #[arg(long)]
    pub orphans: bool,

    /// Only processes that started longer ago than this
    #[arg(long, value_name = "DURATION", value_parser = units::duration)]
    pub older_than: Option<Duration>,
}

impl ChooseArgs {
    /// Whether these say which processes are meant, rather than only narrow every process down.
    pub fn names_some(&self) -> bool {
        self.pattern.is_some()
            || !self.pid.is_empty()
            || self.under.is_some()
            || self.children.is_some()
            || self.orphans
    }
}

#[derive(Args)]
pub struct ListArgs {
    /// Only processes using more than this share of one CPU
    #[arg(long, value_name = "PERCENT", value_parser = units::percent, help_heading = CHOOSING)]
    pub above: Option<f64>,

    #[command(flatten)]
    pub choose: ChooseArgs,
}

#[derive(Args)]
#[command(after_help = "Exit status:
  0  Everything that matches and is this session's has ended, or nothing matches
  1  Something could not be ended
  3  Nothing was ended, since it is not this session's or more than --limit match")]
pub struct KillArgs {
    /// Refuse to end any when more than this many match
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub limit: usize,

    /// Time a process gets to end by itself before it is ended by force
    #[arg(long, value_name = "DURATION", default_value = "10s", value_parser = units::duration)]
    pub grace: Duration,

    /// Also end what other sessions, or no known session, started
    #[arg(long, conflicts_with = "mine")]
    pub any: bool,

    /// Print what would end, and end none
    #[arg(long)]
    pub dry_run: bool,

    /// Only processes using more than this share of one CPU
    #[arg(long, value_name = "PERCENT", value_parser = units::percent, help_heading = CHOOSING)]
    pub above: Option<f64>,

    #[command(flatten)]
    pub choose: ChooseArgs,
}

#[derive(Args)]
pub struct PauseArgs {
    /// Pause only jobs using more than this share of one CPU
    #[arg(
        long,
        value_name = "PERCENT",
        default_value = "20%",
        value_parser = units::percent,
        help_heading = CHOOSING
    )]
    pub above: f64,

    /// Resume the jobs after this long even if the command still runs
    #[arg(long, value_name = "DURATION", default_value = "2h", value_parser = units::duration)]
    pub at_most: Duration,

    /// Also pause young jobs, and those that turn busy while the command runs
    #[arg(long)]
    pub new_jobs: bool,

    /// Print the jobs a pause would stop, and stop none
    #[arg(long)]
    pub dry_run: bool,

    #[command(flatten)]
    pub choose: ChooseArgs,

    /// The command to run while the jobs are paused, whose status becomes process-arriba's
    #[arg(
        last = true,
        value_name = "COMMAND",
        help_heading = None,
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
