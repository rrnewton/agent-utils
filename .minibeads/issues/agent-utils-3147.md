---
title: 'gate-request-spool: gate.py keeps what it ran, with no reader yet'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:30:51.795063846+00:00
updated_at: 2026-12-17T01:40:17.330585588+00:00
---

# Description

[galaxy mu-shadow] The ledger has no argv, so nobody can rebuild a gate invocation after the fact. This is the first build step from #3146 validate-spool-typed-request-design, and it lands before any reader on purpose: a week of entries is what tells the translator what lanes actually run, which is the data its refusals and the plan size cap both need.

Nothing reads the spool, nothing submits anything, and the local gate still decides everything.

# Design

- One bounded entry per run beside the ledger, mode 0700 with 0600 entries, written atomically under a lock. Beside the ledger rather than at a fixed state path, so tests and alternate ledgers stay isolated by construction.
- The entry holds the effective argv, gate options, identity, the structured plan inline when validate produced one, and the ledger row inline. A sampler that has to find its row again is a sampler that can find the wrong one after a rotation.
- Environment rides in buckets: modelled variables by value, relevant ones by presence, validate.env keys beside a hash of their values, and admission machinery not at all.
- Only this checkout validate.py gains an evidence directory, and only when the lane did not name one. A test fake script of the same name never gains a flag it does not know, and evidence records prune on the step-log bound while the spool keeps the plan.
- Retention keeps the newest 500 entries under 64 MiB, and the drops are counted rather than silent. A spool failure never changes a verdict.

# Acceptance Criteria

- A real gate run leaves an entry whose argv and row match the ledger, with no host setting value or admission variable anywhere in it.
- Fake scripts, named evidence directories, --list, bounds, and the inline plan are covered.
- Focused tests only. No broad validation in this lane, so the change is not landed on this evidence alone.

# Notes

[galaxy mu-shadow] Built stacked on the evidence slices and not landed, with the town hall contracts folded in first: the effective base resolves validate origin/main default before the spawn, gate writers evict at the cap with counters by stratum, spool failures count too, and gate.py creates the evidence directory itself so a full disk costs the plan rather than the gate. Nine focused spool, ledger and abort tests passed beside the earlier 21 neighbouring tests, strict mypy, and the name and issue-number checks. Stack review sits after vt-page.

[galaxy mu-shadow] Review fixes: equals forms parse everywhere and duplicates get named, plans cap separately with the size recorded, pruning sorts by mtime with sanitised atomic counters and bounded strata, and the tests now cover a refusal, a spool failure, concurrent writers, and evidence failure.
