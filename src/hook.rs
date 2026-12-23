//! A Claude Code hook that turns down pkill, killall, and kill -STOP, and names what to run instead.

use anyhow::Result;
use serde_json::{Value, json};
use std::io::Read;

const KILL: &str = "pkill, killall, and pgrep with kill also match the shell that runs them and the \
processes of other sessions. Use `process-arriba kill --full PATTERN`, which ends only what this \
session started, or `--pid PID`. `process-arriba list` takes the same options and shows what would \
end. On another machine, run it there, or end exact processes with `kill PID`.";

const STOP: &str = "A shell may exit when its job is stopped, and end the job with it. Use \
`process-arriba pause PATTERN -- COMMAND`, or `--pid PID`, which pauses jobs while a command runs \
and resumes them.";

/// Programs that run what they are given as a shell command.
const RUNNERS: [&str; 9] = [
    "bash", "dash", "eval", "fly", "flyctl", "hc", "sh", "ssh", "zsh",
];

/// Words that a command may follow.
const WRAPPERS: [&str; 22] = [
    "!",
    "{",
    "caffeinate",
    "command",
    "do",
    "elif",
    "else",
    "env",
    "exec",
    "gtimeout",
    "if",
    "nice",
    "nohup",
    "setsid",
    "stdbuf",
    "sudo",
    "then",
    "time",
    "timeout",
    "until",
    "while",
    "xargs",
];

pub fn run() -> Result<()> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    let call: Value = serde_json::from_str(&text).unwrap_or_default();
    let command = call["tool_input"]["command"].as_str().unwrap_or_default();
    if let Some(reason) = refusal(command) {
        let decision = json!({
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        });
        println!("{}", json!({ "hookSpecificOutput": decision }));
    }
    Ok(())
}

/// One command of a shell script, without its operators.
#[derive(Default)]
struct Simple {
    words: Vec<String>,
    /// What a here-document gives it to read.
    input: String,
    /// Whether it reads what the command before it prints.
    piped: bool,
}

/// Why a shell command should not run, if it should not.
fn refusal(script: &str) -> Option<&'static str> {
    let (commands, nested) = parse(script);
    let mut finds = false;
    for command in &commands {
        let (program, args, wrapped) = program(&command.words);
        finds = command.piped && finds || matches!(program, "pgrep" | "ps");
        match program {
            "pkill" | "killall" => return Some(KILL),
            "kill" if args.iter().any(|arg| arg.contains("pgrep")) || wrapped && finds => {
                return Some(KILL);
            }
            "kill" if stops(args) => return Some(STOP),
            _ if RUNNERS.contains(&program) => {
                if args
                    .iter()
                    .any(|arg| matches!(name(arg), "pkill" | "killall"))
                {
                    return Some(KILL);
                }
                let scripts = args.iter().filter(|arg| arg.contains(char::is_whitespace));
                let mut scripts = scripts.chain([&command.input]);
                if let Some(reason) = scripts.find_map(|script| refusal(script)) {
                    return Some(reason);
                }
            }
            _ => {}
        }
    }
    nested.iter().find_map(|script| refusal(script))
}

fn stops(args: &[String]) -> bool {
    let signal = match args {
        [flag, signal, ..] if flag == "-s" || flag == "-n" => signal,
        [signal, ..] => signal.strip_prefix('-').unwrap_or_default(),
        [] => return false,
    };
    let signal = signal.to_uppercase();
    let stop = if cfg!(target_os = "macos") {
        "17"
    } else {
        "19"
    };
    matches!(signal.trim_start_matches("SIG"), "STOP" | "TSTP") || signal == stop
}

/// A program's name without its folder.
fn name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The program a command runs, its arguments, and whether xargs gives it more of them.
fn program(words: &[String]) -> (&str, &[String], bool) {
    let mut at = 0;
    let mut xargs = false;
    let mut wrapped = false;
    while let Some(word) = words.get(at) {
        let assigns = word.split_once('=').is_some_and(|(variable, _)| {
            !variable.is_empty()
                && variable
                    .chars()
                    .all(|c| c == '_' || c.is_ascii_alphanumeric())
        });
        let option = wrapped && word.starts_with('-');
        let number = wrapped && word.starts_with(|c: char| c.is_ascii_digit());
        if WRAPPERS.contains(&name(word)) {
            wrapped = true;
            xargs |= name(word) == "xargs";
        } else if !(assigns || option || number) {
            return (name(word), &words[at + 1..], xargs);
        }
        // These options of sudo, nice, timeout, and xargs take a value.
        let valued = option && matches!(word.as_str(), "-u" | "-g" | "-I" | "-s" | "-k" | "-E");
        at += if valued { 2 } else { 1 };
    }
    ("", &[], xargs)
}

