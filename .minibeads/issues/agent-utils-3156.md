---
title: 'teams-expired-replay: a sender never retries past expiry, and a receiver never delivers a month-old replay as work'
status: open
priority: 1
issue_type: bug
labels:
- agent-teams
created_at: 2026-12-17T15:17:10Z
updated_at: 2026-12-17T15:17:10Z
---

# Description

[galaxy mu-teamhealth] On 2026-12-17 a receiving coordinator got a burst of month-old agent-teams mail: 26 messages for one team and at least 6 for another, created and expired on 14-17 November, delivered that day with the UNVERIFIED replay warning. At least one had already been drained when it was fresh. Its ledger record was gone, which is exactly why the receiver couldn't tell. The warning did its job, in that nothing read as a fresh instruction. Everything upstream of the warning is the defect. A coordinator shouldn't need to triage 32 pieces of archaeology because an outbox woke up.

I read the current code before filing this, and the mechanism isn't mysterious. The sender keeps retrying deferred and ambiguous messages past `not_after` by design (#2420 R13, `rs/agent-teams/src/sender.rs`): the pump never sets them aside, and one overdue notice a day past expiry is the only signal. The receiver prunes its ledger 30 days past each entry's own `not_after` (`REPLAY_HORIZON_MS` and `retention_horizon_ms` in `rs/agent-teams/src/ledger.rs`), and `accept` runs that prune before it judges the arriving envelope. Past the same horizon, a message the ledger no longer knows is delivered as UNVERIFIED, without its proof, with one alarm (#2420 R4). Put those three choices together and the burst is the designed outcome of any outbox that sleeps for a month and then pumps: the sender still holds the mail, the receiver has forgotten it ever arrived, and delivery is preferred over refusal at every step.

Each choice made sense on its own. R13 didn't want a pump to silently abandon mail a route outage had stranded, and R4 didn't want a late message to become a terminal `expired` nobody ever saw. The evidence now says the combination costs more than it saves, because expiry has stopped meaning anything. A `not_after` the sender ignores and the receiver only annotates isn't a bound; it's a comment.

# Open questions the fix has to answer

1. Should a sender ever retry past `not_after`? The answer is almost surely no. Past expiry the pump should expire the entry locally, keep the body and the attempts for inspection, and tell the sending coordinator once, in one coalesced notice rather than one per message. A grace window is defensible if someone can name the outage it covers; an unbounded retry isn't.
2. Why did the receiver deliver UNVERIFIED mail more than 30 days late instead of refusing or quarantining it? Refusing loses the one genuinely-never-delivered message in a burst, so a quarantine that a coordinator can inspect and release may be the better shape. What can't stay is ordinary delivery into a queue, where a month-old request sits beside fresh work with only a header line to tell them apart.
3. What woke the sending host's outbox on 2026-12-17? A watcher pump, a timer, a restart, or a route that started answering again would each point at a different guard. The reporting teams hold that evidence; this issue shouldn't touch their state, and the lane should ask them rather than reconstruct it from the receiver's side.
4. How should ledger retention relate to replay dedupe? Pruning at exactly the horizon where UNVERIFIED delivery begins guarantees dedupe is gone when it's needed. Either the sender bound in question 1 makes the horizon safe, or the receiver keeps a compact tombstone — id, body hash, outcome — long past the full entry, which is cheap in a way bodies aren't.

# Acceptance Criteria

- [ ] A deferred or ambiguous outbox entry past `not_after` (plus any named grace) expires locally on the next pump, keeps its body and attempts, and produces one coalesced notice for the batch; a test pumps a month-old outbox and shows nothing on the wire.
- [ ] A receiver meeting a message more than the replay horizon past `not_after` doesn't queue it as ordinary work: it refuses or quarantines it with the envelope preserved, and a coordinator can inspect and release a quarantined item deliberately.
- [ ] Ledger retention and dedupe agree, whether by the sender bound or by tombstones, and a test replays a drained message after a prune and shows it deduped or quarantined, never redelivered.
- [ ] The 2026-12-17 wake-up is identified from the sending teams' own evidence and named in the fix, so the guard covers the thing that actually happened.
- [ ] Help and the user guide state what `not_after` now guarantees on each side, and #2420's R4/R13 passages are updated rather than left to contradict the code.
