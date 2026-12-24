//! Processes on macOS, from libproc and sysctl.

use anyhow::{Result, bail};
use std::collections::HashSet;
use std::mem::{size_of, zeroed};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{ProcInfo, Task, parse};

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebase) -> libc::c_int;
}

#[repr(C)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

/// The BSD info of a process, which carries its parent, name, and state.
fn bsd_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    (read == size).then_some(info)
}

/// The state of a process that has exited but not been reaped.
const SZOMB: u32 = 5;

fn processes() -> Result<Vec<ProcInfo>> {
    let room = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if room <= 0 {
        bail!("proc_listallpids failed");
    }
    // Room for processes that start between the two calls.
    let mut pids = vec![0 as libc::c_int; room as usize + 64];
    let bytes = (pids.len() * size_of::<libc::c_int>()) as libc::c_int;
    let found = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if found <= 0 {
        bail!("proc_listallpids failed");
    }
    pids.truncate(found as usize);
    let mut out = Vec::new();
    for pid in pids
        .into_iter()
        .filter(|&pid| pid > 0)
        .map(|pid| pid as u32)
    {
        let Some(info) = bsd_info(pid) else { continue };
        if info.pbi_status == SZOMB {
            continue;
        }
        // The longer name, when the kernel kept one, then the 16-byte command name.
        let name = match info.pbi_name[0] {
            0 => c_chars(&info.pbi_comm),
            _ => c_chars(&info.pbi_name),
        };
        out.push(ProcInfo {
            pid,
            ppid: info.pbi_ppid,
            name,
        });
    }
    Ok(out)
}

fn c_chars(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The state of a process that a signal has stopped.
const SSTOP: u32 = 4;

fn start_of(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
}

/// When a process started, or None once it has ended.
pub fn started(pid: u32) -> Option<u64> {
    let info = bsd_info(pid)?;
    (info.pbi_status != SZOMB).then(|| start_of(&info))
}

/// The time since a process started, which macOS gives in microseconds since 1970.
pub fn age(started: u64) -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
        .saturating_sub(Duration::from_micros(started))
}

/// Unknown for macOS's own programs, such as /bin/sh, whose environment it hides.
pub fn session(pid: u32) -> Option<String> {
    parse::session(parse::procargs2_environ(&procargs2(pid)?)?)
}

/// The process groups that macOS would hang up if an orphan in them ended while a member is stopped.
///
/// A group that launchd started counts launchd as its one link to a parent. Each orphan that ends
/// takes a link away, though none was added when launchd became its parent. Once no link is left, every
/// member gets a SIGHUP if any is stopped. That happens once, so a group at zero or below is safe.
fn bound_groups(infos: &[libc::proc_bsdinfo], with_launchd: impl Fn(u32) -> bool) -> HashSet<u32> {
    infos
        .iter()
        .filter(|info| info.pbi_ppid == 1 && info.pbi_pjobc as i32 > 0)
        .filter(|info| with_launchd(info.pbi_pid))
        .map(|info| info.pbi_pgid)
        .collect()
}

/// Whether a process is in the session of launchd, where terminals and ssh start their own.
fn with_launchd(pid: u32) -> bool {
    unsafe { libc::getsid(pid as libc::pid_t) == 1 }
}

pub fn tasks() -> Result<Vec<Task>> {
    let me = unsafe { libc::geteuid() };
    let mut out = Vec::new();
    let mut infos = Vec::new();
    for ProcInfo { pid, ppid, name } in processes()? {
        let Some(info) = bsd_info(pid) else { continue };
        let mine = info.pbi_uid == me;
        out.push(Task {
            pid,
            ppid,
            name,
            started: start_of(&info),
            cpu: mine.then(|| cpu_time(pid)).flatten().unwrap_or_default(),
            mine,
            stopped: info.pbi_status == SSTOP,
            bound: false,
            path: mine.then(|| program(pid)).flatten(),
        });
        infos.push(info);
    }
    let bound = bound_groups(&infos, with_launchd);
    for (task, info) in out.iter_mut().zip(&infos) {
        task.bound = bound.contains(&info.pbi_pgid);
    }
    Ok(out)
}

