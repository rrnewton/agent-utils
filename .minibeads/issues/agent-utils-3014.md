---
title: 'agentctl-notice-digest: batch finishes with watcher notices and skip an untyped tick'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- tick-hub
created_at: 2026-12-13T01:08:26+00:00
updated_at: 2026-12-13T03:30:49+00:00
closed_at: 2026-12-13T03:30:49+00:00
---

# Description

[spacecraft-preview] Owner request: a coordinator with many lanes is
spammed by its own automation. A code audit of `origin/main` found the
watcher already dedupes episodes and batches most of them, so this is
not a missing dedupe table. It is three exclusions.

First, a finish is excluded. In `rs/agentctl/src/agent_watch.rs`,
`open_batch` and `flush_notices` skip `EpisodeKind::ChildDone`, and
`flush_child_done` sends each finish as a message of its own, "not
batched with other kinds, held by the rate limit, or counted against
it". Defaults in `rs/agentctl/src/cli.rs` are a 60-second pass,
`--child-done-seconds 0`, `--idle-minutes 5`, and
`--min-notice-interval 300`, so routine non-finish traffic is about one
batch per recipient per five minutes, plus one prompt per lane per
turn, plus blocked bypasses. A blocked notice bypasses per agent, so
staggered prompts each flush the recipient's batch early.

Second, one finish commonly arrives twice. Coordinator guidance tells
a lane to message its coordinator with `agentctl send --queue-only`
and separately says a `DONE:` or `BLOCKED:` verdict reaches the
coordinator at once as `child-done`. `report_status_requests` can add
a third prompt: an open status-file request is paged per request, to
the designated coordinator rather than the lane's manager, and a
`went_idle` edge pages again in the pass that owes the episode notice.
Kind identity is also per kind. `classify` returns one kind per pass,
but idle memory is kept only for the same kind and finish memory
suppresses only `ChildDone`, so a verdict that stops being recognised
with no new turn can be noticed again as idle without a verdict.

Third, tick delivery knows nothing about the queue. `rs/tick-hub` only
prints lines; `skills/agent-utils-setup/templates/tick-hub/tick-deliver`
runs every 15 minutes, flushes cadence before delivery, sends the
whole output including healthy lines whenever one `ACTION:` fires, and
replaces an untyped blob under one supersede key with a 900-second
TTL. A superseded or expired message can lose a distinct action until
its next cadence, and a busy coordinator is handed a new blob each
timer run.

