---
title: 'settings-sync-stale-echo: a setting moved back while its push is in flight is overwritten by the answer to that push (the latest local choice must win)'
status: closed
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- vibe-talk
- owner-ui
created_at: 2026-11-29T17:49:00-05:00
updated_at: 2026-12-01T00:20:00-05:00
---

# Description

The settings sync (`vibe-talk/web/src/core/settings/sync.ts`) pushes local changes to the server once per sync pass (every 1.75 s), then takes back the server's answer and its stream frames. A local value counts as a pending local change only while it differs from the value last agreed with the server. Suppose a reader moves a setting A -> B -> A while the push of B is in flight. The local value is then back at the OLD agreed value, so the answer to that push (or its stream frame), which carries B, reads as the server's newer value and is applied over the reader's newer choice. The setting silently flips back to the value before last. Every synced setting is exposed; the reader sees a toggle that undoes itself a moment later.

This is the cause of the Discuss walk's "the cloud read prepared [], not the Discuss key" (`#2175`). The walk turns the cloud voice off and on again within one pass. When a pass pushes the OFF ("device") in between and its answer is taken after the ON click, the page applies "device" and the read goes to the device voice, with no cloud prepare. The form occurred 5 times on 2026-11-29 (listed in `#2175`).

Evidence, from a local fixture server only, on main 5df3fa07. A probe logged, on one timeline, every storage write of `vibe-talk.voice.read-audio-source` with its stack, every settings PUT and its answer, and the clicks.
- Natural runs: 0 failures in 15 (load1 160-182); the window is narrow.
- With two in-page levers (the pass timer at 100 ms, and the answer to the PUT sending "device" held until the local choice moves on), the walk fails 3 of 3 with the gate's exact message.
- In each failing run the held answer is released, `takeServerSettings` writes "device" to storage, `applySyncedSetting` sets the read audio source, and the switch shows off.

Two related holes, found while building the unit table, also fail on main:
- Two tabs. Our push of B is on the wire, and the other tab's newer C reaches this page in a frame before our own echo does. That happens when a stream subscribed after our write or lagged past it, or when C comes on one of the page's two live streams before our echo comes on the other. C is rightly kept out while our push is unanswered. But our answer, B at an older stamp, is then skipped, and the next pass pushes B again over the other tab's newer C.
- The seed. When another device's value lands between this page's first read and its seed, the server keeps the other value (first writer wins). The page keeps its local copy anyway and pushes it over the other device's value on the next pass, though the code's comment says the other value replaces it.

# Design

The rule: the latest choice wins over an older echo.
- While a push is on the wire, a key is also pending if its local value differs from the value that push sent. The sync keeps the values sent with the push, by key, and clears them once its answer has been taken, or when the push fails. `takeServerSettings` uses them in the per-entry loop and in the whole-document branch for keys absent from the answer. The next pass then pushes the newer local value.
- Once the push's answer has been taken, each key it sent that the reader has not moved since is settled. If the archive (the answer plus every frame met during the push) agrees on a different value, the push lost to that value: another device's newer write, or, for a seed, the earlier device's value. That value is put into force, as it would have been had it arrived after the answer.
- Nothing persisted changes.

# Acceptance Criteria

- A unit table over every synced key, all green with the fix. The cases main gets wrong are red on main:
  - red on main: A -> B -> A with B in flight, the answer before its frame and the frame before its answer;
  - green on main: A -> B -> C with B in flight, answered in order, and with C answered before B's late frame;
  - green on main: a frame carrying the value agreed before the push, met during the push;
  - red on main: two tabs, the other tab's newer change met during our push with our echo missed, and the same change met on one stream before our echo on the other;
  - green on main: two tabs, the other tab's newer change met after our echo or after our answer; and the other tab's change taken before our push, which loses to it.
