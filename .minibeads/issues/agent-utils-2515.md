---
title: 'search-close-x-hit-test: the search-close walk hit-tests the X directly at its centre and corners, with the date caption shown and hidden'
status: closed
priority: 3
issue_type: task
assignee: cl-datehint
labels:
- vibe-talk
- search
- owner-ui
- tests
created_at: 2026-11-28T17:56:01-05:00
updated_at: 2026-11-28T19:21:00-05:00
closed_at: 2026-11-28T19:21:00-05:00
---

# Description

Follow-up to `#2490` search-date-hint-beside-empty-pins, at the liaison's request (1214).

`tests/search_close_browser.py` checks that the bar's X overlaps no other control. It compares the X's bounding box with every shown child of `#search-float` that takes taps.

Since `#2490` the date caption is the bar's last child. Its box reaches up behind the controls over the bar's rounded foot and takes no taps there (`pointer-events: none`). Its own line does take taps through `::after`, which opens the Dates panel. So the walk skips the caption's box (03f0f184, landed with #2490).

A box comparison cannot see what a tap at the X actually reaches. A pseudo-element's hit area, or any future layer stacked over the bar, would pass it.

# Design

- In every cell of the walk (phone and desk, light and dark, keyboard open and closed), with the search bar open:
  - call `document.elementFromPoint` at the X's centre and at four points inset from its corners (inset enough to stay inside its rounded hit area);
  - each must return the X or a descendant of it.
- Run that check twice per cell: once with the date caption shown (the field focused and empty) and once with it hidden (text typed, or the field blurred).
- Keep the existing bounding-box check, so both kinds of overlap are named.
- Test-only: no page change.

# Acceptance Criteria

- The walk asserts the X's hit test (centre and four inset corners) in every cell, with the caption shown and hidden, and names any element that took a point instead.
- A negative control fails it: a test-only page variant that stretches the caption's `::after` line over the X (through `page_sources.variant`) fails with that element named.
- Its own small owner-UI gate (path-selected) is green.

# Notes

- Filed by cl-datehint at the coordinator's request (number pre-assigned), after `#2490` lands.

## Resolution

Landed as 5876ac7b, test only (`tests/search_close_browser.py`).
- In every cell (phone and desk, light and dark, keyboard open and closed), `elementFromPoint` at the X's centre and four points inset 30% from its corners reaches the X. This holds once with the `#2490` caption shown (the opened bar's focused, empty field; the walk asserts it steps aside under the phone keyboard) and once with it hidden (a query typed).
- A miss names the element that took the point. The box check stays.
- The negative control, once on the light desk, builds the page with the caption raised over the bar's controls and its box taking taps. That page loses 3 of the X's 5 points to `search-date-hint`.

Owner gate 1795907040322544308-34cbc38b on 1642e44d: 242 passed. search-close-browser passed. Two steps outside the change were red:
- search-typing-stays: the `#2463` desk-Discuss recurrence;
- bridge-gutter: now `#2529`.
Both passed in the exclusive rerun 1795910122297596106-d637a3fc. The liaison cleared it (1219). No deploy (test only).
