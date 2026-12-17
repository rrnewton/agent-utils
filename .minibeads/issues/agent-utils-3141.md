---
title: 'wrkslots-validate-owner-cgroup: a moved owner can still prove its validate slot'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-17T00:47:00Z
updated_at: 2026-12-17T00:47:00Z
---

# Description

A live owner already has a direct way to remove its own completed
validate slot, and the guide doesn't quite spell it out. The owner
runs:

```sh
wrkslots remove SLOT --validate-complete \
  --coordinator-pid <live-current-coordinator-pid> \
  --owner-pid <recorded-owner-pid-in-the-invoking-ancestry> \
  --expected-generation N
```

`--coordinator-pid` isn't optional, and the coordinator it names
must still be live. What `--owner-pid` changes is the ancestry
requirement: the owner proves itself from the invoking lineage,
while the coordinator is recorded by identity and rechecked under
the locks. A caller that drops `--owner-pid` gets the ordinary
coordinator-ancestry refusal, so a wrapper in front of `remove`
has to forward the flag rather than rebuild the command without it.

One product case doesn't work, though. Liveness treats a process
that moved between cgroups as the same live generation, because a
move doesn't end a process. Validate removal compares the whole
recorded identity instead, cgroup path included, so the exact
owner calling from its own lineage is told it isn't the assigned
owner. Transfer won't repair the row either, since it only
replaces an owner that's provably dead. The same comparison sits
in the absent-row route and in recovery of an interrupted removal,
so all three strand a slot whose owner wrkslots can prove.

# Design

Validate-slot owner authority compares the process generation:
pid, start ticks, boot id, and host id. That's the identity
liveness already uses, and it leaves every proof around it alone.
The caller still shows the owner in its ancestry, or a dispatcher
still presents a live pipe writer descended from the owner.
Census, salvage, generation, hold, and live-use checks don't
change.

Agent slots keep exact identity equality. Their owner-consented
and released routes carry different evidence, and this fix doesn't
need to widen them.

# Acceptance Criteria

- A live validate owner that only moved cgroups removes its
  present slot, retires its absent row, and resumes an interrupted
  removal.
- A reused pid, a different owner, and an owner named from outside
  its lineage still refuse before anything is deleted.
- An agent slot's owner comparison stays exact.
- The guide gives the exact direct command, including the required
  live coordinator pid.

# Notes

The reported shape works on main today when both flags reach
wrkslots. This issue covers the cgroup-move case the audit found
beside it, plus the guide wording that invites a no-coordinator
reading.
