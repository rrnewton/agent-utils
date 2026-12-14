---
title: 'chat-rebind-thread: move one existing thread to a live agent safely'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
- chat
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-14T13:47:54-08:00
---

# Description

[spacecraft-preview] `chat repoint` moves a whole bridge and
`chat open-thread` makes a new thread. Neither repairs one existing thread
whose bound agent or bridge target is gone. Editing a binding row by hand can
strand, duplicate, or silently move owner requests.

# Design

Add `agentctl chat rebind-thread --bridge-state DIR --thread THREAD --agent
NAME [--dry-run]`. A dry run writes and posts nothing. An apply rechecks every
fact under the locks, so a dry plan is never authority. The thread must be in
a channel the bridge serves. The new agent must be registered and bindable
under the same lifecycle and caller rules as `open-thread`, including the
one-live-thread bind guard for a restricted caller. A pending bridge repoint,
duplicate active rows, or an unreadable registry refuses with no write.

Under the bridge state lock, end the exact active row, if any, with reason
code `rebound`, and append a new active row for the same channel, thread, and
root with the new agent's current generation. Do not mutate the old row into
the new agent. A thread with no row needs a proved root id from bridge state
or an explicit checked root argument. Queue one durable thread notice and
the parent notice rules for the new binding. Wake a running service. A rerun
after a crash finishes the same transition and posts no second notice.

Settle only that thread's requests by repoint rules. Never-queued work moves.
Work still in an old queue moves only when it can be taken back provably.
Typed work stays delivered there. Uncertain or unreadable work stays uncertain
and is listed. Answered work is not moved. The JSON result names old and new
agents where known, moved, delivered, uncertain, and awaiting-reply counts or
ids under existing repoint privacy rules, notice state, and service wake.

# Acceptance Criteria

- Tests cover missing, stopped, renamed, name-only, ended, and absent rows;
  bind guard and owner-terminal paths; wrong channel; pending repoint;
  duplicate active rows; changed row; crash rerun; and no running service.
- Pending, queued, typed, uncertain, answered, and unreadable-queue requests
  each follow the stated outcome. Nothing typed or uncertain is typed again
  or dropped.
- #3056 chat-binding-health shows the new row and route. #2950
  agentctl-tab-ordering-policy may repin at its next pass, but the chat command
  moves no tab itself.
- Help and chat guide give the broken-thread repair sequence and say when a
  whole-bridge repoint is still the right tool.
