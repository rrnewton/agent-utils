---
title: 'inflight-only-queue-recovery: watch passes recover an inflight-only queue (dead claimant quarantined, never retyped)'
status: open
priority: 1
issue_type: bug
assignee: au030-inflight
labels:
- agentctl
created_at: 2026-12-15T18:10:00+00:00
updated_at: 2026-12-15T18:10:00+00:00
---

# Description

[pluto_preview_int] A watch pass never recovers a queue that holds only
`inflight/` items, because it only drains agents that have something pending.
An item a dead drainer claimed therefore stays in `inflight/` indefinitely,
until an unrelated send or a manual drain happens to touch the same queue.
Nobody is told the prompt may not have arrived, and the sender gets no
definite word either way.

The gap is in the selection, not in recovery:

- `ManagedAgents::drain_pending` (`rs/agentctl/src/subagents.rs`) is the one
  drain both watchers run. When `pending_prompts` comes back empty for an
  agent, it moves on to the next agent, writing a row only if something
  expired in that pass.
- Recovery lives inside the drain itself, under the delivery lock:
  `repend_stranded_inflight` and then `recover_inflight`
  (`rs/agentctl/src/agent.rs`). A queue the watch pass skips never reaches
  either call.
- `recover_inflight` (`rs/agent-queue/src/queue.rs`) already has the right
  semantics and needs no change. It skips a live claim (#1480), quarantines a
  dead claimant's item as `possibly_submitted` with the reach verdict its own
  stamps prove, sets aside an item a tombstone names when no input began, and
  returns an item a tracking drainer provably never typed to its pending
  lane. It never replays anything.
- `watch` and `watch-agents` are Rust-only, and the Python edition refuses
  both, so there is no second edition to keep in step here.

# Design

- A nonempty `inflight/` is reason enough for a watch pass to run the drain
  for that agent, even when nothing is pending. The pass does not
  reimplement recovery; it lets the existing drain do it under the delivery
  lock it already takes.
- The pass then drains normally, in the same pass. A provably never-typed
  item that recovery returns to pending gets typed once, which doesn't
  violate "never retyped" because it was never typed the first time. Leaving
  it for a later pass would just recreate a smaller version of the waiting
  problem this issue is about.
- `check_only` stays strictly non-mutating: a check-only pass reports the
  inflight items it found and changes nothing on disk.
- Headless agents stay out of scope. Their wrapper owns queue recovery at
  wrapper start, and the watch pass already leaves their queues to it.

# Acceptance Criteria

- An inflight-only queue whose claimant is dead: one watch pass quarantines
  the item as `possibly_submitted` in `failed/`, and nothing is typed into
  the pane.
- An inflight-only queue with a live claim: the pass leaves the item and its
  claim exactly as they were, and types nothing.
- A check-only pass over an inflight-only queue changes nothing on disk.
- A provably never-typed inflight item is delivered exactly once by the same
  pass that recovered it.
- The drain row says what the pass recovered, so a watch report doesn't show
  a silent queue alongside a newly failed prompt.

# Notes

The number was assigned from devbig030's block on 2026-11-17 for a lane that
never launched — its harness stopped on a plugin-hooks trust prompt before
reaching a composer — so the issue wasn't filed at the time and the number
stayed free. This text comes from that slot's recorded purpose plus code
evidence read on main on 2026-12-15, where the bug is still present. The
original brief isn't recoverable, because the record's purpose field
truncates it.

## Implementation, awaiting review and landing

[pluto_preview_int] The change sits in the `mu-inflight/inflight-only-queue-recovery`
slot as agentctl 0.17.1 on its lane, deliberately not landed, because another team owns
agentctl. `drain_pending` now lists `inflight/` during selection and runs the
ordinary drain when either lane holds work, so recovery keeps its one
implementation under the delivery lock. The row gains `inflight`,
`inflight_remaining`, and `quarantined`, and `typed` counts only prompts the
pass itself confirmed in `processed/`.

Four boundary tests in `rs/agentctl/src/subagents/tests/inflight_recovery.rs`
failed before the change with no drain row at all, and they pass now: a dead
claimant quarantined with nothing typed, a live claim byte-identical, a
check-only pass leaving the queue tree unchanged, and a provably never-typed
item delivered exactly once by the recovering pass. The selected validation
gate passed 95 steps, including the agentctl Rust suite (4734 passed), both
Python shards, and every agentctl differential. Its one red step is workspace
clippy under rustc 1.99, which fails on two files this change doesn't touch
and which already fail on `origin/main`: a needless borrow in farmd and a
deprecated `fetch_update` in headless control. Close this when the change
lands.

## Review fixes

[galaxy_preview_int] Lead review of `5adebfa1` found two ways the row could
mislead, and both are fixed on the same branch.

A queue still holding inflight work after a pass no longer reads healthy.
Both watchers had judged the row by its pending remainder alone, so a live
claim, or a claim the pass never got to judge because its drain errored
first, hid behind a zero remainder. One shared judgement,
`queue_drain_row_ok`, now decides it: `watch` reports a failing queue
finding that names the items still in flight, check-only included, and
`watch-agents` keeps the pass not ok. Unsettled isn't stale, because the
held-queue notices keyed to a pending age shouldn't fire for a claim that's
simply in flight.

The row's typed, quarantined, and new `reclassified` figures come from the
drain results themselves, retry included, instead of filenames observed
around the drain. A filename can't say which drain put it there. The drain
result names its transcript reclassifications apart from what it typed, an
item recovery quarantined and the transcript then proved leaves the
quarantined list, and a drain that probes again keeps what its earlier
probes settled — `drain_one` had been returning its last probe alone.

The new boundary tests failed before the fix in exactly those ways. A pass
that sent no input reported `typed: 1` for a recovery the transcript proved
delivered, earlier filings in `processed/` and `failed/` under live claims'
ids credited the pass with a typing and a quarantine, and a pass holding
only a live claim reported `ok: true`. `rust.agentctl.test` passed through
dagrun with its dependencies, 4739 of 4741 cases and none failed, and the
focused inflight tests passed with it. I didn't run the full selected gate
again, and the known workspace clippy red under rustc 1.99 stays untouched.

## A bound on the health judgement

[galaxy_preview_int] Lead review of `0293e2f3` asked for changes on the health
judgement alone, and it's right: counting a live claim unsettled immediately
turns ordinary concurrent delivery into an hourly coordinator alarm, and a
check-only pass failed on a claim seconds old.

Each row now carries its remaining claims' ages, the bound those ages are
judged against, and why the drain left them there — `check-only`, `drained`,
`blocked`, `lock-held`, or `unjudged`, taken from the last drain the pass
made, retry included. A claim fails its row past ten minutes whatever the
reason was, so a blocked recovery and a lock another delivery kept are
covered along with a stuck owner. A claim the pass couldn't judge fails at
once instead, which is where a paused agent, one with no confirmed pane, and
any other drain error land, along with a claim whose age can't be read at
all. A lock another operation kept isn't unjudged, because the flock proves a
live holder. That case matters more than it looks: a sender holds the
lifecycle lock through its typing probe and the watch drain waits thirty
seconds for it, so treating the timeout as unjudged would have kept alarming
on any delivery slower than that.

Ten minutes isn't the pending stale threshold even though the two share a
default. Readiness waits come before a drain claims anything, so a claim
covers only the submission itself, and that submission holds the pane's locks
for at most 196s with the default 30s evidence wait on top. Six hundred
seconds is also the default whole-send deadline with readiness included. The
bound judges reports only, so recovery never takes a claim from its owner
because of its age, and stale and the held-queue notices stay separate.

Tests cover both sides of the bound on one live claim, check-only and
draining, a young paused claim that fails unjudged, and every reason at 600s
and 601s. The focused tests passed, and `rust.agentctl.test` passed through
dagrun with its dependencies at 4742 of 4744 cases and none failed. I didn't
run the full selected gate again.

Assembly took the three commits as agentctl 0.25.1 over main's 0.25.0, and folding probes now preserves a vanished item and its `unknown` verdict beside the reclassifications.
