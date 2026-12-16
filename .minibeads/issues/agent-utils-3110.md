---
title: 'wrkslots-remove-owner-handoff: host-context removal must carry the live owner proof'
status: open
priority: 2
issue_type: bug
labels:
- wrkslots
created_at: 2026-12-16T01:20:00Z
updated_at: 2026-12-16T01:20:00Z
---

# Description

A clean validate slot can't retire while its exact owner lives when
the dispatcher hands removal to a host service. The owner shell's
parent is the recorded owner pid, but `--owner-pid` still says the
owner isn't in the invoking ancestry, because the invoking process
is now the host service. Leaving the flag out doesn't help either,
since ordinary removal rightly refuses a live owner. Release isn't
a route around it because release refuses validate slots.

The host-context handoff already proves the coordinator through a
live pipe writer descended from it. It carries no equivalent owner
proof, and the removal code explicitly refuses `--owner-pid` beside
host-context evidence. That's the gap: each identity is provable on
its own route, while the route a dispatcher actually takes can't
present both.

# Design

Extend the host-context removal handoff with the recorded owner
identity and proof that a live pipe writer descends from that owner,
beside the existing coordinator proof. Recheck both generations and
both writers under the removal locks. The owner proof applies only
to single-slot `remove --validate-complete`, exactly where
`--owner-pid` applies today, and it doesn't weaken census, salvage,
generation, or live-use checks.

A claimed pid or start ticks alone aren't proof. The pipe holder is,
in the same way the coordinator handoff and slot-box relay already
derive authority from live host evidence rather than shim claims.

# Acceptance Criteria

- A dispatcher service removes one clean validate slot when live
  writers prove both the coordinator and the exact recorded owner.
- A wrong owner, a changed generation, a dead writer, or a writer
  outside the owner's descent refuses before mutation.
- Direct owner removal, coordinator-only host removal, batch
  validation, and ordinary live-owner refusal keep their answers.
- Both editions agree where the remove path is shared, and the
  refusal names which proof failed.

Host and slot details stay out of this issue.

# Notes

## Progress

The Python handoff now carries both proofs, including the absent-row
route, and the guide names every dispatcher variable. Rust refuses
the whole host-context family by name. Focused lifecycle tests cover
present and absent rows; a dispatcher still has to produce the owner
pipe in production, and the assembly gate still owes the wider
coordinator-only, batch, and ordinary refusal coverage.
