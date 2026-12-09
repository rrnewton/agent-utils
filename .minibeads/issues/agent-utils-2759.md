---
title: 'test-orphan-signal-guard: an orphan left by a test reparents to the user manager, so a test that signals its parent can stop every user service'
status: open
priority: 1
issue_type: bug
assignee: cl-orphanguard
labels:
- gate
- dagrun
- validation
created_at: 2026-12-03T19:45:00-05:00
updated_at: 2026-12-04T18:44:00-05:00
---

# Description

On 2026-12-03 at 6:41:40 PM ET an unlanded test of `scripts/gate.py` (#2653's `test_booking_signal_during_cleanup_is_recorded`) stopped every user service on its host. The test ran gate.py with a stand-in command that started a detached grandchild and exited at once. The grandchild then called `os.kill(os.getppid(), signal.SIGTERM)` eight times, meaning to signal the gate. But an orphan's parent is its reaper: the nearest ancestor that is a child subreaper, or PID 1. None of the processes in between (pytest, the shard wrapper, gate.py) was a subreaper, so the reaper was the user's service manager (`systemd --user`). SIGTERM tells a user manager to exit. It stopped every user service on the host and came back about two minutes later. The 2026-11-11 outage was the same class.

Two gaps let it through:

- No runner holds custody of its suite's orphans. gate.py, dagrun (both editions), `scripts/run_component_tests.py` and `scripts/run_pytest_shard.py` let an orphan climb to whatever reaps above them, usually the user manager.
- Nothing in validation refuses a test or script that signals a process it did not start: its parent or reaper (`getppid()`, `$PPID`), pid 1, every process (`-1`), or a pid read from a file or the environment.

# Design

Runners hold custody of their suite's orphans:

- `scripts/run_pytest_shard.py` (the supervisor of every sharded pytest run) and `scripts/run_component_tests.py` (unsharded runs) become child subreapers (`prctl(PR_SET_CHILD_SUBREAPER)`) before they start pytest. Neither starts anything else while pytest runs, so every other child that exits is an adopted orphan. They reap those as they exit and leave pytest's own exit status to its `Popen`. An orphan's `getppid()` is then the runner. The shared code goes in `scripts/orphan_custody.py`.
- `scripts/gate.py` does the same for the lifetime of its validate command. It sets the subreaper flag just before the `Popen` and runs a reaper thread that collects every exited child except the command. The thread stops before the run's `finally` starts gate.py's own helpers. gate.py has no other threads and starts nothing while the command runs. The hunks are one import, the lines around the `Popen`, and one line at the top of the `finally`, which keeps #2653's rebase small.
- dagrun, both editions, when it runs from its command line with per-step cgroups, becomes a subreaper for the run. A reaper thread reaps a zombie child only if it is positively an adoptee: its cgroup is, or lies below, a step cgroup of this run that was registered together with its leader pid, and it is not that leader. dagrun's own helpers never live in a step cgroup and leaders are excluded by pid, so the reaper can never take an exit status that one of dagrun's waiters expects. At step end the existing `cgroup.kill` ends every leftover, adoptees included, so no adoptee outlives its step.
- An unboxed dagrun run (no step cgroups) does not become a subreaper: without a cgroup an adoptee cannot be told from a helper. A scheduler used as a library or in-process (as tests do) never changes its process either, because the flag would outlive the run in that process. Both editions behave the same, and a parity case covers it.
- Not chosen: a pid namespace per suite needs an unprivileged user namespace. That changes the uid map, disables setuid helpers, and already needs an `ordinary_environment` split in the Makefile's lifecycle run. A transient scope changes an orphan's cgroup but not its parent, so on its own it does not keep a signal from reaching the user manager.
- Limit: a subreaper holds custody only while it lives. An orphan that keeps signalling its parent after it has killed one runner is adopted by the next one up. Under validate the climb ends at dagrun, whose step `cgroup.kill` ends the orphan. A bare local run has no such backstop; the check below, and running signal tests in their own scope, cover that case.

A repository check refuses the pattern at its source:

- `scripts/check_signal_targets.py`, run by two new hygiene steps (`repository.hygiene.signal-targets` and `repository.hygiene.signal-targets-self-test`) beside client-names and issue-parse.
- It refuses a signal sent to the sender's parent or reaper (`getppid()`, `$PPID`, `process.ppid`, `parent_id()`), to pid 1, or to `-1` anywhere in the repository. In tests and repository scripts it also refuses a signal sent to a pid read from a file or the environment.
- Python is read as a syntax tree, including code inside string literals that parses as Python (the 12-03 snippet was a `python -c` string). Shell, Rust and JavaScript are read by line patterns.
- A send is accepted when it sits in a branch that compares its target with a recorded pid (`if os.getppid() == recorded:`), or when the allowlist `validation/signal-targets.toml` names its file and pattern with a reason. The first entries: `py/tests/test_pid_namespace_init.py` signals pid 1 inside its own pid namespace, and `scripts/pid_namespace_init.py` signals `-1` only as that namespace's PID 1.
- `--self-test` refuses the 12-03 snippet and the other bad samples, and accepts the guarded and namespaced forms.

A dynamic test proves the custody:

- `py/tests/test_orphan_custody.py`. A fixture suite leaves an orphan: a child starts a grandchild in its own session and exits at once. The grandchild waits until it has been reparented and writes its `getppid()`. The test asserts that this pid is the runner's before anything is signalled. Only then does it let the grandchild check its parent against that recorded pid again and send SIGTERM. The test then asserts that the runner received the signal (the runner's cancellation exit).
- Cases: `run_pytest_shard.py`, `run_component_tests.py`, gate.py, and `dagrun run` in each edition (boxed runs; skipped with the reason where per-step cgroups are unavailable).
- Without this change the reported parent is not the runner, so the test fails on that assertion and nothing is signalled.
- Local runs of these tests go inside their own transient user scope; under validate they run inside their dagrun step's cgroup.

