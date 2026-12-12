---
title: 'agentctl-model-failure-idle: a model-failure turn end reads as working, and bare slash commands need a proven sender'
status: closed
priority: 1
issue_type: bug
created_at: 2026-12-06T02:10:00.000000000+00:00
updated_at: 2026-12-12T05:46:59.000000000+00:00
---

# Description

On 2026-12-05, Muse lanes whose pinned model was withdrawn ended their turns on a model failure (`model … does not exist or you lack access`) and sat at an idle input prompt, while `agentctl status` kept reporting `agent_status` `working`. A recorded `set-model` override therefore never applied: `agentctl restart --when-idle` waited out its timeout and refused without exiting anything, and restart has no force option. About twenty lanes were stuck this way.

Two separate idle gates cause it. The verified Muse pane status counts a headerless idle frame (the versioned header scrolled away, the normal state of a long session) only while Herdr itself reports the pane idle or done, and Herdr keeps reporting `working` after this turn end, so status falls through to `working`. Restart repeats the mistake independently: its idle test asks the raw Herdr client instead of the verified status. The screen itself is idle-shaped in both cases (empty editor, no running-turn row, one footer), and the pane process is pinned and verified around the status screen read, so the proof exists and is not used.

Background work is not the cause. A terminals panel below the editor does not hold status idle, and the watcher does not count a `watching` monitor row as background work at all. But a restart kills live background items, possibly without naming them, so restart must capture and name them before it exits a pane that has them.

Status model reporting is stale in the same incident: lanes moved to the replacement model, by an in-session `/model` or by restart, keep reporting the withdrawn model as `effective_model` and `resolved_model`, because the resolved model is captured once at launch and never refreshed, and the transcript model readers return the first model a session named.

Separately, `agentctl send` delivers a one-line slash command bare, inferred from the text alone, for any sender, while a trailing newline from `--file` defeats the exemption and wraps the command in a sender header. A harness command should run only when a positively proven sender asks for it explicitly.

# Design

Four commits, in this order, each with its Python mirror and event-based fixture tests (recorded screens and journal events, no wall-clock verdicts, no live panes):

- Commit 1 (P1a+P1b): the verified Muse screen proof decides idle and staged — a pinned-process idle composer reads idle whatever Herdr reports, and a composer with a draft and no running turn reads staged; screens with no composer frame stay `working`, fail-closed. Restart's idle test uses the verified pane status instead of the raw Herdr report, keeps the empty-queue condition and the twice-idle recheck, and names the observed status in refusals. No `--force`: the provable case is fixed by the proof, and unprovable screens stay refused with the blocker named.
- Commit 2 (P1c): background panel reads count `watching` monitor rows as well as `running` shell rows. Restart captures live panel items before `/exit`, refuses naming them unless `--stop-background-tasks` confirms them stale, and with the flag records the stopped items in the restart report and the re-arm notice.
- Commit 3 (P1d): a recorded model override is visibly applied at relaunch (status `effective_args` carries it, relaunch clears the stale resolved model before capture), and status reads the harness's latest model from its journal tail at probe time — the last per-run model configuration for Muse, the last assistant model for Claude Code, the last turn-context model for Codex — stamp-cached, with the stored fields as fallback and no record write on a probe. Launch-time capture is unchanged. A failed run also records its HTTP status (correlated from the task status record by run id) and retryable flag on the turn error.
- Commit 4 (P2): stamping always opens with the sender header; text shape never suppresses it. `send --raw-slash` delivers one trimmed slash line bare only with positive sender proof: the owner console proof, or a coordinator proved by registry identity (designated coordinator, coordinator tier, or manager of the target, by process ancestry — never the environment alone, never the text). Provenance is recorded on the queue document. Delivery is idle-gated and proved by the harness's answer, generalizing the goal-command proof. Internal raw flows (`agentctl goal`, `compact`, restart's `/exit`, owner raw chat messages, the console's local `/model`) do not pass through stamping and are unchanged.

Reader skew: no new persisted record fields. Queue documents gain only additive keys older drains preserve and ignore; status values and field names are the existing ones.

# Acceptance Criteria

