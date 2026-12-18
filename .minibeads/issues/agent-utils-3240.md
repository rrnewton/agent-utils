---
title: 'eden-census-mount-table: the host cap counts clones made outside wrkslots'
status: closed
priority: 1
issue_type: bug
assignee: wrkbox
labels:
- wrkslots
- eden
created_at: 2026-12-18T18:54:48+00:00
updated_at: 2026-12-18T18:54:48+00:00
closed_at: 2026-12-18T18:54:48+00:00
---

# Description

[galaxy-preview] The Eden host cap judged wrkslots' own slots rather than the host it names. Since #2313 wrkslots-eden-census-skips-owner-default-instance, the census queried only the `.eden-state` daemons wrkslots manages and counted the user's default instance as a fixed reserve of three, because agents must never invoke that instance or read its files. A host carrying a dozen checkouts cloned by hand therefore read as the reserve plus whatever slots existed, so `create --eden` admitted new slots onto a host that was already well past its cap, while a quiet host with one hand-made clone paid for three it didn't have.

The kernel already knows the answer, and reading it touches nobody's instance. The host mount table lists a FUSE checkout whatever daemon serves it, so the census can measure unmanaged clones without running eden against them or opening a single file of theirs.

# Design

- The census unions two sources. The host mount table supplies every mounted FUSE checkout, with bind and peer copies grouped by superblock device so one checkout counts once however many paths show it, stacked mounts kept apart, and a subdirectory bind counting only when the checkout itself is gone from under it. Managed slot daemons still earn their place beside it, because an NFS-protocol slot carries no Eden marker in the table and a configured-but-unmounted slot shows nowhere in it.
- A managed mount joins its table row with only its parent resolved. The kernel names a mount by its real path and a daemon lists the path it was given, which differ behind a symlinked home, so a lexical join would count every such slot twice. Resolving the mount point itself isn't an option, since that stats a FUSE root that can hang on a wedged daemon.
- Storage still decides outer against in-image: a managed state dir inside an image root puts the checkout in the image wherever it mounts, and without one every alias must lie in the image, so binding a hand-made outer checkout into an image root can't exempt it. The old path-only partition, which resolved mounts and now has no caller, goes away rather than staying as a second answer.
- The census fails closed when a managed daemon can't be queried, when the host table can't be read, and inside a slot's box, whose private namespace would undercount by construction. A coordinator box reads the table in the host namespace through the user manager, fresh, and that fresh read leaves no cache behind: a daemon mounts outside slotimage's own operations, so a table kept from before a clone would make the NFS protocol check and the rollback verification after it answer from a table the clone isn't in.
- Breaking, and named as such in the changelog: the `eden` status object drops `default_instance_reserve`, and a cap that was sized around the reserve now judges the measured host, so hosts may need `eden_host_cap` raised or lowered to what they actually mean. wrkslotsd doesn't mirror the census, so Python carries it, with the configuration documentation kept word for word in both editions.

# Acceptance Criteria

- [x] Hand-made clones with no managed checkout at all hold the cap, and the create refuses before it clones anything, writes a journal or records a row.
- [x] The default instance is never invoked: the guarded test runner fails any eden call naming it, and its checkouts arrive from the table alone.
- [x] Bind copies, stacked mounts, a subdirectory bind beside and without its checkout, an image bind of an outer checkout, an NFS slot, an unmounted managed checkout, and a slot behind a symlinked mount root each count the way the design says.
- [x] An unreadable table and a slot box both refuse a create, while status and doctor report the error in the `eden` object instead of inventing a count.
- [x] A fresh census table doesn't answer the checks that run after a clone.

# Notes

Two blind spots stay, by design, and the guide says so in words. An unmanaged checkout that's unmounted, as everything is right after a reboot, stays invisible until its daemon remounts it, and an unmanaged NFS checkout stays invisible while it's mounted, because its table row carries no Eden marker to tell it from any other NFS mount. Seeing either would mean reading that instance's files or guessing at another tool's mount, and neither is wrkslots' to do. A mount point that's itself a symlink also counts twice, which refuses early rather than admitting late, and the cap still has no host-wide lock, so two projects creating at the same moment can both pass a census taken before either clone lands; that race predates this change and isn't closed by it.

Hermetic tests and a read-only probe of a busy host's mount table are the evidence here; no live Eden slot was created against that host, and the gate ledger carries the broad validation for the assembled commit. I picked 3240 after checking issue files across every local ref and slot working tree, plus branch names and commit subjects: the 3200s run to 3239 and 3300-3349 is a reserved bookkeeping block, so 3240 was the next free number outside it.
