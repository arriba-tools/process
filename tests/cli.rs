//! Whole pauses, run through the built binary on jobs the tests start themselves.

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_process-arriba");

fn code(output: &Output) -> i32 {
    output.status.code().unwrap()
}

fn json(output: &Output) -> serde_json::Value {
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The words of a command that ends once `file` exists, or with status 3 after `tenths` of a second.
fn until_file(file: &Path, tenths: u32) -> Vec<String> {
    let words = match cfg!(windows) {
        true => ["python", "-c", UNTIL_FILE_PY],
        false => ["sh", "-c", UNTIL_FILE_SH],
    };
    let mut words: Vec<String> = words.map(str::to_string).into();
    words.extend([path(file), tenths.to_string()]);
    words
}

const UNTIL_FILE_SH: &str =
    "i=0; while [ ! -e \"$0\" ]; do [ $i -ge $1 ] && exit 3; i=$((i+1)); sleep 0.1; done";

const UNTIL_FILE_PY: &str = "\
import os, sys, time
end = time.time() + int(sys.argv[2]) / 10
while not os.path.exists(sys.argv[1]):
    if time.time() > end: sys.exit(3)
    time.sleep(0.1)";

/// The words of a command that creates `started`, then ends once `done` exists.
fn between(started: &Path, done: &Path) -> Vec<String> {
    let words = match cfg!(windows) {
        true => ["python", "-c", BETWEEN_PY],
        false => ["sh", "-c", BETWEEN_SH],
    };
    let mut words: Vec<String> = words.map(str::to_string).into();
    words.extend([path(started), path(done)]);
    words
}

const BETWEEN_SH: &str = ": > \"$0\"; while [ ! -e \"$1\" ]; do sleep 0.1; done";

const BETWEEN_PY: &str = "\
import os, sys, time
open(sys.argv[1], 'w').close()
while not os.path.exists(sys.argv[2]): time.sleep(0.1)";

const FOR_A_MINUTE: &str = "import time; end = time.time() + 60\nwhile time.time() < end: pass";

/// What a test finds its own job by, apart from the job of another run of the tests.
fn job_token(name: &str) -> String {
    format!("pause-{name}-{}", std::process::id())
}

/// A job that keeps one CPU busy for at most a minute, with `token` on its command line.
fn busy(token: &str) -> Command {
    let mut command = match cfg!(windows) {
        true => Command::new("python"),
        false => Command::new("sh"),
    };
    match cfg!(windows) {
        true => command.args(["-c", FOR_A_MINUTE, token]),
        false => command.args(["-c", "ulimit -t 60; while :; do :; done", token]),
    };
    command.stdout(Stdio::null()).stderr(Stdio::null());
    apart(&mut command);
    command
}

/// Give a command that will be stopped a process group of its own. macOS can hang up a group with a
/// stopped process in it, and these tests may share theirs with whatever runs them.
fn apart(command: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(not(unix))]
    let _ = command;
}

/// process-arriba with its list of paused jobs kept in `dir`.
fn pausing(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .env("XDG_STATE_HOME", dir)
        .env("LOCALAPPDATA", dir);
    command
}

/// The busy jobs with `token` on their command lines, which a paused one is not among.
fn running(dir: &Path, token: &str) -> usize {
    let args = [
        "pause",
        "--full",
        token,
        "--above=1%",
        "--dry-run",
        "--json",
    ];
    let output = pausing(dir, &args).output().unwrap();
    json(&output)["jobs"].as_array().unwrap().len()
}

fn until(what: &str, mut met: impl FnMut() -> bool) {
    let start = Instant::now();
    while !met() {
        assert!(start.elapsed() < Duration::from_secs(30), "never {what}");
    }
}

#[test]
fn a_pause_stops_a_job_only_while_the_command_runs() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("one-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let check = [
        "pause",
        "--full",
        token,
        "--above=1%",
        "--",
        BIN,
        "pause",
        "--full",
        token,
        "--above=1%",
        "--dry-run",
        "--json",
    ];
    let output = pausing(dir.path(), &check).output().unwrap();
    let after = running(dir.path(), token);
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(code(&output), 0, "{output:?}");
    assert_eq!(json(&output)["jobs"], serde_json::json!([]), "{output:?}");
    assert_eq!(after, 1);
    assert!(!dir.path().join("process-arriba/pause.json").exists());
}

