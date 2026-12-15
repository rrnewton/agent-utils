---
title: 'bridge-herdr-path: pin Herdr in bridge units and stop permanent configuration restart loops'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- chat
- watch
created_at: 2026-12-15T12:23:17-08:00
updated_at: 2026-12-15T12:23:17-08:00
closed_at: 2026-12-15T12:23:17-08:00
---

# Description

[pluto_preview_int] `agentctl install-units --bridge NAME` wrote a
persistent chat bridge unit that named no Herdr binary. The bridge
therefore searched the systemd user manager's `PATH` for the bare word
`herdr`, and that path need not contain a home or team directory. One
live bridge reached 332 restarts that way, and an unknown configured
agent looped in the same class. Every sibling Herdr unit already pinned
an absolute `--herdr-bin`, the installer resolved one before it rendered
anything, and the bridge renderer dropped the value. The help and the
user guide already promised absolute paths, so the template broke its
own documented contract.

Pinning the path fixes new units, but it does not stop the loop class. A
missing binary, a bad pin, and an unknown configured target all exited
1 at startup, `Restart=on-failure` retried them, and watch unit repair
cleared the start limit and started a configured unit again on every
pass. Refresh could not heal a deployed unit either, because it
preserves the effective command by contract and skips a unit that is
not active.

No existing issue covered this defect. The number was the next free
below 3200 when it was checked across refs, their issue trees and the
live worktrees, with a sibling lane's uncommitted #3093
foreign-marker-miss counted as taken and the reserved higher block left
alone. The base is `origin/main` `9ad7dcd8c`. This record names no
deployment place, person, agent or message.

# Design

1. The bridge unit renders the installer's resolved Herdr path as
   `--registry @REGISTRY@ --herdr-bin @HERDR@`, through the same
   `unit_path` validation as every other template. The registry stays
   the second word, which is the only direct shape the other-registry
   guard proves. The shared installer resolution rule does not change,
   so a bridge never pairs with a different Herdr than the server,
   restore and watch beside it.
2. Permanent startup configuration failures exit 78, by type rather
   than by error text. The resolver gains
   `AdapterErrorKind::ExecutableMissing`, the record loader gains
   `AgentError::UnknownAgent` for a record directory still absent once
   its registry and `agents/` directory have both listed, and one
   mapper in `chat_service.rs` wraps only the startup checks that
   already run, and the pane check joins them before the outbound
   transports and the plugin preflight, so a later refusal never masks
   a permanent failure. A waiting rebind and repoint apply first. Both
   types need proof, not merely a failed look. The resolver separates
   `NotFound` from every other inspection error and asks the kernel
   whether this caller may execute a regular file, because a sealed
   ancestor, a link loop or a mount that has not answered proves
   nothing, while a mode bit only says somebody may execute it. Alias
   resolution asks the record loader rather than `exists()`, so a
   target renamed with an alias and later removed keeps the unknown
   type under its alias remedy, while an uninspectable registry, an
   expired alias and a replaced generation stay ordinary. A down
   server, a timeout, a gone pane, a corrupt record, a pending rename
   and a registry that cannot prove the record absent stay exit 1,
   because boot recovery can heal them: `NotFound` for the record also
   answers when the registry or `agents/` is what is absent or cannot
   be read, which is how a mount that is not up yet looks, and a bridge
   that exited 78 there would stay stopped after the mount arrived. A
   directory holding a queue but no `agent.json` stays exit 1 by a
   conscious decision, not an oversight. A queue a delivery recreated
   after the agent was archived looks exactly like a creation or
   restore that has written its directory and not yet its record, so an
   abandoned queue does keep restarting until someone removes it or
   registers the agent again; that is the price of not stranding the
   recoverable case, and "unknown configured target" does not cover it.
   A running bridge keeps retrying a vanished binary in process, so a
   swap during an upgrade does not strand it, and a headless or cloud
   target gains no new hard Herdr requirement.
3. The generated bridge unit and the drop-in that orders a hand-made
   unit after Herdr both carry `RestartPreventExitStatus=78`. Boot
   restore still tries each configured unit once, because a reboot is
   when a mount, a binary or a record may have returned.
