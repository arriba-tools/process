//! Pausing the jobs that keep a machine busy while a command runs.
//!
//! A shell with job control stops waiting for a child that is stopped, reports status 128 plus the
//! signal, and goes on or exits, which can end the job. So a job's shell is paused before the job
//! and resumed after it, and a job whose shell does not stay stopped is left running.
//!
//! Every process is written to a ledger before it is stopped. A second process-arriba watches the
//! first and resumes what the ledger lists if the first dies, and `resume` does the same by hand. A
//! lock keeps them apart, so a process is never stopped once its ledger is gone.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::choose::{Rules, Search};
use crate::cli::{PauseArgs, ResumeArgs};
use crate::os::{self, PidWatch, Task};
use crate::output;
use crate::session::Sessions;
use crate::tasks::{Id, MEASURE, Meter, SHELLS, descendants, goes_by, id, short_line};
use crate::units::duration_text;

/// The time between searches while the command runs, long enough not to disturb it.
const SEARCH: Duration = Duration::from_secs(5);

/// Pausing some jobs makes others busier, so the search repeats until it finds none, at most this
/// often.
const ROUNDS: usize = 5;

/// The time a stopped shell gets to show that something resumes it.
const SETTLE: Duration = Duration::from_millis(100);

/// How long past its deadline a pause has to resume its jobs before the watcher does.
const GRACE: Duration = Duration::from_secs(30);

/// How old a job has to be before it is paused without being named. A command that a coding agent
/// waits for ends before this, since the agent's time limit goes on counting while it is paused.
const YOUNG: Duration = Duration::from_secs(10 * 60);

/// Programs that end the command they run after a while, paused or not.
const TIMEOUTS: [&str; 2] = ["gtimeout", "timeout"];

/// The most jobs listed as busy while the command ran.
const LISTED: usize = 10;

/// Programs that resume the process of a window as soon as it stops.
const RESUMERS: [&str; 2] = ["screen", "tmux"];

/// Programs that hold sessions, terminals, connections, or the desktop, rather than jobs.
const SESSIONS: &[&str] = &[
    "alacritty",
    "chrome",
    "chromium",
    "claude",
    "code",
    "codex",
    "conhost",
    "cursor",
    "dbus-broker",
    "dbus-daemon",
    "explorer",
    "firefox",
    "foot",
    "ghostty",
    "gnome-terminal-",
    "gnome-shell",
    "hc",
    "herdr",
    "herdr-core",
    "kitty",
    "konsole",
    "kwin_wayland",
    "kwin_x11",
    "mosh-server",
    "opencode",
    "openconsole",
    "pipewire",
    "plasmashell",
    "process-arriba",
    "ptyxis",
    "ptyxis-agent",
    "pulseaudio",
    "screen",
    "ssh",
    "sshd",
    "sshd-session",
    "sway",
    "systemd",
    "tmux",
    "wait-arriba",
    "wezterm-gui",
    "windowsterminal",
    "wireplumber",
    "xorg",
    "xterm",
    "xwayland",
    "zellij",
];

/// Programs that play music or video.
const PLAYERS: &[&str] = &[
    "audacious",
    "clementine",
    "cmus",
    "deezer",
    "ffplay",
    "foobar2000",
    "kodi",
    "microsoft.media.player",
    "mpd",
    "mpv",
    "musicbee",
    "plexamp",
    "rhythmbox",
    "spotify",
    "spotifyd",
    "strawberry",
    "tidal",
    "vlc",
    "winamp",
    "wmplayer",
];

/// Whether a program belongs to the system or is an installed app.
fn is_system(path: &str) -> bool {
    let path = path.to_lowercase();
    let folders: &[&str] = match std::env::consts::OS {
        "macos" => &["/system/", "/usr/libexec/", "/usr/sbin/", "/library/"],
        // Compilers share Program Files with apps, so only these are known to be apps.
        "windows" => &[
            "c:\\windows\\",
            "c:\\program files\\common files\\",
            "c:\\program files\\microsoft office",
            "c:\\program files\\microsoft onedrive\\",
        ],
        _ => &["/usr/lib/systemd/", "/opt/google/"],
    };
    folders.iter().any(|folder| path.starts_with(folder)) || path.contains("/applications/")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    id: Id,
    name: String,
}

/// The processes a pause has stopped, in the order it stopped them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Ledger {
    owner: Id,
    /// When the pause ends at the latest, in seconds since 1970.
    until: u64,
    paused: Vec<Entry>,
}

fn unix_now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

