---
title: 'provider-name-from-backend: the page and server name the chat service that actually serves the channel'
status: open
priority: 0
issue_type: bug
assignee: mu-provider
labels:
- vibe-talk
created_at: 2026-12-26T02:35:17+00:00
updated_at: 2026-12-26T02:35:17+00:00
---

# Description

[galaxy-preview mu-provider] CHAT172, an owner UI P0. On a Discord channel vibe-talk says "Slack is slow to confirm…", because the confirming branch of `outgoingStatusWords` in `vibe-talk/web/src/present/notices/outgoing.ts` hard-codes that name on fresh main `27bfc066a3d9`. The retry wording in the same function already takes a service parameter, so this isn't a missing channel for the name; it's a string that never asked. A browser test asserts the hard-coded words, which is why nothing caught it.

One string isn't the scope. Every user-visible Slack or Discord string in the page, and in server notices, errors, banners and status, has to name the provider that actually serves the channel or instance it describes, with that name coming from the backend trait rather than from a literal in presentation code or a page-side guess at the kind. Internal identifiers, configuration keys and accurate backend-specific documentation may stay as they are, since renaming those would make the code less honest, not more.

Deployment stays blocked on lead approval and the instance, in someone else's hands. That blocker doesn't delay this fix, and this issue doesn't claim a deploy.

# Acceptance Criteria

- A slow confirmation names Discord on a Discord channel and Slack on a Slack channel, proved on both backends rather than inferred from one.
- Every other user-visible provider string found by the audit either takes its name from the backend trait for the channel or instance it describes, or is named in the guard test's allowlist with a reason. The allowlist covers trait and backend-specific surfaces only.
- A guard test fails when a new hardcoded provider name reaches a user-visible surface, and it doesn't pass vacuously: a planted literal makes it red.
- Focused tests and the full voice_page suite pass, phone and desktop stills in both themes are opened and looked at, and mu-condor reviews the change cold before one admitted gate, which runs only after the coordinator grants it.