# Acceptance Criteria

- An orphan left by a test run through `run_pytest_shard.py` or `run_component_tests.py`, by a step of a boxed `dagrun run` in either edition, or by gate.py's command reports the runner as its parent. A signal it sends to that parent reaches the runner, and the runner reports it.
- Each runner reaps adopted orphans while it runs and never takes an exit status its own code waits for: a failing test or step still fails, and a helper's exit status is intact.
- `scripts/check_signal_targets.py` refuses the 12-03 snippet both in a test file and in a `python -c` string, `kill $PPID` in shell, a signal to pid 1 or `-1`, and a signal to a pid read from a file. It accepts a send guarded by a recorded-parent comparison and the allowlisted namespace cases. It runs in the hygiene steps and passes on main.
- dagrun's two editions behave the same.
- A cold review before the gate.

# Notes

Filed 2026-12-03 by cl-orphanguard for coordb; the number is from coordb. Priority 1. Related: #2653 (gate.py signal handling) rebases onto this; the gate.py hunks are listed in the Design.

2026-12-04, head-to-head (the liaison's request; recorded by cl-flaketriage): the custody runner against main's, the same code under test, paired rounds started together. It was STOPPED after round 5, where the custody arm alone went red on `repository.check.wrkslots-debug-test`. The red: `audit_state.rs:2601`, `a_live_git_reading_at_the_allowance_refuses_the_command`, "cannot execute Git: Text file busy (os error 26)".
- Custody run 1796425037948864295-df798c39, on 0c0945162: red, started 22:57:25Z.
- Main run 1796425037947367606-e8261fa9, on e205949d5: green, started 22:57:22Z, 3 s apart.

With the two earlier ETXTBSY gate reds on this issue's heads, the ETXTBSY attribution now points at this change. Back to design: a repro of the mechanism comes first. #2792 stays filed, because the write-then-exec helper is fragile on its own too.

2026-12-09, ETXTBSY mechanism repro (implementation lane, transient scope, no custody anywhere in experiment A): a multithreaded process writing a script and execing it directly, while another thread forks children that pause 2 ms before exec (the scheduler delay load imposes), failed 12-19 of 300 direct execs with ETXTBSY and 0 of 300 through `/bin/sh script`. The write-then-exec fragility alone reproduces the signature. Separately, a blind `waitpid(-1)` reaper thread deterministically stole a leader's exit status (leader exited 7, `Popen.wait` reported 0), while a `waitid(WNOWAIT)` peek reaper with leader exclusion preserved the leader's status and still reaped an adopted orphan; and an ancestor's reaper cannot take a helper's status while the intermediate parent lives, because `waitpid` reaches only the caller's own children. Verdict: the custody arm's ETXTBSY red is the write-then-exec race widened by load (the head-to-head's paired rounds double machine load), not a custody reaper taking a helper's status inside the test binary — that theft is impossible across a living parent, and its symptom at runner level is a masked failure or ECHILD, not ETXTBSY. The blind-reaper hazard is real at runner level, so custody here peeks with `WNOWAIT` and reaps only positively identified adoptees (leader exclusion for the script runners, step cgroup plus leader exclusion for dagrun). #2792's interpreter-form fix for the two named tests has landed, which removes that instance of the race.
