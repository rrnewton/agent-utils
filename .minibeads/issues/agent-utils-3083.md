---
title: 'turnover-source-staleness: a frozen daily-turnover feed leaves the candidate unmoved and unreported'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-15T10:24:36+00:00
updated_at: 2026-12-15T10:24:36+00:00
closed_at: 2026-12-15T10:24:36+00:00
---

# Description

[spacecraft-preview] The named residual of #3072
daily-turnover-enablement. That work guards the timer pair report-only
and says plainly what it does not judge: whether the source a timer
builds from is itself current, because a feed that froze and a quiet
repository look alike from the watch, and a stale candidate already
refuses to refresh a unit backwards. So a mirror feed can stop while
every guarded fact stays healthy. The timer is loaded, enabled and
active, it fires each day, the run succeeds or names units behind a
candidate that does not move, and the services stand further behind the
repository each day with nothing saying so. The feed, its timer and any
alert on its age were left the host's, which is the same hand-built
shape #3072 daily-turnover-enablement removed for the timer itself.

The number was verified free in this tree and its history before the
lane started: #3082 abort-empty-mount stands, and no 3083 file, commit
or reference did.

One part is a decision and one is not. A default age would decide every
repository's cadence for its operator: a day alerts all weekend on a
weekday repository, a month hides a frozen feed for a month, and any
number between is a guess a reusable tool has no standing to make. A
bound the operator names is decision-free, because the siblings already
decide that shape. A watch timer's `max_age_seconds` is required per
timer and has no default, and #3075 turnover-exclusion-window defaults
to none for the same reason. This issue is therefore the opt-in bound
only, and invents no cadence.

# Design

`daily_turnover_source_max_age_seconds`, a watch setting whose home is
`REGISTRY/watch.json`, positive seconds or absent. Absent is the
default and is exactly the old behaviour: no source row and no Git
probe. It lives with the other watch settings rather than in the
scheduled entry, which is a generic command a reinstall replaces whole
and whose renderer would ignore the key, and rather than on
`install-units --daily-turnover`, which would make one command write a
second configuration file for a setting the watch owns. `restore.json`
still works as the fallback, a key in both files refuses, and
`restore --migrate-watch-settings` moves it, because it is a watch key
and not a second mechanism beside them. The bound is startup
configuration, as every other watch setting is, so changing it takes a
watch restart; the `restore.json` entry it judges stays fresh on every
pass, as #3072 daily-turnover-enablement made it. The places
that called watch settings read on every pass now say loaded when the
watch starts, which is what the loop does.

An entry gets a `daily-turnover-source` row beside the pair's, not a
problem folded into it. The remedies differ (check a feed, against
reinstall a pair), the coordinator alert keys on check and subject, so
one row would let an alerted drift swallow a frozen feed for an hour,
and a pair systemd cannot answer for must mask nothing about a local
mirror. So the source is judged from the same fresh entry whatever
systemd answered, and no entry gets no row, bound or not, because this
registry schedules no candidate and one registry per host owns the
timer.

The candidate is the one the entry names, and no other reading is
guessed: one `services turnover` in its command, at most one absolute
`--from` and one `--revision` after it, either spelling. That is the
shape the install writes, whose `--notify` value is one argument, so a
command inside it names no second source. No revision is turnover's own
`HEAD`, never an assumed `main`, because the installed entry names
`main` itself and a hand entry at another branch must be judged there.
A wrapper, a turnover left to its default checkout, services options
ordered before the subcommand, a relative or repeated source and a
revision that is an option name no candidate. A relative source cannot
be repaired by guessing, since systemd and the watch need not share a
working directory.

One read-only `git log -1` in that source at that revision, bounded at
30 seconds through the watch's own host seam, naming the commit and its
committer time. Committer time, the snapshot's own `committed_at`, so a
rebased old change counts from when it landed; not a mirror's fetch
time or a file's mtime, whose shape varies with a feed, a pull and a
bare mirror, and which can move while the candidate does not. Strictly
over the bound fails, as a timer's `max_age_seconds` does, and the
finding names the source, revision, commit, committer time, age and
bound, then both remedies: check the host feed or pull, or raise or
remove the bound if that cadence is expected. It never claims the feed
froze, because a quiet repository looks the same. Exactly at the bound
passes, and a future committer time passes with a negative age, since
no clock-skew bound is invented here.

Report-only whole. Nothing is fetched, pulled, started, enabled or
repaired, a turnover pin holds no reported fact, and the `unit_repair`
duty off probes nothing. A command naming no candidate and a Git probe
that cannot answer, a malformed answer and a timeout included, are
could-not-check: the age was not judged, the row is never alerted, and
a source turnover itself cannot read still fails its own run that
night. Watch is Rust-only, so the Python edition refuses it whole as
before; its configuration reading knows the key in either file and
rejects a bound that is not positive, so a duty reading does not go
unknown over a setting another edition wrote. Watch, restore and
migration help, the services guide with a two-day example, the user
guide and the changelog move with it. Agentctl 0.17.0, the minor a
user-visible feature earns below 1.0, in every copy; no harness cell
moves.

# Acceptance Criteria

- On a scripted clock, exactly at the bound passes and one second older
  fails by source, revision, commit, committer time, age, bound and
  both remedies, with no repair; a future committer time passes. The
  one command run is the read-only `git log`, the notify argument names
  no second source, either option spelling works, and no revision is
  `HEAD`.
- A Git failure, a timeout and a malformed answer are could-not-check.
  A wrapper, services options before the subcommand, no `--from`, a
  relative or repeated source, a missing value and an option or empty
  revision are could-not-check and run no Git at all.
- Absent is no bound; `watch.json` and the `restore.json` fallback load
  one, zero refuses in either file, both files refuse, and the migration
  moves the key. The Python reading knows a valid bound and rejects
  zero and a non-number in either file.
- Through a whole watch pass, no bound is no source row and shows only;
  a named bound fails a frozen candidate beside an absent pair, with
  shows and one Git log only; the duty off has neither row and probes
  nothing.

# Notes

[spacecraft-preview] Resolution: the bound and the row above are in, and
no live unit, registry, mirror, feed or timer was read, fetched,
started, restarted or edited by this lane. The live step remains the
operator's: once every agentctl that watches or restores the registry
owning the timer knows the key, name a bound that repository's cadence
earns in that registry's `watch.json`, restart its watch in a window
where that is safe, and prove the `daily-turnover-source` row names the
mirror, revision and commit the entry builds from.

Residuals, named rather than hidden. Default absent means a host that
names no bound is exactly as unguarded as before, which is the price of
not inventing a cadence, and there is still no mirror feed here. The
time is the candidate's committer time, not the feed's last fetch: an
old commit fast-forwarded onto the candidate today reads old, a future
committer time hides a freeze until its age crosses the bound, and a
feed that fetches faithfully from a quiet upstream alerts until the
bound is raised. A wrapper, a default checkout, a relative source and
a source Git cannot read are could-not-check, which is never alerted,
so a configured check that cannot be performed speaks in `health.json`
and on standard error rather than to the coordinator. A drifted unit
may run a different source than the entry; the drift row names that and
this row judges the entry. No entry, no running watch and the duty off
are unguarded, a failing row alerts only a coordinator that can hear,
and no pin silences it. The probe is one local Git command a pass, and
a hung source can spend its 30 seconds a pass. Changing the bound
takes a watch restart, and an older build refuses a `watch.json` key it
does not know, so the key goes in only after the builds that read it.
