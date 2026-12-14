# agentctl rescue agent: detection, health monitor, guarded restart

Living plan for #3100 agentctl-rescue-agent, 2026-12-14. Design and misfire
safeguards are reported before anything can restart a coordinator
unattended; the first slice is notify-only.

## The night this answers

A coordinator's last completed turn was early in the night. Provider server
errors came first, then every turn failed because the input no longer fit
the model context window. Lanes beside it died on provider chains. The
watcher detected those lanes and escalated their idleness for hours — to the
dead coordinator's queue. A person found it the next afternoon, and a lane
did the recovery by hand: transcript tail, last compaction, 33 missed
prompts verbatim, fresh session under the same name, designation, replay.
This plan makes that path deterministic where it can be, and careful where
it cannot.

## What the watcher already detects

`watch-agents` is Rust-only. For ordinary lanes it is good:

- Transcript turn errors (#2523): an idle agent whose last turn ended on a
  recorded provider error is `api-error`, with status and detail, even when
  the error row scrolled away. This already covers server chains and
  context deaths **for lanes**.
- Retry banners and looping screens, typed stuck causes (model capacity,
  rate limit, quota, safety refusal, unsafe command, stalled goal),
  approval and question prompts, dead and stalled panes, queued input
  behind a long turn, idle escalations at hours, and bounded transient
  auto-recovery for capacity and rate limit only.
- A fallback recipient and an owner alarm path for the coordinator's own
  blocked prompt (#1158, #1784).

## The gap, precisely

1. The designated coordinator is exempt from ordinary episodes. Its
   dedicated check read only approval, question and menu prompts plus
   unsafe/safety stuck causes. No transcript read, no turn error, no
   context-length, no liveness: a coordinator can be dead in every way
   except a prompt and raise nothing.
2. The screen classifier had no Muse failure causes. Muse failure rows
   wear the reply bullet, which the classifier treated as a new assistant
   block clearing the error.
3. Nothing asks the liveness question: prompts were delivered, no turn has
   completed since, how old is that?
4. Notices about a broken fleet go to the coordinator even when the
   coordinator is the broken part, with no escalation when they sit unread.

## Deterministic detection

Screen causes, anchored rows only, scrubbed fixtures, never quoted or
tool-output copies:

- `context-length`: the turn could not fit the context window, or input
  exceeds it. Never retryable; retrying is what filled the night.
- `provider-failure-chain`: a model call chain that exceeded its wall-clock
  ceiling, failed attempts all server errors, or a server 503 row.
- `incomplete-response`.
- Repeated pink rows: two or more anchored model-failed rows in the last
  window are named in the notice. One may be a blip; a stack is a dead lane.

Transcript and liveness, the next slice: the coordinator gets the lane
reading (turn error with age), plus delivered-but-no-completed-turn age and
oldest unanswered queue entry. Screen text can scroll away; a delivered
prompt and a missing turn end cannot be argued with.

## Health monitor

A deterministic sweep every 60 minutes, no model turn when the fleet is
healthy: every registered agent's status, transcript turn error, screen
failure cause, queue age, and the coordinator first. Findings wake one
health-monitor agent, which either tells a healthy coordinator what looks
broken or, when the coordinator is the broken one and the proof bundle
below holds, launches the rescue agent. Cost is a subprocess an hour plus a
model turn only on findings.

## Rescue brief template

Generalised from the manual recovery, and the brief should say so:

1. Read the dead session's transcript tail only, never whole; find the last
   completed turn, the last compaction summary, and every input after it
   verbatim (submitted prompts, queued steers, runtime and monitor
   deliveries), plus failed-queue entries whose submission is uncertain.
2. Prefer resuming the session when the failure is transient. A
   context-length death is never resumed into the same context.
3. Fresh replacement in the same tab where possible, always the same name
   and mailbox, no managed-by edge to the rescuer, designation after start,
   then the recovery brief: what happened, last known state with its age,
   the missed prompts numbered and verbatim, and which notices are
   superseded by a current-state check. A short file pointer follows a long
   paste, because pastes can be capped.
4. Verify the replacement is working before reporting, and name what was
   not recovered.
5. If the same harness dies again with the same class of error, the second
   rescue tries a different harness.

## Misfire safeguards

Killing a healthy coordinator is worse than a slow rescue, so the default
is notify-only and every step up is explicit:

- **Proof bundle before restart:** a typed failure or transcript turn
  error, at least one delivered prompt after the last completed turn, no
  completed turn since, a grace period past the last delivery, and a
  recheck immediately before acting. Any missing item downgrades to a
  notice. A working status, a moving screen, or a completed turn at
  recheck aborts.
- **Modes:** notify-only (default), dry-run (the full decision and brief,
  no stop or start), and unattended only behind explicit registry config
  the owner has seen.
- **Rate limits:** one rescue per agent per window, a fleet cap, and a
  second failure changes harness rather than looping.
- **Audit:** every detection, proof item, decision and action in a durable
  log a person can read after the fact.
- **Kill switch:** one config key and one file whose presence disables
  rescue action while keeping detection.
- **Never:** answer an approval prompt, retry a context-length death into
  the same session, or restart on a screen phrase alone.

## Slices

1. **Landed with this plan, notify-only:** the three Muse causes, the
   repeated-row count, and the dedicated coordinator check noticing them,
   with scrubbed fixtures. Nothing restarts anybody.
2. Coordinator transcript and liveness reading; unread-notice escalation
   to the fallback or owner.
3. The 60-minute deterministic sweep and health-monitor wake.
4. Rescue drill on a disposable agent, dry-run first.
5. Unattended mode, only on the owner's word after the drill evidence.

## Disposable drill runbook

The drill proves detection and the brief without touching a real lane. It
runs as scripted probe tests in the watcher test module, where screen,
transcript, queue and clock are injected values, plus a scratch-registry
pass for the brief: a coordinator scripted context-dead, a liaison, and a
monitor. No real pane, queue or designation is involved, and production
clock advancement is never required.

1. Seed the registry: coordinator with a completed turn, a delivered prompt
   after it, a context-length turn error and the scrubbed screen fixture;
   one healthy lane; liaison and monitor idle. Record every file hash.
2. Run one scripted watch pass at an injected time with the health monitor
   named. The screen death is noticed by the slice-1 coordinator check (the
   sweep suppresses its duplicate), so expect that fallback notice and one
   monitor wake, the sweep row naming every proof
   item, recheck missing, and no stop, start, designation or approval.
3. Run a second pass inside the hour: no sweep, no second wake. Advance the
   clock past the hour but inside six: sweep again, still no second wake
   for the same fingerprint.
4. Negative drills, each expecting silence or notice only: a working
   coordinator with an old queue, a quoted model-failed row in tool output,
   a normal reply about failures, an unproven transcript (a finding row,
   never a wake by itself), and a completed
   turn at recheck.
5. The monitor writes the rescue brief from the scripted transcript: last
   completed turn, missed prompts verbatim, exact commands a human would
   run, and what was not recovered. A person grades the brief against the
   seed; a wrong prompt, a missing proof item or an invented state fails
   the drill.
6. Teardown compares hashes: only watch state, queues for the two notices
   and the brief may differ. Any record, designation or pane change fails.

Passing the drill earns a healthy-fleet notify week, not unattended mode.
The week counts false wakes; the owner sees both before any restart path is
configured, and a second failure of the same harness in the drill brief
names a different harness.
