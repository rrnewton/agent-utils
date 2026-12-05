---
title: 'turnover-defers-only-on-explicit-holds: the scheduled service turnover waited 14 h on five leaked test scopes and then failed silently'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- services
- turnover
created_at: 2026-12-04T19:51:00-05:00
updated_at: 2026-12-04T19:51:00-05:00
---

# Description

On 2026-12-04 the daily scheduled service turnover (05:30 ET) did not run. Its pre-start quiet gate deferred every 10 minutes for 14 hours and then gave up, leaving the unit failed. What it waited on was five transient `dagrun-*` scopes left alive since the previous evening by a lane's boxed orphan-signalling and parent-death tests (each about 0.04 core). Nobody was told when it gave up; a team health tick noticed the failed unit hours later.

This conflicts with the owner's 2026-11-21 rule: work is designed for a hot machine, and gates defer ONLY on explicit measurement holds. A turnover that waits on any live scope of a given name can be blocked indefinitely by a leak or by ordinary work.

The quiet gate exists for a real reason: every unit-file refresh runs a user-manager daemon-reload, and a reload during a metered run once made systemd mark live scopes dead, blinding a neighbouring team's stop-by-name meters (2026-11-23). Any fix must keep that protection for runs that are really being measured.

# Design

- Defer the turnover only on explicit holds: the gate admission hold and the neighbouring team's declared measurement holds. Live scopes that carry no hold are REPORTED in the turnover log and report, never waited on.
- Keep the daemon-reload safe for measured runs: either a declared measurement hold covers every run that must not see a reload, or the turnover avoids the reload when no unit file changed.
- When the turnover gives up or fails, alert the team (the coordinator's inbox) with the reason, the same day, instead of only failing the unit.

# Acceptance Criteria

- A test (fake scopes, fake hold files, no wall-clock waits) shows: a live scope without a hold does not delay the turnover and is listed in the report; a declared hold defers it; the hold's removal lets it proceed.
- A test shows a give-up or failure sends one alert to the coordinator with the reason.
- The neighbouring team's lead agrees to the change before it lands (the 2026-11-24 agreement it replaces).

# Notes

Filed 2026-12-04 by cl-flaketriage at coordb's request (the liaison, 2026-12-04). The leaked scopes and the tests that leaked them are tracked under #2759 (MUST before #2759 lands). Related: #1179 services-turnover (the command) and #1220 services-turnover-timer-gaps (the 05:30 ET timer).