4. Every start a watch pass can make honours a 78 failure. A failed
   service with `ExecMainStatus=78` under either `Result=exit-code` or
   `Result=start-limit-hit` gets a failing finding with the manual
   remedy, and the pass runs no `reset-failed` and no `start` for it.
   The second result is the state the incident actually reaches: a
   unit that has not gained the restart policy hits its start limit
   within about a minute, and a real user manager confirmed that
   systemd keeps the main process's last status there. A
   schedule-broken timer gets neither its restart, which a
   `Persistent=true` catch-up can turn into a service start, nor the
   direct start after a schedule still broken, and no cooldown is
   spent; the herdr duty does not start its own unit either, though no
   pin gates that start. A stale timer needs no query, since a failed
   service is reported rather than called stale. Properties are read
   before the fresh pin read, since the query can sleep and no query
   may sit between a pin and the mutation it gates, while the pin still
   decides first. A query that cannot answer repairs nothing, and a
   timer is never asked for a main-process status of its own.
5. A bridge install warns when the destination holds a services
   drop-in that shadows the base command, on a dry run too and beside a
   refusal. The report names the one-line drop-in edit, because a fixed
   base alone leaves a refreshed bridge running its old command, and it
   claims nothing about what the run wrote, since a dry run and a
   refusal reinstalled nothing. A bare `ExecStart=` reset gets its own
   wording, because that unit has no command rather than an old one. A
   drop-in that cannot be read is named unchecked, and only the
   destination is looked in.
6. The manual and transient examples, the `chat run` exit-status help,
   the watch and install help, and the unit documentation move in the
   same change.

Refresh and turnover keep preserving the effective command and invent
no Herdr path. A deployed refreshed bridge migrates by inserting
`--herdr-bin` into its services drop-in, then reloading and restarting
it deliberately. Removing that drop-in is not the remedy, because it
would drop the services link and the plugin home. The headless wrapper,
restore-teams and reply reminders keep their own bare-name shapes here,
since each has a different failure shape and a different right answer.

The Rust edition owns `install-units`, `watch` and this `chat run`. The
Python edition refuses the first two, so only its version copy and the
shared guide move.

# Acceptance Criteria

- A generated bridge unit names the absolute Herdr path the installer
  resolved, an unrenderable Herdr path refuses, a percent sign escapes,
  and both bridge templates carry `RestartPreventExitStatus=78`.
- `chat run` exits 78 when its interactive target needs a Herdr binary
  proved absent or not executable by this user, and when its configured
  target's record directory is absent under a registry that lists, a
  dead alias included. It exits 1 when the server is down, the pane is
  gone, the record is corrupt, the binary or registry cannot be
  inspected, the registry or its `agents/` directory is absent or cannot
  be read, or a queue stands where no record has landed yet. Headless
  and cloud targets start without Herdr.
- A binary that vanishes while the bridge runs still retries in
  process with backoff, while the next startup exits 78.
- No watch start resets or starts a service that failed with 78, under
  `Result=exit-code` or `Result=start-limit-hit`: unit repair, a
  schedule-broken timer and the herdr duty all report it as failing with
  the remedy, and a timer spends no cooldown. The watch still repairs a
  service that failed with 1 under either result, a signalled one, an
  inactive one and a configured timer.
- A bridge installed with `--herdr-bin` keeps the flag through a
  unit-file refresh, a transient replay and the refresh health check.
  A bridge without the flag keeps lacking it.
- Reinstalling over a shadowing services drop-in warns and names the
  migration, without refusing to write the fixed base.
- Help and guide text describe exit 78, the manual reset after a fix,
  and the drop-in migration. No example runs a bridge under systemd
  without an absolute `--herdr-bin`.

# Notes

[pluto_preview_int] Delivered in agentctl 0.23.0 (next48 assembly renumbered the lane from 0.19.0). The minor bump is for
the new public error variants and the changed exit status, and it also
keeps clear of a sibling lane's patch bump. A cold review then found the
three cases the design above now covers in full: the start limit an
unmigrated unit actually reaches, a binary nobody could inspect, and a
configured target reached through a dead alias. It also caught the timer
and herdr starts beside unit repair, the warning's claim about a run
that wrote nothing, and the queue-only line, which is recorded as a
decision above rather than left for readers to assume.

The retained status was checked against a real user manager rather than
assumed. A transient unit exiting 78 under a start limit reported
`Result=start-limit-hit` with `ExecMainStatus=78`, after which the probe
was stopped and reset; no deployed unit was inspected, started or
reloaded. On a clear gate the focused Rust tests passed, as did the wider
watch, alias and units sets and clippy with warnings denied. Coverage now
runs the whole bridge for a missing binary, a sealed one, a dead alias, a
queue with no record, an absent registry and both headless and cloud
targets, and it takes a vanished binary through the real owner loop
rather than its predicate alone. Issue parsing still fails only on a
pre-existing file this change does not touch. A deployed bridge still
needs its one deliberate migration step above.
