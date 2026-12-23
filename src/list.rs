//! Listing the processes that match, and who started each.

use anyhow::Result;
use serde_json::json;

use crate::choose::{Search, is_orphan};
use crate::cli::ListArgs;
use crate::os;
use crate::output;
use crate::pause;
use crate::tasks::{id, short_line};
use crate::units::duration_text;

pub fn run(args: &ListArgs, json: bool) -> Result<()> {
    let mut search = Search::new(&args.choose, args.above, &os::tasks()?)?;
    let found = search.look(true)?;
    let sessions = &found.sessions;
    let paused = pause::paused();
    if json {
        let processes: Vec<_> = found
            .tasks()
            .map(|(task, share)| {
                json!({
                    "pid": task.pid,
                    "parent": task.ppid,
                    "name": task.name,
                    "command": os::cmdline(task.pid),
                    "age_seconds": os::age(task.started).as_secs(),
                    "cpu_percent": (share * 10.0).round() / 10.0,
                    "session": sessions.of(task.pid),
                    "session_name": sessions.name_of(task.pid),
                    "mine": sessions.is_current(task.pid),
                    "orphan": sessions.of(task.pid).is_some() && is_orphan(task, &found.list),
                    "paused": paused.contains(&id(task)),
                    "stopped": task.stopped || paused.contains(&id(task)),
                })
            })
            .collect();
        return output::print_json(&json!({ "processes": processes }));
    }
    let header = ["PID", "Parent", "Age", "CPU", "Started by", "Command"];
    let mut rows = vec![header.map(str::to_string).to_vec()];
    for (task, share) in found.tasks() {
        rows.push(vec![
            task.pid.to_string(),
            task.ppid.to_string(),
            duration_text(os::age(task.started)),
            match (paused.contains(&id(task)), task.stopped) {
                (true, _) => "paused".to_string(),
                (_, true) => "stopped".to_string(),
                _ => format!("{share:.0}%"),
            },
            sessions.describe(task.pid),
            short_line(task.pid, &task.name),
        ]);
    }
    match rows.len() {
        1 => println!("No process of this user matches"),
        _ => println!("{}", output::table(&rows)),
    }
    Ok(())
}
