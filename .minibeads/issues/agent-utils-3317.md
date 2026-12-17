---
title: 'vibe-talk-changelog-issue-citations: eight changelog citations point at the wrong issue after two number collisions'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- tracker
created_at: 2026-12-17T20:30:00+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Channel-alphabetical shipped citing #3208 before tab-gardening took that number, so its record is now #3315. The push delivery banner was properly #3226 until a replayed dagrun commit replaced its file with broker telemetry, so its record is now #3316. An issue-files-only commit couldn't fix the changelogs, which still cite the old numbers in eight places.

# Design

Rewrite the #3208 channel citation to #3315 and the seven #3226 banner citations to #3316, keeping the old number in parentheses on the first mention of each. Commit messages can't be rewritten and will say the old numbers forever, so the parenthetical is what lets a reader connect them. Don't touch #3226 citations that really mean broker telemetry.

# Acceptance Criteria

- Every changelog citation for the channel order and the push banner resolves to #3315 or #3316, with the original number named once.
- Broker telemetry citations still point at #3226.

# Notes

Found by the December directive audit; the collision evidence lives in #3315 and #3316.
