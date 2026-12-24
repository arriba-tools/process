//! What the commands need to know of the processes that run: which is which, what each is called, and
//! how much CPU it uses.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::os::{self, Task};

pub const SHELLS: [&str; 10] = [
    "sh", "bash", "zsh", "dash", "ash", "ksh", "mksh", "fish", "tcsh", "csh",
];

/// A process ID with its start time, which tells it from a later process given the same ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Id {
    pub pid: u32,
    pub started: u64,
}

impl Id {
    pub fn runs(self) -> bool {
        os::started(self.pid) == Some(self.started)
    }
}

pub fn id(task: &Task) -> Id {
    Id {
        pid: task.pid,
        started: task.started,
    }
}

/// A program's name without the dash of a login shell, the extension Windows adds, or what follows a
/// colon, as in `tmux: server`.
fn plain_name(name: &str) -> String {
    let name = name.trim_start_matches('-').to_lowercase();
    let name = name.split(':').next().unwrap_or_default();
    name.strip_suffix(".exe").unwrap_or(name).to_string()
}

/// What a process may go by: its name, its program's, which a script run by itself hides, and the
/// folder of a program named for its version, as in `claude/versions/2.1.0`.
fn names(task: &Task) -> impl Iterator<Item = String> {
    let parts = task.path.as_deref().map(|path| path.rsplit(['/', '\\']));
    let mut parts = parts.into_iter().flatten();
    let program = parts.next();
    let folder = parts.next().filter(|&folder| folder == "versions");
    [Some(task.name.as_str()), program, folder.and(parts.next())]
        .into_iter()
        .flatten()
        .map(plain_name)
}

pub fn goes_by(task: &Task, known: &[&str]) -> bool {
    names(task).any(|name| known.contains(&name.as_str()))
}

/// `root` and every process below it.
pub fn descendants(list: &[Task], root: u32) -> HashSet<Id> {
    let mut children: HashMap<u32, Vec<&Task>> = HashMap::new();
    for task in list {
        children.entry(task.ppid).or_default().push(task);
    }
    let mut found: HashSet<Id> = HashSet::new();
    let mut open: Vec<&Task> = list.iter().filter(|t| t.pid == root).collect();
    while let Some(task) = open.pop() {
        if found.insert(id(task)) {
            let below = children.get(&task.pid).into_iter().flatten();
            // A process older than its parent has the ID of a parent that is gone.
            open.extend(below.filter(|child| child.started >= task.started));
        }
    }
    found
}

pub fn short_line(pid: u32, name: &str) -> String {
    shorten(&os::cmdline(pid).unwrap_or_else(|| name.to_string()))
}

/// A command line on one line, without the program's folder, and with its middle left out when it is
/// longer than 100 characters. Its end often says which script or file it is about.
pub fn shorten(line: &str) -> String {
    const ENDS: usize = 50;
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let program = line.split(' ').next().unwrap_or_default();
    let folder = program.rfind('/').map_or(0, |at| at + 1);
    let chars: Vec<char> = line[folder..].chars().collect();
    if chars.len() <= 2 * ENDS {
        return chars.into_iter().collect();
    }
    let (start, end) = (&chars[..ENDS], &chars[chars.len() - ENDS + 1..]);
    start.iter().chain(&['…']).chain(end).collect()
}

/// Measures CPU use from the time processes have used at two readings.
pub struct Meter {
    last: HashMap<Id, Duration>,
    read: Instant,
}

impl Meter {
    pub fn new(list: &[Task]) -> Meter {
        let mut meter = Meter {
            last: HashMap::new(),
            read: Instant::now(),
        };
        meter.shares(list);
        meter
    }

    /// The share of one CPU each process used since the last reading.
    pub fn shares(&mut self, list: &[Task]) -> HashMap<u32, f64> {
        let now = Instant::now();
        let passed = (now - self.read).as_secs_f64().max(0.001);
        self.read = now;
        let last = std::mem::take(&mut self.last);
        list.iter()
            .map(|task| {
                self.last.insert(id(task), task.cpu);
                let before = last.get(&id(task)).copied().unwrap_or_default();
                let used = task.cpu.saturating_sub(before).as_secs_f64();
                (task.pid, used / passed * 100.0)
            })
            .collect()
    }
}

/// The time CPU use is measured over.
pub const MEASURE: Duration = Duration::from_secs(1);

/// A command line that calls process-arriba or wait-arriba. The command after the name tells a call
/// from a path such as /src/process-arriba/bench.py.
const CALL: &str = concat!(
    r#"(process-arriba(\.exe)?['"]?\s+(--json\s+)?['"]?(list|kill|pause|resume|status|upgrade)"#,
    r#"|wait-arriba(\.exe)?['"]?\s+(--json\s+)?['"]?"#,
    r#"(log|file|pid|proc|unit|docker|http|cores|idle|cpu|mem|disk))\b"#
);

