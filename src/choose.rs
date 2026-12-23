//! Choosing processes, the same way for every command.

use anyhow::{Context, Result, bail};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::cli::ChooseArgs;
use crate::os::{self, Task};
use crate::session::Sessions;
use crate::tasks::{Id, MEASURE, Meter, callers, descendants, id};

/// Which processes a command is about, by what they are called and how busy they are.
#[derive(Clone)]
pub struct Rules {
    pub pattern: Option<Regex>,
    pub except: Vec<Regex>,
    pub full: bool,
    pub above: f64,
}

impl Rules {
    fn new(args: &ChooseArgs, above: f64) -> Result<Rules> {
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

    fn named(&self, task: &Task) -> bool {
        let pattern = self.pattern.as_ref();
        pattern.is_none_or(|pattern| pattern.is_match(&self.text(task)))
    }

    /// Whether the patterns choose a process.
    pub fn matches(&self, task: &Task) -> bool {
        self.named(task) && !self.excepts(task)
    }

    /// Whether the pattern may be about the waits for a process as well as the process. A wait holds
    /// the pattern it waits for on its command line.
    fn wants_waits(&self) -> bool {
        let pattern = self.pattern.as_ref();
        !self.full || pattern.is_none_or(|pattern| pattern.as_str().contains("arriba"))
    }
}

/// The processes the choosing options are about, found again in each list of what runs.
pub struct Search {
    pub rules: Rules,
    /// The session whose processes count.
    mine: Option<String>,
    pids: Vec<u32>,
    orphans: bool,
    older_than: Duration,
    under: Option<Tree>,
    tree: bool,
}

impl Search {
    pub fn new(args: &ChooseArgs, above: Option<f64>, list: &[Task]) -> Result<Search> {
        let mine = match args.mine {
            true => Some(
                Sessions::current()
                    .context("--mine works only in a Claude session, and this is not one")?,
            ),
            false => None,
        };
        let under = match (args.under, args.children) {
            (Some(pid), _) => Some(Tree::new(list, pid, args.depth, true)?),
            (_, Some(pid)) => Some(Tree::new(list, pid, Some(1), false)?),
            _ => None,
        };
        if let Some(pid) = args
            .pid
            .iter()
            .find(|&&pid| list.iter().all(|t| t.pid != pid))
        {
            bail!("No process {pid}");
        }
        Ok(Search {
            rules: Rules::new(args, above.unwrap_or(f64::NEG_INFINITY))?,
            mine,
            pids: args.pid.clone(),
            orphans: args.orphans,
            older_than: args.older_than.unwrap_or_default(),
            under,
            tree: args.tree,
        })
    }

    /// Which sessions started what, read only when an option here is about them.
    pub fn sessions(&self, list: &[Task]) -> Sessions {
        match self.mine.is_some() || self.orphans {
            true => Sessions::read(list),
            false => Sessions::default(),
        }
    }

    /// The processes chosen, before how busy they are is looked at. A search never finds the call
    /// that makes it.
    pub fn find(&mut self, list: &[Task], sessions: &Sessions) -> HashSet<Id> {
        if let Some(under) = &mut self.under {
            under.grow(list);
        }
        let picked = list
            .iter()
            .filter(|t| t.mine)
            .filter(|t| self.pids.is_empty() || self.pids.contains(&t.pid))
            .filter(|t| self.under.as_ref().is_none_or(|under| under.holds(id(t))))
            .filter(|t| !self.orphans || sessions.of(t.pid).is_some() && is_orphan(t, list))
            .filter(|t| self.older_than.is_zero() || os::age(t.started) > self.older_than)
            .filter(|t| self.rules.named(t));
        let found: HashSet<Id> = match self.tree {
            true => picked.flat_map(|t| descendants(list, t.pid)).collect(),
            false => picked.map(id).collect(),
        };
        let callers = callers(list, std::process::id(), self.rules.wants_waits(), |t| {
            self.rules.full.then(|| os::cmdline(t.pid)).flatten()
        });
        list.iter()
            .filter(|t| t.mine && found.contains(&id(t)) && !callers.contains(&t.pid))
            .filter(|t| self.mine.is_none() || sessions.of(t.pid) == self.mine.as_deref())
            .filter(|t| !self.rules.excepts(t))
            .map(id)
            .collect()
    }

    /// The processes chosen that are busy enough, the busiest first, with the share of one CPU each
    /// uses, measured only when `measure` or an option asks for it.
    pub fn look(&mut self, measure: bool) -> Result<Found> {
        let mut list = os::tasks()?;
        let mut shares = HashMap::new();
        if measure || self.rules.above.is_finite() {
            let mut meter = Meter::new(&list);
            std::thread::sleep(MEASURE);
            list = os::tasks()?;
            shares = meter.shares(&list);
        }
        let sessions = Sessions::read(&list);
        let chosen = self.find(&list, &sessions);
        let share = |task: &Task| shares.get(&task.pid).copied().unwrap_or(0.0);
        let mut found: Vec<(Id, f64)> = list
            .iter()
            .filter(|t| chosen.contains(&id(t)))
            .map(|t| (id(t), share(t)))
            .filter(|&(_, share)| share > self.rules.above)
            .collect();
        found.sort_by(|(a, x), (b, y)| y.total_cmp(x).then(b.started.cmp(&a.started)));
        Ok(Found {
            list,
            sessions,
            found,
        })
    }
}

/// What a search found, with the list it was found in.
pub struct Found {
    pub list: Vec<Task>,
    pub sessions: Sessions,
    found: Vec<(Id, f64)>,
}

impl Found {
    pub fn tasks(&self) -> impl Iterator<Item = (&Task, f64)> {
        let by_id: HashMap<Id, &Task> = self.list.iter().map(|t| (id(t), t)).collect();
        self.found
            .iter()
            .map(move |(id, share)| (by_id[id], *share))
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
