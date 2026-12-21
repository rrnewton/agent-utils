# Long-running agentctl services: snapshots and refresh

`agentctl adv ops services` keeps a team's long-running agentctl processes on a known,
compiled build, and moves them to a newer one safely. It's one of the
operations commands under `agentctl adv` since 0.45.0, and its family moved
intact, `services`' own `--root`, `--systemctl` and `--systemd-run` globals
included; the old `agentctl services` spelling remains a hidden alias, quiet
on stdout, so timers and scripts that spell it that way didn't break.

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
variable, a health check, and rollback notes. `agentctl adv ops services` does those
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
agentctl --registry ~/team/.agentctl adv ops services list
agentctl adv ops services build --from ~/team/agent-utils
agentctl --registry ~/team/.agentctl adv ops services refresh --dry-run
agentctl --registry ~/team/.agentctl adv ops services refresh
agentctl --registry ~/team/.agentctl adv ops services list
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

- the registry its command resolves is the same directory as this
  command's `--registry`. Discovery starts at the unit's
  `WorkingDirectory=` (default the user's home), folds in every top-level
  `-C` and makes the result physical, the directory a running process
  reports; from there it runs the command's own resolution, so an
  explicit `--registry` wins, then the unit's own `AGENTCTL_REGISTRY`,
  then the upward `.agentctl` walk stopping before its home, and a bare
  `.agentctl` counts as unset throughout. The environment read is the
  unit's `Environment=` with its script's assignments over it, and
  `HOME` falls back to this process's only when the unit names none;
  environment behind `Environment=` (`EnvironmentFile=`,
  `UnsetEnvironment=`, `PassEnvironment=`, the manager's own) isn't read,
  here or elsewhere in discovery. Relative argument paths resolve against
  that directory with a `..` left as written, because the kernel doesn't
  fold one lexically, while the binary word stays against
  `WorkingDirectory=`. `restore-teams` is the exception in the real
  command and here alike: it has no registry discovery, and its teams come
  from its teams file and filters;
- its subcommand is `chat run` with `--bridge-state`, `watch-agents`, or
  `run-headless NAME`, in either spelling: rendered units keep the old
  form, because a unit outlives a binary upgrade, and discovery also
  accepts the canonical `adv chat run`, `adv ops watch-agents` and
  `adv ops run-headless` a person might write by hand, with a bridge's
  legacy `--state` still meaning bridge state under both.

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
agentctl adv ops services build --from ~/team/agent-utils
agentctl adv ops services build --from ~/team/agent-utils --revision origin/main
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
agentctl --registry ~/team/.agentctl adv ops services refresh --dry-run
agentctl --registry ~/team/.agentctl adv ops services refresh
agentctl --registry ~/team/.agentctl adv ops services refresh --only chat-bridge --snapshot 1a2b3c4d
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
part of the bridge's own configuration (`bridge.json`), so a plain refresh
and a turnover leave it; `list` reports when it differs from the snapshot's.
`services team-pin` is the one exception, for a helper the snapshots own,
as its section describes.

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
2. `agentctl adv ops services transients --save FILE` just before.
3. `agentctl --registry REG adv ops services refresh --allow-reload --only UNIT` (or
   `services turnover --allow-reload` for every unit at once): writes the
   link-form drop-in, reloads once, restarts.
4. `agentctl adv ops services transients --check FILE` just after: exit 0 means no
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
agentctl adv ops services prune
agentctl adv ops services prune --keep 5
agentctl adv ops services prune --apply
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
- a bridge's `bridge.json` names its outbound helper, whether that bridge
  is up or not and whatever its binary runs (#3109), because the helper is
  a real snapshot path rather than a link that follows a flip, and the
  bridge's next start seals that file. A `bridge.json` prune can't read
  blocks the run on the same terms as every other keep source;
- a team's `current` or `previous` link points at it, the unit's
  registry carries a team-pin marker, or a live process still runs it
  behind a definition that already moved (#3109), because the cache is
  shared and one team's prune must not delete another team's CLI;
- it is among the newest `--keep` snapshots by commit time (default 3).

Everything else is deleted. The default is a dry run: it lists each
snapshot it would delete and why each kept snapshot is kept, and
changes nothing; `--apply` deletes. A unit that runs agentctl but
cannot be read blocks the run, and so does team state that can't be
proved: a malformed marker in any registry in play, a dangling or
non-snapshot team link, or a `restore-teams` unit whose teams file
can't be read. Nothing is deleted and the exit status is 1. `--json` prints the whole plan (schema
`agentctl-services-prune/v1`). Prune is its own subcommand, not a step
at the end of build or refresh, so it can be audited and run in an
emergency without building anything or restarting a service.

## services transients

```sh
agentctl adv ops services transients
agentctl adv ops services transients --save ~/reload-window/before.json
agentctl adv ops services transients --check ~/reload-window/before.json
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
agentctl adv ops services turnover --report
agentctl adv ops services turnover --from ~/team/agent-utils --dry-run
agentctl adv ops services turnover --from ~/team/agent-utils
agentctl adv ops services turnover --global-only --from ~/team/agent-utils
agentctl adv ops services turnover --global-only --adopt-unknown-global --from ~/team/agent-utils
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
`watch`, `restore`, `restore-teams`, `run-headless`, each in the old
unit spelling or the canonical `adv` one), plus other
agent-utils daemons by binary name, which it only reports (no snapshot
carries them). A service is refreshed only when paths affecting it
changed between the commit its process runs (an inactive oneshot's definition) and the candidate
(`--from` at `--revision`); an unchanged service is never restarted and
reports `unchanged since <sha>`. Scope is opt-out: a pin at
`REGISTRY/turnover.pin` or `REGISTRY/turnover-pins/<unit>.pin` (contents
are the reason; an empty pin refuses the run) skips that registry or
unit, a registry carrying `REGISTRY/team-pin.json` deploys from its
committed submodule pin instead (#3109; see `services team-pin` below),
a `restore-teams` unit is held by a marker or pin in any team its teams
file lists and is unknown when that file can't be proved, and
`ROOT/global.pin` pins the global binary. Per registry,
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
`REGISTRY/turnover.pin`, then `REGISTRY/team-pin.json`) and the one it
found, if any. `--report`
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
agentctl --registry ~/project/.agentctl adv ops install-units \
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

## services team-pin: one team on its committed pin

Turnover turns a whole host over to `main`. `services team-pin` (#3109
team-pinned-agentctl) does the opposite job: it puts one registry on the
agent-utils commit that team's own repository pins, and it leaves every other
team and the global binary alone. Use it when a team wants its updates to be
commits it can review and revert, at whatever cadence it chooses, instead of
whatever a host-wide timer found that night.

The committed submodule gitlink decides the version. There's no revision flag
and no default to the newest snapshot, because a deployer that accepts a
revision by hand hasn't removed the ambient choice a pin exists to remove. A
mirror supplies objects, and the shared snapshot cache may already hold the
bytes; neither one chooses what runs.

```sh
agentctl --registry ~/team/.agentctl adv ops services team-pin \
  --superproject ~/team --submodule tools/agent-utils \
  --from ~/team/mirror/agent-utils.git            # census, writes nothing
# the same command with --declare, then --build, then --apply
```

Every mode proves the pin the same way first, and `--registry DIR` must
name the team: the bare `.agentctl` default is refused, because neither
the environment nor an ancestor directory may choose the team a deployer
moves (spell a registry in the current directory `./.agentctl`). The
gitlink comes from the superproject's `HEAD` tree, so `--superproject`
must be the repository top level. A staged pin move, a submodule checkout
that disagrees with the gitlink, or a dirty submodule is a named problem,
and only the census still runs while one stands. The proof can't be
configured away: replace refs are off, inherited `GIT_*` variables are
removed, and submodule ignore settings are overridden, because a
replacement `HEAD` and `submodule.<name>.ignore=all` would otherwise
report a gitlink and a clean checkout the repository doesn't hold. The
object source (`--from`, else the submodule checkout) must be a checkout
or bare repository of its own and must hold the full pinned commit. That
last check matters, because an uninitialised submodule directory would
otherwise resolve as the repository around it.

The code proves a committed gitlink, and no more than that. A detached or
unpushed superproject head still deploys, and the report names the branch
or its absence, because publishing the pin first is the team's workflow
rule rather than something this command enforces. The timer never updates
the checkout it reads, either. Give the deploy a dedicated checkout, and
have the bumper, or an `ExecStartPre=` that runs `git pull --ff-only` in
that checkout and fails the unit when it can't fast-forward, keep it
current; a development clone with uncommitted work isn't a deploy
checkout, and a rollback is a committed revert that reached that checkout
the same way.

A primary checkout can also go stale while the slots beside it stay fresh,
because work lands through the slots and nothing fast-forwards the primary.
That checkout can't quietly serve as the pin source then: its gitlink is an
older decision, however clean the proof looks. This route requires either
keeping the primary current as part of the deploy, with a fast-forward that
fails by name when it can't, or naming a different explicit pin source, such
as a dedicated deploy checkout.

| Mode | What it does | Exit |
| --- | --- | --- |
| (none) | Census, writes nothing of its own | 0 converged, 74 drift |
| `--declare` | Writes `REGISTRY/team-pin.json` only | 0, or 1 refused |
| `--build` | Builds or reuses the exact snapshot | 0, or 1 refused |
| `--apply` | Builds, declares, refreshes, flips `current` | 0, 1, or 4 |

Snapshots stay shared by commit, since two teams on one pin shouldn't compile
it twice, and reuse is proved rather than assumed: every recorded file
matches its size and SHA-256, `agentctl --version` reports the snapshot's
commit, and plugin discovery accepts the plugin home. A lone
`snapshot.json` or a truncated binary is rebuilt, never deployed. The
census writes nothing of its own, and it's worth being exact about what
that means: it does execute each relevant binary's `--version`, as
`services list` does, so the promise is no writes, not no execution. The mutable pointers are team-owned:

```text
ROOT/teams/KEY/current  -> ROOT/snapshots/COMMIT12
ROOT/teams/KEY/previous -> ROOT/snapshots/COMMIT12
ROOT/teams/KEY/deploys/STAMP-COMMIT12-...json
```

`KEY` is the registry's stable key, so the census prints the team's CLI path,
`ROOT/teams/KEY/current/bin/agentctl`, rather than asking anyone to derive it.
Prune keeps every team's `current` and `previous`, and it blocks on team
state it can't read. Per-unit services links stay under `ROOT/links/UNIT`,
because systemd unit names are already unique on a host.

### Ownership, and what turnover does with it

`REGISTRY/team-pin.json` records where the pin is read from, never a commit.
Turnover reads the marker while it plans and again in its fresh pin check
before each unit, so a turnover that was already planned still skips a newly
pinned registry. The row reports `pinned` with the marker as its pin path,
and other teams keep turning over exactly as before.

The marker isn't `turnover.pin`. That file also holds watch unit repair, and
a pinned team still wants its dead bridge repaired. A turnover binary older
than this command doesn't know the marker either, which is why the migration
below moves that executor first. Direct `services refresh` refuses a marked
registry by name, because it isn't a way around the pin; the exit is
`team-pin --apply`, or removing the marker by hand when the team really
leaves pinning.

Ownership is re-proved under the refresh lock in every mode that writes it.
A marker another run declared during a long build, a gitlink that moved
meanwhile, and a snapshot an applying prune deleted as unreferenced in the
gap between the build and the lock all stop the run before anything is
declared or moved, with the deploy record naming which one it was.

### Scope

An apply refreshes the known service kinds whose registry is this one and
whose `ConditionHost=` and `AssertHost=` lines pass here: active bridges,
watchers, the watch, and headless wrappers, plus a restore oneshot in any
state, because its next boot is the point. A unit bound to another host is
named and stays untouched, which is what stops a shared unit directory from
handing this run another host's restore unit. The manager fails an assert
instead of skipping it, but either way this host shouldn't rewrite that
unit, and unknown and unreadable candidates are host-judged too, so another
host's scheduled turnover neither moves nor blocks here. A line this run
can't judge, such as a triggering (`|`) condition or a machine ID, blocks
explicitly instead of being guessed at, and `--allow-uncovered` can't
accept it away.

Discovery is host-wide, because the installed `restore-teams` unit names no
registry at all and a registry-filtered census can't see it. Its teams are
proved from its `--config` teams file and its `--registry` filters through
the restore command's own parser, read again at each judgement, so a teams
file edited mid-run decides the unit's turn. A unit that restores this team,
or whose teams can't be proved, never moves for one team and blocks by name,
since one team shouldn't choose the binary that restores every team.
Turnover holds the same unit when any listed team carries a marker or pin,
refresh refuses it as a backstop, and prune blocks when the file can't be
read. Inactive or unreadable units, a bridge whose outbound helper the
snapshots don't own (an unreadable `bridge.json` included, since that
isn't a bridge with no helper), and any other service whose `ExecStart`
names this registry and agentctl are uncovered. Scheduled turnover and team-pin oneshots, a
shepherd, and tick delivery all land in that last group. Each uncovered unit
blocks an apply by name until `--allow-uncovered UNIT` names it, so a deploy
can't succeed by ignoring a daemon it didn't recognise. The census reads unit
definitions only, and only an absolute registry spelling, so it names
candidates rather than proving none exist. No process command line is read.

"On the pin" means the running process as well as the definition. Refresh
swaps a link-form unit's link before it restarts the unit, so a crash in that
gap leaves a daemon on old code behind a definition that already names the
pin; the census names both commits apart, an apply restarts that process
through refresh's normal gates, and turnover judges active daemons the same
way. A bridge's plugin home counts on the same terms, because a drop-in edit
plus a daemon-reload can leave the executable on the pin while the process
still starts the old Slack plugin: the census compares the process
environment with the definition's resolved home, and turnover plans a
refresh for the drift even when the executable hasn't changed. An unproved
home — an unreadable environment, or one naming neither `AGENTCTL_HOME` nor
`HOME` — blocks by name only when the definition and executable already
claim the pin. A move that's already due sets `AGENTCTL_HOME` itself, so
refresh health-checks a scrubbed bridge as itself and the new process
proves the home, while an unreadable environment behind a definition that
names a home still fails that preflight. An inactive restore oneshot has
no process, so its definition is still the whole proof. One limit is worth knowing: when
the definition already moved, a rollback can only restore the definition the run found, so a
snapshot that crashes on arrival there needs a pin revert or the emergency
path below, and the run says so with exit 4 rather than claiming a rollback.

A bridge's outbound helper counts too, and only in one spelling: the
pinned snapshot's canonical `bin/agentctl-slack-outbound`, exactly as
`bridge.json` writes it. That strictness belongs to the bridge, which
seals its helper at startup and refuses a path with a symlink anywhere
in it. The team's `current` link therefore can't stand in `bridge.json`,
however exactly it resolves to the pinned file today, and `current`
flips after the bridge restarts in any case, so the link would load the
old helper even where the runtime allowed it. An earlier census accepted
that link and the guide recommended it, which called a bridge converged
that couldn't restart; status now reports it as drift the apply will
repair.

The apply repairs it because the helper rides the bridge's own
transaction. A snapshot under this root, this team's `current` or
`previous`, this unit's services link, or any spelling that resolves to
a snapshot helper is the snapshots' to move, pruned old snapshots
included. The run backs `bridge.json` up before the unit changes, checks
that the helper still stands as the census found it, and changes that one
string under the bridge's state lock — after a transient bridge stops, or
just before a unit-file bridge restarts, once its drop-in, link, and
reload have all proved. The arguments, which name channels and never reach
a report, the environment names, the deadlines, and keys a newer build
added stay as they were. The new bridge seals the pinned file at startup,
so its health check is the proof, and a bridge whose binary already runs
the pin restarts for the helper alone. A skip writes nothing, because
nothing would restart to load it. When anything fails, the helper goes
back before the old unit starts again, naming the real file the old
spelling resolved to at the census rather than a link the old bridge
couldn't start from; `ROLLBACK.sh` copies a prepared
`UNIT.bridge.json.rollback` on the same terms, beside the exact
`UNIT.bridge.json.before`. An edit somebody else made during the run
isn't overwritten in either direction, and a final census that still
finds drift holds `current` where it was.

A unit may name its bridge state through the link `adv chat migrate-state`
left at the old path, and the deploy reads that spelling the way the
bridge's own command line does: a link this user owns gives the real
directory, while the unit's definition stays as written (#3158). The
census, the lock, the backup, the write, `ROLLBACK.sh`, and the health
check therefore all name the directory the bridge opens. `bridge.json`
itself is stricter, because the runtime opens that leaf without following
links: a linked leaf blocks at the census, the write path reads it again
under the state lock without following links, and the rollback copy
replaces a leaf planted since the run instead of writing through it.

Two states block the move by name. A pinned helper the runtime would
refuse — group or world writable, hard-linked, or resolving outside this
root's snapshots — is a snapshot to rebuild, not a bridge to restart.
Standing authority that pins `bridge.json` by digest, an approved gap
retry or a boundary acceptance, must be resolved first, because no
rollback could give those bytes back. A helper the snapshots don't own,
a content-addressed copy or another team's link included, stays
uncovered: the census names the canonical path to point `bridge.json` at
in a bridge window, and later pins carry it from there. A warm worker is
its own unit running the same executable, and no refresh kind owns it.
The census names the socket the arguments carry and leaves the worker
outside the pin, so move that unit by hand; a new helper falls back to
its own client run where the worker's protocol differs.

Refresh keeps its backups, health checks, stop on failure, and automatic
rollback. The team directory and both links are preflighted before any unit
moves, so a `current` directory or a dangling `previous` blocks in the census
instead of failing the flip, and the census runs again after the refresh,
because the lock excludes refreshes rather than unit installs. A unit
installed mid-apply, a unit that left the scope, and a daemon still not
proved on the pin all hold the flip by name. `current` flips last, and only
when every in-scope unit is current, refreshed, or updated while inactive.
Refresh exits 0 for a needs-daemon-reload or busy-headless skip, but
`team-pin` doesn't: that unit is still off the pin, so `current` stays where
it was and the run exits 1. The report and the deploy record survive every
one of these outcomes, a final census that fails after units moved and a
failed flip included, because a bare error there would lose the only account
of what moved; a failed rollback keeps exit 4. Marker and link renames
fsync their directory, so the pointers also
survive the power loss an atomic rename alone doesn't cover.

The snapshot still carries agentctl, the Slack plugin, and the Slack outbound
helper only. Every report names wrkslots, agent-teams, tick-hub, herdr-run,
dagrun, farmd, and vibe-talk as uncovered, and it calls out a unit that sets
`AGENTCTL_WRKSLOTS_BIN`. #3109 team-pinned-agentctl keeps the full toolset.

### Migrating a team without live breakage

1. **Census each host on its own.** A shared unit directory can't speak for
   another host's links or snapshots. Record units, links, outbound helpers,
   scheduled entries, `launch_env`, scripts with hard-coded global paths, and
   running agents. Pick the first pin to equal what already runs, even when
   restore is older: the first deploy should change ownership and pointers,
   not introduce new agentctl behaviour. The team that develops agent-utils
   needs a separate tools submodule such as `tools/agent-utils/`, because its
   development primary and slots shouldn't become the deploy checkout.
2. **Move the turnover executor first.** The scheduled turnover runs the
   global binary, and a build without `team-pin` doesn't know the marker.
   Either let one ordinary turnover carry the global binary to a build that
   has it, or disable the timer for the window. Don't declare first and hope,
   because the next nightly run would silently undo the pin.
3. **Declare, then build.** `--declare` freezes the boundary while the window
   is still being arranged, and watch repair keeps working. `--build` proves
   the pinned snapshot compiles and reports its commit without touching a
   unit. The global link stays exactly where it is; running agents that can't
   take a new PATH keep working.
4. **Resolve the census by name.** Run status and fix or name every uncovered
   unit. The scheduled turnover oneshot usually earns a deliberate
   `--allow-uncovered agentctl-scheduled-turnover.service` until its timer
   retires. A bridge whose helper already stands in a services snapshot,
   or behind this team's `current`, needs nothing here: the apply moves
   it with the bridge's restart. If the helper is a copy the snapshots
   don't own, build first and run the census again, because it then names
   the pinned snapshot's canonical file. Point `bridge.json` at that real
   path in a reviewed bridge window — stop the bridge, change the one
   executable string, start it, and probe a reply — or name that bridge
   uncovered for the first deploy and do it before the timer starts.
   Never point `bridge.json` at `current`, `previous`, or a services
   link: the bridge refuses a helper path with a symlink in it, so that
   bridge wouldn't restart, and `current` flips after the restart anyway.
   Move a warm worker's unit to the same real file in that window, since
   the pin doesn't carry it.
5. **Apply in a window.** A unit file that still needs a daemon-reload needs
   `--allow-reload`, with `services transients --save` before it and
   `--check` after it, because the reload is host-wide even when the deploy
   isn't. Convert a transient bridge to a persistent team unit before you
   rely on the pin across reboots. Check bridge health, queue delivery, a
   watcher pass, and a restore dry run before you shorten any cadence.
6. **Move the callers.** Point the team's scripts and scheduled commands at
   `ROOT/teams/KEY/current/bin/agentctl`, one at a time. Give new agents that
   `bin` directory first through `launch_env` in `profiles.json`, with the
   same directory in the team env file so agents that already use `BASH_ENV`
   pick it up on their next tool call. Agents launched without it can't be
   changed in place, so their relaunch is a tracked item, not a surprise.
   Skills and copied probes should follow the pinned tools checkout rather
   than a stale clone.

Don't remove or repoint the global link during any of this. It goes last,
after a census proves no unit, script, timer, launch environment, cross-team
drain, or running agent needs it, and that removal is still open on #3109
team-pinned-agentctl. A shell with no team selected should eventually fail to
find `agentctl`, which is clearer than finding the wrong one, but nobody
should discover a missed caller from a dead bridge.

### Frequent pin updates

Frequent shouldn't mean ambient. Keep the bump and the deploy as separate
acts, so a bad candidate is a commit nobody deployed and a bad deploy is a
commit you can revert.

```sh
git -C ~/team/tools/agent-utils fetch origin main
candidate=$(git -C ~/team/tools/agent-utils rev-parse origin/main)
# gate "$candidate" here, under whatever validation the team requires
git -C ~/team/tools/agent-utils checkout --detach "$candidate"
git -C ~/team add tools/agent-utils
git -C ~/team commit -m "tools: pin agent-utils at $candidate"
```

A bumper may check the mirror every 30 minutes, but it should only advance
the gitlink when the candidate has landed, is fetchable from the mirror and
upstream, and has passed the team's gate. An emergency unlanded pin needs a
fetchable ref and a stated reason, or another host won't reproduce it. Commit
only the gitlink and any generated pin files, under the harness repository's
own publication rules. Changed-path tests may tell the bumper a move doesn't
affect agentctl, but the team should still converge to the exact pin on a
stated cadence, or "pinned" quietly becomes "close enough" again.

Start with a daily deploy window and a manual deploy command. Compilation
isn't the cost; bridge restarts and busy headless agents are, so a six-hour
cadence should follow a boring rollback drill rather than precede one. The
team timer runs the team's own `current`, which solves the updater paradox:
the running updater keeps the inode it started from, deploys the new
snapshot, and flips `current` for its next run. An existing `scheduled`
entry in `restore.json` is enough, with a name unique on the host because
scheduled unit names don't carry a registry key yet:

```json
{
  "name": "team-pin-example",
  "on_calendar": "*-*-* 05:30:00 America/New_York",
  "timeout_start_seconds": 7200,
  "after": ["agent-utils-mirror-feed.service"],
  "command": [
    "/home/me/.local/state/agentctl/services/teams/KEY/current/bin/agentctl",
    "--registry", "/home/me/team/.agentctl",
    "services", "team-pin",
    "--superproject", "/home/me/team",
    "--submodule", "tools/agent-utils",
    "--from", "/home/me/team/mirror/agent-utils.git",
    "--allow-uncovered", "agentctl-scheduled-team-pin-example.service",
    "--apply"
  ]
}
```

Replace `KEY` with the directory the census printed, and review the pair
`install-units --scheduled` renders before enabling anything. The timer names
its own oneshot uncovered, because that unit names the registry and agentctl
and no refresh kind should move it. Put the command in report-only form first
if you want the timer to prove its plan matches the census. Nothing here
fetches, bumps, or commits a pin, and nothing updates the superproject
checkout either: the bumper or a fast-forward step before the applier owns
that, in a dedicated deploy checkout, as the pin-proof section above says.
The applier deploys only a committed pin it can prove, and it proves the
gitlink, the marker, and the snapshot again after the build, so a bump that
lands during a long compile stops the run instead of deploying a mixture.

The pin itself must contain `team-pin` before `current` can deploy the
team. A first pin equal to an older running commit is still a sound ownership
drill, but an external binary that has the command must run that deploy, and
the team timer waits until a later pin catches up. The same limit applies to
a rollback across this command's arrival.

If the scheduled turnover still runs for other teams, it will skip this
registry and may still move the global binary. That's the intended
coexistence, provided this team's units, scripts, and agents no longer use
that binary. Retire the turnover timer, or give it `--global-binary ''`, only
when every team on the host has moved and the watch guard has learned the new
arrangement; removing the timer while its `restore.json` entry stands earns a
permanent failing finding.

### Rollback

Rollback is a pin deploy in the other direction, not a hand-edited link.
Revert the gitlink commit in the harness repository, or commit the gitlink at
the commit `previous` names, then run the same `--apply`. The deployer moves
services and their outbound helpers with the same health gates and flips
`current` last, and `previous` then holds the commit you came from.
Refresh's own `ROLLBACK.sh` in the run directory is the emergency path when
a rollback itself fails, and it restores `bridge.json` before it starts the
bridge.

Keep at least `current` and `previous`, and don't prune during a migration.
Prune already keeps both, but a snapshot cache is cheaper than discovering
that the only working bridge binary was deleted. A registry or bridge-state
migration can still stop an older binary, because rolling back restores the
binary and not the state it last saw. Copy state beside the old binary before
a deploy you may need to reverse by hand, and treat a named migration as a
reason to test the downgrade before the cadence depends on it.

## Trying it without touching real services

Use a scratch registry and throwaway units:

```sh
mkdir -m 700 -p /tmp/try/registry /tmp/try/watch
systemd-run --user --unit=try-watch --description="trial watcher" \
  -p WorkingDirectory=/tmp/try \
  /bin/sh -c "exec /path/to/old/agentctl --registry /tmp/try/registry watch-agents --state-dir /tmp/try/watch 2>>/tmp/try/watch.log"
agentctl --registry /tmp/try/registry adv ops services --root /tmp/try/root build --from ~/team/agent-utils
agentctl --registry /tmp/try/registry adv ops services --root /tmp/try/root refresh
systemctl --user stop try-watch
```
