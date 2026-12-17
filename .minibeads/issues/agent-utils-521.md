---
title: 'server-side-search: search the server cache and upstream, with a truthful searched-back-to horizon'
status: closed
priority: 2
issue_type: epic
created_at: 2026-10-25T22:26:28.482387583+00:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[opus 5.5] Owner, 2026-10-25 15:03 PDT: the search-older button on Slack's All view said "Nothing in All matches that search — all of it is loaded" over "112 messages from <channel A>", which looked wrong. The owner asked for (1) accurate counts and completeness claims; (2) the same query sent to the server, which answers from its message cache and, past that, from the chat service, catching the page up with just the far-back hits rather than contiguous history; (3) one search language (quoting, AND/OR/NOT) with exactly the same results on the page and the server; (4) a clear, monotone 'searched back to <date>' horizon across the page, the server cache and the upstream service; (5) a pilot of what Slack, Discord and Google Chat support upstream, then a design and implementation plan shared with the owner BEFORE implementing.

Pilot and plan: ai_docs/transient/2026-10-25-server-side-search/README.md. Nothing is implemented yet; the plan's numbered questions are open for the owner.

[opus 5.5] 2026-10-27: every §8 question is answered (~/agent_scratch is private; the answers are summarised in the design doc). The build is an epic with one sub-issue per phase: #603 Phase 0 (honest scope, All without the ten-thread bound), #604 folded search_text and detail=none index, #605 the /search route and scope line, #606 results follow the view, #607 All channels and Show in channel, #608 Search further back. Upstream search is deferred, not ruled out.

# Notes

[spacecraft-preview] Closing the epic: every phase shipped and #603-#608 are
closed. The shared language and its differential landed in 2c53e57c8f, the
search routes and horizon in 2360e53067, the folded index in 6d6b74f1c7, and
the page's views, All channels and Search further back in 5a47af4a30.

Upstream search was deferred by the owner's 2026-10-27 answers, and it isn't
lost: open #645 upstream-search-deferred owns it, per provider, starting with
Discord's bot search API. Until that lands the scope line says "No upstream
search" and the server answers upstream as "none", so nothing overclaims.
