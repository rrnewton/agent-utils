---
title: 'htcondor-setup-retry: a could-not-run HTCondor start retries like the reference worker'
status: open
priority: 2
issue_type: bug
labels:
- farmd
created_at: 2026-12-14T22:07:17+00:00
updated_at: 2026-12-14T22:07:17+00:00
---

# Description

[spacecraft-preview] The reference policy is: infrastructure that
prevented a result retries up to `max_attempts` (default 3), a job that
ran and failed never retries, and `refused` requeues free (the outcome
match in `rs/farmd/src/server.rs`, lease expiry beside it). The HTCondor
backend matches ran-and-failed and eviction/loss, but a setup
`could_not_run` — veto, absent profile, governor box, bad transfer,
unknown starts, missing wrapper result (`rs/farmd/src/htcondor.rs`) — is
terminal on the first start whatever `max_attempts` says, with no
`refused` requeue and held jobs waiting for an operator. Stated, not
hidden, in `common/docs/farmd/HTCONDOR.md` gap 4: "a could-not-run result
is terminal, where the reference retries." So one bad execute box can
terminally could-not-run a job the reference would have retried elsewhere.
The exiting-window record wedge that blocked retries is fixed in 0.5.2;
retry policy itself is not product code. Under #3008 job-farm-prototype;
the failed-versus-could-not-run classification boundary is shared with
#3069 farmd-single-id-userns.

# Design

Close the gap or record why HTCondor cannot: a could-not-run start
consumes an attempt and resubmits/requeues while attempts remain
(generation = `NumJobStarts` ended starts + 1 live, wrapper still the
bound, not `periodic_remove`), ideally not onto the same execute node;
deterministic setup faults (absent profile everywhere, bad bundle) may
stay terminal only if classified by name, not by backend. Also settle the
race where `periodic_remove` first maps a removed job with starts > 0 to
`aborted` rather than `could_not_run`, and say whether held jobs get a
`periodic_release` or stay operator-owned.

# Acceptance Criteria

- Fake-schedd tests for could-not-run-then-succeed, exhaustion at
  `max_attempts`, ran-and-failed still terminal in one start, and the
  periodic-remove race.
- `HTCONDOR.md` gap 4 rewritten to what is then true.
- Live-pool proof named as unverified if only the fake ran.
