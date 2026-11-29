---
title: 'settings-reload-loses-change: a setting changed less than one sync pass before a reload is lost, because the first read after the reload applies the older server value'
status: open
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
created_at: 2026-11-29T17:49:00-05:00
updated_at: 2026-11-29T17:49:00-05:00
---

# Description

A local settings change made less than one sync pass (1.75 s) before the page reloads has not been pushed yet. After the reload, the first read judges which keys are pending against the local values snapshotted at start (`settingsAtStart` in `vibe-talk/web/src/core/settings/sync.ts`), and those already hold the unpushed change. So the key does not read as pending, and the server's older value is applied over the reader's change. The change is lost without a word.

It shows in every passing trace of the Discuss probe behind `#2576`: the walk's last OFF, then the reload, then the server's older value applied.

# Design

This changes persisted state, so a design note comes first, weighing two options:
- (a) keep the agreed state and the pending keys across reloads;
- (b) flush pending changes on pagehide (a keepalive request), and mark them pending in storage so that the first read after a reload does not overwrite them.

The smallest change that makes "the latest local choice wins" hold across a reload is preferred. The work stacks on `#2576`'s tip, since it touches the same file.

# Acceptance Criteria

- A unit test that changes a setting, reloads within one pass and takes the first read: the local change stands and is pushed by the next pass.
- In the same test, a real newer change from another device, made after the reloaded page's change was pushed, still wins.
- State persisted by an older page still loads.
- A walk with a reload within one pass on the real page and a local fixture server: red on main, green on the fix.

# Notes

High priority, not a fast track. Assigned to cl-flaketriage after `#2576`.