#[test]
fn a_pause_ends_with_the_status_of_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let output = pausing(dir.path(), &["pause", "no-such-job", "--"])
        .args(until_file(&dir.path().join("never"), 1))
        .output()
        .unwrap();
    assert_eq!(code(&output), 3, "{output:?}");
    let args = ["pause", "no-such-job", "--", "no-such-program"];
    assert_eq!(code(&pausing(dir.path(), &args).output().unwrap()), 127);
}

#[test]
fn jobs_are_resumed_when_the_pause_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("killed-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let mut pause = pausing(dir.path(), &["pause", "--full", token, "--above=1%", "--"])
        .args(until_file(&dir.path().join("never"), 200))
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("paused", || running(dir.path(), token) == 0);
    let second = pausing(
        dir.path(),
        &["pause", "no-such-job", "--", BIN, "--version"],
    );
    let second = { second }.output().unwrap();
    pause.kill().unwrap();
    pause.wait().unwrap();
    until("resumed", || running(dir.path(), token) == 1);
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(code(&second), 1, "{second:?}");
    assert!(String::from_utf8_lossy(&second.stderr).contains("already has jobs paused"));
}

#[test]
fn resume_ends_a_pause_early_and_its_command_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("resumed-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let done = dir.path().join("done");
    let args = ["pause", "--full", token, "--above=1%", "--"];
    let mut pause = pausing(dir.path(), &args)
        .args(until_file(&done, 600))
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    until("paused", || running(dir.path(), token) == 0);
    let resume = pausing(dir.path(), &["resume", "--json"]).output().unwrap();
    until("resumed", || running(dir.path(), token) == 1);
    let early = pause.try_wait().unwrap();
    std::fs::write(&done, "").unwrap();
    let status = pause.wait().unwrap();
    let after = running(dir.path(), token);
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(json(&resume)["resumed"], 1, "{resume:?}");
    assert_eq!((early, status.code(), after), (None, Some(0), 1));
}

/// A signal resumes the jobs even while the command goes on.
#[cfg(unix)]
#[test]
fn a_signal_resumes_the_jobs_when_the_command_ignores_it() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("signaled-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let done = path(&dir.path().join("done"));
    let started = dir.path().join("started");
    let mark = path(&started);
    let deaf = format!("trap '' TERM; : > {mark}; while [ ! -e {done} ]; do sleep 0.1; done");
    let mut pause = pausing(dir.path(), &["pause", "--full", token, "--above=1%", "--"])
        .args(["sh", "-c", &deaf])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until("started", || started.exists());
    let stopped = running(dir.path(), token) == 0;
    let pid = pause.id().to_string();
    Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    until("resumed", || running(dir.path(), token) == 1);
    let early = pause.try_wait().unwrap();
    std::fs::write(&done, "").unwrap();
    let status = pause.wait().unwrap();
    job.kill().unwrap();
    job.wait().unwrap();
    assert!(stopped);
    assert_eq!((early, status.code()), (None, Some(0)));
}

#[test]
fn no_job_is_paused_past_at_most() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("late-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let args = ["pause", "--full", token, "--above=1%", "--at-most=100ms"];
    let output = pausing(dir.path(), &args)
        .args(["--", BIN, "--version"])
        .output()
        .unwrap();
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(code(&output), 0, "{output:?}");
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!said.contains("  Paused"), "{said}");
}