fn ledger_path() -> Result<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let state = match cfg!(windows) {
        true => var("LOCALAPPDATA").map(PathBuf::from),
        false => var("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".local/state"))),
    };
    let state =
        state.context("No folder to keep the list of paused jobs in, since HOME is unset")?;
    Ok(state.join("process-arriba").join("pause.json"))
}

fn read_ledger(path: &Path) -> Result<Option<Ledger>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("Failed to read {}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("Failed to read {}", path.display())),
    }
}

fn write_ledger(path: &Path, ledger: &Ledger) -> Result<()> {
    let new = path.with_extension("new");
    fs::write(&new, serde_json::to_vec(ledger)?)
        .and_then(|()| fs::rename(&new, path))
        .with_context(|| format!("Failed to write {}", path.display()))
}

/// Keep every other process-arriba from the ledger and the processes on it until the file is dropped.
fn lock(path: &Path) -> Result<fs::File> {
    let folder = path.parent().expect("the ledger sits in a folder");
    let path = path.with_extension("lock");
    fs::create_dir_all(folder)
        .and_then(|()| fs::File::create(&path))
        .and_then(|file| file.lock().map(|()| file))
        .with_context(|| format!("Failed to lock {}", path.display()))
}

/// What came of resuming a ledger's processes.
#[derive(Default)]
struct Resumed {
    running: usize,
    /// Those that ended while they were paused.
    ended: Vec<Entry>,
}

impl Resumed {
    fn report(&self, after: &str) {
        eprintln!("Resumed {}{after}", counted(self.running, "process"));
        for entry in &self.ended {
            eprintln!("  {} {} ended while paused", entry.id.pid, entry.name);
        }
    }
}

fn counted(count: usize, what: &str) -> String {
    match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}es"),
    }
}

/// Resume every process still running, each job before the shell that started it. One that cannot be
/// resumed does not keep the others stopped.
fn resume_all<'a>(paused: impl DoubleEndedIterator<Item = &'a Entry>) -> Result<Resumed> {
    let mut resumed = Resumed::default();
    let mut failed = Vec::new();
    for entry in paused.rev() {
        if !entry.id.runs() {
            resumed.ended.push(entry.clone());
        } else if let Err(e) = os::resume(entry.id.pid) {
            failed.push(format!("{} {}: {e}", entry.id.pid, entry.name));
        } else {
            resumed.running += 1;
        }
    }
    match failed.is_empty() {
        true => Ok(resumed),
        false => bail!("Failed to resume {}", failed.join(", ")),
    }
}

/// Resume what a ledger lists, then remove it. Once another pause has replaced it, that ledger stays,
/// and so do the processes on it. The caller holds the lock.
fn settle(path: &Path, ledger: &Ledger) -> Result<Resumed> {
    let other = read_ledger(path)?.filter(|now| now.owner != ledger.owner);
    let theirs: HashSet<Id> = other.iter().flat_map(|o| &o.paused).map(|e| e.id).collect();
    let resumed = resume_all(ledger.paused.iter().filter(|e| !theirs.contains(&e.id)))?;
    if other.is_some() {
        return Ok(resumed);
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Failed to remove {}", path.display()))
        }
        _ => Ok(resumed),
    }
}

/// The processes stopped so far, resumed when this is dropped.
struct Held {
    path: PathBuf,
    ledger: Ledger,
    /// The busy jobs that go on running.
    left: HashSet<Id>,
    /// The first process of each job paused so far.
    roots: HashSet<Id>,
    /// Jobs that turned busy later and were left running, with the most CPU each used.
    later: HashMap<Id, (f64, String)>,
    /// The paused processes that have been reported as ended.
    ended: HashSet<Id>,
    began: Instant,
    released: bool,
}

impl Held {
    /// Start a ledger, after resuming what a pause that died left stopped.
    fn new(at_most: Duration) -> Result<Held> {
        let path = ledger_path()?;
        let _lock = lock(&path)?;
        let pid = std::process::id();
        let started = os::started(pid).context("Failed to read when this process started")?;
        if let Some(old) = read_ledger(&path)? {
            if old.owner.runs() {
                bail!(
                    "process-arriba {} already has jobs paused. Wait for it, or run process-arriba resume",
                    old.owner.pid
                );
            }
            settle(&path, &old)?.report(", which an earlier pause left stopped");
        }
        let ledger = Ledger {
            owner: Id { pid, started },
            until: unix_now() + at_most.as_secs(),
            paused: Vec::new(),
        };
        write_ledger(&path, &ledger)?;
        Ok(Held {
            path,
            ledger,
            left: HashSet::new(),
            roots: HashSet::new(),
            later: HashMap::new(),
            ended: HashSet::new(),
            began: Instant::now(),
            released: false,
        })
    }

