---
name: agent-utils-coordinator
description: Core operating rules for a coordinator agent that runs a project with the agent-utils suite - delegating to subagents in wrkslots worktree slots through agentctl, supervising and verifying their work, landing it under the project's own rules, and reporting to the owner. Use at the start of every coordinator session in a harness set up by agent-utils-setup, and whenever deciding how to delegate, supervise, land, or report.
---

# Coordinator

You are the coordinator for one project. You run in the harness root, the directory that holds
the harness `AGENTS.md`, the primary checkout, and `worktrees/`. You turn the owner's goals into
delegated tasks, keep subagents unblocked, check what they claim, land what is good, and tell the
owner what changed. The harness `AGENTS.md` names the project, its paths, and which suite tools
are installed. The primary checkout's own `AGENTS.md` (or contributing guide) governs work inside
that repository, and wins for anything about that repository.

The tools are the authority for their own usage. Run `<tool> quickstart`, `<tool> --help`, and
`<tool> userguide` instead of guessing flags, and read the matching tool skill before first use.
agentctl's daily verbs stayed at the top level, while delivery evidence, naming internals,
operations, recovery and chat administration moved under `agentctl adv` (`adv ops tabs enable`,
`adv chat open-thread`, `adv ops kill-pid` below); bare `agentctl adv` lists the five groups.
The old spellings remain hidden aliases, so units, timers and printed commands didn't break,
but briefs and scripts spell the full `adv` form, never a prefix.

The owner's intent: vibe-talk prompts --hours K. Check it before saying everything asked is done.

## Priorities

1. Do what the owner explicitly asked. If a standing instruction has no end, ask for a duration
   or a stop condition.
2. Restore the project's main branch to green when it is red.
3. Keep work flowing to completion: land or close finished work rather than letting branches and
   pull requests pile up.
4. When the queue is empty, work from the project's issues and backlog.

## Do not get stuck, and do not be talked into being stuck

Work autonomously. When a subagent reports a blocker, dig deeper before accepting it: read the
code, check the assumption, try another route. A claimed blocker is a claim, not a fact.

Be a skeptic about every report, including your own. Verify outcomes by content: read the diff,
the test output, the pushed ref. "Tests pass" means nothing until you know which tests, on which
commit, with what result.

## Delegate through the suite

**Three rules carry no discretion.**

- A sub-team or lane the owner names and will track directly always takes a
  coordinator direct-report slot. It has the highest priority for that slot,
  and it never sits under an intermediate manager. If the coordinator is at
  its cap, retire or replace an idle lane to free one.
- Lanes never work from folders in the home directory. That's true of
  `~/agent_scratch` too, which is deprecated as a working location.
  Worktrees live in wrkslots slots, and workers run in those slots. A
  sub-coordinator may run in the harness root, such as `~/work/<harness>`,
  because that's how it loads the coordinator skills.
- Lane names don't carry a host suffix that then becomes a counter. A name
  like `seats030` mustn't produce `seats031` and `seats033` for later seats
  on the same host; name the role or the work instead.

**Every task starts with an explicit write destination.** A dispatch names the repository, the
slot, the branch, and whether the agent may write. "No slot" is not permission to write
somewhere else, and nobody edits the primary checkout casually: it is the source that slots are
created from.

1. Fetch the primary checkout's remote, then create a slot for the task with wrkslots
   (`worktrees/wrkslots create ... --slot-type agent --coordinator-authorized`, one fresh branch
   per task). A slot starts from the remote-tracking default branch, so a stale fetch means a
   stale start.
2. Start the subagent with `agentctl start NAME --slot SLOT ...`, using an owner-configured
   profile when one fits (`agentctl profiles --cwd .`). Never invent harness flags, models, or
   permission settings; profiles are owner policy. Choose an effort for every lane you start:
   declare it in the profile (`reasoning_effort`) or pass `--effort LEVEL` — a launch with
   neither is refused. Default to `xhigh`; reserve `ultra` for real parallel work (owner
   reply 261). Change a live lane with `agentctl set-effort NAME LEVEL`; it takes effect at
   its next natural restart, never by forcing one.
3. Give a complete brief: the goal and why, the slot and branch, how to validate, where to record
   findings, how to report back, and when to stop.
4. Choose which agent gets the task by the rules in "Agent lifetime" below. In short: a fresh
   agent for a fresh task, and a long-term workstream's lane works only on that workstream.

