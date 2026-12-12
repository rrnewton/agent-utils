---
title: 'agentctl-py-drain-relocks-delivery-under-pane-lock: the Python drain takes the queue delivery lock while it holds the pane target lock, against the documented lock order'
status: open
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
created_at: 2026-11-30T22:30:00-05:00
updated_at: 2026-11-30T22:30:00-05:00
---

# Description

The documented lock order (rs/agent-queue/src/lib.rs, about lines 99-103) is: registry lifecycle lock, registry identity lock, queue delivery lock, queue binding lock, then the host-wide pane (target) lock. The Python drain `_drain` (py/agentctl/agent.py) releases the delivery lock (`fcntl.flock(descriptor, fcntl.LOCK_UN)`, about line 2592) before it takes the pane target lock (`_lock_resolved_target`, about line 2598). After the readiness wait it relocks delivery (`_relock()`, about lines 2618 and 2633) while it still holds the pane lock: pane, then delivery.

`_relock` waits with a bound (`_acquire_flock_bounded`, up to the drain's deadline), so no deadlock has been seen. But a path that holds delivery and then waits for the same pane lock would wait on this drain until the bound expires.

Found while checking #2636's lock ordering: the layout migration never takes the pane lock, so #2636 is unaffected.

# Design

- Audit for any path, in Python and Rust, that takes the delivery lock and then the pane lock (the documented order). With this drain's pane-then-delivery, such a path can wait on the drain until a bound expires.
- Then either restore the order (release the pane lock before relocking delivery, if the delivery after it allows) or document the exception and why its bound makes it safe.

# Acceptance Criteria

- Notes list every delivery-then-pane path found, or say none exists.
- The drain follows the documented order, or the exception is documented in the lock-order comment with its bound.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb; the number is from coordb. Related: #2636, #1480.

[spacecraft-preview] Audit of both editions, 2026-12-12. The documented
exception is false, so the order is restored instead. A Python drain with
no deadline waited for delivery without a bound after readiness, and its
post-typing commit used a raw blocking flock, so that wait was unbounded
even with a deadline. The Rust drain had the same reversal at readiness,
at a batch commit and at a single commit, unbounded with no lock timeout
and no deadline. Python was worse still: the raw unlock never deregistered
the counted hold, so each later relock in that thread was a no-op and the
claim ran without delivery, until the raw commit flock wedged.

Every delivery-then-pane path found:

- Both editions: `move_to_project_workspace`, in its recovery and its
  perform operation, where `rebind_queue_after` holds delivery and binding
  across a pane lock; `rename` and its finish path; presentation repair;
  a revive journal completion; and, after this fix, a new-conversation
  rebind and a drain that yielded its pane and retakes it after delivery.
- Rust also: a fresh revive launch, and a stop that took its retirement
  queue locks before the pane lock for dead, legacy or managed retirement.
- Python's fresh revive and its legacy and managed retirement take the
  pane alone, and its dead-adoption retirement takes queue locks with no
  pane, so none of those is a delivery-then-pane path.

The other reverse path found was `anchor_new_conversation` in both
editions: it held the pane, then its rebind waited without a bound for
delivery and binding. It now prepares the queue and holds both queue
locks before the pane, so a queue created meanwhile cannot slip in later.

Everything else was checked and adds no waiting edge. Pane alone, with no
delivery take inside: ordinary and custom anchor, relay promotion,
promote, adoption, session prompts, Rust stale-composer recovery and
live-model, and the workspace-allocation lock, which is a leaf. A
countermand waits for a second pane for two seconds only. Delivery alone:
enqueue, cancellation and withdrawal, chat population, Python queue
mutators, and Rust redaction and registration retirement. The layout
migration only try-locks lock files inside an agent directory and never
takes a pane, and per-item claim locks are only ever tried. No in-tree
caller enters a drain holding the pane; a caller holding counted delivery
keeps it, and the drain then takes the pane after it.

The drain now tries delivery without waiting under the pane. When a holder
has it, the drain releases the exact pane, waits for delivery, retakes
that pane after it and probes readiness again under both locks before
claiming. A pane ready now proceeds; one that is not keeps a terminal or
spent first look, and otherwise returns to the readiness wait with the
budget its waits have not spent. The item is still re-read under delivery.
After typing, the claim keeps the item this drain's across the same yield,
and the exact pane is retaken for the verdict reads. Python releases
delivery through the counted registry and verifies the queue generation
on each take, as Rust already did.

[spacecraft-preview] Review correction, 2026-12-12. A re-read alone did
not prove an item unretired in Python, because cancellation writes its
tombstone without a lock and cannot take delivery while a competitor
holds it, so the inbox item can remain. Python now takes the same last
retirement look as Rust, after the inflight move and the claim, and sets
a blocked retired item aside instead of writing it back as pending. Its
pre-typing pane retake is bounded by the drain deadline, so it never
holds delivery past that deadline; the first pane lock, taken with no
delivery held, and the post-typing commit remain unbounded. A failed
commit retake closes the claim instead of leaking its flock.

[spacecraft-preview] Second review correction, 2026-12-12. Setting a
retired item aside in Python left its tombstone, so every later Python
send or drain refused the queue and no item remained for a Rust drain
to clear it; the tombstone is now unlinked and `cancel/` synced after
the move or removal, as in Rust. The first pane lock is bounded by the
drain deadline too, through the same bounded target lock as the
retake, which closes a partly taken lock on the deadline error; the
typing and its post-typing commit remain outside it, and the CLI help
says so.
