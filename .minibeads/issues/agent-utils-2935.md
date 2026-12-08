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

# Design

Approved direction: a host relay, not writable binds (coordinator GO
2026-12-08, allowlist as the security boundary).

Writable binds were rejected on evidence: the active shard and event
log are per machine, so a writable control directory lets box code
forge events or rewrite another slot's owner row and then pass owner
authentication honestly; atomic replacement stages temp files in the
destination directory, so the control directory itself would have to
be writable, exposing every sidecar and journal and letting planted
temp files block all mutations. Agentctl lock and queue binds have
the same shape (lock split-brain, forged prompts with forged sender
headers). Two corrections from the scout: the test-run sudo guard is
not a relay, and root isolation has no registry relay either (its
relay only launches the harness), so root lanes share the gap.

The relay: an in-box shim detects a slot box and re-runs the verb on
the host through the user manager (`systemd-run --user --wait
--pipe`, the slot-image host handoff precedent). The pid namespace
is shared, so host `/proc` ancestry means the same thing on both
sides. Proof is a live pipe holder descended from the recorded
owner (pid plus start ticks plus boot id) inside the slot's own
cgroup slice, rechecked under the control locks at execution time;
the host derives every pid from the holder, never from shim claims.
The allowlist is exactly `adopt`, `heartbeat`, `write-handoff`,
`release`, and `transfer-owner` for wrkslots and `send` for
agentctl, and the named slot must match the caller's slice. The
host builds argv from its own binary path; shim text rides as data.
Handoff sources translate by re-reading a home-layer source at its
host path with device, inode, size, and digest compared, or travel
as contents on the proof pipe for a private-tmp source. Start
binding already covers adopt for agentctl-launched lanes; relayed
adopt covers manually boxed lanes. Agentctl send resolves
manager/children targets host-side from the proved sender and
stamps the sender header itself.

Every relayed command is logged with slot, argv, and verdict. When
the user manager is unreachable the relay refuses by name with the
remediation, as the image handoff does. No persisted format
changes: host writers produce the same events, shards, sidecars,
and queue items, and the box view stays byte-identical.

Required negative tests: a forged active row or event, a cross-slot
send, temp-file planting in the control directory, and stale-pipe
replay after owner death all refuse. Slices: (1) wrkslots relay
core in both editions, (2) agentctl send relay in both editions,
(3) read-only lock-descriptor fallback for in-box readers, (4)
docs. Tests use throwaway test slots only.

# Acceptance Criteria

Muse userns lane completes adopt/heartbeat/send/write-handoff/release; confinement probes still pass (masked credentials, private tmpfs, no real-HOME writes, other slots invisible); regression tests cover the writable set.
