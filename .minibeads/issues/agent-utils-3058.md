---
title: 'chat-rebind-thread: move one existing thread to a live agent safely'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- chat
created_at: 2026-12-14T13:47:54-08:00
updated_at: 2026-12-17T20:30:00+00:00
closed_at: 2026-12-17T20:30:00+00:00
---

# Description

[spacecraft-preview] `chat repoint` moves a whole bridge and
`chat open-thread` makes a new thread. Neither repairs one existing thread
whose bound agent or bridge target is gone. Editing a binding row by hand can
strand, duplicate, or silently move owner requests.

# Design

Add `agentctl chat rebind-thread --bridge-state DIR --thread THREAD --agent
NAME [--channel-id CHANNEL] [--root-message-id ROOT] [--dry-run]
[--wait SECONDS]`. This is a service-applied journal, not a command that
flips a row under the state lock beside a typing service. A dry run writes
no logical bridge or queue state and withdraws, wakes, and posts nothing;
its request classes are predictions when read, and a queued prompt is
`would_try_to_move`, never moved. An apply records one durable operation in
`rebind.json` and wakes the running service. Only the service between
owner-loop passes, a tick or startup holding the runner lease, or the
command itself holding that lease when no service runs applies it, so no
prompt is being typed while the binding flips. The applier rechecks every
fact, so a dry plan is never authority, and journals the exact retained
requests of the thread in the same state-lock hold that ends the old active
row, if any, with reason `rebound` and appends the new row for the same
channel, thread, and root. No row is mutated into the new agent. It then
settles only those journaled requests by queue evidence. A crash after the
flip leaves the journal prepared, and every typing pass is held until that
journal finishes (the whole-pass hold), so this bridge never types a
journaled prompt into its old queue meanwhile. The same arguments join a
pending operation, and a crash rerun finishes the same journal with no
second notice. A rerun after completion is a new operation.

Approved decisions:

- Mirror `open-thread` for the new agent's other thread. This thread's own
  row never blocks. A caller not proved to be the owner at a terminal
  refuses beside the agent's other active thread in this bridge; a proved
  owner terminal replaces those rows with notices, one live direct thread
  per agent.
- Rebinding to the same agent is a real rebind, not a no-op, and settles
  fallback work.
- The thread must be in a configured non-relay channel with outbound
  enabled. `--channel-id` and `--root-message-id` are optional checked
  ids: without `--channel-id`, one unique row, retained request, or
  configured `<channel>/threads/` match must name it, and an existing row
  keeps its exact root. An absent row still needs a retained request as
  bridge evidence; an operator may not assert an unproved canonical
  thread. Its root is the canonical `<channel>/messages/<id>`, or
  `--root-message-id` naming that root or a retained message in the
  thread.
- Only that thread's retained permanent-owner requests settle, across
  every historical queue, raw and `/goal` work included. Granted-sender,
  settled, answered, and closed work stays.
- One durable thread notice and one parent notice per new binding; marking
  one binding notified must not silence another binding of the same
  thread. Any pre-existing limit on which loop sends parent notices for a
  headless target is separate work, not changed or claimed here.
- One pending bridge operation at a time: a pending repoint or conflicting
  rebind refuses or defers a rebind with no flip, and a repoint beside a
  pending rebind refuses too. Duplicate active or duplicated rows, an
  unknown row state, a rename journal, and a partial or unavailable
  registry likewise refuse or defer with no flip.
- The new agent is registered and record-running or starting, not
  pane-proved, so a dead pane under a running record can be bound.
- No helper is required, because the thread notice is durable and stays
  pending until one can post it.
- A prepared journal holds the whole typing pass, as above; no narrower
  per-request skip is claimed.

Settle only that thread's journaled requests by repoint queue rules.
Never-queued work moves. Queued work moves only when taken back provably.
Work already in the new queue is adopted. Typed work stays delivered there.
Uncertain or unreadable work stays uncertain and is listed, and keeps the
bridge's existing 30-minute resolver, which may later return a still-queued
prompt to its old queue. Nothing typed or uncertain is typed again or
dropped by the rebind. The JSON result (schema
`agentctl-chat-rebind-thread/v1`) names status, operation, channel, thread,
root, old stored and current agents and resolution, the new agent and row,
replaced threads, true counts and bounded entries per request class, notice
states, and service wake, with no token, message text, or sender. Exit 0 for
a valid dry plan or an applied rebind, 1 for a refusal or unreadable durable
state, 75 while the recorded operation stays pending within `--wait`, and 2
for a usage error. The chat command moves no tab.

[spacecraft-preview] Implemented pending validation: this issue stays open
and unverified until the parent lane runs its gates. Nothing here claims a
test, build, or gate result.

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

# Notes

## Resolution (2026-12-17 reconciliation)

Closed as landed. `a44e598208` (agentctl 0.15.0) adds
`chat rebind-thread` as a service-applied journal: one durable operation
in `rebind.json`, applied only between owner-loop passes, at startup or in
a tick, or by the command under the runner lease. The flip journals the
thread's retained permanent-owner requests in the same state-lock hold,
ends the old row as `rebound`, appends the new row with one thread notice
and one parent notice, then settles only the journaled work by queue
evidence, and a prepared journal holds every typing pass until it
finishes. Dry runs write no logical state, absent rows need retained
evidence, and one pending bridge operation excludes the others. The lane
didn't run its own tests; a later full gate's sole red was an unrelated
reload-safe fixture, and clippy over all targets has run clean since. The
headless parent-notice loop limit remains separate work.
