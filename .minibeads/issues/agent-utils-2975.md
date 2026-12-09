---
title: 'eden-in-image-mounts: Eden mounts inside the worktrees image behind a discovery proof'
status: closed
priority: 1
issue_type: task
assignee: wrkbox
created_at: 2026-12-09T11:30:00.000000000+00:00
updated_at: 2026-12-09T16:00:00.000000000+00:00
---

# Description

eden-in-image-mounts: Eden mounts inside the worktrees image behind a discovery proof

Plan C of the in-image Eden plan (owner decision 061, guard argument approved): wrkslots allows Eden mount points inside the worktrees image and moves Eden redirection scratch into the slot, lifting the #1730 outside-project refusal safely. Default stays plan A (outside mounts); C enables per project config only, with no in-place migration of live slots.

Guard terms (approved):
- G1: every in-image create proves Sapling discovery from the host namespace, both forms (`sl -R <mount> root` and discovery `sl --cwd <mount> root`), canonicalized paths compared. Refusal rollback is complete and verified: eden remove + daemon stop+disable + subvolume delete + no row recorded, verify_removed passing on the rollback path.
- G2: an ancestor scan names escaping ancestors in the refusal text ("discovery escapes to <ancestor>"); scan results are recorded in the create report even on success.
- G3: a discovery mismatch at a live in-image mount is a doctor ERROR finding; restart-slot-daemons treats it like a dead daemon (named, never used). Status eden_discovery covers in-image mounts from day one.
- Redirection: bind preferred, symlink fallback recorded per slot; teardown unbinds and verify_removed checks target-gone + orphaned-bytes-not-grown for both forms.
- Tests include the escape fixture (an ancestor repository makes discovery escape; create refuses and rolls back clean), the G1-skipped mutation red, and the cap-partition differential for the new mount shape.

Buck-out placement (owner option ii) is the sibling slice #2973 buck-out-cache-root; the NFS evaluation is #2974 eden-nfs-protocol.

Renumbered from #2969 (collided with the landed trust-detector issue of that number; the Eden code landed as b7a13089b citing the old number, refs updated to #2972, then to #2975 after #2972 collided with mb-sync-fqdn-sweep, in the renumber commits).

Landed: b7a13089b (Eden C train, incl. #2973 buck-out root and the #2974 protocol key). Live trial pending the consuming project gitlink advance (trial handoff in the lane scratch).