/// Start a pause, then a job for it to find once its command runs. End the command when `met` holds,
/// given whether the job is paused and how long it has run. Gives what the pause said.
fn pause_a_later_job(name: &str, option: &[&str], met: impl Fn(bool, Duration) -> bool) -> String {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token(name);
    let (started, done) = (dir.path().join("started"), dir.path().join("done"));
    let pause = pausing(dir.path(), &["pause", "--full", token, "--above=1%"])
        .args(option)
        .arg("--")
        .args(between(&started, &done))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    until("started", || started.exists());
    let mut job = busy(token).spawn().unwrap();
    let since = Instant::now();
    until("met", || {
        met(running(dir.path(), token) == 0, since.elapsed())
    });
    std::fs::write(&done, "").unwrap();
    let output = pause.wait_with_output().unwrap();
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(code(&output), 0, "{output:?}");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_job_that_turns_busy_later_goes_on_and_is_listed() {
    // Long enough for a search, which comes every 5 seconds.
    let said = pause_a_later_job("later-job", &[], |_, passed| passed.as_secs() >= 10);
    assert!(
        said.contains("Turned busy later and left running:"),
        "{said}"
    );
    assert!(!said.contains("  Paused"), "{said}");
}

#[test]
fn a_job_that_turns_busy_later_is_paused_with_new_jobs() {
    let said = pause_a_later_job("new-job", &["--new-jobs"], |paused, passed| {
        paused && passed.as_secs() >= 2
    });
    assert!(said.contains("  Paused"), "{said}");
    assert!(!said.contains("Turned busy later"), "{said}");
}

#[test]
fn a_job_that_ends_while_paused_is_reported_before_the_command_ends() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("ended-job");
    let mut job = busy(token).spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let (done, said) = (dir.path().join("done"), dir.path().join("said"));
    let mut pause = pausing(dir.path(), &["pause", "--full", token, "--above=1%", "--"])
        .args(until_file(&done, 600))
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&said).unwrap())
        .spawn()
        .unwrap();
    until("paused", || running(dir.path(), token) == 0);
    job.kill().unwrap();
    job.wait().unwrap();
    let ended = format!("{} ", job.id());
    until("reported", || {
        let said = std::fs::read_to_string(&said).unwrap();
        said.lines()
            .any(|line| line.trim().starts_with(&ended) && line.ends_with("ended while paused"))
    });
    let early = pause.try_wait().unwrap();
    std::fs::write(&done, "").unwrap();
    assert_eq!((early, pause.wait().unwrap().code()), (None, Some(0)));
}

/// Such a shell exits with 147 or 145 once its child is stopped, and takes the job with it. One
/// that runs a script by itself goes by the script's name.
#[cfg(unix)]
#[test]
fn a_shell_with_job_control_outlives_a_pause_of_its_job() {
    let dir = tempfile::tempdir().unwrap();
    let token = &job_token("job-control");
    let job = format!("sh -c 'ulimit -t 60; while :; do :; done' {token}");
    let script = dir.path().join("job-script");
    let text = format!("#!/bin/bash\nset -m\n{job}\nexit 9\n");
    // Linux does not run a file that is open for writing, as it would be here in every process that
    // another test starts meanwhile. So a process of its own writes it.
    let write = "printf %s \"$1\" > \"$0\" && chmod +x \"$0\"";
    let written = Command::new("sh")
        .args(["-c", write, &path(&script), &text])
        .status();
    assert!(written.unwrap().success());
    let mut command = Command::new(&script);
    apart(&mut command);
    let mut shell = command.spawn().unwrap();
    until("busy", || running(dir.path(), token) == 1);
    let output = pausing(dir.path(), &["pause", "--full", token, "--above=1%", "--"])
        .args(until_file(&dir.path().join("never"), 10))
        .output()
        .unwrap();
    let after = running(dir.path(), token);
    let early = shell.try_wait().unwrap();
    let listed = String::from_utf8_lossy(&output.stderr).into_owned();
    Command::new("pkill").args(["-f", token]).status().unwrap();
    shell.wait().unwrap();
    assert!(listed.contains("the shell that started"), "{listed}");
    assert_eq!((early, after), (None, 1), "{listed}");
}

/// Not a test, but the process the tests below look for, which macOS does not hide the environment of.
/// It starts the next one with its first word taken off, then runs until it is killed.
#[test]
#[ignore = "started by other tests"]
fn worker() {
    let Ok(words) = std::env::var("WORKER") else {
        return;
    };
    if words.starts_with("deaf") {
        #[cfg(unix)]
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
    }
    let mut child = words
        .split_once(' ')
        .map(|(_, rest)| start_worker(rest, None));
    std::thread::sleep(Duration::from_secs(30));
    let _ = child.as_mut().map(Child::kill);
}

/// Start a worker for each word, each below the one before. The words are on its command line.
fn start_worker(words: &str, session: Option<&str>) -> Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["worker", "--exact", "--ignored", "--skip", words])
        .env("WORKER", words)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(session) = session {
        command.env("CLAUDE_CODE_SESSION_ID", session);
    }
    command.spawn().unwrap()
}

