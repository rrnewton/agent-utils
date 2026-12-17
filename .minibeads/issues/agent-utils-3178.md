---
title: 'headless-push-events: the wrapper wakes the bridge, and the event log stays the durable queue'
status: open
priority: 0
issue_type: feature
labels:
- agentctl
- headless
- chat
created_at: 2026-12-17T23:05:00Z
updated_at: 2026-12-17T23:05:00Z
---

# Description

[galaxy mu-push3178] The owner asked for wrapper-to-bridge push events (301), then asked whether they can go live in the same deploy as the headless timestamp and second-emoji fixes (303). This issue owns the push half. The timestamp and emoji fixes stay with the lane that diagnosed them, because a wake that forces a scan of the wrong queue still earns nobody a second emoji, and I don't want two lanes rewriting `record_processed_prompt` under each other.

Today nothing tells a bridge that a headless agent did something. A headless target's loop looks for started prompts every 250 ms (`StartWatch`, `HEADLESS_WAIT`) and captures reply blocks every second. Bound readers poll every two seconds, eight readers a slice, so a busy bridge can leave a particular bound agent unexamined for much longer. The delivery scan that records a processed prompt and saves its receipt runs every ten seconds. Those intervals aren't why the reprotest emoji never arrived — on current main the scan reads `config.agent_name`'s queue rather than the bound agent's, `receipt_when_started` is set from the target alone, and `delivered_at_millis` is the bridge's observation time, so a fast turn's block can predate `answerable_since` and never capture. Push doesn't fix any of that. What push removes is the waiting, and what it must not do is add a second copy of the turn that can disagree with the first.

# Design

The typed event log is already the durable output queue, so this doesn't build another one. One append carries `seq`, `turn`, `causation`, and `ts` together, input and turn events sync to disk, and followers already resume from a cursor across segments and generations. A separate output queue would need its own atomicity story against that append, its own retention, and its own answer for which copy wins when they differ. The notification is the missing piece, not the storage.

After a chat-relevant append succeeds, the wrapper sends one nonblocking datagram, `headless:<agent>`, to the existing `.wake.sock` of each bridge discovery proves for its registry. Chat-relevant means an `input.started` whose causation is a chat request, an `assistant.text` that carries a reply marker, and approval requests and decisions. Ordinary tool turns wake nobody. Discovery is cached in the wrapper and refreshed at most every thirty seconds, a failed or absent wake changes nothing about the event, and `AGENTCTL_HEADLESS_PUSH=off` turns the notification off without touching the log.

The bridge coalesces wakes by agent name. In the round that takes them, the delivery scan runs first, and only then does the loop capture the target's log and the woken bound reader. That order is the point: delivery and reply come from the same turn record in one round, instead of a capture that finds a block unanswerable and waits for the next poll to learn otherwise. A woken bound reader is captured by name, outside the round-robin slice, and its wake doesn't move the ordinary poll time for everyone else. Approvals relay in the same round.

Polling stays, deliberately, as replay rather than as the latency path. A datagram can be lost, a bridge can be down while the model starts a prompt, and a bridge that discovery can't see — an unregistered state directory, or the index turned off — gets no wake at all. Startup recovery, reconciliation, and the existing polls cover those cases. Wake and replay can't double an effect, because the follower cursor decides what's new, capture deduplicates stored replies, and `receipt_saved_at_millis` stops a second receipt. Removing the polls would trade a bounded backstop for a new class of silent loss, and I won't claim push replaced them in that sense.

Two latencies remain by construction and should be stated plainly. The headless owner loop waits on provider notices for at most 250 ms, and the wake listener can't clone that sender without hiding a dead provider worker from the loop, so a wake lands within that wait rather than instantly. A pane target's stream wait does end at once through `wake_output`; without a stream, its wait is at most a second.

## One deploy, and the exact gap

One deploy is feasible only as the timestamp and emoji fixes plus push, gated together. Push alone must not ship as the answer to 303: it would make a broken scan run sooner. If the other lane's tip is ready first, or if this work can't get a compile and gate window in time, ship those fixes first. The exact gap then is latency only — up to ten seconds for a bound delivery scan, two seconds or a full round-robin for a bound reply, a second for a target reply — with correctness already restored by the other fixes.

# Acceptance Criteria

- [ ] A chat `input.started`, a marker `assistant.text`, and an approval event each wake every discovered bridge of the registry after the append; an ordinary tool turn wakes none, and a missing, full, or foreign socket never fails the event.
- [ ] The bridge records delivery before it captures in the woken round, for a headless target and for a named bound reader outside the poll slice, and a second wake for the same log stores no second reply and saves no second receipt.
- [ ] A bridge that was down, a lost datagram, and a bridge discovery can't see all still deliver and capture through startup replay, reconciliation, or the retained polls.
- [ ] Hermetic tests cover which events notify, the datagram a wrapper sends, the listener's coalescing and refusal of malformed names, and a bound reader captured by name while its ordinary poll isn't due. A live proof on a disposable bound headless lane shows the second emoji and exactly one reply, and it runs only with the timestamp and emoji fixes in the same build.
- [ ] The chat and headless guides say push is the latency path and replay is the backstop, with the 250 ms and unregistered-bridge limits named rather than implied away.

# Notes

I surveyed the number below 3200 before filing: 980 unique trees across every local ref, branch names, commit subjects, slot working trees, and coordinator prose. 3174 is reserved in prose and 3177 is taken in flight, while 3178 appeared nowhere. A lane on another host may still claim it, which is one of the things the coordination message asks.

No cargo ran for this issue's first slice. The host was below its 660e9-byte build start line and the farm has no Cargo profile or submitter grant for this work, so the code needs a compile, focused tests, and a gate window before anyone calls it ready.
The version and changelog move at assembly, since other in-flight lanes already claim the next agentctl version and this slice must gate with the timestamp and emoji fixes in any case.


Assembly on 2026-12-18, after #3321 headless-reply-capture landed, resolved the test conflicts by exact union, restored the registry attachment the woken-reader test had dropped, gave the bare-wrapper literal the push fields, and moved agentctl to 0.42.0. The wake, woken-reader, registry, and #3321 tests pass together and clippy is clean. A disposable bound lane's live proof still remains before deploy, so the acceptance criteria stay open.
