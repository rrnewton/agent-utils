---
title: 'vibe-talk-summarizer-health-walk-stale: the summarizer health browser walk still expects the model name in the banner detail text'
status: closed
priority: 0
issue_type: bug
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T17:04:00-05:00
updated_at: 2026-12-09T16:36:39Z
closed_at: 2026-12-09T16:36:39Z
---

# Description

The summarizer health browser walk fails on main: it asserts the fallback model name inside the health banner's detail text. Since #2723 vibe-talk-summaries-agent-cert-named the banner detail holds the short chip ("Summaries may be incomplete") and the model name sits in the full text behind the Details disclosure. The walk predates that change and was not updated by it, so it is red on clean main with the same assertion (control run 2026-12-06 on b0b406695: "phone-390: banner does not name the model in use: 'Summaries may be incomplete'"). Owner-UI test debt from #2723: a standing banner check that cannot pass hides real banner regressions.

# Design

- Update the walk's assertion to the current banner shape: the open banner shows the short chip in its detail element, and the full reason naming the model sits in the banner's full text behind Details. Assert both: the chip text is the short line, the full text names the model in use, and opening Details shows the full text without moving the rows below (the overlay).
- Keep the healthy-config half: no banner on a healthy server.
- No product change; test-only.

# Acceptance Criteria

- The summarizer health browser walk passes at phone and desktop sizes on main.
- The walk still fails if the banner stops naming the model in use (assert the full text, not only the chip).
- Screenshots of the banner states are kept as before.

# Notes

Found by #2831 vibe-talk-summarizer-health-banner-jump's focused package (2026-12-06): the walk was red on the #2831 tree and red identically on clean main b0b406695 (main control), so it is not a #2831 regression. P0 owner-UI test debt from #2723 vibe-talk-summaries-agent-cert-named.

Resolution (2026-12-09): `60e5c67ca5` read the model from the banner's full text and asserted the short chip, under #2831 vibe-talk-summarizer-health-banner-jump's tag, which is why this issue stayed open. Verified on main 7b1e8e4e82: the walk passes at phone-390 and desk-1280, still fails if the full text stops naming the model, and keeps its screenshots. The design's two remaining halves are now in the walk itself rather than filed as a remainder: a healthy server shows no banner at either size, and opening Details shows the full text as an overlay without moving the first row (within 0.5px). [spacecraft_v1_preview_int]
