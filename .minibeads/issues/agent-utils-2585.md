---
title: 'autoscroll-follow-walk-red: the autoscroll_follow walk is red on a clean base (row 509 resolved to hidden) and runs in no gate'
status: open
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- tests
created_at: 2026-11-29T22:50:00-05:00
updated_at: 2026-11-29T22:50:00-05:00
---

# Description

`vibe-talk/tests/autoscroll_follow_browser.py` is a browser walk that no gate runs: it has no dag step. `read_start_follow_browser.py` imports it only for its fixture (`FakeApi`, `handler_for`, `IDS`, `TOKEN`, `tone_wav`). Its own walk fails on a clean base.

Three runs on 2026-11-29, during `#2569`'s batch (b) evidence, all rc 1, on the same wait:
- main's version of the file at CPUQuota 25%: failed after 41 s, on its 30 s wait for the channel's last row;
- the `#2569` version (that wait moved to the hang backstop) at CPUQuota 25%: failed after 131 s;
- the same, unloaded: failed after 122 s.

Each time the wait was for `#discord-log > li[data-id="509"]` to be visible. Playwright's call log shows the row present but hidden on every poll (242 times in the unloaded run): `locator resolved to hidden <li ... data-id="509" ... data-collapsed="true" ...>`. The row is drawn, inside a collapsed run.

`#1920`'s notes already recorded "autoscroll_follow_browser is red on a clean base too (pre-existing)". A walk that is red, kept in the tree but run by no gate, hides either a page behaviour that changed (the last row now starts collapsed after sign-in and a view switch) or a walk that went stale with the page.

# Design

Read-only first:
- Find when the walk last passed, and what changed. Check whether the last row starting collapsed is the page's intended behaviour now (collapsed runs) or a regression.
- Check what the walk still covers that no gated walk does (the read-aloud follow across a long channel).

Then one of two outcomes:
- fix the walk (or the page, if the collapsed last row is a regression) and give it a dag step, so it gates; or
- retire it, keeping the fixture `read_start_follow` imports, with a note naming the gated walk that covers what it did.

No fix before coordb's word.

# Acceptance Criteria

- The cause of the hidden row 509 is named: the page's intended collapsing, or a regression, with the change that introduced it.
- Either the walk passes N of N at CPUQuota 25% and has a dag step, or it is retired with its coverage pointed to a gated walk, and `read_start_follow` still passes.
- No walk is left in the tree that is red and runs in no gate.

# Notes

Found during `#2569` (the setup clocks); its batch (b) leaves this walk out. Assigned to cl-flaketriage after `#2569` (coordb, 2026-11-29).
