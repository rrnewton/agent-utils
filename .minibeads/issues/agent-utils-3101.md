---
title: 'dreaming-wiki: nightly dreaming, a wiki with owned search, and a sliding window'
status: open
priority: 2
issue_type: feature
labels:
- docs
created_at: 2026-12-14T21:58:23+00:00
updated_at: 2026-12-14T21:58:23+00:00
---

# Description

Owner planning request: no punitive process enforcement on coordinators;
process violations are feedback that AGENTS.md and skills do not prioritise
the right information. Plan a nightly dreaming phase that organises
information into a wiki instead of a graveyard of docs, selects a small wiki
tool with good paragraph, section and article keyword search, files old
ai_docs behind a sliding window of the most relevant and recent information,
prunes skills regularly, and considers mutable versus stable AGENTS.md.

The governing plan is `ai_docs/plans/2026-12-14-dreaming-wiki.md`. It is a
proposal until the owner has seen it; no maintainer or owner approval is
claimed, and no code beyond a measured manual first slice starts without
that word.

# Acceptance Criteria

- The plan is reviewed by the owner, and the first slice is the schema, the
  search tool over today's corpus, the eval questions, and one manual
  dreaming pass over one cluster, measured before and after.
- Search returns paragraph, section and article units with path, heading
  trail, date and status; the default scope is the sliding window and
  archived material is one flag away.
- Every wiki claim carries provenance; stale claims are invalidated, never
  silently deleted; diffs are capped and gated.
- No nightly automation and no AGENTS.md rewrite until the measured first
  slice says the dream helps.
