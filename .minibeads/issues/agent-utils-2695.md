---
title: 'agentctl-headless-stop-lost-in-crash-loop: a real stop can be refused or lost while the harness crash-loops'
status: closed
priority: 1
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T14:55:29-05:00
updated_at: 2026-12-02T00:45:25-05:00
closed_at: 2026-12-02T00:45:25-05:00
---

# Description

[watermelon-full-preview] Found by the #2690 headless-repin-test-single-shot-liveness gate failure (2026-12-01): the fixture's stop was refused (`ok: false`) although the wrapper's stop handler cannot refuse. Static evidence: the control `stop` op (rs/agentctl/src/headless/wrapper.rs, control handling) unconditionally answers `{"ok": true, "stopping": true}` and sets the stopping flag, busy or not. Every `ok: false` therefore comes from the control transport (rs/agentctl/src/headless/control.rs): the per-connection handler answers `the wrapper did not answer in time` after ANSWER_WAIT (15 s) waiting for the run loop, `the wrapper is shutting down` when the request channel is closed, or the client synthesizes not-running/unreachable from connect/IO failures (socket absent or refused, read/write timeout). Two product defects follow for real stops (turnover, restore, wind-downs):

(a) Lost stop between generations. A stop that lands while the wrapper itself is down between generations (its unit restarting it after a restart-limit give-up, or any wrapper restart) finds no socket, is answered not-running, and is lost: the new wrapper starts the harness again as if no stop was ever requested.

(b) Starved stop during exit handling. Harness-exit handling runs synchronously in the run loop (bounded wait, process-group end, leftover cleanup, stderr drain — each seconds-scale, serialized per generation). During a crash loop the loop can stay inside exit handling past the control answer wait, so a real stop gets `did not answer in time` although the wrapper is alive and would honor it at the next tick.

# Design

Make stop durable and promptly answered, in both editions where the code is mirrored:

- Control requests are answered while exit handling runs: exit handling yields to the control channel (drain and answer control requests between its bounded phases), or the control answer for `stop` is decoupled from loop progress entirely. The stopping flag semantics do not change.
- A stop survives the gap between generations: persist a stop marker (written when a stop is accepted, and by the client when the wrapper is unreachable?) — the restart path checks the marker before relaunching a harness and stops instead; the marker is cleared by an explicit start. The exact split is the fix's design choice; the invariant is that an accepted or attempted stop during the gap is never silently lost.
- Client side: `stop` treats did-not-answer as retryable within its deadline instead of returning refusal on the first timeout.
- Tests reproduce (b) and (a) deterministically with fakes (a harness whose exit handling blocks on a test-controlled gate; a stop issued with no socket then a wrapper start honoring the marker) — condition waits only, no wall-clock verdicts.

# Acceptance Criteria

- With exit handling blocked on a test gate, a stop request is answered `ok: true` inside its deadline and the wrapper then stops; red before the fix in both editions.
- A stop attempted while no wrapper listens (socket absent) is honored by the next wrapper start for that agent: it does not relaunch the harness, and reports the honored stop; an explicit start clears the marker.
- The stop client retries did-not-answer within its deadline and reports the final answer truthfully (a refusal after the deadline names that the wrapper did not answer, never a bare false).
- Ordinary stops (idle, busy turn, held input) behave exactly as before; the wrapper and control suites stay green.

# Notes

Diagnosed statically from the #2690 gate failure (the exact refusal JSON was discarded by the asserting fixture; a single diagnostic run to confirm which arm the gate hit waits for disk headroom). Sequenced before the #2690 test change: the test must not be loosened to accept a refused stop.

Window check (2026-12-01, read-only, asked at filing): did the 3:30-7:30 AM ET double-reboot crash loops hit the between-generations window? Checked: both coordinators' headless event logs (every generation's start/stop causes), the boot restore reports, and (permission-limited) the restore unit journals. No sign: every generation that ended in the window ended 'restart-limit' (or 'signal' at the 4:07 AM reboot), none 'stop-request', so no control stop was honored and then overridden; the boot restore executed no revives in the window (its first run was certificate-blocked with zero lanes; its revives ran after the window). A stop attempted in a between-generations gap and lost would leave no trace in these logs by construction, so attempted-but-lost cannot be excluded from logs alone; roughly eighty generation boundaries across the two coordinators were exposed windows that morning.

Closed 2026-12-02: landed on main as 3ee9db2f2 ("agentctl: a headless stop is never refused or lost in a crash loop"), stacked on the validation CPU-budget raise 5e7ccd2ae, after a green full owner-priority gate (375 steps, none incomplete). As accepted: a stop is answered by its control connection thread (never queued behind exit handling), folded into stopping inside exit handling so it cannot lose to a restart-limit give-up, and recorded durably as stop-requested.json; the next wrapper start honors and consumes a pending record, explicit launches clear it, and a wrapper that completes a stop-request stop clears its own record (so a supervisor relaunch after turnover/handback runs normally — the cold review's MUST). Stop clients retry an unanswered stop within a deadline (including the older unanswered wording) and record the stop with a definite recorded answer when no wrapper listens. Deterministic tests cover both windows (a held exit-handling gate; a marker honored at start; a completed stop followed by a bare supervisor relaunch, which fails on the pre-fix shape). Unverified: the single diagnostic run to confirm which window the original #2690 gate hit was never run (both windows are now covered by tests); the Python edition has no headless control surface, so the fix is Rust-only.

One behavior to know: if SIGTERM and an accepted control stop race, the recorded cause is "signal" and the marker is kept, so the next wrapper start honors the recorded stop once (exits 0 without launching) and consumes it; a further start runs normally.
