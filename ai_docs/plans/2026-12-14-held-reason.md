# #2326 scoping
Receipt: receiver held {since,reason<=40 draft chars,checked_at,target};
status/outbox/json, expired undelivered past not_after, one 30m notice
(durable per-message stamp). Privacy: draft excerpt only to sending team,
signed receipt path. Tests held/expired/notice-once/restart.
30m notice: durable held_notice_at on receiver entry, claim under ledger
lock before send, retry only if send unproven with same idempotency key,
one per message, sender coordinator only.
Reason truncation must happen receiver-side before ledger/receipt (draft
excerpt 40 chars), target queue/pane name in held object.
