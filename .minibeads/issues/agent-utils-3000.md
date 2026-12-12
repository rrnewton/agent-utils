---
title: 'agentctl-stop-keep-slot: retire a lane''s process and tab while keeping its slot'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-12T00:00:00+00:00
updated_at: 2026-12-12T00:00:00+00:00
---

# Description

GitHub: https://github.com/rrnewton/agent-utils/issues/399

A coordinator needs to retire an agent's harness and tab while keeping
its worktree slot: the lane handed the slot to a successor, or the slot
still holds work to land. Today `agentctl stop` couples process
retirement to slot removal in both editions: a `wrkslots slot-blockers`
judgement runs before every interactive retirement branch, any blocker
refuses unchanged, and an empty judgement auto-removes the slot after
archival. A still-open slotted pane therefore has no safe sequence at
all, because the census counts the lane's own harness and shell as
`live-processes` in the slot.

Two handoffs explain the released case. `slot-blockers` tests only the
structured handoff that owner-alive `finish` sets; `write-handoff`
publishes a generation-bound prose sidecar and `release` appends an
owner-released event bound to it, neither setting the structured
record, so a RELEASED slot still reads `no-handoff`. Real `remove`
admits released or dead slots, requires the sidecar read, salvages, and
synthesizes the structured handoff itself; `branch-changed` is likewise
salvageable drift for a proven-dead owner and a hard blocker only in
the collector. The fix is not a second handoff rule in agentctl.

After a lane exits itself its status is unknown and its pane stays open.
The managed-dead path needs an expected token, and
`stop --retire-dead-native` demands a token marker and the raw record
digest that neither `status` nor `doctor` printed anywhere copyable.

# Design

`agentctl stop NAME --keep-slot` is the coordinator's explicit assertion
that the slot stays. Wrkslots is not consulted at all — no
`slot-blockers` judgement, no removal, no claimed generation — so a
broken or slow slot manager cannot block the escape hatch, and the slot
and any successor's use of it are untouched. Default stop is unchanged.

No parallel state: the archived `agent.json` already carries
`slot`/`slot_project`/`cwd`, the archive's `stop.json` (merged, never
overwriting a closed-foreign reason) records
`slot_kept: {slot, project, kept, awaiting: coordinator}`, and the stop
result carries the same object. Wrkslots' active record is not
rewritten: its owner identity stays, dead or released, so the slot is
unowned in agentctl and awaiting a coordinator decision, never falsely
"unowned" in wrkslots. Later removal is wrkslots' judgement by its own
rules: released slots can go once the handoff is read and the slot is
unused; unreleased slots still wait for dead owner, TTL, and liveness.

Every existing agentctl guard still applies and none is silently
bypassed: name lock, record double-load, expected token, pending move,
the Rust designated-coordinator handover, moved/sibling/human pane and
workspace/identity refusals, terminal capture, queued UI input refusal
unless `--discard-queued-input`, and the identity rechecks before close.
Only the recorded pane closes (identity is the record's pane, never the
shared cwd), so a successor in the same slot is never killed. There is
no idle check, as in ordinary stop: a working lane can be closed, its
undelivered prompts are stranded-cancelled with a coordinator notice
and its maybe-typed in-flight prompt quarantined, nothing replayed.
`--keep-slot` refuses by name when the record holds no slot and on the
non-interactive paths the slot gate never covered. A repeat stop
refuses. Printed retries carry `--keep-slot`.

One documented coordinator path per case (user guide, skills):

- Live, handed-off, released, or successor-held:
  `agentctl stop NAME --keep-slot`.
- Harness exited, pane at its idle shell: the same command refuses
  asking for a token and prints the exact retry with the marker and
  `--keep-slot`; that closes the recorded pane.
- Unknown native: `agentctl status NAME` prints `dead_native_recovery`
  with the token marker, the raw `agent.json` SHA-256, and the whole
  `--retire-dead-native ... --keep-slot` command. It re-proves Herdr
  reports the agent gone or the previous-boot proof, archives the
  pinned record bytes, and closes no pane. An unknown or mismatched
  agent still present in the pane refuses identity as before; no flag
  closes a pane agentctl cannot prove it owns.

# Acceptance Criteria

- Live idle/done with no handoff: `--keep-slot` closes the recorded
  pane/tab, archives, records the slot awaiting a coordinator in the
  result and the archived `stop.json`, never calls wrkslots, and
  stranded-cancels undelivered prompts; default stop still refuses.
- Branch-changed successor slot: slot bytes, branch marker, and dirty
  files are untouched and the successor's pane and record survive.
- Already RELEASED with a handoff: default stop's `no-handoff` cause is
  named above and `--keep-slot` bypasses the judgement correctly.
- Dead pane open at an idle shell: the tokenless refusal prints a retry
  carrying the marker and `--keep-slot`, and it closes the exact pane.
  Unknown native: status prints the marker, record digest, and exact
  command, and that command archives the pinned bytes closing nothing;
  mismatched identity still refuses.
- Sibling pane, queued UI input, no-slot, non-interactive, and repeat
  stops refuse by name; a broken wrkslots does not block a kept stop.
- Both editions, same result shape and refusals, legacy CLIs included;
  harness support matrix, user guide, coordinator and agentctl skills,
  and stop help carry the exact teardown sequence in the same commit.

Verified on main: keep-slot Rust 7 and Python slot-retire 21 tests pass.

Review: Legacy coordinator guard bypass and help/matrix sequence remain. This issue stays open.
