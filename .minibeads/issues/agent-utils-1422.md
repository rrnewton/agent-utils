---
title: 'watch-unit-repair-honours-pins: watch unit repair restarts units that a turnover pin deliberately holds'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-11-12T15:53:57+00:00
updated_at: 2026-12-13T05:30:43+00:00
closed_at: 2026-12-13T05:30:43+00:00
---

# Description

[opus 5.5] Turnover pins (`REGISTRY/turnover.pin`, `REGISTRY/turnover-pins/<unit>.pin`, the services-root `global.pin`) mark a unit as deliberately held: it must not restart in a pinned window. The turnover reads them (services/turnover.rs read_pins/pin_reason), and #1416 team-restore-verify will report a pinned unit as "held (pin: <reason>)". But the watcher's `unit_repair` (restore.rs config, on by default) doesn't read pins, so it may restart a unit an operator deliberately stopped and pinned. Found while designing #1416 (mu-restdrv, 2026-11-12).

# Design

- `unit_repair` reads the same pins through the turnover's pin reader, and skips a pinned unit with a notice naming the pin and its reason (once per pin, not every pass).
- An empty pin file is invalid, as in turnover: report it, and don't treat it as a pin.

# Acceptance Criteria

- A fixture test: a pinned, inactive unit is not restarted and a notice is recorded; the same unit without its pin is restarted.

# Notes

Numbered from devbig030's interim block (1400-1469). Related: #1416 team-restore-verify.

## Resolution

[spacecraft-preview] Delivered on current origin/main `75532e414`. The
title is corrected above: `unit_repair` is `agentctl watch`, not
`watch-agents`, and Python refuses watch as Rust-only, so there is no
edition mirror and no harness-matrix cell.

This is not literally turnover's private reader. That reader takes the
services Host, whose `read_file` turns unreadable into absent, so it
fails open; `team_verify::pin_for` reuses the verify/driver reader and
fails closed. It reads one subject fresh — `REGISTRY/turnover.pin` and
`REGISTRY/turnover-pins/<unit>.pin`, per-unit winning, either file empty
or unreadable an error — with no global pin (that pins only the global
binary), no host state, and no other unit's pin. Turnover and prune
readers were not unified here. The read is after probing, with no sleep
or systemctl query before the first mutation it gates, so a pin written
during the confirmation pause is caught; one after the read is
turnover's same lock-free race. Reasons render on one 300-character
line, controls shown.

Facts stay. Could-not-check stays null and keeps pin state; active or
healthy names the pin and consumes no notice; a timer's failed service
stays failing beside its pin. A confirmed problem whose only repair is
pinned is ok held (`pinned`, `pin_path`, repair null), so health and
team verify do not fail a deliberate hold and no coordinator alert
follows. `pin_notice` marks the first held row of a pin and goes to
stderr once; `pin_noted` in health.json, keyed
`<check>:<subject>` to pin path plus a SHA-256 of the reason, keeps
later passes and restarts from repeating it. Seen unpinned or invalid
forgets it, a reason or path change notices again, check-only mutates
no pin state, and the duty off reads nothing.

The design's "don't treat it as a pin" does not become repair-anyway.
An empty or unreadable pin is not held: one failing row with the known
fact and reader error, healthy subjects included, and nothing it gates
started, as turnover refuses a malformed pin untouched and the driver
refuses an unreadable one.

Timers are in the same duty, so every mutation is gated. Pins come
before operator-stop noting and the cooldown, so a pinned stopped timer
keeps its #1277 watch-honour-stopped-timer report and no pin spends
`timer_repaired_at`. A stale problem carries the service
`timer_problem` resolved, never a second `Triggers` query; its pinned
service is held under the timer without a start or a timer restart
around it, and stale with no resolved service keeps the restart.
Schedule-broken is the one partial case: an unpinned timer may restart,
then a still-broken timer's service pin is read right before starting
it; pinned or invalid starts no service, but the row stays failing with
the remaining problem and only the restart, under the existing cooldown.

Scope is `unit_repair` only. The herdr duty's `herdr_unit` start and
restore's boot unit starts are unchanged and do not read these pins;
help and guide say so. The embedded guide is a symlink to the guide, and
the embed check is current.

Evidence, wrappers unset and one focused target: the acceptance test was
red first (the pinned unit was reset-failed and started), then 31
focused Rust tests passed — the reader, unit, timer, cooldown, partial
and full-watch persistence cases plus the existing #961
agentctl-watch-timer-repair-loop, #1277 watch-honour-stopped-timer,
unchecked and duty tests, with Triggers counts. Clippy
`agentctl --all-targets -D warnings`, `cargo fmt --check`, embed and
issue-parse checks clean. Broad validation was not run, so the landing
gate remains unverified.
