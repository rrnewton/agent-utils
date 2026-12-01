---
title: 'chat-reply-slack-header: an optional header naming what a reply answers (deferred, default OFF)'
status: open
priority: 3
issue_type: feature
labels:
- agentctl
created_at: 2026-11-30T22:00:00-05:00
updated_at: 2026-11-30T22:00:00-05:00
---

# Description

[watermelon-full-preview] Owner, 2026-11-30: a Slack header line naming what a reply answers is acceptable later as an add-on to #2629 chat-reply-carries-reply-to, only if there is not already quoted text at the beginning of that reply. Deferred; filed only. Default OFF.

# Design

Configurable and off by default. When enabled, a `chat reply` post whose text does not already open with a quote, and which is not posted immediately after the message it answers, gains one header line naming the answered message (its link where one can be built from local state). The two suppression conditions are both required checks, not preferences: an opening quote suppresses the header, and direct adjacency to the target suppresses the header.

# Acceptance Criteria

- With the setting off (the default), reply posts are byte-identical to #2629 behaviour.
- With it on, a reply that opens with quoted text carries no header.
- With it on, a reply posted immediately after its target carries no header.
- With it on, any other reply carries exactly one header line naming its target, and no network call is made to build it.

# Notes

Depends on #2629 chat-reply-carries-reply-to for the target id. The vibe-talk arrow itself is #2630 chat-reply-page-arrow. Do not build until the owner re-raises it.
