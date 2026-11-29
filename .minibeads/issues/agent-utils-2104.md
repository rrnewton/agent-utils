---
title: 'wrkslots-refusal-class-json: type each recover-absent-validate-rows refusal with refusal_class and retryable'
status: closed
priority: 1
issue_type: feature
labels:
- wrkslots
created_at: 2026-11-22T08:45:00-05:00
updated_at: 2026-11-22T08:45:00-05:00
---

# Description

A consumer's validation reaper retires absent validation rows with recover-absent-validate-rows --apply --format json and retries refused rows one by one. To decide which refused rows to ask again it must classify each refusal, but the JSON carries almost no typed signal: only the journal-busy status and the lock-busy reason; the seal-in-progress refusal is documented as retryable yet reported only as text, so the reaper matches a message prefix that breaks silently if reworded. On one host the worker log recorded about 16 distinct refusal kinds over a night, from transient census bounds to row-permanent conditions.

# Design

Add refusal_class and retryable to every refused rows[] outcome, and to the top-level object when a refusal aborts the whole command. Classes: busy (a live mutation holds what the call needs; retry soon), moment (host state at this moment; retry later), owner (clears when the recorded owner exits or its heartbeat expires), operator (an operator step is needed: unhold, recover, inspect), row (decided by the row record, this host identity and the wrkslots code; no retry helps until one changes). retryable is false only for row. Map every refusal raised on this command path to exactly one class at the raise site (typed exceptions where they exist), with a test that fails if a refusal on the path reaches the JSON unclassed. Python and Rust editions agree. This is command output only, no persisted state. Related: #2088 (judge row-only refusals before taking the locks) and #2100 (honour the recorded host alias in the locality check).

# Acceptance Criteria

- Every refusal on the command path carries a class; tests cover one refusal per class plus a whole-command abort; the seal-in-progress refusal is busy; the JSON schema and the user guide document both fields; Python and Rust agree.

# Notes

Drafted by a consumer's test lane from its reaper logs; filed by the coordinator.

Implemented on mu-refusalclass/2104: classification lives on the exception
(typed subclasses for busy/moment, raise-site classes elsewhere; a recorded
owner on an indeterminate host classes as row, its live/heartbeat cases as
owner); the JSON emitter raises rather than print an unclassed refusal.
#2088's pre-lock checks call the same raise sites, so their refusals class
identically; its cli.py hunks adjoin this lane's handler edits and rebase
cleanly in either order.

## Resolution

Landed on main as 515e3ab3 (gate on 2434e24f3 green apart from one
unrelated agentctl flake, green on its solo rerun). Every refused
rows[] outcome and whole-command abort now carries refusal_class and
retryable in both editions; later refusals from #2146 and #2219 on
these paths are classed in the same scheme. Output only; no persisted
field was added, so no consumer notice is owed.
