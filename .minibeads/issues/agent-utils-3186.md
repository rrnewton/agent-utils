---
title: 'farmd-politeness: one governor feeds both backends live bands and soak'
status: open
priority: 1
issue_type: feature
labels:
- farmd
created_at: 2026-12-18T12:00:00Z
updated_at: 2026-12-18T12:00:00Z
---

# Description

[galaxy-preview] One host governor owns presence and bands, and placement
sits beside class. Foreground work reserves CPU and memory against the
live band; background work reserves memory under its own cap and
concurrency, runs at nice 19 with the idle weight, and yields first.
No standing switch.

Both backends read one dated fact, stale presence resolves to active
only for governed boxes, and START mirrors the launcher's admission
apart from the host reserve. A dated declared snapshot vetoes when
it's absent, torn, stale, or future-dated. Reclaim needs no grant,
and an evicted job resubmits under a durable epoch with one ceiling,
so displacement costs no attempt.

Governed Condor execution stays refused by name. The disposable proof
passed all twelve cases
(ai_docs/reports/measurements/2026-12-18-htcondor-placement/REPORT.md);
request decoupling for oversubscription, and
a hash binding the judged envelope to the wrapper's parse remain. The contract is
common/docs/farmd/HTCONDOR.md.