    /// Start a process-arriba of its own session that resumes the jobs if this one dies.
    fn watch(&self) -> Result<()> {
        let mut watcher = Command::new(std::env::current_exe()?);
        watcher
            .args(["resume", "--watch"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        os::detach(&mut watcher)
            .context("Failed to start the process that resumes the jobs if this one dies")
    }

    fn holds(&self, id: Id) -> bool {
        self.ledger.paused.iter().any(|entry| entry.id == id)
    }

    /// Leave a job running, and say why once.
    fn leave(&mut self, job: &Job, why: &str) {
        if self.left.insert(job.id) {
            eprintln!("  Left running, since {why}: {}", job.describe());
        }
    }

    /// Stop the busy jobs, and say which go on running. Whether any was stopped.
    fn stop(&mut self, jobs: Vec<Job>) -> Result<bool> {
        let mut jobs = jobs;
        jobs.retain(|job| {
            let held = self.holds(job.id);
            // Windows does not say which processes are suspended, so there it may still be stopped.
            if held && cfg!(unix) {
                self.leave(job, "something resumed it");
            } else if let Some(why) = job.spared {
                self.leave(job, why);
            }
            !held && !self.left.contains(&job.id)
        });
        let before = self.ledger.paused.len();
        // Each process stops only after every shell above it has stayed stopped.
        for depth in 0.. {
            let mut deeper = Vec::new();
            for job in jobs {
                if !job.stops[depth].id.runs() {
                    continue;
                }
                match self.stop_one(&job, depth)? {
                    Err(e) => self.leave(&job, &e.to_string()),
                    Ok(()) if depth + 1 < job.stops.len() => deeper.push(job),
                    Ok(()) => {}
                }
            }
            if deeper.is_empty() {
                break;
            }
            std::thread::sleep(SETTLE);
            let list = os::tasks()?;
            let stopped: HashSet<Id> = list.iter().filter(|t| t.stopped).map(id).collect();
            deeper.retain(|job| {
                let stays = stopped.contains(&job.stops[depth].id);
                if !stays {
                    self.leave(job, "something resumed its shell");
                }
                stays
            });
            jobs = deeper;
        }
        Ok(self.ledger.paused.len() > before)
    }

    /// Stop the process of a job at `depth`, a shell above it or the job itself, once it is in the
    /// ledger.
    fn stop_one(&mut self, job: &Job, depth: usize) -> Result<std::io::Result<()>> {
        let entry = &job.stops[depth];
        if self.holds(entry.id) {
            return Ok(Ok(()));
        }
        let _lock = lock(&self.path)?;
        if self.taken() {
            return Ok(Err(std::io::Error::other("the pause has ended")));
        }
        self.ledger.paused.push(entry.clone());
        write_ledger(&self.path, &self.ledger)?;
        if let Err(e) = os::suspend(entry.id.pid) {
            self.ledger.paused.pop();
            write_ledger(&self.path, &self.ledger)?;
            return Ok(Err(e));
        }
        match depth + 1 == job.stops.len() {
            true => {
                self.roots.insert(job.root);
                eprintln!("  Paused {}", job.describe());
            }
            false => eprintln!(
                "  Paused {} {}, the shell that started {}",
                entry.id.pid, entry.name, job.id.pid
            ),
        }
        Ok(Ok(()))
    }

    /// Pause what a job paused before has started since, and every job with `new_jobs`. Keep the
    /// others for the report at the end.
    fn follow(&mut self, jobs: Vec<Job>, new_jobs: bool) -> Result<()> {
        let (known, later): (Vec<Job>, Vec<Job>) = jobs
            .into_iter()
            .partition(|job| job.spared.is_none() && (new_jobs || self.roots.contains(&job.root)));
        for job in later.iter().filter(|job| !self.left.contains(&job.id)) {
            let most = self.later.entry(job.id).or_default();
            if job.share > most.0 {
                *most = (job.share, job.describe());
            }
        }
        self.stop(known).map(|_| ())
    }

    /// Say which paused processes have ended since the last call.
    fn report_ended(&mut self) {
        for entry in &self.ledger.paused {
            if !self.ended.contains(&entry.id) && !entry.id.runs() {
                self.ended.insert(entry.id);
                eprintln!("  {} {} ended while paused", entry.id.pid, entry.name);
            }
        }
    }

    fn report_later(&self) {
        let mut later: Vec<&(f64, String)> = self.later.values().collect();
        if later.is_empty() {
            return;
        }
        later.sort_by(|a, b| b.0.total_cmp(&a.0));
        eprintln!("Turned busy later and left running:");
        for (_, line) in later.iter().take(LISTED) {
            eprintln!("  {line}");
        }
        if later.len() > LISTED {
            eprintln!("  and {} more", later.len() - LISTED);
        }
    }

    /// Whether `resume` ended this pause early.
    fn taken(&self) -> bool {
        !matches!(read_ledger(&self.path), Ok(Some(now)) if now.owner == self.ledger.owner)
    }

    fn release(&mut self) -> Result<()> {
        if !std::mem::replace(&mut self.released, true) {
            let after = format!(" after {}", duration_text(self.began.elapsed()));
            let _lock = lock(&self.path)?;
            let resumed = settle(&self.path, &self.ledger);
            self.report_later();
            resumed?.report(&after);
        }
        Ok(())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Err(e) = self.release() {
            eprintln!("error: Failed to resume the paused jobs: {e:#}");
        }
    }
}

/// A busy job, and what to stop for it.
#[derive(Clone, Debug, PartialEq)]
struct Job {
    id: Id,
    name: String,
    /// The share of one CPU it used, so a job on four CPUs is at 400%.
    share: f64,
    /// The process it began with, which may have started this one long after.
    root: Id,
    /// The shells above it, outermost first, then the job. Empty when they cannot be paused.
    stops: Vec<Entry>,
    /// Why it has to go on running.
    spared: Option<&'static str>,
}

impl Job {
    fn describe(&self) -> String {
        let line = short_line(self.id.pid, &self.name);
        format!("{} at {:.0}% CPU: {line}", self.id.pid, self.share)
    }
}

/// Whether a process that matches may be paused.
fn is_job(task: &Task) -> bool {
    task.mine
        && !task.stopped
        && !goes_by(task, SESSIONS)
        && !goes_by(task, PLAYERS)
        && task.path.as_deref().is_some_and(|path| !is_system(path))
}

/// Finds the busy jobs to pause.
struct Finder {
    search: Search,
    /// The rules without the pattern, since what the pattern chose may include what is below it.
    rules: Rules,
    meter: Meter,
    /// The age up to which jobs are left running.
    young: Duration,
    /// The processes the command started, kept since one whose parent exits loses its place.
    ours: HashSet<Id>,
}

impl Finder {
    fn new(args: &PauseArgs) -> Result<Finder> {
        let list = os::tasks()?;
        let search = Search::new(&args.choose, Some(args.above), &list)?;
        let choose = &args.choose;
        let any_age = args.new_jobs || choose.names_some() || choose.older_than.is_some();
        Ok(Finder {
            young: if any_age { Duration::ZERO } else { YOUNG },
            rules: Rules {
                pattern: None,
                ..search.rules.clone()
            },
            search,
            meter: Meter::new(&list),
            ours: HashSet::new(),
        })
    }

    fn find(&mut self) -> Result<Vec<Job>> {
        let list = os::tasks()?;
        let shares = self.meter.shares(&list);
        let me = std::process::id();
        self.ours.extend(descendants(&list, me));
        let line = |task: &Task| os::cmdline(task.pid);
        let mut jobs = jobs(
            &list,
            &shares,
            &self.ours,
            me,
            &self.rules,
            self.young,
            line,
        );
        let chosen = self.search.find(&list, &self.search.sessions(&list));
        jobs.retain(|job| chosen.contains(&job.id));
        Ok(jobs)
    }
}

/// The busy jobs, the busiest first, with the shells to stop before each.
fn jobs(
    list: &[Task],
    shares: &HashMap<u32, f64>,
    ours: &HashSet<Id>,
    me: u32,
    rules: &Rules,
    young: Duration,
    line: impl Fn(&Task) -> Option<String>,
) -> Vec<Job> {
    let by_pid: HashMap<u32, &Task> = list.iter().map(|t| (t.pid, t)).collect();
    let mut above_me = HashSet::new();
    let mut at = me;
    while let Some(task) = by_pid.get(&at)
        && above_me.insert(at)
    {
        at = task.ppid;
    }
    let share = |task: &Task| shares.get(&task.pid).copied().unwrap_or(0.0);
    let mut found: Vec<Job> = list
        .iter()
        .filter(|t| share(t) > rules.above && !ours.contains(&id(t)) && !above_me.contains(&t.pid))
        .filter(|t| is_job(t) && rules.matches(t))
        .map(|task| {
            let root = root(task, &by_pid, &line);
            let stops = stops(task, &by_pid, &above_me, rules);
            let spared = if lineage(task, &by_pid).any(|t| goes_by(t, &TIMEOUTS)) {
                Some("its timeout would go on counting")
            } else if stops.is_empty() {
                Some("its shell cannot be paused")
            } else if stops.iter().any(|entry| by_pid[&entry.id.pid].bound) {
                Some("macOS could end the app that started it")
            } else if !young.is_zero() && os::age(root.started) < young {
                Some("it started less than 10 minutes ago")
            } else {
                None
            };
            Job {
                id: id(task),
                name: task.name.clone(),
                share: share(task),
                root: id(root),
                stops,
                spared,
            }
        })
        .collect();
    found.sort_by(|a, b| b.share.total_cmp(&a.share));
    found
}

/// A process, the one that started it, and so on. One older than its child has the ID of a parent that
/// is gone.
fn lineage<'a>(task: &'a Task, by_pid: &HashMap<u32, &'a Task>) -> impl Iterator<Item = &'a Task> {
    std::iter::successors(Some(task), |task| {
        let parent = by_pid.get(&task.ppid).copied();
        parent.filter(|parent| parent.pid != task.pid && parent.started <= task.started)
    })
}

/// The process a job began with: the last one below the session, the system, or the prompt that
/// started it.
fn root<'a>(
    job: &'a Task,
    by_pid: &HashMap<u32, &'a Task>,
    line: impl Fn(&Task) -> Option<String>,
) -> &'a Task {
    let starts_jobs = |task: &Task| {
        !task.mine
            || task.pid == 1
            || goes_by(task, SESSIONS)
            || task.path.as_deref().is_none_or(is_system)
            || goes_by(task, &SHELLS) && line(task).is_some_and(|line| is_prompt(&line))
    };
    let above = lineage(job, by_pid).skip(1);
    above
        .take_while(|task| !starts_jobs(task))
        .last()
        .unwrap_or(job)
}

