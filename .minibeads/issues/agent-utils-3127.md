---
title: 'chat-who-effective-tree: !who must not flatten, drop, or duplicate agents whose managed_by edge does not resolve'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-16T18:27:20.357951857+00:00
updated_at: 2026-12-16T18:41:00+00:00
closed_at: 2026-12-16T18:41:00+00:00
---

# Description

[galaxy_preview_int] `!who` renders a correctly nested transitive chart only while every `managed_by` token still resolves. It builds placement, scope, counts, and ancestors from the raw resolved parents in `OrderFacts`, while the control tree's `effective_tree` also forces the designated coordinator to the root and hangs every agent with no usable parent under that root. The two views therefore disagree in ordinary live states, and the chat view loses or duplicates agents.

Proved on current main with a temporary renderer probe, then the probe was removed:

- Resolved `coord -> lead -> {a,b}` is correct: `coord (3 reports)`, nested `lead (2 reports)`, and both leaves, unscoped and bound.
- If both lanes name `coord` in this registry by a token the current coordinator record does not answer to, unscoped `!who` is flat with no report count. Worse, `!who` bound to the coordinator says the sub-team has one agent, and `!who lane1` falsely says `managed by: coord outside this registry or stopped` while the coordinator is registered here.
- If the designated coordinator itself has a resolved parent (`liaison -> coord -> a`), unscoped `!who` prints five agent lines under a header that says three agents. It renders `tree(coord)` first, then the unreached parentless `liaison`, whose tree contains `coord` and `a` again.

A live registry check on 2026-12-16 found the stale case in production shape: eight running agents, seven well-formed same-registry `harness-ancestry` edges to the designated coordinator, all seven naming one earlier generation token, and `children_count: 0` for every agent. The coordinator record was created days after the lanes. A revive would have kept a referenced token in `former_tokens` through `succeed`, so this state also shows that a fresh replacement or designation can leave edges behind. Repairing that one registry would not fix the renderer contract.

#2841 chat-who-subteam-chart deliberately chose resolved parents for scope and disconnected cycle components, and #2950 agentctl-tab-ordering-policy deliberately kept malformed or proof-less edges out of sibling ordering. Neither choice settles display placement for an agent with no usable parent: `subagents/control.rs` says such an agent hangs under the root, `controller_of` falls back to the designated coordinator, and `bang::snapshot` even fills `BangAgent.parent` with the coordinator before the chart ignores that field and reads `facts.parents` instead.

# Design

Give `!who` one display-parent map, derived once in the snapshot or control view, and use that same map for unscoped roots, bound scope and ancestors, report counts, collapse counts, and `!who NAME`. Keep raw `OrderFacts` for sibling ordering if #2950 needs it, but do not print a chart whose counts describe a different tree from its nesting.

The map needs an explicit decision where `effective_tree` and #2841 conflict. A designated coordinator is the control root, agents with no usable parent belong under it, and no agent may appear twice. Disconnected `managed_by` cycles should keep the #2841 cycle header and back-edge leaf rather than silently becoming an ordinary coordinator child or a cycle-cut subtree without annotation. If the designated coordinator has a resolved parent, either effective-root semantics win everywhere in `!who` or the ancestor is shown once above it; the current designated-first plus remaining-roots walk is not an option.

Detail text must distinguish a foreign-registry edge, a token nobody answers to, and a same-name current record that is a different generation. `outside this registry or stopped` is false for the last case. Consider whether coordinator replacement and designation should also warn about or repoint stale edges, but keep that as a separate, clearly authorized mutation: `!who` itself must stay read-only and must not treat a name match as generation proof.

# Acceptance Criteria

- A registry-level test through `bang::snapshot` covers a designated coordinator whose lanes name an earlier token: the lanes nest under the coordinator once, the header and report count agree, and a bound coordinator thread contains the whole sub-team.
- The same shape covers no edge, a proof-less edge, a foreign-registry edge, and a stopped or missing manager, with the detail view naming the actual reason for each fallback.
- A designated coordinator with a resolved parent and a child renders each agent exactly once in unscoped, bound, and detail views, and every printed count matches the lines the budget logic accounts for.
- Resolved three-level nesting, bound ancestors without sibling leakage, disconnected cycles with a back-edge leaf, missing designated coordinator, and per-subtree collapse keep their #2841 behaviour.
- Ordering facts still exclude malformed records and proof-less edges as #2950 requires, unless the change deliberately revises that contract with its tests and docs.
- Help text, the chat userguide, and the harness support matrix are updated together if any owner-visible cell changes.

# Notes

[galaxy_preview_int] Delivered in agentctl 0.28.2, with effective-root semantics chosen where the two contracts conflict. `bang::display_parents` drops only the registered coordinator's own edge and hangs every other agent with no usable parent under it, so former ancestors keep their chain below the root and a cycle through the coordinator breaks at the root. A cycle anywhere else keeps all of its edges, which means it stays a disconnected component with its header and back-edge leaf and stays outside the coordinator's bound sub-team, as #2841 had it. The chart derives that map once and reads it for roots, scope, ancestors, report and collapse counts, team membership, and detail, while sibling order alone keeps the raw #2950 facts and their counts. With no registered coordinator the map is the resolved edges themselves, so the missing-designation and no-designation charts don't move.

A stopped manager turned out not to be a fallback: readable records aren't lifecycle-filtered, so its edge resolves and the control tree keeps its reports under it. The chart does the same, and detail says the record is still registered. The missing case is the token nobody answers to, which is also what a stopped-and-archived manager leaves behind. Detail distinguishes no edge, a malformed or proof-less one, a foreign registry, a self-edge, a missing designated coordinator, an unknown token, and a same-name record from a different generation, and it prints no token or foreign path. The `Legend: · pinned = persistent lane` line went in the same fix, because the marker already says what it means.

`agentctl tree`'s own `outside this registry or stopped` text wasn't touched, because this issue is the chat chart and that wording sits in the tree's JSON-adjacent contract. Warning about or repointing stale edges at coordinator replacement remains a separate, clearly authorized mutation for whoever takes it up; `!who` reads only, and a test pins the stale record byte-for-byte across a render. Nothing was posted to a live channel, so the live registry's repaired chart is proved by the registry-level fixture rather than observed.
