---
title: 'wrkslots-eden-mount-inside-image: an Eden slot''s FUSE mount points sit on the host filesystem even when its backing repository is inside the slots image'
status: open
priority: 4
issue_type: feature
assignee: unassigned
labels:
- wrkslots
- eden
created_at: 2026-11-30T20:23:00-05:00
updated_at: 2026-11-30T20:23:00-05:00
---

# Description

OPTIONAL, low priority (the lead coordinator, 2026-11-30): do not staff this ahead of other work.

Eden mode mounts a slot's checkouts under a host-filesystem directory (`local/wrkslots-eden-mounts/...`), even when the slot's backing repository lives inside the btrfs slots image. The owner's rule (2026-11-29, relayed by another team's lead) is that EdenFS checkouts belong INSIDE the image workspace.

Corrected scope (the lead coordinator, same day): Eden's DATA is already inside the image: `.eden-state`, the buck-out redirection and the backing repository. Only the FUSE mount points are host paths, as the layout doc says (#1730). So the remaining gap is the mount points alone.

# Design

- A supported option that places an Eden slot's mount point, and any client or overlay state not already inside the image, inside the slots image.
- A `findmnt` check proves where each mount sits.
- If the requested placement cannot be honoured, refuse by name, never fall back silently to a host path.
- Keep today's layout as the default until the option is proven.

# Acceptance Criteria

- With the option on, every mount point of an Eden slot is inside the image, and a test checks it with `findmnt`.
- A placement that cannot be honoured is refused with a message naming the path and the reason.
- The layout doc (#1730) describes both layouts.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, from the lead coordinator's report (1:30 PM ET, corrected 1:44 PM ET); the number is from coordb. Unassigned. Related: #1730, #2607.
