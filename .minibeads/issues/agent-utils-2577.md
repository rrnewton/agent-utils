---
title: 'settings-reload-loses-change: a setting changed less than one sync pass before a reload is lost, because the first read after the reload applies the older server value'
status: closed
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
created_at: 2026-11-29T17:49:00-05:00
updated_at: 2026-11-29T22:20:00-05:00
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

## Resolution

Fixed and live. The design chosen (the liaison, via coordb) is option (a) without copies of the values, read only by the first read:
- The device keeps one small record (`vibe-talk.settings-sync.record`): per synced key, the server's stamp and a 32-bit FNV-1a hash of the agreed value, under a scope that hashes the page's origin and the token. The token itself is never stored.
- The page takes the synced values and the record as it loads (`captureSettingsAtLoad`, at the top of main.js), before the sign-in runs. The sign-in rewrites some stored values as this page reads them (the read-aloud audio source, for one). Judged after it, a plain record would have pushed that rewrite as the reader's change and moved every other device's setting.
- On the first read, a key is also pending when the recorded stamp is still the server's and the value found at load is not the agreed one. That is the reader's unpushed change: it stands, and the next pass pushes it. A newer server stamp means another write landed first, and the server's value wins, as before.
- The liaison's additions:
  - A record of another server or token, of another format, or unreadable is ignored and cleared, never applied; `forget()` removes it.
  - Two tabs of one device share the record: its write merges per key, and a newer stamp another tab recorded is never moved back.
  - The record is written only at the end of an archive update (`takeServerSettings`, `takePushAnswer`), when its text changed, with no timer.

Landed dca9be095 (the tests) and 27f436e3e (the fix). The gate on 9ecb6aab7 had 262 steps; its only red was vibe-talk.check.search-typing-stays-browser, `#2463`'s +87 px form, and that step's solo exclusive rerun passed. Live in 27f436e3, deployed 2026-11-29 at 10:01 PM ET, with a clean 15-minute watch; the release carries `captureSettingsAtLoad` and the record key. The new version constant has its band in the page ground rules (`SETTINGS_RECORD_VERSION: [1, 1]`).

The acceptance criteria:
- "A change made less than one pass before a reload stands after it, and the next pass pushes it" fails on main for all 42 synced keys and passes with the fix.
- A newer write from another device, made before the reload, still wins over the change. This passes on main and on the fix.
- State persisted by an older page still loads: a record of an older format, or an unreadable one, is ignored and cleared, and the first read keeps the snapshot rule.
- The walk `tests/settings_reload_browser.py` (check settings-reload-browser) runs on the real server at a desk and a phone. The reader turns the cloud voice off and reloads before any settings pass. It failed 3 of 3 on main's page, and passed 3 of 3 with the fix and 3 of 3 at CPUQuota 25%.
- The liaison's three additions each have their cases in the unit table: the scope cases, the three two-tab cases, and the record-write test (no write on a quiet pass, one with a frame, no timer). On main they fail because main keeps no record.
