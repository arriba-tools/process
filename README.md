# process-arriba

A command line tool that shows which processes run and who started them, ends only your own, and
pauses the jobs keeping a machine busy while a command runs. It is for people and coding agents who
share a machine and must not end or stall each other's work.

```
process-arriba list --full 'train\.py'
process-arriba list --mine --older-than 1h
process-arriba kill --full 'train\.py'
process-arriba pause -- ./bench
process-arriba pause --under 4242 -- ./bench
process-arriba status
```

## Install

Download a binary from the [releases](https://github.com/arriba-tools/process/releases) and put it
on your `PATH`, or build it from source:

```
cargo install --git https://github.com/arriba-tools/process
```

`process-arriba upgrade` replaces the binary with the latest release, once it matches the digest
GitHub publishes for it and runs. It then exports the installed skills again. `--check` only reports
whether a newer release is out. Set `GH_TOKEN` to lift GitHub's rate limit for anonymous calls.

## Use with Claude

`process-arriba --skill` prints a guide written for coding agents: how to choose processes, when
to pause a machine's jobs without losing any, and what each exit status means. It always describes the
installed version.

The guide is a skill, served through the flags of the
[Skillflag](https://github.com/osolmaz/skillflag) convention:

| Command | Prints |
|---------|--------|
| `process-arriba --skill list` | Each skill's ID and summary, or with `--json` its version and digest too |
| `process-arriba --skill show <ID>` | One skill's `SKILL.md` |
| `process-arriba --skill export <ID>` | One skill's directory as a tar stream |

| Skill | Use |
|-------|-----|
| `process-arriba` | The guide to the commands, which `--skill` alone prints |

An agent reads a skill with `show`. To install one instead, unpack an export into the agent's
skills directory, or pipe it to a Skillflag installer:

```
mkdir -p ~/.claude/skills
process-arriba --skill export process-arriba | tar -x -C ~/.claude/skills
```

An installed copy does not follow the binary. `process-arriba upgrade` exports the skills under
`~/.claude/skills` again, and after any other upgrade, export them again yourself.

Add these lines to `~/.claude/CLAUDE.md` so Claude Code reaches for `process-arriba` rather than
`pgrep`, `pkill`, or `kill -STOP`:

```
* Use `process-arriba list` rather than `ps` or `pgrep` to find processes, since it leaves out its own call and names the Claude session that started each. Run `process-arriba --skill` for a guide to the commands.
* Use `process-arriba kill` rather than `pkill` or `killall` to end processes, since it ends only what this session started.
* Use `process-arriba pause -- COMMAND` to pause a machine's busy jobs while a benchmark runs, and `process-arriba resume` to end a pause early. Never stop jobs with `kill -STOP`, since a job's shell may exit and take the job with it. Check `process-arriba status` before treating a stopped job as broken.
```

A hook makes sure of it. `process-arriba hook` reads each command before Claude Code runs it, and
turns down `pkill`, `killall`, `pgrep` with `kill`, and `kill -STOP`, over ssh and in shell strings
too. It does not see inside a script that is saved to a file and run from there. Add it to
`~/.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "process-arriba hook" }] }
    ]
  }
}
```

## Usage

| Command | Does |
|---------|------|
| `list [PATTERN]` | Lists the processes that match, the busiest first, with the age, CPU use, and starter of each |
| `kill [PATTERN]` | Ends the processes that match, if this session started them |
| `pause [PATTERN] -- COMMAND...` | Pauses this user's busy jobs while the command runs, then resumes them |
| `pause --dry-run` | Prints the jobs a pause would stop, and stops none |
| `status` | Prints what is paused now, by whom, and for how long at most |
| `resume` | Resumes the jobs a pause stopped, to end it early or after it was killed |

`--json` makes any of them print JSON.

### Choosing processes

`list`, `kill`, and `pause` choose processes the same way, so `list` shows what the others would act on.
Each option but `--tree` narrows the choice further.

| Option | Chooses |
|--------|---------|
| `PATTERN` | Processes whose name matches this regular expression |
| `--full` | Matches patterns against whole command lines instead |
| `--except <PATTERN>` | Leaves out processes that match |
| `--pid <PID>` | The process with this ID. Can be given more than once |
| `--tree` | Adds everything below each process chosen |
| `--mine` | What this Claude session started |
| `--under <PID>` | This process and everything below it |
| `--depth <N>` | With `--under`, stops N levels down: 1 for its children, 2 for its grandchildren |
| `--children <PID>` | The direct children of this process |
| `--orphans` | What a Claude session started and whose parent has ended since |
| `--older-than <DURATION>` | Processes that started longer ago than this, as in `90s` or `2h` |
| `--above <PERCENT>` | Processes using more than this share of one CPU |

Only this user's processes are chosen. A search never finds itself: process-arriba, the processes
above it, and the shells whose command lines hold the call are left out. With `--full` so is a
`wait-arriba` that waits for what the pattern names.

### Who started a process

Claude Code names its session in the environment of every command it runs, and a process keeps that
for life, even once its parent has ended. process-arriba reads that one variable and shows no other.
A process without it counts as started by the nearest Claude above it.

macOS hides the environment of its own programs. One of those that has lost its parent, such as a
detached `/bin/sh`, is listed under no known session, unless a child of it shows which one.

### Ending processes

`kill` asks each process to end, waits `--grace` (10 seconds by default), and ends by force what is
left. It then says what ended and what still runs. Windows cannot ask, so there it uses force at once.

It ends only what this session started, and says who started the rest. These need `--any`:

- processes of another session, or of no known session
- a terminal multiplexer, or another Claude, that holds the work of another session

`kill` needs a pattern, `--pid`, `--under`, `--children`, or `--orphans`. It ends none when more than
`--limit` match, 5 by default, so a pattern that is too wide does no harm. `--dry-run` prints what
would end.

A session is not known over ssh, so nothing on the other machine counts as its own. List the
processes there, then end them by ID, as in `ssh box process-arriba kill --any --pid 4242`.

### Pausing busy jobs

`pause` is for a benchmark on a machine that never goes idle. A job is busy above `--above`, 20% of
one CPU by default, and jobs that turn busy while the command runs are paused too. The jobs are
resumed when the command ends, after `--at-most` (2 hours by default), or when process-arriba is
stopped or killed. The command's exit status becomes process-arriba's.

Only processes of the user who runs it are paused. System programs, installed apps, terminals,
remote sessions, and coding agents go on running, and so does what the command starts, unless it
detaches within seconds. On Windows compilers and apps are installed in the same place, so only
Microsoft's own apps are known as such, and others need `--except`.

A shell with job control stops waiting for a job that is paused, and may exit and take the job with
it. So the shell that started a job is paused before it and resumed after it, even when `--under` or
`--children` leaves that shell out. A job is left running, and named, when its shell cannot stay
paused: when that shell also runs `pause`, or sits in a tmux or screen window, which resumes it at
once.

A paused job is not harmed, but clocks go on: a time limit on it, or a server it talks to, may run
out. Run `process-arriba status` before treating a stopped job as broken. The list it reads is
`~/.local/state/process-arriba/pause.json`, under `$XDG_STATE_HOME` instead of `~/.local/state` when
that is set, or in `%LOCALAPPDATA%\process-arriba` on Windows.

To pause jobs on another machine, run the command there, as in
`ssh box process-arriba pause -- ./bench`.

## Exit status

| Status | Meaning |
|--------|---------|
| 0 | Done |
| 1 | process-arriba failed, or `kill` could not end something |
| 2 | Bad arguments |
| 3 | `kill` ended nothing, since it is not this session's or more than `--limit` match |

A pause ends with the status of the command after `--`, or with 127 or 126 when that command cannot
be found or run.

## Development

```
cargo build --release
cargo test
```

## License

MIT
