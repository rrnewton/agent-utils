---
title: 'turnover-inactive-unknown: inactive legacy units are skipped with a report, not exit 75'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T00:31:47+00:00
updated_at: 2026-12-15T00:31:47+00:00
closed_at: 2026-12-15T00:31:47+00:00
---

# Description

[spacecraft-preview] `services turnover` skipped an unknown unit
untouched and refreshed the rest, then still exited 75 and alerted
(#1493 services-turnover-unexpanded-specifiers, #3010
services-turnover-blank-unit). That is right for a unit that is running. It
is wrong for legacy long-running units left on a host that systemd
calls `inactive`: nothing running depends on them, a known unit in
that state already skipped without failing the run, and yet an unknown
one made every daily turnover under #3072 daily-turnover-enablement
fail loudly for ever, until somebody pinned a unit nobody wants. The
agreed policy is skipped with a report. The number was verified free in
this tree before the lane started (#3073 bound-thread-reply-reader
stands, and no 3074 file, commit or reference did).

# Design

Only the proved state is quiet. A long-running agentctl row
(`chat run`, `watch-agents`, `watch`, `run-headless`) whose decision is
unknown -- its binary reports no commit, or a commit the checkout
cannot compare -- and whose systemd `ActiveState` at discovery is
exactly `inactive` is skipped untouched and named in the notes as a
`skipped inactive unknown unit` that does not fail the run, why and
remedy included (remove it first, then pin it or move it under
services), with `active_state` now on every JSON row (`null` for the
global binary, which is not a unit; other-daemon rows carry theirs
too). Its decision stays `unknown`. It changes no exit code in a
report, a dry run or an apply run -- 75, and also not 74, since nothing
proved it behind -- and it joins no `run-failed` alert, even beside a
failure of another kind, because it is not a cause. Every other unit
proceeds as before, so a run whose only unknowns are these succeeds.

Everything else still exits 75 and alerts by name: an active,
reloading, activating, deactivating, failed or unread unknown; a
restore oneshot in any state, because inactive is its normal state
between boots and a known one would be updated for the next, so
quietening it would lose the only signal that boot restore runs an
unknown binary (its note says so); a unit that cannot be read at all,
whose kind is unproved and which could be that oneshot; and the global
binary, which has no unit state, host-wide and `--global-only` alike.
A pinned unknown was already pinned, an ahead unit still refuses the
downgrade whatever its state, and tab-gardening unknowns are unchanged:
none of those is this bug. The state is discovery's, as every turnover
decision is, and inactive is not disabled, so a unit that starts
afterwards, at boot included, is judged by the next run rather than
re-proved before a run that never touches it.

Services are Rust-only, so the Python edition refuses `services` whole
as before and gets no stub wording change; its user guide states no
turnover exit rule. Help, the services guide and the changelog move
with it. Agentctl 0.13.1, the patch a fix earns, in every copy. No
harness cell moves.

# Acceptance Criteria

- An apply run beside inactive unknowns of both kinds (no commit and
  an incomparable commit) refreshes the live unit, touches neither
  unknown, names each in the text and JSON notes with `decision`
  `unknown` and `active_state` `inactive`, sends no `run-failed`, and
  exits 0; a report and a dry run over the same host name them and
  exit 0.
- Active, activating and failed unknowns, an inactive restore oneshot,
  an inactive unreadable unit and an unknown global binary each still
  exit 75 and are named in the one alert, and an inactive legacy unit
  beside them is in the local report and in neither alert field.
- The existing active-unknown, unreadable, inactive-refresh-skip and
  global tests keep their answers.

# Notes

[spacecraft-preview] Done in this commit, closing #3074
turnover-inactive-unknown. Both new tests were run first and failed as
reported (the apply run exited 75 with the live unit refreshed), then
pass: `turnover_inactive_unknown_units_are_skipped_and_named_without_failing`
and `turnover_unknown_units_that_are_not_proved_inactive_still_fail_and_alert`.
No turnover was run against real units, so no live host's daily run is
verified here; the first scheduled run on a host carrying such units is
that check, and its local report names them for removal.
