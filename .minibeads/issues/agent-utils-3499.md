---
title: 'empty-dead-subvolume-recovery: an absent agent row standing as an empty subvolume has no sanctioned verb'
status: closed
priority: 1
issue_type: bug
assignee: wrkbox
labels:
- wrkslots
created_at: 2026-12-29T04:52:43+00:00
updated_at: 2026-12-29T04:52:43+00:00
---

# Description

A consumer's lane couldn't get a slot because an ACTIVE agent row
outlived everything it named, and no verb would finish it. The Eden
mount was gone, the recorded owner was dead, and the slot stood as
its own completely empty btrfs subvolume behind a recorded bind,
with a mirror view of the same bind beside it. `recover-absent-agent-row`
counted the subvolume as physical storage and refused. `recover
--abort-create` proves exactly this storage since #3082
abort-empty-mount, but it needs a create journal, and an ACTIVE row
hasn't got one. rmdir answers busy on the bind, and the guide
forbids a hand unmount for good reason. So the recovery command the
audit itself recommended couldn't reach the state the audit had
just described.

The fix belongs in `recover-absent-agent-row`, and that's where it
is: no new verb, and no helper. The plan names the storage step
first and writes nothing, not even a bind record for a bind a crash
kept from being recorded. With `--apply`, recovery proves this
project's image by its loop backing, this slot's subvolume, no
foreign or stacked mount, and emptiness through the descriptor
whose mount id it checked. It then re-runs the whole process,
cgroup, mount and user-service census immediately before the
unmount, because the safety pass that planned the step also
fetched remotes and can be minutes old; it re-proves the subvolume
empty, and only then does the ordinary slot removal take the bind
and its peer views down, check beneath it, and delete the
subvolume. The storage step runs before any rescue ref or
registration step, since a flat Git checkout is the slot itself,
and a crash there resumes from the journal. A review of the first
draft showed why the journal has to name the subvolume itself and
not just its kind: the ordinary removal unmounts, drops the bind
record, deletes the subvolume, and only then removes the
directory, so a crash in either window after the unmount left an
empty plain directory the mounted proof couldn't judge and the row
refused forever. The resume finishes whichever window it finds
under the same census, content in the slot or the subvolume still
refuses intact, and a different empty subvolume refuses by
identity. A peer view the crash left standing comes down before
anything is deleted, and a census refusal never withdraws that
journal (storage nobody can decide keeps it too), since no fresh
plan could reach the row again. Only the journal selects that
unmounted shape. Audit
reports the mounted shape as RECOVERABLE with this command as its
reason, in both editions, and a nonempty slot stays blocked.

Reading past the storage refusal turned up a second gap the packet
hadn't named, and the lane would have stayed stuck without it. An
absent Eden agent row had no custody path at all: recovery ran Git
branch witnesses against the Sapling backing, so the row would have
refused again one step later. A gone Eden checkout is judged in its
backing store now, which must be the directory the row's digest
names and must still know the exact recorded head, checked with
`present()` and `--hidden` so nothing autopulls and a hidden head
counts. Recovery pushes nothing for it, removes no Eden
registration, and touches no backing store, because deleting the
row orphans nothing in that store.

The journal carries the planned step and a version floor, so an
older reader refuses by version instead of archiving a row whose
storage it never judged. The archive says recovery removed the
proven empty subvolume rather than claiming the storage was
externally absent, while the event evidence keeps its existing
token so pinned readers don't break on a registry this command
touched. Rust reads the new journal shapes in full, including mixed
Eden and Git rows, and routes an empty slot to Python by name
instead of calling it physical storage. The destructive proof
stays Python-only, as it already did for the census, the salvage
and the registration removal.

What stays refused is the point. Content in the slot, a foreign or
stacked mount, a real process standing in the empty slot, content
arriving during the census, a checkout still standing beside an
empty slot, a live recorded owner, a missing backing and a backing
that doesn't know the head all refuse with the row standing and
nothing unmounted. Content beneath the bind re-establishes the bind
and deletes nothing. An Eden checkout's drafts and working copy
still aren't judged, because the mount was gone before recovery
started, and the archive records that limit rather than implying
the work was clean. A slot build cache outside the slot isn't this
command's to reclaim either, exactly as it wasn't for an ordinary
absent row.

Closed by the commit that carries this file. The fixtures fake only
the mount table and the privileged image commands, on real
directories, so the journal, census, bind record, slot removal, Git
rescue and archive all run for real; no live mount was touched, and
the consumer's slot wasn't inspected beyond the packet they sent.
That's also the limit on what's proven: a real bind's unmount, a
real Sapling backing and a real btrfs subvolume delete are the
ordinary removal's long-standing behaviour, not something these
fixtures exercised on a host.
