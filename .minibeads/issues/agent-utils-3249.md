---
title: 'wrkslotsd-nonutf8-environment: the Rust edition panics on a non-UTF8 environment value'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-21T06:42:14+00:00
updated_at: 2026-12-21T06:42:14+00:00
---

# Description

A user whose environment carries any non-UTF8 value can't run the Rust edition of wrkslots at all. Its git and config helpers copy the environment with `std::env::vars()` — 27 sites under `rs/wrkslotsd/src` — and that iterator panics on the first entry it can't decode, so the process dies with exit 101 and a backtrace note before it judges anything. The Python edition carries the same bytes through, so the editions don't just word a refusal differently here; one of them doesn't start.

Hosted CI found it by accident on 2026-12-21, when a test leaked a non-UTF8 variable into its shard and every later Rust parity case panicked on `Err "\xFFback"` at std `env.rs`. The test leak is fixed separately under #2895, which is exactly why this issue exists on its own: a green shard no longer says anything about the product behaviour.

# Design

Read the environment with `std::env::vars_os()` (audit and doctor already do) behind one shared helper, and decide per use rather than per site. Helpers that hand the environment to a child should pass the bytes through unchanged, since that's what Python does and what the child would've inherited anyway. Code that genuinely interprets a value — a path, a name, a number — should refuse that variable by name instead of panicking, and only when it's a variable the tool actually reads; an unrelated non-UTF8 entry shouldn't refuse a command that never looks at it.

`rs/agentctl/src/profiles.rs` has one `std::env::vars()` of its own. Judge it in the same pass, even if the fix lands as its own commit.

# Acceptance Criteria

- A differential case runs both editions with a non-UTF8 value in an unrelated variable, and the Rust edition answers exactly as Python does.
- A non-UTF8 value in a variable the tool interprets refuses by name in the Rust edition rather than panicking, with the Python behaviour named beside it if the two can't match.
- No `std::env::vars()` remains under `rs/wrkslotsd/src`, and the agentctl site is either fixed or named with its own tracker.
- Child processes still receive the environment they received before, byte for byte, apart from the entries each helper already filters.

# Notes

Related: #2895 hosted-recovery-gate, where the shard leak that surfaced this is fixed.