/// The processes `list` finds with these arguments, run in `session`.
fn listed(session: &str, args: &[&str]) -> Vec<serde_json::Value> {
    let output = Command::new(BIN)
        .args(["--json", "list"])
        .args(args)
        .env("CLAUDE_CODE_SESSION_ID", session)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    json(&output)["processes"].as_array().unwrap().clone()
}

fn pids(list: &[serde_json::Value]) -> Vec<u64> {
    let mut pids: Vec<u64> = list.iter().map(|p| p["pid"].as_u64().unwrap()).collect();
    pids.sort();
    pids
}

#[test]
fn a_list_names_the_session_that_started_each_process() {
    let token = &job_token("own");
    let (here, there) = ("11111111-here", "22222222-there");
    let mut mine = start_worker(token, Some(here));
    let mut other = start_worker(token, Some(there));
    let all = listed(here, &["--full", token]);
    let own = listed(here, &["--full", token, "--mine"]);
    let old = listed(here, &["--full", token, "--older-than", "1h"]);
    for child in [&mut mine, &mut other] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert_eq!(pids(&all).len(), 2, "{all:?}");
    let of = |pid: u32| all.iter().find(|p| p["pid"] == pid).unwrap();
    assert_eq!(of(mine.id())["session"], here);
    assert_eq!(of(mine.id())["mine"], true);
    assert_eq!(of(mine.id())["orphan"], false);
    assert_eq!(of(other.id())["session"], there);
    assert_eq!(of(other.id())["mine"], false);
    assert!(of(mine.id())["age_seconds"].as_u64().unwrap() < 20);
    assert_eq!(pids(&own), [u64::from(mine.id())]);
    assert!(old.is_empty(), "{old:?}");
}

#[test]
fn a_tree_is_listed_down_to_a_depth() {
    let session = &job_token("tree");
    let mut top = start_worker("top middle bottom", Some(session));
    let pid = top.id().to_string();
    let mut tree = Vec::new();
    until("three levels", || {
        tree = listed(session, &["--under", &pid]);
        tree.len() == 3
    });
    let children = listed(session, &["--children", &pid]);
    let two = listed(session, &["--under", &pid, "--depth=1"]);
    // Ending the top leaves the ones below without the process that started them.
    top.kill().unwrap();
    top.wait().unwrap();
    let orphans = listed(session, &["--orphans", "--mine"]);
    for pid in pids(&tree) {
        let mut kill = match cfg!(windows) {
            true => Command::new("taskkill"),
            false => Command::new("kill"),
        };
        let pid = pid.to_string();
        let args: &[&str] = if cfg!(windows) {
            &["/F", "/PID", &pid]
        } else {
            &[&pid]
        };
        let _ = kill.args(args).output();
    }
    assert_eq!(children.len(), 1, "{children:?}");
    assert_eq!(children[0]["parent"], top.id());
    assert_eq!(two.len(), 2, "{two:?}");
    assert_eq!(pids(&orphans), pids(&children));
}

#[test]
fn status_says_what_is_paused() {
    let dir = tempfile::tempdir().unwrap();
    let status = || pausing(dir.path(), &["--json", "status"]).output().unwrap();
    assert_eq!(json(&status())["pause"], serde_json::Value::Null);
    let (token, done) = (job_token("status"), dir.path().join("done"));
    let mut job = busy(&token).spawn().unwrap();
    let mut pause = pausing(dir.path(), &["pause", "--full", &token, "--above=1%", "--"])
        .args(until_file(&done, 200))
        .spawn()
        .unwrap();
    let mut seen = serde_json::Value::Null;
    until("paused", || {
        seen = json(&status());
        seen["paused"].as_array().is_some_and(|p| !p.is_empty())
    });
    std::fs::write(&done, "").unwrap();
    pause.wait().unwrap();
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(seen["pause"]["pid"], pause.id(), "{seen}");
    assert_eq!(seen["pause"]["runs"], true);
    assert!(seen["pause"]["seconds_left"].as_u64().unwrap() > 7000);
    assert_eq!(seen["paused"][0]["pid"], job.id());
}

/// `kill` with these arguments, run in `session`.
fn kill(session: &str, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["--json", "kill", "--full"])
        .args(args)
        .env("CLAUDE_CODE_SESSION_ID", session)
        .output()
        .unwrap()
}

