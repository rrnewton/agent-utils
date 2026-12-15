# Long-running agentctl services: snapshots and refresh

`agentctl services` keeps a team's long-running agentctl processes on a known,
compiled build, and moves them to a newer one safely.

## The problem

Short agentctl commands can run from a source checkout through any launcher:
each call starts, does its work, and exits. Three kinds of agentctl process
instead run for days as systemd user units:

- a **chat bridge**: `agentctl chat run --bridge-state DIR`;
- the **agent watcher**: `agentctl watch-agents`;
- a **headless agent's wrapper**: `agentctl run-headless NAME`.

Each loads its binary once and is restarted by systemd after a crash, so the
file it was started from must not change underneath it. A bridge also starts
helpers, the Slack plugin (found through `AGENTCTL_HOME`) and the outbound
helper (named in its `bridge.json`), which must come from the same build.

Moving such a service to a new build by hand takes a clean build from a
commit, a versioned copy of the binaries, a plugin home with its manifest, a
backup of the unit, a `systemd-run` that repeats every argument and environment
variable, a health check, and rollback notes. `agentctl services` does those
steps, and nothing else:

- no launcher and no rebuild on call: services run an ordinary release binary;
- no cache: every snapshot is a fresh `cargo build --release --locked` of a
  clean `git archive`;
- one service at a time, each checked before the next is touched.

## Dependencies

