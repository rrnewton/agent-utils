---
title: 'thread-reader-resume-timer-speech: thread_reader_resume_browser fails "the reader did not resume on Back" on heads that never touched vibe-talk, because its speech stub ends utterances on a 12 ms-a-character timer; known-red until 2026-12-24, then a condition-driven stub'
status: open
priority: 1
issue_type: bug
labels:
- vibe-talk
- tests
- hot-host
created_at: 2026-11-28T12:10:00-05:00
updated_at: 2026-12-24T03:46:00-05:00
---

# Description

`vibe-talk.check.thread-reader-resume-browser` (`vibe-talk/tests/thread_reader_resume_browser.py`) was red on 11 gate heads in the 7 days to 2026-11-28, 3 of them in the last 48 hours. 6 of the 11 heads never touched vibe-talk, including a wrkslots-only head on 2026-11-28 at 7:05 AM ET. The kept step output shows two assertions:

- `1280x800: the reader did not resume on Back`: the walk waits for the next reply to be said again in All after Back.
- `1280x800: the thread resumed on 'Reader drill chunk one opens the long deployment note for the lane.', not the chunk being read '...'`: the walk's mid-chunk Thread tap.

An earlier red ran 134 s wall for 18.5 s of CPU, so the step was waiting, not working.

The walk's waits are already conditions with the hang backstop (#2077). What races is the stub, `DEVICE_VOICE`. Each utterance ends on `setTimeout(..., 12 * text.length)`, about 0.7 s for a reply part. On a busy host the walk's tap, its waits and its click can take longer than that, so the utterance the walk means to interrupt has already ended and the read has moved on. The resume then names a different utterance than the one the walk asserts. This is a wall-clock race in the test (owner rule 346), not a product failure the gate can see.

# Design

- **Interim (liaison, 2026-11-28):** the step is known-red until 2026-12-24 on the coordinator's list. If gate.py should waive it as well, add a `validation/known-red.toml` entry naming this issue with `expires = "2026-12-24"`.
- **Fix:** a condition-driven speech stub. An utterance starts synchronously when spoken, as now (#2051), and ends only when the walk ends it, through a page hook such as `window.deviceSpeechEnd(index)`, or when it is cancelled. No timer. The walk then:
  - ends chunk one;
  - taps Thread while chunk two is speaking;
  - asserts the resume;
  - ends the thread's anchor utterance so the read goes on to the next reply;
  - clicks Back while that reply is speaking, and asserts it is said again in All.

  Every step waits on a condition, bounded only by the hang backstop.
- Check the other walks that use the 12 ms-a-character stub (`#540`'s) for the same race, and list them in Notes when fixing.

# Acceptance Criteria

- The speech stub in `thread_reader_resume_browser.py` has no timer; utterances end only when the walk ends them or the page cancels them.
- The walk passes 20 of 20 runs with host load1 at or above 237 (75% of 316 hardware threads), recorded with the load per run.
- The known-red entry is removed when this lands, before 2026-12-24.

# Notes

Filed by `cl-redaudit` (number pre-assigned by the coordinator, 2026-11-28), from the frequent-red gate audit of 2026-11-28 (decision approved by the liaison).

Related:
- #2077: hot-host browser waits.
- #2175: the interim browser known-red entries, which expire 2026-12-24.
- #2051: synchronous speech onset.

2026-12-24, the condition-driven stub is written. The walk ends chunk one and taps Thread while chunk two stands speaking, ends the anchor's remaining chunks one at a time with a wait for each utterance that follows, and clicks Back while the next reply's first part is the one speaking, which is the part it asserts again in All. The advance counts utterances rather than time, so a read that loops fails by name instead of producing utterances forever. The last leg also waits for the reopening's resume by name: the thread heading can draw before the read is restored, and the old walk covered that by allowing one extra utterance after the switch to Main, which is exactly the slack a real extra read would hide in. It asserts none now.

A farm run of that first version later the same morning didn't reach any of it. All 20 reader rounds failed in about 1.3 s trying to end utterance 0, because turning Read on starts the first message with a meaningful part on screen, and the anchor sits 300px down: utterance 0 was a cancelled "Notes" and chunk one was speaking behind it. The old walk had hidden that behind its timer, since its wait only asked whether utterance 0 had started, which the earlier message satisfied before the anchor said a word. The walk now takes a baseline before it taps the anchor, waits for chunk one by name past it, and ends whichever utterance it finds speaking it, because which message leads depends on the viewport too. Its `chunks` holds the anchor's first two sentences alone rather than the head of the whole record, which would have judged the resume against the cancelled message and chunk one, and every baseline after that comes from a record showing the expected part still speaking past the last baseline. That last part matters more than it sounds: a name having started isn't a read still speaking, so a resume that was cancelled again shouldn't be able to leave the utterance it replaced standing in its place.

Two things this doesn't claim. The acceptance round is still owed in full — 20 of 20 with load1 at or above 237, the load recorded per run — because no browser ran for this change locally, and a stub exercised in node isn't farm evidence. This issue stays open until that round answers it. And the page keeps its own 60 s speech watchdog (`BROWSER_SPEECH_FINISH_MS`), so an utterance the walk holds still has to be interrupted within a minute of page time. The race went from about 0.7 s to that minute, with nothing between a start and its tap but a settle and a bounding box, but a host that starves the page past a minute would fail on the watchdog rather than on a chunk name. A red saying the device voice timed out should be read that way, not as this bug returning.

There's no known-red entry to remove. `validation/known-red.toml` holds no entries at all, and it hasn't since 2026-12-01, when #2536 dropped the seventeen listed before then for want of a main control. The interim cover in the Design therefore never reached that file, and its 2026-12-24 date passes with nothing to undo.

The other walks, surveyed 2026-12-24 over every `speechSynthesis` the tests install:

- `read_aloud_views_browser.py` is the one remaining user of #540's 12 ms-a-character stub, with a 30 ms onset timer besides. It doesn't interrupt an utterance by name, so it can't fail the way this walk did, but the same clock is under it: the device leg waits for an utterance of the message's words to start, then samples the light once. A three-paragraph message is only a few seconds of speech at that rate, so a host slow enough between the wait and the sample leaves the read finished and the light gone. The read that pressing Read already started is older still when the walk reaches it. This wants the same conducted stub, and nobody has filed it yet.
- `read_pause_reply_browser.py` runs its own Android-shaped engine at 25 ms a character. Pausing mid-sentence is what it proves, so its windows are the thing under test in a way this walk's weren't, and it already survived 20-run proof series that found its other races. A conducted stub would still suit it, but it's a redesign of the pause scenes rather than a swap.
- The rest aren't this race. `documents_read_browser.py`, `discuss_browser.py` and `discuss_readjump_browser.py` speak at 400 ms a character precisely so nothing ends by itself while the walk steps it, and the documents bookmark, paragraph-hold and scrubber walks share the first of those; the timer exists, but an utterance lasts tens of seconds, which puts it in the same country as the page's watchdog rather than the walk's clicks. `reading_off_toast_browser.py`, `residency_browser.py` and `documents_control_bar_browser.py` start an utterance after 30 ms and never end it at all.
