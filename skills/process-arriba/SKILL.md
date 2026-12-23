---
name: process-arriba
description: Pause a machine's busy jobs while a benchmark or another command runs, then resume them, with the process-arriba CLI. Use it instead of kill -STOP, which can end the jobs, whenever a machine never goes idle. Also use it to tell whether a stopped process is only paused.
---

# process-arriba

`process-arriba` pauses the jobs that keep a machine busy while a command runs, and resumes them
afterwards. This guide is written for AI agents and describes the version that printed it.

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
- A job that stands still, in state `T`, may be paused. `~/.local/state/process-arriba/pause.json`,
  or `%LOCALAPPDATA%\process-arriba\pause.json` on Windows, lists the jobs a pause has stopped and
  when they go on. Check it before you kill or restart a stopped job.

## Upgrade

`process-arriba upgrade --check` reports whether a newer release is out. `process-arriba upgrade`
installs it in place and exports the installed skill again. Run it only when the user asks.
