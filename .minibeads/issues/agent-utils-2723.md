---
title: 'vibe-talk-summaries-agent-cert-named: an agent certificate in place of the user''s is named in healthz and the summaries banner, not shown as a raw 403'
status: open
priority: 1
issue_type: feature
assignee: mu-summhealth
labels:
- vibe-talk
- summaries
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T21:04:00-05:00
---

# Description

Summaries authenticate with the client identity file set in `summaries.llm.client_identity_file`. When that path resolves to an agent certificate instead of the user's, the model gateway answers 403. healthz and the summaries banner then show the raw 403 and do not say why.

# Design

- Resolve the configured identity path's link target, and recognise an agent certificate by the configured agent-certificate location.
- Then healthz and the banner say: `summaries blocked: the user certificate is replaced by an agent certificate (link <configured path> -> <target>)`.
- Add a watch alert when that link changes, in either direction.
- Paths come only from configuration; nothing host-specific goes into the repository.

# Acceptance Criteria

- With a fixture config whose identity link points at a fixture agent certificate, healthz and the banner show the named message.
- A link change in either direction raises the watch alert, shown by a test.
- A user certificate leaves healthz and the banner unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Owner priority. Unstaffed.

Staffed 2026-12-03 with mu-summhealth.
