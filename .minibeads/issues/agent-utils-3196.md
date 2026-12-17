---
title: 'chat-short-refs-push: a bridge pushes its short references to a reader it doesn''t share a disk with'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
- chat
- vibe-talk
created_at: 2026-12-16T23:02:33.224096257+00:00
updated_at: 2026-12-17T20:30:00+00:00
---

# Description

Short references only resolve where the reader can read the bridge's disk.
The bridge numbers every admitted request and every reply alias, and it
publishes `short-refs.json` (`agentctl-short-refs/v1`) in its own state
directory, while vibe-talk reads configured local paths and re-reads one
when it changes (`#1565 vibe-talk-short-ref-links`). Put the bridge and the
reader on different hosts and that file has no route at all, so `:thread:`
and `:email:` references in that channel stay plain text and the go-to box
finds nothing. `#3230 vibe-talk-short-ref-forms` names the same gap from the
renderer's side: remote numbers stay dotted until this route delivers them.

The sink the bridge already runs doesn't cover it. `message.posted` covers
the bridge's own posts, and the numbers belong to admitted owner requests,
which no record names. The queue also drops records past its age and count
bounds, and `#3060 chat-authorship-events` says plainly that nothing should
depend on a droppable event. A copied file fares no better, because a copy
goes stale unless something keeps refreshing it, and the reader merges per
`(channel, n)`, so a stale local file would keep pruned entries alive beside
a fresh one.

# Design

One new sink kind carrying the whole document, because a snapshot is what
makes a droppable queue safe. A lost record is healed by the next one,
retirements come along for free, and there's no separate backfill.

## Producer (agentctl, this slice)

- `short_refs.snapshot` is explicit opt-in per sink, with no default change.
  A second sink is the intended shape, since the record is far larger than a
  message record and it belongs on its own route with its own caps.
- The running bridge publishes it beside binding health: on the publisher's
  first check, whenever the document's revision changes, and again on a slow
  heartbeat. Without that heartbeat a snapshot that aged out during an
  outage would stay stale until the next admission.
- One record per channel, over the configured channels plus any channel the
  document still holds entries for. An empty document still names what it
  clears.
- The record is built field by field from the known v1 fields, so no text,
  sender, request key, token or unknown key can ride in it. A record past
  1 MiB, a damaged published file, or an entry outside its bound logs and
  queues nothing; nothing is ever truncated to fit.
- Queue proof branches on kind, as it does for a wake, and it proves the
  snapshot's own shape before a worker posts it. Unknown keys ride through in
  the proved bytes, as they do for every kind.

```json
{"schema": "agentctl.chat-event.v1", "event_id": "short_refs.snapshot:<fresh uuid>",
 "kind": "short_refs.snapshot", "at": "2026-12-16T10:00:00.000Z", "bridge": "lane-a",
 "channel_id": "C0CHANNEL1", "revision": "sha256:<64 lowercase hex>",
 "document": {"schema": "agentctl-short-refs/v1",
   "threads": [{"n": 60, "channel": "C0CHANNEL1", "root_ts": "1793377304.077519",
                "root_message": "1793377304.077519"}],
   "messages": [{"n": 120, "channel": "C0CHANNEL1", "message": "1793377517.953000",
                 "thread_root_ts": "1793377304.077519"}]}}
```

The bridge label isn't an identity, since two bridges can both serve a
coordinator, so the channel is the key. Arrival order wins within one
sink's queue, and the revision is only there so a consumer can skip a
rewrite; nothing trusts a producer's clock for ordering.

## Consumer (vibe-talk, owed)

- `POST /api/v1/live/short-refs` under the ingest credential, checked before
  the body is read, with the body bounded at 1 MiB. Channels the server
  doesn't read are refused. The shared credential is acceptable for the
  first consumer, and per-bridge rotation is a follow-up.
- Validation is strict and covers the v1 document: one channel, every entry
  in it, canonical timestamps, no duplicate numbers within a kind, and entry
  counts in bound. A refusal names the field and the rule, never a value.
- The document is written atomically to a configured per-channel file for
  the existing reader, and an unchanged revision doesn't rewrite it, or the
  heartbeat would invalidate renders every few minutes. `short_refs.rs`
  itself needs no change. A deployment mustn't leave a stale local file
  covering the same channel.

## Deploy order

Consumer first, then the bridge build, and only then the sink entry plus a
restart. The entry lives in the same `event-sinks.json` as any live message
sink, and an older bridge refuses a kind it doesn't know and turns every
sink off, so enabling this early takes the working push down with it. No
live sink is configured by this slice.

# Acceptance Criteria

- A bridge with no sink naming the kind queues nothing and does no extra
  work, and an older configuration simply takes no snapshot.
- The first check of a process offers one snapshot per channel, a changed
  document offers another under a fresh id, an unchanged check offers none,
  and the heartbeat re-offers the same revision under a fresh id.
- A snapshot carries only the known v1 fields of its own channel, however
  the published file was edited, and an empty channel offers an empty
  document.
- A missing file is rebuilt, a damaged one (an out-of-bound entry and a
  duplicate number included) queues nothing and advances no stamp, and a
  record past 1 MiB queues nothing rather than truncating; the heartbeat
  offers the whole document again.
- Queued proof accepts a whole snapshot and refuses a damaged one, and the
  worker posts an accepted snapshot with the token off the command line.
- The consumer slice proves the credential, the channel refusal, the v1
  validation, the atomic write and the unchanged-revision skip, and it's
  deployed before any bridge enables the kind.

# Notes

[spacecraft-preview] Both halves shipped on 2026-12-16, so the design is no
longer owed. d797a679fe is the producer in agentctl 0.33.0: short_refs.snapshot
is opt-in per sink, the running bridge offers each channel's whole document
beside binding health on its first check, on a change and on a five-minute
heartbeat, records are rebuilt field by field, and a damaged or oversized
document queues nothing without advancing a stamp. 11d5756ef3 is the consumer
in vibe-talk 0.10.0: POST /api/v1/live/short-refs checks the ingest credential
before reading the body, refuses channels this server doesn't read and channels
a local file already covers, validates the v1 document whole, and writes
atomically without rewriting an unchanged document. Tests stand on both sides,
queue proof and the token's absence from argv included. The shared credential
is still the only one, and per-bridge rotation has no issue.

What I couldn't prove from main is the deployment this was built for. Nothing
records a short_refs_received_dir, a second sink entry on any bridge, or a
remote reference linking, and the route refuses where that directory isn't
configured. #3230 doesn't cover it, because it asks for the local files.
There's one small code gap beside it: main.rs joins a received file only for
configured channels, while the route accepts a channel added from inside the
app, so such a snapshot is accepted and never read.

Close this when one remote bridge's numbers demonstrably link in a reader that
doesn't share its disk, with the order recorded, and when added channels either
join the reader or are refused.
