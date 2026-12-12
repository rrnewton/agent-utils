---
title: 'agentctl-delivery-lag: queued messages wait behind watcher passes and watcher notices'
status: open
priority: 1
issue_type: bug
created_at: 2026-12-05T17:35:14.000000000+00:00
updated_at: 2026-12-12T10:01:10.000000000+00:00
---

# Description

On 2026-12-05, queued agentctl messages waited far beyond any designed bound, in two separate mechanisms. Neither was lock contention.

First, delivery to idle pane agents on a large registry (about 160 agents) took up to about an hour. The watch-agents pass drains queues after its observation pass, on the same snapshotting Herdr client whose pass deadline (pass start plus the 120 s budget) cancels every call once spent. On the large registry the budget was spent before the drain ran, so 157 of 163 drains in one pass failed as cancelled and 470 messages stayed pending. The only working drainer was the other watcher's serial alphabetical walk, at 55 to 73 minutes per pass, so an idle lane waited until the walk reached its name.

Second, a headless coordinator's turn-boundary messages starved behind urgent watcher notices. The headless wrapper writes urgent items mid-turn one at a time, and an urgent item still queued in the harness when a turn ends opens the next turn by itself. About 40 "finished its turn" watcher notices therefore chained 35 one-notice turns and held 67 normal messages for about 10.7 minutes. A liaison STOP sent as urgent also waited 179 s behind two same-class watcher notices, because watcher notices and peer urgent messages share one priority class, first in first out, and watcher urgent notices also hold the top rank on the per-agent lifecycle lock.

# Design

Two commits, in this order:

- Commit 1: the watch-agents queue drain gets a Herdr client observation cannot starve — a separate non-snapshotting client for the drain, with the observer snapshot reset afterwards so later reads in the pass are fresh. Per-agent drain deadlines are unchanged. Parallel drains and wake-on-enqueue are a separate follow-up, measured after this lands.
- Commit 2, ranking first: owner and peer urgent messages outrank watcher notices, both on the per-agent lifecycle lock (three ranks: urgent, watcher, ordinary) and in the headless wrapper's urgent order (owner, then peer urgent, then watcher urgent, queue order inside a rank).
- Commit 2, then delivery shape: the headless wrapper delivers the waiting backlog together with an urgent item as one combined input, and watcher "finished its turn" notices are treated as turn-boundary items so they arrive as sections of the turn's one batch — one non-urgent digest per turn — instead of opening turns one at a time.

Every merge or reorder is lossless: each message keeps its queue file, id, and full text; size splits leave the tail pending in order; a non-batchable item (a slash command, a turnover handoff) stays queued and is delivered alone, never reordered behind later items. Ordering changes are in-memory only, derived from existing queue fields, so older agentctl builds read the same files unchanged; the one new lock companion file and one additive waiter-record key are proven ignored by the running older builds.

# Acceptance Criteria

- A watch-agents pass whose observation uses the whole pass budget still drains every agent with a queued item (typed equals queued, nothing left pending from cancellation). The test is condition-based: the observer deadline is already past as a state, with no elapsed-time verdict.
- On the per-agent lock, an urgent waiter that arrives after a watcher waiter takes the lock first, and an ordinary waiter takes it last, synchronized by gate state rather than sleeps. In the headless wrapper, a peer urgent STOP is written before an earlier-queued watcher urgent notice, and both are delivered.
- An urgent write carries the waiting backlog: backlog items start in the same turn as the urgent item, share its batch identity, and every text appears verbatim in the combined input. Two child-done notices plus a peer urgent during one running turn produce exactly one turn and one combined input containing both notices verbatim.
- The existing mid-turn test is updated to the new contract: the turn-boundary item now starts mid-turn as a batch member instead of waiting for the next turn, with batch identity and verbatim text asserted; a turn-boundary item with no urgent head still waits, covered by selection tests.
- No message is dropped, held beyond the running turn, or reworded by any merge or reorder; older builds' queue, lock, and waiter-record readers are unaffected.

# Notes

P1. The two defects were separated by a read-only investigation of queue files, watcher reports, and the headless event log on 2026-12-05: lock contention was not supported (no delivery-lock waiters in either registry), and undeliverable queue heads were already filed out of the way by existing handling. About five minutes of the coordinator waits were designed turn-boundary delivery behind one long turn; the remaining starvation and the idle-lane hour-long lag are the defects above.

The pane-coordinator path gets the lock ranking only; the one-digest-per-turn delivery is headless-wrapper behavior. Parallel drain and wake-on-enqueue are deliberately not part of this issue: they are a follow-up once commit 1's effect on pass duration is measured.

Commit 1 slice, 2026-12-12: the watch-agents drain now runs through the existing plain, non-snapshotting client, and a real drain resets the observer with no deadline so later reads in the pass are fresh under the per-call cap alone. A check-only drain resets nothing. The condition-based test spends the observer deadline as a past state, queues two idle lanes, and asserts typed equals queued for both, with fresh reads after; it also pins the check-only non-reset. This issue stays open for all of commit 2: no lifecycle-lock ranks and no headless delivery shape are in this slice.

Commit 1 is not duration-safe. The drain is serial, has no global bound, and child-done and notice flushing happen after it in the pass. A Muse or Claude Code lane whose lifecycle lock stays held can spend the first drain's 30 s window plus the oldest-prompt retry's 75 s, and a retryably not-ready lane can spend 10 s plus 60 s of readiness budgets, so ten lock-held lanes alone are 17.5 minutes of drain windows. Those windows are not hard per-lane caps: a prompt already typing is not interrupted (a verified submission's in-lock bound alone is 196 s), probes and Herdr calls can overrun them, and a real drain also makes a fresh non-snapshotting pane check for every non-headless record whose queue resolves, a pinned session's pane scan included. Live pass duration still has to be measured before the parallel-drain or wake-on-enqueue follow-up is decided.
