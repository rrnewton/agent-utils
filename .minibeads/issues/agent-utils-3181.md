---
title: 'wrkslots-released-live-owner: Eden salvage accepts a released slot'
status: open
priority: 1
issue_type: bug
assignee: mu-shadow
labels:
- wrkslots
created_at: 2026-12-18T00:11:52.308886+00:00
updated_at: 2026-12-18T00:11:52.308886+00:00
---

# Description

[galaxy mu-shadow] Admission already accepts a release in effect from the exact owner generation in place of the owner's death and the heartbeat TTL, but the Eden salvage gate didn't. A finished, released slot whose checkout needed salvage therefore couldn't be removed while its owner process kept running, and the slot still counted as owned, so the next create was blocked.

# Design

- The rule is narrow: coordinator-authorized removal may salvage Eden work when either the proven dead-owner conditions hold, or admission carries a release in effect from the exact owner generation.
- A live owner who hasn't released still gets no salvage, and an owner-consented handoff doesn't change that, because a read handoff says the work is described rather than given back. An unauthorized caller archives nothing.
- The receipt and recovery name the real basis, `owner-released`, instead of claiming dead liveness.
- The Rust edition refuses Eden removal by name and already honours a release for ordinary removal, so there's no mirrored writer.

# Acceptance Criteria

- Regressions cover a released live owner removed with its work archived, the same removal refused without authorization, an unreleased live owner refused, and the dead owner keeping its path.
