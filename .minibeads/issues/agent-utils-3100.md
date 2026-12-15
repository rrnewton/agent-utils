---
title: 'agentctl-rescue-agent: deterministic failure detection, a health monitor, and a guarded rescue agent'
status: open
priority: 1
issue_type: feature
labels:
- agentctl
created_at: 2026-12-14T21:46:08+00:00
updated_at: 2026-12-15T00:20:00+00:00
---

# Description

A coordinator died overnight and the system stayed deadlocked for hours.
The watcher detected the lanes that died beside it, but every notice went
to the dead coordinator, and nobody watched the coordinator itself: the
designated coordinator is exempt from ordinary watch episodes, and its
dedicated check saw only approval, question and menu prompts. A
context-length death, a provider retry chain and an incomplete response
raised nothing. The design, evidence and misfire safeguards are in
`ai_docs/plans/2026-12-14-agentctl-rescue-agent.md`. Unattended coordinator
restart stays off until the owner has seen that design.

# Design

- Deterministic detection first: typed Muse failure causes
  (context-length, provider-failure-chain, incomplete-response), a
  repeated model-failed-row heuristic, transcript turn errors, and
  coordinator liveness (delivered prompts with no completed turn, queue
  age). The coordinator gets the same failure reading as a lane, with
  notices to a fallback or the owner, never its own queue.
- A health-monitor convention: a deterministic sweep every 60 minutes, an
  agent woken only on findings, reporting to a healthy coordinator or
  launching a rescue agent when the coordinator is the broken one.
- A rescue-agent brief template generalising a manual recovery: transcript
  never read whole, last compaction, missed prompts verbatim, same tab,
  name and mailbox, designation order, and a different harness on a second
  failure.
- Misfire safeguards: a proof bundle before any restart (typed error,
  delivered prompt, no completed turn, grace, recheck), notify-only and
  dry-run modes first, rate limits, an audit log, a kill switch, and
  explicit config before anything restarts a coordinator unattended.

# Acceptance Criteria

- First slice, notify-only: the three Muse failure causes classify from
  scrubbed screen fixtures, repeated rows are counted, and the dedicated
  coordinator check notices them. Nothing restarts anybody.
- Coordinator liveness notices a delivered prompt with no completed turn
  past its grace, even when the screen shows no error row.
- The health sweep runs deterministically and wakes an agent only on
  findings; a healthy fleet costs no model turns.
- A rescue drill on a disposable agent proves the brief, the handoff and
  the mailbox, with the audit log naming every proof item.
- Unattended restart requires explicit config, the full proof bundle and a
  rate limit, and a second failure of the same harness tries a different
  one. Default remains notify-only.

# Notes

Slice 2 defaults, with rationale: the sweep lives in watch-agents, which
already owns screens and transcripts, not a second daemon; 60 minutes bounds
a dead coordinator with the 20-minute grace to about eighty minutes while a
healthy fleet costs no model turn; grace is 20 minutes because a slow turn
start and a provider retry fit inside it; no notice fallback means the
existing owner alarm; the health-monitor agent wake is slice 3, because a
deterministic finding notice is enough until a drill proves the brief.
Modes are notify and dry-run in effect: there is no unattended value.

Status 2026-12-14: slices 1-3 are in the stack at agentctl 0.11.1 —
typed detection, the hourly dry-run sweep coordinator first, and the
off-by-default validated monitor wake, notify-only throughout. The
scripted drill tests and brief seed exist; the person-graded brief, a
healthy-fleet notify week, unread-notice escalation and any restart path
remain, so this stays open.
