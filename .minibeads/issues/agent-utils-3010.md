---
title: 'services-turnover-blank-unit: a failed turnover names the unit and reason, never a blank unit'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- services
created_at: 2026-12-12T10:47:07+00:00
updated_at: 2026-12-12T10:51:59+00:00
---

# Description

A sanitized live report had `agentctl services turnover` exit 1 with a
blank unit in its `run-failed` notify, while the refresh reports all
exited 0. Some units refreshed, one was skipped for
`needs-daemon-reload`, one was inactive, and the bridge worked.

The skip hypothesis does not hold in code. In
`rs/agentctl/src/services/refresh.rs`, an inactive non-restore unit and
a move that needs a daemon-reload without `--allow-reload` are both
`skipped` entries that leave the refresh exit code alone. That is also
the documented contract in `common/docs/agentctl/services.md`: such a
skip is named, does not change the exit status, and the other units are
still tried.

The defect is the aggregation in
`rs/agentctl/src/services/turnover.rs`. An applying run's exit 1 comes
only from a nonzero refresh report or from the global binary move after
the refreshes, so clean refresh reports beside exit 1 point at the
global move. Yet the failure alert discarded every cause it had: it sent
one `run-failed` phase per registry with an empty `TURNOVER_UNIT`, no old
commit, and only `exit-<code>` as the verdict. Only skipped unknown
units got a second, named alert. A refreshed bridge, a
needs-daemon-reload skip, and an inactive skip therefore arrived beside
an unexplained blank-unit failure. The `unit-done` verdict for a skip
also dropped its reason, so notify readers saw only `skipped`.

A fake-host fixture with generic names reproduces both halves. Refreshed
units beside the two skips exit 0, and the same mix with a global binary
whose post-move verification fails exits 1 with every refresh report at
0 and a blank `TURNOVER_UNIT`.

# Design

Collect the named causes of a failing turnover instead of discarding
them:

- Refresh entries that were refused, failed unchanged, rolled back, or
  failed their rollback, with their error or reason. An interrupted
  refresh names the first unit it did not attempt, which needs the
  refresh report to record why a unit was not attempted.
- A failed global binary move, named by its path and reason.
- Unknown, unreadable, and ahead units, plus an unknown tab-gardening
  row in report mode, so removing the blank alert loses no failure.

Send one `run-failed` phase per affected registry. Its unit field names
that registry's failing units, and its verdict is
`exit-<code>: <unit>: <reason>` for each cause. A cause with no registry
of its own, such as the global binary, goes to each discovered registry,
as the blank alert did. Skips are never causes. A `unit-done` verdict
keeps its entry's reason or error, so a skip reads
`skipped: needs-daemon-reload: ...` or `skipped: the unit is inactive,
not active`.

A reason has two audiences. The local report and refresh
`report.json` keep the full diagnostic. Notify gets a summary from
the producer, never a scrubbed copy: a definition difference names
the differing keys only, and no `sh -c` script, raw parse value,
`systemd-run` output, or gardening config error reaches an agent.
The verdict is at most 8192 bytes and the unit field at most 2048
bytes, each with a truncation marker, so a large pin or many causes
cannot make notify fail with `E2BIG`.

Exit codes do not change. A skip or inactive unit does not fail an
otherwise successful run, and a real refresh or global failure still
exits 1, 4, or 75 as documented, now with the unit and reason printed.

`services` is Rust-only: the Python edition refuses it in
`py/agentctl/cli.py`, and the harness support matrix has no services
cell to update.

# Acceptance Criteria

- Refreshed units beside a needs-daemon-reload skip and an inactive skip
  exit 0, send no `run-failed`, and name each skip with its reason.
- The same mix with a failed global move exits 1, every refresh report
  exits 0, and each `run-failed` names the global binary and its reason
  without blaming the skipped units.
- A rolled-back refresh, a downgrade refusal, and a skipped unknown
  unit alert by unit name and reason, with no blank unit. Unreadable,
  unknown-gardening, and rollback-failed alerts are covered too.
- A synthetic sentinel in an unreadable script and a transient
  environment difference reaches no notify environment. The local
  report on disk keeps the difference, and many causes bound both
  notify fields with the truncation marker.
- Help and the services guide, which the embedded guide links to, state
  the named-alert contract.

# Notes

[spacecraft-preview] Filed 2026-12-12 from the sanitized report above and
the code audit. No live turnover, refresh, or registry was touched;
fixtures use generic names only.

Resolution: turnover collects each named failure cause and alerts each
affected registry with its units and reasons. Skip and pin verdicts keep
their reasons, and an interrupted refresh records why its first unit was
not attempted. Notify summaries carry no raw unit values and are
bounded, while local reports keep full detail. Exit codes are unchanged.