- A seed beaten by another device takes that device's value, over every synced key (red on main).
- No stuck pending: in every case, the replica, the archive and the server end at one value, and the next pass pushes nothing.
- A walk on the real page with a local fixture server and the probe's two levers: red on main, green on the fix.
- The Discuss walk passes 10 of 10 on the fix at CPUQuota 25%, and the node test glob passes, with load1 and PIPESTATUS recorded.
- `#2175`'s "the cloud read prepared []" known-red signature is retired in the same change, so a recurrence goes red.

# Notes

Owner fast track (the liaison, via coordb). The change has no visible surface, so no stills.

## Resolution

Fixed and live. The rule: the latest choice wins over an older echo.
- While a push is on the wire, a key is also pending if its local value differs from the value that push sent. The values are recorded per push and cleared once the answer is taken (also on failure), in the per-entry loop and in the whole-document branch for absent keys.
- Once a push's answer is taken, a key still at the value it sent but agreed at another value lost to that value: another device's newer write met in a frame that outran this push's own echo, or, for a seed, the earlier device's value. That value is put into force (`takePushAnswer`, at both push sites).

Landed 179dfcf6b (the tests) and 3edacfd88 (the fix, with `#2175`'s known-red signature retired). The owner gate on b93e9002d was green: 261 steps, none failed, incomplete or known-red. Live in 3edacfd8, deployed 2026-11-29 at 7:46 PM ET, with a clean 15-minute watch; the release binary carries `sentInFlight` and `takePushAnswer`.

The acceptance criteria:
- The unit table runs over all 42 synced keys, all green with the fix. Six cases fail on main for every key:
  - A -> B -> A with B in flight, the answer before its frame, and the frame before its answer;
  - two tabs, the other tab's newer change met during our push with our echo missed, and met on one stream before our echo on the other;
  - a seed beaten by another device;
  - the audio-source A -> B -> A case with its late frame.
- The other cases pass on main and on the fix. Among them, the late-frame guard is main's existing behaviour: an older stamp arriving after the answer is dropped by `updated_ms`. It is proven in `vibe-talk/tests/js/core/settings.test.mjs` by the test "`#2576 settings-sync-stale-echo`: for every synced key, the latest choice wins over an older echo, whatever the order of answers and frames, and nothing is left pending", subtest "A -> B -> C with B in flight, C answered before B's late frame".
- No stuck pending: every case ends with the replica, the archive and the server at one value, and a further pass pushes nothing.
- The walk `tests/settings_echo_browser.py` (check settings-echo-browser) failed 3 of 3 on main's page and passed 3 of 3 with the fix, at a desk and a phone.
- The Discuss walk passed 10 of 10 at CPUQuota 25% on the fix (40 contexts, load1 161-208). The node test glob passed 3564 of 3564.
- `#2175`'s "the cloud read prepared []" signature is retired in 3edacfd88, and coordb removed it from the team known-red file, so a recurrence goes red.

Follow-up: the walk's own wait before the race had a gap. When the sign-in's default had already turned the cloud voice on, the walk checked the server before the first pass's seed was answered, and at CPUQuota 25% it failed 1 of 3 runs with "the server does not hold the cloud voice before the race: None". The walk now waits for that answer either way (six of six runs at CPUQuota 25% passed). The fix rides `#2577`'s branch.

2026-12-01 (cl-flaketriage), for #2536's known-red migration: `vibe-talk.check.discuss-browser` had 21 reds in the 7 days to 2026-12-01. Of its 9 kept step logs, 4 show this issue's form ("the cloud read prepared [], not the Discuss key") and 4 show "close/reopen prepared a different key"; one is a wait timeout. Every one of those red heads (4f2225dd, 64db1ec3, 7a130cb2, 814c0fdb, 170854fc) lacks this issue's fix 3edacfd88 (and its tests, 179dfcf6b), so they predate the fix: no regression is shown. Inference: the close/reopen form, a prepared key that differs after a close and reopen, is likely the same settings race. A red of either form on a head that has 3edacfd88 would be a regression and gets its own issue.