A systemd user manager (`systemctl --user`, `systemd-run --user`), Git, `tar`,
and a Rust toolchain with the build's dependencies already fetched (`cargo
build --locked` runs offline when the registry cache holds them). The services
must be systemd user units of the user running the command.

## The flow

```sh
agentctl --registry ~/team/.agentctl services list
agentctl services build --from ~/team/agent-utils
agentctl --registry ~/team/.agentctl services refresh --dry-run
agentctl --registry ~/team/.agentctl services refresh
agentctl --registry ~/team/.agentctl services list
```

Every command takes `--root DIR` (default `$XDG_STATE_HOME/agentctl/services`,
else `~/.local/state/agentctl/services`), which holds two collections, each in
its own directory:

```text
ROOT/snapshots/COMMIT12/          one compiled snapshot per commit
ROOT/refreshes/STAMP-COMMIT12/    one directory per refresh run
ROOT/refresh.lock                 held while a refresh runs
```

`--systemctl` and `--systemd-run` name other executables for those two
programs; they are always run with `--user`.

## Which units are services

A unit is a service of the registry when its single `ExecStart=` command runs
an agentctl binary, either as the program or as the command of a `sh -c`
script (after an optional `exec` and variable assignments), and:

- its `--registry` (default `.agentctl`, relative to the unit's
  `WorkingDirectory=`, which defaults to the user's home) is the same directory
  as this command's `--registry`;
- its subcommand is `chat run` with `--bridge-state`, `watch-agents`, or
  `run-headless NAME`.

An agentctl binary is a file named `agentctl` or `agentctl-SUFFIX` (a pinned
copy such as `agentctl-92f81d81`); the Slack helpers, which share the prefix,
are not. Arguments are read with agentctl's own option tables, so an option's
value is never mistaken for the subcommand. A `sh -c` script that expands
variables or commands, or that runs something after agentctl, cannot be
rewritten safely; `list` names such units as unreadable and `refresh` leaves
them alone.

## services list

For each service: the unit, its kind, whether it is active and its main
process, whether it is transient (made with `systemd-run`) or a unit file, the
binary and the commit it prints on `--version`, the process running now (called
out when it is not the unit's binary: replaced on disk, or the unit changed
without a restart), the agent of a headless wrapper, the plugin home
(`AGENTCTL_HOME`, else `~/.agentctl`), the outbound helper from `bridge.json`,
the state directories (the bridge state, the watcher's `--state-dir` or its
default, the headless agent's registry directory), the log redirection of a
`sh -c` script, and how it compares with the newest snapshot:

- **on the newest snapshot**: it runs the snapshot's `bin/agentctl` and, for a
  bridge, `AGENTCTL_HOME` is the snapshot's plugin home;
- **same commit, not run from it**: a hand-built copy of the same commit;
- **not on the newest snapshot**: `refresh` would move it.

It also says when a bridge's Slack plugin or outbound helper differs from the
snapshot's (by SHA-256). `--json` prints the whole report (schema
`agentctl-services-list/v1`). `list` reads systemd, `/proc`, and files, and
runs each service binary's `--version`; it changes nothing.

## services build

```sh
agentctl services build --from ~/team/agent-utils
agentctl services build --from ~/team/agent-utils --revision origin/main
```

1. Resolves `--revision` (default `HEAD`) in the checkout given by `--from`
   (default `$AGENT_UTILS_CHECKOUT`, else the checkout containing the current
   directory) to a full commit. A complete snapshot of that commit is reused
   (`"built": false`).
2. Extracts that commit with `git archive | tar -x` into a fresh directory
   under `--work-dir` (default: the system temporary directory). Uncommitted
   edits and untracked files never reach a snapshot.
3. Runs `cargo build --release --locked -p agentctl -p chat-subscription-slack
   --bins` there, with a fresh target directory, `CARGO_INCREMENTAL=0`, and
   `AGENTCTL_SOURCE_COMMIT` set, so the binary prints its commit on
   `--version`. Cargo's progress goes to standard error.
4. Stages the snapshot under a dot name: `bin/agentctl` and
   `bin/agentctl-slack-outbound` (mode 0500), and a plugin home
   `home/plugins/slack/` with `agentctl-slack-plugin` (0500) and the package's
   `manifest.json` (0400), in private directories.
5. Checks it: the staged agentctl must print the commit, and plugin discovery
   must accept the plugin home.
6. Writes `snapshot.json` (schema `agentctl-services-snapshot/v1`: commit,
   build time, source checkout and revision, cargo version, and each file's
   SHA-256 and size), then renames the directory into place.

A failure removes the staged directory and exits 75; the temporary directory
is removed unless `--keep-work`. A snapshot is never changed after it is
written, so a running service's binary is never replaced under it. Remove old
snapshots by hand once no service runs them (`services list` shows which do).

## services refresh

```sh
agentctl --registry ~/team/.agentctl services refresh --dry-run
agentctl --registry ~/team/.agentctl services refresh
agentctl --registry ~/team/.agentctl services refresh --only chat-bridge --snapshot 1a2b3c4d
```

It moves each selected service (`--only UNIT`, repeatable; default all) onto
the snapshot (`--snapshot COMMIT`, at least 7 characters; default the snapshot of the
newest commit, by commit time). A service already on it is left alone unless `--force`; one that is not
active is skipped. Watchers go first, then bridges, then headless wrappers, and
the first failure stops the run: later services are reported as not attempted.

**What changes.** Only the agentctl binary, and for a bridge `AGENTCTL_HOME`,
which points at the snapshot's plugin home so the bridge starts the matching
Slack plugin. Every other argument, environment variable, working directory,
restart policy, and log redirection stays as it was. The outbound helper is
part of the bridge's own configuration (`bridge.json`, with checksums of its
own), so refresh leaves it; `list` reports when it differs from the snapshot's.

That contract cuts both ways for `--herdr-bin` (#3094 bridge-herdr-path). A
bridge installed with the absolute flag keeps it through a unit-file refresh,
a transient replay and the health check, which receives the same binary. A
bridge without it keeps lacking it, because refresh has no Herdr input and a
host-wide turnover may meet registries that legitimately use different
binaries. Neither refresh nor a plain reinstall therefore heals a deployed
bridge, and an inactive one is skipped before planning anyway.
`install-units --bridge` warns when its destination holds a services drop-in
that shadows the base command; insert `--herdr-bin /absolute/path` after the
registry in that drop-in, reload and restart, rather than removing the
drop-in and its services link and plugin home.

**Before a unit changes**, the run directory `ROOT/refreshes/STAMP-COMMIT12/`
gets `UNIT.before` (its `systemctl cat`) and the unit's rollback commands,
appended to `ROLLBACK.sh`. `report.json` is written at the end.

**A transient unit** is made again by `systemd-run` from its own definition:
each `[Unit]` and `[Service]` line becomes a `-p` property (the description
`--description`), with the new command after `--`. Before the real unit is
touched, the same properties start a check unit
(`agentctl-services-check-PID-UNIT`) whose command is a shell that only
sleeps, given the planned command line as its arguments, and which leaves out
dependency keys such as `After=` and `Wants=`. It must read back as planned
and is stopped at once. That proves systemd-run accepts every property and
quotes every word of the command as planned, so neither the change nor the
rollback can fail on one; a check unit left behind by a killed refresh is
stopped by the next. Then the unit is stopped and `reset-failed`; once systemd
has unloaded it, it is made again, and its definition must read back as
planned. A unit that stays loaded after it stops (another unit or a client
still refers to it) is not replayed: it is started again from its own
definition, which is the rollback.

Refused, to be refreshed by hand: a transient unit with drop-ins (`systemctl
cat` would merge them into the replay, and the new unit would load them again),
a unit with `ExecStartPre=` or other extra commands, an `ExecStart=` prefix, a
program named without a path, and a bridge whose `AGENTCTL_HOME` could come
from elsewhere (`EnvironmentFile=`, `UnsetEnvironment=`, `PassEnvironment=`, or
an assignment in its script).

**A unit file** runs through its services link: `ROOT/links/UNIT` is a
symbolic link to the snapshot directory, and the drop-in
`DROP_IN_DIR/UNIT.d/zz-agentctl-services.conf` (`--drop-in-dir`, default
`$XDG_CONFIG_HOME/systemd/user`) resets `ExecStart=` to the same command with
`ROOT/links/UNIT/bin/agentctl` as its binary (and, for a bridge, sets
`AGENTCTL_HOME=ROOT/links/UNIT/home`). This is the link form. The drop-in names
the link, never a commit, so its text is the same for every snapshot. A move
then repoints the link atomically (a new link renamed over the old one) and
restarts the unit. The unit file itself is never edited.

systemd applies a changed drop-in to a loaded unit only after a user-manager
daemon-reload (systemd.unit(5)), and an active service is always loaded. So a
move needs a reload only when the drop-in must change (the first move of a unit
to link form, or a changed command in the unit file), or when systemd already
reports `NeedDaemonReload=yes` for the unit. Every other move of a link-form
unit runs no reload: the loaded `ExecStart=` must already be the planned one,
and after the restart systemd must still report `NeedDaemonReload=no`. The
report says per unit `form` (`transient`, `link`, or `drop-in` for a unit file
not in link form yet) and `reload` (`none` or `daemon-reload`), and for a unit
file `link` (its path and its old and new targets).

**No reload unless `--allow-reload`**, the same rule for `services refresh`
and `services turnover`. A user-manager reload is host-wide, so by default
nothing runs `systemctl --user daemon-reload`, not even a rollback. It fails
closed: a unit file whose move would need one is skipped before anything is
written (no drop-in write, no timestamp change, no stop or restart), so no
drop-in systemd has not loaded is ever left for the next, unrelated reload to
apply. The skip is reported by unit name with a reason that starts
`needs-daemon-reload:` (turnover also names it in its notes). Both conditions
are checked when the unit is planned and again just before its first change.
Transient units are moved as always: their replay never reloads. Like other
skips, it does not change the exit status, and the other units are still
tried. With `--allow-reload`, such a move writes the drop-in, repoints the
link, runs `systemctl --user daemon-reload`, checks that the unit's effective
`ExecStart=` is the planned one (another drop-in sorted later would win), and
restarts. Use it only in a window the teams whose units it touches have
chosen: turnover is host-wide.

**Moving a unit file to link form** takes one reload per unit, once. Run it in
a window where a reload is safe on that host, with `services transients`
around it (below):

1. Every agentctl that runs `services prune` on the host must read links
   (a build with this change); an older prune does not see a link as in use.
2. `agentctl services transients --save FILE` just before.
3. `agentctl --registry REG services refresh --allow-reload --only UNIT` (or
   `services turnover --allow-reload` for every unit at once): writes the
   link-form drop-in, reloads once, restarts.
4. `agentctl services transients --check FILE` just after: exit 0 means no
   live transient unit was lost by the reload.

After that, every move of the unit is reload-free, without `--allow-reload`.

**Health.** Each service must pass the same check before anything changes
(without the "since the restart" conditions); a service that does not is left
alone and the run stops, so a problem it already had (a bridge whose target
agent is gone, say) is never blamed on the new build or rolled back over.

After the change, within `--health-timeout` (default 120 seconds; a watcher
or the watch daemon gets at least its `--pass-budget-seconds` — or, for the
watch daemon, its `--interval` — plus 90 seconds) — counted from the
new process's start, so however long stopping the old process took (a bridge
can spend its whole 90-second stop timeout) is added to the window and said
in the report — and for at least
30 seconds, the unit must be active with one main process that runs the new
binary (compared by canonical path; for a script without `exec`, a child of the
shell that does); a changed main process means a crash and restart. Then, by
kind:

- **bridge**: the new binary's `chat health --json` (killed after 60 seconds)
  must not say DOWN and must name that process as the service; the process must
  run with the snapshot's `AGENTCTL_HOME` (read from `/proc/PID/environ`); and
  its event stream must have delivered something (a batch or a heartbeat) after
  the restart;
- **watcher / watch daemon**: `agent-watch.json` (or `health.json`) in its
  state directory must show a pass (`checked_at`) completed after the
  restart, or `pass-progress.json` there (written at daemon start, with
  `daemon_started_at` and a `phase` of `starting` until its first pass
  begins, then `pass`) must show a daemon that started after the restart
  whose heartbeat has advanced at least twice while the process stays
  up — startup, a lock wait before the first pass, and a first pass over
  a large registry can all take longer than any health window, and a
  daemon with a frozen heartbeat still fails. The report's health
  detail names the proof applied (`health proof completed-pass`,
  `health proof pass-progress` or `health proof daemon-start-progress`),
  so a refresher too old to apply a proof is obvious from its report;
- **headless wrapper**: its control socket must answer `status` from that
  process.

A headless agent in a turn is waited for (`--headless-wait`, default 600
seconds), so the restart never cuts a turn short, and skipped if it stays busy.

**Rollback.** When the change or the check fails, the service is put back at
once: a transient unit is stopped and made again from its original definition
(which must read back as the backup); for a unit file the services link points
back at its old target (or is removed when there was none), a drop-in the move
wrote is removed or its previous contents restored, a reload runs only when
the move reloaded, and the unit is restarted. The old service is then
health-checked the same way. `ROLLBACK.sh` holds the same commands (no
`daemon-reload` line for a reload-free move), and the link's old target is
also saved beside `UNIT.before` as `UNIT.previous-link`.

**A rollback pairs a binary with its state.** Rolling back restores the old
binary, not the state the old binary last saw. Configuration files
(`profiles.json`, `restore.json`, the bridge's `chat.json` and `bridge.json`,
plugin manifests) take a key from a newer build with a warning, but the records
a service writes as it works (a bridge's request and reply records, the agent
registry's records, the watcher's state) are read strictly, and a record the
new build has already written can stop the old binary. Before refreshing a
service you may need to roll back by hand, copy its state directory (`cp -a`)
beside the old binary, and roll back to the two together.

**Output** is one line per service, `UNIT (KIND): OLD_COMMIT OLD_BINARY ->
NEW_COMMIT NEW_BINARY: healthy: DETAIL`, or what failed and how the rollback
went, then the run directory. `--dry-run` prints the plan and its commands and
writes nothing. `--json` prints schema `agentctl-services-refresh/v1`.

**Interruption.** During a refresh, SIGINT, SIGTERM and SIGHUP do not stop it
halfway: the service in hand is finished or rolled back, the rest are not
attempted, and the exit status is 1. Child processes run in their own process
group, so an interrupt typed at the terminal never reaches a `systemctl` in the
middle of a change. Nothing can catch SIGKILL: run refresh in a terminal or a
pane, not under a tool's timeout that kills it.

Exit status: 0 when every selected service runs the snapshot and passed its
check (or already ran it); 1 when a service was refused, was unhealthy
beforehand, failed before anything changed, or failed and was rolled back, or
when the run was interrupted; 4 when a rollback failed too,
so a service may be down: run the commands in the run's `ROLLBACK.sh`. Errors
before any service is touched (no snapshot, another refresh running) exit 75.

## services prune

```sh
agentctl services prune
agentctl services prune --keep 5
agentctl services prune --apply
```

Snapshots accumulate one per build. `prune` deletes the ones nothing
needs. Discovery is host-wide, like turnover. A snapshot is kept when:

- a live (active) unit runs it;
- a rollback record under `ROOT/refreshes/` names it: the record's
  directory name, `report.json`, a `UNIT.before`, or `ROLLBACK.sh`
  mentioning its commit or path, because rolling back must find the
  old binary still there;
- a turnover pin protects the unit that runs it
  (`REGISTRY/turnover.pin`, `REGISTRY/turnover-pins/<unit>.pin`, or
  `ROOT/global.pin` for the global binary), because turnover will
  never move that unit off its build;
- a services link `ROOT/links/UNIT` points at it, whether its unit is
  live or not (an inactive restore oneshot runs through its link at the
  next boot), and a link-form unit's snapshot is found through its link;
- it is among the newest `--keep` snapshots by commit time (default 3).

Everything else is deleted. The default is a dry run: it lists each
snapshot it would delete and why each kept snapshot is kept, and
changes nothing; `--apply` deletes. A unit that runs agentctl but
cannot be read blocks the run: nothing is deleted and the exit status
is 1. `--json` prints the whole plan (schema
`agentctl-services-prune/v1`). Prune is its own subcommand, not a step
at the end of build or refresh, so it can be audited and run in an
emergency without building anything or restarting a service.

## services transients

```sh
agentctl services transients
agentctl services transients --save ~/reload-window/before.json
agentctl services transients --check ~/reload-window/before.json
```

Read-only. A user-manager daemon-reload has been seen to make systemd report
a live transient scope as dead, which blinds a meter that finds the unit by
its name. `transients` records, for every loaded transient unit (scopes and
services made through the systemd API): systemd's `ActiveState`/`SubState`,
`ControlGroup` and `MainPID`, and from the cgroup (under `--cgroup-root`,
default `/sys/fs/cgroup`) `populated` (`cgroup.events`), the processes in
`cgroup.procs`, `usage_usec` (`cpu.stat`) and `memory.current`: the two views a
stop-by-name meter depends on.

`--save FILE` writes the record (it refuses an existing file); `--check FILE`
reads both views again and judges each recorded unit:

- **kept**: its cgroup still has processes, systemd still reports it active by
  name in the same cgroup, and its CPU accounting still reads, not lower;
- **LOST**: its cgroup still has processes, but systemd no longer lists it,
  reports it inactive or failed, names another cgroup, or its `cpu.stat`
  stops reading or goes backwards;
- **ended**: its cgroup has no processes now (its work finished or it was
  stopped).

Units started since the record are listed. A consumer's own meters are its
own: add their names to the runbook beside the unit names this prints.
`--json` prints schema `agentctl-services-transients/v1` (list, save) or
`agentctl-services-transients-check/v1` (check). Exit status: 0 listed,
saved, or no recorded unit lost; 1 a recorded unit was lost.

## services turnover

```sh
agentctl services turnover --report
agentctl services turnover --from ~/team/agent-utils --dry-run
agentctl services turnover --from ~/team/agent-utils
agentctl services turnover --global-only --from ~/team/agent-utils
agentctl services turnover --global-only --adopt-unknown-global --from ~/team/agent-utils
```

`--global-only` (#2997 services-global-only-adopt) moves only the global
binary. It discovers no units and runs no notify or tab gardening. It holds
the refresh lock, honours `ROOT/global.pin`, refuses a known-ahead or diverged
commit, and makes a current binary a no-op. A binary reporting no commit
needs separate `--adopt-unknown-global` consent. Its first `--version` line
must name `agentctl`; its previous target or file backup and SHA-256 are
recorded under `ROOT/global-backups` before the atomic move, commit check,
and automatic rollback. Report and dry-run write nothing.

Turnover is the host-wide form of refresh (schema
`agentctl-services-turnover/v1`): it discovers every user unit running an
agentctl binary, whatever registry it names (`chat run`, `watch-agents`,
`watch`, `restore`, `restore-teams`, `run-headless`), plus other
agent-utils daemons by binary name, which it only reports (no snapshot
carries them). A service is refreshed only when paths affecting it
changed between its running binary's commit and the candidate
(`--from` at `--revision`); an unchanged service is never restarted and
reports `unchanged since <sha>`. Scope is opt-out: a pin at
`REGISTRY/turnover.pin` or `REGISTRY/turnover-pins/<unit>.pin` (contents
are the reason; an empty pin refuses the run) skips that registry or
unit, and `ROOT/global.pin` pins the global binary. Per registry,
restore, watchers and headless wrappers go first and bridges last; each
refresh keeps refresh's backup, health check (bridges included, via
`chat health`) and automatic rollback, and the first failure stops the
run. An inactive restore oneshot has its binary updated for its next run
without being started. The global binary (`--global-binary`, default
`~/.local/bin/agentctl`) moves last of all, with its previous copy kept
under `ROOT/global-backups/`. `--notify COMMAND` (or a registry's own
`turnover-notify` file, which wins) runs before a registry's first
refresh and after each of its units with `TURNOVER_PHASE`,
`TURNOVER_REGISTRY`, `TURNOVER_UNIT`, `TURNOVER_OLD_SHA`,
`TURNOVER_NEW_SHA` and `TURNOVER_VERDICT` set; its failure is reported,
never fatal. Unit files keep systemd specifiers (`%h`, `%u`, `%U`, `%t`,
`%S`, `%C`, `%E`) as written; discovery expands them with the user
manager's values in `ExecStart`, `Environment`, drop-ins and
`WorkingDirectory`, so the registry, state directories, binary path and
pin lookup use the paths the manager runs. Every row names the pin
files it looked for (`REGISTRY/turnover-pins/<unit>.pin`, then
`REGISTRY/turnover.pin`) and the one it found, if any. `--report`
changes nothing and exits 0 when all current,
74 when some are behind, 75 on errors or unknown commits that fail it
(a unit whose binary reports no commit is named with its remedy);
`--dry-run` prints the ordered plan including pins and notify calls.
A turnover run exits 0, 1 or 4 with refresh's meanings, except that
an unknown unit is skipped (never touched) and named with its remedy
while every other eligible unit is refreshed as usual: such a run
exits 75 so the alert stays visible (a rollback failure keeps 4).
One unknown is report-only (#3074 turnover-inactive-unknown): a long-running unit systemd calls
`inactive` at discovery whose binary reports no commit, or a commit
the checkout cannot compare, is skipped untouched and named in the
notes as a `skipped inactive unknown unit` that does not fail the
run, with `active_state` on its JSON row. It changes no exit code in
a report, a dry run or an apply run and joins no alert, even beside
another failure, so legacy units left on a host do not make every
daily turnover fail; a known unit in that state already skipped
without failing. Only that proved state is quiet. An active,
reloading, activating, deactivating or failed unknown still exits 75
and alerts, as do a restore oneshot (inactive is its normal state
between boots, and a known one would be updated for the next), a unit
that cannot be read at all (its kind is unproved) and the global
binary (no unit state). The state is discovery's, and inactive is not
disabled: a unit that starts afterwards, at boot included, is judged
by the next run, which is why the note names removing it first. The
`run-failed` notify goes to each affected registry and names each
failing unit and why, as `exit-<code>: <unit>: <reason>`, never a
blank unit. A needs-daemon-reload or known inactive refresh skip does
not fail the run, and its `unit-done` verdict carries its reason.
When every refresh is clean but the global binary move fails, the
alert names that binary and its reason. Notify reasons never carry raw unit values, a `sh -c` script,
or `systemd-run` output that may echo them: a definition difference
names the differing keys only, and the full detail stays in the local
report and refresh `report.json`. The verdict is at most 8192 bytes
and the unit field at most 2048 bytes, each with a truncation marker
when a large pin or many causes do not fit. Run daily, also by a
timer: with no affecting change it restarts nothing, which is what
makes a separate global-binary timer redundant on any host running
turnover on a timer.

A configured exclusion window (#3075 turnover-exclusion-window),
`--exclude-window '07:00-09:00 America/New_York'`, is strict about
what may start and opt-in: no flag is the run above, report included.
The value is `HH:MM-HH:MM TIMEZONE` with an IANA timezone, judged in
that zone's wall time year-round; the start minute is inside, the end
minute outside, an end not after the start runs through midnight, and
an empty window or an unknown zone is a usage error. The candidate is
resolved first, so a source naming no commit still fails by name, and
a run that then starts inside the window discovers, builds, notifies
and moves nothing in every mode, `--report`, `--dry-run` and
`--global-only` included. That is the boot case: a `Persistent=true`
timer catching a missed 05:30 run up at 08:00 gets the same named
deferral as a run fired on time. Its text and JSON name
`exclusion_window` (the window, the reading in its zone, `deferred`,
and the detail) and it exits 74, which a scheduled service already
counts success, so the watch does not alert hourly on a run that did
what it was configured to do; systemd counts the period run, and the
next scheduled run, or a run after the window, retries. An applying
run is judged again before its snapshot build, after it, before each
registry and group, per service before planning and again before the
apply, and before the global move. A build or a service already in
hand finishes or rolls back, as for an interrupt, and nothing new
starts inside; rows already decided and units already refreshed stay
in the report, a started registry's deferred `unit-done` verdicts
name the window, and the exit is 74 unless a failure that already happened
decided it, since 1, 4 and 75 all keep their code and alert. There is
no lead time and no waiting out the window: a run starting a minute
before it can finish the service in hand inside it, and a manual
read-only run that wants the units during it omits the flag.

The daily timer has a supported install (#3072
daily-turnover-enablement), because the entry it needs was otherwise a
hand edit and a successor host that inherited the old host's units got
an inert pair and silence:

```sh
agentctl --registry ~/project/.agentctl install-units \
  --dest ~/.config/systemd/user --daily-turnover \
  --from ~/project/agent-utils-mirror.git \
  --after agent-utils-mirror-feed.service