/// Whether a shell's command line gives neither a script nor a command, so that it reads them from a
/// terminal or a pipe.
fn is_prompt(line: &str) -> bool {
    line.split_whitespace()
        .skip(1)
        .all(|word| word.starts_with('-'))
}

/// What to stop for a job: the shells above it, outermost first, then the job. Nothing when one of
/// those shells cannot be stopped, as when it runs this pause, or would be resumed at once.
fn stops(
    job: &Task,
    by_pid: &HashMap<u32, &Task>,
    above_me: &HashSet<u32>,
    rules: &Rules,
) -> Vec<Entry> {
    let mut chain = vec![job];
    // Windows tells no parent that a child was suspended.
    while cfg!(unix)
        && let Some(parent) = by_pid.get(&chain[chain.len() - 1].ppid)
        && goes_by(parent, &SHELLS)
        && !parent.stopped
    {
        if above_me.contains(&parent.pid) || !parent.mine || rules.excepts(parent) {
            return Vec::new();
        }
        chain.push(parent);
    }
    if let Some(parent) = by_pid.get(&chain[chain.len() - 1].ppid)
        && goes_by(parent, &RESUMERS)
    {
        return Vec::new();
    }
    let entry = |task: &&Task| Entry {
        id: id(task),
        name: task.name.clone(),
    };
    chain.iter().rev().map(entry).collect()
}

