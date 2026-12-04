---
title: 'agentctl-image-send-unsubmitted-paste: an image send leaves its own paste unsubmitted and then blocks every later delivery'
status: open
priority: 2
issue_type: bug
assignee: mu-watchlock
labels:
- agentctl
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

An `agentctl send` with an image into a Claude Code pane left its own paste unsubmitted in the composer: `[Image #N][Pasted text #M +6 lines]`, under agentctl's own sender header. agentctl then refused every later delivery (`composer already holds unsubmitted text`), so 16 messages were held for about 12 minutes. `agentctl watch` called it a person's draft. One Enter fixed it.

# Design

- The image send path submits its own paste, or rolls it back.
- agentctl recognises its own sender header as its own draft, not a person's.
- `watch` names the draft's header line.

# Acceptance Criteria

- With a fake pane, an image send ends submitted.
- A leftover draft under agentctl's own header is recognised and submitted or rolled back, while a person's draft still blocks delivery.
- The watch notice names the draft's header line.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-watchlock, after #2683 (a Muse editor paste left in place). Related: #2683.
