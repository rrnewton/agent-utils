---
title: 'agentctl-headless-queue-items-vanish: retired queue items read as vanished to outside readers'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
- headless
created_at: 2026-12-02T20:41:40-05:00
updated_at: 2026-12-02T20:41:40-05:00
---

# Description

Queued items for a headless agent that wait in `inbox.v2/` during a long model turn can be read by hand out of band and then retired with `agentctl queue retire` (or set aside by `agentctl cancel`), which moves them to the queue's `cancelled/` with `delivery_state: cancelled` and the operator's reason in `cancel_detail`. An outside reader that scans only `inbox`, `inbox.v2`, `inflight`, `processed` and `failed` then sees the item in no state and reports it as lost, although it was delivered by hand and deliberately retired so no drain types a duplicate. On 2026-11-30 to 2026-12-02 this produced 112 false lost reports for one headless coordinator (tick digests, stuck-agent scans, heartbeat reminders and red-tip pages), each declared lost minutes after its retirement.

# Design

`agentctl status` (and its JSON) lists cancelled items — id, `cancelled_at`, `cancel_reason` and `cancel_detail` — alongside pending, inflight and failed, plus processed ids when cheap, so a retired item is queryable through the supported surface and never reads as absent. The per-id contract is documented in the agentctl guide: before declaring a queued item lost, check `queue/cancelled/<id>.json` for `delivery_state: "cancelled"` (hand-delivered and retired), `queue/processed/<id>.json` for a confirmed delivery, and the remaining lanes. No queue move changes: retirement already records everything a reader needs; this only surfaces it.

# Acceptance Criteria

- A test queues an item for an agent, retires it by hand, and shows `agentctl status` reporting it as cancelled with its recorded detail — never as absent.
- `agentctl status` JSON carries the cancelled entries (id, cancelled_at, cancel_reason, cancel_detail) beside pending, inflight and failed; processed ids are listed too if cheap.
- The agentctl guide documents the per-id queue-state query a reader must make before calling an item lost.
- Existing agentctl status and queue tests still pass; no drain, cancel or retire behaviour changes.

# Notes

## Diagnosis (2026-12-02, lane mu-notifyloss)

Where the items go: a headless send enqueues into `queue/inbox.v2/` and exits 0 pending; turn-boundary items wait there while the model is mid-turn (the wrapper in `rs/agentctl/src/headless/wrapper.rs` moves an item to `processed/` only when the model starts it). During that wait the coordinator read the texts by hand from `inbox.v2` (inbox dumps and per-id reads) and retired each queued copy, moving it to `queue/cancelled/` with a `cancel_detail` naming how it was read (`rs/agent-queue/src/queue.rs` set-aside; `agentctl queue retire`). The reporting tool scanned only inbox, inbox.v2, inflight, processed and failed, never `cancelled/`, so each retirement read as "vanished from every queue state" and was recorded lost, never resent.

Evidence: all 112 reported ids exist in that queue's `cancelled/`, every one with `delivery_attempts: 0` (the wrapper never typed them; delivery was the recorded hand read), and every `cancelled_at` precedes its lost stamp (median about five minutes). The brief's example reproduces exactly: a red-tip page queued 2026-12-01T22:49:18Z, cancelled 23:04:44Z after a per-id read, declared lost 23:10:15Z. All eight red-tip items carry read-or-answered details. No class is truly absent, and no code path in the wrapper drops or overwrites a queued item during a long turn: unsettled inflight items are recovered to `processed/`, returned to their lane, or quarantined to `failed/`, never deleted. A 113th undelivered record (an expired digest for a retired registry, spooled seven days without reaching the queue) is a separate, genuinely undelivered class.

Verdict for the reporter: the 112 were delivered by hand and may be resolved; the fix above makes the retired state queryable so the false verdict cannot recur silently.
