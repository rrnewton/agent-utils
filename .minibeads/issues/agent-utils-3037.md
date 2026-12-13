---
title: 'farmd-host-orphan-custody: an ungoverned host tree is reaped by the successor from a recorded proven group'
status: closed
priority: 1
issue_type: bug
labels:
- farmd
created_at: 2026-12-13T19:13:22+00:00
updated_at: 2026-12-13T19:13:22+00:00
closed_at: 2026-12-13T19:13:22+00:00
---

# Description

[spacecraft-preview] An ungoverned host attempt on the reference worker
had no custody past its worker. The worker spawned the `__exec`
trampoline in its own process group with a parent-death signal, and
the trampoline `exec`d argv[0], so the signal bound the leader alone.
A parent-death signal is per-process and `fork` clears it: any
payload whose argv[0] forks — a shell `-c`, a launcher or wrapper,
`make`, `cargo`, anything with a child — orphaned its tree when the
worker was killed, still in the proven group, with the pgid only in
the dead worker's memory. No host record was ever written, so a
successor on the same state directory had nothing to reap from, where
a recorded container and a governed scope both did. The user guide
understated this as a `setsid` gap; no `setsid` was involved, and only
a single-process payload that never forked died with the worker. A
worker dying between the fork and the parent-death signal being set
orphaned even the leader. Parent issue #3008 job-farm-prototype.

# Design

Successor custody from a recorded group, with identity proof, in
`rs/farmd/src/host_custody.rs` — the shape recorded containers and a
governed scope already have, so ungoverned host gets the same
guarantee as the other two paths.

- Only an ungoverned host attempt gets a record: one custody per
  attempt, a governed job's cgroup or a container's record otherwise,
  and the trampoline refuses `--custody` beside a job cgroup and
  clears any inherited token when it writes no record.
- `__exec` writes `attempts/<attempt>/host-group.json` itself, after
  verifying it is its own group and before the payload exists, fsynced
  by `atomic_write`: version, boot id, pgid, the leader's
  `/proc/self/stat` start ticks, and a 128-bit random token generated
  there, in no argv, exported over any inherited value as
  `FARMD_HOST_CUSTODY`. A record it cannot write means the payload
  never runs, so no unrecorded payload can exist, the fork window
  included. Recording in the worker after spawn would have left one.
- A pgid plus dead leader ticks is not proof, so a populated group is
  signalled only when the leader is present with matching ticks (a
  zombie leader still carries them) or a live member's
  `/proc/<pid>/environ` carries the whole token entry, re-read so the
  token binds to that incarnation; one token member proves the group,
  in-group members that scrubbed their environment included. The
  successor settles every record before claiming, beside the recorded
  containers and before retention: another boot's, an empty or
  zombie-only group (an empty scan the kernel still finds a group for
  is unseen members, not absence), and a leader present with other
  ticks are deleted without signalling anything. A proven group takes
  `SIGKILL` until no non-zombie member remains, bounded at ten
  seconds, each re-kill earned by fresh proof or a live incarnation
  from the last scan. A corrupt, non-regular, oversize, ambiguous
  (leader dead, no token; or a token under a mismatched leader), or
  unkillable record refuses the start as `host-custody-unproven` by
  name, unsignalled and retained; the other records still reap first.
- The live worker marks custody unproven before the spawn and deletes
  the record only once the group is proven gone — natural exit
  (`ESRCH`, another error is not absence, or the remaining group
  stopped), cancel, timeout, and fencing alike. An unproven stop or a
  deletion that fails retains the record and holds the slot and
  resources, panic included, and retention never prunes a
  `host-group.json` attempt.
- The guide (and its embedded copy) and the doctor host line say the
  corrected claim: custody is the recorded proven group reaped by the
  successor.

Cold security check. The token is an identifier, not a credential: it
grants nothing, is generated in the trampoline, appears in no argv,
and lives in a 0600 record under the 0700 state root and in the
payload environment, where `/proc/<pid>/environ` is exposed by the
kernel only to the same uid — an unreadable member proves nothing.
This is the trusted host profile's accident boundary, which the doctor
text already names, not a defence against the payload, which runs as
the worker's uid and could scrub, copy, or forge its own record either
way. Proof-then-`kill(-pgid)` keeps an inherent instant between the
scan and the signal, which no group handle closes; the re-kills are
re-earned rather than blind, and a stale record alone never signals.
One worker owns a state directory, as recorded containers already
assumed: a second live worker on the same directory would reap a live
job here exactly as it would a container, and a state-directory lock
stays a separate issue.

Named gaps, deliberately not this fix. `setsid` descendants leave the
recorded group and survive it (a token scan could kill token-bearing
escapees individually, but that expands the claim without proving the
scrubbed case); the tree keeps running through the no-successor
window, and a retry claimed by a different worker first duplicates it,
true of recorded containers today too. If that window is ever ruled
unacceptable, a supervisor that stays in `__exec` plus this record is
the follow-up — the record is not wasted, because `SIGKILL` of the
supervisor would orphan without it. The HTCondor execute wrapper has
no successor on a state directory and is unchanged, as are governed
and container custody.

# Acceptance Criteria

Unit records over real process groups: `/proc` stat with spaces and
parentheses in comm; corrupt, wrong-version, pgid-1, short-token, and
fifo records refuse by name and stay; empty and zombie-only groups are
gone; another boot and a reused leader are deleted unsignalled and a
contradictory token is retained unsignalled; leader ticks prove a
group no token survives in; one token proves an orphan and its
scrubbed member; an ambiguous orphan refuses without signalling; a
record goes only on proven-gone, a failed deletion unproven. Worker
retention keeps the oldest host and container records behind more
finished attempts than it keeps. Acceptance, real server and workers:
a portable forking shell payload, the worker `SIGKILL`ed, the leader
dead and the orphan alive with the record left, a vetoed successor on
the same state directory reaping it before any retry is claimed, the
retry reporting it dead and normal completion leaving no record, an
inherited token overwritten and the token in no argv; and the
trampoline refusing a cgroup beside custody and a record it cannot
write, the payload never run.
