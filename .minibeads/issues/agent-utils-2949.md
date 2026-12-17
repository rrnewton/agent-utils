---
title: 'vibe-talk-channel-add-slow-slack-timeout: adding a channel waits on Slack (directory pages, add probe, cold enter read) and the client gives up at 20 s'
status: open
priority: 0
issue_type: bug
labels:
- vibe-talk
- cache
created_at: 2026-12-08T21:00:00Z
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner report (2026-12-08): on the phone PWA, adding a channel took long and popped a warning that Slack did not respond in 20 seconds. The client should never wait on Slack: the newest small batch should come from the vibe-talk server's copy in one small request, with the window expanding behind it.

Log evidence (devbig030 instance, release e76cc314, 2026-12-08): the directory list paginates `users.conversations` at about 1.2 s a page (directory reads 2.2-10.7 s); `POST /api/v1/channels` took 12,730 ms (registration plus its readability probe upstream); the first `enter` timeline read of the just-added channel answered `served_from="upstream"` in 43,047 ms. The page gives up on a timeline read at 20,000 ms (`CHANNEL_READ_TIMEOUT_MS`), so the reader sees the slow-service warning while the server is still scanning upstream through the Slack rate-limit budget (30 s waits on `conversations.replies`). Warm reads are not the problem: 2,634 of today's timeline reads answered cache-first in 10-85 ms.

The cold leg is #2848 cache-miss-at-once (still open): `vibe-talk/src/ops.rs` awaits the upstream read past the stand-in deadline when the copy holds nothing servable. #2845 (Discord All/Threads answer from the server copy, 57f2d260b0) does not cover the Slack cold enter read, and #2862's loading choice is landed on main but not deployed.

# Design

Implement the #2848 shape on the timeline read path both providers share: a read the copy cannot answer returns at once with a dated page that says the copy holds nothing yet and a refresh is under way; exactly one behind read runs under the refresh claim; when it lands, its rows publish by live event so the page renders them with no second read. Refusals the copy may not hide (expired cursor, access answers) keep today's path. Fail-fast reads keep their contract.

Also trim the add path's waiting where the evidence shows it: the registration probe should not scan history synchronously when the behind read will fill the copy anyway; the directory list's pagination stays server-owned and cached as today.

# Acceptance Criteria

- Cold copy, fake upstream never answers: the first enter answer renders (dated, refreshing) before upstream release; exactly one behind read started; no client read waits on upstream.
- On upstream release, rows render from the live event with no additional client timeline read.
- A second concurrent reader of the same cold view starts no second upstream read.
- Expired-cursor and access refusals still reach the page and recover as today.
- Server contract tests pin the cold answer's shape; page tests pin the render and the event fold.
- Browser stills (phone/desktop, light/dark) show the dated refreshing state and the landed rows.

# Notes

Diagnosed from instance logs in vt-req1-slow-channel-add. Related: #2848 cache-miss-at-once (this defect's design), #2846 serve-off-upstream-first, #2845 Discord cache answer, #2862 windowed lists, #2797 channel-add-state (the add's one rate-limit wait), #371 channel-search-hash (directory listing cost).

## Residue (2026-12-17 reconciliation)

The behaviour shipped in two halves: this issue's chain (`2fb9f37a95` and
follow-ups) stopped the add check and directory waiting on Slack, and #2848
cache-miss-at-once made the cold enter read answer dated and empty at once,
with one behind read publishing by live event and refusals still reaching
the page (`vibe-talk/tests/cache_miss_at_once.rs`). One clause remains: the
phone/desktop, light/dark stills of the dated refreshing state and the
landed rows. The add walk's stills show the Browse panel, not a cold
channel filling in. Close this once those stills exist.
