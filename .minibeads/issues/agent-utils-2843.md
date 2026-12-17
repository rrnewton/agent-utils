---
title: 'vibe-talk-decoupling-invariant-audit: refresh speed must not depend on upstream'
status: open
priority: 0
issue_type: task
labels:
- vibe-talk
- cache
created_at: 2026-12-06T12:30:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Owner request, 2026-12-06: refresh should be "very fast ... proportional to the round trip speed between the client and the vibe talk server, which would be completely independent of any upstream communication with discord or slack". The owner calls this decoupling the prime directive, and asked for a fresh audit of every code path against it. The evidence: on the Discord deployment the page showed a toast "Discord did not answer within 20 seconds", a pill "Discord slow to answer", and no message newer than about 13 hours old, while upstream was slow. The same was reported on the Slack deployment.

This issue records the audit. It is read-only work: no live server was read, nothing was built or run. The audit read the client (`vibe-talk/web/src`), the server routes, message cache and refresh scheduler, and both backends separately, at one fixed commit of main, with every claim tied to the lines that prove it. The deployment facts that could not be settled from the repository (host, build, and configuration of the Discord instance) are recorded as unverified; the code findings stand regardless, and a build lagging main only worsens them (a build before #2582 freshness-pill-blames-provider blames the provider in the pill on weaker evidence; a build before #1227 poll-storm-stale-thread additionally lets page reads drive upstream reads).

## The invariant, operationally

For every path from page load or a refresh trigger to the first rendered row: the row must be renderable from what the client holds plus at most client-server round trips; no Slack or Discord call may sit on that critical path. The server answers a page read from its own copy at once and refreshes upstream behind the answer, on its own schedule. A slow upstream may make the copy old; it must not make the answer slow, and it must not stop newer rows the server already holds from being shown.

## Path findings in brief

Twenty-four paths were traced: cold load with and without saved device rows, background poll, pull to refresh at both ends, visibility return, the Newest chip, thread open, channel switch, view switch, cursor-expired recovery, live message/edit/delete frames, stream reconnect and replay, stream reset, stream attach gating the reopen read, both side-column reads, the counts read, step back, jump to a message, server search, the non-threading `/page` view, Documents first paint, and the Discuss catch-up.

Decoupled, checked: saved device rows paint before any request; view and thread switches draw held rows before any read; a live message frame draws its own row before any read; stream attach is a server-local subscribe with a bounded replay tail, no upstream; the Newest chip is a pure scroll; around and server search are cache-only; and wherever cache-first applies, the answer is at once with the upstream read behind it on the server's schedule, published by live event (#1227's decoupling holds there).

Coupled, found: every path that reaches a timeline read whose copy cannot answer waits on upstream — to the backend's 90 s budget server-side and the client's 20 s give-up. The toast is the client's own 20 s bound (`CHANNEL_READ_TIMEOUT_MS`, `within()` in the api client), not a server sentence; the pill's "since" instant is when the rows on screen were last current, so hours-old rows behind a slow upstream read exactly as the owner saw. The full path table, with the entry point and proof lines per path, is the audit this issue summarises; its eight violations are filed separately below.

## Backend comparison in brief

Discord and Slack route differently at exactly the point that matters. Slack's All is synthesised from the copy (Main plus each root's held replies) and its thread list is built from the copy's thread records, so both answer cache-first when the copy's gates pass. Discord's All has no cache scope and no synthesis, and its thread list is Slack-only in the copy's code, so neither ever answers from the copy. Main and one thread answer cache-first on both backends when held. A Slack channel narrowed to one thread never answers from the copy. Upstream, Discord All is thread inventory plus every thread's messages with the slowest gating the page, under a 90 s budget; Slack All is a history page plus per-root replies, answering partial rather than failing whole. Live ingestion is off by default on both.

## Violations filed from this audit

- #2845 discord-all-cache-answer: Discord All and Threads have no cache answer at all (the owner's path).
- #2846 serve-off-upstream-first: decoupling is opt-in; serve off, read scope, or no cache table means upstream-first with no bound.
- #2847 held-gates-dated-answer: held gates (verification pending, suspect or partial rows, unrouted channel) silently demote a warm copy to upstream-first.
- #2848 cache-miss-at-once: a read the copy cannot answer waits for upstream instead of answering dated and empty at once, then publishing.
- #2849 slackthread-place-cache-first: narrowed Slack channels and place/reply-place reads have no cache-first.
- #2850 older-step-no-wait: a step back waits 1.5 s on upstream before answering pending; unheld jumps repeat that per step.
- #2851 page-route-cache-answer: the non-threading `/page` path has no stand-in for page callers.
- #2852 documents-held-first-paint: Documents first paint fetches upstream, bounded at 15 s.

# Design

This issue is the audit record and the parent of the eight fixes; it carries no code of its own. Each violation issue carries its own design. Two sequencing facts from the audit bind the fixes: #2845 discord-all-cache-answer is design-first (what "verified" means for a Discord route, how an incomplete copy is labelled dated with its reason named, and how the upstream read stays behind on the server's schedule), because Discord's All completeness is today "never proven" in the copy's rules and the fix must state what proof replaces it rather than weakening proof silently. #2846 serve-off-upstream-first changes the serve default and the write-scope rule for serving, which is security-relevant for read-scope tokens and background refresh writes; it gets its own design review before code.

Every fix is tested load-invariantly (owner rule: count requests and their order, no wall-clock assertions): a fake upstream that never answers until the test releases it, asserting zero upstream completions before the first rendered row, exactly one scheduled behind read, and publication by live event after release.

# Acceptance Criteria

- The eight violation issues above are filed and each is closed by its own fix or an explicit owner decision recorded on it.
- For each fixed violation, its load-invariant test is red before the fix and green after, with no wall-clock assertion.
- A re-audit of the path table after the fixes shows no path whose first rendered row waits on upstream; any path left bounded (upstream wait with a fixed short bound) is named here with the owner's acceptance recorded.

# Notes

Prior work read fresh for this audit, not trusted: #1227 poll-storm-stale-thread (page reads no longer start upstream reads; server-scheduled refresh publishes by live event — present and holding where cache-first applies), #2059 vibe-talk-ui-latency-architecture-review (fetch-gated first paints), #384 cache-serve and #622 cache-first-reads (the design being audited), #2582 freshness-pill-blames-provider (the pill's evidence rule on this same deployment). Deployment host, build and configuration of the Discord instance are unverified; no live server was read for this audit, and no other team's unit or config was read.

## Residue (2026-12-17 reconciliation)

The fixes mostly landed: #2845-#2848 are closed, #2849-#2852 have
implementations recorded in their files, and a Dec 10 re-audit filed
#3200-#3207, whose fixes also landed. This parent stays open because its
own acceptance isn't met yet. The 2026-12-17 reconciliation closes
#2849-#2852 and #3200-#3207 on their fixes, but red-before evidence
isn't collected for all eight, and nobody has re-run the path table after
the Dec 10 fixes to show that no first rendered row waits on upstream. That
final table also has to name the bounded waits that remain on purpose —
Documents freshness and explicit download at 15 s, #3207's accepted
poll-bounded cases — with the owner's acceptance recorded here.
