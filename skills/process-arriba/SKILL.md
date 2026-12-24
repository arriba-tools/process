---
name: process-arriba
description: List processes with the Claude session that started each, end only this session's, and pause a machine's busy jobs while a benchmark or another command runs, with the process-arriba CLI. Use it instead of ps, pgrep, pkill, killall, or kill -STOP to find or end processes, a process's children or orphans, or what this session left running, and to tell whether a stopped process is only paused.
---

# process-arriba

`process-arriba` shows which processes run and who started them, ends only this session's, and pauses
the jobs that keep a machine busy while a command runs. This guide is written for AI agents and
describes the version that printed it.

## Finding Processes

```bash
process-arriba list --full 'train\.py'
process-arriba list --mine
process-arriba list --mine --orphans --older-than 1h
process-arriba list --under 4242 --depth 2
process-arriba --json list --children 4242
```

- Pass a pattern or an option. Without any, `list` prints every process of this user.
- A pattern is a regular expression for the name. Add `--full` to match the whole command line, which
  a script's name is usually in.
- Each option narrows the choice: `--mine`, `--pid PID`, `--under PID`, `--depth N`, `--children
  PID`, `--orphans`, `--older-than 1h`, `--above 20%`, `--except PATTERN`. Only `--tree` widens it,
  to everything below each process chosen.
- `Started by` says "this session", another session's name, or "no known session". Leave alone what
  this session did not start, unless the user asks. "No known session" means unknown, not yours.
- A search never finds itself or the shell that called it.
- Before you finish, `process-arriba list --mine --orphans` shows what you left running.

## Ending Processes

```bash
process-arriba kill --full 'train\.py'
process-arriba kill --pid 4242 --tree
process-arriba kill --mine --orphans --limit 12
```

- Use `kill` rather than `pkill`, `killall`, or `pgrep` with `kill`. Those also match the shell that
  runs them, and the processes of other sessions.
- It takes the same options as `list`, so run `list` first when you are not sure what matches.
- It ends only what this session started, and names who started the rest. Pass `--any` to end those
  too only when the user asks.
- A script's children go on running when only the script ends. Add `--tree` to end them as well.
- It ends none when more than 5 match. Read the list it prints, then pass `--limit` with their number.
- Over ssh nothing counts as this session's. Find what you started there with `list`, then run
  `ssh box process-arriba kill --any --pid 4242`.

| Status | Meaning | Next step |
|--------|---------|-----------|
| 0 | What matches and is this session's has ended, or nothing matches | Go on |
| 1 | Something could not be ended | Read which |
| 3 | Nothing was ended: not this session's, or more than `--limit` | Read the list |

## Pausing Busy Jobs

When a machine never goes idle, pause its jobs for the length of a benchmark. Ask the user first,
since it holds up their work:

```bash
process-arriba pause --dry-run
process-arriba pause -- ./bench
process-arriba pause --full 'train\.py' --except eval -- ./bench
process-arriba pause -- wait-arriba cores --pcore --timeout 5m -- taskset -c {cpus} ./bench
process-arriba resume
```

- `pause` stops this user's processes above `--above`, 20% of one CPU unless set, runs the command,
  and resumes them. System programs, installed apps, media players, terminals, ssh sessions, and
  coding agents are never paused. On Windows only Microsoft's own apps are known as such, so name
  others that must keep running with `--except`.
- Jobs less than 10 minutes old go on running, since another agent may be waiting for them with a time
  limit. So do jobs under `timeout`, and jobs that turn busy while the command runs. Each is named, so
  check for them before trusting a benchmark. A pattern, `--pid`, `--under`, or `--older-than` chooses
  young jobs too.
- `--new-jobs` pauses young jobs and later ones as well. Use it only when no other agent works on the
  machine.
- `--dry-run` lists what it would stop. Show the user that list when you ask.
- A job in a tmux or screen window, started by the shell that runs `pause`, or in the process group of
  a Mac app cannot be paused safely. It is named and goes on running, so check for that before trusting
  a benchmark.
- Never stop jobs with `kill -STOP` instead. A shell with job control then exits with status 147 or
  145 and the job dies. `pause` stops the shell first and resumes it last.
- The jobs are resumed even when the pause is killed, or after `--at-most`, 2 hours unless set. Run
  `process-arriba resume` if everything it started was killed at once.
- A time limit inside a paused job keeps counting, so keep the command short or split it. A job that
  ends while it is paused is named within seconds.
- To pause jobs on another machine, run it there, as in `ssh box process-arriba pause -- ./bench`.
- The options that choose processes work here too, as in `pause --under 4242 --depth 1 -- ./bench`.
- A job that stands still, in state `T`, may be paused. Run `process-arriba status` before you kill or
  restart one. It says what is paused, by whom, and for how long at most.

## Upgrade

`process-arriba upgrade --check` reports whether a newer release is out. `process-arriba upgrade`
installs it in place and exports the installed skill again. Run it only when the user asks.
