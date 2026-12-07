---
title: 'vibe-talk-react-keeps-reading: React opens its reply on the words heard, or says on screen why not, and never silently pauses or ends the read'
status: open
priority: 0
issue_type: bug
assignee: lane-2864
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T20:32:20-05:00
updated_at: 2026-12-06T20:32:20-05:00
---

# Description

Owner, 2026-11-22 (exact words in Notes): React "is dying for me without any explicit error message. It just does nothing and exits reading". A direct owner UI request, so P0.

Today's behaviour, named so it is replaced and not drifted from: React (`#821 voice-page-read-aloud-react`; the `read-react` button in the read strip, wired in `vibe-talk/web/src/view/composer/quickreply.ts`) calls `reactToHeldSentence` in `vibe-talk/web/src/view/voice/read-aloud.ts`. That function pauses a playing read first (`pauseForComposer`, which also marks the read as held by a composer, `#1967`), and only then looks for something to reply to. Reading the code finds six ways for a press to end with nothing opened and nothing said, the read left paused or gone:

1. The pause held no words. `sentenceHeardNow` returns null when no sentence is lit and no row of the message is drawn: the row was windowed out of the list (`#2427 vibe-talk-windowed-default-on`), folded under Fold read, or the read's message is not in the view on screen. The read stays paused, React turns disabled, and nothing explains it.
2. The read could not be paused: `pauseReading` returns early for a cloud-voice read whose audio context cannot suspend. React returns at once.
3. The press lands as the read ends, at the message's natural end or Autoplay's advance (`#886 voice-page-autoplay`, `#1035 read-next-finish`). By the click no read is playing and the held words were dropped with it (`stopReading`), so React returns, while the end takes the strip away. Today React hides whenever no read is playing.
4. The words were held, but their row is hidden or not drawn. `openSentenceReply` in `vibe-talk/web/src/view/channel/replysession.ts` finds only a visible row (`draftRow` skips hidden rows) and says "That message is not on screen to reply to." in the status line, which takes itself away; the read stays paused. The draft path beside it (`openDraft`) already jumps to an undrawn message first; React does not.
5. `openSentenceReply` in `vibe-talk/web/src/view/channel/quoting.ts` returns silently where the row draws no message for the id or the words are blank.
6. In the Documents reader (`#2006 vibe-talk-documents-react`, landed 2026-11-20, two days before the report), React pauses the document read and then asks the Documents view (`reactToDocument` in `vibe-talk/web/src/view/documents/index.ts`). A document no message has mentioned yet is reported only in the status line, and a reader with no current document returns silently.

Which of these the owner met is not known. Step 0 of the Design pins it with a red walk, and the fix closes every one.

# Design

- Step 0, reproduce first. Add one page-suite walk per path above, on local fixtures in `vibe-talk/tests/js/page/read-aloud.mjs`. Each walk asserts what a React press leaves behind: whether the reply is open, whether the read is playing, paused or stopped, whether reading mode is on, and what words were shown. Each must be RED on main for every path that is silent today. Add one browser walk of the owner's phone flow (Autoplay on, windowed list, Fold read on): React mid-message on a message whose row was windowed out, and React at the last sentence. Record which walks are red before any code changes.
- One rule for every React press: it ends in exactly one of two outcomes.
  - (A) The quick reply opens on the words heard, on the message being read, focused, with the read held behind it as today (`#821`; `#1967`: Send carries the read on).
  - (B) Where no reply can go, React says why in words beside the strip, not only in the status line, which leaves on its own. The read is left exactly as it was before the press: a playing read keeps playing, a held read stays held, and reading mode is never left.

  React never stops a read and never leaves reading mode.
- React decides before it pauses. It first resolves the message being read and the words heard, in the order `sentenceHeardNow` uses: the lit sentence, then the device voice's utterance, then the block's piece, then the message's words. Where no row is drawn, it falls back to the message's own text from the page's message copy. It pauses only once a reply can open (outcome A). Path 1, pausing first and then finding nothing, goes away.
- A message that is not drawn is brought in first. Where the message being read is windowed out, folded or hidden, React goes to it through the page's one jump (`jumpToMessageLink`, which lands through the shared landing of `#2617 vibe-talk-jump-target-stays-put`), as `openDraft` does, and then opens the reply on the landed row. It adds no hold of its own (DRY rule, liaison 1367: one shared code path places a row and holds it).
- The end-of-message moment. The words last heard are kept past the read's end, until the next read's first words start or the reader leaves reading mode. React stays shown and pressable through that gap, where today it hides. A press in the gap replies to the finished message's last words.
  - With Autoplay on, a press in the gap also holds the advance, as a composer holds a read (`#1967`): Send carries the advance on, and Cancel leaves it held until the reader presses play (rule 370; ui-rules R12).
  - With Autoplay off, the read's end behaves as today, except that React stays pressable while the strip is up.

  Back, the autoplay trail, and the just-finished message staying in view all belong to `#2623 vibe-talk-autoplay-back-to-previous-message`, not to this issue.
