---
title: 'stopping-recovery: a half-stopped native record retires only on the dead proof'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T01:21:27+00:00
updated_at: 2026-12-14T01:21:27+00:00
closed_at: 2026-12-14T01:21:27+00:00
---

# Description

[spacecraft-preview] A coordinator that stopped itself with
`agentctl stop NAME --handover-to NEW` left its record at lifecycle
`stopping`, and `--retire-dead-native` then refused it by lifecycle
alone. No live registry was read for this work; the code and fixtures
reproduce every case. The number was free across all refs and worktree
heads when checked (987 revisions, 630 unique issue trees), with #3049
chat-lookup-state-failures in flight and the reserved 3200 block left
alone. Held work is excluded apart from the changelog and version
copies.

The cause is the order of an ordinary interactive stop, in both
editions. The Rust coordinator guard moves the designation to NEW
first, by design, and it stays there if the stop fails (#721
agent-teams-coordinator-handover; the designation and handover are
Rust-only). The stop then holds the agent lifecycle lock, proves the
pane, captures its output, writes `stopping`, ends a Muse harness,
closes the recorded pane, and only then writes `stopped` and archives.
A caller inside that pane can die in the middle: ending a Muse harness
signals the pinned process tree, the caller under it included, and
closing the pane can end a caller for any harness. A crash or kill in
the same window leaves the same record. There is no stopping stamp to
age, and none is needed: a recovery that holds the lifecycle lock is
not concurrent with a stop that respects it, a hung stopper makes it
wait, and a dead one has released it.

Every dead form then refused before its proof. `--retire-dead-native`
accepted only `running` or `launch_failed`, so `agent_not_found`, the
previous-boot proof and a custom plain shell were never reached, and
an unknown status printed no `dead_native_recovery` command. The exact
managed-dead idle-shell path named `stopping` only to refuse it, which
matters because a pane back at its shell may still carry a Herdr agent
name. A pane-missing tabs row named no retire shape either. Two
ordinary cases already worked and still do, probed on fixtures: a
checked live record retries the close, and a record whose tab is gone
archives closing nothing. Three maintained cases were red first on
exactly those gates: dead-native, managed-dead and status.

# Design

`stopping` joins the records the two existing dead proofs may judge,
with no new flag, timestamp, detached finisher or weaker evidence.

`--retire-dead-native` accepts a running, stopping or launch-failed
interactive Herdr record. The token and raw `agent.json` digest still
pin the generation, queue and identity locks and pending rename and
move guards still apply, and the proof is made again before
publication: Herdr reports the agent gone, the previous-boot proof
holds with no live session holder, or a custom pane is proved a plain
shell. It archives the exact pinned bytes, `stopping` included, and
closes nothing. The Python edition also gains that custom-shell leg,
which only the Rust edition had (#744 restore-pane-reuse); a failed
shell look proves nothing. One eligibility rule in each edition serves the retirement
and the unknown status command, and the Rust tabs listing names the
same retire shape.

Ordinary stop accepts a running or stopping owned record for
managed-dead retirement. The token is still required, and the exact
one-pane tab, workspace, cwd, absent agent and session and
descendant-free idle-shell generation are still proved around output
capture and again before the close. It closes only the recorded pane
and archives `stopped`. Slot judgement and `--keep-slot` are
unchanged, so a kept slot stays awaiting a coordinator.

A live or unproved agent refuses both dead paths: a Herdr agent still
present, a busy custom pane, an unavailable Herdr, and a missing pane
in the current boot with a stale Herdr object all change no record and
close no pane. The coordinator guard is untouched: a live designated
coordinator still needs a handover or an explicit force, dead paths
still warn and proceed, and recovery of the old coordinator moves no
designation back. Stop help in all four CLIs, the user guide, both
skills and the harness matrix sequence name the recovery; it is
lifecycle, not harness support, so no matrix cell changes. Agentctl
0.4.6, the patch from this base, in every copy.

# Acceptance Criteria

- Both editions: a stopping record archives its exact bytes, closing
  nothing, when Herdr reports the agent gone, on the previous-boot
  proof, and for a custom plain shell. Live, same-boot missing, busy
  custom and, in the Python fake, unavailable cases refuse with the
  record byte-identical and no pane closed.
- Both editions: a stopping pane at the exact idle shell refuses
  without the shell proof and without the token, then closes only the
  recorded pane and archives `stopped` with its output. The
  differential case refuses an unproved stopping record and then
  recovers it in both editions with the same result.
- Unknown stopping status prints the pinned dead-native command,
  `--keep-slot` included for a slotted record, and that command works
  without consulting wrkslots. A Rust pane-missing stopping row names
  the retire shape, and a stopped row still names none.
- A handover made before the half-finished stop stays on the new
  coordinator after recovery, and its record stands. Existing live,
  launch-failed, adopted, headless, turn-runner and cloud stop tests
  stand.

# Notes

[spacecraft-preview] Resolution: a half-stopped native record is
judged by the dead-native and exact idle-shell proofs a running record
already had, under the lifecycle lock, in both editions; status and
tabs name the form, a handover stays where it was put, and live or
unproved records refuse.

Residuals, named rather than hidden. A self-stop still cannot finish
synchronously from inside the pane it closes; no detached finisher is
added, so another caller runs the recovery. Revive and restore
still do not accept a stopping record, so a proved-dead stopping lane
is retired and started fresh, not revived in place. A missing pane in
the current boot with a stale Herdr object still refuses the dead
paths (#1944 agentctl-revive-missing-pane-dead-proof's rule), although
an ordinary stop whose tab is gone archives as it always did. An adopted stop never writes `stopping`, so a
hand-edited adopted, headless or turn-runner record gains no form;
cloud keeps its ordinary retry, retire-dead-native stays Herdr-only,
and the Python managed-dead path stays Herdr-only where the Rust one
also serves tmux. Status takes no lifecycle lock, so it may print a
command while a stop is truly in flight; the lock, digest and repeated
proof decide when it runs. A hung lock holder makes recovery wait, a
same-account process ignoring the lock can race it as elsewhere, and a
stopping coordinator target is still designatable as before, because
only a launch-failed target is refused there.
