---
title: 'failed-wrapper-old-snapshot: a headless wrapper that died 203/EXEC misses turnover, so its revive comes back a snapshot behind'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- services
- headless
- restore
created_at: 2026-12-24T08:51:50+00:00
updated_at: 2026-12-24T08:51:50+00:00
---

# Description

[galaxy-preview] A headless wrapper whose unit has failed stays on
whatever services snapshot it died on, because refresh skips units that
aren't active. When somebody finally revives the lane, it comes back on
that older snapshot while its neighbours run the current one, and nothing
in the revive says so. The diagnosis ran read-only on 2026-12-24, from
`restore --dry-run` on the exact binary the restore unit would run (main
`e9a404769a7c`, agentctl 0.50.0), supported status and doctor reads, and
`systemctl --user show`/`cat` for the exact units. The lane's queue wasn't
touched, and nothing was drained, restarted or revived.

Restore hadn't lost this lane. It sat in the registry-derived desired set
in both dry-runs, planned as `revive` with `headless: true`, and its
viewer tab read live. A standalone `revive --dry-run` said "the headless
wrapper is not running and its recorded launch is verified", which is
exactly the state restore is built to fix. What's missing is only the
wrapper process. Three things look missing at a glance, and they're worth
keeping apart, because two of them aren't defects:

- The wrapper unit was failed with `start-limit-hit` since 2026-12-23
  14:02 ET. Its last start and exit share the same second, the exit status
  is 203/EXEC, and systemd recorded eight restarts. Doctor's only finding
  for the lane was `wrapper-not-running`, and the control socket refused
  connections. The lane's last event was 2026-12-23 12:13 ET, so the
  wrapper was alive for part of that day and the failure came later.
- The record carries no launch profile, which the manifest reports as a
  record gap. It doesn't block revive, because the headless path re-renders
  the recorded model and effort rather than a profile.
- Status shows `native_session: null` and `native_session_missing: true`,
  which looks alarming and isn't. `headless.session` holds the session,
  the manifest counts it present, and the revive plan carries it
  explicitly. Nothing is actually unrecorded here.

The 203/EXEC cause itself couldn't be pinned down from supported surfaces,
and this issue shouldn't pretend otherwise. The user journal wasn't
readable from the diagnosing session — "No journal files were opened due
to insufficient permissions" — and that's where systemd would have printed
the exec error. What can be ruled out is a link swapped under the unit:
services refreshes exist for 2026-12-22 and 2026-12-24 but none for
2026-12-23, and the `6e8c7e86` binary the drop-in names is present,
executable, and answers `--version` today. A transient exec refusal that
day, a filesystem hiccup being the obvious candidate, fits better than a
missing binary. It stays unproven without the journal, and the fix below
doesn't depend on which it was.

The part that's ours is what happened next. The 2026-12-24 turnover moved
the running services to `e9a40476`, but it didn't move this wrapper, and
the code says why: refresh in `rs/agentctl/src/services/refresh.rs` skips
any unit whose state isn't active or reloading, with one exception — an
inactive restore oneshot still moves, because its binary is updated for
the next boot without starting it. A failed headless wrapper gets no such
treatment, so its services link stayed on `6e8c7e86`. A revive doesn't heal
it either. Revive rewrites the base unit with the reviving binary, but the
`zz-agentctl-services.conf` drop-in still resets `ExecStart=` to the
services link, and the drop-in is what's effective. So the revived wrapper
would run the older snapshot until a later refresh happened to move it,
with the operator given no sign that the lane they just brought back is a
snapshot behind. The queue makes that more than cosmetic: two items were
pending at 03:41 ET on 2026-12-24, none inflight and none failed, the
oldest from about 2026-12-23 05:11 ET. Reviving the wrapper makes it the
drainer again, so an old snapshot would be the thing draining real work.

