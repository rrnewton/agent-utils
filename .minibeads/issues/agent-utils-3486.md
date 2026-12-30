---
title: 'exported-outputs: a slot dies only after its declared outputs leave through one bounded channel'
status: open
priority: 1
issue_type: feature
labels:
- minibeads
- disk
- lifecycle
created_at: 2026-12-28T13:43:00+00:00
updated_at: 2026-12-29T16:00:00+00:00
---

# Description

[galaxy-preview] Everything in a slot used to die with the slot unless
somebody remembered to copy it out first, and what did get copied landed
wherever the lane invented. This work gives declared outputs one bounded
channel in minibeads, keyed to the typed assignment from #3402
suite10-typed-assignments: a dispatch declares what it'll leave by name, kind
and slot-relative path, the export door collects only that, and the receipt
says what read back, what refused and why. Teardown becomes one decision
rather than an audit. Slice 1 ships the channel in the `ext/minibeads` pin;
no teardown calls it yet, and that's the main reason this issue stays open.

## Slice 1, as it stands

`mb assignment export`, `export-status`, `export-operations`, `cite-output`,
`prune-outputs` and `raise-outputs-lane-bound` are the surface. Coordination
text goes to a per-project output tree under the harness's
`ignored/experiments/`, outside slots and scratch, in a subdirectory for its
assignment, while small tracked text refuses by name because it belongs in
`ai_docs`. Cold storage is Manifold under a bucket and prefix the store has
to name, with no default for either; a project without a bucket keeps large
evidence and rescue bundles local only under quota and the receipt says so.
No real Manifold client ships here, so a configured bucket refuses its cold
objects as `manifold-client-unavailable` instead of landing them locally, and
the client interface carries a fake in tests.

Every object that lands reads back before it counts as exported, and its
receipt carries the assignment, hash, size, destination and expiry, with
provenance in typed history. Lane, aggregate and salvage quotas refuse by
name before a byte moves, expired bytes count until a prune proves them
gone, and only a declared coordinator raises a lane's bound, in history and
without moving the aggregate. There's no lost answer, because a call on a
vanished node returns nothing: `export-status --op OP` says what the channel
holds afterwards, and `export-operations ID` lists every framed attempt from
one locked snapshot, so reconciliation doesn't probe ids forward and report a
floor.

An export id covers one attempt, unlike the rest of the store, since the slot
and its destinations can change between calls. A reused id refuses as spent,
and the next attempt takes a fresh id and re-reads everything rather than
carrying a proof over. A required rescue is present as a v2 or v3 git bundle
the reaper made and verified, charged to salvage quota, or proven empty by a
record that names a remote branch, zero unpushed refs and stash entries, and
a clean tree inside that attempt's deadline. Anything standing in the slot
at the bundle's path — a symlink, a directory, bytes nobody can read, a
malformed header — counts as a rescue that stands, so a clean proof can't
settle it. Only a fresh receipt authorizes teardown: `export-status` and the
listing carry no teardown licence at all, because a reading says what the
channel holds for an attempt that may no longer describe the slot, and
attempts can disagree.

## What remains

The remainders are real and none of them hides behind slice 1 landing. No
teardown or reaper calls the channel, so nothing yet deletes a slot on a
receipt's say-so. The receipt and the readings don't carry the rescue
requirement, and `--rescue-required` stays opt-in, so a reader can't see an
omission the frame already knows about. The door bounds a clean proof inside
the caller's own timeline without bounding the timeline, which means the
gate that eventually calls this has to cap budgets from its own
configuration. Quota judges everything prepared, including bytes whose
destination is unreachable, so coordination doesn't always land the way the
README once promised. The lane key is still the caller-chosen owner string
until the admission ledger from #3485 backed-production-admission agrees its
shape. Prepare reads non-text files whole before judging quota, a listing
rereads what it calls held once per operation under one lock, prune counts
citations only from live views, and there's no typed `survives_node`. A spent
id also keeps two spellings — a refused receipt for a matching fingerprint
and a generic error for a changed one, where the help promises one — and the
test fake's half-upload case deletes before it puts, which no real client
may copy.

# Acceptance Criteria

- [x] Slice 1 stands in the minibeads pin this stack carries: declared outputs only, read-back before exported, quotas that refuse by name, one attempt per id, rescue present or proven empty, and a listing for reconciliation.
- [x] A reading can't authorize teardown, and a standing bundle of any shape blocks a clean-rescue proof.
- [ ] A teardown consumer deletes a slot only on a fresh exported receipt, and the gate caps proof budgets from its own configuration.
- [ ] The rescue requirement rides in the receipt and the readings, and a real Manifold client replaces the test fake behind the same interface.
- [ ] Quota, owner identity and prune citations settle against the admission ledger: unreachable bytes don't block coordination, the owner shape is agreed, and a finished review's evidence survives until somebody reads it.