- A headerless Muse screen shaped like the incident (model-failure row, empty editor, background panel with a watching monitor, one footer) with Herdr reporting `working` reads `idle` in status, with `herdr_agent_status` `working` and the disagreement flagged. The same screen with a running-turn row reads `working`; with a draft it reads `staged`.
- A journal fixture of the failed turn (model request, task stream failure with HTTP status, run terminal `failed`) yields a turn error carrying the status and retryable flag, clears the open request, and is cleared by the next accepted prompt; the watcher raises the model-error finding on the truncated window.
- `restart --when-idle` on such a pane exits and relaunches in the same pane; a running turn or a non-empty queue still refuses, and the refusal names the observed status.
- Restart with live background items and no flag refuses before `/exit`, naming each item and the flag, with nothing exited; with the flag it restarts and the report and re-arm notice name the stopped items. A watching monitor counts as a live item.
- After `set-model`, status `effective_args` carries the override; after restart the launched arguments and `effective_model` name the override. A lane switched by an in-session `/model` reports the journal's latest model as `effective_model` on the next status read, in both single status and list, with stored fields as fallback when the journal cannot be read.
- `send` of slash-shaped text without `--raw-slash` delivers an attributed prompt whose text is the slash line. `--raw-slash` from an unproved sender refuses and queues nothing; from a proved coordinator or the owner console it queues the bare line with provenance recorded and delivers it at idle with a harness-answer proof; a command that proves nothing is filed possibly-submitted and never typed twice. `agentctl goal`, `compact`, console `/model`, and owner raw chat messages behave as before.
- Older agentctl builds read every file this change writes unchanged in meaning: no new record fields, additive queue keys only.

# Notes

P1/P2. The release note for the send change says plainly: a message starting with / is now delivered as text unless sent with --raw-slash by a proven sender. The two defects were separated by a read-only investigation on 2026-12-05: the background panel does not hold agentctl's idle verdicts, and Herdr's own reason for staying at `working` sits outside this repository, so the fix makes agentctl's verified screen proof authoritative instead of depending on that report. Fixtures derived from the incident are fully synthetic (structure and field names only).

P1c delivered (commit 2). Muse's
panel is read as named items, shells apart from monitors: the Rust watcher
counts a `watching` monitor as background work under the stall rule and puts
only `running` shells through the process-tree check, so a monitor inside the
harness is never accused as a phantom shell (beside a counted shell with no
process, only the shell is flagged). Restart in both editions captures the
live panel on the screen it already reads right before `/exit` and refuses
naming each item and `--stop-background-tasks`, with nothing exited; with the
flag the report's `stopped_background_items` and the re-arm notice name them,
and the Rust restart journal carries the same additive key (an older build
reads phase and name and ignores it) so an interrupted-then-resumed restart
still reports what its exit stopped. A collapsed `+N` panel row is never
counted as proved live work, since its states are not shown, but restart names
it as unnamed rather than dropping it silently. Claude Code's screen counts
shells and agents without naming them, so its exit dialog stays the gate there
and no names are invented; Codex and agy draw no known panel. The watcher is
Rust-only, so Python mirrors the panel reader and restart capture only.
`restart --team` passes no stale confirmation (such a lane fails by name) and
the gentle shutdown, which has no flag, is unchanged. No new record fields.
Cold review: the recorded stateless sub-agent row is live non-shell work and
an unrecognised non-finished row fails restart closed (state read from the
right, before the duration, finished rows excluded); a failed pre-`/exit`
screen read refuses; the Rust journal holds the capture at `exiting` before
`/exit` (rerun re-captures a live harness, resumes a gone one, and finishes
its own interrupted revive), and the flag's consent is the items at exit.

P1d delivered in this change (the issue stays open for P2). A probed interactive Claude Code, Codex or Muse status or list row reports the stamp-cached transcript tail's latest model — Muse's last per-run `run.model.configured`, Claude Code's last non-sidechain, non-synthetic assistant model, Codex's last turn-context model — as both `resolved_model` and `effective_model`, in the row only: no record write, and `model_source` still names the declared model's source (`override`/`profile`/`none`), so no field changes meaning. The stored fields are the fallback when the transcript cannot be read, its bounded tail names no model, the probe timed out or was skipped, and for cloud, headless, agy and unknown agents. Launch-time first-model capture is unchanged. A recorded model override is in status `effective_args` (launch values redacted without `--show-argv`) and in the relaunch vector in both editions — the Python revive replay dropped it before — and the relaunch candidate clears the stale resolved model before capture; the Rust child-first restart does the same. A failed Muse run's turn error carries the HTTP status correlated by run id from its task status record's external-attempt facet (the synthetic incident fixture's exact shape), else a status its reason names, plus the terminal's `failure_retryable` as the transient flag; the watcher names the status on a truncated window. Residuals: a tail with no model record (a very long turn, or a switch the harness has not yet recorded for a run) reports the stored fields, and a resumed transcript's head can recapture the opening model into that stored fallback at launch, which a probed row's latest model then wins over whenever the tail names one.

