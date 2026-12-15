---
title: 'turnover-exclusion-window: a Persistent daily turnover caught up at boot refreshes through a protected morning window'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-15T00:52:42+00:00
updated_at: 2026-12-15T00:52:42+00:00
closed_at: 2026-12-15T00:52:42+00:00
---

# Description

[spacecraft-preview] #3072 daily-turnover-enablement installs the
daily turnover at 05:30 America/New_York with `Persistent=true`, so a
period missed while the host was off fires at the next boot. That is
right outside a protected window and wrong inside one: a host that
boots at 08:00 would discover every unit, build a snapshot and refresh
watchers and bridges through a 07:00-09:00 America/New_York window an
operator wanted left alone, and a run starting at 06:59 could do the
same for every unit behind the first. Dropping `Persistent` would be
the wrong fix, since it loses catch-ups alike inside and outside the
window and says nothing either way. A pin is wrong too: it is a file
somebody must write before the window and remove after it, per
registry or unit, where the fact is the clock. The number was verified
free in this tree before the lane started (no 3075 file, commit or
reference stood, below the 3200 block; assembly may renumber it and
the version below beside parallel lanes).

# Design

One opt-in argument in both spellings of the same run, because the
timer entry is a command and a second configuration file would be a
second place for it to drift:
`services turnover --exclude-window '07:00-09:00 America/New_York'`,
and the same flag on `install-units --daily-turnover`, which writes it
into the installed command only when named. No flag is unchanged in
both: the report names no `exclusion_window`, and the installed entry
is the one every earlier install wrote, byte for byte in its command.
Nothing about 07:00 is built in. The value is `HH:MM-HH:MM TIMEZONE`
with an IANA timezone (`chrono-tz`, already the workspace's zone
database in another crate, so no host `tzdata`, `TZ` mutation or
hand-rolled DST rule decides it), judged in that zone's wall time
year-round. The start minute is inside, the end minute outside, an end
not after the start runs through midnight, a repeated fall-back hour
is inside at both readings, and an empty window, a non-minute or an
unknown zone is a usage error at parse time in both commands.
`Host::now` is the clock, so the real run reads the system time and a
fake host is deterministic; a clock that cannot be read refuses
rather than letting a run through unjudged.

Strict is about what may start. The candidate is resolved first, so a
source naming no commit still fails by name and the report says what
was deferred; a run that then starts inside discovers, builds,
notifies and moves nothing, in apply, report, dry-run and global-only
alike, so a report carrying the timer's own configured window never
prints a plan the timer would not run. A manual read-only run that
wants the units during the window omits the flag. An applying run is
judged again before its snapshot build, after it, before each
registry (before its registry-start notify) and group (before pins
and bridge warnings, so a deferred bridge is never warned about a
restart that will not happen), per service in refresh before planning
and again immediately before the apply (a headless wait and a
preflight can each carry a run in), and before the global move,
global-only included. A build or a service already in hand finishes
or rolls back, as for an interrupt; nothing new starts inside. There
is deliberately no lead time and no waiting the window out: a
two-hour timeout cannot prove a 05:30 run done by 07:00, and holding
a service and its lock for two hours is worse than the next run.

The named report is `exclusion_window` in the existing
`agentctl-services-turnover/v1` document only when configured (window,
start, end, timezone, the reading in its zone, `deferred`, detail),
with the same line opening the text, outside as well as inside. A
deferral exits 74. That code is the one the installed entry already
names success beside 0, so no success list moves and the #3072 watch
does not alert hourly on a run that did what it was configured to do;
0 would call work left behind current, and 75 would fail and alert on
a policy working as written. Systemd counts the persistent period
run, so the retry is the next scheduled run or a run after the window,
and the detail says so. Rows already decided and units already
refreshed stay in a mid-run report, a started registry's deferred
`unit-done` verdicts name the window, no `run-failed` follows a clean
deferral, and a failure that already happened keeps 1, 4 or 75 and its
alert. The timer stays `Persistent=true`, the window sits in the
command where the watch's exact drift check guards it, its plain space
renders double-quoted as the notify value does, and adding or dropping
it is a differing entry that refuses unless `--force`.

Services and install-units are Rust-only, so the Python edition
refuses both whole as before. Help for both commands, the services
guide, the user guide and the changelog move with it. Agentctl 0.14.0,
the minor a user-visible feature earns below 1.0, in every copy;
assembly renumbers the issue and version if a parallel lane lands
either first. No harness cell moves.

# Acceptance Criteria

- Boundaries are deterministic against an injected clock: 06:59:59
  out, 07:00:00 and 08:59:59 in, 09:00:00 out, in EST and EDT; an
  overnight window, both DST turns, refusals for an empty window, an
  unknown zone and malformed values, and an unreadable clock.
- At 08:00 America/New_York an apply, report, dry run and global-only
  run each exit 74 with the candidate and `exclusion_window` named,
  no discovery call, no unit call and no notify; at 09:00 the same
  report discovers and names the window outside, and with no flag
  08:00 reports with no such field.
- A window opening on a watcher's health soak finishes that watcher,
  starts no bridge group, warning or refresh, exits 74 with no alert,
  and names the deferral in the bridge verdict; the same deferral
  beside an active unknown still exits 75 and alerts it. One refresh
  call holding both services skips the second by the per-service
  check.
- `install-units --daily-turnover` without the flag writes the exact
  earlier command; with it, the command and the rendered service hold
  the quoted window, the timer stays `Persistent=true` at 05:30,
  success is still 0 and 74, an identical rerun changes nothing, and
  dropping it refuses as a differing entry. The flag without
  `--daily-turnover` and an invalid window are usage errors.

# Notes

[spacecraft-preview] Done in this commit, closing #3075
turnover-exclusion-window, with its Cargo tests unrun in this lane
because a broad gate was already running on the host: the tests above
are committed for assembly to run, and only formatting and focused
Python and static checks ran here. No turnover was run against real
units and no timer was installed, enabled or started. The operator
steps remain: move the global binary to a build that knows the flag
first (an inactive oneshot is refreshed by nobody, and an older global
binary would refuse the new argument), rerun `install-units
--daily-turnover` with `--exclude-window '07:00-09:00
America/New_York'` and `--force` for the differing entry, reload in a
safe window, and read the first scheduled or catch-up run's report.
Residuals, named: one window per run, no weekday or date form, no lead
time, and a build or service in hand can finish inside the window;
discovery reads and pin-directory tidying that began before it are not
undone, only new builds and refreshes are stopped. A run deferred at
its start sends no notify, so its record is the service's local report
and journal until the next run; that silence is the point inside a
protected window, and a host that wants a morning notice needs a
separate one. `chrono-tz` was already in the workspace lockfile for
another crate, but a host whose cargo cache holds only agentctl's
earlier dependencies may have to fetch it once before a snapshot
build can run offline.