One boot-time overlap does look handled, and it shouldn't be re-litigated
here. The headless unit is enabled and wanted by `default.target`, so after
a real reboot systemd tries to start the wrapper itself. Restore's revive
then judges the wrapper under the lifecycle lock and skips it if it answers.

The number comes from the same survey as #3439 cloud-revive-liveness,
rather than from a guess. After a fetch, issue and comment files across
2,244 refs (1,760 distinct tips, 934 distinct tracker trees) and 693
registered worktrees run through 3438 apart from a fixture at 9999; no
refname carries 3439 or 3440, 17,436 commit bodies cite nothing past 3438,
6,421 unique issue blobs from reachable history mention neither number,
neither path appears in history, the reflog or the stash, and the
top-level coordinator and lane scratch prose holds no claim on either.
Searches of the tracker for 203/EXEC, start-limit failures and turnover
skipping failed units found neighbours rather than an owner — #3094
bridge-herdr-path notes in passing that refresh skips a unit that isn't
active, and #3074 turnover-inactive-unknown covers inactive legacy units
rather than failed wrappers. This record names no host, lane, session, pane
or local path.

# Design

- Treat a failed headless wrapper the way the inactive restore oneshot is
  already treated, or say plainly why not. Moving its services link to the
  current snapshot without starting it means the next revive, restart or
  boot runs current code, which is the whole point of the oneshot
  exception. If a failed unit can't move safely in some state — a pin, a
  drop-in that can't be read, a command refresh can't prove — the turnover
  report should name it as behind with the reason, rather than folding it
  into an ordinary not-active skip nobody reads as debt.
- Make revive honest about what it's starting. When the effective command
  comes from a services drop-in whose snapshot is behind the reviving
  binary, the plan and the result should say so, naming both commits, so an
  operator can refresh first instead of finding out from a later services
  listing. A dry-run is where this matters most, since that's where the
  decision gets made.
- Keep the exec failure itself diagnosable where agentctl can. Agentctl
  can't read a journal the session has no permission for, and this issue
  doesn't ask it to. It can report what systemd recorded — the failed state,
  `start-limit-hit`, 203/EXEC, the restart count and whether the named
  binary is present and executable now — so doctor or services listing
  gives the next reader the ruling-out this diagnosis had to assemble by
  hand. Nothing here starts, restarts or resets a failed unit on its own.

# Acceptance Criteria

- A fixture failed headless wrapper on an older snapshot either moves to
  the current snapshot during refresh without being started, or appears in
  the turnover report as behind, by name, with the reason it couldn't move.
  An ordinary inactive unit keeps its current skip, and the restore oneshot
  exception doesn't change.
- A revive dry-run for a wrapper whose services link is behind the reviving
  binary names both snapshots, and the applied revive says the same. A
  wrapper already current gains no warning, and a unit with no services
  drop-in isn't described as though it had one.
- Doctor or the services listing reports a 203/EXEC, start-limit wrapper
  with its restart count and whether the named binary is present and
  executable, without claiming a cause it can't read. An unreadable journal
  stays unclaimed rather than becoming a guessed filesystem error.
- No test starts a real unit, drains a real queue or runs restore against a
  live registry. The unit states and snapshots are fixtures of the kind the
  existing services tests already build.

# Notes

[galaxy-preview] Filed from the same read-only boot-restore diagnosis as
#3439 cloud-revive-liveness, on 2026-12-24. Restore wasn't run for that
boot, deliberately: a completing run would have revived this lane and made
it the drainer of a standing queue, which wasn't worth a green report, so
the revive belongs to whoever wants that queue drained and ideally follows
a services refresh. The boot restore unit itself had never run, which is
why the evidence is dry-runs rather than a restore report. Related: #3094
bridge-herdr-path (refresh preserves the effective command and skips a unit
that isn't active), #3074 turnover-inactive-unknown (inactive legacy units
skipped with a report), and #2214 agentctl-restore-headless-viewer-tab, whose wrapper
also ran a snapshot older than the fix it needed.
