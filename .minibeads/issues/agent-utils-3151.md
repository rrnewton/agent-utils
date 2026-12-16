---
title: 'htcondor-mid-transaction-death: observe how a submit transaction settles when its client dies'
status: open
priority: 2
issue_type: task
labels:
- farmd
created_at: 2026-12-16T23:00:00Z
updated_at: 2026-12-16T23:00:00Z
---

# Description

[galaxy mu-review61] The adoption proof for #3138 lost the answer after
`condor_submit` had finished, and that state is covered: farmd adopts
the one job that landed, refuses several matches, and resubmits nothing
on zero matches. Nobody killed the client before the reply, though, so
how a submit transaction settles when its client dies
mid-transaction stays unobserved. A disposable pool can answer it by
killing `condor_submit` inside the transaction and then asking what
the schedd holds and what farmd's next read, repeat, or cancel makes
of the record.

# Acceptance Criteria

- [ ] A disposable pool kills `condor_submit` mid-transaction, before
  the reply, and records whether the job landed, partially landed, or
  never appeared.
- [ ] Farmd's read, repeat, and cancel each get a case against that
  state, and none of them resubmits or claims a job it can't prove.
- [ ] The scripts and logs land with the claims, names and addresses
  redacted, beside the #3138 adoption evidence or in their own report.
