---
title: 'glossary-resolver-calibration: one resolver closes over dependencies, and usage alone isn''t a definition'
status: closed
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
depends_on:
  agent-utils-3451: blocks
created_at: 2026-12-25T13:05:03.018181920+00:00
updated_at: 2026-12-25T20:16:09.559321514+00:00
closed_at: 2026-12-25T20:16:09.559321404+00:00
claimed_at: 2026-12-25T17:38:49.181967929+00:00
claimed_until: 2026-12-27T17:38:49.181791543+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase four of #3449 big-picture-glossary-program. The glossary cycle exists, but it stops after one step: `glossary_lookup_answer` tries reviewed and learned hits, retrieves candidates, and makes one model step, without looking at the terms inside the definition it just accepted, recording dependencies, detecting a cycle, or checking whether Discuss could actually use the result. A row that explains one piece of pidgin with three more counts as known.

The calibration half is scattered the same way. Candidate extraction, the unknown-terms cycle, warm-up ranking, the warm-up fingerprint and the pending question sit across `catchup.rs`, `http/api.rs`, `glossary.rs` and `daily.rs`, so Daily contains the feedback loop as private logic instead of scheduling it.

# Design

One resolver module owns reviewed and learned lookup, retrieval buckets, the sourced extraction, dependency closure, edges, and the reasons a reference dangles. WTF?, Discuss, Daily and Big Picture evidence differ only in seeds, scope and budget, and a surface may spend less without meaning something weaker by "understood." The metric's pure closure and candidate extractor move in whole, since they were written with no I/O for exactly that.

Cheap grounding gets its boundary here. A reviewed entry, a learned entry whose closure holds, a direct reference, and a source that explicitly defines the term are cheap. Usage-only evidence becomes a miss carrying good source messages, because #3455 definition-requests-weekly-thread asks the coding agent instead of letting a small model coin a meaning. Budget exhaustion stays unattempted rather than unknown, and caps move to the resources that actually cost: model calls, definition requests and time, in validated configuration.

One calibration module sits beside it, owning candidates, warm-up selection that takes closures whole, the fingerprint, pending requests and recurrence splits. Daily schedules calibration and files its receipt. Sequence matters too: ground the deterministic candidates before summarizing, then check the model's unknown list and the terms the summary itself used, with one bounded repair pass and no loop.

# Acceptance Criteria

- Fixtures cover a chain reaching plain English, a cycle, ambiguous scope, a definition written in pidgin, a deictic reference, a moved source, usage-only evidence, and a budget stopping mid-chain. Each checks the edges, the dangling reason, and that unattempted work stayed unattempted.
- The same seeds through WTF? and Daily agree on meaning even when their budgets finish different amounts.
- A WTF? press returns the selected term as soon as it's sourced and shows whether its dependencies are grounded, rather than presenting a one-step result as understood.
- No definition request posts in this phase, because hiding and admission haven't landed yet.
