---
title: 'vibe-talk-full-width-gate-fallout: browser walks learn wider rows and the unclassified banner'
status: open
priority: 1
issue_type: bug
assignee: vt-snippet030
labels:
- vibe-talk
created_at: 2026-12-16T18:50:25.312403476+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

[galaxy vt-snippet030] The 0.7.0 async gate (9343a42a53, #3221 vibe-talk-full-width-messages) exited red with 10 browser steps, and its commit body predicted walks that price a person's old inset would need updating. Three families: fixture heights that wider, shorter rows no longer reach; test bots that are now unclassified, whose warning banner eats the click a walk meant for the row; and geometry knock-ons to confirm on rerun. Classify the test cast properly rather than weakening the banner, and make fixture heights robust to wider rows instead of pricing exact pixels where possible. If geometry-restyle or typing-scroll turns out to be a real user-facing defect, stop and tell au030-coord before building on it.

Typing resumed from scrollback lands by the browser's own caret reveal, and Send sits under the keys in that landing (top 596 in a 579 viewport, measured 2026-12-16). That landing predates 0.7.0 and belongs with the iPhone keyboard work, so this series doesn't chase it; the walk has only ever measured the box.

# Notes

Status, checked at d54e275c88: the three families are fixed in e36ae237b3 and 7f357bbf6a, but this stays open for the one thing the issue actually asks for, which is a rerun that confirms them together.

e36ae237b3 reran nine of the ten walks green in Chromium and said plainly that the phone screenshots were still running, so they belonged to the async gate rather than to that claim. 7f357bbf6a fixed the deterministic screenshots red behind them — state 42 asked whether a row lacked data-is-reply, which the page always sets, so the full-width edge case never fired — and scenes 42 and 81 then passed on android-412 in isolation, with thread-reply-boxes passed twice and still classified as flake.

Residue: one async or full gate rerun on a current tree showing the ten steps green together, recorded here with its run id. Nothing else is owed. Typing resumed from scrollback still lands Send under the keys, which predates 0.7.0 and belongs with the iPhone keyboard work, and geometry-restyle was fixture pricing rather than a user-facing defect.
