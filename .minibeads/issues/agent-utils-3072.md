---
title: 'daily-turnover-enablement: no command installs the daily turnover and an inert pair is silent'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-14T22:51:52+00:00
updated_at: 2026-12-14T22:51:52+00:00
closed_at: 2026-12-14T22:51:52+00:00
---

# Description

[spacecraft-preview] A successor host inherited the old host's
`agentctl-scheduled-turnover` timer and service. Both carried the old
host in `ConditionHost`, so they stood disabled and inert exactly as
designed; the current registry's `restore.json` named no `scheduled`
entry, no mirror of this host's own was feeding a source, and the timer
had never run there. Manual refreshes masked it until the services
stood well over a hundred commits behind. Nothing was broken in the
units and nothing said so: inert units do not alert, and #1220's daily
entry was a shape in the tests and the guide that no command wrote. An
operator who noticed had to hand-edit `restore.json` with the timeout,
the environment, the success codes and the notify command all recalled
correctly, then render and enable the pair. The number was verified
free in this tree before the lane started (#3071
watch-settings-migration stands, and no 3072 file, commit or reference
did).

Reading the renderer found why the designed entry could not be written
even by hand in full. Turnover's `--notify` value is one argument
holding a command, and `install-units --scheduled` refused a scheduled
argument holding white space, so `services turnover-notify` was
unrenderable as that value and a host wrapper script was the only way
to name it. That script was absent on the successor host too.

# Design

`agentctl install-units --daily-turnover --from CHECKOUT`, because the
siblings decide the shape: `install-units` already owns `--dest`, the
agentctl binary, `--dry-run`, `--force`, the other-registry refusal and
the rule that installing enables, starts and reloads nothing, and its
modes already write one named thing (`--scheduled`, `--tab-hygiene`,
`--shepherd`). Not a mode of `services turnover`, whose arguments are a
host-wide run's and whose `--revision` defaults to a checkout's `HEAD`,
and not a general `scheduled add`, which would be a JSON editor with
the turnover shape still to recall.

`--from` is required and no source is guessed. It names the checkout or
bare mirror turnover resolves and builds from, proved to hold
`--revision` (default `main`) before anything is written, and the
report names the commit it held. Keeping it current is not this
command's work: a mirror feed is a host's own script and timer, ordered
with `--after UNIT`, or a checkout is pulled by something else. The
entry is `*-*-* 05:30:00 America/New_York` unless `--on-calendar`, a
two-hour timeout, `HOME`, a `PATH` built rather than copied from the
installing shell (the user's bin and cargo, the agentctl and Herdr
directories, the system directories), the XDG roots that shell sets,
`AGENTCTL_AGENT=turnover-timer`, exits 0 and 74 as success, and
`services turnover-notify` as the notify command. It runs
`~/.local/bin/agentctl` unless `--agentctl`, never the executable
running the install: an inactive oneshot is a unit no turnover
refreshes, so a snapshot binary there would be left behind by the
first run it made, where the global binary is the one a turnover moves
last.

The source is proved first, the file standing there and the file this
would leave are judged as a load judges them, and the pair is classified
before either write, so a refusal writes neither. Every other key and
entry keeps its value, unknown keys included; a differing `turnover`
entry or pair refuses unless `--force`, which replaces that entry whole
and is how the copied pair is replaced; an identical rerun changes no
configuration; a dry run writes neither. An apply proves
`restore.json` unchanged since it was judged, writes it atomically,
reloads it, then writes only this pair, so a crash between them leaves
an entry whose units the watch names rather than units no entry
explains. `--force` still never overrides a unit whose one direct
`ExecStart` names another registry. A scheduled argument holding plain
spaces now renders double-quoted; quotes, a backslash, a control
character, `$`, `;` and a backtick still refuse, and the unit parser
reads the quoted argument back as one.

