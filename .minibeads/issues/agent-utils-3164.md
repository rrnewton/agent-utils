---
title: 'resource-ledger-aggregate-core: the ledger sums commitments where a pool authority exists, and nowhere else'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- disk
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] This carves slice 1 out of #2998
deterministic-resource-provisioning, which stays the umbrella, and it
records where #3162 build-cache-admission leaves that design. The two look
like they disagree and they don't. #3162 judges one new cache root against
free space now and reserves nothing in aggregate, because a cache base can
be shared across registries and nothing proves another registry's unspent
bytes. #2998 sums commitments only inside a pool whose #2814
wrkslots-image-reservations tokens are the authority. An aggregate claim is
therefore a property of a pool, never of a filesystem a tool happens to see.

That distinction has to be visible in the records, or an operator will read
a marginal floor as a reservation. A pool without a token substrate and a
single side-effect owner isn't enforcement-eligible, however ready its
arithmetic is, and its answers stay shadow or marginal by name. Ephemeral
farm jobs don't widen the claim either: a checkout-plus-target pair lease
governs custody of a reusable pair, while a slot holds unpushed work, a
branch and an owner's claim, so the pair enters here at most as a typed fact.

This slice doesn't wait for the lifecycle owner's decision. The ledger is
one host-installed command and the only writer of its root, so its core
needs no shared Python/Rust interpreter and no assignment record. What it
must not do is bake transitions into scattered conditionals that #3167 would
then have to excavate.

# Design

Build the config-driven core #2998 slice 1 specifies: host config and
project mapping, one file per request and per grant, protection decided
before priority, renewable queue leases, committing against a fake token
substrate, claims and fsynced intents, archive and idempotency, status and
audit. No hooks, no enforcement, no real sizes.

States, events, guards, refusals and invariants live as data in the ledger
from the first commit, in the shape the lifecycle proposal's §12.2 describes
even though the shared toolchain isn't decided yet. The interpreter stays
small: look up the row, run its named guards, journal, run its effects. If
the owner picks a different shared format, only the encoding moves.

#3162's `semantics: "marginal-only"` refusal stays until a pool covers the
cache roots in question. Retiring it per pool belongs to #3169, since a
ledger core running against fake tokens proves nothing about a real cache
filesystem, and a filesystem quota remains the hard aggregate bound outside
a pool.

# Acceptance Criteria

- [ ] Two concurrent requests that can't both fit produce exactly one grant, proven under concurrent processes, and identical state gives identical answers including refusal wording.
- [ ] No new enforced grant makes a pool exceed sellable at commit, with disk judged in the token sum and encumbrance drift after selection refusing at the ceiling the intent carried.
- [ ] A pool without a token substrate or a single side-effect owner refuses enforcement by name, and status never presents its floors as an aggregate reservation.
- [ ] Transition logic lives in the table and its interpreter. A check fails when a state, event or guard appears in code without a row, and no TLA+ or hand transcription becomes the model of record.
- [ ] Fairness, corrupt-record, over-budget and crash-at-every-transition cases from #2998 slice 1 pass against the fake substrate, with state counts rather than wall-clock budgets.
- [ ] Nothing touches a real lane, cache or host configuration, and the issue says plainly that believing the answers still waits for shadow data.

# Notes

Related: #2998 (umbrella and full design), #2814 (the disk substrate this
consumes rather than duplicates), #3162 (marginal cache admission outside a
pool), #2159 and #2908 (shared-host admission declarations, which this
supersedes only where a pool becomes the authority). Before the lifecycle
owner's decision; see #3167 for the part that waits.
