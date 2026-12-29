---
title: 'namespace-exit-wait-budget: the namespace exit backstop counts reading /proc against its thirty seconds'
status: open
priority: 2
issue_type: bug
assignee: wrkbox
labels:
- wrkslots
created_at: 2026-12-29T00:04:07+00:00
updated_at: 2026-12-29T00:04:07+00:00
---

# Description

[galaxy-preview] Python's mount-namespace exit wait can refuse a census without waiting at all, and it doesn't need a stuck process to do it. Both of its production callers take the 30-second backstop's deadline from the start of the snapshot, so reading a large `/proc` on a loaded host spends the backstop before the scan meets anybody who's exiting. An ordinary exit met after that gets one probe, one final exit re-check, and a refusal.

The delta review of #3495 census-exit-wait-budget found this beside the two-second wait that issue fixed, and it's the same root shape at fifteen times the scale. That change wasn't the place to take it, since widening a reviewed gate successor is how successors stop being reviewable, but the residual wants its own issue before a hot host files it for us. Nothing live has hit it yet that we know of, which is why this is priority 2 rather than company for #3495.

## Where the deadline comes from

`_mount_namespace_reprobed` in `py/wrkslots/cli.py` does the right thing on its own. It waits on the exit condition itself, a pidfd where one is available and re-probes otherwise, and it derives a deadline of `_MOUNT_NAMESPACE_EXIT_BACKSTOP_SECONDS` (30.0) from the first indeterminate read. The callers then cap that deadline at the `wait_deadline` they supply, and both of them computed theirs before the walk began:

- `_absent_validate_process_snapshot` sets `namespace_wait_deadline` to its clock reading plus 30 seconds, right after listing the PID directories. The snapshot carries no operation budget of its own, so nothing else bounds how long the reading before the first indeterminate namespace can take.
- `_same_uid_process_observations` sets the same deadline at the same point, in a `min` with `budget.deadline`. Its operation budget is a real wall bound and it should keep governing the pass, but the 30 seconds beside it isn't one: reading spends it exactly as it does in the snapshot.

Once that deadline has passed, `_mount_namespace_reprobed` finds no remainder on its first loop. It re-checks the exit conditions, which is worth keeping, and then it raises. A process that would have been provably gone a poll later never gets the poll.

## What a probe showed

A fake-clock probe through both callers settles it without racing anything. The fake `/proc` held two live two-thread processes; reading the first advanced the clock by 31 seconds, which stands in for scan time spent on a busy host, and the second's namespace link read as absent while its `stat` would have vanished on the second probe. Both lanes refused with "mount namespace is indeterminate for live PID 200", both recorded zero sleeps, and neither made the second probe. That's the whole defect in one line each: nobody waited, so the backstop wasn't what ran out.

Reading can't be dismissed as too fast to matter, either. #3495's gate refusal showed a snapshot of a few thousand processes taking well over two seconds under a gate's CPU quota, and the census paths here walk threads and read cgroups or filesystem UIDs per process. Thirty seconds buys a lot more room than two, which is exactly why this hasn't filed itself yet. It doesn't buy a guarantee, and the wait is still least available on the hosts that need it.

The Rust edition has no counterpart to fix. It carries neither the absent-validate snapshot nor the same-UID observations, and a search of `rs/` for the backstop, the re-probe, and both snapshot names comes back empty.

# Design

Give the pass a budget of waiting, as #3495 did for `_CensusExitWait`. Each exit wait deducts what it actually spent, the reading between two indeterminate processes deducts nothing, and a process met once the budget is genuinely spent gets the same final re-check it gets today.

The shape isn't quite #3495's, so it's worth saying where they differ. A stuck process raises here rather than being recorded and read past, which means there's no ten-stuck-processes case to bound: the first one ends the pass. What the shared budget still bounds is successful waits stacking up, since enough slow exits in one pass can spend the 30 seconds between them and leave a later one the remainder. That's the bound #1769 wrkslots-census-exiting-process-indeterminate wanted, and it shouldn't move.

Three things stay as they are:

- **The verdict is the condition, never the clock.** A pidfd ends a real exit's wait at once, the final re-check runs after the last wait, and a live process whose namespace stays absent or unreadable still refuses. The backstop only bounds waiting.
- **The same-UID operation budget still governs its pass.** Waiting shouldn't carry a census past `budget.deadline`, and that budget's own refusal is the honest one when the wall bound is what's binding, since it names the bound, the elapsed time, and the rerun flag. Note the seam while you're there: the budget reads the real monotonic clock where the snapshot takes an injectable one, and the existing fake-clock cases depend on a real deadline far in the future of a fake clock starting at zero. Keep the cases deterministic rather than making them depend on that accident.
- **Nothing defers to the end of the pass.** #3495 left that redesign for evidence its budget is tight in practice, and the same reasoning holds here with more room to spare.

# Acceptance Criteria

- Deterministic fake-clock cases through both callers, snapshot and same-UID: scan time longer than the whole backstop before the first indeterminate namespace, then a process that exits on a re-probe, and the census proceeds. The case above is the natural starting point, and it should fail on today's code with zero sleeps.
- The pass still waits at most 30 seconds in all, plus the usual overshoot of one wait and one final re-check. A case where slow successful exits spend most of the budget and a later one gets only the remainder pins that, since a stuck process raises and can't demonstrate stacking on its own.
- A live process with an unchanged identity whose namespace stays absent still refuses, and so does an unreadable namespace on a live process. The existing #1769 cases keep passing, including the one that asserts the fake clock ends at the backstop.
- A same-UID census doesn't wait past its operation budget, and the refusal says which bound was binding.
- The comments on `_MOUNT_NAMESPACE_EXIT_BACKSTOP_SECONDS` and both callers stop describing a shared deadline and describe a shared budget of waiting instead. No user-guide wording names this backstop today, so check rather than assuming a guide edit is owed.
- No gating case races a real clock. The fake clock moves only when the code waits or the test advances it.

# Notes

[galaxy-preview] Found by the #3495 census-exit-wait-budget delta reviewer and named in the packet that carried that chain to its regate; I surveyed the code again before filing rather than taking the nit on trust, and the probe above is new. The issue number was surveyed against a fresh view of main, every local ref tip, every registered worktree, and the scratch claims and queues, with the full log kept beside the claim file. Prior work is #1769 wrkslots-census-exiting-process-indeterminate, which replaced a 150 ms re-probe window with this condition wait and its shared deadline, and #3495, which fixed the two-second version.
