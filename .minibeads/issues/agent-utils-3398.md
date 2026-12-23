---
title: 'highlighted-paragraph-hold: the highlighted paragraph holds its place in a huge document'
status: open
priority: 0
issue_type: bug
assignee: mu-parahold
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-23T16:22:28.706251592+00:00
updated_at: 2026-12-23T16:22:28.706251592+00:00
---

# Description

[spacecraft-preview mu-parahold] The owner asked for this at priority 0, in these words: "even worse than with regular messages in these huge documents, the highlighted paragraph seems to get very far off from what it's reading. The text-to-speech agent still seems quite weird."

That doesn't separate three ways the paragraph can be off, and the most direct reading is the first of them. The light can name a different block from the one the voice is saying. The scroll can lose the lit block, because a document read has no follow between block boundaries and only a nearest-edge landing when one comes. Layout can also move the lit block after it lands, since native anchoring is off and nothing holds a document paragraph through a refreshed copy, a notice going away, a banner, or a width reflow (UI rule R12: never move the row being read; R11 whole-pixel traces). Messages suffer less on every surface: the server and page walk the same drawn structure, a sentence light follows the voice into a band, and redraws run inside anchor holds.

The voice is a language model rather than direct text-to-speech, so any estimate of how long its speech takes, or where in a stretch of text it has reached, is unreliable by construction. A fix that trusts such an estimate would trade one drift for another.

# Design

Reproduce and measure all three surfaces in a huge document first, with the mechanism named from code and measured positions rather than guessed. The fix then stays condition-driven: it acts on what the page can know — which segment's audio is actually due on the audio clock, which drawn block that segment was cut from, and where that block stands — and no timing sleep or speaking-rate estimate decides the outcome. A deliberate scroll breaks any hold, and later arrivals don't drag the reader back.

# Acceptance Criteria

- Highlight against voice: in a huge document with the constructs that make the server and page cuts disagree, the lit block is the block whose audio is playing, at segment boundaries, through a pause and resume with segments already scheduled ahead, and after a jump. Measured as block indices, not as time.
- Scroll: the lit paragraph stays in view as the read advances, whether it starts above or below the fold, including a paragraph taller than the port.
- Layout: huge-document loading, the refreshed copy landing, the fetching notice going, a resize across the reading-measure breakpoint and a root font change leave the held paragraph on its exact pixel. Theme and text size don't reflow a document today, so those legs are no-move controls and say so.
- A deliberate user scroll breaks the hold at once, and later arrivals do not drag the reader back.
- Tests assert exact pixels (at most 0.5px, or 1.0px where placement is on whole pixels) and wait on conditions, never on sleeps that decide the outcome.
