---
title: 'agentctl-queue-undeliverable-head-blocks: one queued prompt with terminal escapes blocked a lane''s whole queue for 40 minutes'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-04T21:10:00-05:00
updated_at: 2026-12-04T21:10:00-05:00
---

# Description

On 2026-12-04 a neighbouring team's lane queue stalled for about 40 minutes. One queued entry held terminal colour escapes (ESC[33m and similar, test output pasted by another agent). Every delivery pass refused it ("prompt text contains NUL or terminal escape characters; nothing was typed", `rs/agentctl/src/submission.rs:1762`, also `unknown_harness.rs:185`), and because delivery is strictly in order it held back every later entry: 42 entries, the oldest 36 minutes, while watch reported "typed 0 this pass". The sender's `agentctl send` had returned normally, so nobody was told. The entry was retired by hand with `agentctl queue retire --entry`, and the queue moved again.

This is lossy transport in practice (owner rule 396: relays never drop, hold or delay messages): a single bad entry delays every message behind it and the sender never learns.

# Design

- Prefer DELIVER over refuse: render control characters visibly (ESC as `\e` or `␛`, NUL as `\0`, other C0/C1 controls likewise) so the text arrives intact and harmless. Refuse at enqueue only what cannot be rendered, and then the SENDER's `send` fails with the reason. Never report OK for an entry that will never be delivered.
- No head-of-line block, ever: an entry that fails delivery N times (a count, deterministic, not time-based) moves to `failed/` with its reason, a notice goes to its sender and to the registry's coordinator, and delivery continues in order behind it.
- watch names a blocking entry by id, age and refusal reason on its next pass.
- One shared rule for every delivery path (pane, headless, cloud; every harness: Claude, Codex, Muse, unknown).

# Acceptance Criteria

- A test enqueues text with ESC sequences and NUL and shows it is delivered rendered visibly (or, for what can't be rendered, the sender's send fails with the reason); one test per delivery path (pane, headless, cloud).
- A test with a poisoned head entry followed by 3 good entries shows the 3 good ones are delivered in order, the head moves to failed/ after N failed attempts with its reason, and notices reach the sender and the coordinator (deterministic: no sleeps, no wall-clock budgets).
- A test shows watch's next pass names the blocking entry's id, age and reason.
- Each new test is shown red on main first.

# Notes

Reported 2026-12-04 9:05 PM ET by a consumer team's lead (one of their lanes; entry 01796433820053674137-1972834, retired by hand). Related closed issues: #900 (paste escape replies), #884 (pane lock on unobserved paste). Requirements from the liaison (2026-12-04): deliver-over-refuse, no head-of-line block, one rule for every path. Filed at coordb's request.
