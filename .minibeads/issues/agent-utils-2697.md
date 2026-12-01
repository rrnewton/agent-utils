---
title: 'merge-queue-send-receipt-timeout: a timed-out headless send is retried blind even once its receipt exists'
status: open
priority: 2
issue_type: bug
assignee: mu-headlessq
created_at: 2026-12-01T16:44:09-05:00
updated_at: 2026-12-01T16:44:09-05:00
---

# Description

A sender that pipes the send command's stderr and treats its own timeout as failure cannot tell a persisted headless send from a lost one. The merge-queue notifier (`rs/merge-queue/src/notify.rs`, `Notifier::send`) runs `agentctl send --deliver-while-working --file REPORT -- NAME` with stderr piped and stdout discarded, drains stderr on a helper thread, and kills the process group at its deadline, treating any timeout as a failed send that is safe to retry. Since the headless send receipt work, a send that persisted its queue entry prints a one-line JSON receipt (`message_id`, `outcome: pending`, `queued: true`) to stderr immediately after the durable enqueue, before any delivery wait. The notifier never reads that receipt: a send killed at the deadline after persisting is retried, and the retry queues a duplicate report.

# Design

In the notifier's send path, collect the drained stderr before deciding the outcome. On timeout (or a non-zero exit after output), scan the drained stderr for the receipt line and parse its `message_id`. When a receipt is present, the message is durably queued: report the send as accepted-with-receipt (naming the message id in the result or log), and do not retry blind. A retry is then a deliberate choice keyed by that message id (for example re-sending with the same `--message-id`, which the queue refuses as a duplicate, or checking the entry's state first), never a fresh copy under a new id. When no receipt is present, the entry may never have persisted (the sender can be killed before the durable write), so the current fail-and-retry behaviour stands. Keep stdout discarded as today; the receipt contract is the stderr line only.

# Acceptance Criteria

- A notifier send whose child is killed at the deadline after printing a receipt is reported as queued (message id named), not as a failed send, and no duplicate report is queued by a retry.
- A notifier send killed before any receipt keeps today's behaviour: failure, safe to retry.
- A test drives both cases against a stub sender (one that prints a receipt then hangs; one that hangs silently) and checks the notifier's verdict and that exactly one queue entry results.
- The send command's own output contract is unchanged (receipt on stderr, one JSON document on stdout).

# Notes

Follow-up split out of the headless-wrapper starvation fix, where the receipt was added; that work documented the gap in its issue file. The fix here is in the merge-queue notifier's outcome handling, not in the send command.
