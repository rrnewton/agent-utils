---
title: 'wrkslots-failed-hook-journal-blocks-all-slots: a create whose post-provision hook failed leaves a journal that refuses every mutation of every other slot until recover'
status: closed
priority: 1
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- recovery
created_at: 2026-11-28T06:43:00-05:00
updated_at: 2026-11-29T00:15:00-05:00
---

# Description

On 2026-11-28 the consumer's coordinator on another host reported this, relayed by the consumer's lead. A slot create for the consumer's parent repository failed in its post-provision hook: a submodule clone got HTTP 403 from a filtered session. The cause was a mirror-map entry in the consumer's own host-local hook configuration, not agent-utils code, and the consumer maintains it. The failed create left its CREATE journal behind. Until someone ran `wrkslots recover` for that slot, **every** wrkslots mutation on the registry refused, for every other slot and owner.

This is the third report of the same shape:
- 2026-11-23: a submodule hook failed with "git-submodule cannot be used without a working tree". Every lane's heartbeat was refused, and one lane's lease TTL lapsed (#2145).
- 2026-11-24/26: a create that failed before creating anything blocked every later removal while its coordinator lived (#2332).
- 2026-11-28: this report.

Code on main (ab345c7c): `_assert_no_journal` in `py/wrkslots/cli.py` refuses while any outstanding journal blocks the command. It steps past exactly one kind of journal: a finish journal whose actor is provably dead and which is scoped to a different slot (#1700). A create journal always blocks every caller: with a live actor (busy), a dead actor, or in its `leave-for-inspection` state after a recorded hook failure. Today's remedy is `wrkslots recover --coordinator-pid PID --slot SLOT --abort-create` (or a plain `recover` that re-runs the hook). It works, but it must come from the right process ancestry, and until then unrelated slots stay blocked.

# Design

- A create whose post-provision hook failed must fail **that slot** by name and leave the rest of the registry usable. Two shapes to choose between:
  - (a) roll the slot back at once, removing the provisional worktrees and branches as `--abort-create` does today, when the hook failure leaves nothing worth inspecting; or
  - (b) keep the slot as a named failed create, which refuses only mutations of that slot.

  In both shapes, `status` and `doctor` list it as a failed create with the exact cleanup command.
- Mutations of other slots, including create, heartbeat, hold, handoff, release and remove, proceed past such a journal with a note naming it, following the #1700 pattern for dead finish journals. Commands that rewrite registry-wide state keep refusing, and the refusal names the slot and the command.
- A create journal whose actor is live and mid-operation keeps its current busy/wait behaviour. This change is about failed creates, not running ones.
- This changes how slot creation recovers, so the design goes to the consumer's lead before code, as the lead coordinator promised on 2026-11-28.

# Acceptance Criteria

- Test: a create whose post-provision hook exits non-zero leaves the registry usable. A create, a heartbeat and a remove of other slots succeed (with a note naming the failed slot). Mutations of the failed slot itself refuse with the cleanup command.
- Test: `status` lists the failed create and its cleanup command, and the cleanup command clears it.
- Test: a live, mid-operation create journal still makes other writers wait or refuse as today.
- #2145's and #2332's acceptance tests pass, or are explicitly covered by these tests, so the three reports close together or are linked as closed by this one.

# Notes

Workaround until fixed: `wrkslots recover --coordinator-pid PID --slot SLOT --abort-create`, run under the creating coordinator. #1431 already forgives a failed submodule-init hook on abort. Related: #2145 (heartbeats of other slots refused by a create journal), #2332 (removals blocked by a failed create that created nothing), #1361 (create runs fetch, worktree adds and hooks inside its locked commit), #1700 (dead finish journals scoped to another slot are stepped past), #2017 (per-slot-type hooks). Allocated 2026-11-28 6:43 AM ET by the lead coordinator in its reply to the relay.

## Resolution

Landed on main as 508095c3 (gate on 60140784e green apart from one
unrelated browser flake, green on its solo rerun). A failed create is
now slot-scoped in both editions: other slots proceed with a note,
the failed slot refuses as operator with the abort-create cleanup,
and status/doctor list it as FAILED-CREATE. No persisted field added.
