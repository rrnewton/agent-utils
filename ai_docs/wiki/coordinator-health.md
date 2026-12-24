---
status: current
updated: 2026-12-23
sources: [ai_docs/plans/2026-12-14-agentctl-rescue-agent.md, common/docs/agentctl/harness-support-matrix.md, skills/agentctl/SKILL.md]
supersedes: []
---

# Coordinator health: the sweep, the monitor, and rescue

Who notices when the coordinator itself dies, and what's allowed to happen
next. This page is the manual dreaming pass for #3101 dreaming-wiki over
one cluster, the rescue work in #3100 agentctl-rescue-agent, and it links
the evidence rather than replacing it. Claims are dated because this
cluster was still moving when the page was written.

## Why nobody was watching the coordinator

As of the plan dated 2026-12-14, the designated coordinator was exempt
from ordinary watch episodes, and its dedicated check read only approval,
question and menu prompts. A context-length death, a provider failure
chain and an incomplete response therefore raised nothing, and notices
about the lanes that died beside it went to the dead coordinator's own
queue. That's the gap in
`ai_docs/plans/2026-12-14-agentctl-rescue-agent.md`, and the overnight
incident that opened the plan is described there rather than here.

## What the hourly health sweep decides

The sweep is deterministic and it runs every 60 minutes, coordinator
first, with no model turn at all when the fleet is healthy (plan,
2026-12-14; the matrix in
`common/docs/agentctl/harness-support-matrix.md` says the same rows feed
the sweep and the monitor wake). Each row carries the agent's status,
transcript turn error, screen failure cause and queue age, along with the
liveness question a screen can't answer: prompts were delivered, no turn
has completed since, and how old is that.

A sweep decides what it can prove and nothing more. It can't restart
anybody, answer an approval prompt, retry a context-length death into the
same session, or act on a screen phrase alone. Negatives are named as
what they are rather than rounded down to dead: a gone, paused,
taken-over, handback, headless or cloud coordinator each reads as itself,
which is how a dead coordinator stays distinguished from one that a person
or another agent has taken over.

## Where a notice about the coordinator goes

Not to the coordinator. The plan's design sends coordinator findings to a
fallback recipient or the owner, never to the broken agent's own queue,
and slice 1 kept that shape in notify-only form. The live audit recorded
in the plan on 2026-12-15 is the cautionary half: the sweep was running
hourly, but no health monitor was configured and the notice fallback named
an absent agent, so detection without a recipient healed nothing.

## When the health monitor wakes

Only on findings, only when `--health-monitor NAME` names a validated
monitor, and at most one wake per agent fingerprint per six hours, as the
plan records slice 3 landing off by default. An absent monitor, or one
that's itself dead, is never woken, and a failed wake retries in five
minutes without re-sending the notice. The monitor tells a healthy
coordinator what looks broken; it's forbidden to stop, restart, designate
or answer approvals.

Check-only belongs in this list of promises, because it's what makes the
sweep safe to run for evidence: it moves no watcher state at all, so a
drill can prove detection without consuming the notice or the wake that a
real pass would have sent.

## The proof a rescue restart needs

Killing a healthy coordinator is worse than a slow rescue, so the plan
requires a proof bundle before restart is even discussed: a typed failure
or transcript turn error, at least one delivered prompt after the last
completed turn, no completed turn since, a grace period past the last
delivery, and a recheck immediately before acting. Any missing item
downgrades the whole thing to a notice, and a working status, a moving
screen or a completed turn at recheck aborts it. Modes step up explicitly
from notify-only through dry-run, with a rate limit, an audit log and a
kill switch that disables action while keeping detection.

## What remained before unattended rescue

As of the plan's 2026-12-15 audit, unattended rescue stayed off, and this
page doesn't claim a later state than its sources show. A scripted drill
and a draft brief existed, a person still had to grade that brief, and a
healthy-fleet notify week had to count false wakes and reach the owner
before any restart discussion. The agreed sequence after that audit was
a five-minute recheck completing the proof bundle, a smoke probe of
candidate models, and a turnover under the same name and mailbox only
with its own disposable drill. Unattended mode itself was still the
owner's word to give, after the evidence.
