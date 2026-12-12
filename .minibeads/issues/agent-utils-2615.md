---
title: 'chat-receipt-reaction-missing: a delivered chat request to a TUI target earns no receipt reaction'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- chat-bridge
created_at: 2026-11-30T15:16:00-05:00
updated_at: 2026-12-11T20:46:48-08:00
---

# Description

Owner report (2026-11-30): a chat request was answered in its thread, but the receipt reaction (the second reaction, ✅ by default) never appeared on the original message in the native client. The acknowledgement reaction (👀) was sent.

Read-only evidence from the live bridge state: the `receipt-reactions/` directory is empty, there is no `receipt-reactions-lost.json` or `receipt-reactions-refused.json`, and the outbound helper logs for 5+ days contain only acknowledgement reaction lines, not one receipt reaction. Recent requests are recorded acknowledged and delivered within seconds, with replies, so delivery itself works; the receipt is never queued. The outbound helper and plugin hashes are identical in the old and new snapshots, so a same-day bridge refresh is not the cause.

Cause, from `rs/agentctl`: a TUI target earns its receipt only through the drain-time callback. `chat_service::TypingWatch::note_printed` saves the receipt when the queue drain reports the prompt printed (`AgentRuntime::prompt_printed`), which the drain calls only for a delivery confirmed as verified (`Delivered::Confirmed{verified:true}`). Headless and cloud targets instead earn it when the model starts the prompt (`receipt_when_started`, headless or cloud only). Every reconciliation that records a TUI request as delivered from the queue's `Processed` state (or from an agent's answer) calls only the started-note, which is a no-op for a TUI target. So a chat request typed by any drain other than the delivering bridge pass — for example another sender's `agentctl send` draining the same coordinator inbox, which types every waiting prompt in queue order — is delivered with no receipt saved, silently: nothing queued, nothing counted lost or refused.

The queue's own `Processed` state is not by itself a verified-submission proof: an unconfirmed submission confirmed only by a lifecycle working-wait is also filed processed (its `verified` flag is true only for the one client whose working wait reads the screen). The fix therefore earns the receipt from a durable verified-submission proof, not from `Processed` alone.

# Design

- Whoever drains a coordinator inbox already persists proof of a verified submission in the processed queue record: a paste label is recorded only when the verified submission path drew the paste in the checked composer, and a transcript proof only when the harness's own transcript shows the prompt taken as an accepted user turn. A stranded or unsubmitted paste leaves neither mark in a processed record: it is reported not staged, stays pending in the inbox, and its label is not recorded.
- The bridge earns a delivered TUI request's receipt at reconciliation time from that persisted proof, through the existing `save_receipt_reactions`: the saved record's stable operation ID and already-saved skip keep it to exactly one receipt per request, including when the drain-time callback also fired, and the acknowledgement-phase gate is kept (only an acknowledged request earns a receipt).
- Refused, cancelled or superseded requests, and prompts with no verified proof, earn no receipt. Headless and cloud targets are unchanged.
- The new reading tolerates records written by older drainers: the proof fields are ones older builds already write and older readers already ignore, so a bridge-only refresh is enough; no drainer needs new code. Which binaries read processed queue records is stated in the fix's evidence.
- Open question when filed: whether the persisted paste label alone is a sound verified-submission proof, or whether a new stamp is needed. The liaison's condition is that the receipt means the message reached the agent's input (typed and submitted, composer checked), never dequeue, paste or stage alone.

# Acceptance Criteria

- A delivered TUI request gets exactly one receipt reaction, including when another sender's drain delivered it.
- Reconciling an already-delivered request again gives no second receipt reaction.
- A stranded or unsubmitted prompt gets no receipt reaction, and a request refused, cancelled or superseded before delivery gets none.
- The headless path is unchanged.
- A scratch-bridge test with a fake provider and an outbound stub (never the live bridge state, never posting as the owner) shows a delivered TUI request earning exactly one receipt, and the same test on the pre-fix code earning none.
- `cargo fmt --check` and `cargo clippy -p agentctl --all-targets -- -D warnings` are clean on the fixed tree.

# Notes

Filed 2026-11-30 for `#2615 chat-receipt-reaction-missing`, pre-assigned to the mu-receipt lane. Evidence gathered read-only from the live bridge state and logs; no bridge state was written, no unit restarted, nothing posted. Deploy is a bridge-only refresh after review.

## Resolution

Implemented; deploy unverified, so this stays open for that.

The open question resolved against the paste label alone. It is sound in a
processed record, but it is not complete: an idle Muse delivery proved by
its screen-reading working wait, a short prompt that drew no placeholder, a
stranded paste later flushed, an unknown TUI, and every Python-edition
delivery left neither a paste label nor a transcript proof, and the drain's
verified flag was dropped. A bridge-only reading of the old fields would
have left those requests without a receipt.

Both editions' drainers now stamp `verified_submission` on a processed
record whose submission they proved, and remove a stale stamp from an
unproven one. The bridge earns the receipt at every reconciliation — a
delivery pass, the delivery scan, uncertain-delivery resolution, and a
repoint, archived queues included — from that stamp, from an older
drainer's `transcript_proof` or `paste_label`, or from the agent's captured
answer. Processed on a lifecycle wait alone, stranded, failed, cancelled,
and superseded prompts earn none. One pass notes a prompt once, so a worker
that adds the drain-time receipt before reconciliation gets no second one;
the delivered phase stops later passes. Headless and cloud targets are
unchanged.

Processed queue records are read by the Rust `agentctl` bridge, watcher,
receipt, turn-state, stale-draft, and headless-wrapper paths, by the Python
`agentctl`, and by the `agent-teams` ledger. All read a JSON object and
ignore fields they do not know, and the queue schema allows additional
properties, so older readers tolerate the stamp. Deploy is therefore not
bridge-only for the full fix: a refreshed bridge earns receipts from old
proof fields at once, and from every proved delivery once the drainers that
type for it are refreshed too.