pub fn run(args: &PauseArgs, json: bool) -> Result<ExitCode> {
    let mut finder = Finder::new(args)?;
    if args.dry_run {
        std::thread::sleep(MEASURE);
        return print_jobs(&finder.find()?, json).map(|()| ExitCode::SUCCESS);
    }
    os::catch_signals();
    let mut held = Held::new(args.at_most)?;
    held.watch()?;
    eprintln!(
        "Pausing jobs above {:.0}% CPU while {} runs",
        args.above, args.command[0]
    );
    for _ in 0..ROUNDS {
        std::thread::sleep(MEASURE);
        if let Some(signal) = os::caught_signal() {
            return Ok(ExitCode::from(128 + signal as u8));
        }
        if held.began.elapsed() >= args.at_most || !held.stop(finder.find()?)? {
            break;
        }
    }

    let mut child = match Command::new(&args.command[0])
        .args(&args.command[1..])
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Ok(crate::failed_to_run(&args.command[0], &e)),
    };
    let mut watch = PidWatch::new(&[child.id()])?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let left = args.at_most.saturating_sub(held.began.elapsed());
        watch.wait(if held.released {
            SEARCH
        } else {
            SEARCH.min(left)
        })?;
        if let Some(signal) = os::caught_signal() {
            os::pass_on(signal, child.id());
            // The command may take its time to end, or not end at all.
            if let Err(e) = held.release() {
                eprintln!("error: {e:#}");
            }
        }
        if held.released {
            continue;
        }
        held.report_ended();
        let ended = if held.taken() {
            Some("process-arriba resume ended the pause".to_string())
        } else if held.began.elapsed() >= args.at_most {
            Some("--at-most passed".to_string())
        } else if child.try_wait()?.is_none() {
            let searched = finder.find();
            let searched = searched.and_then(|jobs| held.follow(jobs, args.new_jobs));
            searched.err().map(|e| format!("The pause failed: {e:#}"))
        } else {
            None
        };
        if let Some(why) = ended {
            eprintln!("{why}, and the command goes on");
            // After a resume too, since a job stopped while it ran may not have been on its list.
            if let Err(e) = held.release() {
                eprintln!("error: {e:#}");
            }
        }
    };
    drop(held);
    Ok(os::exit_as(status))
}

