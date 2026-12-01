---
title: 'agentctl-list-fast: make agentctl list bounded and fast on large registries'
status: closed
priority: 1
issue_type: bug
created_at: 2026-11-29T20:36:00.000000000+00:00
updated_at: 2026-11-29T20:36:00.000000000+00:00
---

# Description

`agentctl list` is too slow and too verbose on a large registry. On a registry
with about 175 agents on a loaded host it took about 149 s and emitted about
32,220 lines of JSON. A periodic stuck-agent scan that bounds `list` at 150 s
timed out twice in a row, so no agent panes were read at all; the bound was
raised to 420 s only as a stopgap.

The suspicion is that `list` probes each agent (pane state, multiplexer state)
serially, so total time grows linearly with registry size and with per-probe
latency on a loaded host, and that the default JSON output carries far more
per-agent detail than a scan needs.

# Design

Measure first, without changing code:

- Profile `agentctl list` against a local registry read-only and against a
  synthetic registry of about 175 fake agents (fake panes / fake multiplexer
  where the code allows; never real multiplexer writes).
- Report time per phase (registry read, per-agent probes, multiplexer calls,
  JSON render), whether probes are serial, and the per-agent output size that
  produces the tens of thousands of lines.
- Cover both the Rust edition and any Python edition that still serves `list`.

Then design, for review before code:

- Bounded parallel probes: a worker cap, a per-agent deadline, and a probe
  that times out reported as such, never a hang.
- A registry-only fast path flag that reads the registry without probing.
- Possibly a smaller default output. Keep `--json` backward compatible: no
  field removed from the existing JSON without a version note; check who
  parses it in this repository first.
- Check the harness support matrix and update it in the same change if
  behaviour changes.

Tests follow rule 346: wait on conditions, with no wall-clock budgets in
gating tests.

# Acceptance Criteria

- The time cost of `agentctl list` is attributed per phase from measurement,
  including whether per-agent probes are serial.
- `list` on about 175 agents completes in bounded time that does not grow
  linearly with per-probe latency; a slow or stuck probe is reported as
  timed out rather than hanging the listing.
- A registry-only fast path returns registry data without any per-agent probe.
- Existing `--json` fields are unchanged, or any removal carries a version
  note and the in-repository parsers are updated.
- New tests wait on conditions and use no wall-clock budgets as gate
  conditions.
- The harness support matrix matches the shipped behaviour.

# Notes

Reported 2026-11-29. The measurement must never read or run against another
team's registry; only the local registry (read-only) and synthetic registries
are in scope.

Closed 2026-12-01: landed on main as 3b25be1dc (bounded parallel probes,
15 s per-agent deadline with probe_timed_out / probe_late rows,
`list --no-probe` record-only rows, one-pass children counts, resolve
reuse; both editions). Gate on f9ffbe2ed was red only on two untouched
vibe-talk browser steps; the solo rerun 1796132758159354801 passed both
on the exact head and the landing carried the liaison's STEP-WAIVER
lines for them. Python list rows carry profile_drift (from status)
while Rust list rows never have; that predates this change. The watcher
census (restore.rs) follow-up stays separate, as agreed.
