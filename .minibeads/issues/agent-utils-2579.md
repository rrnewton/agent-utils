---
title: 'shortref-top-level-message-dead-link: a short link to a top-level message opens a placeholder address that never loads'
status: closed
priority: 1
issue_type: bug
assignee: mu-shortref
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T19:11:00-05:00
updated_at: 2026-11-30T04:41:00-05:00
---

# Description

In vibe-talk, tapping a `:email:` short link to a TOP-LEVEL message (a channel root, not a thread reply) opens the browser at `https://shortrefs.invalid/message/<channel>/<message>/`, a placeholder address that never loads. Links to thread replies and `:thread:` links work.

Cause, in the server renderer (`vibe-talk/src/render.rs`):

- `short_ref_url` draws a message link as `SHORTREF_HOST/message/{channel}/{message}/{thread}` with `thread = unwrap_or_default()`, so a top-level message (whose resolved thread is `None`) ends in an empty segment.
- `short_ref_link` splits that path, filters out empty parts, and matches only `["message", channel, message, thread]` (4 parts). A top-level message gives 3 parts, nothing matches, and `mark_message_links` leaves the raw `shortrefs.invalid` href in the page.

So the one case with no thread is the one case the reader-back cannot read, and the internal placeholder address reaches the page as a tappable link.

# Design

- `short_ref_link` accepts `["message", channel, message]` as well, with thread `None`, producing the same in-app deep link a thread-reply reference produces minus its thread part (`?c=..&v=all&m=slack:C:M`, plus `data-msg`), so a top-level reference opens in-app exactly as a reply reference does today.
- No href may ever leave the renderer carrying `SHORTREF_HOST`: in `mark_message_links`, an internal address that matches no known shape becomes plain text under the `shortref-unknown` class, never a link. This holds for every shape the draw side can emit and for any internal address written into a message directly.

# Acceptance Criteria

- A `:email:` and a `:msg:` reference to a top-level message render the in-app deep link (`?c=..&v=all&m=slack:C:M`) plus `data-msg`, matching what a thread-reply reference produces today; red on main, green with the fix.
- A property-style check over thread reply / top-level message / `:thread:` / unresolved / malformed references: no rendered output ever contains `shortrefs.invalid` (or `SHORTREF_HOST`) in any attribute or text.
- A page walk on local fixtures only: tapping a top-level `:email:` link opens the message in-app with no navigation off the page (one before/after still of the tap result).

# Notes

Owner fast track: the owner asked at 7:11 PM ET on 2026-11-29 (liaison 1306). Assigned to mu-shortref. Local fixtures only; never the live page or server.

## Resolution

Fixed and live. `short_ref_link` accepts the 3-part message form (thread `None`); `short_ref_url` no longer emits the trailing empty segment; an unmatched `SHORTREF_HOST` address becomes `shortref-unknown` plain text in `mark_message_links`, never a link. Landed as 759115637 (tests), 54fbe016e (fix) and 81cf0e0e0 (browser walk); the landed change's files are identical to the gated ba42b7ce3. The owner gate on ba42b7ce3 passed with no failed, incomplete or known-red steps. Live in 81cf0e0e, deployed 2026-11-30 at 4:26 AM ET, with a clean 15-minute watch (0 errors, 0 restarts).
