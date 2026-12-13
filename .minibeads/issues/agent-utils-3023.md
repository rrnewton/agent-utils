---
title: 'services-transients-fail-closed: a reload check never calls unreadable cgroup evidence ended'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T15:43:45+00:00
updated_at: 2026-12-13T15:43:45+00:00
closed_at: 2026-12-13T15:43:45+00:00
---

# Description

[spacecraft-preview] `agentctl services transients --check` is the check
an operator runs around the one reload that cannot be avoided, and its
exit status means that no live transient unit was lost by the reload.
#2441 agentctl-services-refresh-reload-safe built it because a reload
had made systemd report a live scope as dead and blinded a
stop-by-name meter. The named failure was caught. Everything that made
the second view unreadable was read as the work having finished, in
`rs/agentctl/src/services/transients.rs`.

The verdict opened with `populated != Some(true)`, so `Some(false)` and
`None` took the same ended branch before systemd's current view was
looked at at all. `populated` was `None` whenever `cgroup.events`
could not be read or had no `populated` line, because the host read
answers `None` for missing and unreadable alike and no other evidence
was kept. A directory still there with `cgroup.events` missing,
unreadable or torn was ended with exit 0, whatever systemd said. A
recorded directory gone under the root the check was given, while
systemd still reported the unit active in that cgroup (a different
cgroup namespace, a `--cgroup-root` that is not the mount the record
was taken under, a cgroup removed under a live name), was ended too:
the two views disagreed in exactly the way the check exists to
compare, and it believed the absent one. A live unit whose record
named no control group read no kernel view and was ended, and
`populated 2` or `populated banana` parsed as `Some(false)`, so a
malformed file was positive evidence of no processes. A non-regular
file was worse than unreadable: production opened the path with no
`O_NONBLOCK`, so a FIFO where `cgroup.events` belongs under a wrong
or planted root blocked the check for ever.

Kept did not require the accounting to have read. The CPU comparison
lost a unit only when the record had a `usage_usec` and the check had
none, or a lower one, so a record whose `cpu.stat` did not read at
save time was kept whether the check read accounting or not, printing
`cpu usage ? -> ? usec`. That is the meter the check protects: if the
accounting never read, or cannot be compared, exit 0 has not shown it
survived.

A unit that was not live could be lost by a reload it never met.
`collect` records every loaded transient, failed and inactive ones
included, and the verdict never read the record's own state except
its CPU count. A dead name since reused by a populated cgroup systemd
called inactive was LOST although nothing live was there to lose, and
one reused by an active unit could read kept. Without a was-live
gate, every stale failed scope with a directory left behind would
also fail the operator's window once unreadable evidence loses a
unit.

The record and the cgroup path were read loosely. The directory was
built by trimming leading slashes and joining the rest, so `/../..`,
`/a/../../b` or `a/b` escaped or ignored the root the operator named,
and `/` joined the root itself, whose files are the whole machine's.
`load` was an unbounded read: a FIFO record blocked for ever and a
huge one was read whole. A string `populated`, a negative or
fractional `cpu_usage_usec` and a missing field all read as `None`,
`main_pid` truncated through `as u32` (4294967297 reported process
1), an empty unit name was accepted, and a duplicated unit was
counted twice.

# Design

Change only `rs/agentctl/src/services/transients.rs`, plus this issue,
the changelog and the version copies. No new flag, config, protocol,
persisted field, schema, directory, verdict name, or systemd call. No
guide change in this slice: the services guide already defines kept
as a cgroup that still has processes with CPU accounting that still
reads, not lower, and ended as a cgroup that has no processes now, so
unreadable evidence is neither. The LOST enumeration there and in the
CLI help should gain the unreadable case when those files are free,
named in the residuals rather than hidden. There is no Python edition
and no harness support moves.

- Presence, separately from contents. A private `CgroupPresence` is
  `NoPath` for no valid recorded path, `Gone` when `fs::metadata` on
  the directory says not found, `Present` when it is a directory, and
  `Unreadable` for anything else. Direct `fs` here is the module's
  existing habit, since `save` and `load` are direct, the root is a
  local path, and every host fake reads the real filesystem. `check`
  reads the cgroup files first and takes presence after, so a unit
  that finishes during the read is gone rather than present but
  unreadable. `collect` needs no presence.