/// The commands of a script, and the scripts in the $(...) and `...` inside it.
fn parse(script: &str) -> (Vec<Simple>, Vec<String>) {
    let mut commands = vec![Simple::default()];
    let mut nested = Vec::new();
    let mut heredocs: Vec<(usize, String)> = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut rest = script;
    while let Some(c) = rest.chars().next() {
        let whole = rest;
        rest = &rest[c.len_utf8()..];
        if quoted && c == '"' {
            quoted = false;
            continue;
        }
        if c == '\\' {
            let next = rest.chars().next().unwrap_or(' ');
            rest = &rest[next.len_utf8().min(rest.len())..];
            if next != '\n' {
                word.get_or_insert_default().push(next);
            }
            continue;
        }
        let inner = match c {
            '`' => rest.split_once('`'),
            '$' if rest.starts_with('(') => Some(closed(&rest[1..])),
            _ => None,
        };
        if let Some((inside, after)) = inner {
            word.get_or_insert_default()
                .push_str(&whole[..whole.len() - after.len()]);
            nested.push(inside.to_string());
            rest = after;
            continue;
        }
        if quoted {
            word.get_or_insert_default().push(c);
            continue;
        }
        let last = commands.len() - 1;
        match c {
            '"' => {
                quoted = true;
                word.get_or_insert_default();
            }
            '\'' => {
                let (inside, after) = rest.split_once('\'').unwrap_or((rest, ""));
                word.get_or_insert_default().push_str(inside);
                rest = after;
            }
            '#' if word.is_none() => rest = &rest[rest.find('\n').unwrap_or(rest.len())..],
            '<' if rest.starts_with('<') && !rest.starts_with("<<") => {
                let after = rest[1..]
                    .trim_start_matches('-')
                    .trim_start_matches([' ', '\t']);
                let end = after.find(|c: char| c.is_whitespace() || ";|&)<>".contains(c));
                let (end, after) = after.split_at(end.unwrap_or(after.len()));
                heredocs.push((last, end.replace(['\'', '"', '\\'], "")));
                rest = after;
            }
            // Part of a redirection, as in 2>&1 or &>.
            '&' if rest.starts_with('>') || word.as_ref().is_some_and(|w| w.ends_with('>')) => {
                word.get_or_insert_default().push(c);
            }
            ' ' | '\t' | '\r' => commands[last].words.extend(word.take()),
            '\n' | ';' | '|' | '&' | '(' | ')' => {
                commands[last].words.extend(word.take());
                if c == '\n' {
                    for (command, end) in heredocs.drain(..) {
                        let (body, after) = document(rest, &end);
                        commands[command].input.push_str(body);
                        rest = after;
                    }
                }
                let piped = c == '|' && !rest.starts_with('|');
                commands.push(Simple {
                    piped: piped
                        || c == '\n' && commands[last].words.is_empty() && commands[last].piped,
                    ..Simple::default()
                });
                rest = rest.strip_prefix(['|', '&']).unwrap_or(rest);
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    commands
        .last_mut()
        .expect("one was there from the start")
        .words
        .extend(word);
    commands.retain(|command| !command.words.is_empty());
    (commands, nested)
}

/// Split after the parenthesis that closes the one before `text`.
fn closed(text: &str) -> (&str, &str) {
    let mut depth = 1;
    let mut quote = None;
    for (at, c) in text.char_indices() {
        match (quote, c) {
            (Some(open), _) if open == c => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (&text[..at], &text[at + 1..]);
        }
    }
    (text, "")
}

/// Split a here-document from what follows the line that ends it.
fn document<'a>(text: &'a str, end: &str) -> (&'a str, &'a str) {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == end {
            return (&text[..at], &text[at + line.len()..]);
        }
        at += line.len();
    }
    (text, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killing_by_pattern_is_turned_down_wherever_it_runs() {
        for script in [
            "pkill -f train.py",
            "cd /x && /usr/bin/pkill train; echo done",
            "sleep 1 & killall node",
            "sudo -u me pkill train",
            "FOO=1 nohup timeout 5 pkill train",
            "if pgrep x; then pkill x; fi",
            "kill $(pgrep -f train)",
            "kill -9 `pgrep train`",
            "echo \"$(pkill train)\"",
            "pgrep -f train | xargs -r kill -9",
            "pgrep -f train 2>&1 | xargs kill",
            "pgrep train |\n  xargs kill",
            "ps aux | grep train | awk '{print $2}' | xargs kill",
            "ssh box 'cd /x; pkill -f train'",
            "ssh box pkill -f train",
            "ssh box bash -s <<'EOF'\necho hi\npkill train\nEOF",
            "bash -c \"sleep 1; killall node\"",
            "x=$(ssh box \"pkill train\")",
        ] {
            assert_eq!(refusal(script), Some(KILL), "{script}");
        }
    }

    #[test]
    fn stopping_a_job_is_turned_down() {
        for script in [
            "kill -STOP 5",
            "kill -s SIGSTOP 5",
            "ssh box 'kill -TSTP 5'",
        ] {
            assert_eq!(refusal(script), Some(STOP), "{script}");
        }
    }

    #[test]
    fn a_mention_is_not_a_call() {
        for script in [
            "grep -rn pkill src | head",
            "git commit -m 'fix: do not pkill; use a PID'",
            "echo \"never pkill; or killall\"",
            "cat > notes.md <<'EOF'\npkill is unsafe\nkillall too\nEOF\necho done",
            "# pkill train\nls",
            "man pkill",
            "kill 4242",
            "kill -9 $pid",
            "cat job.pid | xargs kill",
            "ps aux; cat job.pid | xargs kill",
            "process-arriba kill --full 'pkill'",
            "echo it\\'s; ls 'a;pkill b'",
            "cat <<< pkill",
            "",
        ] {
            assert_eq!(refusal(script), None, "{script}");
        }
    }

    #[test]
    fn unfinished_scripts_are_read_to_their_end() {
        for script in [
            "echo '",
            "echo \"$(",
            "cat <<EOF\nx",
            "echo \\",
            "`",
            "$(",
            "<<",
        ] {
            assert_eq!(refusal(script), None, "{script}");
        }
    }
}
