//! Processes on Linux, from /proc.

use anyhow::{Context, Result, bail};
use std::fs;
use std::mem::zeroed;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use super::{ProcInfo, Task, parse};

fn processes() -> Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    for entry in fs::read_dir("/proc").context("Failed to read /proc")? {
        let Some(pid) = entry?
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // A process can exit between the listing and the read.
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some((name, state, ppid)) = parse::pid_stat(&stat) else {
            continue;
        };
        if matches!(state, 'Z' | 'X') {
            continue;
        }
        out.push(ProcInfo { pid, ppid, name });
    }
    Ok(out)
}

/// A process's command line, which kernel threads do not have.
pub fn cmdline(pid: u32) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let line = String::from_utf8_lossy(&raw).replace('\0', " ");
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// When a process started, or None once it has ended.
pub fn started(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, state, _) = parse::pid_stat(&stat)?;
    let (_, started) = parse::pid_times(&stat)?;
    (!matches!(state, 'Z' | 'X')).then_some(started)
}

/// Clock ticks in a second, which /proc counts time in.
fn ticks() -> f64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64
}

/// The time since a process started, which /proc gives as ticks since the machine started.
pub fn age(started: u64) -> Duration {
    let mut now: libc::timespec = unsafe { zeroed() };
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) };
    let now = Duration::new(now.tv_sec as u64, now.tv_nsec as u32);
    now.saturating_sub(Duration::from_secs_f64(started as f64 / ticks()))
}

pub fn session(pid: u32) -> Option<String> {
    parse::session(&fs::read(format!("/proc/{pid}/environ")).ok()?)
}

pub fn tasks() -> Result<Vec<Task>> {
    let me = unsafe { libc::geteuid() };
    let per_second = ticks();
    let mut out = Vec::new();
    for ProcInfo { pid, ppid, name } in processes()? {
        let folder = format!("/proc/{pid}");
        // A process can exit between the listing and the read.
        let (Ok(stat), Ok(meta)) = (
            fs::read_to_string(format!("{folder}/stat")),
            fs::metadata(&folder),
        ) else {
            continue;
        };
        let (Some((_, state, _)), Some((ticks, started))) =
            (parse::pid_stat(&stat), parse::pid_times(&stat))
        else {
            continue;
        };
        let path = fs::read_link(format!("{folder}/exe")).ok();
        out.push(Task {
            pid,
            ppid,
            name,
            started,
            cpu: Duration::from_secs_f64(ticks as f64 / per_second),
            mine: meta.uid() == me,
            stopped: matches!(state, 'T' | 't'),
            bound: false,
            path: path.map(|p| p.to_string_lossy().into_owned()),
        });
    }
    Ok(out)
}

/// Processes watched through pidfds, which become readable when their process exits.
pub struct PidWatch {
    fds: Vec<(u32, OwnedFd)>,
}

impl PidWatch {
    /// A watch over `pids`. Those without a pidfd, on kernels before 5.3, are left to polling.
    pub fn new(pids: &[u32]) -> Result<PidWatch> {
        let mut fds = Vec::new();
        for &pid in pids {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
            if fd >= 0 {
                fds.push((pid, unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) }));
            }
        }
        Ok(PidWatch { fds })
    }

    /// Sleep up to `timeout`, or until a watched process exits, and return those that exited.
    pub fn wait(&mut self, timeout: Duration) -> Result<Vec<u32>> {
        if self.fds.is_empty() {
            std::thread::sleep(timeout);
            return Ok(Vec::new());
        }
        let mut polls: Vec<libc::pollfd> = self
            .fds
            .iter()
            .map(|(_, fd)| libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
        let ready = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, ms) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(Vec::new());
            }
            bail!("poll failed: {err}");
        }
        // A pidfd stays readable once its process exits, so it is dropped after it fires.
        let mut fired = polls.iter().map(|poll| poll.revents != 0);
        let mut exited = Vec::new();
        self.fds.retain(|(pid, _)| {
            let done = fired.next().unwrap_or(false);
            if done {
                exited.push(*pid);
            }
            !done
        });
        Ok(exited)
    }
}
