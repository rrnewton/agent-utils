---
title: 'slot-output-collection: declare a slot''s results and store them durably'
status: closed
priority: 1
issue_type: feature
assignee: ephemeral030
labels:
- wrkslots
created_at: 2026-12-20T05:37:23.603094668+00:00
updated_at: 2026-12-20T09:26:09+00:00
closed_at: 2026-12-20T09:26:09+00:00
---

# Description

[galaxy-preview ephemeral030] The first slice of #3340, and the load-bearing half. `wrkslots outputs declare|collect|check` names a slot's results, stores them through farmd's host-store plugin protocol with a generation-bound receipt outside the slot, and judges teardown readiness by rehashing the outputs beside every blocker remove would raise.

Declarations and receipts live under `control/outputs/<machine>/<slot>/`, so there's no registry schema change and no Rust replay to keep in step. Remove doesn't enforce outputs yet, which is #3344, and the check says so rather than claiming a gate that isn't there.

No real store has been touched. Tests use a disposable registry and a fixture plugin that implements the protocol honestly, so latency, credential expiry, and a real ceiling are all unmeasured, and the operator's plugin for whichever store a host actually has lives outside this tree.

## Resolution

[galaxy-preview ephemeral2] This slice is delivered, so I'm closing it. `wrkslots outputs declare|collect|check` shipped in wrkslots 0.19.0, and the sentence above saying remove doesn't enforce outputs yet stopped being true in 0.21.0, when #3344 output-removal-gate landed the gate in both editions and `check` started reporting `removal_enforces_outputs` as true. That issue stays open for the store plugin's host configuration and the undeclared-slot decision, which were never this slice's work.

What's unverified is worth naming in the close. No real store has been touched, and neither has a real slot or a real teardown. The evidence is disposable registries with a fixture plugin that implements the host-store protocol honestly, so latency, credential expiry, and a real store ceiling are all unmeasured, and the operator's plugin for whichever store a host actually has still lives outside this tree. A first real collection that turns up a new problem gets a new issue.
