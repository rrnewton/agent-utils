---
title: 'clipped-stills: Discuss text is sliced at scroll boundaries and the iPhone selector cuts its last letter'
status: open
priority: 1
issue_type: bug
assignee: mu-frontier
labels:
- vibe-talk
- ui
created_at: 2026-12-24T05:30:00+00:00
updated_at: 2026-12-24T06:13:37+00:00
---

# Description

[galaxy-preview mu-frontier] The autoplay farm's stills carried clipped
text that wasn't that change, and nobody owned it. Scene 76's shrunk
keyboard viewport cuts the Discuss panel's foot, several Discuss panes
slice a summary line at a scroll boundary, and the iPhone channel
selector cuts the last letter of "lead team" rather than eliding it.

# Acceptance Criteria

- Each clip has a measured mechanism from a real browser: which box
  stands where, and what covers or ellipsizes what.
- The fixes are focused layout changes with browser assertions, and
  the stills that showed the clips are redrawn and opened.
- Nothing here refarms an earlier tip, gates or deploys.

# Notes

The probe measured every clip in its own frame at 8b20378e, and vibe-talk
0.22.2 carries the fixes. What's still owed is the farm run that redraws
the stills, so this stays open until somebody has opened them.

A floating desk panel in scene 76 stood 192px tall at its 12rem floor
while holding 261px in light and 253px in dark, so the composer's Save
draft and Send buttons sat below the panel's foot in one theme and the
whole composer did in the other. The short-pane rules never reached that
panel: its summary floor of 44px and timeline floor of 88px are stated
through `#screen-main`, which out-specified them, and a collapsed
timeline's header floor out-specified them everywhere. The same selectors
are restated for a short desk now. Floors alone weren't enough, because
the fixed rows still come to more than 192px, so the composer sticks to
the panel's foot as a phone's already did, on its own solid ground with
the panel scrolling the rest between it and the sticky head. A sticky box
only moves when its own place is past the foot, which is why this is
better than hiding rows by viewport height: a roomier short panel, a draft
note or a Retry under the composer included, lays out exactly as it did,
and the panel's cap depends on the channel composer's lift, so no
viewport tier knows how short the panel really is.

A phone's 289.5px half sheet in the same scene left the summary 12.1px,
7px of its heading's letter-tops, while the timeline kept its whole 45px
header, because the summary's flex basis is nothing and the timeline's is
its header. A phone's summary floor is its header row now, wrapped counts
line included, the timeline steps aside on a half sheet whoever holds the
keyboard, and the summary steps aside whole where a Latest pair needs
that room for two lines of its answer. Scene 74's dark phone frame turned
out to be the same fault one size up: 467px of content in a 457px panel,
so the sticky composer covered the timeline's last 4px, and scrolled its
full 10px the sticky head sliced the scope line instead. The half sheet's
summary floor is its header rather than 9rem for that reason. A floor only
binds when room runs short, so the summary still grows into what the sheet
has and an opened status explanation or search takes its room from the
summary.

The panes that scroll fade the edge they cut. Nothing covered those lines
and no colour hid them; every scroller simply ended mid-line with a hard
edge, with up to 19px of a line showing. The split marks the clipped
sides from where each scroller stands now, as a document read already did
for its rows, so an edge with nothing past it carries no fade and the last
line isn't hidden at the scroll end. Only the timeline fades its top,
because the summary's and Latest's sticky headers stand there and a mask
would fade the header itself. The timeline is 47px in these frames and
clipped at both edges, which is why the fade is three quarters of a rem
rather than the channel list's longer one.

The iPhone picker had no ellipsis to give. Scene 10 gives "lead team"
107.8px of the 118.8px it wants on an iPhone 15 and 89.8px on an SE, with
`text-overflow: clip` computed, so the name ran under the arrow cut
mid-letter. Only a desk asked for the ellipsis, and the unconditional
picker rule asks now. `field-sizing: content` stays a desk's, since a
phone's pack already gives the channel every pixel it can and sizing to
the shown option wouldn't find it any more.

Scene 74 now asserts that the panes fit the panel and no pane stands under
the sticky composer, scenes 74 and 76 both assert the composer whole
inside the panel, the summary as its border alone or at least its header
row, and fade marks that match each pane's own scroll position, and scene
10 asserts the computed ellipsis on both pickers with the channel's really
standing in the bar. A unit test covers the marks at both ends, on content
that fits, and on a pane with no scrollport. Clearing the Summarize row
never said the composer was in the panel, which is how scene 76 stayed
green on a desk where that row stands near the top.

The farm run this needs is the Discuss stills for scenes 74 and 76 on the
matrix profiles in both themes, scene 10 on the iPhones in both themes,
the Discuss split browser test for the Latest pair's two lines with the
keyboard up, and the page build and unit suites the touched files belong
to. Nothing here has been farmed, gated or deployed.
