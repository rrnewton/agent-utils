---
title: 'agent-utils-tests-signal-only-proven-spawn: tests signal only processes they prove they spawned'
status: open
priority: 1
issue_type: task
assignee: mu-rustport
labels:
- rust
- tests
created_at: 2026-12-05T16:30:00-05:00
updated_at: 2026-12-05T16:30:00-05:00
---

# Description

A test may signal only a process it proves it spawned: an
in-process Child/Popen/fork handle, a pidfd opened and
identity-verified after the open, or a pid whose start
time and parent chain back to the test are verified at
signal time. A bare pid read from a file (sidecar, pid
file, record, publication) with no identity check is not
proof: pids are reused, and a stale number can name a
stranger — on a shared host, another lane's process or the
user manager itself. This issue audits every destructive
signal in the test suites, skips the bare-pid tests
immediately, and reworks them to proven-spawn signaling
(pidfd or Child handles) so the skips can lift.

Audit method (2026-12-05, read-only): every destructive
signal site in `tests/` trees (Rust `Command::new("kill")`,
`libc::kill`/`killpg`; Python `os.kill`/`os.killpg`/
`subprocess ["kill", ...]`) classified by where its target
pid comes from and whether identity is checked at signal
time. Signal-0 existence probes and product-code kills of
own spawned children are recorded as proven. Sites are
listed with file:line at the audit base.

# Design

Classes:

- **Proven spawn** (no action): `Child.id()` /
  `Popen.pid` / `os.fork()` return / multiprocessing
  `p.pid` / own process group from an own spawn; identity
  re-verified at signal time (start ticks, agentctl
  harness identity + cmdline, comm/cmdline match against
  the fixture's own fake, kernel parentage via
  `/proc/self/task/*/children`).
- **Bare pid** (skip now, rework): pid read from a file,
  record, or publication, signaled with no identity check
  at signal time. A liveness/state probe (`kill(pid, 0)`,
  `/proc` state letter) is not identity proof. A cmdline
  substring match alone is below the bar (no start time,
  no parent chain) and is listed as bare with its check
  named.
- **Rework shape**: capture identity at spawn (pidfd open
  + start ticks + parent chain, or keep the Child handle),
  verify after the open, signal through the handle. For
  supervisor-death scenarios, the test spawns the
  supervisor itself (or the engine exposes a test seam
  that returns the Child), never a sidecar pid.

Bare-pid sites found (gate-run tests first):

`rs/local-ci-hub/tests/run_engine_e2e.rs`:
- `detached_supervisor_death_leaves_sweepable_run` :864
  `kill -KILL {supervisor pid from sidecar}`.
- `stop_already_terminal_unknown_and_orphaned` :1194
  `kill -KILL {supervisor pid from sidecar}`.
- `stop_escalates_past_a_wedged_supervisor` :1393
  `kill -STOP`, :1384/:1387 guard `-CONT`/`-KILL`
  {supervisor pid from sidecar}.
- `stop_detached_run_kills_validator_group` :970
  failure-path guard `kill -KILL {gpid from pid file}`,
  cmdline `sleep 3600` check only (below the bar).
`rs/local-ci-hub/tests/wire_client.rs`:
- `wire_drop_kills_the_child` GrandchildGuard :308
  `kill -KILL {pid from plugin pid file}`, `pid > 1` only.
`rs/agentctl/tests/legacy_cloud_attribution.rs`:
- `Sandbox` drop :82 `kill {pid from tools/viewer.pid}`,
  no check.
`rs/agentctl/tests/goal_bounds.rs`:
- `Reap` drop :145 `libc::kill(pid, SIGKILL)` over
  recorded descendant pids (pids file + survivors),
  `alive()` state probe only.
`rs/dagrun/tests/scope_attempt_smoke.rs`:
- :320 `kill -KILL {pid from calls file}`, state `T`
  check only.
`rs/dagrun/tests/termination_attribution_smoke.rs`:
- `kill_recorded_pid` :94 `kill -KILL {escapee pid file}`,
  parse only.
