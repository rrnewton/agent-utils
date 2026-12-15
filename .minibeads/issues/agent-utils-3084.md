---
title: 'farmd-cancellation-setup-race: the proven-group test cancels on the running state, which setup also wears'
status: closed
priority: 2
issue_type: bug
labels:
- farmd
created_at: 2026-12-15T11:12:44+00:00
updated_at: 2026-12-15T11:12:44+00:00
closed_at: 2026-12-15T11:12:44+00:00
---

# Description

[spacecraft-preview] A gate run failed one farmd case of 153
(`rust.farmd.test.log`, run `1797331249932548834-64901ecb`):
`cancellation_and_timeout_stop_the_proven_group` panicked at
`rs/farmd/tests/acceptance.rs:630` because the job it cancelled was
`aborted` with reason `cancelled before spawn; setup cache=none ...`
and `progress: "setup"`, where the test asserted `group gone: true`.
The attempt had started 39 ms after submission and was settled 91 ms
later. Under #3008 job-farm-prototype.

The product was right and the test's premise was wrong. The server
sets a job `running` at claim (`rs/farmd/src/server.rs`, the claim
arm), before the worker has set anything up, and the worker renews
under the `setup` phase until its pre-spawn recheck. So
`wait_state(&id, &["running"])` proves a claim, not a payload, and a
cancel issued on it races setup: usually setup won and the group stop
was exercised, and under load the cancellation arrived first and the
worker did exactly what it promises — its pre-spawn renewal
(`rs/farmd/src/worker.rs`, "Fencing and cancellation rechecked
immediately before spawn") reported `cancelled before spawn` and ran
nothing, with the same answer again if cancellation lands during
runtime preflight. Progress is no better evidence: the worker sets
its phase `running` after that recheck but before preflight, plan,
and spawn, so a renewal can publish `running` for an attempt that
still ends `cancelled before spawn`. No product bug was found, so no
product code changes.

The number was verified free below the 3200 block against
`origin/main`, every worktree, and every ref before the lane started:
#3083 turnover-source-staleness stands, and the 3100 block is not
this lane's to extend. Assembly may renumber beside parallel lanes.

# Design

Test-only, event-based, in the harness's existing idiom — its header
already says timeouts are hang backstops, never verdicts, and
`wait_until` is the bounded wait with a named 60 s backstop.

- The proven-group payload writes its own `spawned-<job>` marker and
  then waits on a release file nobody writes, instead of sleeping
  8 s. The test cancels only on that marker, which only the payload
  can write, and no loaded machine can let the payload finish first.
  The cancelled half's job timeout is 3600 s and its lease 30 s, so
  the hang backstop bounds it rather than a wall clock; 100 ms
  renewals still deliver the cancellation. It now asserts the reason
  begins `cancelled;` as well as `group gone: true`, so a
  before-spawn abort can never pass it again.
- The timeout half keeps its 1 s, because the worker's local timeout
  starts only after spawn: its `timeout:` reason is itself the spawn
  proof, and it now also asserts `group gone: true`. The marker is
  deliberately not asserted there, because a loaded machine need not
  schedule the payload to write it inside the second being timed.
  The gated payload also removes that half's quieter race, where a
  worker stalled past the old 8 s sleep would observe a success
  before its timeout check.
- Before-spawn cancellation stays a separate explicit case, and stops
  leaning on a slow clone. In
  `setup_past_lease_renews_rechecks_and_git_is_isolated` the git shim
  still sleeps 2 s on an ordinary clone (the lease-renewal proof),
  but while a hold file stands it names itself held and waits for the
  test. The cancelled-setup half waits for that held marker, records
  the cancellation while setup provably owns the attempt, releases
  the clone, and asserts `aborted`, a reason beginning
  `cancelled before spawn`, and no `ran-<job>` marker. Before, a
  test thread stalled past the 2 s clone could cancel a payload that
  had already spawned or finished.

No version bump: `scripts/check_tool_versions.py` excludes `/tests/`
and Markdown from tool code, and the shipped tool is byte-identical.

# Acceptance Criteria

- [x] Cancellation of a spawned payload is gated on the payload's own
  marker, never on server state, progress, or elapsed time.
- [x] The payload cannot finish before the cancel or the timeout on
  any schedule; wall clocks left are the named hang backstop, the
  lease, and the 1 s timeout under test.
- [x] Before-spawn cancellation is an explicit held-setup case
  asserting its reason and that nothing ran.
- [x] No product code, version, or changelog change.
- [ ] Focused acceptance green at integration. This slice is UNRUN by
  instruction (no Cargo, gate, or live worker; rustfmt and a shell
  syntax/logic probe of the two scripts only), so the gate that lands
  it is its first execution.