/// A process and those above it.
fn lineage(list: &[Task], mut pid: u32) -> HashSet<u32> {
    let mut found = HashSet::new();
    while pid != 0 && found.insert(pid) {
        pid = list.iter().find(|t| t.pid == pid).map_or(0, |t| t.ppid);
    }
    found
}

/// The processes that can match only because something calls process-arriba: `me` and those above it,
/// every other process-arriba, and the shells whose command lines, read with `line`, hold the call.
/// The same goes for wait-arriba unless `waits` count.
pub fn callers(
    list: &[Task],
    me: u32,
    waits: bool,
    line: impl Fn(&Task) -> Option<String>,
) -> HashSet<u32> {
    let call = Regex::new(CALL).expect("a valid pattern");
    let mut found = lineage(list, me);
    let shells: Vec<(&Task, String)> = list
        .iter()
        .filter(|t| goes_by(t, &SHELLS))
        .filter_map(|t| Some((t, line(t).filter(|line| call.is_match(line))?)))
        .collect();
    let tools: &[&str] = match waits {
        true => &["process-arriba"],
        false => &["process-arriba", "wait-arriba"],
    };
    for other in list.iter().filter(|t| goes_by(t, tools)) {
        found.insert(other.pid);
        let above = lineage(list, other.pid);
        found.extend(shells.iter().map(|s| s.0.pid).filter(|p| above.contains(p)));
    }
    // A subshell, such as one side of a pipe, keeps the command line of the shell it split from.
    loop {
        let forks: Vec<u32> = shells
            .iter()
            .filter(|(fork, _)| !found.contains(&fork.pid) && found.contains(&fork.ppid))
            .filter(|(fork, text)| shells.iter().any(|(t, l)| t.pid == fork.ppid && l == text))
            .map(|(fork, _)| fork.pid)
            .collect();
        if forks.is_empty() {
            return found;
        }
        found.extend(forks);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn task(pid: u32, ppid: u32, name: &str) -> Task {
        Task {
            pid,
            ppid,
            name: name.to_string(),
            started: u64::from(pid),
            cpu: Duration::ZERO,
            mine: true,
            stopped: false,
            bound: false,
            path: Some(format!("/home/me/bin/{name}")),
        }
    }

    #[test]
    fn a_call_matches_neither_itself_nor_the_shells_that_hold_it() {
        let call = "zsh -c 'process-arriba list --full train | head'";
        let lines = HashMap::from([
            (3, call),
            (4, call),
            (
                6,
                "bash -c 'x=1; process-arriba pause --full train -- ./bench'",
            ),
            (8, "sh /src/process-arriba/train.sh"),
            (9, "zsh -c 'process-arriba list --full train'"),
        ]);
        let list = [
            task(2, 1, "claude"),
            task(3, 2, "zsh"),
            task(4, 3, "zsh"),
            task(6, 1, "bash"),
            task(7, 6, "process-arriba"),
            task(8, 1, "sh"),
            // Holds a call that has ended, as a shell running another command after it does.
            task(9, 1, "zsh"),
            task(10, 3, "process-arriba"),
        ];
        let mut found: Vec<u32> = callers(&list, 10, true, |t| {
            lines.get(&t.pid).map(|l| l.to_string())
        })
        .into_iter()
        .collect();
        found.sort();
        assert_eq!(found, [1, 2, 3, 4, 6, 7, 10]);
    }

    #[test]
    fn a_wait_for_a_process_does_not_match_as_that_process() {
        let list = [
            task(5, 1, "zsh"),
            task(6, 5, "wait-arriba"),
            task(10, 1, "process-arriba"),
        ];
        let line = |_: &Task| Some("zsh -c 'wait-arriba proc --full train'".to_string());
        assert!(!callers(&list, 10, true, line).contains(&6));
        let without = callers(&list, 10, false, line);
        assert!(without.contains(&5) && without.contains(&6));
    }

    #[test]
    fn a_long_command_line_keeps_both_ends() {
        assert_eq!(
            shorten("/usr/bin/python3  -u\n/x/a.py"),
            "python3 -u /x/a.py"
        );
        let long = shorten(&format!("/bin/bash /{}/job.sh", "é".repeat(200)));
        assert_eq!(long.chars().count(), 100);
        assert!(
            long.starts_with("bash /é") && long.ends_with("é/job.sh"),
            "{long}"
        );
        assert_eq!(shorten(""), "");
    }
}
