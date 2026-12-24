//! Processes on Windows, from Toolhelp and the native process calls.

use anyhow::{Result, bail};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::process::CommandExt;
use std::process::{Command, ExitCode, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessBasicInformation, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    STATUS_INFO_LENGTH_MISMATCH, STILL_ACTIVE, UNICODE_STRING, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, GetCurrentProcess,
    GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject,
};

use super::{ProcInfo, Task, parse};

fn processes() -> Result<Vec<ProcInfo>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        bail!(
            "CreateToolhelp32Snapshot failed: {}",
            std::io::Error::last_os_error()
        );
    }
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut out = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let pid = entry.th32ProcessID;
        out.push(ProcInfo {
            pid,
            ppid: entry.th32ParentProcessID,
            name: String::from_utf16_lossy(&entry.szExeFile[..end]),
        });
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    Ok(out)
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtSuspendProcess(process: HANDLE) -> i32;
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// A handle closed when it is dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: u32, access: u32) -> io::Result<Owned> {
    let handle = unsafe { OpenProcess(access, 0, pid) };
    match handle.is_null() {
        true => Err(io::Error::last_os_error()),
        false => Ok(Owned(handle)),
    }
}

/// The user a process runs as, as the words of a buffer that starts with a TOKEN_USER.
fn user(process: HANDLE) -> Option<Vec<u64>> {
    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = Owned(token);
    let mut buf = vec![0u64; 32];
    let mut len = 0u32;
    let size = (buf.len() * 8) as u32;
    let read =
        unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), size, &mut len) };
    (read != 0).then_some(buf)
}

fn same_user(a: &[u64], b: &[u64]) -> bool {
    let sid = |buf: &[u64]| unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    unsafe { EqualSid(sid(a), sid(b)) != 0 }
}

/// When a process started, and the CPU time it has used, in units of 100 ns.
fn times(process: HANDLE) -> Option<(u64, u64)> {
    let mut times = [FILETIME::default(); 4];
    let [started, ended, kernel, in_user] = &mut times;
    if unsafe { GetProcessTimes(process, started, ended, kernel, in_user) } == 0 {
        return None;
    }
    let [started, _, kernel, in_user] =
        times.map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime));
    Some((started, kernel + in_user))
}

/// When a process started, or None once it has ended.
pub fn started(pid: u32) -> Option<u64> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let (started, _) = times(process.0)?;
    alive(pid).then_some(started)
}

/// The time since a process started, which Windows gives in units of 100 ns since 1601.
pub fn age(started: u64) -> Duration {
    let mut now = FILETIME::default();
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let now = u64::from(now.dwHighDateTime) << 32 | u64::from(now.dwLowDateTime);
    Duration::from_nanos(now.saturating_sub(started).saturating_mul(100))
}

/// Read a value from another process, at an address in its memory.
fn peek(process: HANDLE, at: usize) -> Option<usize> {
    let mut value = 0usize;
    let to = (&raw mut value).cast();
    let size = size_of::<usize>();
    let read =
        unsafe { ReadProcessMemory(process, at as *const _, to, size, std::ptr::null_mut()) };
    (read != 0).then_some(value)
}

/// The Claude session a process's environment names. Its process environment block (PEB) leads to it,
/// through fields whose places are the same in every 64-bit Windows.
pub fn session(pid: u32) -> Option<String> {
    const PARAMETERS: usize = 0x20;
    const ENVIRONMENT: usize = 0x80;
    const ENVIRONMENT_SIZE: usize = 0x3f0;
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ).ok()?;
    // The PEB's address is the second of these fields.
    let mut basic = [0usize; 6];
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            ProcessBasicInformation,
            basic.as_mut_ptr().cast(),
            size_of_val(&basic) as u32,
            std::ptr::null_mut(),
        )
    };
    if status < 0 || basic[1] == 0 {
        return None;
    }
    let parameters = peek(process.0, basic[1] + PARAMETERS)?;
    let from = peek(process.0, parameters + ENVIRONMENT)?;
    let size = peek(process.0, parameters + ENVIRONMENT_SIZE)?;
    let mut text = vec![0u16; size.min(1 << 20) / 2];
    let read = unsafe {
        let to = text.as_mut_ptr().cast();
        ReadProcessMemory(
            process.0,
            from as *const _,
            to,
            text.len() * 2,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return None;
    }
    parse::session(String::from_utf16_lossy(&text).as_bytes())
}

/// Windows does not say which processes are suspended, so none is marked as stopped.
pub fn tasks() -> Result<Vec<Task>> {
    let Some(me) = user(unsafe { GetCurrentProcess() }) else {
        bail!(
            "Failed to read this process's user: {}",
            io::Error::last_os_error()
        );
    };
    let mut out = Vec::new();
    for ProcInfo { pid, ppid, name } in processes()? {
        let Ok(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            continue;
        };
        let Some((started, used)) = times(process.0) else {
            continue;
        };
        out.push(Task {
            pid,
            ppid,
            name,
            started,
            cpu: Duration::from_nanos(used * 100),
            mine: user(process.0).is_some_and(|user| same_user(&user, &me)),
            stopped: false,
            bound: false,
            path: program(process.0),
        });
    }
    Ok(out)
}

