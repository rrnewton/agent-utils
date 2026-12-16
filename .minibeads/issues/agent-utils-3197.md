---
title: 'chat-who-subtree: !who charts the current agent''s subtree alone, with its footnotes as their own paragraph'
status: closed
priority: 0
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-16T22:33:02+00:00
updated_at: 2026-12-16T22:33:02+00:00
closed_at: 2026-12-16T22:33:02+00:00
---

# Description

[galaxy_preview_int] The owner asked `!who` in a channel whose bridge targets an agent sitting under the designated coordinator, and the answer printed the whole registry above and beside that agent, legend line and all, with `Details:` folded into the last agent's line. The coordinator confirmed the shape from the live bridge: an unbound root message, a header naming the designated coordinator and all 37 agents, and a bridge whose own configured agent is the sub-coordinator the channel belongs to.

Two decisions the earlier chart work made on purpose produce that answer, and neither is what the owner wants now. Admission scoped a chart only from a thread binding, so a channel message or an unbound thread charted everyone, even though the bridge knows exactly which agent an ordinary message there would have gone to. A bound thread did scope, but it carried the whole ancestor chain above its agent, which left the agent the owner asked about buried under everyone above it.

A renderer probe over one fixture, run on main and again on the #3127 chat-who-effective-tree commit this change stacks on, separates what had already landed from what hadn't. The deployed bridge, main and the next integration branch all carried identical chart code with the legend in it. The #3127 commit removes the legend and fixes stale placement, but it keeps bound ancestors deliberately, it doesn't scope an unbound chart, and it doesn't touch the footnote spacing. The page side wasn't the remaining gap either: the deployed page already renders nested bullets.

The merged `Details:` line is a formatting bug rather than a rendering one. The bridge wrote that line straight after the chart's list, and prose written straight after a list continues its last item, so every Markdown or Slack renderer folded it into the final agent. The collapsed and unchecked-bridges lines went the same way whenever they stood there, and so did `Sub-team:` and `Inspect:` in the detail view.

# Design

Admission always names a scope: a bound thread's stored name and token when a binding is active, otherwise the bridge's own target. Resolution follows the token for a binding and the name for the target, since the target is recorded by name alone and is where the next message would go. A scoped chart is that agent's subtree in the display-parent map, with the this-thread marker only on a bound root.

Two cases keep a wider or emptier answer, and they're different on purpose. A binding nothing answers to still answers bound-missing and never widens, because that thread was scoped and the registry isn't the chart it asked for. A bridge target that isn't registered keeps the whole registry, since a bridge whose own agent is gone still owes the owner a chart to find agents in, but the chart names the missing target first. Without that line the fallback looks exactly like the unscoped chart this issue exists to prevent, and the owner would reasonably report the fix as not deployed.

A cycle the root sits inside keeps its header, because the back-edge leaf inside the subtree needs it. A cycle above the root isn't in the subtree, so it doesn't print. Detail still answers for anyone the owner names; only a bound thread gets the outside-the-team note, and an unknown name keeps whichever scope the chart had. Footnotes print as their own paragraph after a blank line, in one place, so the next footnote can't reintroduce the fold.

# Acceptance Criteria

- An unbound `!who` on a bridge whose agent sits under the coordinator charts that agent's subtree alone, with no coordinator, no sibling seat, and a blank line before `Details:`.
- A bound thread charts the same subtree with its root marked, however long the chain above it, and the live probe pays only for agents whose lines will be posted.
- A vanished binding never widens. A bridge target that isn't registered still shows everyone, opening with a line that names the missing target so the fallback can't be mistaken for the old unscoped chart, and an empty registry still says so under the same line.
- A cycle inside the subtree keeps its header and back-edge leaf, while a cycle above the root doesn't print.
- Collapsed, unchecked-bridges, `Details:`, `Sub-team:` and `Inspect:` each start after a blank line, and the body stays inside its line and byte budgets.
- Unknown and stopped `!@NAME` answers keep the scoped chart, help text and the guides describe the new scope, and no harness cell moves.

# Notes

[galaxy_preview_int] Delivered in agentctl 0.28.3, stacked on #3127 chat-who-effective-tree so the subtree reads the display-parent map rather than the raw manager edges, and so the legend removal that commit already made isn't made twice. Focused verification only, with no broad gate, as the coordinator directed. Nothing was posted to a live channel and the other host wasn't touched, so the repaired chart is proved by renderer probes and admission fixtures rather than observed live; the deploy and the owner's own look remain the coordinator's.

One consequence is worth naming plainly. A channel chart no longer shows disconnected cycles or other roots that sit outside the current agent's subtree, because that's what asking for the subtree alone means. `!who NAME` still reaches any of them directly, and a bridge whose target is the designated coordinator still charts everyone the control tree places under it.
