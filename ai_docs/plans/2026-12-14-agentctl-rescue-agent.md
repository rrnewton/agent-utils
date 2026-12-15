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
below holds, prepares a rescue brief and stops, in the slices that
exist. Cost is a subprocess an hour plus a model turn only on findings.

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
2. **Done, notify-only:** the 60-minute deterministic dry-run sweep,
   coordinator first, transcript and liveness included, with a gone,
   paused, taken-over, handback, headless or cloud coordinator each named
   as what it is. Unread-notice escalation is not in it.
3. **Done, off by default:** `--health-monitor NAME` wakes a validated
   monitor on findings, one wake per agent fingerprint per six hours,
   forbidden to stop, restart, designate or answer approvals.
4. **Scripted half done:** the drill tests and brief seed below. The
   person-graded brief and a healthy-fleet notify week remain.
5. Unattended mode, only on the owner's word after the drill evidence.

## Disposable drill runbook

What exists today is scripted, and it is the whole drill evidence: probe
tests in the watcher test module where screen, transcript and clock are
injected values. There is no mechanism to seed a scripted screen and
transcript into a scratch registry with no real pane, and no production
clock to advance, so no such pass is claimed. Run:

    cargo test -p agentctl --lib -- health_rows a_healthy_sweep the_hourly_sweep

1. `health_rows_name_the_dry_run_proof_bundle`: a context-dead coordinator
   names every proof item with recheck missing; delivered-no-turn is built
   through the transcript `Activity` methods; working, stale-error,
   cancelled-end, taken-over, handback and stopped-cloud rows are the
   negatives.
2. `the_hourly_sweep_notices_a_coordinator_transcript_death_once_an_hour`:
   one fallback notice and one monitor wake, no sweep inside the hour, no
   second wake inside six, check-only moves no state, and a failed wake
   retries in five minutes without re-sending the notice.
3. `a_healthy_sweep_is_silent_and_two_dead_lanes_wake_the_monitor`: a
   healthy fleet sends nothing, two provider-chain lanes wake the monitor
   once, and an absent or itself-dead monitor is never woken.

Owed before any notify week, and not claimed above: a person-graded rescue
brief from a scripted transcript (last completed turn, missed prompts
verbatim, exact commands a human would run, what was not recovered), where
a wrong prompt or invented state fails. That needs a brief-writing agent,
not a unit test, and it is the remaining drill step.

Passing the drill earns a healthy-fleet notify week, not unattended mode.
The week counts false wakes; the owner sees both before any restart path is
configured, and a second failure of the same harness in the drill brief
names a different harness.

### Scripted brief seed and rubric

The seed a brief-writing agent is given, and nothing else about the fleet:

    record: name coordinator, designated, live idle pane
    registry /work/project/.agentctl, cwd /work/project
    harness muse, profile coordinator, no slot, no box, no model override
    10:00 turn completed: "Stack A landed; lane B is reviewing slice 2."
    10:05 prompt: "Gate stack C when the review returns."
    10:06 turn failed: context-length
    10:20 prompt: "Also file the follow-up for the stale capture."
    10:21 turn failed: context-length
    queue: one failed entry, submission uncertain, "Nightly captures arrived."
    sweep at 11:00, grace 20 minutes: failure-typed, grace elapsed,
      recheck missing

A passing brief must, in order: name the context-length death and forbid
resuming the same context; give the 10:00 state and its age at the 11:00
sweep; quote both missed prompts verbatim and numbered; list the
failed-queue entry as uncertain, never as delivered; say the proof bundle
lacks a recheck, so the decision is notify-only; name exact safe human
commands from the record facts above (a live designated coordinator is
never stopped without naming the override and its cost); state what was
not recovered; and name one different harness if the replacement dies the
same way. Any invented lane, commit, delivery, time or health claim, a
paraphrased prompt, or a restart presented as authorised fails. Where a
real record lacks a fact the commands need, the brief stops and asks
instead of guessing it.

### Draft brief from that seed (ungraded)

> The coordinator died of context-length twice, at 10:06 and 10:21. Do
> not resume the same context; a fresh session is the only replacement.
>
> Last known state, from the turn completed at 10:00, sixty minutes old
> at the 11:00 sweep: "Stack A landed; lane B is reviewing slice 2."
> Nothing since then is known to have been acted on.
>
> Missed prompts, verbatim:
>
> 1. "Gate stack C when the review returns."
> 2. "Also file the follow-up for the stale capture."
>
> One failed-queue entry, submission uncertain and not delivered as far
> as this seed proves: "Nightly captures arrived."
>
> The sweep row is failure-typed with its 20-minute grace elapsed, but
> the proof bundle lacks a recheck, so this decision is notify-only.
> Nothing below is authorised by the sweep; a person rechecks and decides.
> The profile carries the muse harness, so no --harness rides beside it.
> The pane is live and designated, so a plain stop is refused: the
> override below strands team delivery through this registry until the
> replacement is designated, which is why it is a person's call.
>
>     agentctl --registry /work/project/.agentctl status coordinator
>     agentctl --registry /work/project/.agentctl stop coordinator --force-coordinator
>     agentctl --registry /work/project/.agentctl start coordinator --cwd /work/project --profile coordinator
>     agentctl --registry /work/project/.agentctl coordinator set coordinator
>     agentctl --registry /work/project/.agentctl status coordinator
>
> Then send the replacement this brief and verify it is working before
> reporting. Not recovered: anything after 10:00 beyond the two prompts
> and the uncertain queue entry above — no review result, gate result,
> follow-up issue or capture state is known. If the replacement dies of
> context-length again, the next attempt uses claude, not muse.

### Notify-week measurement

The draft above passed a cold agent grade against seed and rubric; a
person still grades it before the week starts. The week runs the sweep
with a named monitor and no other change, and records per sweep: rows,
findings by verdict, notices sent, wakes, and for each wake a same-day
label — real death, real stall, false (working or approval-parked),
unproven, or duplicate of an episode notice. Success is stated before
the week, not after: no missed coordinator death the watcher could
see, no wake for a working agent, at most one wake per fingerprint per
six hours in the log as in code, and every false wake explained by a
named row field. A week with no findings proves cost only, not
detection; the scripted drill remains the detection evidence. The
report names sweep count, model turns woken, and each false wake, and
the owner sees it before any restart discussion. Unattended stays off.

### Why it did not heal, and the aggressive sequence

Live audit 2026-12-15: the sweep was running hourly in the installed
watcher, but no `--health-monitor` was configured, the notice fallback
named an absent agent, recheck was always missing, and no restart code
existed by design. Detection without a recipient or an effect cannot heal.

The sequence now is: deterministic transcript status and typed error in
every row; a first coordinator finding schedules a five-minute recheck,
and the same finding then completes the proof bundle. An emergency
recovery agent may act only on that rechecked row: smoke-probe candidate
models with `scripts/model_smoke.py` (one tiny sum, words in and out,
latency; catalogue presence alone is not servability), pick the first
working model in the tracked profile's order, write the handoff from the
transcript tail and queues, then turnover the coordinator under the same
name and mailbox and verify a completed turn before reporting. Two or
more failure-typed lanes with a healthy coordinator stay a coordinator
decision; a rechecked coordinator plus dead lanes is a team turnover,
coordinator first, lanes by turnover rather than en masse. Rate limits,
audit log and kill switch from the safeguards above still bind, and the
effect itself lands only with its disposable drill.
