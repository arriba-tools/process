---
name: process-arriba
description: List processes with the Claude session that started each, and pause a machine's busy jobs while a benchmark or another command runs, with the process-arriba CLI. Use it instead of ps, pgrep, or kill -STOP to find processes, a process's children or orphans, or what this session left running, and to tell whether a stopped process is only paused.
---

# process-arriba

`process-arriba` shows which processes run and who started them, and pauses the jobs that keep a
machine busy while a command runs. This guide is written for AI agents and describes the version that
printed it.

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
- Each option narrows the choice: `--mine`, `--under PID`, `--depth N`, `--children PID`, `--orphans`,
  `--older-than 1h`, `--above 20%`, `--except PATTERN`.
- `Started by` says "this session", another session's name, or "no known session". Leave alone what
  this session did not start, unless the user asks. "No known session" means unknown, not yours.
- A search never finds itself or the shell that called it.
- Before you finish, `process-arriba list --mine --orphans` shows what you left running.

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
  and resumes them. It keeps looking for new ones while the command runs. System programs, installed
  apps, terminals, ssh sessions, and coding agents are never paused. On Windows only Microsoft's own
  apps are known as such, so name others that must keep running with `--except`.
- `--dry-run` lists what it would stop. Show the user that list when you ask.
- A job in a tmux or screen window, or started by the shell that runs `pause`, cannot be paused
  safely. It is named and goes on running, so check for that before trusting a benchmark.
- Never stop jobs with `kill -STOP` instead. A shell with job control then exits with status 147 or
  145 and the job dies. `pause` stops the shell first and resumes it last.
- The jobs are resumed even when the pause is killed, or after `--at-most`, 2 hours unless set. Run
  `process-arriba resume` if everything it started was killed at once.
- A time limit on a paused job keeps counting, so keep the command short or split it.
- To pause jobs on another machine, run it there, as in `ssh box process-arriba pause -- ./bench`.
- The options that choose processes work here too, as in `pause --under 4242 --depth 1 -- ./bench`.
- A job that stands still, in state `T`, may be paused. Run `process-arriba status` before you kill or
  restart one. It says what is paused, by whom, and for how long at most.

## Upgrade

`process-arriba upgrade --check` reports whether a newer release is out. `process-arriba upgrade`
installs it in place and exports the installed skill again. Run it only when the user asks.
