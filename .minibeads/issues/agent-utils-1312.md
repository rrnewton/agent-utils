---
title: 'headless-cancel-queue: agentctl cancel refuses headless agents so a mistaken queued turn cannot be withdrawn'
status: closed
priority: 1
issue_type: bug
created_at: 2026-11-11T15:58:59.580190708+00:00
updated_at: 2026-11-11T15:58:59.580190708+00:00
---

# Description

[watermelon-full-preview] Follow-up discovered during #1311 console-follow (owner reply 370 session, coordb live evidence from devbig030): `agentctl cancel` REFUSES headless agents, so a turn queued by mistake from `agentctl console` (for example /help or a shell command typed into the pane before local command handling existed) cannot be withdrawn. With ~9 turns pending behind a running turn, an operator has no way to remove a mistaken queued turn.

# Design

- This is a SEPARATE follow-up to #1311 console-follow, not part of that fix. #1311 prevents mistaken queueing locally (/help and unknown /commands are refused locally); this issue covers withdrawing a turn already queued.
- Design to be decided in this issue: how cancel identifies a queued (not running) headless turn (queue id / position), what happens to positions behind it, and what the console and CLI report.

# Acceptance Criteria

- A queued headless turn can be cancelled by an identified handle and is removed without disturbing the running turn or other queued turns.
- Cancelling an unknown or already-running turn reports that clearly.
- Console/CLI output after cancellation reflects the new queue positions.

# Notes

Filed by mu-consolefix in the same issue-only tree as #1311 console-follow, as a separate follow-up (not part of the #1311 fix). Evidence: coordb live check on devbig030 during owner reply 370 session; `agentctl cancel` refuses headless agents.

[spacecraft-preview] Closed for #1312 headless-cancel-queue. Later code settled the design: the handle is the queue message ID, and the tombstone, outcomes, receipt, derived positions and wrapper checks already existed. `queue retire` was already an operator workaround and stays unchanged, because it is also the hand cleanup for legacy or mode-changed queues. `cancel_message` now admits only queue-owning records: interactive and headless queues share the command, cloud keeps its specific journal refusal, and a turn runner or unknown adapter keeps the interactive gate's refusal. No live wrapper, lifecycle, pause or takeover gate applies, and no wake is sent. The watcher's withdraw path uses this same method, so an owner-stuck notice held by a headless coordinator can be replaced instead of erroring and keeping the episode.

A running turn does not hold the delivery lock, so a waiting headless turn normally reports `set_aside` at once. Other queue files and their order stay untouched, status counts the remaining files, and the console names a new line's position from them. A `pending` outcome usually means a short claim, scan or recovery held the lock, but a raw slash command typing may already have reached stays even with the lock free and files `possibly_submitted`; status and console depth can count the tombstoned file until the next scheduling scan, so only `set_aside` promises the immediate drop. `unknown` keeps a future tombstone. Headless `inflight` may already be written to the harness and has no harness-side recall, so it is never claimed withdrawn: the tombstone sets it aside before the delivery check, if it returns to its lane, or when wrapper-start recovery finds stamps proving no write began. A written item whose delivery is ambiguous, because the harness queued it or the transcript gives no verdict, and an untracked item, quarantine as `possibly_submitted`, never as cancelled untyped. A started input is `too_late` later. A tombstoned approval answer the harness already accepted may still file as consumed, with no special case.
