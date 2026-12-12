---
title: 'tab-hygiene-after-refused-restore: reconcile the recreated layout when restore refuses the team'
status: closed
priority: 2
issue_type: bug
external_ref: gh-371
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-12T08:45:00+00:00
closed_at: 2026-12-12T08:45:00+00:00
---

# Description

Filed from GitHub gh-371 (open). In the December 1 recreation, restore refused all lanes and never reached its tab_hygiene step, leaving tabs out of order with blank shells present. The standing watcher should reconcile canonical tab order and safely clean verified orphan shells after a restart even when team restore remains incomplete, and report workspaces left unprocessed.

Disposition 2026-12-08: open, fenced from #1793 agentctl-workspace-cultivation (the broad cultivation programme) and #1225 workspace-goal-reconciler (repair toward a declared tab goal). This issue is only the refused-restore path: hygiene must still run when restore refuses the team. #2878, the related identity-refusal record, is absent in this slot, so do not assume its scope or slug; confirm where it is filed before depending on it.

# Design

The watcher's hygiene pass runs independently of restore completion: it reconciles order and verified orphans in workspaces whose restore failed, preserves live registered panes, foreground jobs, unsent input and anything unverifiable, and reports unprocessed workspaces with reasons.

# Acceptance Criteria

- After a refused restore, the watcher reconciles order and closes only verified orphan shells.
- Unprocessed workspaces are reported with the reason.
- A test exercises the invariants after a refused restore.

# Notes

GitHub gh-371 (2026-12-01). GitHub tab-management work is also tracked at gh-345.

## Resolution

[spacecraft-preview] Mostly landed before this issue was picked up, and verified rather than duplicated: `restore::watch` already ran `hygiene_pass` every pass beside (never behind) the restore check, with the #2807 own-workspace proofs, grace, empty-composer and close-time re-checks, and #2878 made a runner the default. So the December 1 layout staying unreconciled means no runner was running, its duty or pin was off, or a part of the pass skipped silently; which one is not provable from this tree. The silent skips were the remaining defect: no guarded Herdr socket, an unreadable shown order or tab listing, a refused move, and a failed close or rename all read as a clean pass, and the watcher's persisted grace clocks ignored the boot, so a shell Herdr recreated under the same pane id could close on the first pass.

Now every pass names what it could not process in `unprocessed_workspaces` (watch health and `tabs --apply` alike; part `tab_order`, `closes`, `label_sync`, `viewers`, `promotion` or the whole `tab_hygiene` pass, workspace id when one can be named, and the reason — pin, duty off, check only, lock, unproven own workspace, incomplete census, snapshotting client, `close_bare_shells` off, and the failures above), the watcher's clocks obey the standalone freshness rule, and tests drive a full watch pass after an incomplete report that refused the coordinator and every lane: canonical order is restored, only the verified orphan shell closes, and registered seats, a foreground job, unsent input, an unverifiable claim and another workspace stay. Python has no watcher (`watch` and `tabs` are Rust-only refusals there), so no second edition exists to change; the user guide both editions print carries the contract. GitHub gh-371 was still open when read and is not closed by this tree change alone.

Review fixes (#2912 tab-hygiene-after-refused-restore): a close-time re-check whose evidence could not be read (registry reload, unreadable listing, pane, screen or report, failed idle-shell proof) is unchecked and unprocessed, while positively changed evidence stays a healthy skip; standalone viewer suppression, viewers under an incomplete census, watch viewer errors and promotion errors are named parts; grace clocks carry their own `hygiene_clocks_checked_at` observation stamp, so a pin, a duty off, check only or a failed census cannot launder them through a refreshed health or state file, and an unnamed boot never matches; restore's final row names a dry run, a duty off and an error too. Tests drive each case.
