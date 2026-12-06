---
title: 'agentctl-model-failure-idle: a model-failure turn end reads as working, and bare slash commands need a proven sender'
status: open
priority: 1
issue_type: bug
created_at: 2026-12-06T02:10:00.000000000+00:00
updated_at: 2026-12-06T02:10:00.000000000+00:00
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