What already works and must stay: episode memory persisted per pass,
one owed notice per agent and kind, unsent notices withdrawn when a
condition ends, finish identity by verdict, turn, and turn end (#1226
watch-verdict-dedupe, #2995 agentctl-idle-warnings), highest idle level
only, derived message ids, routing to the nearest manager that can
act, and the durable queue. Side notices, meaning a delivery jam, a
held queue, owner requests stuck, a failed filing, and team health,
are once per episode or fingerprint with their own routing, TTL, and
owner alarm. They are not the bulk and stay direct.

Org shape is the other half and is #3015 agentctl-direct-report-cap.
Neither issue needs the other to land.

# Design

Put finishes in the existing per-recipient batch. No new service, no
new transport, and not the separate `agentctl inbox`, whose kinds and
adapters would lose episode routing, TTL, and urgent rank.

Defaults:

- `--min-notice-interval` defaults to 600 seconds, was 300. The first
  routine notice after a quiet period still goes in that pass; the
  interval spaces later digests. Zero means one batch per pass, which
  keeps the old latency without one prompt per lane. Existing units
  that pin 300 are not changed by a default, and the guide says so.
- Routine, digested: a `DONE:` finish, idle at threshold and at the
  4-hour and 12-hour levels, stall, tool-blocked, stream-silent,
  turn-queued, looping, over-expected, no-progress, background-wait,
  untimed-tool, auto-interrupt, and a status-file page.
- Urgent, bypassing the interval: an approval or guardrail blocked
  agent as today, a `BLOCKED:` verdict, a dead agent, and a red alert
  over 24 hours. An urgent notice flushes that recipient's pending
  routine lines in the same message and resets the interval, so
  urgency never leaves a second prompt beside it. A verdict is urgent
  by its marker, not by free text after it; a custom `--done-marker`
  set keeps `BLOCKED:` urgent only when that marker is in the set, and
  the guide states the rule for custom markers.
- A finish line keeps the verdict and, when the landing queue has a
  holder, who is next. Holds are marked released only once the digest
  carrying them is queued, exactly as `flush_child_done` does today,
  and a failed digest releases nothing. The read command appears once
  in the trailer, not per lane. Digest order is urgent first, then the
  order notices became due. TTL and red-alert expiry stay as
  `send_batch` has them, and a digest never supersedes another
  recipient's or another episode's notice (#1157
  automated-notice-ttl).
- Persisted watcher state stays readable by the previous build:
  optional defaulted fields only, pending finishes written by an older
  watcher join the next digest, and an in-flight batch keeps its id.
  The pass report keeps a row per finish, naming the digest it rode in
  or that it is waiting, so `--once` exit rules do not change quietly.

Dedupe the remaining routes:

- A status-file page for an agent with an episode notice due or pending
  in the same pass is one line on that agent in the digest, routed to
  the agent's manager. With no episode notice it is a routine digest
  line for that manager, not a page to the top. Repage cadence, the
  idle-edge floor, and one live copy per request stay.
- A finish and an idle-without-verdict episode for the same turn end
  notice once per escalation level, whichever kind is read later.
  Without a turn end, a notified finish suppresses the idle threshold
  until the agent is seen working or a new turn is proved. A
  model-provider error episode stays distinct, because it is new
  information, and standing still drops only idle without a verdict.
- Protocol in coordinator and setup guidance: where `watch-agents`
  runs, a lane sends no completion message. Its verdict, reply, and
  handoff are the report, and the idle episode is the backstop when no
  verdict is recognised. It still sends for a question, a blocker that
  needs a conversation, or when no watcher runs. Guidance also says to
  run one watcher, not `watch-agents` and `inbox watch` together.

Tick template, using seams that already exist:

- `tick-deliver` sends under a recorded `--message-id` and checks
  `agentctl receipt NAME ID` before anything else. While that message
  is pending, held, or in flight it exits 0 without running a flushed
  tick, so due work coalesces in cadence state instead of in the
  queue. A delivered, cancelled, or unknown receipt clears the record
  and the tick runs.
- It delivers `ACTION:`, `ERROR:`, `NO_RESULT:`, and `SKIPPED:` lines
  and stale or missing `HEALTH:` only, with each reminder's header.
  Healthy and note lines stay in the last-tick file.
- Timer stays 15 minutes, supersede key stays one per harness and
  recipient, TTL becomes 3600 seconds so one busy hour does not drop
  an action. Guidance gives each manager its own tick config and
  recipient, with the top coordinator keeping owner status.

Rejected: holding notices until the recipient is idle, which starves
finishes behind long turns and needs status no harness reports
uniformly; matching a lane's free-text report against a verdict; and
folding safety side notices into the digest, which would merge routing
and owner-alarm rules for traffic that is already once per incident.

Editions: `watch-agents` is Rust-only and the Python edition refuses it
in `py/agentctl/cli.py`. Tick-hub engine output does not change, only
the setup template and guidance, so no differential moves. The harness
support matrix watcher row changes in the same commit, because finish
latency and prompt shape are per-harness visible behaviour.

# Acceptance Criteria

- Fake-clock tests: many `DONE:` finishes and routine episodes for one
  recipient inside the interval arrive as one digest, one line each,
  with verdicts and landing holders; a second recipient gets its own.
- The first routine notice after quiet goes in that pass, a finish
  just after a digest waits under the interval, and interval zero
  batches per pass with no per-lane prompt.
- Blocked, `BLOCKED:`, dead, and red notices bypass the interval, carry
  pending routine lines in the same message, and reset it; safety side
  notices are unchanged.
- A failed digest releases no landing hold and loses no notice; a
  retry under the derived id is not delivered twice; pending state
  written by the previous build digests without repeating a finish.
- One turn read first as a finish and later as idle without a verdict
  notices once per escalation level, with and without a turn end, and
  a model-error episode still notices.
- A status request and an episode for one agent in one pass are one
  prompt to that agent's manager, and repage still keeps one live copy.
- Tick template tests or a scripted fixture: a pending receipt skips
  without flushing cadence, a delivered receipt runs the due work once,
  healthy lines are not sent, and TTL and supersede key are as designed.
- Help, user guide, coordinator and setup guidance, and the harness
  support matrix state the digest, urgent list, defaults, pinned-unit
  upgrade note, and no-completion-send protocol in the same commit.

# Notes

[spacecraft-preview] Filed from a read-only code audit requested by the
owner, with #3015 agentctl-direct-report-cap. No live registry or queue
was sampled, so source shares in practice are unverified and the 600
second default is one setting, not a measurement. A team that lands on
finish latency can keep 300 and still get one prompt per interval.

Unverified in the audit: how often a verdict stops being recognised
with no new turn, and how many live units pin the old interval. Both
are named above rather than assumed.

## Resolution

[spacecraft-preview] Delivered by the #3014 agentctl-notice-digest stack.
Finishes and status-file requests ride one per-recipient digest at the
600-second default, urgent notices bypass with the pending routine lines,
one turn notices once per escalation level, and the tick template spends
no cadence while its last tick waits.

Review fixes are part of the delivery, not remains. A digest batch, its
notices, and its derived ID are persisted before the send, and a state
that cannot be written sends no digest, so a crash after queueing retries
that batch instead of folding it into a new digest. An urgent notice
bypasses the routine unconfirmed-batch cap and carries due or
retry-waiting failed lines proved not to have reached the queue; a batch
already queued keeps its own ID and is not repeated. Work seen after an
end-less finish ends its suppression even when a transcript exists, with
only the exact same turn end, or the same turn stamp for a finish,
proving a flicker. The tick design above is
corrected in one respect: an unknown receipt, or a failed one not proved
to have reached the pane, resends the recorded message under its
recorded id instead of clearing the record and flushing cadence already
spent.

Focused evidence, with compiler wrappers unset: `agent_watch` plus the
CLI interval test 239 passed, tick template 13 passed, and clippy
`agentctl --lib --tests -D warnings`, `cargo fmt --check`, and strict
mypy on the tick test clean. Broad validation was not run, so the landing
gate remains unverified.

[spacecraft-preview] Review of the assembled stack closed the stamp half of
that claim with both reproduced probes as tests. A turn stamp is now read
from the current transcript or headless view only: remembered transcript
progress is never a stamp, so an end-less finish, work with an empty
transcript, and a different finish with no current stamp notices the second
finish, with or without the working pass. The same current stamp for the
notified finish clears the seen-working mark, as the exact end already did,
so that flicker is retained when the verdict stops being recognised and the
idle threshold owes no second notice. Focused evidence, compiler wrappers
unset: Rust `agent_watch` 240 and `direct_report` 25 passed, Python direct
reports, tick delivery, and lock order 67 passed, and clippy, fmt, and
strict mypy on the touched Python clean. Broad validation still was not run,
so the landing gate remains unverified.
