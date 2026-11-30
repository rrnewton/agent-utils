---
title: 'freshness-pill-blames-provider: the freshness pill says the chat service is slow when only the server copy is old'
status: open
priority: 1
issue_type: bug
assignee: mu-stalewords
labels:
- vibe-talk
created_at: 2026-11-29T20:52:00-05:00
updated_at: 2026-11-29T20:52:00-05:00
---

# Description

On the open-source instance the page said the chat service is slow to load. Loading the page only talks to the vibe-talk server; it talks to no provider hosts. The wording is not accurate.

- The pill state `slow` is set in `web/src/core/sync/timelineread.ts` (`freshDecision`) when the server's `as_of` is more than `STALE_AS_OF_MS` (2 min, `core/sync/freshness.ts`) behind and no refresh failure is reported.
- `web/src/present/rows/noticetext.ts` (`staleWords`) then says "<Service> is slow to answer · showing messages from <at>".
- So an old `as_of` alone blames the provider with no evidence. The server may simply not have refreshed (a cache serve, a restart, the refresh schedule).
- `web/src/core/api/failures.ts` says "<Service> is slow to answer right now." only for 504/408/timeout, which is fine and does not change.

# Design

Design note first; no code before the coordinator's word.

- The stale wording states the fact, short, for example "Showing messages from <at> · the server last read <Service> <N> min ago". The design note proposes the exact words per state.
- The provider is blamed only when the server says a provider read timed out or was refused. Where the page cannot tell today, the server reports why `as_of` is old (refreshing / provider timeout / provider rate limit / not scheduled). That is a contract plus server change: the design note names the field, its values, and what an older server (no field) shows — the neutral wording, never the blame.

# Acceptance Criteria

- Unit tests over `staleWords` and `freshDecision` for every state: fresh, stale with no reason, stale with each server reason, a refresh failure, and an older server without the field. Red on main wherever the wording blames without evidence.
- One still each on phone and desk, light and dark, of the stale notice, before and after, with the BUILD.txt stamp beside the stills. Local fixtures only; never the live page or any live server.
- If the server changes, a server test for the reason field, and the gate covers the vibe-talk Rust.

# Notes

Owner fast track (owner via liaison, 2026-11-29). Assigned to mu-stalewords.