- Documents. The outcome-B words for a document no message has mentioned go beside the strip as well, and a reader with no current document gets words instead of silence. A document read is paused only when the reply box opens.
- Two commits that may land apart: leg A covers paths 1, 2, 4, 5 and 6 (decide before pausing, bring the row in, words beside the strip); leg B covers path 3 (the end-of-message moment).
- Files:
  - `vibe-talk/web/src/view/voice/read-aloud.ts`: decide before pausing, the kept last-heard words, React's shown and disabled state in `renderReadTransport`, and the press in the gap.
  - `vibe-talk/web/src/view/channel/replysession.ts`: jump to an undrawn row before opening, as `openDraft` does.
  - `vibe-talk/web/src/view/channel/quoting.ts`: no silent return.
  - `vibe-talk/web/src/view/documents/index.ts` and `reader.ts`: the Documents reasons.
  - The strip's markup and style in `vibe-talk/web/voice.html` and `voice.css`, only if no existing place beside the strip fits the words.
  - `vibe-talk/web/src/app/main.js`: wiring.
  - Tests: `vibe-talk/tests/js/page/read-aloud.mjs`, `vibe-talk/tests/js/view/composer.test.mjs`, `vibe-talk/tests/read_pause_reply_browser.py` and `vibe-talk/tests/documents_read_browser.py`. A new page constant gets its `TUNING_BANDS` entry in `vibe-talk/tests/js/page/fixture.mjs` in the same commit.
- Stacking. `#2623` (mu-readback) and `#2721 vibe-talk-autoplay-advance-top-aligned` (mu-autoplaytop) touch the same read-end path in `read-aloud.ts`. Whichever lands first, the later one rebases and runs the other's walks. This change touches no Back or trail code.

# Acceptance Criteria

- Path walks on local fixtures, waiting on events or conditions only (rule 346). For each of paths 1 to 6, a React press either opens the reply on the message being read (paths 1, 3, 4 and 5, and 6 for a mentioned document) or shows the reason beside the strip (path 2, and 6 for a document never mentioned). Every walk also asserts the read's state after the press: on outcome B a playing read is still playing, there are 0 stops, and reading mode is still on. Each walk is RED on main (nothing opens, the read is paused or gone, nothing is said) and green on the fix.
- Windowed-out walk: Autoplay on, windowed list, the read's row windowed out. React lands the row: it is drawn and visible, and the reader's row moves at most 0.5 px after landing (R11/R12). The reply box opens quoting the words heard, with the read held behind it, and Send carries the read on from the held words.
- End-of-message walk: React is pressed after the last sentence ends and before the next read's first words. The reply opens on the finished message's last words, the next message does not start reading, Send carries the advance on, and Cancel leaves it held. With Autoplay off, React pressed after the read's end while the strip is up replies to the finished message.
- Documents walk: for a document never mentioned, React shows the reason beside the strip and the document read keeps playing. A mentioned document opens the document reply as today, and the `#2006` walks still pass.
- The existing React walks still pass: `#821`, `#828` React alone, and React through a jump's wait.
- Browser scenes with stills, on phone and desktop in light and dark: the reply opened from React on a windowed-out row, React at the end of a message, and the reason beside the strip. A BUILD.txt with the tree and the bundle fingerprint. An advisory design review of the stills (ui-rules R1 to R17), with findings fixed or answered.
- Focused land: the focused checks above, the full voice_page suite (all six slices), page_build, and all `tests/js` (`node --test 'tests/js/**/*.test.mjs'`, fail counts checked) pass. The full gate runs after the land.

# Notes

Owner, 2026-11-22 10:59 ET, a new thread in the team channel, no reply in it: "React button is dying for me without any explicit error message. It just does nothing and exits reading". The 2026-12-06 UI-request scorecard found it unstaffed (row "React button works without silently exiting reading": no issue). It is staffed under the owner's 2026-12-06 rule that every direct owner UI request is P0. The number was reserved by the lead coordinator; the coordinator's order came via liaison 2121.

Related owner words, 2026-11-30 17:25 ET (filed as `#2623`): "When I want to respond towards the ends of end of a message, I plan to pass the react button but then the reader finishes on that messages before I manage to." And 2026-12-02: "Towards the end of a message, I hear something that I want to react to, but then the auto player advances to the next message". Leg B is React's part of that moment; `#2623` keeps Back, the trail and the stay.

Agent transcripts the owner read on 2026-11-23 were checking "whether React works after a reload". No commit on main cites this report, so step 0 checks a current build, not a stale page.

Related: `#821 voice-page-read-aloud-react`, `#828 voice-page-read-nav-center`, `#1967 vibe-talk-reader-pause-on-any-composer`, `#2006 vibe-talk-documents-react`, `#2617 vibe-talk-jump-target-stays-put`, `#2623 vibe-talk-autoplay-back-to-previous-message`, `#2721 vibe-talk-autoplay-advance-top-aligned`, `#2427 vibe-talk-windowed-default-on`, `#886 voice-page-autoplay`, `#1035 read-next-finish`.
