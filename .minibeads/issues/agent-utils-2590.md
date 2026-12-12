---
title: 'headless-wrapper-starves-normal-sends: a run-headless coordinator''s normal sends starved behind urgent watch notices'
status: open
priority: 1
issue_type: bug
assignee: mu-headlessq
created_at: 2026-11-30T04:05:00-05:00
updated_at: 2026-11-30T04:05:00-05:00
---

# Description

A run-headless coordinator's normal sends starved behind urgent watch notices. Normal `agentctl send NAME --deliver-while-working` prompts stayed in the queue lane `inbox.v2` for many minutes across real turn boundaries, while only priority `urgent` / deliver `now` inputs (watch notices) were queued and started, each mid-turn. The wrapper's events log shows `input.queued` only for the urgent inputs after the starvation began; no normal input was queued again. A context compaction of the session ran at about the point where the normal path stopped, and may be part of the trigger. The queue status at the time showed dozens of pending normal entries with the oldest many minutes old.

Senders saw a second symptom: `agentctl send` to the headless agent timed out at the caller's own limit with empty output, several times, while the entries still reached the target queue (one entry may never have arrived). A sender cannot tell "queued" from "lost", so lanes re-send and duplicate work.

# Design

Find the root cause in the Rust `agentctl` run-headless wrapper's input selection, the queue drain, priority ordering, mid-turn delivery for `--deliver-while-working`, and compaction handling, using a read-only copy of the affected wrapper's events log and the source only. Answer whether `agentctl drain` is safe beside a live run-headless wrapper (which locks each side takes, and whether drain supports a headless record at all); if safety cannot be proved from the code, say so.

Fix shape: normal sends are taken at every turn boundary, and mid-turn for `--deliver-while-working`, even while urgent inputs keep arriving. No starvation: a fairness rule or an age bound makes an old normal input win. The send path must persist durably first, print its receipt (message id plus outcome pending/queued) at once, and only then wait (or not wait) for delivery, so a caller's timeout never hides a persisted entry. Establish whether an entry killed between accepting and persisting could be lost, or only delayed.

Test first: urgent inputs arriving continuously plus normal sends, with and without a compaction event, using the existing fake-harness doubles. Assert every normal send is queued within a bounded number of turn boundaries (count turns, not wall-clock). Red before the fix, green after. The Python edition, if it has the same logic, must match.

# Acceptance Criteria

- A regression test reproduces the starvation (continuous urgent inputs plus normal sends, with and without a compaction event) and fails before the fix.
- After the fix, every normal send is queued within a bounded number of turn boundaries, counted in turns.
- A send to a headless agent prints a receipt naming the message id and its pending/queued outcome before any delivery wait, so a caller timeout never hides a persisted entry.
- The drain-safety question is answered from the code (locks on both sides), or explicitly reported as not safe / unproven.
- Focused suites for the touched crates pass; formatting and lints are clean.

# Notes

Reported by another team's coordinator whose message flow was blocked; their queue and retired entries are their audit trail and must not be changed, drained, or retired by this work. Investigation works only from a read-only copy of the events log and from source.

Known limitation of the fix as landed for review: the fairness age of a pending normal item is kept in the wrapper's memory only, so a wrapper restart (or an item handed back after a cancellation) resets its age; the cost is at most one extra turn boundary before the item counts as aged again, never a loss.

Behaviour note: scripted sends that pass `--deliver-while-working` to a headless target (including merge-queue style senders) now enqueue as mid-turn-eligible (`deliver: now`) at normal priority on the CLI path, instead of waiting for the next turn boundary; managed internal senders keep their urgent priority, so the flag never downgrades a send that was urgent before.

Fairness scope note: when fairness is due, a waiting turn-boundary normal item may start mid-turn (that is the bounded-starvation guarantee, not only `deliver: now` items). A superseded older turn-boundary item can still hold a newer deliver-now peer of the same priority until the boundary or its expiry, which is the FIFO cost accepted there. Follow-up, not fixed here: a sender that pipes the send command's stderr and treats a timeout as failure (merge-queue's notify path) still cannot tell a persisted send from a lost one from the exit code alone; it should read the receipt line on stderr before retrying.

Drain safety, from the code (`drain_headless` in `rs/agentctl/src/subagents/headless.rs`, the headless branch of `agentctl drain`): drain only reads the pending and inflight identifiers, sends `wake` over the wrapper's control socket, and polls each identifier's queue state while it waits. It takes no lifecycle, queue or delivery lock and moves or types nothing, so the wrapper (whose `deliver` takes the delivery lock) is the sole drainer and drain is safe beside a live wrapper; with no wrapper running the wake reports blocked and the inputs stay queued. `--max-items` is reporting only: it truncates the identifier list drain waits on and reports, and does not limit what the wrapper actually delivers, which may take more (a turn-boundary batch, for one).
