---
title: 'farmd-cluster-id-flake: adjudicate the unlanded structural cluster-id check against the landed one'
status: open
priority: 3
issue_type: task
labels:
- farmd
created_at: 2026-12-14T22:07:17+00:00
updated_at: 2026-12-14T22:07:17+00:00
---

# Description

[spacecraft-preview] Two fixes were written the same minute for the
HTCondor test that refused the substring `41` anywhere in a serialized
submit record, so ordinary epoch-millisecond timestamps flaked it. The
landed `has_backend_id` (`rs/farmd/tests/htcondor.rs`) walks the JSON and
refuses `41`/`41.0` only as a whole key, string, or number. It is not a
superset of the unlanded `cluster_id_leak`: that also catches a
prose-embedded id (`"schedd job 41.0 queued"` in a reason), any
`cluster`/`procid`-named key, and keys containing the id, while exempting
opaque hash/commit strings — at the price of false positives on non-opaque
strings that merely contain the digits. Under #3008 job-farm-prototype.

# Design

Adjudicate, don't stack: decide whether a backend id in prose is a leak
the record contract forbids (reasons are operator-visible, so plausibly
yes), fold only the wanted cases into the landed check with their tests,
and discard the rest by name. No product or version change either way.
This could be a direct test-only commit instead of an issue if the owner
prefers; it is filed so the unlanded patch is not lost silently.

# Acceptance Criteria

- A recorded decision per extra case (prose, named key, key substring,
  opaque exemption).
- Focused test green.
- The unlanded patch either folded or explicitly abandoned, not left as
  a worktree.
