---
title: 'recovery-reconciler: bound restore diagnostics and reconcile desired agents outside the terminal server'
status: open
priority: 2
issue_type: task
external_ref: gh-333
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-13T12:15:29+00:00
---

# Description

Filed from GitHub #333 (a bot account, open); an implementation existed as draft GitHub PR #335. Gaps: restore takes an unbounded exclusive lock including for --dry-run; dry-run waits the Herdr readiness interval instead of reporting absence; watch observes but never reconciles dead desired agents; owned panes at proven shells retain stale metadata. The healer also failed when its environment could not find Herdr, and the watcher reported zero probed agents after a registry layout migration.

Triage 2026-12-08: still open. Ownership sits beside #1414 team-restore-driver (open) and the closed #1559 restore-recovery-agent-plan: agree which component owns reconciliation before building, and do not add a second restorer. The draft GitHub PR #335 may no longer apply to current main, so check it before assuming it can be rebased.

# Design

Bounded restore probes and notices; watcher reconciliation of an explicit desired-team allowlist through the existing restore transaction (no second restorer), with health evidence and coordinator alerts; stale-metadata repair only with matching session, process, foreground and ownership evidence. GitHub PR #335 is a candidate implementation only if it still applies; otherwise implement against current main.

# Acceptance Criteria

- Dry-run reports current absence immediately and never parks behind a hung restore. Done
  2026-12-13 in the dry-run slice below, with its busy-refusal and sampled-Herdr caveats.
- The watcher repairs a dead desired agent through restore and records health evidence.
- Stale metadata repairs only on full identity evidence.
- Tests cover bounded probes, reconciliation, and refusal cases.

# Notes

GitHub #333 (a bot account, 2026-11-16); GitHub PR #335 (the owner, draft) was the candidate implementation, and GitHub PR #338 stacked on GitHub PR #335. Related: GitHub #370, GitHub #354, GitHub #355, #1414 and #1559 (closed).

Dry-run slice, 2026-12-13 (agentctl 0.2.1): `restore --dry-run`, and so each
registry of `restore-teams --dry-run`, try-locks `.restore.lock` and refuses
by name while a restore holds it (exit 75 standalone; a teams error row, the
next registry still running, the aggregate dry exit still 0), and its
readiness gate samples Herdr once instead of waiting `herdr_wait_seconds`,
as it already sampled the certificate. A down sample is not probed again:
the headless viewers read `unproven` from the census with the sampled
detail, with no viewer proof or stale-wrapper `systemctl show` per viewer,
and every zero wait — Herdr, the certificate, and teams
`--cert-wait-seconds 0` — returns on its first sample even if the wall
clock steps backward, with no negative `waited_seconds` (a nonzero wait
can still be stretched by such a step; monotonic time is the real fix).
Planning against a live Herdr queries it more, and a certificate down
beside a live Herdr keeps the ordinary viewer proof. Only contention
reads as busy; any other lock error keeps the old error. Caveats: a busy dry
run reports the lock, not a snapshot of agents a live restore is mutating,
and it still creates the registry directory and the lock file, so it is not
read-only-pure; sampling once removes the configured interval, but one
`panes()` call can still take however long the client takes to refuse; and
`would_complete` follows the sampled Herdr, so down now reads false even
though a real run might start its unit and succeed. Apart from that
zero-wait guard, a real restore is unchanged: it still waits for the lock
and replays the completed report, still waits for Herdr, still starts its
configured unit, and still proves its viewers. Tests cover the busy
refusal (with the same dry run succeeding on a free lock), the absent
Herdr with two recorded viewers on a scripted clock that must not move
(one pane query, no `systemctl`), and the backward clock at each zero
wait.

The draft was checked and not rebased: `origin/codex/recovery-reconciler` is
30 commits on a 2026-11-16 base, 43 files, with 9 content conflicts against
current main including restore and its tests, so this slice was reimplemented
against current main rather than cherry-picked. One part of it was rejected on
purpose: it try-locks for every restore, dry or real, which breaks the
documented wait-and-replay contract for a boot unit plus a manual run. The
rest of the branch is watcher reconciliation, queue bounds and unrelated CI
repairs.

Still open: watcher reconciliation and who owns it beside the team driver and
shepherd that have since landed (no second restorer); stale-metadata repair
only on full identity evidence; the healer environment that could not find
Herdr and the zero-probed watcher reports; whether a real restore's lock is
ever bounded, and what a boot unit does when the holder is alive if it is;
and tests for those parts.
