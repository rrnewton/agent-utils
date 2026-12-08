---
title: 'wrkslots-project-protection: honour foreign project locks and protection markers during adoption and teardown'
status: open
priority: 2
issue_type: feature
external_ref: gh-362
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-362 (open). A slot with a foreign project lock, including a lapsed lock whose owner has not handed it off, or a project protection marker must stay protected during adoption and teardown. The existing Git mutation hooks need a way to recognize the authorized writer during coexistence. This blocks adopting wrkslots in a consuming harness whose legacy tooling uses its own slot lock and hook-facing credential guard.

Disposition 2026-12-08: open.

# Design

Treat a foreign project lock or protection marker as a hold: adoption and teardown refuse with the marker named, and the refusal distinguishes a live lock, a lapsed-but-not-handed-off lock, and a protection marker. Provide the hook-facing recognition path so the authorized writer passes the legacy Git hooks during coexistence.

# Acceptance Criteria

- Adoption and teardown refuse on a foreign-locked or protection-marked slot, naming the marker and its state.
- A lapsed lock without handoff is still honoured.
- Tests cover live lock, lapsed lock, marker present, and the authorized-writer hook path.

# Notes

GitHub gh-362 (2026-12-01). Related: wrkslots owner and hold records.