`rs/merge-queue/tests/cli_serve.rs`:
- `signal("-{validator}")` :736, :757 — validator pid
  from pid file, group signal, no check (daemon/run
  signals in the same file use own `Child.id()`).
`py/tests/test_agentctl_chat_launch.py`:
- :691/:692 `os.kill(gate_pid, SIGCONT/SIGKILL)`,
  gate pid from record file (cleanup path).
`py/tests/test_agentctl_chat_input.py`:
- :821 `os.kill(anchor, SIGSTOP)`, anchor pid from the
  product anchor object, no test-side recheck (the
  supervisor kill at :820 uses the test's own Popen pid).
`py/tests/test_herdr_chat_transport.py`:
- :1358 `os.kill(supervisor, SIGKILL)`, pids from the
  adapter's published pid file; :1090 `os.kill(
  supervisor_pid, SIGSTOP)` from a publication-hook
  capture; :479 cleanup kills over recorded pids.
`py/tests/test_tickhub_probes.py`:
- :113 `os.kill(child_pid, SIGKILL)`, pid file +
  liveness probe (failure path).
`py/tests/test_tickhub_engine.py`:
- :972 `os.kill(pid, 9)`, pid file + kill-0 probe loop
  (failure path).
`py/tests/test_agentctl_chat_lifecycle.py`:
- :240 `os.kill(pid, SIGKILL)` over recorded identity
  pids, `_gone` probe only (finally cleanup).
`py/tests/test_cross_env_is_hermetic.py`:
- :1865 `os.kill(child, SIGTERM)`, `custom_pid` from
  state.json, no check (cleanup).
`py/wrkslots/tests/e2e_stress.py`:
- `kill_engine` :386 `os.kill(engine_pid, SIGKILL)` from
  the info record; :397/:422 command pid likewise.
`py/wrkslots/tests/test_recover_parent_death.py`:
- :127 SIGSTOP / :130 SIGCONT / :141 `kill -9`
  {child_pid printed by the test's own wrapper} —
  descendant-recorded, no recheck.
`py/wrkslots/tests/test_seal_recover_scoped_census.py`:
- :622 `os.kill(child_pid, SIGKILL)`, pid printed by the
  test's own holder process (finally cleanup).
`py/wrkslots/tests/test_remove_proof_batching.py`:
- :365 `kill -9 {child_pid}` (failure path).

Checked and proven (no skip; representative, not
exhaustive): own-handle kills throughout (Rust
`Child.id()`/`child.kill()`/`killpg` on own groups,
Python `Popen.pid`/`os.fork()` children/multiprocessing),
identity-rechecked kills (`rs/agentctl/tests/
tmux_lifecycle.rs` fresh harness identity + cmdline,
`team_shepherd.rs` supervisor cmdline check,
`py/tests/test_agentctl_restore_drill.py` comm check,
`py/wrkslots/tests/test_audit_state_rust.py` cmdline
check, `py/tests/test_agentctl_chat_launch.py` identity
wrapper SIGSTOP, kernel-parentage children in
`py/wrkslots/tests/lifecycle_fuzz.py`), signal-0 probes
of own children, and self-kills inside fixture payloads.

# Acceptance Criteria

- Every destructive signal in a gate-run test targets a
  proven spawn: an in-process handle, a pidfd verified
  after open, or pid + start time + parent chain verified
  at signal time.
- Every bare-pid test above is skipped with the skip
  naming this issue until reworked; each skip lifts only
  with the rework and its proof (the test still covers
  its scenario).
- No test signals a pid it did not start itself outside
  the proven-spawn shapes; new tests follow the same rule
  (review checklist).
- The full gate runs with no bare-pid kill in any test it
  executes (skipped tests excluded by name in the gate
  report).

# Notes

Filed 2026-12-05 from the denial-17 audit (liaison 2191):
CPU-starvation scopes are banned, and the same review
found test kills of sidecar pids. The local-ci-hub skips
land first (they gate #2565 step 3d); other lanes' sites
above are routed by the coordinator to their owners.
Product-code kills (engine group guards, stop escalation
pidfd path, agentctl kill-pid identity checks) are out of
scope except where a test drives them.