/// Whether a worker still runs, after the time one just ended may take to go.
fn survives(worker: &mut Child) -> bool {
    std::thread::sleep(Duration::from_millis(200));
    worker.try_wait().unwrap().is_none()
}

#[test]
fn kill_ends_only_what_this_session_started() {
    let token = &job_token("mixed");
    let mut mine = start_worker(token, Some("44444444-mine"));
    let mut other = start_worker(token, Some("55555555-other"));
    let dry = kill("44444444-mine", &[token, "--dry-run"]);
    let survived_dry = survives(&mut mine);
    let first = kill("44444444-mine", &[token]);
    let (mine_runs, other_runs) = (survives(&mut mine), survives(&mut other));
    let second = kill("44444444-mine", &[token]);
    let other_survived = survives(&mut other);
    let any = kill("44444444-mine", &[token, "--any"]);
    let ended_at_last = !survives(&mut other);
    let none = kill("44444444-mine", &[token]);
    for worker in [&mut mine, &mut other] {
        let _ = worker.kill();
        worker.wait().unwrap();
    }
    assert_eq!(code(&dry), 0, "{dry:?}");
    assert!(survived_dry);
    assert_eq!(code(&first), 0, "{first:?}");
    assert_eq!(json(&first)["ended"][0]["pid"], mine.id());
    assert_eq!(json(&first)["left"][0]["pid"], other.id());
    assert!(!mine_runs && other_runs);
    assert_eq!(code(&second), 3, "{second:?}");
    assert!(other_survived);
    assert_eq!(code(&any), 0, "{any:?}");
    assert!(ended_at_last);
    assert_eq!(code(&none), 0, "{none:?}");
}

#[test]
fn kill_refuses_more_than_the_limit() {
    let (token, session) = (&job_token("many"), "66666666-many");
    let mut workers = [0, 1].map(|_| start_worker(token, Some(session)));
    let refused = kill(session, &[token, "--limit=1"]);
    let ran_on = workers.iter_mut().all(survives);
    let unnamed = kill(session, &["--mine"]);
    let done = kill(session, &[token, "--limit=2"]);
    let ended = !workers.iter_mut().any(survives);
    for worker in &mut workers {
        let _ = worker.kill();
        worker.wait().unwrap();
    }
    assert_eq!(code(&refused), 3, "{refused:?}");
    assert_eq!(json(&refused)["matched"].as_array().unwrap().len(), 2);
    assert!(ran_on);
    assert_eq!(code(&unnamed), 2, "{unnamed:?}");
    assert_eq!(code(&done), 0, "{done:?}");
    assert!(ended);
}

#[test]
fn kill_ends_a_tree_by_force_when_it_has_to() {
    let session = &job_token("deaf");
    let mut top = start_worker("deaf below", Some(session));
    let pid = top.id().to_string();
    let mut below = Vec::new();
    until("a child", || {
        below = pids(&listed(session, &["--children", &pid]));
        below.len() == 1
    });
    let output = kill(session, &["--pid", &pid, "--tree", "--grace=1s"]);
    let ended = !survives(&mut top);
    let _ = top.kill();
    top.wait().unwrap();
    assert_eq!(code(&output), 0, "{output:?}");
    assert!(ended);
    let report = json(&output);
    let killed = report["ended"].as_array().unwrap();
    assert_eq!(killed.len(), 2, "{report}");
    // The one below inherits what the top does with the signal.
    assert!(killed.iter().all(|k| k["forced"] == cfg!(unix)), "{report}");
    assert!(listed(session, &["--mine"]).is_empty());
}

#[test]
fn kill_names_the_children_it_leaves_behind() {
    let session = &job_token("left");
    let mut top = start_worker("top below", Some(session));
    let pid = top.id().to_string();
    let mut below = Vec::new();
    until("a child", || {
        below = pids(&listed(session, &["--children", &pid]));
        below.len() == 1
    });
    let first = kill(session, &["--pid", &pid]);
    top.wait().unwrap();
    let second = kill(session, &["--pid", &below[0].to_string()]);
    assert_eq!(json(&first)["orphaned"][0]["pid"], below[0], "{first:?}");
    assert_eq!(code(&second), 0, "{second:?}");
    assert!(listed(session, &["--mine"]).is_empty());
}
