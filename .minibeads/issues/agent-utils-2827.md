---
title: 'wrkslots-eden-remove-salvage-holds-global-locks: an unbounded Sapling call in Eden removal holds the registry locks and freezes every slot mutation on the host'
status: closed
priority: 1
issue_type: bug
labels:
- wrkslots
- eden
created_at: 2026-12-05T13:58:17+00:00
updated_at: 2026-12-19T07:30:27+00:00
closed_at: 2026-12-19T07:30:27+00:00
---

# Description

A `wrkslots remove` of a dead-owner Eden slot with a clean Sapling status entered the Eden remove sequence's salvage step and hung there for about fifty minutes. Its Sapling child sat in futex waits with about twenty sockets open and little I/O, holding only read locks on the shared backing: the shape of a network wait, against a lazy store whose service timeout is an hour. While it hung, wrkslots held the registry's global locks (`config.lock` and `ACTIVE.global.lock`), so every heartbeat and slot mutation on the host was refused and slot heartbeats passed their time-to-live. The hang ended with a signal to the Sapling child; wrkslots exited with no journals written and the slot unchanged.

The cause is structural, in two parts. First, the salvage precheck compared the 12-char short hash from `sl id` with the recorded 40-char head; they never match, so salvage ran on every mounted agent Eden remove, including `sl bundle --all`, which on a lazy store fetches every commit from the server. Second, `_cmd_remove` holds the mutation locks across `_begin_finish`, and Eden records never take the deferred-deletion path, so that salvage ran inline under those locks, through a runner with no timeout. Sapling calls on a lazy backing can reach the network (lazy tree and file fetches, commit-cloud sync), so the needless bundle could stall for the service's full timeout while the host-wide locks were held.

# Design

This is the smallest fix that stops the freeze (the liaison, 2026-12-05). Together, items 1 and 2 mean a remove can never hold the global locks during a Sapling fetch on the salvage path, which is the defect:

1. Compare full hashes. The salvage precheck reads the current node with `sl log -r . -T {node}` instead of `sl id`, so a clean checkout at its recorded revision needs no salvage and runs none. This alone removes the needless salvage behind the hang.
2. When salvage is needed on an Eden slot, remove refuses by name before taking any global lock: "Eden salvage needed for <paths>; slot unchanged; salvage by hand or with the #2824 path". The locked sequence refuses the same way when the checkout changes inside the locked window, and a failed revision read refuses by name instead of reading as salvage needed, so no salvage runs under the locks on any route, ever. No new lock-free salvage machinery is added here; preserving that work is the Eden dead-owner salvage issue's job. A checkout with an outstanding finish journal is a resume, not a fresh removal: the pre-lock check skips it, and the locked sequence refuses a salvage-needed resume by name too, keeping its journal; the operator salvages by hand or with the #2824 path, returns the checkout to a clean tree at its recorded revision, then runs `wrkslots recover`. A not-mounted checkout likewise falls through and refuses or resumes exactly as before.
3. Every Sapling call that remains on that path (the pre-lock check, the safety proof, draft accounting) carries commit cloud off and prefetch off, with the service timeout aligned to a 120-second call bound, and a timeout refuses by name. The configuration keys were each verified to exist in this Sapling (help text, `sl config` readback, and the extension-disable probe), because a misspelled key is silently ignored.

Nothing else changes in this commit. Lock-free verified salvage, staging with hashes, aggregate lock-hold caps, peer-unmount ordering, and the not-mounted checks from the review rounds move to the Eden dead-owner salvage issue as design inputs.

# Acceptance Criteria

- A clean Eden checkout at its recorded revision removes successfully with no salvage bundle or export call, with the test stub returning `sl id`'s real 12-char hash (the stub previously returned the full hash and hid the defect).
- An Eden checkout whose revision moved, or with dirty paths, refuses before any global lock with "Eden salvage needed for <paths>; slot unchanged; salvage by hand or with the #2824 path"; the slot record and mount are unchanged, no finish journal is created, and no bundle call runs.
- Every Sapling call on the removal path carries the commit-cloud-off and prefetch-off configuration, and a Sapling call exceeding 120 seconds refuses by name with the slot unchanged.
- A fresh not-mounted Eden checkout refuses exactly as before (the daemon does not answer), with no journal created; the not-mounted resume of an interrupted removal keeps working. A journaled resume whose checkout changed after its journal refuses by name and keeps its journal.
- Existing Eden removal, recovery, and salvage tests stay green.

# Notes

The guarantee in this issue covers Sapling calls: the `eden` daemon and unit calls under the locks (`eden list`, `redirect list`, `du`, `eden remove` and its stop sequence) stay unbounded exactly as on the base, and a daemon blocked on a fetch can still hold the locks through them. Bounding those belongs to the Eden dead-owner salvage issue.

Named follow-up, carried over from the earlier draft: the create path holds the same locks across unbounded Eden calls (redirection unmount and fixup during Eden create); it is outside this bug's remove scope and gets the same bounded treatment in its own change.

The Eden dead-owner salvage issue builds the lock-free verified salvage this fix deliberately does not attempt: its design takes the review findings from this issue's rounds (staging with hashes and publish by rename, aggregate lock-hold caps, peer-unmount ordering, not-mounted checks, and the bounded-runner kill conditions) as inputs.

Closed on 2026-12-19 for the same reason as #2824 wrkslots-eden-dead-owner-salvage: the freeze fix landed, and leaving this open kept an interim rule in force that nobody could tell was stale. Full-hash comparison, refusing salvage under the locks on every route, and the offline Sapling configuration with its per-call cap arrived in `b947ff8dae` through `d3cb7a068b`. Its own notes above were careful about the limit, and that limit was real: daemon and unit calls under the locks stayed unbounded, and nothing capped the sum of slow calls that each fit their own bound. Aggregate and daemon bounds therefore moved to #3187 wrkslots-eden-remove-aggregate-timeout, which also carries the one current interim rule.

Nothing here claims a running verification. Tests for the fix used scratch fixtures, and the later stack hasn't touched a real daemon or a lazy checkout either. The named create-path follow-up above also remains outside this issue's remove scope. I found no separate issue carrying it, so it now has its own open one, #3190 wrkslots-eden-create-unbounded-locks, rather than living only in this closed issue or being quietly absorbed here. That issue covers more than the redirection unmount and fixup named above, since verifying the create path turned up the host-cap census, the clone and its probes, discovery, the draft capture and the rollback daemon calls running unbounded under the same locks.
