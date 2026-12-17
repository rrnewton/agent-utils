---
title: 'agentctl-tab-ordering-policy: coordinators by transitive report count, then thread-pinned workers, then other workers'
status: open
priority: 0
issue_type: feature
labels:
- agentctl
- tabs
created_at: 2026-12-08T11:52:59-08:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner policy (P0): the order is coordinators, subcoords, pinned, other workers. Coordinators are agents with direct reports in the `managed_by` tree, sorted by transitive report count descending, with the lead coordinator always on top. Then come workers pinned to a Slack thread by vibe-talk (a chat thread binding), then other workers. The policy applies to list/status display ordering and to Herdr tab sync, through one shared ordering function in both editions.

The ship vehicle is the ordering tests, a harness-support-matrix check, and the agentctl 0.1.0 -> 0.2.0 version bump with its changelog entry.

#2745 agentctl-tabs-direct-reports-after-coordinator is superseded by this policy: its designated-report rank is not implemented, and a `managed_by` pin alone no longer ranks an agent. Close or rework #2745 after this P0 lands.

# Design

One shared ordering key, computed per pass and never stored:

- Lead class: the designated coordinator and liaison seats (chat bridge targets and explicitly marked liaisons, preserving #1004/#2733 owner-facing-first behaviour; a designated coordinator's console/viewer tab ranks as the coordinator). Lead members order among themselves by transitive report count descending.
- Coordinator class: agents with at least one direct report in the live `managed_by` tree, ordered by transitive report count descending. Subcoords are coordinators in this class.
- Pinned class: workers (no direct reports) with a live chat thread binding — an active binding in a discovered bridge's `thread-bindings.json` naming the agent, resolved by token through rename/revive edges as the bridge does; ended bindings do not count. Bridges are discovered the way tab hygiene discovers them (`chat_lookup::candidates`), so tab sync and list agree.
- Worker class: every other registered agent.
- Unmanaged tabs last.

A profile/role coordinator mark with zero reports no longer ranks as a coordinator; it ranks pinned or worker by binding. Transitive counts are descendants in the live `managed_by` tree, cycle-guarded, archived generations excluded. The tie-break everywhere is transitive count descending, then agent name ascending; pinned and worker classes order by name ascending; unmanaged tabs keep the existing label/index rule. The canonical order is idempotent. Bring-forward moves a coordinator/liaison tab to its canonical index under the new order, best-effort, on the start/revive/adopt/designate paths that call it today. No record format changes.

# Acceptance Criteria

- The lead stands above a subcoord; subcoords order by transitive report count descending (a deeper tree beats a shallower one); the designated lead stays top even when another coordinator has more direct reports but fewer transitive reports.
- A thread-bound (pinned) worker comes before an unpinned worker; an ended binding does not pin.
- At equal counts the tie-break is agent name ascending, named in a test.
- Liaison/bridge-target seats and the coordinator's console/viewer tab stay at the front; unmanaged tabs stay last.
- A cycle in `managed_by` does not hang the ordering.
- The canonical order is idempotent; list/status display order matches tab order on the same fixture in both editions, and a differential case pins the shared list order.
- Mutation check: swapping the pinned/worker classes and inverting the count order each turn tests red; both mutations are restored.
- agentctl reports 0.2.0 in both editions (manifest, Python `__version__`, `Cargo.lock` via cargo metadata, build-provenance test), with the changelog entry in the same stack; sibling crates stay 0.1.0.
- The harness support matrix is updated in the same commit if a per-harness cell changes, and the user guide's tab-ordering section states the policy in owner terms.

# Notes

## Residue (2026-12-17 reconciliation)

The policy shipped in both editions with its ordering tests and
differential case (`2145b784f5` plus three review rounds), and the 0.2.0
bump landed with it (`b2458d983a`); redeployment was never part of this
issue. One bookkeeping item remains: nobody recorded the mutation check,
where swapping the pinned and worker classes, and inverting the count
order, should each turn tests red. The same reconciliation closes #2745 as
superseded by this policy. Record the mutation check, then close this.
