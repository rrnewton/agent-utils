---
title: "gate-admission-unreadable-runs-refuse-grant: a grant skips an unreadable runs/ record and can admit one gate too many"
status: open
priority: 2
issue_type: bug
assignee: cl-gateticket
labels:
- gate
- admission
- safety
created_at: 2026-12-01T07:40:00-05:00
updated_at: 2026-12-01T07:40:00-05:00
---

# Description

[opus 5.5] Follow-ups from the cold reviews of #1954 (coordb, liaison 1410), in priority order.

1. An unreadable runs/ record is skipped during a grant, which fails open. `Admission.runs()` leaves out a runs/ file it cannot read (EMFILE, EIO, EACCES) or that is whole JSON of another shape. Since #1954 the reap keeps such a file instead of deleting it, but try_grant's count of running gates still omits it, so in that pass a gate can be admitted beside the running gate it should wait for: one over the slot cap, or beside an exclusive run.
2. A transient read error on hold.json makes a --no-wait-hold gate refuse at once. Since #1954 an unusable hold.json counts as a hold until released, and it stays fail-closed; but an EMFILE or EIO read error is not retried before a --no-wait-hold gate exits 79, and the refusal line does not name the hold file.
3. cross/loadgen.py counts running gates with `iterdir()` of runs/, so a publish temporary (".<name>.<pid>.<token>.tmp"), or a stale one before the reap removes it, counts as a gate.

Version skew: older gate.py copies (any pinned snapshot or lane checkout) still read a torn or unusable hold.json as NO hold until they move to main.

# Design

1. In try_grant, under the admission lock, refuse the grant for this pass while any runs/*.json is present but unusable, and log the file and why (once per process); the waiter polls again. grant_blockers reports the same blocker, so `gate.py queue --explain` names it.
2. Re-read a hold.json that fails with a read error a bounded number of times, as the settle does for a torn body, before counting it as held. The --no-wait-hold refusal and the waiting line name the hold file and `gate.py hold --release`.
3. loadgen counts runs/*.json only.

Hold behaviour stays fail-closed throughout.

# Acceptance Criteria

- A grant is refused while a runs/ record cannot be read (an injected EMFILE-style read error) or is whole JSON of another shape, with a log line naming it, and is granted once the record reads again; the test is red on main.
- A --no-wait-hold gate retries a transient hold read error and admits when the retry finds no hold (or a whole expired one); a persistent error still refuses with exit 79, naming the file and `gate.py hold --release`.
- loadgen's count of running gates ignores dot-temporaries in runs/.
- gate.py's module documentation states the version skew above.

# Notes

Filed by cl-gateticket at coordb's direction after #1954 landed (ee42913fe). Optional nits from the review: fsync inside the admission lock adds to lock hold time (stage the temporary before taking the lock where the content allows it); a separate-process test of the reap racing a publish. The hold-report state's unlocked read-modify-write (at worst a repeated report) is recorded in #1954's Resolution.
