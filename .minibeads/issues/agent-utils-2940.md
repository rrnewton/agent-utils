---
title: 'scratch-ttl-reservations: agent scratch as TTL reservations, one subvolume per reservation'
status: open
priority: 2
issue_type: task
created_at: 2026-12-08T17:25:53+00:00
updated_at: 2026-12-08T17:25:53+00:00
---

# Description

Agent scratch should behave like a temporary directory with lifetimes. Today it grows by accumulation: nobody can tell what a directory is for, who owns it, or when it may be deleted, so disk bound work becomes a manual audit and stale caches are indistinguishable from evidence.

Design to record. Each temporary reservation is a btrfs subvolume inside the scratch image, created only through one agent-utils command. The command requires a purpose, the owning agent, the lane, a time to live, and a one-paragraph README. That metadata is a file in the subvolume, so a reservation explains itself to a later reader. Each subvolume gets a qgroup quota. The image root is not writable except through that command, so there is no side door. A reaper warns the owner before the deadline, then deletes expired subvolumes.

Open design points for the implementer: the command surface (create, list, renew, release), the quota and TTL defaults and maxima, how the warning reaches the owner, what happens when the reaper cannot read metadata, and the migration for existing scratch. An unreadable or unowned reservation must be reported, never silently deleted or silently kept forever.

# Acceptance Criteria

- No reservation exists except through the one command, with purpose, owning agent, lane, TTL and README present.
- The image root refuses ordinary writes; a test proves the side door is shut.
- A reservation over its qgroup quota is bounded, and a test proves it.
- The reaper warns before expiry and deletes only expired subvolumes, with a test using an injected clock and no wall-clock sensitivity.
- Listing shows purpose, owner, lane, age, TTL, quota and bytes, so an audit needs no directory archaeology.
