---
title: 'big-picture-glossary-program: Discuss grounds cheaply, the coding agent defines the rest, and the owner doesn''t watch'
status: open
priority: 0
issue_type: epic
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T13:05:03.007767678+00:00
updated_at: 2026-12-25T13:05:03.007767678+00:00
---

# Description

[galaxy-preview mu-bigprogram] The owner approved this program on 2026-12-25 and asked for persistent work through multiple phases until there's a mature product, rather than a one-off document. Mu-bigprogram is that lane. Phase one stays with the lane already carrying it, so this epic claims no Daily work of its own.

Discuss and Big Picture share an evidence and glossary engine without sharing a presentation. Discuss is a quick index into the important unread messages in one channel, while Big Picture is a slower coding-agent answer in the primary chat, written as semantic prose with links at the claims they support. A global picture across teams stays coordinator behaviour, so no cumulative Daily and no cross-team glossary belongs in the product.

The route matters most. An earlier design made the coding agent a switch-gated remainder: the resolver stayed cache-only, and misses, cycles and ambiguities went to the owning agent only where somebody had enabled asking. The owner's original idea was the other way round, because the actual coding agent has all the context and vibe-talk may not share a machine with it. So the coding agent is primary for every definition Discuss can't ground cheaply, asked over the same chat, in system traffic the owner doesn't see unless they ask for it.

# Design

The queue, in order:

1. #3447 daily-understanding-metric, per-channel Daily plus the metric, in flight in another lane and not duplicated here.
2. #3450 big-picture-skill, the read-only skill, which goes first beside phase one because it touches skills and docs rather than the vibe-talk tree.
3. #3451 summary-shared-homes, one home apiece for citations and windowing.
4. #3452 glossary-resolver-calibration, one resolver with edges and honest dangling reasons, plus the calibration cycle.
5. #3453 vibe-talk-system-messages, hidable infrastructure traffic.
6. #3454 chat-system-sender-class, a narrow bridge admission class for that traffic.
7. #3455 definition-requests-weekly-thread, precise requests and sourced answers.
8. #3456 dated-glossary-definitions, definition sites and redefinitions over time.
9. #3457 understanding-metric-report, the metric in the daily measurements report.

Cheap means a reviewed entry whose dependencies close, a learned entry whose source still links, a reference that resolves directly, or a source that explicitly defines the term. Several usages and a confident small model aren't cheap grounding, because that's a guess with a link attached. Vibe-talk therefore asks instead of coining, and the answer still needs a source that links.

One check changed the shape of this work. As the bridge stands, a vibe-talk bot post wouldn't reach the coding agent at all, since an ordinary channel admits only permanent owners and active grants. Nobody has seen that fail because Daily has never run live and asking has always been false. That's why hiding and the sender class land before any request posts.

Work IDs and a shared planning skill stay outside this queue. Their separator, registry home and conventions still need the owner's decisions, so they're unstaffed follow-on here rather than phases pretending those answers exist.

The first skill eval left gaps that belong here rather than in scratch. Glossary lookup doesn't sort channel-scoped rows first, a legacy hit stops a channel learning its own version of a term, retrieval evidence isn't channel-scoped even though storage is, and the terms route doesn't enforce a channel when none is named. The issue that asked for channel scope also needs closing or rewriting, since the code settled its question more broadly and its own acceptance test is the one missing. Those are resolver-phase inputs, not a reason to widen the skill slice.

# Acceptance Criteria

- Each phase lands with its own cold review and one admitted exact gate, and a phase touching the page carries stills in its packet.
- The program reports what's mature against what's still prototype, in those words, and no phase claims live behaviour from a gate.
- Live enabling stays a separate decision for whoever owns live enabling. Nothing here enables a channel, restarts a live service, or changes a live asking switch.
- A term cheap evidence couldn't ground ends up defined by the coding agent with a linked source, or dangling for a stated reason a person can find.
