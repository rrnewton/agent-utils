---
title: 'vibe-talk-walk-state-budget-backstop: eighteen browser walks bound their condition polls with a 30 s STATE_S budget instead of the hang backstop'
status: open
priority: 2
issue_type: task
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-02T17:42:00-05:00
updated_at: 2026-12-02T17:42:00-05:00
---

# Description

Owner rule 346: no wall-clock budget decides a gating verdict. #2692 found the offline-cache walk's `STATE_S = 30.0`, the bound on every condition poll, running out on a loaded host before a working page caught up, and made it the shared hang backstop (`browser_waits.HANG_BACKSTOP_MS`, 120 s). Eighteen more walks in `vibe-talk/tests/` define their own `STATE_S = 30.0` (uses in brackets): collapse_anchor_browser.py (3), empty_messages_browser.py (7), fallback_chain_browser.py (6), fold_steps_browser.py (12), geometry_restyle_browser.py (8), local_read_aloud_browser.py (5), mention_link_browser.py (2), pace_availability_browser.py (3), pace_stepper_browser.py (11), read_aloud_blocks_browser.py (12), read_aloud_browser.py (12), read_aloud_views_browser.py (10), reply_continuity_browser.py (4), send_order_browser.py (3), shrink_anchor_browser.py (4), top_anchor_browser.py (4), typing_scroll_browser.py (11), wit_read_aloud_browser.py (6).

# Design

For each walk, one commit: check that none of its STATE_S waits expects the bound to run out (each loop is followed by a check of its own condition, or the code says otherwise), then make its STATE_S the shared hang backstop, as #2692 did; where it is cheap, a hooked repro shows the old 30 s budget failing and the backstop passing on a condition held false past 30 s. A wait that does expect to time out is named in the walk's commit and kept as it is, with a note. Several walks share a gate.

# Acceptance Criteria

- No walk in vibe-talk/tests keeps a 30 s STATE_S budget for a wait that does not expect to time out; each converted walk passes its own step after the change.

# Notes

Drafted 2026-12-01 by cl-flaketriage for coordb after #2692 (the number is from coordb), filed 2026-12-02.

2026-12-02, survey (code reading only; no browser run, since /data was under the disk floor): the eighteen walks hold 134 timing sites. Most are STATE_S condition polls of the kind the Design converts. Thirteen need a different wait, not just a different bound:

- Can go falsely red on a busy host:
  1. send_order: P's 2.5 s sleep at the fake bridge must outlast the walk's own next steps.
  2. The swallowed 3 s Welcome probe that #2569 replaced is still in `inline_reply_browser.sign_in` (15 walks import it) and in reply_continuity's nine inline copies.
  3. shrink_anchor: fixed 200-300 ms sleeps after a row click.
  4. collapse/shrink/top_anchor: stillness sampled 100 ms apart instead of per frame.
  5. typing_scroll's pre-hover settle runs out at its bound and carries on silently.
  6. shrink_anchor's `collect_frames` does the same.
  7. pace_availability re-taps every 250 ms, which can toggle its popover shut.
  8. reply_continuity's `posted_since` treats 150 ms without a new post as "no second copy".
- Can only pass vacuously on a busy host:
  9. send_order's 4 s "sent nothing" dwell.
  10. typing_scroll's 2.2 s hover rests (the page has no hover timer any more).
  11. read_aloud_blocks' 0.4 s sleep while paused.
  12. geometry_restyle's `quiet(300)`.
- Bounds that bound nothing:
  13. read_aloud_blocks' 2-15 s bounds, which its `wait_for` already raised to STATE_S.

Every elapsed-time budget in these walks is judged only under `--benchmark`.

All thirteen are written, not yet run or gated, on branch cl-flaketriage/2707-waits: one commit per walk family, one for the shared helpers (items 2 and 12), and one for items 9-11 and 13. Item 3 changed plan: the clicked row's `data-selected` is not a safe condition, because a tap on a touch screen selects silently with nothing drawn (keyselection `noteRow`) and shrink_anchor runs touch profiles. `.click()` runs every handler before `page.evaluate` returns, and the frame-counted stillness of item 4 catches the move the click starts. The gate's path selection must cover every walk that imports `inline_reply_browser.sign_in`.

Follow-up, kept out of this issue's commits: `scroll_stability_browser.Reader.quiet` is a fixed sleep (default 400 ms) plus three frames, with 71 calls in 8 walks (scroll_stability, column_overscroll, scroll_soak, two_column_splitter, filter_walk_note, search_clear_note, search_typing_stays, geometry_restyle) that lean on that window for reads to land. `Reader.settled` alone does not cover reads. A shared fix should wait for the channel's reads (`browser_waits.CHANNEL_READS_JS`) and then frames, proved by browser runs of its users first.
