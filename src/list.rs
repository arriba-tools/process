//! Listing the processes that match, and who started each.

use anyhow::Result;
use serde_json::json;

use crate::choose::{Rules, Scope, is_orphan};
use crate::cli::ListArgs;
use crate::os;
use crate::output;
use crate::pause::{self, MEASURE};
use crate::session::Sessions;
use crate::tasks::{Meter, callers, id, short_line};
use crate::units::duration_text;

pub fn run(args: &ListArgs, json: bool) -> Result<()> {
    let list = os::tasks()?;
    let rules = Rules::new(&args.choose, args.above.unwrap_or(f64::NEG_INFINITY))?;
    let mut scope = Scope::new(&args.choose, &list)?;
    let mut meter = Meter::new(&list);
    std::thread::sleep(MEASURE);
    let list = os::tasks()?;
    let shares = meter.shares(&list);
    let within = scope.within(&list);
    let callers = callers(&list, std::process::id(), |t| {
        rules.full.then(|| os::cmdline(t.pid)).flatten()
    });
    let sessions = Sessions::read(&list);
    let paused = pause::paused();
    let mut found: Vec<_> = list
        .iter()
        .filter(|t| t.mine && within.contains(&id(t)) && !callers.contains(&t.pid))
        .map(|t| (t, shares.get(&t.pid).copied().unwrap_or(0.0)))
        .filter(|(t, share)| *share > rules.above && rules.matches(t))
        .collect();
    found.sort_by(|(a, x), (b, y)| y.total_cmp(x).then(b.started.cmp(&a.started)));
    if json {
        let found: Vec<_> = found
            .iter()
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
                    "orphan": sessions.of(task.pid).is_some() && is_orphan(task, &list),
                    "paused": paused.contains(&id(task)),
                    "stopped": task.stopped || paused.contains(&id(task)),
                })
            })
            .collect();
        return output::print_json(&json!({ "processes": found }));
    }
    if found.is_empty() {
        println!("No process of this user matches");
        return Ok(());
    }
    let header = ["PID", "Parent", "Age", "CPU", "Started by", "Command"];
    let mut rows = vec![header.map(str::to_string).to_vec()];
    for (task, share) in found {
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
    println!("{}", output::table(&rows));
    Ok(())
}