fn print_jobs(jobs: &[Job], json: bool) -> Result<()> {
    if json {
        let jobs: Vec<_> = jobs
            .iter()
            .map(|job| {
                json!({
                    "pid": job.id.pid,
                    "name": job.name,
                    "cpu_percent": job.share,
                    "command": os::cmdline(job.id.pid),
                    "stops": job.stops.iter().map(|e| e.id.pid).collect::<Vec<_>>(),
                    "left_running": job.spared,
                })
            })
            .collect();
        return output::print_json(&json!({ "jobs": jobs }));
    }
    if jobs.is_empty() {
        println!("No job to pause");
    }
    for job in jobs {
        let shells = match (job.spared, job.stops.split_last()) {
            (Some(why), _) => format!(", left running since {why}"),
            (None, None | Some((_, []))) => String::new(),
            (None, Some((_, shells))) => {
                let pids: Vec<String> = shells.iter().map(|e| e.id.pid.to_string()).collect();
                format!(", after its shell {}", pids.join(" and "))
            }
        };
        println!("{}{shells}", job.describe());
    }
    Ok(())
}

pub fn resume(args: &ResumeArgs, json: bool) -> Result<()> {
    let path = ledger_path()?;
    if args.watch {
        return watch(&path);
    }
    let _lock = lock(&path)?;
    let resumed = match read_ledger(&path)? {
        Some(ledger) => settle(&path, &ledger)?,
        None => Resumed::default(),
    };
    if json {
        return output::print_json(&json!({
            "resumed": resumed.running,
            "ended": resumed.ended,
        }));
    }
    resumed.report("");
    Ok(())
}

/// The processes a pause holds stopped now.
pub fn paused() -> HashSet<Id> {
    let ledger = ledger_path().and_then(|path| read_ledger(&path));
    let entries = ledger.ok().flatten().map(|ledger| ledger.paused);
    entries
        .into_iter()
        .flatten()
        .map(|entry| entry.id)
        .collect()
}

pub fn status(json: bool) -> Result<()> {
    let ledger = read_ledger(&ledger_path()?)?;
    let sessions = Sessions::read(&os::tasks()?);
    let Some(Ledger {
        owner,
        until,
        paused,
    }) = ledger
    else {
        if json {
            return output::print_json(&json!({ "pause": null, "paused": [] }));
        }
        println!("Nothing is paused");
        return Ok(());
    };
    let left = Duration::from_secs(until.saturating_sub(unix_now()));
    let runs = owner.runs();
    if json {
        let paused: Vec<_> = paused
            .iter()
            .map(|e| json!({ "pid": e.id.pid, "name": e.name, "command": os::cmdline(e.id.pid) }))
            .collect();
        return output::print_json(&json!({
            "pause": {
                "pid": owner.pid,
                "runs": runs,
                "session": runs.then(|| sessions.of(owner.pid)),
                "session_name": runs.then(|| sessions.name_of(owner.pid)),
                "command": runs.then(|| os::cmdline(owner.pid)),
                "seconds_left": left.as_secs(),
            },
            "paused": paused,
        }));
    }
    let count = counted(paused.len(), "process");
    match runs {
        true => println!(
            "{count} paused by {}, for {} so far and {} more at most: {}",
            sessions.describe(owner.pid),
            duration_text(os::age(owner.started)),
            duration_text(left),
            short_line(owner.pid, "process-arriba"),
        ),
        false => {
            println!("{count} left stopped by a pause that has died. Run process-arriba resume")
        }
    }
    for entry in &paused {
        println!(
            "  {} {}",
            entry.id.pid,
            short_line(entry.id.pid, &entry.name)
        );
    }
    Ok(())
}

