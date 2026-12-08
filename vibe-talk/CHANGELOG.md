# Changelog

Every version of vibe-talk, newest first. The version lives in `Cargo.toml` and
here; the running server reports it in `vibe-talk --version`, in `/healthz`, at
the top of `vibe-talk doctor` output, and in Settings under Server.

How versions move (semver while below 1.0):

- **MINOR** for a feature or behaviour change you would notice: the interface,
  the sync model, a default, or a removed setting. A removed setting is a
  MINOR bump, and its entry says what to do instead.
- **PATCH** for fixes.
- The bump rides in the change that earns it, or in a bump commit landed right
  after a batch. A feature is not done until the version says it exists, so
  "make sure it is at least X.Y.Z" is a statement about features.
- Release tags come later, with their own tooling. Until then, this file and
  the crate version are the record.

## Upcoming

### 0.3.0 (unreleased)

What you get: the history mode goes away and full history is simply what the
page shows.

The decoupling set — #2845, #2846 (deleting the mode), #2848 — and full history
by default. Nothing here is released yet, and no version number moves until
this work lands; its bump rides in its own change. When it lands, the entry
will carry the upgrade note for the removed mode setting.

## 0.2.0 — 2026-12-08

What you get: search that covers the whole history honestly, a Discuss panel
that remembers, documents you can read in the app, more voices for read-aloud,
thread cards that say which agent a thread is pinned to, a go-to-message box,
and a version number you can check in Settings.

Upgrading from 0.1.0: replace the binary and restart. The message cache
migrates itself on first start, and your settings carry over.

**Reading channels and threads.** Thread cards keep their root's formatting
and carry their summary with the page (#528 thread-card-markdown-and-cap); a
reply to a plain message shows in its new thread at once, in every view (#466
reply-promotes-thread); packing a card leaves it exactly where it sits while
the cards below slide into the gap (#459 pack-keeps-card-still, #460
pack-gap-slide); a jump target — a bookmark, a link, a back-link — stays put
while rows load around it (#2617 vibe-talk-jump-target-stays-put). Typed
hashtags become labels you can filter by, from card chips, search and Settings
(#1825 vibe-talk-hashtag-labels, #1853 vibe-talk-labels-dropdown-pinned-builtin,
#2279 vibe-talk-post-facto-labels). Thread cards now say which agent a thread
is pinned to, struck through when a newer thread took the pin (#2812
vibe-talk-thread-card-bound-agent). A thread selected in All says so in a
floating mark naming it, whose × lets go (#2920
vibe-talk-thread-selected-mark). How much history loads is a per-device
choice — Lazy, Balanced or Eager (#2862). Quote-replying a post low on the
screen keeps the post whole above the reply box, which shrinks to the room
below it (#2119 vibe-talk-quote-reply-dock-keeps-post-visible). A page left
open across a deploy says it is running an older build and offers a reload,
instead of quietly showing the old interface (#529 page-build-stale-notice).

**Search and catching up.** Search runs on the server over the folded text of
the whole cached history, follows the view you are in, and says plainly what
was searched, where, and how far back, with no gaps (#603, #604, #605, #606,
#607 and #608 server-side-search; #578 search-status-clarity). "Search further
back" deepens the crawl for the channel you are searching (#608). The same
history is searchable from the command line (#1338 vibe-talk-search-cli), and
page links can name a view and one message (#462 webapp-deep-links). A
go-to-message box (Ctrl+Cmd+M, or the button in the open search bar) takes a
message number or link — including the mangled shapes agents produce — and
lands on that message, with Back returning to where you were (#2927
goto-message).

**Voice.** Read-aloud gained voices: a Wit.ai voice (#552 wit-tts-provider), a
local CPU voice (#561 local-tts-provider), and an ordered fallback chain so
one provider failing mid-message hands the next block to the next voice (#563
read-aloud-fallback-chain). A read that fails now stops and says why instead
of reading on in silence (#548 cloud-read-failures), and a lost read prepares
again and goes on (#487 read-aloud-recovery). A resumed call gets its recap on
the deployment's own bridge (#512 voice-recap-private-stack), and the voice
agent sends to a chat or coding agent only on an explicit ask (#511
voice-explicit-send-only).

**Summaries and Discuss.** Discuss is a panel you can resize, whose record is
saved on the server — reopening never re-summarizes — with grouped catch-up
summaries and linked citations (#1344 discuss-panel-resize, #1345
discuss-transcript-persist, #1350 discuss-summary-structure). Terms the
catch-up cannot explain are counted and can be looked up (#1351
discuss-unknown-terms-metric, #2189 vibe-talk-wtf-lookup-miss-diagnosis).
Summary cards wait for a thread's third message (#484
summary-card-threshold), and when summarising is degraded the page says so at
once and clears the warning when it recovers, without a re-read (#2722
vibe-talk-summaries-health-live-push) — the banner coming and going no longer
moves what you are reading (#2831 vibe-talk-summarizer-health-banner-jump).

**Documents.** Documents linked in chat get their own view and reader: an
index of what agents linked, fetched on demand, readable in the app with its
own toolbar, reactions and jumps into the discussion (#544
documents-view-design, #628 documents-index-server, #2266
vibe-talk-doc-reader-navigator-campaign, #2006 vibe-talk-documents-react, #2242
vibe-talk-documents-reader-toolbar). Private documents load with the
deployment's own login helper, and a failed fetch says what failed in the
app's own words (#1980 vibe-talk-docs-private-github-load, #2634
vibe-talk-docs-github-fetch-502).

**Providers, cache and sync.** What the page, the server and the chat service
each replicate — and how copies merge — is modelled and enforced, so a late
copy of an older version never replaces a newer one (#454 replication-model,
#465 replication-c6-op-key-marker, #473 replication-c7-server-versions). Page
reads answer from the server's message cache with the chat service behind the
answer (#622 cache-first-reads), Slack's live tail is ingested directly (#452
slack-live-ingest), and settings outside Screen and keys live on the server
and follow you to every device (#457 settings-server-side). A send the chat
service refuses says why and is never called unconfirmed (#444
send-refusal-reason), and a slow send that only looks failed is not posted
twice on Retry (#448 send-dedupe). A send the server accepted whose
confirmation is lost now asks again on its own instead of stopping, and
waiting sends count down to their next try (#2869
vibe-talk-sends-not-stuck-offline).

**Settings and appearance.** Settings gained an Appearance choice — Light,
Dark, System (#1845 vibe-talk-appearance-setting) — and a denser layout with
the channel selector in the header (#1815
vibe-talk-settings-density-and-channel-header). "Mark read on reply" and its
quoted-reply guards are settings you can see and change (#1537
mark-read-on-reply-settings). Per-channel history mode and crawl progress
live in Settings (#602 history-settings-and-limits).

**Setup and operations.** First run is guided: clear setup routes, a pairing
guide, a Welcome that explains the app, and Channel as the default view (#1780
vibe-talk-setup-routes-and-pairing-ux, #1781
vibe-talk-first-run-welcome-channel-default). `vibe-talk doctor` checks the
configuration before the first start and names each problem with its fix.
The health endpoint alerts when a route fails outright (#1848
vibe-talk-route-health-alert), and when the server posts as an account that
is not yours, the page and the health output name that account instead of
showing a raw refusal (#2723 vibe-talk-summaries-agent-cert-named).

## 0.1.0 — 2026-10-23

What you get: the first versioned build — the deployed baseline, tagged as
0.1.0 so later versions have something to be newer than (#456 vibe-talk-0-1-0).
