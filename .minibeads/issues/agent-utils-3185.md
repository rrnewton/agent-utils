---
title: 'dagrun-graph-edges: plans carry the graph they selected'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-18T12:23:53.215821+00:00
updated_at: 2026-12-18T12:23:53.215821+00:00
---

# Description

[galaxy mu-shadow] Structured plans named steps and phases without edges, so offline partitioning and replay had to reload a graph that may have moved since the run. The plan now carries each chosen step's chosen dependencies, resources and declared inputs and outputs from the same snapshot.

This also rescues the log-normal prediction interval and its backtest from an unlanded branch, without the quiet-reservation or machine-probing halves that shouldn't ride along. No sample still means no interval.

Real evidence, 2026-12-18: a list plan carries 409 steps, 555 edges,
3 publishes and 25 artifact dependencies, and the partitioner scores
fused and split candidates from it without missing evidence. Transfer
rate and setup still have no recorded provenance, so there's no best.
The spool's 14 older plans remain incomplete because they have no
graph, and cohorts pairing across this change need graph in their
frozen plan allowlist.

The earlier gap was heuristic gap, not partitioning value, and the
model now bounds fused by any split schedule at shared width. The one
current run uses `validate.py --list --all --evidence-dir
/home/newton/agent_scratch/mu-shadow/tmp/evidence-all`, zero exclusive
steps, then `candidates_from_plan` with jobs=2, transfer 10**8, setup
30s and total width 24. The preserved plan and profile-cell copy sit in
that directory at SHA-256
1513778a848c0d4c6de0a61090f7cf147c8ceebf62fec040d7dd241b41bec2b3 and
705d1563da1896f1d821177f6c5b469f0671fb0204ae24b4effad193263775d7.
Fused and split both report 1468.055s, with heuristic_gap_s 0.7245.
That isn't a partitioning win.
