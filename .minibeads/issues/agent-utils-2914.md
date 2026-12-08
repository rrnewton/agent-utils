---
title: 'adopted-coordinator-retire: an adopted coordinator record can be retired and its session resumed'
status: open
priority: 1
issue_type: bug
external_ref: gh-374
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-374 (open); GitHub gh-346 is the earlier report of the same failure. After a reboot, an adopted coordinator record cannot be recovered: restore refuses (death unverifiable) and names retire-dead-native as the remedy; retire-dead-native refuses adopted records; retire-dead-adoption refuses for want of a valid current anchor; a fresh start with --resume refuses because the session is registered to the stuck record. The conversation cannot resume under any name without hand-editing the registry. In gh-346 the pane id had also been reused by another harness.

Disposition 2026-12-08: open, distinct from #2716 agentctl-retire-dead-pane-missing-record (the native record whose pane is gone) and #2662 agentctl-revive-old-generation-pane-not-found (a previous-boot entry without a pane blocking revive and retire). This issue is only the adopted record with no valid current anchor. It also owns the anchor part split out of #2913 wsl-host-recovery-gaps.

# Design

Adopted records get a retirement path with the same strength of proof as native retirement: pane gone or pane provably a different generation plus harness death evidence, recorded with expected-record and hash checks. Once retired, the session is free to resume under its own or a new name. Doctor names the working remedy for each refusal state.

# Acceptance Criteria

- The reboot repro retires the adopted coordinator and resumes its session without registry hand-edits.
- Retirement still refuses when liveness is genuinely unverifiable, naming what is missing.
- Pane-id reuse by another harness is detected and handled.
- Tests cover adopted retire, anchor-invalid, and session-reregistration cases.

# Notes

GitHub gh-374 (2026-12-06); duplicate earlier report GitHub gh-346 (2026-11-20).
