---
title: 'wrkslots-ttl-driver: living lanes heartbeat themselves, and the ladder only names slots that are really gone'
status: open
priority: 2
issue_type: feature
labels:
- wrkslots
- agentctl
created_at: 2026-12-20T05:27:55+00:00
updated_at: 2026-12-20T05:27:55+00:00
---

# Description

Nobody heartbeats a lane. Agentctl binds the harness as the slot
owner at launch, the slot usually carries a one-hour TTL, and the
lane then works for days while `wrkslots heartbeat` waits for someone
to call it explicitly. The ladder downstream is careful — `ttl-report`
spells a working lane "expired (owner live)", and liveness vetoes
rescue and teardown exactly as `remove` refuses (#1491) — but every
consumer still reads a lapsed heartbeat for lanes that never stopped,
and doctor eventually files a finding for a process that's simply
the lane (#2466). The first rungs of the ladder spend themselves on
noise, so the report nobody runs on a timer wouldn't be worth
reading if they did.

Design: `ai_docs/plans/2026-12-19-wrkslots-ttl-driver.md`. This issue
is the work; nothing in it installs or enables a timer.

# Design

Proof replaces ancestry for renewal. Wrkslots pins the owner by PID,
kernel start ticks, and boot ID, `_process_state` judges that exact
generation pidfd-first, and `_owner_liveness_states` asks the
registered authority whether an active record stands behind the
agent. A driver renewing on both proofs isn't vouching for the lane.
Ancestry stays where it earns its keep — adopting, transferring, and
releasing change who owns a slot, while a timestamp doesn't.

Both authorities must agree. A live process alone would heartbeat a
leftover forever; a registry record alone would renew a dead
harness. Dead, unverifiable, unbound, or unreadable renews nothing
and says why by name.

1. **Observed renewal in wrkslots.** `heartbeat --observed` for one
   slot or this machine's shard, throttled in the verb, re-judged
   under the locks, with the basis in the event. Held slots renew;
   validate slots stay out. Both editions, one skip matrix in the
   differential.
2. **A `slot_heartbeat` duty in agentctl watch.** The watch already
   knows the registry and runs for days, so the heartbeat joins the
   lane lifecycle without a sidecar in the lane, a brief a model has
   to remember, or a vendor hook. The duty is a client: wrkslots
   proves or refuses each slot. It ships off, and the first host
   compares would-renew rows against doctor's live-owner findings
   before anything writes.
3. **A staged timer for the report, never for removal.**
   `ttl-report` joins the existing finisher dry-run unit, reports
   land atomically with generation pins, and a week of report-only
   output comes before tick-hub prompts a coordinator to apply from
   its own shell. Unattended removal needs its own delegation design
   and doesn't ride in behind this.

## What doesn't move

Preserved commits still precede deletion — rescue refs or a verified
bundle, WIP included, refusal keeps the slot — and the driver never
calls a new removal path. The vetoes stay layered because each
answers a different question: exact owner live, registered liveness,
hold, slot-unused census, handoff read, retire freeze. A fresh
heartbeat weakens none of them.

# Acceptance Criteria

- A living lane stays inside its TTL across days with nobody doing
  anything, and the events say the driver observed it.
- A leftover process, a dead harness, an unbound slot, and a broken
  probe each renew nothing, with named reasons.
- A week of report-only timer output names no teardown candidate
  whose lane was working.
- Removing anything still takes a coordinator, and this work
  enables no timer on any host.

# Notes

I surveyed the number below 3200 first: issue files on main and in
all reachable history, commit subjects, ref names, and the local
slots' worktrees. #3174 is reserved in prose for single-disk-steward,
#3188 through #3193 are taken in flight, and #3134 appeared nowhere.
