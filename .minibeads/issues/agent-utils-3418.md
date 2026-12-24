---
title: 'hide-channel: hide a channel from the picker without removing it from the server'
status: open
priority: 0
issue_type: feature
assignee: mu-parahold
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-24T00:34:42.577405807+00:00
updated_at: 2026-12-24T00:34:42.577405807+00:00
---

# Description

[spacecraft-preview mu-parahold] The owner asked for this at priority 0, in these words: "Also, I've decided that in the list of channels under settings I want the option to hide a channel as well as remove it if I remove it. I assume it will be completely removed from the server and for example agents using the vibe talk CLI will no longer be able to find messages from that previous work channel that is now deprecated. Whereas if I simply hide it, it will stop polluting my channel picker in the app but will still be available to search. In order to find the previously hidden channels, I suggest that if there are a non-zero number of hidden channels that we haven't hidden option in the channel picker and if you pick that it goes into a sub menu to actually pick which hidden channel"

Today's code already uses "hidden" for the opposite thing. Removing a configured channel records a durable server hide (#199 removable-config-channels): AppState stops answering for it, the cache sweeps its messages, and search, the voice agent and the CLI lose it. That state can't be reused here, and its user-facing name has to give way.

# Design

Hiding writes no channel state at all. It's a synced setting about the picker, where per-item display choices already live (#457 settings-server-side, as a document's starred/hidden state does), so it reaches open pages on the settings stream and every device converges with no new API. The server's list never changes, which is exactly why search and the CLI keep seeing the channel.

The bar's picker stays a native select, because a custom menu would give up the phone's own picker and type-ahead, but it carries one level at a time rather than an optgroup heading with every hidden channel still in the list. While some channels are hidden, the main level ends with "Hidden (n) ›"; choosing that chooses no channel, redraws the select as "‹ Channels" and the hidden ones, and opens it again. The channel being read rides as a hidden option where a level doesn't list it, so the bar always names it, and a search hit or a link into a hidden channel moves the picker to its level.

# Acceptance Criteria

- Hide stands beside Remove in Settings for every channel on the list, and steps aside on All channels. Settings' own picker still lists a hidden channel, and Show in picker puts it back.
- The picker offers Hidden only while some channels are hidden, and the submenu actually picks one. Leaving the picker settles it back on the channel being read, every channel hidden still reads, and Alt+arrows skip what's hidden without trapping the reader in one.
- The choice syncs: an open second device follows a hide and a show from the stream, and a corrupt or stale value hides nothing.
- The distinction is proved on one channel rather than asserted. Hidden, the server's search finds its messages and the cache-only CLI reads them, and its summaries stay. Removed, neither surface can find it.
- Channels taken off the server's list are called Removed in the interface, so the two verbs don't share a word.

# Notes

[galaxy-preview] Assembly with #3417 docs-channel-filter keeps one coherent picker,
because the submenu makes a hidden Documents scope reachable. The directory owns the channel facts and every option, while
the view on screen owns the subject: the Documents scope there, and the
channel being read anywhere else. Scope validity comes from the server's
channel list, never the level currently drawn, so browsing Hidden can't
widen a visible scope and only a removed channel sends Documents back
to All. All stands first at either level and includes hidden channels'
documents. A hidden channel picked from the submenu scopes the list,
leaving and Escape settle on that scope, another device's hide moves no
list, and Alt+arrows walk All plus the shown channels, leaving a hidden
scope for All going down or the last shown channel going up. iOS still
hasn't been checked: whether its wheel leaves the standing hidden option
out, and whether it reopens the submenu from code, remain unverified,
and no farm result should be read as claiming either.