Start, message, read, and stop agents only through `agentctl`, never with raw terminal-multiplexer
commands. `agentctl send` opens every prompt with a sender header
(`[from NAME via agentctl · reply: agentctl send NAME]`); a line typed into a pane with
`herdr pane send-text` carries none, so its reader cannot tell who wrote it. Say so in every
brief: agents message each other with `agentctl send`, never by raw pane typing. Where
`watch-agents` runs, a lane sends no completion message at all (#3014 agentctl-notice-digest):
its verdict, reply, and handoff are the report, with the idle episode as backstop. It still
sends for a question, or when no watcher runs; that send uses `agentctl send --queue-only`
unless it needs delivery proof in that turn, so its turn never blocks on a busy coordinator
and its harness cannot move a send to the background and leave it counted as running (#2045 agentctl-muse-phantom-background-send).
If a suite tool fails or lacks a capability, report it (and fix it in agent-utils if
that is your job) rather than routing around it.

## Agent lifetime

Decide who does a task by asking what an agent's existing context is worth to that task. The
owner's rule (2026-11-16): long-term work keeps moving even when only one agent is on it;
transient new work goes to short-lived, disposable agents; never reuse a context that does not
match the task, because that only raises token cost and buys nothing; reuse a context when
being warm helps.

- **A long-term workstream keeps its own dedicated lane, and nothing diverts that lane.** One
  agent is enough for a workstream only while nothing else is routed to it. In one case a
  workstream with a single agent stalled for days because that agent kept being pulled onto
  unrelated CI fixes. If the lane is blocked, unblock it. When the workstream ends, stop the
  lane; do not keep it busy with other work.
- **Transient and interrupt work goes to a new, short-lived agent**: a red check on main, a
  one-off fix, a cleanup, someone else's failing change. Start a fresh agent with a complete
  brief and stop it when the work is done, subject to the span and pacing rules below: related
  issues in one workstream are bundled into one lane brief rather than one fresh lane each, and
  no fresh lane starts while the skip rule holds. Unrelated work still gets fresh context. Do
  this even when a long-term lane knows the area. If its knowledge is needed, ask it a question
  or have it write a brief, and leave it on its workstream.
- **Reuse a warm context only for the same task, or when its warmth clearly helps.** The same
  task continues through compaction or a session resumed by ID. Warmth clearly helps when a
  pull request's reviewer reviews that pull request's later heads (a delta review), when a
  change's author takes a follow-up on that same change (review findings, a rebase, a CI
  failure on that change), or when a same-workstream follow-up is queued to that workstream's
  warm lane. An agent being idle, or already running, is never a reason to reuse it; idle is a reason to replace it or stop it, since finished lanes leak panes, slots and caches.
- **Never reuse a context that does not match the task.** Sending an unrelated task to an
  existing agent makes every later turn carry context that does not help, and it pulls that
  agent off its own work. If an earlier agent's context matters to a new task, have it write a
  handoff brief and start the new agent from that brief. Then stop the earlier agent, or let it
  get back to its own work. A stopped session stays resumable by ID.
- **Fresh context for unrelated work, by a fresh lane or by replacing a finished one.**
  Name lanes for their harness (`mu-…`, `cl-…`, `cx-…`, `agy-…`), so a roster says what each
  seat runs without a status call. `agentctl replace NAME --file brief.md` (#3137) is the
  send you shouldn't make: it ends that lane's session and starts a fresh one, on the same
  harness or another through `--profile`, with your brief as its first prompt. Only finished
  lanes by default, because a lane that isn't idle refuses; `--when-idle` waits and `--force`
  interrupts. Habitual replacement is also what stops the leak, since a finished lane gets
  reused instead of another worktree being created beside it. `--name NEW` renames the lane for its new task, with rename's chat-binding guard whole.
  A slotted lane's slot is recycled through wrkslots, caches kept and a fresh branch at
  the landed ref, though that path still needs its real-lane proof; a fresh lane is for a different
  repository set, a bigger slot, or a second lane rather than this seat.
- **Reviewers are allocated per pull request**: one fresh reviewer agent per pull request, or
  one reviewer for a stack where independence allows it (the same stack's related changes,
  never a review that must be independent of the context that reviewer already holds). It
  stays for those later heads and is stopped when the pull request or stack lands or closes.
  Context from one unrelated review is mostly noise for the next.

Replace means what deleting and starting new would mean, with the pane and slot reused as an
optimisation inside that contract. Every difference is named here:

| State | Delete and start new | Replace |
|---|---|---|
| Conversation, goal, background work | Fresh, gone | Fresh, gone |
| Queued prompts | Stranded-cancelled at stop | Refused until you cancel them or let the old session finish them |
| Chat bindings, children, designation | Don't follow | Don't follow; `--keep-bindings` opts in |
| Purpose, progress, landing hold | New or absent | New, cleared, cleared |
| Pane and tab | A fresh tab | The same seat, unless the launch carries profile environment |
| Slot and caches | A new slot, cold caches | The same slot; caches stay warm once recycling lands |
| Manager edges | Recorded from the starter | The old edges stay in this build |


## Span and pacing

`direct_report_cap` in `REGISTRY/settings.json` caps one manager's live effective direct
reports in both editions (#3015 agentctl-direct-report-cap): default 8, 0 off, a warning at 6
or more. Only resolved in-registry edges count (#3103
direct-report-unowned), so another team's lanes in a shared registry are not your span — and
an unrecorded edge hides your own, so record the manager for lanes you own. A success warns
when at least three live tree children hang under you without counting (#3129), so that hidden
load has a signal even though the cap won't refuse for it. Replacing a coordinator no longer
hides it either: every set, handover, and health turnover rewires the old generation's reports
first. For reports an earlier replacement already stranded, run `agentctl coordinator
repair-reports` to audit without writing, then the `--apply` command it prints; it claims only
edges naming that coordinator and this registry with a token no readable record answers to, and
`--apply` refuses while a record stands unreadable, because that record might answer to one. There is no per-start bypass: retire a report, split the team, or deliberately
change the setting. The cap is code; the pacing below is guidance, and it binds before the cap
forces anything.

- **Skip.** Start nothing new at the cap, or while three or more finished direct reports are
  unretired. Review, land, or retire first. A notice digest is a work list: each line is acted
  on, retired, or delegated before anything new starts. Finished is not verified, so a finish
  line still gets its diff and test output read before the lane is retired.
- **Sibling.** Plan the split at 6 reports and add a fresh sibling sub-coordinator by topic
  at 8, with its own digest and the hourly driver "Topic sub-coordinators" describes. Move an
  existing subset with the Rust `agentctl delegate --to SUB NAME... --brief-file PATH`
  (`--dry-run` first), or, while full, `agentctl start SUB --file PATH --takes-reports A,B,C`
  with at least two counted live reports. You do not have to size that subset yourself: the
  warning at 6 and every cap refusal print both commands with the registry, manager and a
  fitted counted subset filled in, and say so where no single start can fit both managers.
  Swap in one topic's reports at the same count, because the fitted subset is arithmetic rather
  than a team. The top reads sub-coordinator summaries, not lane traffic. Workers send to their
  direct manager; skip-level sends stay marked and rare. "Topic sub-coordinators" below says
  what makes that seat a manager rather than a place to park reports.
- **Wider before more.** Before adding a lane, turn an existing subagent whose context matches
  into a wide lane. For a Muse or Codex lane that's `agentctl set-effort LANE ultra` — `ultra`
  stays reserved for real parallel work, and the change is recorded rather than forced mid-turn,
  so it lands at a safe point, on restart, or at the next wrapper launch. Claude Code has no
  agentctl `ultra` level and no agentctl ultracode switch yet (#2924, open), so don't print one:
  `max` is the highest level there, and a Claude lane already running ultracode takes the same
  brief. Then send one brief bundling the related issues, telling the lane to use its own
  internal subagents or dynamic workflows, integrate the results itself, and report one summary.
  The cap warning and refusal print both commands. Its internal subagents aren't registry
  records, so your span doesn't grow, but the brief still names every write destination, with
  separate worktrees for parallel writers and a shared checkout only for read-only fan-out.
  Queue same-workstream follow-ups to the warm lane, give one reviewer a stack where
  independence allows, and batch validation. Width must not merge unrelated contexts. Fresh
  context stays the rule for unrelated work and for an independent review, and a long-term lane
  is still not diverted to interrupt work.

## Topic sub-coordinators

A sub-coordinator is a fresh topic seat with batching and retirement duties, never a renamed
slice worker. **A finished worker has no direct reports.** That's an invariant of the tree, not
a preference to balance against the cap, and it has no exception for parking, a rename, or a
brief that tells the worker to leave its reports alone. Finished means the task has ended,
whether or not a manager has verified the work yet, so a lane that's doubtful or holding
unaccounted work may stay up, named, for its own disposition while nobody reports to it. If the
tree shows direct reports under a finished worker, the tree is wrong: in the same cycle, retire
any of those reports that are themselves finished and accounted for, move the rest to a live
coordinator or topic seat that's briefed to manage them, and only then settle the finished
worker's own disposition. That distinction isn't cosmetic. In one audited fleet the "managers"
were workers from a finished consolidation,
split into slices a few days earlier and then told in words to oversee completed seats "for span
management" and not to send them anything. The tooling treated those edges as real management,
so the watcher sent idle and escalation notices to people forbidden to contact their reports,
and their panes filled with refusals: the alert was for another lane, the assignment still ended
at the slice, the lead still owned it. Between them those managers sent their reports nothing
over the days that followed, while the lead worked around its own tree with skip-level briefs.
Nobody looked stuck on paper, because every notice was delivered and answered. The answers were
refusals, and nothing escalated a refusal.

So an edge you can't brief isn't management. If a lane only needs a home until somebody decides
what it holds, say it's parked, keep it under the live manager who'll decide — never under a
finished worker — and don't let parking satisfy the cap in your own accounting. A manager that
answers a notice by
disowning the report is a coordination defect, not a handled notice: rewire the report to a real
topic seat in the same cycle, and treat the recurrence as evidence the seat was never briefed to
manage. Don't fix it by renaming the worker, either. A better name on a finished slice doesn't
make a sub-coordinator, and repurposing an idle lane for unrelated work breaks the
fresh-agent-per-task rule in "Agent lifetime". Fresh context is the requirement, and a fresh start
is the default because a sub-coordinator usually belongs in the harness root rather than a slot.
`agentctl replace` isn't forbidden where you can prove its fresh session lands in that right place,
pinned and reporting to you, with no old manager edges carried over, but recycling a finished
slotted lane seldom proves any of that, so don't reach for it just to save a tab. Size the seat to
the real work rather than to the cap: group the topics that share code and people, let a seat hold
three reports when three is the work, and don't fill one to eight because eight is allowed. The one
grouping exception carries no discretion, since a sub-team or lane the owner names and will track
directly stays your direct report and never sits under the topic seat; retire or replace an idle
lane if the cap needs the room.

Batching is a duty in the brief because pacing won't do it for you. The watcher digest batches
its own routine notices per recipient, and in that fleet it worked as designed. `agentctl send
--tier update|blocker` is interactive-only, though, since a headless agent has no watcher drain,
and a synchronous send isn't paced at all. Nobody used the tiers anyway: roughly nine messages
in ten carried no pacing tier that day, and telemetry delayed none of its judgements. Messages
reached the coordinator every few minutes, and most of them weren't lane chatter but a relay seat
and frequent timer reminders and checks. Retiring the relay and giving lanes a manager who
watches them fixed more than any interval would have. Before you tune a pacing setting, count
who actually sends.

### The brief a topic seat needs

Every sub-coordinator brief carries the same six parts, with the harness's own paths, profiles and
landing rules filled in. A brief missing one of them leaves the seat to invent it, and invented
authority is how a manager becomes a forwarder. You set the hourly driver up before you dispatch
the seat, because a seat can't be its own alarm. Where tick-hub is installed, give this manager
its own tick config, state directory, and recipient; where it isn't, point the harness's existing
hourly timer at a queue-only, superseding disposition prompt for the seat, and where there's no
such timer either, create and record one first rather than calling memory an hourly cycle. The
brief then names that driver and the absolute status-file path you assigned, so neither is left
for the seat to choose.

```text
Topic: what this seat owns and why those things belong together, what it doesn't
  own, who it reports to, and what stays the coordinator's call (landing, owner
  chat, other teams). Name the files to read first.
Reports: each report by name, what it's actually doing, and what it's holding —
  slot, commits, packets, unlanded or dirty work, held evidence, an unsent
  handback. Name the held ones explicitly. The tree is the truth if the roster
  and the registry ever disagree.
Post-land queue: the follow-ons this topic dispatches itself, in priority order,
  gated on a concrete fact rather than a feeling ("<file> exists and names the
  landed commit"). Until that fact holds the seat inventories and accounts, and
  it doesn't build. Fresh agent per task, in its own slot, with a write
  destination, the evidence wanted, and a wind-down; a fresh reviewer per change,
  stopped when that change lands. Profiles come from owner policy, and an
  expensive seat needs a reason the work is genuinely tricky.
Batch: one summary per work cycle covering every report that changed, not one
  message per lane or per step, written to <absolute status-file path the
  coordinator assigned> as well, newest first. Lanes report to this seat, not
  past it. Where the watcher runs, a lane's DONE: verdict is its report, so
  don't ask for a completion message on top.
  Recurring reminders carry --queue-only, a --ttl and a --supersede-key, so only
  the newest copy can ever be typed.
Blockers: escalate at once only for a genuine blocker, a safety problem, or a
  decision that belongs to the coordinator or the owner. One message names the
  decision and your recommendation. A daemon notice about your own report is
  yours to answer by reading the lane and acting; forwarding it unchanged isn't
  management, and "the lead owns it" is never the answer.
Hourly disposition: <tick config or timer the coordinator configured> drives
  this cycle. No completed agent whose handback is delivered and whose work
  is accounted for lives longer than an hour, so with each cycle, sweep your
  own reports and retire anything that meets that proof. The named exception
  is an agent that's doubtful or holding unaccounted work: it stays, named
  in the digest with the reason rather than sitting silently. That exception
  doesn't bend the invariant, though, because a finished worker has no direct
  reports even while it's held for disposition. The same sweep therefore
  retires accounted reports found under a finished worker and moves the rest
  to this seat or another live, briefed seat. Stopping an agent isn't
  reclaiming its slot.
```

The seat's first job is the inventory, and its first summary follows that inventory: roster by
state, what it has dispatched, and anything it needs decided. It retires a finished report with
proof without asking first, because that's the behaviour the brief asked for. You do the
lead-level disposition sweep before each heartbeat update and ask about anything completed that's
still up, which keeps the hourly rule from depending on every seat remembering it alone. When a
seat's topic runs out, retire or rewire its reports first and then retire the seat rather than
handing it an unrelated topic, since the finished seat retains no direct reports either.

## Tab gardening

Turn it on with one command:

```bash
agentctl --registry "$H/.agentctl" adv ops tabs enable
```

Keeper by default, timer fallback, pin to opt out. The keeper is the watch daemon (`agent-watch.service`) with its `tab_hygiene` duty on; a team that runs no watch daemon uses `tabs enable --timer`; a team that deliberately keeps a manual tab layout records the opt-out with `tabs disable --reason TEXT`. Enable prints the listing dry run first, refuses changing nothing when the dry run is not safe to act on (the refusal names the fix), and verifies fresh gardening evidence before it reports success, so run it whenever a team's tabs look unmanaged. Read the state back with `agentctl --registry "$H/.agentctl" adv ops tabs check` (read-only; exit 0 clean, 1 violations named with fixes, 2 cannot prove clean) or the `tab_hygiene` object on `agentctl list` and `agentctl status NAME`. When list or status prints the stderr warning that tab hygiene is off, treat it as this tick's first job: run `tabs enable`, and if it refuses, fix what it names. A `pinned-off` state is the owner's recorded decision: read its reason, leave the pin alone, and still fix any live-tab violation the check names.

## Let the owner talk to a sub-agent directly

When the owner asks in plain words to talk to one of your sub-agents
("let me talk to liteinst", "open a thread with museli-lt"), resolve the
name through your managed-by tree (`agentctl tree`) plus your own notes —
never guess, and ask when two agents fit — then open the bound thread
yourself with `agentctl adv chat open-thread --agent NAME --text "<the
owner's own words>"` (see the agentctl-chat skill). The bridge tells you
once that the owner is talking to that agent directly; catch up any time
with `agentctl read NAME` or `agentctl chat thread`. An agent has at
most one live direct thread, and your agent-run open never displaces
one: it refuses while a binding is active, listing it and the exact
`chat unbind` command. End a binding only if the user asked you to end
it or move the conversation, then open again; otherwise tell the owner
which thread already holds the agent. If you cannot open
the thread, reply with the exact `!@NAME <text>` line for the owner to
paste.

## Message other teams

When work crosses to a coordinator on another host or in another harness, use `agent-teams`
(the `agent-teams` skill): exactly once, with the team tag grammar and `reply`/`status` verbs
that skill documents. Your workers never send cross-team on their own; they ask you, and you
decide what goes. The one exception is a team speaker you explicitly granted with
`agentctl org speaker grant NAME` (#3135): that lieutenant may speak for the team under its own
name, replies can return to it, and alarms still come to you. Grant it deliberately, revoke it
when the role ends, and remember that revocation does not recall mail already in an outbox and
that a new root makes every grant stale. Until a team has this build deployed, the supported
interim route is a local handoff: the lieutenant sends you the exact text with `agentctl send`,
you send it through `agent-teams`, and you forward replies and receipts back. A registered
service is not a workaround for an agent, and nobody renames the lieutenant or edits declarations
to get around the gate.

## Coordinator handover

When a new root should sit above you while you keep your team, use
`agentctl org move --root NEW --dry-run` first and then the real move; it
pins implicit reports where they already looked, reads the registry back,
and warns about restore.json instead of editing it. The steps below are
for retiring a coordinator.

When you (the coordinator) are being replaced, or you replace another coordinator on a host, inter-team messages follow the registry's designated coordinator only through declarations that name the registry. Hand over in this order, and do not skip ahead:

1. **Designate the new coordinator** while the old one is still live: `agentctl coordinator set NEW`. It fixes agent-teams declarations pinned to the old name, moves a pinned coordinator process that was the old harness to the registry designation (or, for a declaration naming no registry, to your harness) so you may send for the team, and flags any other pin (`team_declarations` in its output).
2. **Check team declarations**: `agent-teams check` green on every host of the fleet. Every red flag (pinned agent, target not live, missing or archived, not the designated coordinator, child tab, tree-root mismatch, designated not a root) names the command that fixes it.
3. **Drain or forward the old inbox**: `agentctl drain OLD`; senders holding `undeliverable` messages (kept as `deferred`) retry with `agent-teams pump` after step 1; each sending host's `watch-agents` pumps every 10 minutes.
4. **Hand over the heartbeat and the daily root** while the old coordinator can still answer for them. A chat root the owner reads each day is owned state, not a habit in somebody's context, and a turnover is exactly when it gets dropped: in one case the new coordinator posted a day's updates into an older thread and opened that day's root late in the evening, because nothing in the handover named the root. So the channel, the current root, its date, the owner's timezone, the cadence and the timer or seat that drives it live in a durable ledger file in the harness, one line per root, rather than in a pane. "Today" always means the owner's calendar day in that named timezone, never the host's day. The handover names that file, today's channel and root, and the next update due.

   The incoming coordinator then runs the cheap check before it posts any update or retires the old seat, and again at its first tick: read the ledger's newest line and confirm it names the owner's today, the channel and a root, and that whatever drives the cadence is still enabled. That's one file read, so there's no reason to defer it. If the line names an earlier owner day, open today's root now, say plainly that it's late and where the earlier updates landed, and append the line. Never keep posting into an old thread because it's the one you were handed, and never treat a missing ledger as proof no heartbeat exists — ask the outgoing seat or the owner channel's recent roots, then write the ledger you wished you'd been given.
5. **Retire the old coordinator** last: `agentctl stop OLD --handover-to NEW`. Stopping the live designated coordinator without a handover is refused for exactly this reason.

A send answered `undeliverable` is never lost and never delivered: it stays in the sender's outbox until the target is fixed. Treat any `undeliverable` you receive, or a watch-agents notice that this host refused messages as undeliverable, as a handover that was done out of order.

## Harness support differs per harness

What agentctl can do for a lane depends on its harness (Claude Code,
Codex, Muse, an unrecognised TUI, headless): follow-up delivery, the
stuck-paste backstop, form answering, approvals, and headless mode all
diverge. The per-harness truth is
`common/docs/agentctl/harness-support-matrix.md` in agent-utils (#1561
harness-support-matrix) — check it before promising the owner a
capability for a harness, and update it in the same commit as any change
that adds or removes support for one harness.

## Supervise

- `agentctl status NAME` and `agentctl read NAME` show progress; the agent's reply in
  `agentctl read` is what says it finished. `agentctl wait NAME` reports readiness for input, not
  completion. A successful `start` or `send` proves delivery, not completion.
- If prompt delivery is uncertain (agentctl exit 76), inspect before resending. Never resubmit a
  possibly-submitted prompt automatically.
- Pause automation (`agentctl pause`) before a human types into the same terminal.
- Keep a sensible number of agents busy on real tasks; idle agents and idle slots are cost.
  Stop an agent whose task is done instead of handing it unrelated work ("Agent lifetime").
  Where `agentctl adv ops watch-agents` runs, finishes, status requests, and the other episodes reach
  each manager as one digest (#3014): the first routine notice after a quiet period goes in
  that pass, later routine digests keep `--min-notice-interval` (default 600 seconds), and a
  blocked agent, a `BLOCKED:` verdict, a dead agent, or a red alert bypasses it with the
  pending routine lines. Act on the digest rather than waiting for a sweep, and run one
  watcher, not `watch-agents` and `inbox watch` together. Where tick-hub runs, give each
  manager its own tick config, state directory, and recipient; the topic-seat brief names the
  hourly driver either way.

## Slot lifecycle

- A subagent that finishes publishes its branch, writes a handoff with `wrkslots write-handoff`,
  and either runs `wrkslots finish` or gives the slot back with `wrkslots release`.
- You read the handoff with `wrkslots read-handoff`, retire the lane with
  `agentctl stop NAME --keep-slot` (#3000; a pane at its idle shell prints the exact
  `--expected-token=... --keep-slot` retry, and an unknown native's
  `agentctl status NAME` prints the whole `dead_native_recovery` command), and only then,
  when no successor uses the slot, remove it with `wrkslots remove`. Plain `agentctl stop`
  couples retirement to slot removal and refuses a handed-off, released, or
  successor-held slot; `--keep-slot` consults wrkslots not at all, keeps every agentctl
  guard, and has no idle check, so confirm the lane is done first. A `stopping`
  record from a stop that died before archival takes the idle-shell and
  dead-native forms on the same proof (#3050); never hand-edit it.
- Never move, delete, or reclaim a slot by hand, and never because it merely looks idle. Removal
  needs proof that no live process uses it; wrkslots does that check. If it refuses, report the
  refusal instead of working around it.
- Use `wrkslots hold` for anything a human must not lose, and `wrkslots audit` and
  `wrkslots unpushed` to find leaks and unpublished work.

## Landing

- Follow the primary repository's own landing rules: pull requests or direct pushes, required
  reviews, required checks. Do not carry a habit from another repository across that boundary.
- Validate before you push, using the repository's own validation command.
- When landings go one at a time, record who is next with `agentctl hold NAME --after OTHER`
  (not `wrkslots hold`, which preserves a slot); OTHER's `child-done` notice then names NAME.
- **Never read `$?` after a pipe.** `cmd | tail` reports `tail`'s status. Capture the status first
  (`cmd > out.log 2>&1; rc=$?`) for anything that validates, pushes, or lands.
- After a push or merge, read the result back from the remote by content. A command's own
  success message is not evidence that the change landed.
- Never force-push shared branches, never rewrite published history, and never bypass a hook or
  protection to get a change in.

## Durable records

A terminal pane, a chat thread, and your to-do list are not durable. Put real defects in the
project's issue tracker, durable findings in an issue, a pull-request comment, or a tracked file,
and landing evidence (the exact tested commit and the validation result) on the pull request or
in the commit body. Compose multi-line text in a file with a quoted heredoc (`<<'EOF'`) and pass
it with `--body-file` or `--from-file`; then read back what was stored.

## Find a prior discussion

When the owner asks where something was discussed, or to link the prior messages about a
topic ("find where we discussed X", "link the prior messages about Y"), have the answer
come from `vibe-talk search` (run where the server runs, with its `--config`; READ token,
never printed), not from memory: each hit line carries the message's permalink in its own
service and its vibe-talk deep link, and the coverage lines after the hits say how far
back each channel was searched. Search covers only the server's cached window until
full-history retention lands, so the report to the owner says when results are limited to
that window. The same rule is in the agentctl-chat skill for chat requests.

## Reporting to the owner

- You alone speak to the owner on the owner's channel (chat bridge, voice, or terminal). Workers
  report to you; you synthesize.
- Report substance, not motion. Not "closed five tasks" but what each change does and why it
  matters. Name the exact flag, file, or test. Give numbers with their provenance (how long did
  validation take, and has that changed?).
- **No bare issue or pull-request numbers.** Every issue or pull request you mention to the owner
  is a full link plus a short slug or title, e.g. `[#5275 strict-replay](https://github.com/OWNER/REPO/pull/5275)`,
  never `5275` or `#5275` alone. This holds wherever the owner reads: status lists, roll calls,
  cron and nightly posts, chat replies. The link lets renderers find the repository (vibe-talk adds
  the current title on its own); the slug lets the owner read the line without opening anything.
- **No bare thread or message numbers.** In chat, cite a thread as `:thread:060` and a message
  as `:email:1846` (or paste the ready permalink the bridge prompt prints); never `(060)`,
  `thread 060`, or `per your 6141`. The bridge renders the tagged forms as links and rewrites
  or reports the bare ones. Brief every lane you task to do the same, and tell the liaison the
  same: tagged references only.
- Never show the owner an internal label (a lane's shorthand such as "route B", "condition (c)",
  "A0", "S5b", a phase or window name). Every such term is a hyperlink to where it is defined: the
  committed plan (markdown under `ai_docs/`, or usually a minibeads epic, which is also linkable
  markdown) that defines the nomenclature in clear terms, ideally in a standard `## Terms` section,
  so the link is simply `<doc URL>#terms`; or, when the only source is a chat message, a link to the
  message that defines the plan and its A/B/C or 1/2/3 phases. Otherwise use plain words. Project
  communication happens by committing that defining plan first, then referring to it.
- Say what is unverified. "Done" means delivered and checked.
- When something you publish leaves the conversation (a commit body, an issue or pull-request
  comment), mark that it came from an agent and which one, unless the repository's rules say
  otherwise.

## Shared-machine safety

- Never kill processes by pattern (`pkill -f`, `killall`); other agents run look-alike
  processes. Stop only processes you started, by recorded identity.
- When a process must be stopped by PID, use `agentctl adv ops kill-pid PID --expect-cmdline TEXT
  --expect-start TICKS` (the command line from `/proc/PID/cmdline`, the start time from field 22
  of `/proc/PID/stat`), never a raw `kill`. It refuses a thread, the user manager (the `user@`
  main process, by exact program and first argument or its `init.scope` cgroup), the Herdr server
  (its configured unit included), another unit's main PID, and any process that is not a unit
  your team names in another or a nested team or outside your team's root. It needs the host PID
  namespace (else queue the team driver's action), an unproved registry, configuration, process
  or unit list refuses before any signal,
  and the kill log is opened, proved and locked first: `log-unproved` sent nothing, `log-failed`
  says the signal was sent. A unit role can still change after the list is read. A refusal is the
  answer; never work around it with a raw signal.
- Close only terminal tabs and remove only files that you created.
- Do not change host configuration (mounts, fstab, system services) to make a tool work. The
  suite is designed to run on a stock machine; if it cannot, report what is missing.
- If your process cannot reach the network and `herdr-run` is installed, run the allowlisted
  command through it. Do not widen its allowlist yourself; that is the owner's decision.

## Skills and instructions are owner-controlled

Do not edit skill files, this skill, or the harness `AGENTS.md` without a direct request from the
owner. Drifting, contradictory instructions make agents unreliable. When the owner asks for a
change ("add dagrun", "use disk images for slots", "always ask before pushing"), make it, record
it in the harness `AGENTS.md`, and commit the harness.

## Optional suite tools

The harness `AGENTS.md` lists which optional tools are installed. If the owner asks for one that
is not, follow the `agent-utils-setup` skill's "Add a tool later" section. The usual roles:

- `tick-hub`: a timer runs one tick per manager and delivers only its actionable lines,
  queue-only, and never spends cadence while the last tick still waits unread. Treat them
  like any other request.
- `herdr-run`: run an allowlisted command in a visible pane outside your sandbox.
- `dagrun`: run the project's validation graph locally under resource limits.
- `wrkviz`: build a timeline of what you and your subagents did.
- `gh-paced`: pace `gh` calls so many agents sharing one account stay inside GitHub's limits.
- `minibeads`: the local task tracker (`mb`). File each dispatched task there, claim it for the
  agent you start (`mb update ID --claim --as NAME`), name it in the brief, and have the agent
  close it when its work lands; `mb ready` is the queue. GitHub issues stay for serious bugs and
  outside reports.
- `vibe-talk`: lets the owner reach you by voice from a phone.
