---
title: 'vibe-talk-mention-people-read: the server lists mentionable people from its cache so silent people can be picked'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T14:20:00-05:00
updated_at: 2026-12-06T14:20:00-05:00
---

# Description

[rhino-preview] #2859 vibe-talk-composer-at-autocomplete offers, in its first version, only people who have spoken in the messages the page holds. A person who has been mentioned but has not spoken in that window cannot be picked, even though the server already knows who the mentions in its cache name. The owner asked for @-targeting that reaches the people they mean; a target list missing silent people misses exactly the person who has not yet joined the thread.

This follow-up adds a server read that lists mentionable people from the message cache alone: everyone who authored a cached message in an allowlisted channel, plus everyone a cached mention names, with the display name the provider resolved. It spends no upstream reads and hands out no identities beyond people already present in the owner's channels.

# Design

One read answers, for a channel, the mentionable people the cache knows: account id, display name, and whether the account is a bot, deduplicated by account, most recently active first, bounded to a stated maximum. The answer is built from cached messages and the mention names already resolved for them; it makes no provider calls. A channel the reader cannot see answers the same refusal its other reads give, and no person from another channel leaks into the answer.

The composer popup then draws its candidates from this read, merged with the people the page already holds so the popup still opens instantly and offline from held messages. Ranking, filtering, picking, and send-time conversion stay exactly as #2859 defines them; only the candidate set widens. The reader's own accounts stay excluded.

The read is part of the page contract like every other answer the page consumes, validated the same way, and an older page without the read keeps working from held messages alone.

# Acceptance Criteria

- A person mentioned in a cached message but with no cached message of their own appears in the answer exactly once, with their resolved display name.
- A person who both spoke and was mentioned appears exactly once; a bot who spoke appears with the bot mark set.
- The answer for a channel holds zero people known only from another channel, and zero reader-owned accounts.
- Serving the read makes zero provider calls, shown by the provider call count staying exactly at its pre-read value.
- In the composer, typing the silent person's name offers them as a row, picking them and sending delivers exactly one real mention for them, and the drawn message shows their named link.
- With the read unavailable, the popup still offers held authors exactly as #2859 delivers: the same rows, the same counts.
- All checks are counts and exact values with condition-based waits; no check waits on a clock or sleeps to synchronise.

# Notes

Filed with #2859 vibe-talk-composer-at-autocomplete as its named follow-up and kept at P0 because it completes the same owner ask. The bound on who can be mentioned stays the one the contract already argues: only people and bots present in allowlisted channels, never a general directory of the workspace.
