---
title: 'vibe-talk-react-keeps-reading: React opens its reply on the words heard, or says on screen why not, and never silently pauses or ends the read'
status: closed
priority: 0
issue_type: bug
assignee: lane-2864
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T20:32:20-05:00
updated_at: 2026-12-06T21:24:35-05:00
closed_at: 2026-12-06T21:24:35-05:00
---

# Description

Owner, 2026-11-22 (exact words in Notes): React "is dying for me without any explicit error message. It just does nothing and exits reading". A direct owner UI request, so P0.

The cause, reproduced in real Chromium on the page as it was (device voice, Autoplay off): React stands in the read strip, and at a read's natural end the strip went at once and the list grew into its room. A React pressed a moment late, which is when the owner reaches for it ("towards the end of a message", 2026-11-30), landed on whatever stood there now:

- at 360x780 on a phone, a row's Thread button, which left reading mode with nothing opened, exactly as reported;
- at 412x915 and at a desk, a row, which started reading another message;
- with Autoplay on, the next read's React, which quoted the next message, not the one heard.

Today's behaviour, named so it is replaced and not drifted from: React (`#821 voice-page-read-aloud-react`; the `read-react` button in the read strip, wired in `vibe-talk/web/src/view/composer/quickreply.ts`) calls `reactToHeldSentence` in `vibe-talk/web/src/view/voice/read-aloud.ts`. The strip and React go with the read (`renderReadSteer`, `renderReadLayout`, `renderReadTransport`, reached from `stopReading` on every end path through `endReadGoingOn`). Reading the code also found ways for a press that does reach React to end with nothing opened and nothing said:

1. The pause held no words. `sentenceHeardNow` returns null when no sentence is lit and no row of the message is drawn: the row was windowed out of the list (`#2427 vibe-talk-windowed-default-on`), or the read's message is not in the view on screen. The read stays paused, React turns disabled, and nothing explains it.
2. The read could not be paused: `pauseReading` returns early for a cloud-voice read whose audio context cannot suspend. React returns at once.
3. The press races the read's end: by the click no read is playing and the held words were dropped with it, so React returns.
4. The words were held, but their row is hidden (a fold, a filter) or not drawn. `openSentenceReply` in `vibe-talk/web/src/view/channel/replysession.ts` finds only a visible row and says "That message is not on screen to reply to." in the status line, which takes itself away; the read stays paused.
5. `openSentenceReply` in `vibe-talk/web/src/view/channel/quoting.ts` returns silently where the row draws no message for the id or the words are blank.
6. In the Documents reader (`#2006 vibe-talk-documents-react`), React holds the document read and then asks the Documents view (`reactToDocument` in `vibe-talk/web/src/view/documents/index.ts`). A document no message has mentioned yet is reported only in the status line, and a reader with no current document returns silently.

# Design

- React's moment after a read. For `READ_END_REACT_MS` (4 s, a page constant with its `TUNING_BANDS` entry) after a message read heard to its end (`endReadGoingOn`: the natural end, and Next or the right arrow on the last block), the strip stays exactly where it stood, the root's layout (`data-read-strip`) unchanged, and React stays shown and pressable. It is held up the way the strip is already held through a jump's or a recovery's wait. A press in that moment opens the quick reply quoting the finished message's last words, taken before the stop put the light out (`sentenceHeardNow`, else the words from the page's copy).
  - With Autoplay on, the next read starts as before; a React in the moment answers the message just heard and holds the next read as a reply composer holds a read (`#1967`): Send carries it on, Cancel leaves it held.
  - The moment ends early on any other stop: a read the reader starts, Stop, leaving reading mode, a view switch. When it ends untouched, the strip goes and the layout comes back as a read's end gives it back.
- One rule for every React press: it ends in exactly one of two outcomes.
  - (A) The quick reply opens on the words heard, on the message being read, focused, with the read held behind it as today (`#821`; `#1967`: Send carries the read on).
  - (B) Where no reply can go, React says why in words in the page's error panel (the place a failure is said in words, `#2080`), not only in the status line, which leaves on its own. The read is left exactly as it was before the press: a playing read keeps playing, a held read stays held, and reading mode is never left.
