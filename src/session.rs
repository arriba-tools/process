//! Which Claude session started a process.
//!
//! Claude Code gives every command it runs its session's ID in the environment, which a process passes
//! on to those it starts and keeps when its parent ends. It also keeps a file for each session that
//! runs, with the session's name.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::os::{self, SESSION_VAR, Task};
use crate::tasks::{SHELLS, goes_by};

/// The part of a session's file that is read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    session_id: String,
    name: Option<String>,
}

fn read_file(pid: u32) -> Option<File> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let folder = var("CLAUDE_CONFIG_DIR").map(PathBuf::from).or_else(|| {
        let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
        Some(PathBuf::from(home).join(".claude"))
    })?;
    let bytes = std::fs::read(folder.join("sessions").join(format!("{pid}.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[derive(Default)]
pub struct Sessions {
    by_pid: HashMap<u32, String>,
    /// The session each Claude runs, rather than the one it was started from.
    claudes: HashMap<u32, String>,
    names: HashMap<String, String>,
}

impl Sessions {
    /// The ID of the session this process runs in.
    pub fn current() -> Option<String> {
        std::env::var(SESSION_VAR).ok().filter(|id| !id.is_empty())
    }

    pub fn read(list: &[Task]) -> Sessions {
        let mine = || list.iter().filter(|task| task.mine);
        let env = mine().filter_map(|t| Some((t.pid, os::session(t.pid)?)));
        let mut names = HashMap::new();
        let mut claudes = HashMap::new();
        for claude in mine().filter(|t| goes_by(t, &["claude", "node"])) {
            if let Some(file) = read_file(claude.pid) {
                names.extend(file.name.map(|name| (file.session_id.clone(), name)));
                claudes.insert(claude.pid, file.session_id);
            }
        }
        Sessions {
            by_pid: trace(list, env.collect(), &claudes),
            claudes,
            names,
        }
    }

    pub fn of(&self, pid: u32) -> Option<&str> {
        self.by_pid.get(&pid).map(String::as_str)
    }

    pub fn name_of(&self, pid: u32) -> Option<&str> {
        self.names.get(self.of(pid)?).map(String::as_str)
    }

    /// The session a Claude runs, or None for any other process.
    pub fn held_by(&self, pid: u32) -> Option<&str> {
        self.claudes.get(&pid).map(String::as_str)
    }

    pub fn is_current(&self, pid: u32) -> bool {
        self.of(pid).is_some() && self.of(pid) == Self::current().as_deref()
    }

    pub fn describe(&self, pid: u32) -> String {
        match self.of(pid) {
            None => "no known session".to_string(),
            Some(_) if self.is_current(pid) => "this session".to_string(),
            Some(id) => self.name(id),
        }
    }

    pub fn name(&self, id: &str) -> String {
        match self.names.get(id) {
            Some(name) => name.clone(),
            None => format!("session {}", id.get(..8).unwrap_or(id)),
        }
    }
}

/// The session of each process: the one named by its own environment or by the nearest above it, up to
/// the nearest Claude. That Claude's own session counts instead when nothing is named below it, or
/// only the session the Claude was itself started from.
fn trace(
    list: &[Task],
    mut env: HashMap<u32, String>,
    claudes: &HashMap<u32, String>,
) -> HashMap<u32, String> {
    let by_pid: HashMap<u32, &Task> = list.iter().map(|t| (t.pid, t)).collect();
    // A process older than its parent has the ID of a parent that is gone.
    let parent = |task: &Task| {
        let parent = by_pid.get(&task.ppid).copied();
        parent.filter(|p| p.pid != task.pid && p.started <= task.started)
    };
    // macOS hides the environment of its own programs. A shell that has none to show was given what
    // its children show.
    loop {
        let shown: Vec<(u32, String)> = list
            .iter()
            .filter_map(|t| Some((parent(t)?, env.get(&t.pid)?)))
            .filter(|(shell, _)| goes_by(shell, &SHELLS) && !env.contains_key(&shell.pid))
            .map(|(shell, id)| (shell.pid, id.clone()))
            .collect();
        if shown.is_empty() {
            break;
        }
        env.extend(shown);
    }
    let find = |task: &Task| {
        let mut nearest = env.get(&task.pid);
        let mut seen = HashSet::from([task.pid]);
        let mut at = parent(task);
        while let Some(above) = at.filter(|t| seen.insert(t.pid)) {
            if let Some(id) = claudes.get(&above.pid) {
                let passed_on = nearest.is_none_or(|named| env.get(&above.pid) == Some(named));
                return if passed_on { Some(id) } else { nearest }.cloned();
            }
            nearest = nearest.or_else(|| env.get(&above.pid));
            at = parent(above);
        }
        nearest.cloned()
    };
    list.iter()
        .filter_map(|t| Some((t.pid, find(t)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::tests::task;

    fn ids(pairs: &[(u32, &str)]) -> HashMap<u32, String> {
        pairs
            .iter()
            .map(|&(pid, id)| (pid, id.to_string()))
            .collect()
    }

    #[test]
    fn an_environment_that_a_claude_was_started_with_does_not_name_what_it_starts() {
        let list = [
            task(2, 1, "claude"),
            task(3, 2, "zsh"),
            task(4, 3, "claude"),
            task(5, 4, "node"),
            task(6, 4, "zsh"),
            task(7, 6, "sleep"),
        ];
        let env = ids(&[(3, "outer"), (4, "outer"), (5, "outer"), (6, "set")]);
        let of = trace(&list, env, &ids(&[(2, "outer"), (4, "inner")]));
        let known = [
            (3, "outer"),
            (4, "outer"),
            (5, "inner"),
            (6, "set"),
            (7, "set"),
        ];
        assert_eq!(of, ids(&known));
    }

    #[test]
    fn a_detached_process_keeps_the_session_of_its_environment() {
        let list = [
            task(5, 1, "python3"),
            task(6, 5, "sleep"),
            task(7, 1, "sleep"),
        ];
        let of = trace(&list, ids(&[(5, "a")]), &HashMap::new());
        assert_eq!(of, ids(&[(5, "a"), (6, "a")]));
    }

    #[test]
    fn a_shell_without_an_environment_to_show_has_the_session_of_its_child() {
        let list = [
            task(4, 1, "sh"),
            task(5, 4, "sh"),
            task(6, 5, "python3"),
            task(7, 1, "launcher"),
            task(8, 7, "python3"),
        ];
        let of = trace(&list, ids(&[(6, "a"), (8, "b")]), &HashMap::new());
        assert_eq!(of, ids(&[(4, "a"), (5, "a"), (6, "a"), (8, "b")]));
    }
}