- Exact `populated`. The parse is split out: a `populated` line whose
  value is `0` or `1`, nothing else; no line or another value is
  `None`. A cgroup file is read through the host only when
  `fs::metadata` says regular file, so a FIFO, device or directory
  where an accounting file belongs is unreadable evidence, never a
  hang. A swap for a FIFO between that look and the host's open can
  still block, because the host read has no `O_NONBLOCK`.
- The verdict, in this order, keeping the three verdict names and
  every existing detail sentence it can. Not live in the record (no
  alive state then, not populated then) is ended, "it was not live
  when the record was taken", so a failed unit with processes
  lingering is still protected and an activating one with no
  processes yet is too. `populated` false is ended in today's
  sentence. No `populated` evidence is lost when the directory is
  present ("its cgroup is still there, but cgroup.events cannot be
  read"), unreadable ("its cgroup cannot be examined"), or unnamed
  ("the record names no cgroup for a unit that was live"), and lost
  when it is gone only while systemd still reports an alive state,
  with the real states named. Gone with the unit absent, inactive,
  failed or deactivating is ended, because systemd removes a
  finished transient's cgroup. A populated cgroup keeps today's
  absent, not-alive and changed-cgroup losses, then accounting: no
  `usage_usec` in the record is lost because its accounting cannot be
  compared, and none now or a lower count keep today's sentences.
  Kept therefore always prints two real counts. `processes` and
  `memory.current` are not in the guide's kept definition and are not
  gated in this slice.
- A control group is a path systemd could write. One predicate sits
  behind the directory and `load`: empty, or a leading `/`, at least
  one component, and every component non-empty and neither `.` nor
  `..`, with no NUL. Backslashes stay, because systemd escapes unit
  names with them. An invalid non-empty path in a record is a load
  error naming the unit; from `collect` it simply reads no cgroup,
  as an empty one does.
- The record is one bounded regular file. It is opened with
  `O_NONBLOCK`, a regular file is required through the descriptor (a
  symlink to a regular record stays allowed, because this is an
  operator's file, not private state), over 32 MiB is refused by
  name before reading, and the read is `take(cap + 1)` with the cap
  refused again. A typical pretty-printed row is about 380 bytes, so
  the cap is roughly 88,000 transient units. Schema, the units list
  and unknown fields keep today's reading, so a newer record still
  loads. A unit name must be non-empty and unique; a field that is
  present and not null must have the type the tool writes
  (`populated` a boolean, the counts unsigned, `main_pid` within
  `u32`, `processes` within `usize`), refused with the unit and field
  named. Missing and null stay `None`, and 0 for `main_pid`: a live
  unit with no recorded accounting is then lost by the verdict, which
  says more than a parse error would.

# Acceptance Criteria

- Module tests in `transients.rs`, because unmerged branches touch
  the services test file and the CLI. Most are a pure verdict table
  over a small fixture plus real scratch directories for presence,
  path, parse and load; one fake host (the unit fields it is given,
  real file reads, the rest empty or an error) drives `check` and
  `collect` whole for the wiring and the exit status. Scratch
  directories are unique per test and removed after.
- Verdicts: active then with the directory present and no
  `cgroup.events` evidence is lost whatever systemd says now; a
  directory that cannot be examined is lost; active or activating
  now with the directory gone is lost with the states named; absent,
  inactive, failed and deactivating with the directory gone are
  ended; empty is ended; no recorded cgroup for a live unit is lost;
  a failed, unpopulated or unread record is ended even with a
  directory present and unreadable or a name since reused, while a
  failed record that was populated and still is stays lost and an
  activating one with no processes yet is protected; populated with
  no recorded `usage_usec` is lost whether or not one reads now;
  accounting gone and lower stay lost; absent, not-alive and
  changed-cgroup losses stay; the kept control still reads kept with
  both counts, an unchanged count included.
- Presence and paths: missing, a regular file where the directory
  belongs, and a directory; `/`, `/../x`, `/a/../../b`, `/a//b`,
  `/a/./b`, `/a/`, `a/b`, an empty path and a NUL read no cgroup,
  while a systemd scope path with a backslash escape does, and
  `collect` reads nothing outside the root or at the root itself.
  `populated` 0, 1, 2, a word, a trailing word, and no line.
- Whole run: the kept control; a saved active scope whose directory
  remains but whose `cgroup.events` is removed checks LOST with exit
  1 and the reason in text and JSON; a FIFO `cgroup.events` and a
  FIFO `cpu.stat` are lost without hanging; the directory removed
  while systemd lists it active is lost, and with systemd listing
  nothing is ended with exit 0.
- Record: a FIFO and a directory refused, a sparse file one byte
  over the cap refused by name, a symlink to a regular record loaded,
  a duplicated unit, an empty name, a string `populated`, negative
  and fractional counts, a `main_pid` over `u32`, an escaping and a
  relative control group, and a non-string state each refused with
  the unit or field named; null and missing counts and unknown
  fields still load, and a record `save` wrote reads back equal.
- The two existing services tests should not move: their saved units
  are active with accounting, the finished one is empty in a
  directory that exists, the unaccounted one was already lost, and
  their paths and record are the tool's own. If one moves, that is a
  finding, not a reason to weaken a verdict.

# Notes

[spacecraft-preview] Resolution: `CgroupPresence` and
`cgroup_presence` ask whether the directory is there separately from
its contents, `parse_populated` reads exactly `0` or `1`,
`read_cgroup` reads only regular files through the host,
`control_group_is_valid` is the one path predicate, the verdict gates
on was-live and then loses unreadable evidence and uncompared
accounting, and `load` is one bounded regular file with typed,
unique units, all in `rs/agentctl/src/services/transients.rs`;
agentctl 0.3.9 in every copy. No guide or harness-matrix change,
because the guide's kept and ended definitions already leave
unreadable evidence neither and no harness support moves. The guide
and CLI LOST enumerations still do not name the unreadable case, a
cgroup gone under a live name, an unnamed cgroup, accounting that
did not read at save time, the not-live ended case, or the bounded
record. That wording, in files unmerged branches touch, is the
following slice's with the recorded root below. Every new loss and
refusal names itself in the report or error meanwhile.

Residuals, named rather than hidden. A wrong root that exists, or
another cgroup namespace, is only caught while systemd still reports
the unit alive or a directory of that name is there to be unreadable.
An absent or inactive unit whose recorded directory is gone under
the given root is indistinguishable from finished work, which is the
normal case. The record does not name the root it was taken under,
and adding that field plus the comparison wants the CLI, held several
times over.

Identity does not grow. `MainPID` is recorded and never compared, and
no invocation id is recorded, so a transient service restarted or
recreated in the window under the same name and cgroup path, whose
new `usage_usec` has already passed the old one, still reads kept. A
deactivating unit with processes is still lost, an active
`RemainAfterExit` service with none is still ended, and a name reused
since the record is not listed as started since, because `new_units`
compares names alone. Each wants a verdict decision and the guide,
not a silent change here.

Neither view is atomic. A unit can end or start between the
`systemctl` listing, its `show` batch and its cgroup files, and a
cgroup can be removed and recreated between the kernel read and the
presence look; the order above only makes the common finish read
ended. The host read still truncates at 4 MiB without saying so, so
`processes` undercounts a cgroup with more processes than that, and
it has no `O_NONBLOCK` for a file swapped for a FIFO between the
regular-file look and the open. `systemctl` output itself is
unbounded and untimed in the host code.

`save` still leaves a partial file when the write or sync fails,
which the next save then refuses as existing, and it does not sync
the parent directory. Duplicate JSON keys are last-wins, a duplicated
current unit is last-wins by name, `taken_at` is not judged, and
`processes` and `memory.current` remain report fields no verdict
reads.

Evidence is recorded in the commit that closes this issue.
