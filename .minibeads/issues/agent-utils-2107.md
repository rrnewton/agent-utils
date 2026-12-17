---
title: 'vibe-talk-shortcut-hover-hints: every button with a keyboard shortcut shows it on hover'
status: closed
priority: 2
issue_type: feature
labels:
- vibe-talk
created_at: 2026-11-22T10:10:00-05:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

The owner: every button that also has a keyboard shortcut should hint that shortcut on hover on desktop. Also related: a Cmd-2 binding the owner reported as not working (2026-11-22).

Before this change, the keymap already drove every `aria-keyshortcuts` from one registry, but a hover hint existed for only four buttons (the search glass, the gear, and two Back buttons, as composed `title` text). Every other bound button showed no shortcut on hover.

# Design

Drive hints from the ONE shortcut registry (the keymap) so a hint can never drift from its binding. The hint is an in-page tooltip, not title text: button titles belong to their owners and change with state, so appending words to them would lose the words at the next owner render. Instead:

- One tooltip element, `aria-hidden` (`aria-keyshortcuts` stays the accessible source, so nothing announces twice), shown after one short show-delay constant on a fine-pointer hover and on keyboard focus, never for a touch or coarse pointer. It dismisses on pointer leave, Escape, any key, a press, a scroll or a resize.
- The words are computed from the registry at show time, in the reader's modifier words (Cmd on an Apple keyboard, Ctrl elsewhere; Option or Alt likewise), live-filtered by the single-key switch exactly as `aria-keyshortcuts` is. Buttons drawn later (picker rows, view cards, menu items, chips) need no wiring: the hovered element is matched to its binding by id, by view name, or by row class.
- It stands beside its button on whole pixels, in the top layer where the browser offers it (row menus render there), never covers its button where the viewport admits a place beside it, and never moves content. The button's own title is stashed only while the hint stands, so the browser draws no second tooltip, and put back on hide unless its owner rewrote it meanwhile.
- Registry gaps closed so "every button with a shortcut" is the registry's own claim: the pack triangle's ^ and the collapsed-lines stepper buttons are named by their bindings; the view bindings carry a view name so each picker row and view-switch cell says its own chord (Cmd+1 to Cmd+4, Cmd+0, Cmd+5/9); Cmd+5 and Cmd+9 move from the view selector's own listener into the keymap as one binding; Send and new-line buttons say their Enter from the same Enter-to-send reading the box handler decides a send by, in the hint and in `aria-keyshortcuts` alike. Textareas get no hover hint; their keys stay in Help and aria.

Cmd-2 root cause, found by audit: from Documents, Cmd+1 to Cmd+4 chose nothing. The view keys gave way to the channel through a two-way voice/channel toggle, which from Documents lands on Voice; the channel never came on screen, the act answered false, and dispatch left the chord to the browser's tab switch, so Cmd+2 read as broken there. The view keys now show a major view by name, and each chord chooses its view from every major view.

States where Cmd+2 still does not choose a view, by design: on the sign-in or welcome screen, or with no channel chosen, there is no channel view to choose and the chord stays the browser's; while the full-screen glossary popup covers the page, no page key acts; a browser that keeps Cmd+1 to Cmd+4 for its own tabs switches tabs instead (Chromium hands them to the page first, and the list of keys says so); in a channel whose service offers no threads, Cmd+2 answers on the status line ("No threads here: Main is all of it."). Cmd+2 in the Transcripts overlay appeared to do nothing until 2026-11-19, when the view keys learned to leave that overlay first; that fix predates the owner's report.

# Acceptance Criteria

- A test asserts every registered binding that has a button shows its hint with the right modifier, on both modifier platforms and in both single-key switch states, including the moved Cmd+5/9 binding and the pack triangle; Send and new-line hints follow the Enter-to-send setting.
- Cmd+2 chooses All from Documents (and Cmd+1, Cmd+3, Cmd+4 likewise), covered by unit, page and browser tests; the by-design states above are explained here.
- Desktop stills, light and dark, with the hint shown over the search glass, the view picker's All row, a row's Done button, and Documents after Cmd+2 lands on All; a phone-width still with no hint, proving the coarse-pointer gate. Beside the stills, a statement of what they cannot prove (hover timing, focus order, the browser tab-switch swallow) and the tests that cover it instead.

# Notes

Implementation: two commits on a stack over the in-flight card-binding work — the Cmd+2 fix with Cmd+5/9 joining the keymap, then the hover tooltip with its registry gaps closed. Focused checks and stills go to review before landing under the owner-UI fast path; the full validation gate runs on the landed result afterwards.

## Resolution

Closed 2026-12-17 in tracker reconciliation at d54e275c88; this was tracker
lag. ef46ac4e92 made Cmd+1 to Cmd+4 choose their view from Documents and
moved Cmd+5/9 into the keymap, and d6c5195f07 added registry-driven hover
hints for every bound button, in the reader's modifier words, on fine
pointer or keyboard focus only. The stack was reverted (aba69783ba) for
seven voice_page reds, re-landed (1e3267e9c1) and fixed forward
(c0ca22e16a); 860944fa56 answered the advisory design review and
b0b4066954 re-shot the phone stills under real phone metrics.

Coverage in the tree: an every-binding assertion in
tests/js/app/keyboard.test.mjs, a page acceptance loop over both platforms
and switch states plus Cmd+2 from Documents in tests/js/page/keyboard.mjs,
and hover, dark, Discuss and coarse-pointer phone legs in
tests/keyboard_browser.py. The by-design states where Cmd+2 stays the
browser's are explained above. One small thing isn't in the tree: the
written note beside the stills saying what they cannot prove.
