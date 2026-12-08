---
title: 'wrkslots-userns-relay: userns slot view blocks adopt/heartbeat/write-handoff/release and agentctl send'
status: in_progress
priority: 1
issue_type: task
assignee: wrkbox
created_at: 2026-12-08T11:52:36.087513006+00:00
updated_at: 2026-12-08T11:52:36.214450772+00:00
claimed_at: 2026-12-08T11:52:36.214450772+00:00
claimed_until: 2026-12-10T11:52:36.214336329+00:00
---

# Description

Found 2026-12-08 by a throwaway Muse userns lane (boxtest) on devbig449. The userns view confines correctly (private HOME image, credentials masked, private tmpfs, new user+mount namespaces), but the control directory is read-only by design (sandbox.py: a slot box never writes the wrkslots control directory), so from inside the box: wrkslots adopt refuses (config.lock EROFS), write-handoff/release cannot run (both require the exact live owner or a descendant, so the coordinator cannot substitute), and agentctl send refuses (registry lifecycle lock read-only). Root isolation evidently relays these (privexec) for claude/codex; userns has no relay, so Muse userns lanes cannot complete the slot protocol or report. Fix direction: bind the narrow writable set the protocol needs (wrkslots state files and handoff sidecar creation, agentctl locks and agents queue dirs) without exposing other slots or slot images, or relay owner commands outside the box like root does. Acceptance: a Muse userns lane adopts (or start-binding is documented sufficient), heartbeats, sends agentctl messages, writes a handoff, and releases, while other slots, slot-images, and credentials stay masked and the real HOME stays unwritten.

# Acceptance Criteria

Muse userns lane completes adopt/heartbeat/send/write-handoff/release; confinement probes still pass (masked credentials, private tmpfs, no real-HOME writes, other slots invisible); regression tests cover the writable set.
