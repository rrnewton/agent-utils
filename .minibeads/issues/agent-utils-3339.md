---
title: 'nightly-super-run: everything, cold, on a schedule, separate from the pull-request path'
status: open
priority: 1
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T15:46:00+00:00
updated_at: 2026-12-20T15:46:00+00:00
---

# Description

[galaxy-preview mu-debloat] The owner asked for a nightly super run of
everything, cold (reply 335). It isn't the pull-request path and it mustn't
slow that path; selection is what makes ordinary changes cheap, and the
nightly is the backstop that catches what selection missed. That requirement
wasn't recorded anywhere in the tree until this issue.

A scheduled workflow exists, and it isn't everything, isn't provably cold,
and isn't green. Its eight group shards union to the 409 enabled steps while
summing to 534 step-runs, because groups overlap on purpose and were never a
partition: the workspace shard contributes two unique steps and the namespace
shard none. Missing entirely are Rust 1.85, Python 3.10, the vibe-talk
container, farmd's Windows and musl targets, the disabled and quarantined
work, the soak sweep, and the boxing, eight-CPU and pid-namespace checks
that hosted runners declare skipped. I observed the latest scheduled run
failing seven of eight shards, with the namespace shard failing 19 of 23
steps on census, namespace and sudo-guard cases. The cron also doesn't mean
what it says: a 04:17 UTC schedule started at 10:11 UTC and later on recent
nights, so the report isn't ready when anyone looks for it.

# Design

Two halves with one report. Hosted carries what needs other platforms and
toolchains, and a real host carries boxed, namespace, census and browser
work at full strength, since no amount of hosted sharding can prove cgroup
delegation a runner doesn't grant. The local half needs a named venue and a
booking that doesn't compete with landings; designing it around an unwired
farm pool would put the schedule behind the hardest dependency, so it starts
where a full gate already runs and moves when the pool is real.

Order matters. First partition the shards instead of overlapping them and get
a scheduled run that's green or red for named reasons, because a super run
built on a red nightly inherits the red. `scripts/dag_partition.py` already
partitions over recorded evidence. Then add lanes in the order they'd catch
things. Disabled and quarantined work runs in a clearly labelled report-only
lane whose red is data — how many pass today — because gating on it would
train everyone to ignore the nightly.

Coldness needs proof, not description. A fresh checkout, empty cargo homes
and targets, empty Node and Playwright caches, no learned profile feedback,
and a receipt that records the pin-set hash, the toolchain versions the
tools print themselves, target and cache bytes at start, and an assertion
checked before the first step that the directories it calls empty really
were. Hosted jobs are cold by accident today, which is worth stating and
printing rather than assuming, and no pull-request cache may ever reach
this run.

Failure routing comes from the structured plan and records validate already
writes, not from log scraping. The notifier keeps its one open issue, and
each red step names its component, whether it also failed the night before,
and whether it's a runner-environment gap, a product bug, or drift. Timing
lands beside the verdict: wall time per lane, the slowest steps, and what
changed since the last green night.

# Acceptance Criteria

- A scheduled run covers a stated inventory, with every lane outside it
  named and the reason recorded, and no step runs twice without the report
  saying why.
- The receipt proves coldness from checks made before the first step.
- A red night routes each failure to a component and a class, and a timeout
  still speaks.
- Nothing in this run sits on the pull-request or landing path.

# Notes

[galaxy-preview mu-debloat] #1594 nightly-timeout-notifier owns the red
series, #2895 hosted-recovery-gate owns what hosted runners can't yet prove,
and #2910 publish-validation-receipts is the public home for the receipt.
