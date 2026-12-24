//! What each operating system reports of its processes, and how it stops them.
//!
//! Each backend offers the same calls:
//!
//! - `PidWatch`, which sleeps until a watched process exits
//! - `tasks()`, every process with its owner, start, and CPU time, and `cmdline(pid)`
//! - `started(pid)`, when a running process started, and `age(started)`, how long ago that was
//! - `session(pid)`, the Claude session its environment names
//! - `ask_to_end(pid)` and `force_to_end(pid)`
//! - `suspend(pid)` and `resume(pid)`, and `detach(command)`, which starts one that outlives this
//! - `catch_signals()`, `caught_signal()`, `pass_on(signal, pid)`, and `exit_as(status)`

use std::time::Duration;

mod parse;
pub use parse::SESSION_VAR;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("process-arriba reads processes on Linux, macOS, and Windows only");

/// One running process.
struct ProcInfo {
    pid: u32,
    ppid: u32,
    name: String,
}

/// One process, as the commands look at it.
pub struct Task {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    /// When it started, in the units each OS counts in.
    pub started: u64,
    /// The CPU time it has used, zero for another user's process where that is not readable.
    pub cpu: Duration,
    /// Whether it runs as this user.
    pub mine: bool,
    pub stopped: bool,
    /// Whether macOS could end its whole process group, app and all, while it is stopped.
    pub bound: bool,
    /// The program's path, when readable.
    pub path: Option<String>,
}
