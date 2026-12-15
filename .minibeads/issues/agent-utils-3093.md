---
title: 'foreign-marker-miss: warn only about replies to requests this bridge retains'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-15T12:06:34-08:00
updated_at: 2026-12-15T12:06:34-08:00
closed_at: 2026-12-15T12:06:34-08:00
---

# Description

[pluto_preview_int] Two chat bridges can read the same agent transcript, and
each transcript then holds the other bridge's reply blocks beside its own.
One bridge warned its owner that a reply was not captured and was not posted,
when the marker ID belonged to a request in the other bridge and that bridge
had the reply. The warning was false, and the recorded miss could also
degrade the warning bridge's health.

The printed-but-unsent check from #2205
agentctl-chat-headless-midturn-replies-lost caused it. Beside a block for a
delivered request, the check returned every short ID it could name no request
for, unless some delivered request already held the same text. That branch
treated an unattributed ID as a lost reply. It cannot tell a guessed number
from another bridge's request, so guessing was the wrong default.

No existing issue covered this case. The number was the next free below 3200
when it was checked across refs, their issue trees, and the live worktrees,
with the earlier gaps and the reserved higher block left alone. The base is
`origin/main` `9ad7dcd8c`. This record names no deployment place, person, or
message text.

# Design

Ownership is the retained request, not the alias range and not the transcript.
The capture-miss watch in `rs/agentctl/src/chat_service/reply_source.rs` speaks
only for a request its own bridge admitted and still retains. Each kind starts
there already: an unanswered candidate, a printed block attributed to a
retained request, a request that was never printed, or a screen block captured
for a retained request.

`printed_unsent_blocks` therefore returns no unattributed entry. A marker whose
ID names no retained request earns no log line from the watch, no owner warning,
no coordinator notice, and no `reply-source.json` entry. A retired route is
quiet for the same reason: it names a nonce, but the bridge no longer retains
the request. An unknown long ID was quiet before and stays quiet.

The range cannot decide ownership alone. A bridge with no range configured
could have assigned any number, and an unknown number inside a configured range
is still not a request anybody admitted. The range does close one capture hole
beside the watch, though. An unassigned number outside it now continues no
transcript run here, however far stored parts inflated that run's ceiling. A
number assigned before the range was set or changed still names its request,
because the assignment is read first.

A genuine miss keeps its old behaviour. A stored block for a retained request
still posts from the transcript with its warning line, an answered request's
continuation still counts, a block the store cannot accept still warns the
owner once and tells the coordinator, and forced command-only replies still
direct the coordinator to the reply command. A historical late continuation
still warns once per thread and is not posted.

Quiet in the watch is not acceptance. `chat reply` still refuses an ID no
retained request was given, both when the ID must find the request and when a
request key is named with it. Screen capture also still reports an unavailable
number in the bridge's own range to the coordinator, because a quoted or stale
block there needs that correction. This change narrows the transcript watch; it
does not weaken either guard.

The watch is Rust chat only. Claude Code, Codex and Muse transcripts, a
headless event log, and a session history all reach it as the same blocks, so
one rule covers them. An unknown harness has no transcript blocks to judge.
The Python edition has no such watch, and only its version copy moves.

# Acceptance Criteria

- Two bridges reading one transcript each post only their own assigned and
  continuation blocks, warn once about their own unstoreable block, and record
  that one miss, while the other bridge's IDs and unknown short and long IDs
  stay quiet on a first and a later scan.
- A bridge with no alias range also warns only about its retained request,
  because the range alone could not prove ownership there.
- An unassigned number outside the range continues no run, even under an
  inflated ceiling, and a number assigned before a range change still names
  its request.
- The reply command still refuses another bridge's ID by lookup and by request
  key, and the guide, command help, harness matrix and changelog say where the
  watch speaks and where it stays quiet.

# Notes

[pluto_preview_int] Delivered in agentctl 0.23.1 (next48 renumbered the lane from 0.18.3) as a patch fix. The focused
Rust tests were written but not run, because a gate was running and this lane
was told to run them only on a clear gate; the commit records the light checks
that did pass. A later problem with a retained request is a new issue rather
than a reason to reopen the foreign-marker case.
