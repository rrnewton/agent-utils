---
title: 'vibe-talk-documents-browser-popup-timeout: the documents walk waited 120 s for the new tab a Control-click on a document link should open'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-12-01T09:57:00-05:00
updated_at: 2026-12-01T09:57:00-05:00
---

# Description

Owner rule 346: every gating check passes on a hot host. `vibe-talk.check.documents-browser` failed on a gate of f9ffbe2ed (main b6b41fd6d plus an agentctl-only change), so main produces this red:

`playwright._impl._errors.TimeoutError: Timeout 120000ms exceeded while waiting for event "page"`

It is raised at `vibe-talk/tests/documents_browser.py` line 940 (at f9ffbe2ed): the walk opens `guide.md`, waits for its heading, then Control-clicks the body link "the next document" inside `expect_page` and waits up to the hang backstop for the new tab. No new page arrived in 120 s: either the click did not reach the link (the page moved under it, or the link was not ready), or the page handled the Control-click in place instead of letting the browser open a tab.

#2624's Notes name a different documents failure, `#2656 vibe-talk-documents-read-browser-screenshots-channel-cell` (the documents-read browser screenshots); by its title it is another walk and another form, so this issue stays open on its own. #2656's file is not on main yet, so the comparison is by title only.

# Design

- Reproduce the walk on main, alone and beside a busy host, and record what the page did with the Control-click (the click target at that moment, any in-place navigation, the console).
- Fix the walk to wait on the link's ready condition before the click, or fix the page if it swallows the modified click.

# Acceptance Criteria

- The cause is named with evidence from a reproduction.
- The walk passes repeatedly on main with the host above 75% CPU (runs and load1 in Notes).

# Notes

Filed 2026-12-01 by cl-flaketriage for coordb (liaison 1416); the number is from coordb. No commit between f9ffbe2ed and main 5b96ed514 touches `documents_browser.py`. Related: #2624, #2656, owner rule 346. No known-red entry (#2536).
