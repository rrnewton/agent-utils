---
title: 'chat-who-subteam-chart: scope !who to the bound thread sub-team as an org chart with verified status'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-06T00:22:49+00:00
updated_at: 2026-12-11T21:32:19+00:00
closed_at: 2026-12-11T21:32:19+00:00
---

# Description

[rhino-preview] The owner sent `!who` in a chat thread bound to a sub-team coordinator and got the global view (owner request, 2026-12-05). In a thread bound to a sub-team leader, `!who` must show only that sub-team: the bound coordinator plus every lane it manages, recursively. In the channel, with no binding, it stays unscoped.

The format is an org chart: nested bulleted lists under each (sub)coordinator, following the managed-by edges. Today the answer splits the tree into Pinned and Ephemeral sections by root, and any agent the walk cannot reach (a managed-by cycle, or a designated coordinator with no record) prints in a flat section with "managed by X" suffixes. Ephemeral lanes must nest under their manager in the same chart, with persistent versus ephemeral shown by a per-agent marker instead of separate sections.

Truncation today cuts a flat list: the 50-agent cap applies per root while the footer prints a global remainder, so structure is hidden behind "and N more". Scoping fixes most of it; where a cap is still needed, truncation is per subtree ("+N more under X"), never a flat cut.

Status is inaccurate: `!who` prints the record lifecycle, so lanes whose model was withdrawn and are not operating show "running", with the model shown as a default naming the retired model. `!who` must categorise running, idle, stalled, and failed accurately. This depends on #2838, where the verified screen status mirrors the terminal host's "working" after a model failure: #2841 reuses that verified status once repaired, and until then shows live lanes as "unverified", never "running". A retired model shows as unavailable.

`!who NAME` for an agent outside the thread's team still shows its detail (a deliberate lookup), headed by the note "outside this thread's team".

# Design

Scoping: admission already computes the thread's active binding (agent name and generation token) before dispatching `!` commands. The scope root resolves by the binding token first (current or former token), so the scope follows a rename and a reused name does not inherit it. The sub-team is the root plus every descendant through the snapshot's resolved managed-by parents. A binding whose token answers to nobody gets a named answer saying the bound agent is no longer registered, with no fallback to the global chart. No binding means unscoped: the designated coordinator roots the chart, then other parentless roots, then disconnected cycle components.

Rendering: one chart, no Pinned/Ephemeral sections. Each line is `- name — harness/model — status` plus ` · pinned` for persistent lanes, with a legend line. Children sort pinned-first, then by name, at every level. A cycle back-edge renders one `(cycle: already shown above)` leaf; a pure cycle component renders under a `(managed_by cycle)` header. A designated coordinator with no record renders as a not-registered root line with its agents nested under it, instead of flattening the registry. `!who NAME` adds a `Sub-team:` mini-chart of that agent's descendants; an unknown name gets registry-wide near matches plus the scoped chart.

Truncation: at most 50 chart lines and 30,000 body bytes. While over budget, truncate one node's child list at a time, deepest first, replacing the hidden tail with one `+N more under <name>` line counting the hidden agents. The footer names every collapsed node and points at `!who MANAGER` to expand it.

Status: a process-local probe injected into the bridge state by the service, called only for the agents the chart shows, bounded like the fleet listing (8 workers, 15 s per agent; timeout means unverified). Per agent it returns the verified agent status, the host's pre-correction report when it disagreed, probe failure, the transcript turn error (read only for idle or done agents, as the watcher gates it), and any open blank-working episode. Categories derive in order: lifecycle failures are `failed`; stopped lifecycles are `stopped`; idle with a turn error is `failed`; blocked or waiting is `stalled`; working with a blank-working episode is `stalled`; an unreachable pane is `stalled`; working is `running`; idle, staged, or done is `idle`; anything without verified evidence is `unverified`. A recorded turn error marks the model `(unavailable)` in every state, and the detail view names the error and any recorded model override.

Ship-first gate: until #2838's verified-status repair lands, the categorisation ships with the verified status untrusted: live lanes show `unverified`, never `running`, while lifecycle failures and stopped still show, and the turn-error `(unavailable)` mark stays. After #2838 lands, one follow-up flips the gate and the mapping holds as written. The probe runs in both states.

No persisted field is added, removed, or retyped: bindings and agent records are read as today (the snapshot additionally reads the existing `model_override` field), bang posts keep their shape, and the probe is process-local. Older pinned readers see exactly the files they see today.

# Acceptance Criteria

- `!who` in a thread bound to a sub-team leader shows only that leader's recursive sub-team, headed as a sub-team with its agent count; `!who` in the channel shows everyone. Both are pinned by admission-level tests on scratch registries and bridge states.
- A three-level tree renders as nested bullets at exact depths, with the `· pinned` marker on persistent lanes only, no Pinned/Ephemeral section headers, and no "managed by" suffix anywhere.
- The scope follows the binding token across a rename; a reused name under a fresh token does not become the scope root; a binding to a vanished agent answers by name with no global chart.
- A managed-by cycle renders nested with a cycle leaf, never flat with suffixes, including when the designated coordinator has no record.
- A team over budget collapses per subtree: managers stay visible, `+N more under <name>` counts match the hidden agents, the body stays within 50 lines and 30,000 bytes, and `!who MANAGER` expands a collapsed sub-team.
- `!who NAME` outside the thread's team shows the detail with the `outside this thread's team` note; the plain scoped `!who` in the same thread is unchanged.
- A lane whose model was withdrawn (lifecycle running, verified idle, turn error naming the unavailable model) never reads `running`: it reads `unverified` beside `(unavailable)` before #2838 and `failed` after. One test per status category pins the mapping from injected probe facts; with no probe wired, no live lane reads `running`.
- The probe is asked only for agents the chart shows.
- The `!@` answers that embed a list stay scoped in a bound thread.
- Help text and the chat userguide describe scoping, the chart, the marker, collapse, and the status words; the harness support matrix is updated in the same commit if a cell changes.
- Tests are event- or condition-based on scratch state only, with fully synthetic fixtures and no wall-clock verdicts; each new test fails on the parent. No new persisted field: the pinned older readers named in the plan parse every file this change touches.

# Notes

Depends on #2838 for the positive `failed` categorisation of withdrawn-model lanes; the ship-first gate keeps every other owner-visible promise before it lands. Coordinates with #2839, which changes binding creation and admission's binding resolution: this change reads the computed bound target as-is and resolves scope by token against the snapshot, so the two compose in either landing order. #2840 (bridge author lines) touches reply posting, not bang answers, and does not overlap.

The provider's own message-size limit is not recorded in this repository; the 50-line and 30,000-byte budgets keep today's proven post size until evidence supports a larger one.



Bound threads show the ancestor chain above the bound root, then only that
agent's roll-up and nested sub-team (owner correction, 2026-12-11). Managers
carry transitive report counts. The newer shared sibling ordering policy is
retained. Live status is probed only for shown agents; while #2838 remains
open, working lanes read unverified and transcript turn errors mark the model
unavailable.
