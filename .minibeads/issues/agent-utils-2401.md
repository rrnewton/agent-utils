---
title: 'gate-row-passed-steps: a gate or rerun ledger row names the steps it ran green, so a landing tool can check that a rerun covered every failed step'
status: closed
priority: 1
issue_type: feature
assignee: cl-flaketriage
labels:
- gate
- ledger
created_at: 2026-11-27T15:25:00-05:00
updated_at: 2026-11-28T14:49:00-05:00
---

# Description

`scripts/gate.py` writes one ledger row per run.
- A row names its `failed_steps`, `known_red_steps` and `incomplete_steps`.
- For the steps that passed it records only a count (`steps`), not their names.

A landing tool that accepts "the gate failed, then an exclusive rerun on the same tree passed" therefore cannot tell from the ledger which of the failed steps the rerun actually ran.
- The only record of the steps a rerun ran is its dagrun step journal under the row's `log_path`.
- gate.py keeps only its newest log directories, so that journal is often gone by landing time.

On 2026-11-27 a gate row failed 8 steps (`1795782448988793628-761f1ee4` on 1b540308). Its exclusive rerun (`1795808678088708906-3299e735`) ran only 2 of those steps and passed. The landing tool used here, which lives outside this repository, accepted the pair as evidence for all 8. A coordinator waiver happened to cover the other 6.

The landing tool's coverage check is being fixed where that tool lives. This issue is the agent-utils side: put the facts any landing tool needs into the row itself.

# Design

- Every ledger row (gate and rerun) records `passed_steps`: the sorted names of the steps that ran to a passing end in that run. They are taken from the same step results gate.py already reads to fill `failed_steps` and `incomplete_steps`.
- A row from an older gate.py has no `passed_steps`. Readers must treat that as "unknown", never as "none passed" or "all passed".
- `gate.py stats` and other readers ignore the new field unless they use it.
- No change to verdicts, exit codes or admission.

# Acceptance Criteria

- A gate run with passing, failing and NO_RESULT steps writes a row whose `passed_steps`, `failed_steps` and `incomplete_steps` are disjoint and together name every step that started.
- A `--rerun` row lists exactly the steps it ran green.
- A test reads a row without `passed_steps` and shows that existing readers (`gate.py stats`) still work.
- No wall-clock budget is added (owner rule 346). No new persisted wrkslots field.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-27), after the #2372 test-fix landing (906b54fc).

A case (2026-11-28): today land-main credits a step only from a rerun that passed as a WHOLE. A step that passed inside a partly red rerun stays uncovered.
- c949532e's full gate (1795890126740230136-2a0515e3) failed 3 steps.
- Its rerun (1795892878208731861-9e488471) passed `python.wrkslots.shard-1` but failed the two other steps, which were then waived (liaison 1199).
- land-main refused anyway: "the gate failed 1 step(s) that no passing rerun after it ran (#2401): python.wrkslots.shard-1".
- A second solo rerun of shard-1 alone (1795894632386173636-09671cfe, a whole pass) was needed before the landing.
- With this issue's per-step green list in the row, the first rerun's shard-1 pass would have counted.

Related:
- #2355: unmeasured NO_RESULT steps; the same journal dependency for steps a rerun cleared.
- #2317: NO_RESULT visibility in rows.
- #2311: rows record the head and tree at the start and end.

[spacecraft-preview] Closed. Every new ledger row records sorted passed_steps from the same step lines, disjoint from failed and incomplete (failure first), so a partly red rerun credits exactly its green steps. Older rows lack the field and stats still reads them. Focused ledger tests and strict mypy pass; the full gate is coordinator-sequenced.
