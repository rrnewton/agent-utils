---
title: 'herdr-run-reuses-dead-restored-pane: herdr-run keeps choosing a pane left dead by a failed Herdr restore instead of re-creating its tab'
status: closed
priority: 1
issue_type: bug
assignee: mu-herdrdead
labels:
- herdr-run
created_at: 2026-11-29T21:05:00-05:00
updated_at: 2026-12-01T01:16:04-05:00
closed_at: 2026-12-01T01:16:04-05:00
---

# Description

After a Herdr restore whose saved working directory no longer exists, a tab's single pane still appears in `herdr pane list` (with `restore_error`: "Saved directory is unavailable. Restore the directory and restart this session." and a cwd shown with a `(deleted)` suffix), but it has no process. `herdr pane process-info <pane>` answers `{"error":{"code":"pane_not_found",...}}`.

herdr-run's bring-up re-validates its cached session only by pane id, labels and the pane/tab/workspace relationship, and its `--no-cache` re-resolve from labels does the same. Neither checks liveness. So both paths choose the same dead pane every time, and every run fails with `herdr-run: pane process-info <pane>: ... pane_not_found` instead of re-creating the tab. The failure is sticky: because the dead pane is never replaced, no later run recovers on its own.

Reported 2026-11-29 by another team's lead coordinator: the defect blocked every GitHub read and write from that team's lanes, since all such operations go through herdr-run.

# Design

In herdr-run's bring-up (both engines where they resolve panes: the Python engine and the Rust engine, whose behaviour the cross-engine differential compares), treat a pane in herdr-run's own configured command workspace as dead when either signal holds:

- `herdr pane list` shows a `restore_error` for the pane, or
- `herdr pane process-info <pane>` answers `pane_not_found`.

Under the existing account-global resolution lock, close that tab and re-create it (same label), then proceed with the run. Log one line saying a dead restored pane was replaced.

Safety bounds, modelled on the existing reap/sweep rules:

- Never close a tab outside the configured command workspace.
- Never close a pane that is live or busy, or that a person may be using.
- The check applies on both resolution paths: the session-cache re-validation path and the `--no-cache` re-resolve-from-labels path.

The herdr-run userguide's "Idempotent bring-up" section is updated in the same change: re-validation now includes liveness.

# Acceptance Criteria

- Tests first, with the existing fake-herdr test doubles, red on main and green with the fix:
  - a restore-failed pane (pane list shows `restore_error`) is replaced and the command runs;
  - a pane whose `process-info` answers `pane_not_found` is likewise replaced and the command runs;
  - a live pane is untouched;
  - a dead pane in another workspace is untouched;
  - both the cache path and the `--no-cache` path are covered.
- No wall-clock budgets in tests: waits are on conditions.
- Focused suites pass (herdr-run crates and tests, and the cross-engine differential locally if cheap), plus formatting, clippy and mypy checks for the touched code.
- The userguide's "Idempotent bring-up" section describes the liveness re-validation.

# Notes

Pre-assigned to mu-herdrdead; the number is the coordinator's. Testing uses the fake herdr only: never touch the live Herdr session's workspaces, tabs or panes.

By design, one listing window remains between the re-judge (`process-info` under the pane lock) and the close: exactly one `panes()` re-list, whose identity and single-pane checks are the last word before `tab close`. The window is unchanged from reap's discipline and is accepted.

## Resolution

Fixed and landed on main as 47d81699a. Bring-up in both editions now re-validates liveness (the `pane_not_found` envelope, parsed exactly and through `display()` quoting; a restore error counts only as confirmation and never behind an unenveloped failure), and replaces a proven-dead pane in the configured command workspace under the resolution lock and the pane's own lock (re-judge, re-list, close at once; same tab label; cache republished). The gate on 7d0cf4245 passed with no failed or incomplete steps; three cold reviews hardened the closing path before landing.