systemctl --user daemon-reload
systemctl --user enable --now agentctl-scheduled-turnover.timer
systemctl --user list-timers agentctl-scheduled-turnover.timer
```

`--from` is required and names the checkout or bare mirror turnover
resolves and builds from, proved to hold `--revision` (default `main`)
before anything is written, and the report names the commit it held.
Keeping that source current is the host's step and no source is guessed:
a mirror feed of the host's own, ordered with `--after UNIT` (ordering
only, so the feed needs its own timer), or a checkout something pulls.
The command writes the `scheduled` entry named `turnover` into
`REGISTRY/restore.json` atomically, keeping every other key and entry,
then writes only its persistent timer pair, bound by `ConditionHost` to
this host. The entry fires at `*-*-* 05:30:00 America/New_York` unless
`--on-calendar` says otherwise (a named timezone is honoured
year-round), takes a two-hour `timeout_start_seconds` for a cold
snapshot build plus the health windows, and carries `HOME`, a `PATH`
built from the user's bin and cargo, the agentctl and Herdr directories
and the system directories, the XDG roots the installing shell sets, and
`AGENTCTL_AGENT=turnover-timer`, the timer's designed notify identity.
It runs the global binary (`~/.local/bin/agentctl` unless `--agentctl`),
never the snapshot running the install, because an inactive oneshot is
a unit no turnover refreshes and the global binary is the one a turnover
moves. A differing entry or pair is refused unless `--force`, which is
also how a copied pair bound to the old host is replaced; an identical
rerun changes no configuration, `--dry-run` writes neither file nor
units, and nothing is enabled, started, or reloaded, so the
`systemctl` commands above stay the operator's, in a window where a
daemon-reload is safe. One registry per host schedules it, since
turnover itself is host-wide. `install-units --scheduled` still renders
every `scheduled` entry a registry names, this one included, and a
command argument holding plain spaces is double-quoted there, so the
notify value below renders as written where a host script was once the
only way to name it. `--exclude-window '07:00-09:00 America/New_York'`
here (#3075) writes that window into the installed command itself,
double-quoted the same way, so the watch's exact drift check guards it
with the rest of the pair; without it the entry is the one every
earlier install wrote, and adding or dropping it is a differing entry
that refuses unless `--force`. The timer stays `Persistent=true` on
purpose: a period missed while the host was off is caught up at boot
and then deferred by name inside the window, rather than refreshes
being skipped alike inside and outside it. Move the global binary to a
build that knows the flag before enabling an entry that names it, as
with any new argument an inactive oneshot runs.

For turnover, exits 0 and 74 are scheduled successes; 1 (rolled back),
4 (rollback failed) and 75 (nothing could move, or errors or unknowns
that fail the run) are failures, and a failure sends a `run-failed`
phase through the notify command. The installed entry uses
`agentctl services turnover-notify` as that command: it formats the
TURNOVER_* environment (phase, registry, unit, both commits, verdict)
into a file and sends it under the timer identity to the coordinator
of the registry each phase names: the wrapper reads TURNOVER_REGISTRY,
takes that registry's designated coordinator (its restore.json
`coordinator`, else the name in its coordinator.json, else
`coordinator`) and resolves the send in that registry, so every team's
phases reach its own coordinator with no file in its registry.

The watch then guards it report-only, under the `unit_repair` duty,
reading the `restore.json` entry fresh on every pass rather than the
configuration it loaded at startup, so a reinstall while the watch
runs is judged as written instead of calling the correct new pair
drift in both files; a `restore.json` that cannot be read is
could-not-check, and everything else the watch does still follows its
startup configuration. A
`turnover` entry whose pair is absent or not loaded, bound by
`ConditionHost` to another host (named), disabled, inactive, without a
next elapse, failed on its last run, or different on disk from the entry
rendered for this host is a failing `daily-turnover` finding naming the
remedy, which the coordinator alert carries at most hourly. So is a
loaded pair whose one direct `ExecStart` names this registry with no
entry behind it, which is how the copied inert units speak. Nothing is
repaired, enabled, or started from a watch pass: enabling needs a source
only the operator can name, and starting a turnover at whatever hour a
pass ran would refresh bridges then. A turnover pin holds no reported
fact here, as elsewhere. No entry and no pair of this registry's is
silence, since one registry per host owns the timer; and a pair systemctl
cannot answer for is could-not-check only when an entry names it.

That feed is still the host's, but its age can be guarded report-only
(#3083 turnover-source-staleness). A feed that froze leaves a healthy
timer firing on a candidate that does not move, and a stale candidate
refuses only to refresh a unit backwards. No default judges it, because
a frozen feed and a quiet repository have the same committer time: the
operator who knows the repository's cadence names
`daily_turnover_source_max_age_seconds` in `REGISTRY/watch.json`, as a
timer's `max_age_seconds` is named per timer. Two days, for a repository
that ordinarily lands daily, is this key beside any settings already there:

```json
{"schema": "agentctl-watch/v1", "daily_turnover_source_max_age_seconds": 172800}
```

Absent, there is no source row and no Git probe; zero refuses the
configuration. The bound is startup configuration, as every other watch
setting is, so changing it takes a watch restart, while the entry it
judges is read fresh each pass. An entry then gets a
`daily-turnover-source` row beside the pair's, whatever systemd
answered, from one read-only `git log` in the one absolute `--from` its
`services turnover` command names, at its `--revision` (`HEAD` when it
names none, never an assumed `main`). Strictly over the bound by
committer time is a failing finding the coordinator alert carries at
most hourly, naming the source, revision, commit, age and bound, and
both remedies: check the feed or pull, or raise or remove the bound if
that cadence is expected. Exactly at the bound passes, and a future
committer time passes, since no clock-skew bound is invented. A wrapper,
a default checkout, a relative or repeated source, or a Git probe that
cannot answer is could-not-check and is never alerted; a source turnover
itself cannot read still fails its own run that night. Nothing is
fetched, pulled, started or repaired, a turnover pin holds no reported
fact, no entry gets no source row, and the `unit_repair` duty off probes
nothing. This is the candidate's committer time, not the feed's last
fetch, so it says the candidate is old and never why. Set the key only
once every agentctl that watches or restores the registry knows it: an
older build refuses a `watch.json` key it does not know.

Other-daemon rows are report-only even when their binary reports no
commit, so a report where every agentctl service is current exits 0 or
74. A candidate that does not descend from a unit's running commit is
a downgrade: an apply run moves nothing, exits 75 and names each ahead
unit with its running commit (a report also exits 75), so a stale
`--from` checkout can never refresh a unit backwards; point it at
current main, for example the local mirror. A legacy bridge run as `chat run --state DIR` is discovered as a
bridge. Before a bridge restart, turnover warns the agent behind it to
use `agentctl chat reply --file` during the window, since an inline
reply marker emitted while the bridge is down may not be captured; the
restarted bridge's startup recovery captures any marker left in its
target's output or transcript. When the global binary is a symlink, no
backup file is written and the report names the previous symlink target
as the rollback. An empty `turnover-pins` directory is removed by an
apply run (a kept one is made private), and `turnover-pins` is never
scanned as an agent.

## Trying it without touching real services

Use a scratch registry and throwaway units:

```sh
mkdir -m 700 -p /tmp/try/registry /tmp/try/watch
systemd-run --user --unit=try-watch --description="trial watcher" \
  -p WorkingDirectory=/tmp/try \
  /bin/sh -c "exec /path/to/old/agentctl --registry /tmp/try/registry watch-agents --state-dir /tmp/try/watch 2>>/tmp/try/watch.log"
agentctl --registry /tmp/try/registry services --root /tmp/try/root build --from ~/team/agent-utils
agentctl --registry /tmp/try/registry services --root /tmp/try/root refresh
systemctl --user stop try-watch
```