/// The path of a process's program.
fn program(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let read = unsafe {
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    };
    (read != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

pub fn suspend(pid: u32) -> io::Result<()> {
    let process = open(pid, PROCESS_SUSPEND_RESUME)?;
    match unsafe { NtSuspendProcess(process.0) } {
        0.. => Ok(()),
        status => Err(io::Error::other(format!(
            "NtSuspendProcess failed with {status:#x}"
        ))),
    }
}

/// Windows cannot ask a process without a window to end, so this ends it at once.
pub fn ask_to_end(pid: u32) -> io::Result<()> {
    force_to_end(pid)
}

pub fn force_to_end(pid: u32) -> io::Result<()> {
    let process = open(pid, PROCESS_TERMINATE)?;
    match unsafe { TerminateProcess(process.0, 1) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Resume a process, where one that has just exited needs nothing.
pub fn resume(pid: u32) -> io::Result<()> {
    let Ok(process) = open(pid, PROCESS_SUSPEND_RESUME) else {
        return Ok(());
    };
    match unsafe { NtResumeProcess(process.0) } {
        0.. => Ok(()),
        status => Err(io::Error::other(format!(
            "NtResumeProcess failed with {status:#x}"
        ))),
    }
}

/// Start a command without this console, and outside this job where the job allows that, so that
/// ending either does not end it.
pub fn detach(command: &mut Command) -> io::Result<()> {
    let alone = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    command
        .creation_flags(alone | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .or_else(|_| command.creation_flags(alone).spawn())
        .map(|_| ())
}

/// SIGINT, which Ctrl-C and Ctrl-Break stand for.
const INTERRUPT: i32 = 2;

static CAUGHT: AtomicBool = AtomicBool::new(false);

/// Note a Ctrl-C rather than end before the jobs are resumed.
pub fn catch_signals() {
    unsafe extern "system" fn catch(event: u32) -> i32 {
        let interrupt = matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT);
        CAUGHT.fetch_or(interrupt, Ordering::Relaxed);
        i32::from(interrupt)
    }
    unsafe { SetConsoleCtrlHandler(Some(catch), 1) };
}

pub fn caught_signal() -> Option<i32> {
    CAUGHT.swap(false, Ordering::Relaxed).then_some(INTERRUPT)
}

/// The console sends its events to the command by itself.
pub fn pass_on(_signal: i32, _pid: u32) {}

/// End with a command's status, which is 32 bits wide, more than ExitCode carries.
pub fn exit_as(status: ExitStatus) -> ExitCode {
    std::process::exit(status.code().unwrap_or(1))
}

/// A process's command line, readable for processes the user may query.
pub fn cmdline(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let query = |buf: &mut Vec<u64>, len: &mut u32| unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            len,
        )
    };
    let mut buf = vec![0u64; 512];
    let mut len = 0u32;
    let mut status = query(&mut buf, &mut len);
    if status == STATUS_INFO_LENGTH_MISMATCH {
        buf = vec![0u64; (len as usize).div_ceil(8)];
        status = query(&mut buf, &mut len);
    }
    unsafe { CloseHandle(handle) };
    if status < 0 {
        return None;
    }
    // The buffer starts with a UNICODE_STRING that points into the rest of it.
    let text = unsafe { &*buf.as_ptr().cast::<UNICODE_STRING>() };
    if text.Buffer.is_null() {
        return None;
    }
    let chars = unsafe { std::slice::from_raw_parts(text.Buffer, text.Length as usize / 2) };
    Some(String::from_utf16_lossy(chars))
}

fn alive(pid: u32) -> bool {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        // A protected process cannot be opened, but it exists.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let mut code = 0u32;
    let read = unsafe { GetExitCodeProcess(handle, &mut code) } != 0;
    unsafe { CloseHandle(handle) };
    !read || code == STILL_ACTIVE as u32
}

/// Process handles, which become signaled when their process exits.
pub struct PidWatch {
    handles: Vec<(u32, HANDLE)>,
}

/// The most handles one wait takes.
const MAXIMUM_WAIT_OBJECTS: usize = 64;

impl PidWatch {
    /// A watch over `pids`. Those that cannot be opened, or past the first 64, are left to polling.
    pub fn new(pids: &[u32]) -> Result<PidWatch> {
        let handles = pids
            .iter()
            .map(|&pid| (pid, unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) }))
            .filter(|(_, handle)| !handle.is_null())
            .take(MAXIMUM_WAIT_OBJECTS)
            .collect();
        Ok(PidWatch { handles })
    }

    /// Sleep up to `timeout`, or until a watched process exits, and return those that exited.
    pub fn wait(&mut self, timeout: Duration) -> Result<Vec<u32>> {
        if self.handles.is_empty() {
            std::thread::sleep(timeout);
            return Ok(Vec::new());
        }
        let ms = timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32;
        let handles: Vec<HANDLE> = self.handles.iter().map(|(_, handle)| *handle).collect();
        let got = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
        if got == WAIT_FAILED {
            bail!(
                "WaitForMultipleObjects failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // A handle stays signaled once its process exits, so it is closed after it fires.
        let mut exited = Vec::new();
        self.handles.retain(|&(pid, handle)| {
            let done = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
            if done {
                unsafe { CloseHandle(handle) };
                exited.push(pid);
            }
            !done
        });
        Ok(exited)
    }
}

impl Drop for PidWatch {
    fn drop(&mut self) {
        for &(_, handle) in &self.handles {
            unsafe { CloseHandle(handle) };
        }
    }
}
