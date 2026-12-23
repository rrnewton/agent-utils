---
title: 'topic-subcoordinators: a span cap is not management, so the coordinator skill briefs fresh topic seats and hands the daily root over'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- skills
created_at: 2026-12-23T02:36:45+00:00
updated_at: 2026-12-23T02:36:45+00:00
---

# Description

[galaxy-preview mu-shadow] A fleet audit in a consuming harness found a
hierarchy that displayed a delegation that never existed, and the owner asked
for the failure to shape our skills and management protocols rather than stay
a story in one team's notes. This is the skills slice of that ask. The private
details stay where they belong: no client, host, channel, seat or model name
crosses into the tree, and the numbers that survive are the ones a coordinator
anywhere needs. The tooling asks from the same audit — a cap that parking can't
satisfy, a watcher that escalates a manager's refusal, pacing that reaches a
headless coordinator — aren't this slice, and the skill doesn't claim any of
them shipped.

The "managers" were workers from a finished consolidation, handed completed
seats a few days later purely for span management and told not to send them
anything, with the lead monitoring every lane and owning the stack. The
tooling then treated those edges as real. The watcher sent idle and escalation
notices to people forbidden to contact their reports, their panes filled with
refusals, and between them the five managers sent their reports nothing over
the days that followed while the lead worked around its own tree with
skip-level briefs. Nothing looked stuck on paper, since every notice was
delivered and answered. The answers were refusals, and nothing escalated a
refusal.

Our own skill helped. "Span and pacing" told a coordinator at eight reports
to "add or promote a sibling sub-coordinator by area", and promoting the
finished lane already standing there is exactly what happened. It also said
nothing about what a manager owes its reports, so a coordinator could satisfy
every sentence in the section and still build a tree of forwarders.

The number is surveyed rather than inherited. Issue files that have ever
existed in reachable history, commit messages across every ref, ref names and
the 508 worktrees on the host run through 3369, and neither 3370 nor 3371,
the box-launch bug below, appears in any of them. Reading main alone would
have missed that, because main stops at 3353.

# Design

- The sibling rule adds a fresh seat and never promotes one, and the topic
  protocol states the invariant without a qualifier: a finished worker has no
  direct reports. Finished means the task ended rather than the work was
  verified, so the doubtful or unaccounted lane may stay up for its own
  disposition while nobody reports to it, and the hourly sweep moves or
  retires any reports it finds under one. A better name on a finished slice
  doesn't make a sub-coordinator, repurposing an idle lane breaks the
  fresh-agent-per-task rule the skill already states, and an edge you can't
  brief isn't management. Parking stays legal and gets named as parking,
  under the live manager who'll decide and never under a finished worker.
- A new "Topic sub-coordinators" section carries the duties and the brief
  template: topic, reports and what each is holding, the post-land queue gated
  on a concrete fact, batching, blockers with a recommendation, and the hourly
  disposition sweep behind the owner's rule that no completed agent with a
  delivered handback and accounted work lives longer than an hour, with
  doubtful or unaccounted work as the named exception. The coordinator sets
  the hourly driver up first — a per-manager tick where tick-hub runs, an
  existing or newly recorded hourly timer where it doesn't — and the brief
  names that driver and the assigned status-file path. Seats are sized to the
  work rather than filled to the cap, a lane the owner tracks directly never
  sits under one, and the lead sweeps before each heartbeat update so the
  rule doesn't rest on every seat remembering it alone.
- Batching is a duty because pacing won't do it, and the skill says why with
  the code checked rather than assumed. `--tier` is interactive-only, since a
  headless agent has no watcher drain, a synchronous send isn't paced, 365 of
  406 messages that day carried no tier, and telemetry delayed none of 76
  judgements. The exact counts stay here, while the durable skill rounds
  them, because the source deliberately isn't in the tree. The watcher
  digest worked as designed throughout. Most of the volume wasn't lanes at
  all but a relay seat and timers, so the advice is to count who sends before
  tuning an interval.
- Coordinator handover gains the heartbeat as owned state. The same team
  dropped its daily root during a turnover and posted a day's updates into an
  older thread before opening that day's root late in the evening, because
  nothing named the root. Roots now live in a durable ledger in the harness,
  one line naming the channel, root, date, owner's timezone, cadence and
  driver, since "today" means the owner's day rather than the host's. The
  handover names that file and the next update due, and the incoming
  coordinator runs a cheap check — one file read, plus whatever drives the
  cadence still enabled — before it posts any update or retires the old seat,
  and again at its first tick.

The rules live in one skill on purpose, because a second copy would drift.
The agentctl skill still carries a complete-looking numbered handover and a
cap paragraph that presents the fitted subset as the split, though, so a
coordinator who opens it during a turnover needs a pointer at each place
rather than silence. Those pointers name the coordinator skill as the
authority and copy none of its procedure. They do pull docs and the agentctl
and agent-teams component checks in beside hygiene, which is the honest price
of touching that skill.

# Acceptance Criteria

- [ ] The skill never tells a coordinator to promote or rename a lane into
      management, it names parking as parking, and it states plainly that a
      finished worker has no direct reports, with no exception for the cap
      or for work that's still doubtful or unaccounted.
- [ ] The brief template carries topic, reports and holdings, post-land queue,
      batching, blockers with a recommendation, and hourly disposition.
- [ ] Handover names the daily root, the ledger that holds it, and a check
      cheap enough that nobody defers it. The agentctl skill's own handover
      and cap text point at the coordinator skill instead of carrying a
      second, shorter copy.
- [ ] No client, host, channel, seat or model name from the audit reaches the
      public tree, and both name guards pass.
