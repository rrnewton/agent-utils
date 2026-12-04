---
title: 'gate-journal-load1-per-step: record host load1 per gate step and a hot-run summary in the ledger'
status: closed
priority: 2
issue_type: feature
assignee: mu-loadjournal
labels:
- gate
- dagrun
- observability
created_at: 2026-12-03T08:46:00-05:00
updated_at: 2026-12-04T05:15:00-05:00
closed_at: 2026-12-04T05:15:00-05:00
---

# Description

The owner's hot-load rule: "hot" means host load1 >= 237 (75% of 316 threads) for the WHOLE run, and every flake ruling needs a load1 figure per run. Today no gate journal or ledger row records host load, so no gate run can show it; a side logger (~/.local/state/agent-utils/load1.log) exists but needs matching by time and is not reboot-persistent.

# Design

- At each step's start and end, the runner reads /proc/loadavg (load1, load5) in-process (no extra process per step) and records it in the step journal: load1_start/load5_start on step_start; load1_end/load5_end plus load1_min/load1_max over the step on step_end. During-step samples come from the runner's existing per-step monitor loop where one exists.
- A missing or unreadable loadavg source is recorded as null and never fails the gate or the step.
- The gate ledger row gains a per-gate summary computed from the journal samples: load1_min, load1_median, load1_max, and hot_whole_run (true only when every sample is >= 237; the threshold is a named constant).
- New fields are additive and optional; existing ledger/journal readers ignore unknown fields.
- The loadavg source is injectable so tests use a fake source with no wall-clock timing and no real load.

# Acceptance Criteria

- Step journal records carry start/end load and per-step min/max; the ledger row carries the per-gate min/median/max and hot flag both ways.
- Missing/unreadable loadavg records null and never fails the gate.
- Tests use a fake /proc/loadavg source: start/end recorded, min/max/median, hot flag both ways, missing source as null. Nothing time-sensitive.
- Ledger/journal readers in this repo keep working; the fields are documented where the ledger/journal schema is documented.
- Pre-gate checks pass: fmt/clippy if Rust is touched, strict mypy for Python, the package-contract test, check_issue_parse, check_client_names; new test files are listed in validation/components.json.

# Notes

Filed 2026-12-03 by mu-loadjournal for coordb (liaison 1581); the number is pre-assigned. Owner hot-load rule from liaison 844; test rule 346 (nothing time-sensitive).

## Resolution

[watermelon-full-preview mu-loadjournal] Landed on main as a53c20e61 (2 commits, d54176cd7..a53c20e61; gated tree blob-equal on all 12 files), gated as ec8dcb3bc (pass, 2026-12-04, 376 steps, no failed, incomplete or known-red steps). The gate row itself carries the new summary: load1_min 131.84, load1_median 211.0, load1_max 254.12, hot_whole_run false. Design note: the median is weighted by step samples (per-step integer-bucket histograms merged), not by wall time, and is documented as such. Issue file landed earlier as 45da45065.
