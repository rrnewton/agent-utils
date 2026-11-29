---
title: 'settings-forget-reseeded: a setting forgotten on another device is seeded back by this device on its next load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
created_at: 2026-11-29T18:59:00-05:00
updated_at: 2026-11-29T18:59:00-05:00
---

# Description

Forgetting a synced setting removes the server's row, and the shipped default is its turn again. Another device that still holds the old value in its own storage undoes that forget the next time it loads.
- Its first read finds the key absent from the server's document.
- With nothing agreed yet, the absent key is read as one the server has never held (the archive takes `null` at stamp 0).
- The device's local value then becomes a seed, and the server takes a seed wherever it holds no row (first writer wins).
- So the forgotten value comes back on every device.

The code is `vibe-talk/web/src/core/settings/sync.ts` (`takeServerSettings`' whole-document branch and the seed list in `syncSettingsOnce`) and the server's seed insert in `apply_client_settings`.

Found while designing `#2577`. This is today's behaviour, not a regression.

# Design

The first load cannot tell "never held" from "forgotten" today, because a forget leaves no trace on the server. Options:
- The server keeps a tombstone for a forgotten key (its stamp, no value), and a seed does not resurrect a tombstoned key.
- The device's per-key record from `#2577` (server stamp and value hash) shows that this device agreed a value before. Its absence on the server then reads as a forget, not as a never-held key to seed.

Prefer the smallest change that keeps a seed's purpose: carrying a device's settings to the server once, the first time settings sync.

# Acceptance Criteria

- A unit test: device 1 forgets a key that device 2 still holds, and device 2 reloads. The key stays forgotten on the server and on both devices (red on main).
- A key that no device has ever synced is still seeded from the first device that loads.
- State persisted by an older page still loads.

# Notes

Normal priority, unassigned (coordb, 2026-11-29).
