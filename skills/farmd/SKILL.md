---
name: farmd
description: Submit, inspect, and collect controlled jobs on trusted pull workers, or diagnose profiles, vetoes, images, and deployed version skew. Use for farm jobs, reproducible builds, worker availability, and profile or token authority.
---

# farmd

Start from the installed binary, because it may be older than the
checkout:

- `farmd --version`
- `farmd quickstart`
- `farmd userguide`
- `farmd help submit` and `farmd help collect`

The landed docs are `common/docs/farmd/QUICKSTART.md`,
`USER_GUIDE.md`, and `OPERATIONS.md`. An old checkout may lack them;
say which checkout and deployed version you read rather than mixing
their claims.

Jobs name worker-configured profiles, never commands. The operator
mints tokens, seeds digest-pinned images, merges profiles, and
changes vetoes. Recipe owners supply complete legs and expected
hashes. Never read or print token values; pass the mode-600 token
file and the pinned server key through the wiring the operator names.

Use health before submit, and remember queue or status can sweep
state. For a controlled proof, submit one job with a fresh
idempotency key and `--max-attempts 1`, so a retry can't blur what
the proof showed; ordinary work keeps the default of three, since
attempts exist for a lost lease or a setup failure rather than for a
job that ran and failed. Either way, record the ID and collect it so
artifact hashes get verified. A missing output or mismatch is a result to classify, not a reason to
resubmit quietly. Disposable proof workers aren't a standing
validate service, especially while the writable overlay has no
proved bound.