/// Nanoseconds per tick of the clock that times processes, 125/3 on Apple silicon.
fn tick() -> f64 {
    static TICK: OnceLock<f64> = OnceLock::new();
    *TICK.get_or_init(|| {
        let mut base = MachTimebase { numer: 1, denom: 1 };
        unsafe { mach_timebase_info(&mut base) };
        f64::from(base.numer) / f64::from(base.denom.max(1))
    })
}

fn cpu_time(pid: u32) -> Option<Duration> {
    let mut info: libc::proc_taskinfo = unsafe { zeroed() };
    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut info).cast(),
            size,
        )
    };
    let ticks = info.pti_total_user + info.pti_total_system;
    (read == size).then(|| Duration::from_nanos((ticks as f64 * tick()) as u64))
}

/// The path of a process's program.
fn program(pid: u32) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    (len > 0).then(|| String::from_utf8_lossy(&buf[..len as usize]).into_owned())
}

pub fn cmdline(pid: u32) -> Option<String> {
    parse::procargs2(&procargs2(pid)?)
}

/// A process's KERN_PROCARGS2 buffer, readable for the user's own processes.
fn procargs2(pid: u32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size = 0usize;
    let sizing = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if sizing != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

/// Processes watched through a kqueue, which reports each one's exit.
pub struct PidWatch {
    kq: libc::c_int,
    left: usize,
}

impl PidWatch {
    /// A watch over `pids`. Another user's processes cannot be watched, and are left to polling.
    pub fn new(pids: &[u32]) -> Result<PidWatch> {
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            bail!("kqueue failed: {}", std::io::Error::last_os_error());
        }
        let mut watch = PidWatch { kq, left: 0 };
        for &pid in pids {
            let mut change: libc::kevent = unsafe { zeroed() };
            change.ident = pid as libc::uintptr_t;
            change.filter = libc::EVFILT_PROC;
            change.flags = libc::EV_ADD | libc::EV_ONESHOT;
            change.fflags = libc::NOTE_EXIT;
            let added =
                unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
            if added == 0 {
                watch.left += 1;
            }
        }
        Ok(watch)
    }

    /// Sleep up to `timeout`, or until a watched process exits, and return those that exited.
    pub fn wait(&mut self, timeout: Duration) -> Result<Vec<u32>> {
        if self.left == 0 {
            std::thread::sleep(timeout);
            return Ok(Vec::new());
        }
        let mut events: [libc::kevent; 16] = unsafe { zeroed() };
        let limit = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as libc::c_long,
        };
        let fired = unsafe {
            libc::kevent(
                self.kq,
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as libc::c_int,
                &limit,
            )
        };
        if fired < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                return Ok(Vec::new());
            }
            bail!("kevent failed: {err}");
        }
        // Each event was added once only, so it never fires again.
        let exited: Vec<u32> = events[..fired as usize]
            .iter()
            .map(|event| event.ident as u32)
            .collect();
        self.left = self.left.saturating_sub(exited.len());
        Ok(exited)
    }
}

impl Drop for PidWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.kq) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(pid: u32, ppid: u32, group: u32, links: i32) -> libc::proc_bsdinfo {
        let mut info: libc::proc_bsdinfo = unsafe { zeroed() };
        info.pbi_pid = pid;
        info.pbi_ppid = ppid;
        info.pbi_pgid = group;
        info.pbi_pjobc = links as u32;
        info
    }

    #[test]
    fn only_groups_that_launchd_still_holds_are_bound() {
        let infos = [
            info(10, 1, 10, 1),
            info(11, 10, 10, 1),
            // Orphans have ended in these two.
            info(20, 1, 20, 0),
            info(30, 1, 30, -2),
            // A job with a group of its own.
            info(40, 11, 40, 1),
            // An orphan of a terminal.
            info(50, 1, 49, 1),
        ];
        let bound = bound_groups(&infos, |pid| pid != 50);
        assert_eq!(bound, HashSet::from([10]));
    }
}
