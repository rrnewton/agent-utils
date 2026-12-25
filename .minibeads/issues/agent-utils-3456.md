---
title: 'dated-glossary-definitions: an old message gets the meaning it had when it was written'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
depends_on:
  agent-utils-3455: blocks
created_at: 2026-12-25T13:05:19.593779319+00:00
updated_at: 2026-12-25T13:05:25.943353069+00:00
---

# Description

[galaxy-preview mu-bigprogram] Phase eight of #3449 big-picture-glossary-program. The glossary should answer where a term was defined, what it means now, and what it meant when an older message was written. Today it keeps whichever meaning it learned last, so an old message read today gets glossed with today's meaning, and rotation can drop the evidence entirely.

This phase comes after definition requests on purpose. A dated store built before the coding agent starts answering would have nothing to date but guesses, while an answer envelope already carries a definition site, a scope and a date.

# Design

Definitions become append-only events and the live view gets derived. One event carries a stable id, the term as displayed, its scope, the definition, its site as a message or document section, who or what wrote it, reviewed or learned, when it was recorded, what it supersedes where somebody said so, and the terms its own text depends on. Edges belong on the dated event, because a closure can change when a dependency is redefined even when its own words don't.

Use needs its own record, since a definition's dates and a term's dates aren't the same thing. First and latest observed use per scope, each with its source, and the page says "first seen" instead of pretending to know more. A meaning's interval is honestly the span between one accepted definition site and the next, plus the uses inside it.

Detection proposes and never decides, because an automatic redefinition is a wrong gloss with a timestamp. An explicit later definition site that disagrees is the strongest signal, followed by the defining plan changing, usage moving, and a WTF? press or recurrence suggesting the standing gloss is stale. The coding agent that owns the term accepts learned terms, a person keeps reviewed ones, and the decision keeps its citations either way. Accepted redefinitions supersede rather than overwrite, and #2234 vibe-talk-glossary-term-index belongs in the same conversation.

# Acceptance Criteria

- Fixtures with a term defined, used, redefined and used again check the current view, prior meanings with their dates, and the meaning offered inside an old message.
- Reviewed entries win in every view and at every date, and a learned redefinition of a reviewed term stays a proposal.
- Rotation can't delete definition history, and today's rows migrate with intervals honest about when recording started.
- Detection is measured on real lookup-log misses through the replay tool before anything turns it on, with precision mattering more than recall.
