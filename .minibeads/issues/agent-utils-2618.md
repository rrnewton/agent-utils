---
title: 'vibe-talk-reply-dot-gathers: the blue reply dot gathers replies under the message instead of alternating jumps between children'
status: closed
priority: 1
issue_type: feature
assignee: mu-replydot
labels:
- vibe-talk
- ui
created_at: 2026-11-30T16:53:54-05:00
updated_at: 2026-12-02T17:00:00-05:00
closed_at: 2026-12-01T12:26:18-05:00
---

# Description

The owner, browsing the replies to a root message in All view and in two-column view: "The little blue dot jumps to a response.. but WHICH response when there are multiple child messages pointing back at that root!? It seems to weirdly alternate between two children ... OH the hover documents it so it is intentional. I don't like it tho. I much more like the behavior of COLLECTING the replies with a bridge connector below the current message. I would like to make that the default."

The alternating rule is `#228 reply-visible` (commit ac7b8e4f1): the circle on an answered message jumps to a reply, the first tap to the earliest reply not joined to the row, each later tap to the next in time order, round to the first (`nextReplyTarget` and `replyMarkerVisited` in `vibe-talk/web/src/view/channel/replycounts.ts`; hover "Jump to reply N of M to this message. Each tap goes on to the next." from `replyMarkerName` in `vibe-talk/web/src/present/rows/replies.ts`).

# Design

Replace the dot's jump with the gather the "N replies" chip already does (`#215 reply-coalesce`, `toggleGathered` / `gatherReplies` / `gatherNow` in `vibe-talk/web/src/view/channel/gathering.ts`):

- A tap on the dot gathers the message's replies and replies-to-replies under it, in time order, joined by one bridge; nothing is read or archived; the message stays put.
- A second tap on the dot, or the existing bridge X (`reply-ungather`), ungathers. To make the second tap possible the dot stays drawn on the gathered parent.
- The dot's name and hover say the gather ("Gather the reply/replies under this message"; while gathered, "Show replies in time order"), replacing the jump wording.
- In two columns, a thread root keeps the chip's existing rule (its replies open on the right); other rows gather. No new page constant.
- The dot stops calling the jump/landing path (`jumpToReply` / `landOnReply`); those functions stay for other callers.

# Acceptance Criteria

- Tap the dot on a root with 2+ children and a reply-to-reply: all replies appear gathered under it in time order; the root moves at most 0.5 px on every frame (rule 370, R11/R12); 0 read-state writes; a second tap or the X restores the previous layout. On phone, desk and desk2. Event or condition waits only (rule 346).
- Negatives on main's page: a no-op leg (the dot alternates and nothing gathers) and a wrong-result leg (order broken or a reply missing).
- UI matrix (light/dark, phone/desktop, keyboard open/closed, Discuss open) with the hover text updated; BUILD.txt with the tree and bundle fingerprint; fresh advisory design-review on the stills (ui-rules R1-R17).
- The existing chip walk and the thread walks stay green; all `tests/js` pass (`node --test 'tests/js/**/*.test.mjs'`).

# Notes

Owner request 2026-11-30. Old rule named on purpose so it is replaced, not drifted from: `#228 reply-visible`. Touches the dot's use of the jump/landing code; coordinated with the jump-stay lane so changes stack, not race. Local fixtures only, never the live page.

Closed: landed in fb913316e (gated a8253e38e, owner gate row 1796138756598965774-cc545f2a green, 265 steps). The dot gathers via gathering.ts toggleDotGather; evidence in the lane's scratch (EVIDENCE.md, shots3). Deploy waits in the owner's cert batch.

## Resolution

2026-12-02: landed in fb913316e (see the note above); the deploy that waited in the owner's cert batch is done, and the change is live on the team's vibe-talk instance since 4:56 PM ET 2026-12-02 (release d1bcbd04, deploy acf78340 -> d1bcbd04; liaison verified).
