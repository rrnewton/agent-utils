---
title: 'read-pause-tap-before-start-follow: the read-pause walks measure the row to tap before the fresh read has started and followed, so a late start moves the row and the tap misses it'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T18:37:00-05:00
updated_at: 2026-11-28T21:41:00-05:00
closed_at: 2026-11-28T21:41:00-05:00
---

# Description

`vibe-talk/tests/read_pause_reply_browser.py`'s quote walk turns Read on, scrolls a message to the centre and waits for the layout to settle. It then measures that message's body and taps it, and waits for the read to reach its second block ("2 of 3" or "3 of 3" on the strip).

Pressing Read starts a read. Once its first block really starts, the page's start-follow (#1588; `followReading` in `vibe-talk/web/src/view/voice/read-aloud.ts`) brings that read's row into the band. A scroll counts as the reader's own, and so pauses the follow, only while something is playing (#1587); the walk's scroll comes before that. On a starved run the start comes after the walk's scroll and settle. The follow then moves the list, and the walk taps at stale coordinates. Its message is never read, and the wait fails with "the read never reached its second block".

Seen in gate 1795897777796128193-e95d19c0 as "pause-quote-1280: quote: the read never reached its second block" (head f3057e0e, whose page is main as of 2026-11-25). The test is unchanged since then. On main 981f2ec9's page:
- Unpatched, 6 of 6 runs passed (load1 291-301). Instrumented, 11 of 12 passed, run four at a time at load1 276-308; the twelfth failed differently (#2065 notes).
- Under a CPU quota: at 50 per cent, "react-agent-375: react: the read never reached its second block" (the React walk taps the same way). At 25 per cent, "pause-quote-393: quote: the read never reached its second block", the gate's text on the touch variant of the same walk.
  - In the 25 per cent run the target row's top was -1670 px when the tap was made, though the walk had centred it.
  - Read was playing, its button saying Stop. The strip stayed hidden, with no count, for the 120 s wait.

# Design

- Test-only. Before scrolling to its target, a walk waits until the read it started is really playing and its start-follow has settled.
- Just before the tap, the walk measures the row again. It fails at once, naming the moved row, if the row is off screen. It never taps stale coordinates.
- The quote, React and composer-pause walks all get this.
- No wall-clock budget (owner rule 346); every wait is for a page state.

# Acceptance Criteria

- The read-pause check passes under a CPU quota of 25 per cent of a CPU, where its quote walk fails today, and on a busy host.
- A row that moves before a tap is reported as such, not as "never reached its second block".

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the classification of the new page reds that the liaison asked for (1212). The fix follows #2494.

Related:
- #2527: the design question this exposed, routed to the liaison and the owner. A reader who scrolls after pressing Read but before the first sound is pulled back by the start-follow.
- #2525: screenshot scene 43's landing light; the same gate run.

## Resolution

Fixed in a179109f (`vibe-talk/tests/read_pause_reply_browser.py`, test-only), gated as 7500f47c: gate 1795917289002750373-b71ef3b4 (full selection), where `vibe-talk.check.read-pause-reply-browser` passed (no #2534 signature in that run).
- What changed: the plain, composer-pause, quote and React walks share `tap_row_body`. It centres the row, waits for the list and the row to stand still (consecutive equal samples, #1512), and taps the body through Playwright, which measures at the tap and checks the point hits it. It then requires the row's read to start (`data-reading`/`data-pending`). The press's own read is left as it was.
- A first draft that waited for the press's read to start made every run jump from that read to the target, and one normal run then failed the device voice's resume check. It was dropped.
- Evidence on main 86b0ebb5's page:
  - Under CPU quotas: fixed 4/4 at 25 per cent and 2/2 at 50 per cent passed; main's walk failed 5 of 7 starved runs with this family, the gate's exact pause-quote-1280 text among them.
  - Unstarved: 12/12.
