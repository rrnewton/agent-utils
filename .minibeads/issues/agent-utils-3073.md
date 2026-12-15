---
title: 'bound-thread-reply-reader: harvest marker replies from a bound-thread agent'
status: closed
priority: 2
issue_type: feature
labels:
- agentctl
created_at: 2026-12-14T21:51:19+00:00
updated_at: 2026-12-14T23:11:15+00:00
---

# Description

[spacecraft-preview] After #3055 chat-reply-harvesting-default, a
bound-thread agent is the one unforced target whose prompt still gives only
`agentctl chat reply --bridge-state DIR --request KEY --reply-id ID --file
FILE`. That is truthful in the current architecture, not a prompt wording
bug: the bridge instantiates one transcript, event-log or session-history
reader for its own target and reads that target's screen, and it never reads
a bound agent's screen or transcript. Asking a bound agent for marker lines
today would lose the reply.

Renumbered before landing. Its first number was claimed in a detached
worktree meanwhile, 3065 to 3071 were in committed issue trees, and 3072 was
in a live worktree. This number was the next free when rechecked across 914
refs and 376 worktree heads (974 unique tips, 635 unique issue trees), with
the live worktrees' issue directories checked too. This issue is the reader,
filed separately so the harvesting-default fix does not wait for a new
capture lifecycle.

# Design

Marker lines by default for a bound-thread agent too, with the reply command
only as the per-reply fallback `chat help` and reminders give, and with
operator-forced command-only replies still capturing nothing.

The work is the reader lifecycle, not the prompt branch:

- One reader per bound agent with open requests, bounded in count, started
  and dropped as bindings and requests come and go. A bridge with no bound
  request reads nobody extra.
- The source each bound agent actually has: a Muse, Claude Code or Codex
  transcript, the screen where no transcript is found or the harness is
  unknown, a headless event log including one that appears after the prompt,
  and an agentcloud session's history. `AGENTCTL_CHAT_REPLY_TEXT=screen`
  must not remove a headless bound agent's only source.
- Capture scoped to that agent's bound request IDs. One agent's block must
  never answer the coordinator's request, another bound agent's request, or
  a request from before a repoint or a rebinding, and a prompt echo must post
  nothing.
- The same dedup, late-block, capture-miss, reminder and notice rules the
  bridge target gets, or an explicit statement of each rule a bound agent
  does not get and why. A block sent by the command and then harvested must
  post once.
- What happens when the bound record is renamed, revived, replaced, stopped
  or unreadable, when its pane is gone, and when two records claim one pane
  or transcript. Unreadable is not absent, and no other agent's transcript
  may be read on a guess.
- `chat status` and the recorded reply path naming each bound source without
  message bodies, and `chat help` matching the mode each request's prompt
  used, including requests prompted command-only by an older build.

# Notes

Until this lands, a bound prompt keeps the explicit command and says nothing
printed reaches the chat, because for that agent it is true. Do not ship the
marker prompt ahead of the reader.

## Resolution

[pluto_preview_int] Implemented in the Rust edition. The service keeps one
bounded reader for each bound agent with open requests, using the target's
transcript, screen, headless log and session-history architecture, scoped
to exact request keys. It keeps the prompt gate, content dedup, delayed
recheck, late-block, capture-miss, held and routing rules; idle reminders
and mid-turn notices stay target-only for the reason the guide states.
Renamed, revived, stopped, missing, unreadable, ambiguous, unknown, pane-
gone, no-transcript, headless, cloud, conflicting and over-limit cases are
recorded honestly in `bound_reply_sources`. Forced command-only replies
capture nothing, and `--file` is only the worst fallback or that mode.
`chat rebind-thread` (#3058 chat-rebind-thread) already covers an
existing thread, so no second command was added. The Python edition has
no bound threads.
