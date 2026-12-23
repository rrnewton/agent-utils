---
title: 'eden-dead-rows: a reboot leaves agent rows nobody can remove and a cap nobody can free'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- wrkslots
- eden
- recovery
created_at: 2026-12-23T07:07:41+00:00
updated_at: 2026-12-23T07:07:41+00:00
---

# Description

[galaxy-preview mu-condor] A reboot leaves a shape no verb could finish.
Agent rows keep their slot directory and `.eden-state`, their owners belong to
an earlier boot, no slot daemon runs, and the instance lists each checkout as
`(not mounted)` while the mount point holds nothing but a placeholder. The
overlay can still hold real work, including a snapshot that moved past the
recorded start, and the draft ledger proves nothing about it because the last
capture may predate the work. A fresh removal refused the unmounted checkout
by design, a gone one refused at `eden info`, and the host cap went on
counting every configured checkout, so the dead rows also blocked new ones.
Raising the cap or restarting daemons by hand was the only remedy, and neither
one judges custody.

Two absent-row holes sat beside it. `remove --retire-absent-row` had no Eden
check at all, so a live owner whose slot directory was absent could retire the
row with no census, no daemon deregistration and no custody question, while the
mount could still be listed outside the slot directory.
`recover-absent-agent-row` didn't know Eden either: it judged the backing
repository with Git, so an Eden row failed somewhere inside a ladder built for
rescue refs and no refusal named the real problem.

## What this change does

One explicit remove now revives what it needs to judge. Where the existing
salvage gate passes — coordinator-authorized, the exact owner generation dead,
the heartbeat expired, registered liveness dead or an attestation, and no hold
— an unmounted checkout or a daemon that doesn't answer gets the slot's own
daemon restarted through the restart verb's machinery, on the removal's budget
and through the user manager. Enumeration and salvage then run exactly as they
always did, which is the point: dirty work in the overlay gets preserved rather
than trusted. A restart that answers with a failure changes nothing and keeps
today's refusal, while a call that hangs refuses the removal on its budget and
never reaches the receipt on that attempt. A slot deadline spent across slow
calls that do answer, or a socket connect that times out, reads as a failed
restart instead, so a fully re-verified receipt can still carry that attempt.
A live daemon whose checkout is unmounted isn't remounted, since restarting a
live daemon is a separate decision. Batch items, retire-pending, private
cleanup and validate never restart anything, because a route that selected the
slot itself shouldn't start daemons on its own authority.

Where no restart can help, a verified salvage receipt is the one proof that
stands in for an enumeration nobody can make. The newest archive gets
re-verified in full and bound to the row before anyone trusts it: machine,
slot, generation, checkout, mount, backing repository, the row's head against
the recorded head or source revision, one of the gated bases with coordinator
authorisation, and a time after the heartbeat and its time-to-live. That
binding matters because the existing finder matched only checkout, slot and
generation, which was enough while a journal pinned the record and isn't enough
for a fresh removal. Selection is the fresh route's own for the same reason:
recovery can repair the damage its finder skips, so candidates here compete
across the explicit and default roots, a finalized archive whose receipt won't
load refuses by name, and no older archive substitutes for a damaged, untimed
or ambiguous newest one. An empty or unknown checkout name refuses the same
way, since the writer only archives the row's own checkouts, while a known
sibling's archive skips, and differing receipts at the newest time refuse
even under one digest, since custody sits outside it. A gone or unmounted
proof also needs the current admission's gate, because a release can admit a
removal after liveness flips alive and no re-enumeration backs a dead
checkout. Custody-only archives qualify, a damaged archive or a
receipt for another life of the row refuses by name, and a gone checkout with no
receipt keeps refusing, since nothing can prove what it held.

The cap stops counting a managed outer checkout only when every source agrees
it's dead: listed unmounted with no conflicting claim, absent from the host
table at its exact point in any filesystem, mapped to exactly one active agent
row of this project and machine, exact owner dead with the heartbeat expired,
registered liveness dead, and the daemon socket refused or missing. Orphans,
validate rows, live or unverifiable agents and slow mounts all keep counting.
`restart-slot-daemons` re-decides the cap before reviving an excluded daemon,
while the removal's internal restart doesn't, because that daemon comes back
only so its row can be salvaged and deleted. There's no host-wide lock, and the
guide says so: two projects can spend the same last room, a restart can race a
create, the census reads its sources at different instants, and the fence prices
one checkout while starting a daemon mounts every checkout its state dir
configures. A heartbeat expiring during the probe escapes that fence too, and
create's candidate liveness and serial socket probes can make it slow on a sick
host. Real records hold one Eden checkout, and the cap stays advisory.

Both absent-row verbs now refuse an Eden row by name. The Rust edition doesn't
block any of this, because it refuses an Eden removal by name and has no cap
census; its `eden_host_cap` documentation matches Python's word for word, and
its status and doctor readers now name the missing section as a gap.

## What's still owed

- The absent-directory slice. An Eden row whose slot directory itself is gone
  needs the receipt proof above, the daemon unit stopped and disabled, a
  decision on bind records, and an archive shape of its own, with the journal
  reviewed on its own. A named refusal beats half a journal, so this change
  doesn't attempt it.
- A live daemon whose checkout is unmounted still needs a remount verb, whose
  exact form nobody here has probed against a real daemon. A verified receipt
  covers the row meanwhile where one exists.
- No patched removal has run against a real daemon. The fixtures run the restart
  machinery for real against a fake user manager and genuine Sapling, but the
  first real removal still owes its receipt a read-back, alongside
  #3372 eden-salvage-working-copy-parent.

# Acceptance Criteria

- A dirty unmounted checkout with a dead daemon restarts, salvages, removes and
  archives the restart; a clean one removes with no receipt.
- A restart that answers with a failure keeps today's refusal with no journal,
  while a hung call refuses on the removal budget. Held, live and ungated
  removals never call the restart, and neither do an agent-batch item or an
  expired retire-pending candidate.
- A gone checkout leaves on the newest verified receipt across roots,
  custody-only included, and refuses without one, on a mismatched one, and on
  damage no older archive may stand in for. A proof-carrying checkout that
  mounts again before the finish refuses there.
- The cap excludes only the proved-dead shape, reports it separately, names it
  in refusals, and fences the one checkout a restart prices, with the guide
  naming the multi-checkout and timing excesses an advisory cap can't prevent.
- Both absent-row verbs refuse an Eden row by name and write no journal.