- React decides before it holds anything. It first finds the message and the words heard: the pause's own; else the lit sentence, the device voice's utterance, the block's piece, the message's words (`sentenceHeardNow`); else, where no row draws the message, the device voice's words or the start of the message as the page holds it (`REACT_QUOTE_MAX_CHARS`). It holds the read only once the reply can open on a row on screen. React is no longer disabled by a pause that held no words.
- A row not on screen. A row folded into a run of read messages is opened in place (`openReadRun`) and the reply opens on it. A row drawn but hidden otherwise (a filter) gets outcome B at once: a jump would land on nothing seen. A message no list draws now is brought back by the page's one jump in the view on screen (`jumpToMessageInPlace`, which lands through the shared landing of `#2617 vibe-talk-jump-target-stays-put`), the read playing on meanwhile; the box's focus then holds it (`pauseForComposer`). No hold of its own (DRY rule, liaison 1367).
- Documents. `reactToDocument` returns its reason (no mention yet) instead of putting it in the status line, the reader's `onReact` answers why where it has no open document or no reply surface, and React says the reason in the error panel with the document read playing on. A document read is held only once the reply box opens, still React's own hold (a Send leaves it held, as `#2006` had it).
- Files: `vibe-talk/web/src/view/voice/read-aloud.ts`, `vibe-talk/web/src/view/channel/replysession.ts`, `vibe-talk/web/src/view/documents/index.ts`, `vibe-talk/web/src/view/documents/reader.ts`, `vibe-talk/web/src/app/main.js` (wiring); tests in `vibe-talk/tests/js/page/read-aloud.mjs`, `vibe-talk/tests/js/page/fixture.mjs` (the two `TUNING_BANDS` entries), `vibe-talk/tests/js/view/documents.test.mjs` and `vibe-talk/tests/read_pause_reply_browser.py`.
- Boundary: Back, the autoplay trail, and the just-finished message staying in view under Fold read belong to `#2623 vibe-talk-autoplay-back-to-previous-message` and `#2721 vibe-talk-autoplay-advance-top-aligned`; this change touches none of that code.

# Acceptance Criteria

- Page-suite walks on local fixtures, waiting on events or conditions only (rule 346), RED on the page before this change and green after it:
  - a message read heard to its end: the strip and React stay, the layout unchanged; React quotes the message's last words, reading mode stays on, no other read starts, Send posts to the message heard; untouched, the moment expires and the strip and the layout go;
  - a tap on another row, or Stop, ends the moment;
  - with Autoplay on, React in the moment quotes the message heard, the next read held behind the box, and Send carries it on; past the moment React answers the read in progress;
  - React on a read whose row is hidden or not drawn: the reply opens, or the error panel says why with the read still playing, no device-voice stop, reading mode on;
  - React on a document no message mentions: the reason in the error panel, the document read playing on.
- A real-Chromium walk (`react_end_walk` in `vibe-talk/tests/read_pause_reply_browser.py`), page time moved by the walk under Playwright's clock so no verdict rests on wall time: at 360x780 by touch, 412x915 by touch with Autoplay on, and 1280x800 by mouse, React is still the topmost thing where it stood once the read ends, and a tap there opens the reply quoting the last words and posts to the message heard. On the page before this change all three fail with the causes above.
- The full voice_page suite (all six slices), all `tests/js`, page_build and the React browser walks pass.
- Stills on phone and desk, light and dark: the strip after the read's end, the reply opened there, and outcome B's reason; an advisory design review of them.

# Notes

Owner, 2026-11-22 10:59 ET, a new thread in the team channel, no reply in it: "React button is dying for me without any explicit error message. It just does nothing and exits reading". The 2026-12-06 UI-request scorecard found it unstaffed (row "React button works without silently exiting reading": no issue). It is staffed under the owner's 2026-12-06 rule that every direct owner UI request is P0. The number was reserved by the lead coordinator; the coordinator's order came via liaison 2121.

Related owner words, 2026-11-30 17:25 ET (filed as `#2623`): "When I want to respond towards the ends of end of a message, I plan to pass the react button but then the reader finishes on that messages before I manage to." And 2026-12-02: "Towards the end of a message, I hear something that I want to react to, but then the auto player advances to the next message". React's moment after the read is React's part of that moment; `#2623` keeps Back, the trail and the stay.

Agent transcripts the owner read on 2026-11-23 were checking "whether React works after a reload". No commit on main cited this report.

Related: `#821 voice-page-read-aloud-react`, `#828 voice-page-read-nav-center`, `#1967 vibe-talk-reader-pause-on-any-composer`, `#2006 vibe-talk-documents-react`, `#2080 vibe-talk-summary-link-stays-in-view`, `#2617 vibe-talk-jump-target-stays-put`, `#2623 vibe-talk-autoplay-back-to-previous-message`, `#2721 vibe-talk-autoplay-advance-top-aligned`, `#2427 vibe-talk-windowed-default-on`, `#886 voice-page-autoplay`, `#1035 read-next-finish`.

## Resolution

Fixed on the page: React's moment after a message read heard to its end keeps the strip and React under the thumb for `READ_END_REACT_MS`, replying to that message (holding Autoplay's next read); every other React press opens its reply or says why in the error panel with the read untouched. Verified by the page-suite walks and the real-Chromium walk above, each red on the page before the change. Unverified here: a row actually evicted by the list's window in a real browser (the fixture stands it in by removing the row, which the jump cannot redraw, so that walk proves outcome B, not the jump's landing); the cloud voice's Autoplay gap in a real browser (the walk uses the device voice); the keyboard-open and Discuss-open layouts of the moment. Seen and not changed, being identical before this change: at 360x780 the page lays out wider than the screen (386 px), so the quick reply's Send runs past the right edge.
