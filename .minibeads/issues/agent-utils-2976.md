---
title: 'vibe-talk-voice-send-wording: the voice send card is already terse, and the long answer-lost seam sentence is dead wording'
status: closed
priority: 1
issue_type: task
labels:
- vibe-talk
- ui
created_at: 2026-12-09T16:22:53Z
updated_at: 2026-12-09T16:22:53Z
closed_at: 2026-12-09T16:22:53Z
---

# Description

[spacecraft_v1_preview_int] The 2026-12-09 owner-UI audit (S81, gap G7) flagged the voice spoken-yes card as still carrying a long sentence — the chat service's answer was lost, so nobody can say whether your yes posted it — where the ordinary Sending card is terse ("Sending…", "May have posted. Check the thread, then Retry or Dismiss."). A live check on f33700a0f confirmed that sentence in the served bundle.

Reading the rendering path shows the sentence is dead. `reportSpokenOutcome` draws no transcript seam for a send that went whole, in part, or unconfirmed: those are the frozen card, which already says "Sent to <channel>", "Partly sent to <channel>" or "Not confirmed: <channel>", with the status line "Could not confirm the send — check the channel." for the unconfirmed case. The existing commit-failure tests pin exactly that: no seam beside the frozen card, and the card's terse words. The one not-confirmed seam that does draw (a request that never came back) is labelled "Not confirmed", and its explanation lives behind a disclosure inside the seam word band, whose floor exists so an explanation is shortened rather than deleted. Shortening that detail to card terseness would break the floor on purpose.

So no visible wording is wrong. What is wrong is that the seam table ships three sentences and labels no path can draw, and an audit reading the bundle will keep finding the long one.

# Design

Delete the `sent`, `partial` and `unconfirmed` entries from `SPOKEN_YES_SEAMS` and `SPOKEN_YES_SEAM_LABELS` in `web/src/core/call/seams.ts`, keeping those kinds as card outcomes so `spokenOutcomeKind` still names them for the status line and the assistant's notice. No visible wording, tone, notice or card changes.

# Acceptance Criteria

- A unit test red on main first: `sent`, `partial` and `unconfirmed` are still outcome kinds, and `spokenYesSeam` gives none of them a label or a sentence.
- The seams that do draw keep their labels and stay inside the seam word band; the commit-failure page tests still show no seam beside a frozen card.
- The long answer-lost sentence is absent from the built page.
- A still shows the unconfirmed frozen card's terse words.

# Notes

Resolution: this change. The dead sentences and labels are gone, the kinds survive as card outcomes, and nothing the owner sees moves. Filed and closed together because the audit finding was a bundle-reading artifact, not a visible defect; a future wording complaint about a surface the owner can see is a new issue naming that surface.
