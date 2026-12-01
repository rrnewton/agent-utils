---
title: "gate-admission-ticket-partial-read: queue ticket is written non-atomically and readers can see a partial file"
status: closed
priority: 2
issue_type: bug
labels:
- gate
- admission
- race
created_at: 2026-11-20T06:58:00-05:00
updated_at: 2026-12-01T07:40:00-05:00
---

# Description

[watermelon-full-preview] A gate queue ticket is created with `path.write_text(json.dumps(ticket))` directly at its final pathname (`scripts/gate.py:1838`; same pattern for deferred notes at line 1866 and deferred-state updates at line 1896). A reader can therefore observe the ticket between the file being created and its contents being flushed: an empty or partially written JSON document. gate.py's own `_read` tolerates this (`except Exception: return None`), but a strict reader that trusts the filename's presence crashes on the partial body.

Evidence from mu-recoverroll's path-selected gate of efd11ff2 (2026-11-20): exactly one step failed, `python.repository-infrastructure.test`, on `tests/test_gate_admission.py::test_the_phase_mark_requires_a_live_parent`. The test's `_wait_for_queue` (py/tests/test_gate_admission.py:225) waits only until the ticket filename exists, then the test calls `json.loads(ticket_path.read_text())` on `admission/queue/*.json` and got `json.decoder.JSONDecodeError: Expecting value: line 1 column 1 (char 0)` — the decoder dump shows the body was the empty string while the writer was still writing under parallel gate load. The same test passes 5/5 alone under heavy-slot.sh (about 6.3 s each), so the failure is load/timing-dependent, not a deterministic error in what the ticket contains. Cause, in one line: the ticket is written non-atomically at its final pathname, and this reader does not tolerate a partial file.

# Design

Write admission state (queue tickets, deferred notes, run records) to a temporary file in the same directory and `os.replace()` it into place, so the final pathname only ever appears with complete contents; and/or make strict readers treat a parse failure as "not yet complete" and retry until a bounded condition-based deadline instead of crashing (owner rule 346: condition-based waits only, no wall-clock budgets). The atomic write fixes all readers, including future strict ones, without teaching each reader to retry; applying both sides is also acceptable. Whichever side the gate owner prefers, filename order stays enqueue order and no fairness/ordering behaviour changes.

# Acceptance Criteria

- A queue/deferred/run filename never exists with a partial body (temp file plus rename), proven by a regression test that reads the queue continuously while many tickets are enqueued.
- `test_the_phase_mark_requires_a_live_parent` passes under full parallel gate load, not only solo (5/5 solo passes are already demonstrated).
- `gate.py status` and `gate.py queue` output and ticket ordering are unchanged for well-formed state.

# Notes

Filed by mu-recoverroll from its own gate evidence (#1923 wrkslots-recover-late-census-rollback follow-up gate), at coordb's direction ("don't fix it in this lane"). Reserved number #1954 from coordb. Not a behaviour change to the census or any wrkslots path; the race is in gate admission state publication and one strict test reader.

## Resolution

[opus 5.5] Fixed in 5d2d2ab81 (2026-12-01, cl-gateticket), landed as 7b293a853 + ee42913fe replayed onto main; the changed files are identical to the gated ones.

- Writers: one helper, write_state_atomic, writes a temporary in the same directory (".<name>.<pid>.<token>.tmp"), fsyncs it and os.replace()s it into place; a failed write keeps the old file. Used for the enqueued ticket, the in-place defer_waiting rewrite, deferred notes, the grant's runs/ record, the hold (plus a directory fsync), the admission-dir migrate copy of the hold, and the hold-report state. A dead writer's temporary is reaped under the admission lock.
- Readers holding admission.lock never meet a write in progress (every gate.py version writes under it). The reap removes only a torn body (empty, or partial JSON), with a note; an unreadable file or whole JSON of another shape is kept. Readers without the lock (hold, the parent check and owner-tier inheritance, the post-enqueue starvation check, measurement-hold declarations, the hold-report state) re-read an empty or partial body a bounded number of times; a vanished file is absent; otherwise the file is left out of that pass with a "#1954" note.
- The hold fails closed: a hold.json that is present but unusable after the re-reads counts as a hold until `gate.py hold --release`; only an absent file is no hold.
- Unchanged: the append logs (gate ledger, history.jsonl, defer observe log) and evidence copies. Writers outside agent-utils (the harness gate-hold and interleave scripts, the disk-hold keeper through `gate.py hold`) already wrote a temporary and renamed it.
- Known gap, not fixed: the hold-report state is a read-modify-write without a lock, so concurrent gates can lose an update (at worst a hold report repeats). The review's follow-ups are #2660.
- Tests: 12 new in py/tests/test_gate_admission.py (a writer paused halfway by a seam for the enqueue and the rewrite, settle retry and skip, reap, failed write, fail-closed hold in process and end to end, measurement holds vanishing or torn); 11 are red on main's gate.py, the 12th (polling during 30 enqueues) can pass there by luck. Gate pass on 5d2d2ab81: 77 steps, full selection, none failed, incomplete or known-red. Cold review by coordb: READY.