The guard is the watch, report-only under `unit_repair`, because the
watch is what alerts a coordinator and `doctor` is a manual comparison
in both editions. An entry whose pair is absent or not loaded, bound by
`ConditionHost` to another host (named from the fragment, since
`ConditionResult` is the last start attempt's answer and `no` for a
oneshot this manager has not run yet), disabled, inactive, without a
next elapse, failed on its last run, or different on disk from the entry
rendered for this host is a failing `daily-turnover` finding naming the
remedy, carried by the ordinary hourly coordinator alert. So is a
loaded pair whose one direct `ExecStart` names this registry with no
entry behind it, which is the incident itself. Turnover is host-wide and
one registry schedules it, so no entry and no pair of this registry's is
silence, and another registry's pair is that registry's to guard; with
no entry the probe is unretried, so a host without systemd pays no retry
sleep a pass. A pair systemctl cannot answer for is could-not-check only
when an entry names it. Nothing is repaired: enabling needs a source
only the operator can name, starting a turnover from a pass would
refresh bridges at that hour, and a daemon-reload belongs in a window.
A turnover pin holds no reported fact, as it holds no other. The
existing `timers` list was not reused for this, because its repair
starts a stale timer's service.

Install-units and watch are Rust-only, so the Python edition gets the
stub wording; its configuration validation already accepted a scheduled
argument holding spaces. Help for both commands, the services guide
(whose daily-timer section stood duplicated whole and now stands once),
the user guide and the changelog move with it. Agentctl 0.9.0, the minor
a user-visible feature earns below 1.0, in every copy.

# Acceptance Criteria

- A dry run names the entry and the source commit and writes no
  configuration or unit; an apply writes the designed entry beside every
  other key and entry, unknown keys included, and only its pair for this
  host, with the notify command quoted as one argument; an identical
  rerun leaves `restore.json` byte-identical.
- A source naming no commit, a revision that is an option, a corrupt
  registry, a missing global binary, a differing entry and the old
  host's pair standing in the way each refuse with the registry
  untouched; `--force` replaces the entry and renders this host's pair.
- `--daily-turnover` without `--from`, its arguments without it, and it
  beside another install mode are usage errors.
- The guard names an absent, other-host, disabled, inactive,
  never-firing, failed and drifted pair, and the inert pair with no
  entry, each with its remedy; a healthy pair passes, no answer is
  could-not-check, another registry's pair and no pair are silence, and
  every command it runs is a `show`. Through a whole watch pass the
  finding stands under `unit_repair` and the duty off probes nothing.

# Notes

[spacecraft-preview] Resolution: the command and the guard above are in,
and no live unit, registry or timer was enabled, started, reloaded or
edited by this lane. The live steps remain the operator's, in order:
give the host a source kept current (its own mirror and feed timer, or
a checkout something pulls) and prove the feed fired; run
`install-units --daily-turnover --from THAT-SOURCE --after THE-FEED
--force` in the registry that owns the timer; daemon-reload in a window
where that is safe; `enable --now` the timer; prove `list-timers` names
the next 05:30 America/New_York and the watch row is ok; then one manual
service start, or the first scheduled run, with its notify and exit
read. Until the entry stands, a watch at this release reports the inert
pair instead of leaving it silent.

Residuals, named rather than hidden. There is no mirror feed here: the
mirror, its fetch, its timer and any alert on its age are a host's, and
whether the source a timer builds from is itself current is not judged,
because a feed that froze and a quiet repository look alike from the
watch, and a stale candidate already refuses to refresh a unit
backwards. That leaves services behind a frozen source unreported by
this check. A pair proving no registry, a timer standing without its
service, and a registry whose watch does not run are likewise
unguarded, as is a host where no registry ever scheduled a turnover and
no pair stands: that is a choice this check cannot tell from an
oversight. Drift is exact, so a template change in a newer agentctl
makes the row failing until the pair is reinstalled, which is the point
and still a notice an operator must act on. A disabled timer alerts
hourly until it is enabled or its entry is removed; no pin silences it.
There is no configuration lock in this codebase, so the byte recheck
bounds a concurrent hand edit to the window before the rename. An
`--after` unit is ordering only, so a feed no timer starts is never
started by this one. The two-hour timeout and 05:30 America/New_York are
defaults of this command, not discoveries about a host.
