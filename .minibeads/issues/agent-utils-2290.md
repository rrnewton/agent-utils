---
title: 'agentctl-remaining-cmdline-in-output: the work-state lock-holder clause and kill-pid name processes by pid, comm and action, never by command line'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- security
created_at: 2026-11-26T07:48:00-05:00
updated_at: 2026-12-12T23:24:00-08:00
---

# Description

#2217 stopped lock-contention reports, waiter records, the migrate-layout in-use reports and the chat health runner from carrying full process command lines. Its audit of `command_line(` callers found two other readers of `/proc/PID/cmdline` that still put a command line into output:

1. The work-state report (`rs/agentctl/src/work_state.rs`, `waits_on`) explains why an agent's tool is asleep. It names the waiting process and the process holding the file lock it waits on as `` `<command line>` (PID n) ``, bounded to 80 characters. The holder comes from `/proc/locks` and can be any process on the host, not just the agent's own. The clause reaches watch notices through `agent_watch.rs`.
2. `agentctl kill-pid` (Rust `kill_pid.rs`, Python `killpid.py`) matches `--expect-cmdline` as a substring of the target's command line. Its `cmdline-mismatch` refusal prints the target's full command line, and so do its success report (`cli.rs`, `cli.py`) and its audit log line (`kill-pid.jsonl` in the registry). A wrong or reused pid therefore prints another process's full argv to the caller.

Command lines can hold private paths, brief file names and, in other setups, credentials passed as arguments; see #2217 for the rule.

# Design

- Work state: name any process outside the agent's own process tree (the lock holder in particular) by `pid`, `comm` and, for an agentctl process, its derived subcommand and target agent, using #2217's `lock_wait` helpers. The agent's own tool and step commands may keep their bounded label, since they are that agent's own commands, already visible in its transcript; if that is changed too, say so in the resolution.
- kill-pid: matching may keep using argv. It is part of the identity check, together with the start time, against a reused pid. Printing argv should stop. The mismatch refusal says that the expected text was not found, and names the process by `pid` and `comm`. The success report and the audit log record `pid`, `comm`, `starttime`, `cwd` and a digest of the matched command line (enough to tell two runs apart), not the command line itself. If some field of the argv is truly needed in the log, justify it in the resolution and record only that field.
- Rust and Python editions change together, as #2217 did. The audit log's `cmdline` field goes away. Check readers of `kill-pid.jsonl` and treat it as a persisted-field change.

# Acceptance Criteria

- Test: a work-state report where an agent's tool waits on a file lock held by a process outside its tree names the holder by pid and comm; a sentinel argument in the holder's argv is absent from the report and from the watch notice built from it.
- Test (Rust and Python): a kill-pid `cmdline-mismatch` refusal against a process carrying a sentinel argument does not contain the sentinel; neither do the success report or the audit log line of a matching kill.
- The persisted-field change to `kill-pid.jsonl` is listed in the resolution.

# Notes

Follow-up of #2217 (its resolution records this audit).

## Resolution

Work state always names a file-lock holder by pid and comm, plus the
derived subcommand and target agent for an agentctl process, through
#2217's `lock_wait` helpers. No tree membership is proved: the holder
is redacted even if it might be the agent's own, so races and
re-parented or scoped trees need no definition. `ProcView` gained
`comm` and true-boundary `argv`; argv is never split out of the joined
command line, so a space inside an argument cannot invent a
subcommand. An unreadable holder is its pid alone. The sampled waiting
tool or gate step keeps today's bounded label in every branch, as do
the work item's command and step. Sentinel tests cover the report, an
agentctl holder, a vanished holder, and the watch notice.

Kill-pid changed in both editions. Matching, refusal order and the
pidfd same-identity recheck are unchanged. A `cmdline-mismatch`
detail is `pid N (comm) does not contain the expected command-line
text`, or the pid alone when comm is empty; neither the target's
command line nor `--expect-cmdline` is echoed. Raw argv no longer
leaves `ProcessInfo`: `KillReport.cmdline` was deleted for `comm` and
`cmdline_sha256`. The digest is the full lowercase hex SHA-256 of the
UTF-8 bytes of argv joined by one NUL, with no trailing NUL, identical
in both editions. It digests the already-lossy decoded argv, not raw
`/proc` bytes. It is unsalted, enough to tell two runs apart, and it
proves no identity.

The audit also found a persisted consumer this issue did not name:
team kill evidence reached driver state and request receipts, which
kick and restore-driver print. It now carries the same evidence.

Persisted-field changes, every one, and the direct report:

- `kill-pid.jsonl`: schema `agentctl-kill-pid/v1` to
  `agentctl-kill-pid/v2`, because `cmdline` was always present.
  `cmdline` is gone; `comm` and `cmdline_sha256` are recorded beside
  schema, time, pid, signal, starttime, cwd and actor. No in-repository
  reader of the log exists. An append-only log may legitimately hold
  v1 lines before v2 lines.
- Team driver `state.json` actions and `actions/<incident>-<id>.json`
  request receipts: `matched_cmdline` is gone; optional `matched_comm`
  and `matched_cmdline_sha256` sit beside the existing matched start,
  cwd and kill log. These schemas stay v1, because the evidence was
  already optional and neither struct denies unknown fields. A legacy
  `matched_cmdline` loads ignored and is dropped when the record is
  rewritten, so new code never surfaces it. An older build reads new
  records with the evidence absent and terminal status intact.
- The direct kill-pid success JSON likewise drops `cmdline` for `comm`
  and `cmdline_sha256`, in both editions and both Rust CLI arms.

Scope, stated plainly. Old kill-log lines, state and request files on
disk are not retroactively scrubbed; this stops new disclosure, and no
migration is implied. `TeamAction.expect_cmdline` remains the caller's
own bounded, durable match text, needed to execute a queued request
later, and team shepherd proposal argv likewise carries what the
proposer supplied, so no claim is made that caller-supplied command
text exists nowhere. Cwd stays in the kill report and log as this issue
requires, and the other-team and not-owned cwd refusals are unchanged.
Team act's own CLI report never printed the evidence and does not
change. Refused and unknown kills keep evidence absent.

Review found two deterministic leaks in that first cut, now closed. The
derived agentctl action is fail closed: only listed top-level options
(the `--state` alias included, either spelling) may precede an
allowlisted subcommand, a CLI test holds both lists to the real parser,
and an agent comes only from the direct positional of an agent
subcommand with the registry name shape. An option first, or a
`send --to-manager` or `--to-children` prompt positional, names the
subcommand alone. That fixes contention reports and waiter records as
well as work state. Kick, kick-all and restore-driver now share one
printed projection that drops `expect_cmdline`, queued or finished,
while state and request files keep it for later execution.

A later review found the raw `/proc` reader dropping empty arguments
before that derivation, so `agentctl --agentcloud-url "" send status
<prompt>` shifted the prompt into the proved positional. The reader
now strips only the one trailing NUL terminator, so an empty option
value, subcommand or direct positional keeps its position (work state
shares this reader), and the regression test goes through the raw
cmdline bytes. The kill digest still digests the pre-existing
`ProcessInfo` argv, which drops empty arguments in both editions, so
runs differing only by an empty argument digest alike.

One residual risk stays, and needs PID reuse: a gate journal step PID
has no start-time proof, so a reused PID can make the sampled step's
bounded waiting label name a foreign process. The journal carries no
start ticks to prove it against.
