# process-arriba

Lists processes with who started each, ends only your own, and pauses busy jobs while a command runs.
For people and coding agents who share a machine.

```
process-arriba list --full 'train\.py'       # who runs it, for how long, how busy
process-arriba kill --full 'train\.py'       # end it, if this session started it
process-arriba pause -- ./bench              # pause busy jobs while ./bench runs
```

- [Install](#install)
- [Commands](#commands): [list](#list), [kill](#kill), [pause](#pause), [status](#status),
  [resume](#resume), [hook](#hook), [upgrade](#upgrade)
- [Choosing processes](#choosing-processes)
- [Exit status](#exit-status)
- [Use with Claude](#use-with-claude)

## Install

Download a binary from the [releases](https://github.com/arriba-tools/process/releases) and put it
on your `PATH`, or build it from source:

```
cargo install --git https://github.com/arriba-tools/process
```

## Commands

| Command | Does |
|---------|------|
| [`list`](#list) | Shows processes with their age, CPU use, and who started them |
| [`kill`](#kill) | Ends processes this session started |
| [`pause`](#pause) | Pauses busy jobs while a command runs |
| [`status`](#status) | Shows what is paused, by whom, and for how long |
| [`resume`](#resume) | Ends a pause early |
| [`hook`](#hook) | Turns down `pkill` and `killall` in Claude Code |
| [`upgrade`](#upgrade) | Installs the latest release |

`list`, `kill`, and `pause` choose processes with a pattern and the
[same options](#choosing-processes). All but `hook` print JSON with `--json`, and `pause` does with
`--dry-run`.

### list

```
process-arriba list [PATTERN] [OPTIONS]
```

```
$ process-arriba list --full 'train\.py|run\.sh'
PID    Parent  Age     CPU     Started by     Command
65390  65378   12m04s  99%     this session   python3 train.py --epochs 90
71204  71190   3h07m   paused  Nightly sweep  python3 train.py --all
65378  1       12m04s  0%      this session   bash ./run.sh
```

- Shows the busiest first. Without a pattern or option, shows every process of yours.
- `CPU` is the share of one CPU over the last second, or `paused` or `stopped`.
- `Started by` is `this session`, another session's name, or `no known session`.
- `--json` gives `pid`, `parent`, `name`, `command`, `age_seconds`, `cpu_percent`, `session`,
  `session_name`, `mine`, `orphan`, `paused`, and `stopped`.

| Example | Shows |
|---------|-------|
| `list node` | Processes named like `node` |
| `list --full 'vite.*8080'` | Those whose command line matches |
| `list --mine --orphans` | What this session left running |
| `list --under 4242 --depth 2` | A process, its children, and its grandchildren |
| `list --above 50%` | What keeps the machine busy |

### kill

```
process-arriba kill <PATTERN | --pid | --under | --children | --orphans> [OPTIONS]
```

| Option | Does |
|--------|------|
| `--dry-run` | Prints what would end, and ends nothing |
| `--limit <N>` | Ends nothing when more than N match, 5 by default |
| `--grace <DURATION>` | Time to end by itself before force is used, 10 s by default |
| `--any` | Also ends what others, or no known session, started |

```
$ process-arriba kill --full 'train\.py'
Ended:
  65390 python3 train.py --epochs 90
Left running:
  71204 python3 train.py --all, started by Nightly sweep
```

`--json` gives the same as `ended`, `failed`, `left`, and `orphaned`, the children that go on alone.

It leaves these running unless `--any` is given:

- processes of another session, or of no known session
- a tmux server or another Claude that holds another session's work

| Example | Ends |
|---------|------|
| `kill --full 'train\.py'` | Matches of this session |
| `kill --pid 4242 --tree` | A process and everything below it |
| `kill --children 4242` | Its direct children only |
| `kill --mine --orphans --limit 12` | What this session left running, up to 12 |
| `ssh box process-arriba kill --any --pid 4242` | One on another machine, where no session is known |

Windows cannot ask a process to end, so there `kill` uses force at once.

### pause

```
process-arriba pause [PATTERN] [OPTIONS] -- COMMAND...
```

| Option | Does |
|--------|------|
| `--above <PERCENT>` | Pauses jobs using more than this share of one CPU, 20% by default |
| `--at-most <DURATION>` | Resumes them after this long even if the command still runs, 2 h by default |
| `--new-jobs` | Also pauses young jobs, and those that turn busy while the command runs |
| `--dry-run` | Prints the jobs it would pause, and pauses none |

```
$ process-arriba pause --full 'train\.py' -- ./bench
Pausing jobs above 20% CPU while ./bench runs
  Paused 65378 bash, the shell that started 65390
  Paused 65390 at 99% CPU: python3 train.py --epochs 90
Resumed 2 processes after 41s
```

- Pauses the jobs that are busy at the start, and what they start later. Other jobs that turn busy
  while the command runs go on, and are listed at the end.
- Says so within seconds when a job ends while it is paused.
- Jobs are resumed when the command ends, after `--at-most`, or if process-arriba is killed.
- Time limits and network connections of a paused job keep running out.

| Never paused | Why |
|--------------|-----|
| Other users' processes, system programs, installed apps | Not jobs |
| Terminals, ssh, tmux, coding agents | They hold sessions |
| Media players | You would hear it |
| What the command itself starts | It is what you measure |
| A job under `timeout` | Its time limit would go on counting and end it |
| A job less than 10 minutes old, unless you choose it or use `--new-jobs` | A coding agent may be waiting for it with a time limit |
| A job in the same process group as the Mac app that started it | macOS could end the app while the job is paused |
| A job whose shell runs in tmux or screen, or runs the `pause` | Its shell cannot stay paused, so the job could be lost |

A job's shell is paused first and resumed last, even when the options leave it out. A shell that sees
its job stop may exit and take the job with it, which is what goes wrong with `kill -STOP`.

On Windows, name apps that must keep running with `--except`. Only Microsoft's own are known there.

### status

```
$ process-arriba status
2 processes paused by this session, for 4s so far and 1h59m more at most: process-arriba pause -- ./bench
  65378 bash ./run.sh
  65390 python3 train.py --epochs 90
```

Check it before you treat a stopped job as broken.

### resume

Resumes everything a pause stopped. The paused-for command goes on.

```
$ process-arriba resume
Resumed 2 processes
```

### hook

A Claude Code hook that turns these down and names what to run instead, also over ssh and in quoted
scripts:

| Turned down | Instead |
|-------------|---------|
| `pkill`, `killall`, `pgrep` with `kill` | `process-arriba kill` |
| `kill -STOP` | `process-arriba pause` |

Add it to `~/.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "process-arriba hook" }] }
    ]
  }
}
```

It does not look into script files.

### upgrade

| Command | Does |
|---------|------|
| `upgrade` | Installs the latest release, checked against GitHub's digest, and exports installed skills again |
| `upgrade --check` | Only says whether a newer release is out |

Set `GH_TOKEN` to lift GitHub's rate limit for anonymous calls.

## Choosing processes

For `list`, `kill`, and `pause`. Each option narrows the choice, except `--tree`, which widens it.

| Option | Chooses |
|--------|---------|
| `PATTERN` | Names that match this regular expression |
| `--full` | Matches patterns against whole command lines |
| `--except <PATTERN>` | Leaves out what matches |
| `--pid <PID>` | This process. Can be repeated |
| `--mine` | What this Claude session started |
| `--orphans` | What a Claude session started and whose parent has ended |
| `--under <PID>` | This process and everything below it |
| `--depth <N>` | With `--under`, only N levels down: 1 for children, 2 for grandchildren |
| `--children <PID>` | Direct children of this process |
| `--tree` | Adds everything below each process chosen |
| `--older-than <DURATION>` | Started longer ago than this, as in `90s` or `2h` |
| `--above <PERCENT>` | Uses more than this share of one CPU |

Never chosen:

- other users' processes
- process-arriba itself, the shell that called it, and everything above that
- with `--full`, a `wait-arriba` that waits for the same pattern

### How sessions are known

- Claude Code puts its session's ID in the environment of each command, and a process keeps it for life.
- process-arriba reads only that variable. Without it, a process belongs to the nearest Claude above it.
- macOS hides the environment of its own programs, so a detached `/bin/sh` can show `no known session`.

## Exit status

| Status | Meaning |
|--------|---------|
| 0 | Done, or nothing matched |
| 1 | process-arriba failed, or `kill` could not end something |
| 2 | Bad arguments |
| 3 | `kill` ended nothing: not this session's, or more than `--limit` |

`pause` ends with its command's status, or 127 or 126 when the command is not found or cannot run.

## Use with Claude

`process-arriba --skill` prints a guide for coding agents that matches the installed version. To
install it as a skill, which `upgrade` then keeps current:

```
mkdir -p ~/.claude/skills
process-arriba --skill export process-arriba | tar -x -C ~/.claude/skills
```

| Command | Prints |
|---------|--------|
| `--skill list` | Each skill's ID and summary |
| `--skill show <ID>` | One skill's `SKILL.md` |
| `--skill export <ID>` | One skill's folder as a tar stream |

These flags follow the [Skillflag](https://github.com/osolmaz/skillflag) convention.

Add these lines to `~/.claude/CLAUDE.md`, and the [hook](#hook) to enforce them:

```
* Use `process-arriba` to find, end, or pause processes. Run `process-arriba --skill` for a guide.
  * `list` rather than `ps` or `pgrep`. It names the Claude session that started each process.
  * `kill` rather than `pkill` or `killall`. It ends only what this session started.
  * `pause -- COMMAND` rather than `kill -STOP`, which can end a job. Check `status` before treating a stopped job as broken.
```

## Development

```
cargo build --release
cargo test
```

## License

MIT