/// Resume the jobs once the pause that owns the ledger dies or is long past its deadline.
fn watch(path: &Path) -> Result<()> {
    let Some(first) = read_ledger(path)? else {
        return Ok(());
    };
    let mut owner = PidWatch::new(&[first.owner.pid])?;
    loop {
        // The pause removes its ledger once it has resumed the jobs itself.
        let Some(ledger) = read_ledger(path)?.filter(|l| l.owner == first.owner) else {
            return Ok(());
        };
        if !first.owner.runs() || unix_now() > ledger.until + GRACE.as_secs() {
            // The pause may have stopped one more since the ledger was read.
            let _lock = lock(path)?;
            let ledger = read_ledger(path)?.unwrap_or(ledger);
            return match ledger.owner == first.owner {
                true => settle(path, &ledger).map(|_| ()),
                false => Ok(()),
            };
        }
        owner.wait(Duration::from_secs(10))?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::tests::task;
    use regex::Regex;

    fn rules() -> Rules {
        Rules {
            pattern: None,
            except: Vec::new(),
            full: false,
            above: 20.0,
        }
    }

    /// The jobs found when `busy` use a whole CPU each and process-arriba is process 10, as the IDs to
    /// stop for each.
    fn found(list: &[Task], busy: &[u32], rules: &Rules) -> Vec<Vec<u32>> {
        let shares = busy.iter().map(|&pid| (pid, 100.0)).collect();
        let ours = descendants(list, 10);
        jobs(list, &shares, &ours, 10, rules, Duration::ZERO, |_| None)
            .iter()
            .map(|job| job.stops.iter().map(|e| e.id.pid).collect())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn the_shells_above_a_job_are_stopped_before_it() {
        let list = [
            task(2, 1, "claude"),
            task(3, 2, "bash"),
            task(4, 3, "sh"),
            task(5, 4, "python3"),
        ];
        assert_eq!(found(&list, &[5], &rules()), [[3, 4, 5]]);
        let login = [task(3, 1, "-zsh"), task(5, 3, "python3")];
        assert_eq!(found(&login, &[5], &rules()), [[3, 5]]);
    }

    #[cfg(unix)]
    #[test]
    fn a_job_goes_on_when_its_shell_runs_the_pause() {
        let list = [
            task(3, 1, "bash"),
            task(5, 3, "python3"),
            task(10, 3, "process-arriba"),
        ];
        assert_eq!(found(&list, &[5], &rules()), [Vec::<u32>::new()]);
        let mut other = [task(3, 1, "bash"), task(5, 3, "python3")];
        other[0].mine = false;
        assert_eq!(found(&other, &[5], &rules()), [Vec::<u32>::new()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_job_goes_on_when_its_window_would_resume_the_shell() {
        for window in ["tmux: server", "SCREEN"] {
            let list = [
                task(2, 1, window),
                task(3, 2, "bash"),
                task(5, 3, "python3"),
                task(6, 2, "rustc"),
            ];
            let none = Vec::<u32>::new();
            assert_eq!(found(&list, &[2, 5, 6], &rules()), [none.clone(), none]);
        }
    }

    /// Why process 5 goes on running when it is busy and jobs that just started are too young, with
    /// each process's name as its command line.
    fn spared(list: &[Task]) -> Option<&'static str> {
        let young = os::age(just_now()) + Duration::from_secs(30);
        let shares = HashMap::from([(5, 100.0)]);
        let line = |task: &Task| Some(task.name.clone());
        let found = jobs(list, &shares, &HashSet::new(), 10, &rules(), young, line);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].spared
    }

    fn just_now() -> u64 {
        os::started(std::process::id()).unwrap()
    }

    fn new(pid: u32, ppid: u32, name: &str) -> Task {
        Task {
            started: just_now(),
            path: Some("/home/me/bin/program".to_string()),
            ..task(pid, ppid, name)
        }
    }

    fn shell(task: Task) -> Task {
        Task {
            path: Some("/bin/zsh".to_string()),
            ..task
        }
    }

    #[test]
    fn a_job_under_a_timeout_goes_on() {
        let list = [
            task(2, 1, "claude"),
            task(3, 2, "gtimeout"),
            task(4, 3, "npm"),
            task(5, 4, "node"),
        ];
        assert_eq!(spared(&list), Some("its timeout would go on counting"));
        assert_eq!(spared(&[task(5, 1, "node")]), None);
    }

    #[test]
    fn a_job_that_could_take_its_app_with_it_goes_on() {
        let bound = |task: Task| Task {
            bound: true,
            ..task
        };
        let why = Some("macOS could end the app that started it");
        let job = [bound(task(3, 1, "app")), bound(task(5, 3, "cc"))];
        assert_eq!(spared(&job), why);
        let apart = [bound(task(3, 1, "app")), task(5, 3, "cc")];
        assert_eq!(spared(&apart), None);
        let shell_only = [bound(shell(task(4, 1, "zsh -c make"))), task(5, 4, "cc")];
        assert_eq!(spared(&shell_only), if cfg!(unix) { why } else { None });
    }

    #[test]
    fn a_job_is_as_old_as_the_process_it_began_with() {
        let young = Some("it started less than 10 minutes ago");
        let command = [
            task(2, 1, "claude"),
            shell(new(3, 2, "zsh -c make")),
            new(5, 3, "cc"),
        ];
        assert_eq!(spared(&command), young);
        let build = [
            task(2, 1, "claude"),
            shell(task(3, 2, "zsh -c make")),
            new(5, 3, "cc"),
        ];
        assert_eq!(spared(&build), None);
        for prompt in ["-zsh", "zsh", "zsh -il"] {
            let typed = [shell(task(3, 1, prompt)), new(5, 3, "cc")];
            assert_eq!(spared(&typed), young, "{prompt}");
        }
    }

    #[test]
    fn a_media_player_is_not_a_job() {
        assert!(!is_job(&task(5, 1, "Spotify.exe")));
        assert!(!is_job(&task(5, 1, "vlc")));
        assert!(is_job(&task(5, 1, "ffmpeg")));
    }

    #[test]
    fn a_shell_goes_by_its_program_when_it_runs_a_script() {
        let mut script = task(5, 1, "job.sh");
        assert!(!goes_by(&script, &SHELLS));
        script.path = Some("/usr/bin/bash".to_string());
        assert!(goes_by(&script, &SHELLS));
    }

    #[test]
    fn a_program_named_for_its_version_goes_by_its_folder() {
        let mut claude = task(5, 1, "2.1.346");
        for path in [
            "/home/me/.local/share/claude/versions/2.1.346",
            r"C:\Users\me\claude\versions\2.1.346",
        ] {
            claude.path = Some(path.to_string());
            assert!(!is_job(&claude), "{path}");
        }
        claude.path = Some("/home/me/bench/versions/2.1.346".to_string());
        assert!(is_job(&claude));
    }

    #[test]
    fn only_busy_jobs_of_this_user_are_picked() {
        let mut list = vec![
            task(5, 1, "python3"),
            task(6, 1, "python3"),
            task(7, 1, "claude"),
            task(8, 1, "WindowsTerminal.exe"),
            task(9, 1, "daemon"),
            task(11, 1, "stopped"),
            task(12, 1, "kernel"),
        ];
        list[4].mine = false;
        list[5].stopped = true;
        list[6].path = None;
        let busy = [5, 7, 8, 9, 11, 12];
        assert_eq!(found(&list, &busy, &rules()), [[5]]);
    }

    #[test]
    fn what_the_command_started_is_never_paused() {
        let list = [
            task(10, 1, "process-arriba"),
            task(20, 10, "make"),
            task(21, 20, "bench"),
            // Older than process 10, so its parent was an earlier process with that ID.
            task(9, 10, "python3"),
        ];
        assert_eq!(found(&list, &[9, 20, 21], &rules()), [[9]]);
    }

    #[cfg(windows)]
    #[test]
    fn office_is_an_app_and_a_compiler_is_not() {
        let office = r"C:\Program Files\Microsoft Office\root\Office16\SDXHelper.exe";
        assert!(is_system(office));
        assert!(!is_system(r"C:\Program Files\LLVM\bin\clang.exe"));
    }

    #[test]
    fn patterns_choose_and_spare_jobs() {
        let list = [task(5, 1, "python3"), task(6, 1, "rustc")];
        let only = Rules {
            pattern: Some(Regex::new("^python").unwrap()),
            ..rules()
        };
        assert_eq!(found(&list, &[5, 6], &only), [[5]]);
        let except = Rules {
            except: vec![Regex::new("^python").unwrap()],
            ..rules()
        };
        assert_eq!(found(&list, &[5, 6], &except), [[6]]);
    }

    #[test]
    fn a_ledger_reads_back_as_written() {
        let entry = Entry {
            id: Id { pid: 5, started: 7 },
            name: "python3".to_string(),
        };
        let ledger = Ledger {
            owner: Id {
                pid: 10,
                started: 9,
            },
            until: 1,
            paused: vec![entry],
        };
        let text = serde_json::to_string(&ledger).unwrap();
        assert_eq!(serde_json::from_str::<Ledger>(&text).unwrap(), ledger);
    }
}
