---
title: 'wtf-grounding-page: a popover shows whether a definition''s dependencies hold'
status: open
priority: 1
issue_type: feature
assignee: mu-bigprogram
labels:
- vibe-talk
- glossary
created_at: 2026-12-25T17:15:57.493150676+00:00
updated_at: 2026-12-25T17:15:57.493150676+00:00
---

# Description

[galaxy-preview mu-bigprogram] Split from #3452 glossary-resolver-calibration. The lookup response carries one definition and one source, and the popover treats every found definition as known, so a row explaining pidgin with more pidgin looks settled.

Showing grounding needs a bounded server-owned dependency list, because dangling terms aren't in the terms route and the page can't reconstruct them. The change touches the generated schema and TypeScript, the popover markup and styles, page tests and stills, which is why it doesn't ride with the resolver.

# Design

The response carries bounded dependencies with term, status, reason, origin and an optional source for one-click expansion. The synchronous request resolves a bounded closure and labels the remainder unattempted; a background job with polling would be its own feature, not a detail here.

# Acceptance Criteria

- Phone and desktop stills in both themes show grounded, dangling and unattempted dependencies.
- Page tests prove the popover never presents a dangling definition as understood.
- The generated contract is regenerated through its generator, never by hand.

## Note from the #3452 cold review

The terms route still serves a learned row whose source moved, without checking it, so page linking can present a dangling definition as known while the metric calls it ungrounded. Grounding the popover alone won't close that; the route has to answer for it too.
