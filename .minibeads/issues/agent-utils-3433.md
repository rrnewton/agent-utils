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
updated_at: 2026-12-24T08:32:10+00:00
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
0.22.7 carries the fixes after three cold reviews and a farm run — the first found the
opening cut trading the photographed clips for the same clips one size
over, and the second found the boundaries the new sweeps stepped over. What's still owed
is the farm run that redraws the stills, so this stays open until somebody
has opened them.

A floating desk panel in scene 76 stood 192px tall at its 12rem floor
while holding 261px in light and 253px in dark, so the composer's Save
draft and Send buttons sat below the panel's foot in one theme and the
whole composer did in the other. The short-pane rules never reached that
panel, because its floors are stated through `#screen-main`. Letting those
floors fall to nothing wasn't the fix either: as a cap falls continuously,
flex shrink passes through every sliced height, so a panel between the
photographed caps cut first its summary and then its timeline header, and a
pane shrunk to its border stayed in the tab order with nothing reachable by
scrolling. The split measures the room now. It reads the panel's cap where
one stands — the channel composer's lift can squeeze a floating panel to
192px in a tall window, so no viewport query knows how short it is —
measures every fixed row the panel is showing, an opened explanation, a
draft offer and a Retry included, and keeps the panes whose real floors fit
what's left. An open search comes first, then the Latest pair, the summary
and the timeline, with a pane holding the focus before all of them. The
composer sticks to the foot at every desk height, since the fixed rows
alone are more than 192px; a sticky box only moves when its own place is
past the foot, so a roomy panel lays out exactly as it did and Retry stands
below it in view at the panel's scroll end. The one pane such a panel keeps
stands at a height worth reading rather than its floor — the window between
the sticky head and composer plus its own header, capped at its content —
because a pane at its header and a pixel is present without being readable.
Observer refreshes land an animation frame later, since a resize callback
that hides a pane can shrink the panel it watches and Chromium reports that
loop as a page error, and the same frame coalesces the composer's lift while
the channel scrolls. A boundary drag and a block being read aloud keep their
pane as the focus does, a reopened search states its room before it takes
the focus, and a short Latest answer reserves only what it stands at.

A phone's 289.5px half sheet left the summary 12.1px, 7px of its heading's
letter-tops, while the timeline kept its whole header. A fixed 4rem floor
overflowed that sheet again by a few pixels, because the sheet leaves the
panes 57.1px, so the summary's floor is its header as measured now, wrapped
counts line included, and the timeline steps aside whole where the two
don't fit together. Scene 74's dark phone frame was the same fault one size
up: 467px of content in a 457px panel, with the sticky composer covering
the timeline's last 4px. With the follow-up box holding the keyboard, the
Latest pair keeps its header and two whole lines, because the manager
reserves those lines before the summary gets anything. With the channel
composer holding it, the Summarize bar stays and the pair gets the 57.1px
that's left, which is one whole line; that's all that sheet has, and the
room couldn't come from anywhere else without taking the composer or the
bar away. Scene 143 focuses the follow-up box again, as its expects always
said — it had been focusing the channel composer while demanding a hidden
Summarize bar, so it couldn't pass and couldn't show either keyboard's
room. The split browser test is still the real two-lines check.

The panes that scroll fade the edge they cut. Nothing covered those lines
and no colour hid them; every scroller simply ended mid-line with a hard
edge, with up to 19px of a line showing. The split marks the clipped sides
from where each scroller stands now, so an edge with nothing past it
carries no fade and the last line isn't hidden at the scroll end, and a pane
standing at its header alone carries none either. Only the timeline fades
its top, because the summary's and Latest's sticky headers stand there. The
size observer watches each scroller's children beside the panel and its
rows, so a late image, a font swap or a text-size change re-marks a pane
that no mutation inside it would have, and each observer stands on its own.

The iPhone picker had no ellipsis to give. Scene 10 gives "lead team"
107.8px of the 118.8px it wants on an iPhone 15 and 89.8px on an SE, with
`text-overflow: clip` computed, so the name ran under the arrow cut
mid-letter. Only a desk asked for the ellipsis, and the unconditional
picker rule asks now, which Chromium really does elide at both widths.
What that doesn't establish is iOS Safari, where a native select may ignore
`text-overflow`; the scene runs Chromium in an iPhone profile, so its stills
will show the ellipsis even if a real phone doesn't, and this issue shouldn't
close on that evidence alone. `field-sizing: content` stays a desk's, since
a phone's pack already gives the channel every pixel it can.

The split browser test sweeps the caps now: a floating panel at every cap
from 481px down to 192px by the composer's lift alone, with its window 800px
tall throughout, then the half sheet, full sheet and docked column across
their heights, 601px included. Each cap asserts every pane gone whole or at
least its header, the composer whole inside the panel, and a panel keeping
more than one pane fitting with nothing under that composer — the check that
catches a border, a padding or a margin the manager didn't charge for. At
192px it also scrolls to the end and finds a full window of the kept pane's
body showing, and the walk opens a search, focuses a summary at a short cap
and drags a collapsed timeline open where its open floor doesn't fit beside
the rest. Every sweep walks back up besides down, because relaxing is its
own transition: the solo height a pane took at 192px didn't clear until a
second pane fit beside it, so the panel went on scrolling at a cap whose
layout should fit, and 270px now asserts that middle state directly. Scenes 74
and 76 assert the same in their frames, with the phone's keyboard-up sheet
fitting as its own claim, and their fade check reads which edges the gradient
is transparent at rather than asking only that a gradient exists. Unit tests
sweep every pixel of cap through the allocation itself and exercise both
observers, Latest's own geometry included.

The farm then found what the sweeps hadn't asked: the timeline gone from
scene 140's roomy panel and from the split walk's 420px cap, where the base
showed it in both. The panes' real floors fit those panels comfortably —
about 197px of floors in roughly 260px of room in scene 140, draft note
included — and the Latest pair's two-line reservation alone pushed the total
past them, because the manager treated that reservation as a floor. Where
every floor fits, every pane stands now and flex shares what's left as it
did before the manager existed; the reservation only breaks ties under
scarcity, where it still keeps the pair's two lines while composing. The
containment case names the desk composer's sticky rule beside its phone
twin too, since both stick inside the panel's own scroller.

Scenes 74 and 76 passed all eight frames in that farm, and scene 10 drew a
real ellipsis on both iPhone profiles in Chromium. The status-detail timeout
and the Android search click reproduced identically on the base control, so
neither belongs to this change, but scenes 142–146 and the rest of 89 still
haven't drawn on this tip. Scenes 140–146 then drew all 22 frames and voice_page went green whole, but
the split walk stopped at a 400px viewport, where the phone composer stood
at 502–581px in a 200px half sheet. The walk was composing at that height,
and the rule that unstacked the composer from the hidden Summarize bar also
made it static, so its solo Latest pair pushed it out of the sheet. That
pane had also been sized at 195px from the composer's position past the
foot, which reported the overflow itself as room. The composer sticks to
the foot itself while composing now, and the solo window comes from the
sticky rows' heights. The grouped 74 partition timed out on a shared server
where a summary already stood and Summarize was greyed, while all eight
74/76 frames passed alone; that ordering question is still worth a look
before anyone trusts a fuller walk. Nothing has been gated or deployed.
