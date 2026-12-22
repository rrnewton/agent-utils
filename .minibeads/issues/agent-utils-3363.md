---
title: 'vibe-talk-reply-bridges: consecutive replies to one message share one bridge, and the arrow takes its gutter'
status: open
priority: 0
issue_type: feature
assignee: mu-shadow
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-22T17:27:56+00:00
updated_at: 2026-12-22T17:27:56+00:00
---

# Description

[galaxy-preview mu-shadow] The owner asked for this at priority 0. Replies
that stand together and answer one message each drew their own arrow, so a
run of three answers said the same thing three times — and worse, each
arrow below the first still looked like it answered the reply directly
above it, which is the reading `#214 reply-arrow` set out to prevent. The
arrow also used only part of the 2.75rem gutter the page had already given
it: its shaft ran 1.2rem out from the box, leaving more than half the
gutter empty beside a mark the owner has called useless whenever it got
faint or small.

Consecutive replies to one message now share one bridge. A spine runs down
the gutter with a branch into each reply level with its meta line, the last
branch rounds the spine into the box, and one head stands at the top. That
head meets the parent where the run stands directly under it, on its foot
or turned to its side as the singleton's head already did, and leaves
diagonally where the parent is anywhere else — further up, hidden by a
search, or above the loaded stretch — so it never points at a row these
replies don't answer.

# Design

Which rows run together is a pure pass over the rows the reader can see
(`replyArrowPlaces`). A run is two or more shown rows in a row whose arrows
name the same `data-reply-to`, so what the list holds but doesn't show can't
join or break one: a search-hidden row and a collapsed run's member leave
their neighbours consecutive, exactly as the adjacent arrow already read
the row above. Everything shown that isn't an ordinary reply breaks a run,
because a spine through it would claim a connection its row doesn't make.
That covers mixed replies and replies separated in All, an island's gap
seam (a bridge never crosses messages that aren't loaded), a collapsed
read run's line, and a row holding the target itself, after which the
replies below meet that row as their parent. Gathered rows keep the bridge
they already have. Folds are only height, so folded and open rows run
together and the spine follows a foot with no script involved.

Every row keeps its own button, which matters more than the drawing does.
The bridge is drawn on the members' existing arrow buttons, stretched down
their own rows and widened to cover their own branches — on a desk the
owner's branch runs well past the gutter, and the spine beside his row has
to press something — so a tap on any branch or spine jumps to the parent,
two taps gather the conversation, and the keyboard and a screen reader reach
each reply's control under the name it already carried. Rows don't move for
any of this (UI rule R12): the margin beside a row held nothing else, and
the targets only got bigger (R9).

The spine is measured once for the run, from its leftmost box, in the same
single layout the adjacent arrows already took. A desk run mixing speakers
therefore gets longer branches rather than a spine that steps sideways at
every row, and each segment also learns the room above its row, so a day's
rule, a bookmark or a search's unmatched line doesn't leave the spine short
of the row above. A bridge's members carry the bridge's adjacency, so the
parent's circle doesn't come back for replies the spine already joins to
it; where a far reply earns that circle, the one head steps aside for it as
before.

The singleton arrow widened with it. Its shaft runs 1.85rem out, which
keeps the head drawn round it inside the gutter, and the disconnected
drawing takes 2.3rem, mostly in its stub, since the diagonal can only grow
as tall as half a short row. The circle grew to the head's new size, because
the two ends of one connection should read as a pair.

# Acceptance Criteria

- Consecutive shown replies to one message draw one spine, a branch per
  row, a rounded end and one head, adjacent and disconnected alike.
- Every member's button still jumps, gathers and reads under its own name.
- Mixed, separated, hidden, gathered, folded, island-seam and
  parent-in-the-run shapes each draw what the design above says.
- A Chromium walk checks the straight spine, branches and one head on a
  phone and a desk in both schemes, with a fold opened and at 150% type:
  each adjacent head's point fitted from pixels to the parent's foot or
  side with its circle clear, a spine point hit-tested per member, and real
  presses on the heads and on the spine beside the owner's long branches.

# Notes

The focused owner-UI package still owes its stills and the walk's run on
the farm; this lane ran the page and view suites through node only, under
the disk hold. The version was 0.14.0 against the main this was built on;
replayed after the popup's 0.14.14, it carries 0.15.0 and dag step 224.
