//! Readers for the text and buffers the kernel hands out, kept apart from the calls that fetch
//! them so their tests run on every OS.

/// The name, state, and parent of a process from /proc/PID/stat. The name sits in parentheses and
/// may hold spaces and parentheses itself, so it ends at the last one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn pid_stat(text: &str) -> Option<(String, char, u32)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?.to_string();
    let mut rest = text.get(close + 1..)?.split_whitespace();
    let state = rest.next()?.chars().next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some((name, state, ppid))
}

/// The CPU time a process has used and when it started, in clock ticks, from /proc/PID/stat.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn pid_times(text: &str) -> Option<(u64, u64)> {
    let fields: Vec<&str> = text
        .get(text.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    let at = |i: usize| fields.get(i)?.parse::<u64>().ok();
    Some((at(11)? + at(12)?, at(19)?))
}

/// The arguments in a macOS KERN_PROCARGS2 buffer: the argument count, the executable's path,
/// NUL padding, then the arguments, each ending in a NUL.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn procargs2(buf: &[u8]) -> Option<String> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    let rest = &buf[4..];
    let mut at = rest.iter().position(|&b| b == 0)?;
    while rest.get(at) == Some(&0) {
        at += 1;
    }
    let args: Vec<String> = rest[at..]
        .split(|&b| b == 0)
        .take(usize::try_from(argc).ok()?)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (!args.is_empty()).then(|| args.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_stat_handles_parentheses_in_names() {
        let text = "4242 (my (odd) prog) S 17 4242 4242 0 -1 4194560";
        assert_eq!(pid_stat(text), Some(("my (odd) prog".to_string(), 'S', 17)));
        assert_eq!(pid_stat("garbage"), None);
    }

    #[test]
    fn pid_times_adds_user_and_system_time() {
        let text = "42 (a) b) R 1 42 42 0 -1 4194304 9 8 7 6 300 45 3 2 39 19 4 0 987654 1 2";
        assert_eq!(pid_times(text), Some((345, 987654)));
        assert_eq!(pid_times("42 (a) R 1"), None);
    }

    #[test]
    fn procargs2_joins_the_arguments_after_the_path() {
        let mut buf = 3i32.to_ne_bytes().to_vec();
        buf.extend(b"/usr/bin/python3\0\0\0\0python3\0run.py\0--fast\0PATH=/bin\0");
        assert_eq!(procargs2(&buf).as_deref(), Some("python3 run.py --fast"));
        assert_eq!(procargs2(&[1, 0]), None);
    }
}
