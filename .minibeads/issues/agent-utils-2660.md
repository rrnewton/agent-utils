---
title: "gate-admission-unreadable-runs-refuse-grant: a grant skips an unreadable runs/ record and can admit one gate too many"
status: closed
priority: 2
issue_type: bug
assignee: cl-gateticket
labels:
- gate
- admission
- safety
created_at: 2026-12-01T07:40:00-05:00
updated_at: 2026-12-01T08:58:00-05:00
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

## Resolution

[opus 5.5] Fixed in c0a44131c (2026-12-01, cl-gateticket), landed as 433a2e417 + bcdacf6fc + 149ac7e59 replayed onto main; the changed files are identical to the gated ones.

- (1) Strict, as coordb decided: under the admission lock one read of the run records (Admission.run_records) yields both the readable records and the unusable ones (a read error, or whole JSON that is not an object). try_grant refuses every grant while any is unusable and gives the class rules exactly the records that read; the reap never removes an unusable record. The gate notes it once per process with how to clear it (remove it once no gate owns it); `gate.py queue`, `queue --explain` ("blocked by an unreadable run record <path> (<why>)") and `status` name it. Unreadable queue/ and deferred/ files are unchanged.
- Review fold-in: the first version read each record twice, so a record that read whole and then failed was left out of the count and a shared ticket could be admitted beside a live exclusive run (reproduced by coordb's probe); the single snapshot closes that.
- (2) Readers without the lock re-read a read error (EMFILE, EIO) like a torn body: a hold file gone on the re-read is no hold, one that keeps failing still counts as held (fail closed). The hold line names the file, and the --no-wait-hold refusal names the release command and says an unusable hold file has no end.
- (3) cross/loadgen.py counts runs/*.json, never a publish temporary.
- Version skew (also in gate.py's hold documentation): a gate.py copy older than #1954 (a pinned snapshot, another lane's checkout) reads an unusable hold file as no hold, and a waiter older than #2660 leaves an unreadable runs/ record out of its count and can grant past it; both hold only for gates that run this code. The refusal is checked in try_grant ahead of the class rules, so the mixed-versions test's legacy-client double keeps its interface unchanged.
- Not done (optional review nits): staging the temporary before taking the admission lock to shorten its hold time, and a separate-process test of the reap racing a publish.
- Tests: 8 new in py/tests/test_gate_admission.py (an EMFILE run record refuses shared and exclusive grants until it reads; a "[1, 2]" record refuses and is named by queue, explain and status; one read error on any of a live exclusive record's reads never admits beside it; a failed shared record admits once it reads; transient and persistent hold read errors; an errored then live hold is held; the --no-wait-hold refusal names the file; loadgen ignores temporaries); red on main before this. Gate pass on c0a44131c: 86 steps, full selection, none failed, incomplete or known-red. Cold review by coordb: READY after the fold-in.
