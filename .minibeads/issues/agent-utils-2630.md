---
title: 'vibe-talk-reply-to-back-arrow: the reply-to back-arrow for relay replies, in long threads and Discuss'
status: open
priority: 1
issue_type: feature
labels:
- vibe-talk
assignee: mu-replylink-page
created_at: 2026-11-30T19:00:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[watermelon-full-preview] Owner, 2026-11-30: replies are not linked back to the messages they answer, and with a dozen topics juggled in one thread the reader cannot tell what a reply answers. The page already draws a back-arrow on a reply from its `reply_to` pointer and jumps to the answered message (`#204 reply-arrow`), but replies posted by the agentctl relay carry no such pointer, so no arrow is drawn for them. This issue is the page half: read the pointer the relay now files and draw the same arrow, in long threads and in Discuss. The relay half is `#2629`.

# Design

- Fixed contract (from `#2629`, approved): a Slack reply post carries one metadata object `{"event_type": "vibe_talk_op_key", "event_payload": {"reply_to": "<ID>"}}`, nothing else in the payload. `<ID>` is the snowflake-shaped message id the page keys rows by (`message_id_from_ts`). The server's existing read already returns that value verbatim, so no new server read is needed; a payload without a key the server matches on stays inert for that matching, and transcript classing is unchanged. Discord needs no metadata: its native reply fills the pointer. A post without a target carries no metadata, and a post without the pointer draws no arrow, as today.
- The arrow tap goes through the one shared landing entry point (`#2617`), which places the answered row and holds it in place; this change adds no hold of its own. The jump keeps the page's keep-your-place rules, and the way back returns to the reply.
- The two known timestamp vectors for the id encoding are pinned in a server test with a comment naming the relay's copy, so drift in either copy fails both sides.
- Verification uses fixture posts carrying this metadata (a cross-read fixture: a Slack message JSON with this metadata resolves to the right row's arrow), never a live page, a live bridge, or a live-server request.

# Acceptance Criteria

- A fixture reply carrying the contract metadata draws the back-arrow, and a tap lands on the answered message through the shared landing entry point, in a long thread and in Discuss; the way back returns to the reply.
- A fixture post without the metadata draws no arrow, unchanged from today.
- The cross-read fixture test passes: the metadata above maps to the right row's arrow.
- The id-encoding vectors are pinned in a server test naming the relay's copy.

# Notes

Stacked after `#2629` (the relay contract) and `#2617` (the shared landing entry point). Local fixtures and scratch bridges only; never post as the owner. A Slack metadata header on the reply itself is `#2631`, deferred and off by default, and is not part of this issue.

## Reconciliation 2026-12-17 — long thread proven, Discuss never walked

The relay contract, the id vectors and the cross-read are in
(74bb6a9049; a_relay_reply_carries_only_reply_to_and_reads_back_as_that_reply
in src/slack/client.rs), and a post without the pointer still draws no
arrow. The long-thread leg is well proven: a unit walk through the one
target landing in tests/js/view/channel.test.mjs, and
tests/reply_jumpstay_browser.py tapping the arrow in a 1,200-message fixture
with the target held to 0.5 px per frame while rows load above and below it.

Residue: the Discuss leg. No test covers a relay arrow with Discuss open,
and view/catchup/ has no arrow code, so the claim rests on Discuss being a
sheet over the same list and replyarrows.ts cutting the foot for it. One
fixture walk — arrow tapped with Discuss up, answered row landed and held
in the visible area above the sheet, Back to reply returning — closes this.
