---
title: 'vibe-talk-dim-follows-read-state: a row is dimmed exactly when it is read, in every view, a selected thread in All included'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-07T15:15:00-05:00
updated_at: 2026-12-09T16:20:03Z
closed_at: 2026-12-09T16:20:03Z
---

# Description

Owner, 2026-12-07 about 2:59 PM ET: an archived, not-pinned message in the middle of a Slack thread is drawn at full brightness (it does show the dotted line), and so is the owner's reply under it. Expected: archived rows are dimmed, and so are the replies under them.

Owner addition, about 3:02 PM ET, the opposite case: an unread, unarchived message is drawn dimmed, and Fold read (rightly) did not fold it, so the owner thought Fold read was broken. The dim does not follow the row's read state in either direction.

Rule wanted: a row looks read (dimmed and greyed) exactly when the page counts it read, which is what Fold read folds and Hide read hides (`stillToDo`, `rowIsRead`): archived here, or the server's auto-read noise verdict (`#196`). An unread row is never drawn as read. Pinned archived rows keep `#2613`'s softer tier.

Cause (found from page code, read-only; the owner's view state is inferred from the two symptoms and not confirmed on the live page): `#299 all-thread-strip`'s thread selection in All (a click on a row's thread strip, or `t`) sets the row amounts by thread membership and ignores read state. In `web/styles/voice/20-desktop-regime.css` (the `#299` block, since commit 59c3a14e2b):

- `#discord-log[data-view="flat"][data-focus-thread] > li.discord-message[data-who][data-thread-in] { --row-opacity: 1 }`: specificity (1,5,1). It beats the archived rule's 0.42 (1,2,1) and the pinned archived 0.68 (1,3,1) in `05-inbox-view.css`. So every archived row of the selected thread, and the owner's read reply under it, is drawn at full strength, with only its tint drained. This is the first symptom.
- `... > li.discord-message[data-who]:not([data-thread-in]) { --row-opacity: 0.3; --row-filter: grayscale(1); --row-grey: 1 }`: same weight. Every row outside the thread wears a look darker than the read look, unread or not. This is the opposite symptom.

`data-archived` and Fold read's decision are both right on those rows. Only the cascade disagrees with them, which is why Fold read left the dimmed unread row standing. The selection is per channel, in memory, and persists until Esc, `t` or another strip click. Its only announcement is the transient status line, so it can stay on without the reader knowing. A strip is a 16 px hit area (22 px under a finger) along the left edge of every threaded row in All.

Not `#2613`: its only page commit (c92651820) adds CSS whose every selector requires `[data-pinned="true"]` and changes no script, and its two later commits (c259ac9b8, 27c84e891) are test-only. Not a regression either: `#299` designed it this way from the start ("the thread's own come to full strength, a read one keeping its drained tint"). `tests/js/page/threads.mjs` (the `#299` CSS test) and `tests/all_thread_strip_browser.py` (`check_selected`) pin both amounts. Apart from the rules for a row the reader is on (selected, focus inside it, being read aloud, being answered, asked for, just landed on, the linked message) and a run's line under Fold read, no other rule forces a row to full strength.

# Design

- Read state wins the read look in All with a thread selected too. Remove the in-thread `--row-opacity: 1` rule, so a row of the selected thread keeps its own amounts: unread 1; archived 0.42, greyed; pinned archived 0.68, greyed (`#2613`); noise 0.32.
- Outside the selected thread, rows still recede (the owner's `#299` ask), but never into the read look. An unread row recedes by opacity alone and keeps its colour (0.55). A read row (archived or noise) recedes to 0.3, greyed, as now. A pinned archived row outside the thread recedes to 0.42, greyed. Values approved by the liaison (2182). The rule for a row the reader is on is unchanged: it comes back to full strength. Amounts only, no size and no transition, as `#299` requires. The rules restate each tier at the selection's weight, because that weight outranks the read rules.
- A persistent "Thread selected: name ×" mark (the × clears the selection), styled like `#890`'s linked note, approved by the liaison (2182) and moved to the first follow-up, proposed slug `vibe-talk-thread-selected-mark`. `#890`'s note sits inside its row, and a note inserted into a row changes the row's height, moving the rows below it. That breaks `#299`'s rule that a selection changes amounts only and moves nothing, which `tests/all_thread_strip_browser.py` checks. A mark that takes no room and stays in sight wherever the reader has scrolled has to float outside the list, beside the floating chips. It needs its own placement design, tests and stills at a phone's width.
- Test (page fixture, extending existing classified test files only: `tests/js/page/threads.mjs` and `tests/all_thread_strip_browser.py`, no new manifest entry). One threaded channel with four row kinds:
  1. an archived, not-pinned message in the middle of thread T, followed by the owner's read reply: dimmed (0.42, greyed);
  2. an unread message: bright (1, coloured);
  3. read but not archived, as the code defines it: a noise row (server auto-read, `#196`) is read and dimmed (0.32, greyed). A message the chat service marks read upstream, but that is not Done here, is not read here (`stillToDo` consults only the Done set, noise and empty placeholders; `#256`, `#549`) and stays bright;
  4. a pinned archived row at 0.68, greyed, and a pinned unarchived row at 1 (`#2613`).
- Each row is walked in Main, in All with no thread selected, in All with T selected (rows of T, and rows outside it), in the thread view of T, and on a desk in the right column's thread view (`tests/all_thread_strip_browser.py`, the read-state walk, at 1280x800 and 412x915 in dark and light).
- Consistency check on every row of every walk: Fold read's decision (folded into a read run, with every read row of the fixture placed in a foldable run; the page test can also ask `rowIsRead` directly) agrees with the computed read look (`--row-grey` 1 and a grayscale filter, or a veil at the read tier for a row drawn on its box). Two stated exceptions: a row the reader is on (full strength by design), and a Main root whose own words are read but whose thread holds unread replies (`#222`, `#1906`: drawn read with the accent bar, never folded); the check asserts the bar there instead.
- On current main the All-with-T-selected walk must fail with both of the owner's symptoms: an archived row of T drawn at 1, and an unread row outside T at 0.3, greyed and not folded. Every other walk is expected to pass on main. One that fails names a second cause, which is fixed in this issue's change too.
- The two existing assertions that pin the old amounts are updated in the same commit: threads.mjs, the in-thread `--row-opacity` "1", and the outside-thread block; all_thread_strip_browser.py, the in-thread "drawn at 1" check and the outside-thread "0.3 and greyed" check, which become per read state.

# Acceptance Criteria

- In All with a thread selected, a read row of the thread computes the read tier (0.42 greyed; 0.68 greyed if pinned) and an unread row computes full strength. Outside the thread an unread row keeps its colour (no grayscale, `--row-grey` 0) and a read row recedes greyed.
- The four-row fixture and the Fold read consistency check pass in every walk listed in Design. On current main the All-with-thread-selected walk fails with the owner's two symptoms.
- `#2613`'s pinned archived tiers and its walk (`tests/pinned_archived_browser.py`) still pass. A row the reader is on still comes back to full strength.
- Stills at 1280x800 and 412x915, each in light and dark, of All with a thread selected, Main and the thread view, plus an advisory design review, filed as file paths. All `tests/js` pass, and R16/R17 of `vibe-talk/docs/ui-rules.md` are honoured for the changed surface.

# Notes

Filed 2026-12-07 for coordb's batch (owner UI P0); the number was pre-assigned. Owner reports 2:59 PM ET and 3:02 PM ET. The owner's own example thread stays out of every file, test and repository. The fixture uses invented messages.

Confirming the inferred view state needs no live read: when it happened, were the strips of other threads grey, or did the status line say "Thread selected"? Either means a thread was selected in All.

Related: `#299 all-thread-strip`, `#2613 vibe-talk-pinned-archived-style`, `#245 done-feedback` (the dashed grey ring of a selected read row, plausibly the "dotted line"), `#196 auto-read-noise`, `#222 unread-replies`, `#1906`, `#890 voice-page-linked-highlight`.

Implemented 2026-12-07 on the lane branch: CSS only, in the `#299` block of `web/styles/voice/20-desktop-regime.css`. The forced full strength of the selected thread's rows is gone. Rows outside the thread get one rule per read state: unread 0.55 in colour, archived or noise 0.3 greyed, pinned archived 0.42 greyed. A row the reader is on is restored over the pinned archived rule too. Tests: the `#299` CSS test in `tests/js/page/threads.mjs` pins the new amounts and refuses a read-look amount on any rule over the selected thread's own rows. `check_selected` in `tests/all_thread_strip_browser.py` now checks each row's read state, and the file has a read-state walk over invented messages (one thread with an archived message in its middle, the owner's read reply under it and an unread newest reply; unread, noise, pinned archived, pinned unread and archived messages outside it). That walk covers the six views listed in Design and checks Fold read against the look on every row. On the old stylesheet it fails only in All with the thread selected, with both of the owner's symptoms: the archived 202 and 203 drawn at 1.00 inside the thread, and the unread 200, 207 and 210 at 0.30 greyed outside it. It passes on the fix.

Resolution (2026-12-09 close pass): `79e362a791` — a row is dimmed exactly when it is read, in every view, a selected thread in All included; the selected mark itself was #2920 vibe-talk-thread-selected-mark. Verified on main 8e458ac34b: the named commit(s) are ancestors of main and are the implementation, or the successor, named here; this issue stayed open after they landed. [spacecraft_v1_preview_int]
