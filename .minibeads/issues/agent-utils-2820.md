---
title: 'vibe-talk-paste-links-not-in-app: paste links in messages open externally instead of in the reader'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
created_at: 2026-12-05T08:40:00+00:00
updated_at: 2026-12-05T08:40:00+00:00
---

# Description

Owner-reported on mobile: paste links posted into a channel thread through the chat bridge do not open inside the vibe-talk app. Tapping one leaves the app for the phone's browser, where the internal paste address does not load. The same pastes open correctly from the Documents list, so fetching works; only the message tap misses.

The stored message is an ordinary bridge post: bullet lines, each a Markdown link `[<paste address>](https://<paste host>/<paste path>/P<number>/)` with a trailing slash. The real prefixes live in deployment configuration only; this file and the test fixtures use made-up hosts and paths. The server's document fold recognises all three pastes (the documents index holds them as `paste:P…` entries with that message as their mention), so recognition and fetch are not the failure. The live access log shows no documents request — neither the document read nor `POST /api/v1/documents/fetch` — around the owner's taps: the page never asked the server for the document.

Cause: the message renderer marks a link for the in-app reader in `mark_message_links` (`vibe-talk/src/render.rs`) by calling `documents::recognize_url(&href, None, &[])` — with an empty paste-prefix list. Paste addresses are recognised only under the configured `paste_url_prefixes`, so no paste link in a message body ever receives the `data-doc` mark. The page opens a link in-app only when that mark is present (`wireMessageLinks` in `web/src/view/shell/navigation.ts`); an unmarked anchor is followed externally. GitHub blob/raw and gist links are recognised without prefixes and are unaffected, which is why only pastes miss. A bare `P<digits>` rewritten by a `[render] reference_links` rule to a paste-view address is swallowed by the same hole.

The fetch path behind the mark is sound: the pastes are indexed, `fetch_one` admits indexed keys, and `PasteFetcher` runs the configured paste command. Had the tap been marked, the reader would have opened.

# Design

Server-only fix; the page already handles `data-doc="paste:…"` end to end (tap, reader open, fetch, Back to the linking message).

- Install the configured document prefixes in the renderer at startup, beside the existing render installs (`set_single_newline`, `set_reference_links`, `set_short_refs`): a `set_document_prefixes` taking `config.documents.paste_url_prefixes`, with a thread-local test guard mirroring `ReferenceLinksGuard`.
- `mark_message_links` passes the installed prefixes instead of `&[]`.
- Keep the render cache sound under the guard: add a prefixes stamp to the cached-body identity (the thread-name stamp precedent), so a body drawn under other prefixes is never served.
- Shape the install so a later document kind with its own prefixes feeds the same call rather than a second list.
- No web change and no new chrome: the existing reader surface is reused.

Out of scope, noted for follow-up: a paste address inside a fetched document renders external in the reader (the page holds no paste prefixes, by design); Google Docs recognition; other document kinds.

# Acceptance Criteria

- A bridge-shaped message (bot author, Slack markup, bullet lines, Markdown paste links with a trailing slash) renders each paste anchor with `data-doc="paste:P…"` and its `href` untouched. Red on main before the fix.
- Slack `<url|label>` paste links, bare paste addresses ending a sentence, and a bare `P<digits>` under a paste-view reference-link rule are likewise marked.
- With no prefixes configured the same address stays unmarked (recognition stays config-driven, no hard-coded host), and a paste address in a code span stays unmarked.
- A real-server browser walk at phone size (393x852, touch) seeds the bridge-shaped message, taps the paste link in the message, and the reader opens with the fetched paste content, with no navigation to the paste host; Back returns to the channel with the linking message in place. Red on main before the fix.
- Existing document-marking tests (GitHub, gist, message links, short refs) stay green; screenshot evidence for the changed surface at phone and desktop sizes accompanies the handoff, with a note of what the walk's assertions prove that screenshots cannot.

# Notes

Diagnosis with stored-message, index and log evidence is recorded in the lane report for this issue. The Documents list path already opens these pastes; this issue is only the message-tap marking. A sibling issue covers recognising further document kinds; its prefixes should arrive through the same renderer install. The in-reader paste gap noted under Design is a filed P2 follow-up.
