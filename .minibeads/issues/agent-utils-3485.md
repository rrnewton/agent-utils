---
title: 'backed-production-admission: slot create and gate launch admit only summed reservations backed by proven bytes'
status: open
priority: 1
issue_type: task
assignee: mu-review61
labels:
- wrkslots
- disk
created_at: 2026-12-28T17:40:00+00:00
updated_at: 2026-12-28T17:40:00+00:00
---

# Description

[galaxy-preview] Main had #2814 wrkslots-image-reservations' sidecars, qgroup accounting, and flock admission, while production create checked a free-space floor without subtracting ceilings and gates ran under hand-anchored arithmetic. The first slice makes summed reservations the rule at slot create and at gate launch alike, with a ledger that names owner, pool, bytes, and lease before the allocation exists, refusals that show the arithmetic and its holders, and recovery that keeps a crashed creator's bytes counted until they're provably returned. The plan, its limits, and the named remainders live in `ai_docs/plans/2026-12-28-backed-production-admission.md`.

Nothing turns on by itself. A host pool file carries every number the owner owns, required numbers have no code defaults, and an absent file means admission isn't enabled rather than enabled with invented lines. Pools never blur their classes: a backed pool sells only against allocated bytes and qgroup evidence, while a ledger-only pool says so wherever it's named, still checks the live free-space floor, and carries a drain date whose expiry is a named gap.

The issue stays open because the slice isn't the whole design. No lane lifecycle exists for a reservation image yet, so a backed slot pool refuses create by name; recovery resume and abort don't move rows; register, import, recycle, a missing cache root, and ceiling raises still bypass admission; only a same-operation retry renews a lease, with no probe supplying transcript or CPU evidence; a killed gate strands a live row as an ask; and the other edition refuses writers host-wide while a pool file stands, without yet describing pools in status or parsing a create journal's pool linkage past its version floor. None of that hides in a footnote — the plan names each one.

# Acceptance Criteria

- [x] A design note settles backing per pool, the ledger, the doors, and refusal, recovery, and migration, with its limits stated plainly.
- [x] The pool ledger, create door, and gate door land as one coherent slice, inert without a pool file, with fixtures proving a planted overcommit, a killed creator, racing creators, and a second registry.
- [ ] Backed pools reach a production door once #2814 wrkslots-image-reservations lands a lane lifecycle and image evidence can be gathered outside fixtures.
- [ ] The smaller doors admit too: register, import, recycle growth, a missing cache root, and ceiling raises, while cleanup and recovery stay ungated.
- [ ] Lease renewal reads evidence of work, gate leases recover when a ticket's process is provably gone, and the shared lifecycle fuzz harness carries the admission invariants.
- [ ] Both editions agree: the other edition names a configured pool in status, parses the file well enough to scope its writer gate to covered projects, and the crate compiles and tests in a gate.
