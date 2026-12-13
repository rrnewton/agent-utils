---
title: 'relay-mirror-rewalk: a pump re-walk must not mirror stale envelopes, and relay trust is per (sender, team)'
status: open
priority: 1
issue_type: bug
created_at: 2026-11-05T03:32:33.361512037+00:00
updated_at: 2026-12-13T10:28:10.000000000+00:00
---

# Description

On 2026-11-04 (03:20-03:21Z), a plain `agent-teams pump` on the lead host re-walked about 528 outbox entries for two teams. They had sat in "accepted" since 10-25..11-03: delivered via node-exec or locally, with no receipt ever recorded. A newly working route answered, so each re-walk mirror-posted the STORED original envelope to the chat relay:
- 162 agent-utils envelopes were pre-#800 v1-signed, so the receiving relay refused them as a "downgrade";
- 185 of the other team's envelopes were unsigned (172) or signed with that team's own key (13), all under the one shared relay sender ID, so they were refused as "key does not match".

The mirror's 60/h rate limit stopped the flood. Delivery was safe: the receiving ledger returns the recorded state for known IDs, so nothing was delivered twice. But the other host filled with quarantines and stranger alarms that cannot be cleared without confirming or banning the shared sender.

# Design

(a) A re-walk must never mirror-post a stored envelope. Mirror only on the first hand-over, or at least re-sign the envelope with v2 under its own team's key.
(b) Stale "accepted" outbox entries need a receipt/reconcile step, so a plain `pump` doesn't re-walk hundreds of them. Alternatively, a plain `pump` acts like `--deferred` unless `--all` is given.
(c) Several teams mirrored from one host share one chat sender, but relay trust is per sender. Confirm keys per (sender, team), so one sender can carry several teams' envelopes, each under its own team key. (The owner asked for the other team's traffic to be mirrored too, so per-(sender, team) keys are preferred over "mirror only your own team".)
(d) Stranger alarms that are known-benign need a dismissal path that neither confirms (which would deliver the quarantined posts) nor bans the sender (which would drop future legitimate mirror posts).

# Acceptance Criteria

- Tests:
  - a re-walk of an accepted entry posts no mirror copy, or posts one re-signed v2 under its team key;
  - plain `pump` leaves stale accepted entries alone (or reconciles them);
  - per-(sender, team) confirmation admits two teams' envelopes from one sender, each under its own key, and refuses a team/key mismatch;
  - a benign stranger alarm can be dismissed without confirming or banning.
- Userguide updated; gate passes.

# Notes

P1 via the lead (2026-11-04), root cause traced read-only by the lead host's helper. Assign to whoever is free after the current P1s.

## Progress (2026-12-13): (a) done, (c) superseded; open for (b) and (d)

[spacecraft-preview] Part (a) is done by the first-hand-over rule, not by
re-signing. A direct route mirrors only when its accept answer's raw outcome
is `accepted`, on the first accept and on the resend after an unknown receipt
alike; `known`, a receipt, and an answer naming no outcome settle without a
copy and record no mirror attempt. The answer decides, never the stored outbox
state, because a crash can leave a message the receiver holds as `deferred`,
and ambiguous, claimed and stale in-custody entries are all re-walked. So a
route, declaration or key that appears after delivery never backfills the
entries that have no mirror attempt, which were exactly the incident's
unprotected ones. `accepted` now means this call handed over in the receiver
too: a crashed claim found with the deliverer answers `known` with state
`accepted` and its detail and ledger write unchanged, and no new outcome word
was added. Delivery state, exit code, pump's retry set, at-most-once per route,
`--private` and size/rate are unchanged. Coverage: the incident end to end
(mirror off at delivery, then on, then a plain `pump` that really re-walks it
and posts nothing), scripted sender cases for every settling path, and both
claimed-recovery answers. Agent-teams 0.1.1, both guides updated.

Three caveats, said plainly. A fresh send whose accept answer was lost and
which a receipt then settles gets no mirror copy: a receipt proves the receiver
holds it, not that this walk put it there, and mirroring is already best-effort
once and never retried. A new sender against an old receiver is protected for
every `known` and receipt case, and still mirrors that receiver's
crashed-claim-found case, whose `accepted` it cannot tell from a hand-over; no
protocol version or detail-text matching was added to chase it. And a deferred
unsigned or v1 envelope handed over now still mirrors as stored: no re-signing
under today's key and no signature floor here, and #826
relay-signature-v1-floor owns the floor.

(c) is superseded in signed mode, with no per-(sender, team) map needed: a
listed poster plus the trusted key for the envelope's exact team@host admits,
whatever team the bot is mapped to. Legacy unsigned mode stays one bot per team
by design.

(b) remains. Plain `pump` still re-accepts accepted and claimed entries (an
accepted one is nudged and answers its recorded state), but serve accept never calls
`reconcile_queue_delivery` as receipt does, so a queue-typed message can stay
`accepted`; receipt-first versus deferred-by-default plus `--all` is the
unstated choice. (d) remains for strangers: relay quarantine dismiss exists,
but a stranger alarm is one per sender plus local team with no
`quarantine_ids`, and `settle_quarantined` closes only unparseable and
integrity alarms, so dismissing the post leaves the alarm open and repeating;
old alarms and the remaining posts per team need their own shape. This issue
stays open for those two.