P2 delivered in this change, closing the issue (P1a+P1b landed earlier as the
headerless-idle status and restart commits; P1c and P1d are noted above).
Stamping always opens with the sender header in both editions: slash-shaped
text, `--file` trailing newline included, is attributed ordinary text, so a
cloud `/goal` send is no longer interpreted either. The Rust edition's
`send --raw-slash` delivers one trimmed, control-free slash line bare only
for a positively proved sender — the designated coordinator, a manager of
the target at any depth, or an agent with at least one live direct report,
proved by process ancestry or the host relay against one registry snapshot
(ambiguous, stale, reused-token and stopped callers refuse), or the owner
console, consulted only when no registered caller can be proved, so a proved
worker never falls through to the owner. The environment and the text prove
nobody. Every target is authorized before any copy is queued; provenance
(sender, proof, a proved agent's generation token) rides additively as
`raw_slash` in `inbox.v2/`, and a malformed or possibly-typed raw-slash
document is filed, never typed. Delivery is idle-gated, proved by a new
harness answer row counted with multiplicity (`/goal` with an argument keeps
the goal flow, replacement picker included; the drain's `--working-timeout`
bounds the other commands), and a command that proves nothing is filed
possibly-submitted and never retyped, withdrawn, countermanded or
transcript-reclassified. Internal `goal`, `compact`, restart `/exit`, owner
raw chat and console `/model` flows are unchanged. Python mirrors the
always-stamp rule but refuses `--raw-slash` by name (exit 2, before relay,
migration or queueing, so a relay frame can never drop the flag silently) and
refuses to drain `inbox.v2/` or a `raw_slash` document: it has no
owner-console proof, no slash answer-row proof and no `inbox.v2` drain, and a
second, weaker proof would be worse than the refusal. No new record fields.
Residuals: the answer-row proof is glyph-shaped, so an unrelated new harness
answer row printed during the wait can prove a command that did nothing (a
false positive, never a retype); a command that legitimately prints no
answer row, or opens a picker, ends possibly-submitted rather than delivered;
an older Rust drainer that knows `inbox.v2/` preserves and ignores the
additive `raw_slash` key (queue documents are maps) and types the command
under its old semantics without the answer proof, while older Python never
types `inbox.v2/` at all; record tokens are generation ids, not secrets, so
the proof identifies a registered generation against a same-uid registry
whose writers are already trusted; and agy, unknown-harness, headless, cloud
and root-slot-relay targets are refused before queueing, since no answer-row
proof exists there. Cold review then closed the paths that were
weaker than that account: local ancestry, the relay's proof-pipe holders
and the raw-slash snapshot take the one nearest-pin ambiguity check (two
distinct generations pinning one harness prove nobody, holders naming two
generations refuse, and a second pin appearing after relay capture refuses
in the snapshot); the snapshot refuses an unreadable record instead of
dropping it; each copy is authorized inside its target's delivery lock,
owner-console proof included, so a target replaced or stopped or a standing
revoked during the lock wait is judged as it stands; and a pending command
flagged `possibly_submitted` with no typing stamp beside it is filed, never
typed or expired as untyped. Further residuals: live is the record's
lifecycle (`running` or `starting`), not a process liveness probe, so a
record whose harness died unnoticed still counts as a direct report;
authorization is at enqueue only — a queued command is not reauthorized when
a drain types it, and beside the target, whose lifecycle the delivery lock
holds, the other records are a snapshot rather than a registry-wide lock;
the relay's `/proc` reads (pipe holders, ancestry, cgroup) are not one atomic
snapshot, so generation checks and the re-assertion under the delivery lock
bound the exit-and-reuse race rather than removing it; and the owner
console's terminal proof is the real gate while its recorded name is only
attribution — `$USER` when clean, else the uid — which a shell at that
terminal can set as it likes.
