//! Ending processes, but only those this session started.

use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crate::choose::{Found, Search};
use crate::cli::KillArgs;
use crate::os::{self, PidWatch, Task};
use crate::output;
use crate::session::Sessions;
use crate::tasks::{Id, descendants, id, shorten};

/// The exit status when no process was ended, since none of them may be or they are too many.
const REFUSED: u8 = 3;

/// The time a process gets to go once it is ended by force.
const SETTLE: Duration = Duration::from_secs(2);

/// A process chosen, described while it still runs.
struct Target {
    id: Id,
    name: String,
    line: String,
    /// Why it is left running, if it is.
    spared: Option<String>,
    forced: bool,
}

impl Target {
    fn new(task: &Task, spared: Option<String>) -> Target {
        Target {
            id: id(task),
            name: task.name.clone(),
            line: os::cmdline(task.pid).unwrap_or_else(|| task.name.clone()),
            spared,
            forced: false,
        }
    }

    fn json(&self) -> Value {
        json!({ "pid": self.id.pid, "name": self.name, "command": self.line, "why": self.spared, "forced": self.forced })
    }
}

/// Why a process is not this session's to end. `current` is the session, if this runs in one.
fn spare(task: &Task, list: &[Task], sessions: &Sessions, current: Option<&str>) -> Option<String> {
    let starter = sessions.of(task.pid);
    if starter.is_none() || starter != current {
        return Some(format!("started by {}", sessions.describe(task.pid)));
    }
    // Ending a terminal multiplexer or another Claude ends what it holds as well.
    let below = descendants(list, task.pid);
    list.iter()
        .filter(|t| below.contains(&id(t)))
        .find_map(|t| {
            let held = sessions.held_by(t.pid).or_else(|| sessions.of(t.pid))?;
            (Some(held) != current).then(|| format!("holds the work of {}", sessions.name(held)))
        })
}

/// The processes to end, the outermost first, so that a script does not go on to its next step.
fn targets(found: &Found, any: bool) -> Vec<Target> {
    let current = Sessions::current();
    let mut tasks: Vec<&Task> = found.tasks().map(|(task, _)| task).collect();
    tasks.sort_by_key(|t| (t.started, t.pid));
    let spare = |t: &Task| spare(t, &found.list, &found.sessions, current.as_deref());
    tasks
        .into_iter()
        .map(|t| Target::new(t, if any { None } else { spare(t) }))
        .collect()
}

/// Sleep until every one of these has ended or `limit` has passed.
fn wait(ids: &[Id], limit: Duration) -> Result<()> {
    let start = Instant::now();
    let pids: Vec<u32> = ids.iter().map(|id| id.pid).collect();
    let mut watch = PidWatch::new(&pids)?;
    while ids.iter().any(|id| id.runs()) {
        let Some(left) = limit.checked_sub(start.elapsed()) else {
            break;
        };
        // Short enough to notice the end of one that cannot be watched.
        watch.wait(left.min(Duration::from_millis(200)))?;
    }
    Ok(())
}

pub fn run(args: &KillArgs, json: bool) -> Result<ExitCode> {
    let mut search = Search::new(&args.choose, args.above, &os::tasks()?)?;
    let found = search.look(false)?;
    let (spared, mut chosen): (Vec<Target>, Vec<Target>) = targets(&found, args.any)
        .into_iter()
        .partition(|target| target.spared.is_some());
    if chosen.len() > args.limit {
        if json {
            output::print_json(&json!({
                "refused": format!("{} processes match, more than --limit {}", chosen.len(), args.limit),
                "matched": chosen.iter().map(Target::json).collect::<Vec<_>>(),
                "left": spared.iter().map(Target::json).collect::<Vec<_>>(),
            }))?;
        } else {
            print("These match", &chosen, |_| String::new());
            println!(
                "None was ended, since {0} is more than --limit {1}. Pass --limit {0} if all of them should end",
                chosen.len(),
                args.limit
            );
        }
        return Ok(ExitCode::from(REFUSED));
    }
    if args.dry_run {
        report(&[], &chosen, &spared, &[], json, "Would end")?;
        return Ok(ExitCode::SUCCESS);
    }

    let ids: Vec<Id> = chosen.iter().map(|target| target.id).collect();
    let below: Vec<&Task> = found
        .list
        .iter()
        .filter(|t| !ids.contains(&id(t)))
        .filter(|t| ids.iter().any(|root| root.pid == t.ppid))
        .collect();
    let running = |ids: &[Id]| -> Vec<Id> { ids.iter().copied().filter(|id| id.runs()).collect() };
    for id in running(&ids) {
        // One that cannot be asked is still running below, and is ended by force or reported there.
        let _ = os::ask_to_end(id.pid);
    }
    wait(&ids, args.grace)?;
    let stubborn: HashSet<Id> = running(&ids).into_iter().collect();
    for target in chosen.iter_mut().filter(|t| stubborn.contains(&t.id)) {
        target.forced = true;
        let _ = os::force_to_end(target.id.pid);
    }
    wait(&ids, SETTLE)?;

    let (failed, ended): (Vec<Target>, Vec<Target>) =
        chosen.into_iter().partition(|target| target.id.runs());
    let orphaned: Vec<Target> = below
        .into_iter()
        .filter(|t| id(t).runs())
        .map(|t| Target::new(t, None))
        .collect();
    report(&failed, &ended, &spared, &orphaned, json, "Ended")?;
    Ok(
        match (failed.is_empty(), ended.is_empty() && !spared.is_empty()) {
            (false, _) => ExitCode::FAILURE,
            (_, true) => ExitCode::from(REFUSED),
            _ => ExitCode::SUCCESS,
        },
    )
}

fn print(title: &str, targets: &[Target], note: impl Fn(&Target) -> String) {
    if !targets.is_empty() {
        println!("{title}:");
    }
    for target in targets {
        println!(
            "  {} {}{}",
            target.id.pid,
            shorten(&target.line),
            note(target)
        );
    }
}

fn report(
    failed: &[Target],
    ended: &[Target],
    spared: &[Target],
    orphaned: &[Target],
    json: bool,
    done: &str,
) -> Result<()> {
    if json {
        let list = |targets: &[Target]| targets.iter().map(Target::json).collect::<Vec<_>>();
        return output::print_json(&json!({
            "ended": list(ended),
            "failed": list(failed),
            "left": list(spared),
            "orphaned": list(orphaned),
        }));
    }
    if [failed, ended, spared].iter().all(|list| list.is_empty()) {
        println!("No process of this user matches");
    }
    print(done, ended, |t| match t.forced {
        true => ", by force".to_string(),
        false => String::new(),
    });
    print("Failed to end", failed, |_| String::new());
    print("Left running", spared, |t| {
        format!(", {}", t.spared.as_deref().unwrap_or_default())
    });
    print(
        "Still running without the process that started it, which --tree would have ended too",
        orphaned,
        |_| String::new(),
    );
    Ok(())
}
