//! Choosing processes, the same way for every command.

use anyhow::{Context, Result};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::cli::ChooseArgs;
use crate::os::{self, Task};
use crate::session::Sessions;
use crate::tasks::{Id, id};

/// Which processes a command is about, by what they are called and how busy they are.
pub struct Rules {
    pub pattern: Option<Regex>,
    pub except: Vec<Regex>,
    pub full: bool,
    pub above: f64,
}

impl Rules {
    pub fn new(args: &ChooseArgs, above: f64) -> Result<Rules> {
        let regex =
            |text: &String| Regex::new(text).with_context(|| format!("{text} is not a pattern"));
        Ok(Rules {
            pattern: args.pattern.as_ref().map(regex).transpose()?,
            except: args.except.iter().map(regex).collect::<Result<_>>()?,
            full: args.full,
            above,
        })
    }

    fn text(&self, task: &Task) -> String {
        let line = self.full.then(|| os::cmdline(task.pid)).flatten();
        line.unwrap_or_else(|| task.name.clone())
    }

    pub fn excepts(&self, task: &Task) -> bool {
        !self.except.is_empty() && {
            let text = self.text(task);
            self.except.iter().any(|pattern| pattern.is_match(&text))
        }
    }

    /// Whether the patterns choose a process.
    pub fn matches(&self, task: &Task) -> bool {
        let pattern = self.pattern.as_ref();
        pattern.is_none_or(|pattern| pattern.is_match(&self.text(task))) && !self.excepts(task)
    }
}

/// Which processes a command is about, by where they came from and when.
pub struct Scope {
    /// The session whose processes count.
    mine: Option<String>,
    orphans: bool,
    older_than: Duration,
    tree: Option<Tree>,
}

impl Scope {
    pub fn new(args: &ChooseArgs, list: &[Task]) -> Result<Scope> {
        let mine = match args.mine {
            true => Some(
                Sessions::current()
                    .context("--mine works only in a Claude session, and this is not one")?,
            ),
            false => None,
        };
        let tree = match (args.under, args.children) {
            (Some(pid), _) => Some(Tree::new(list, pid, args.depth, true)?),
            (_, Some(pid)) => Some(Tree::new(list, pid, Some(1), false)?),
            _ => None,
        };
        Ok(Scope {
            mine,
            orphans: args.orphans,
            older_than: args.older_than.unwrap_or_default(),
            tree,
        })
    }

    pub fn within(&mut self, list: &[Task]) -> HashSet<Id> {
        if let Some(tree) = &mut self.tree {
            tree.grow(list);
        }
        let needs_sessions = self.mine.is_some() || self.orphans;
        let sessions = needs_sessions.then(|| Sessions::read(list));
        let session = |task: &Task| sessions.as_ref()?.of(task.pid);
        list.iter()
            .filter(|t| self.tree.as_ref().is_none_or(|tree| tree.holds(id(t))))
            .filter(|t| self.mine.is_none() || session(t) == self.mine.as_deref())
            .filter(|t| !self.orphans || session(t).is_some() && is_orphan(t, list))
            .filter(|t| self.older_than.is_zero() || os::age(t.started) > self.older_than)
            .map(id)
            .collect()
    }
}

/// Whether the process that started this one has ended. Unix then hands it to the first process or to
/// the user's systemd, while Windows leaves it the ID of a parent that is gone.
pub fn is_orphan(task: &Task, list: &[Task]) -> bool {
    match list.iter().find(|t| t.pid == task.ppid) {
        Some(parent) => {
            parent.pid == 1 || parent.name == "systemd" || parent.started > task.started
        }
        None => true,
    }
}

/// A process and those below it, each with how many levels down it is.
struct Tree {
    root: Id,
    levels: HashMap<Id, usize>,
    depth: Option<usize>,
    with_root: bool,
}

impl Tree {
    fn new(list: &[Task], pid: u32, depth: Option<usize>, with_root: bool) -> Result<Tree> {
        let root = list.iter().find(|t| t.pid == pid).map(id);
        let root = root.with_context(|| format!("No process {pid}"))?;
        Ok(Tree {
            root,
            levels: HashMap::from([(root, 0)]),
            depth,
            with_root,
        })
    }

    /// Add what has started below since the last list. A process found once stays, even when the ones
    /// between it and the root have ended.
    fn grow(&mut self, list: &[Task]) {
        let mut children: HashMap<u32, Vec<&Task>> = HashMap::new();
        for task in list {
            children.entry(task.ppid).or_default().push(task);
        }
        let mut open: Vec<Id> = list.iter().map(id).collect();
        open.retain(|id| self.levels.contains_key(id));
        while let Some(parent) = open.pop() {
            let level = self.levels[&parent] + 1;
            if self.depth.is_some_and(|depth| level > depth) {
                continue;
            }
            for child in children.get(&parent.pid).into_iter().flatten() {
                // A process older than its parent has the ID of a parent that is gone.
                let child = id(child);
                if child.started >= parent.started && !self.levels.contains_key(&child) {
                    self.levels.insert(child, level);
                    open.push(child);
                }
            }
        }
    }

    fn holds(&self, id: Id) -> bool {
        self.levels.contains_key(&id) && (self.with_root || id != self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::tests::task;

    fn held(tree: &mut Tree, list: &[Task]) -> Vec<u32> {
        tree.grow(list);
        let held = list.iter().filter(|t| tree.holds(id(t)));
        held.map(|t| t.pid).collect()
    }

    #[test]
    fn a_tree_ends_at_its_depth() {
        let list = [
            task(5, 1, "make"),
            task(6, 5, "sh"),
            task(7, 6, "cc"),
            task(8, 7, "as"),
            task(9, 1, "other"),
        ];
        let held =
            |depth, with_root| held(&mut Tree::new(&list, 5, depth, with_root).unwrap(), &list);
        assert_eq!(held(None, true), [5, 6, 7, 8]);
        assert_eq!(held(Some(2), true), [5, 6, 7]);
        assert_eq!(held(Some(1), false), [6]);
        assert_eq!(held(Some(0), true), [5]);
        assert!(Tree::new(&list, 4, None, true).is_err());
    }

    #[test]
    fn a_tree_keeps_what_it_found_once_its_root_ends() {
        let list = [task(5, 1, "make"), task(6, 5, "sh")];
        let mut tree = Tree::new(&list, 5, None, true).unwrap();
        assert_eq!(held(&mut tree, &list), [5, 6]);
        let later = [task(6, 1, "sh"), task(7, 6, "cc"), task(9, 1, "other")];
        assert_eq!(held(&mut tree, &later), [6, 7]);
        let mut reused = [task(5, 1, "new"), task(20, 5, "below")];
        reused[0].started = 15;
        assert_eq!(held(&mut tree, &reused), Vec::<u32>::new());
    }

    #[test]
    fn an_orphan_has_lost_the_process_that_started_it() {
        let mut list = [
            task(1, 0, "launchd"),
            task(5, 1, "sh"),
            task(6, 5, "python3"),
            task(7, 4, "python3"),
            task(8, 3, "systemd"),
            task(9, 8, "python3"),
            task(10, 11, "python3"),
            task(11, 1, "later"),
        ];
        list[7].started = 20;
        let orphans = list[1..].iter().filter(|t| is_orphan(t, &list));
        let orphans: Vec<u32> = orphans.map(|t| t.pid).collect();
        assert_eq!(orphans, [5, 7, 8, 9, 10, 11]);
    }
}
