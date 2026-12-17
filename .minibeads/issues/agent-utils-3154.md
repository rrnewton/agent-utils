---
title: 'headless-muse-workspace-roots: give serve sessions their workspace'
status: open
priority: 0
issue_type: bug
assignee: mu-deliveryfix
created_at: 2026-12-17T09:26:51.328121394+00:00
updated_at: 2026-12-17T17:58:29.000000000+00:00
---

# Description

[galaxy mu-deliveryfix] A fresh headless Muse lane on Muse 1.5.1 opened with only write_todos active. The wrapper ignored hello_lines cwd and sent no workspaceRoots on session/start or turn/start; the serve process directory does not give the session a workspace, and the session result said workspaceRoot null. A matched live MSP probe with workspaceRoots returned the directory and its journal listed the full workspace tool set. Send canonical roots on start and every turn (resume cannot carry them; whether a turn repairs an old session was claimed here and never proved, and the notes below say what the one live try actually drew), and refuse a fresh serve session that still reports no workspace instead of calling it ready. The adapter still says TESTED_VERSION 1.4.23 and logs a mismatch on 1.5.1 while carrying on; re-pinning the schema needs its own audit. Slots remain unsupported for headless agents, and no headless launch profile exists on the reporting team, so this fix alone does not make slot lanes movable.

# Notes

[galaxy mu-headlessproof, 2026-12-17] The roots landed and deployed, and the resumed lane still took no turn. The wrapper turned every `-32030 commandRejected` into a bare cancellation, discarded the error, and offered the same input again two seconds later: 93 refusals in about three minutes, no cap, no backoff, nothing filed, and the serve-side reason no longer exists anywhere. `lifecycle.harness` had `tools: 0` and no workspace field beside it, so the log couldn't even say the lane had none. That stands as this issue's second failure mode rather than a new one, and it blocks any claim about the workspace either way.

The fix keeps the harness's own words. The Muse adapter reads the exported schema's error object, resolves retryability from the wire's flag before the MSP error table, and bounds every harness-supplied string at ingestion. The wrapper records `input.refused` with the typed error, stamps the queue item, counts refusals per item, rests delivery 2 s and then 8 s for a refusal that can succeed later, and files the third refusal or any non-retryable one in `failed/` under a new `harness_refused` outcome. Filing is the alarm, since doctor reports a quarantined input on a running lane and the watcher tells its sender. The receipt carries the refusal too, and `lifecycle.harness` records the reported workspace, explicitly null when there was none.

What's proved and what isn't matters here. Hermetic tests cover the non-retryable filing, backpressure that clears, per-item budgets in a combined input, a tombstone racing the refusal, and the tail and receipt. The disposable drill now knows how to ask the live question: its fresh and resumed legs each require a shell call whose output names the throwaway directory and an unprompted sentinel, one delivery attempt, a successful completion, and one `turn_submit` in Muse's journal, all under a watchdog that stops at a filed refusal, three refusals, or 30 seconds without `input.started`. Neither leg has run, so the fresh case rests on the matched MSP probe and the resumed case rests on nothing yet. Repairing a session opened before roots travelled is out of the drill on purpose, because a pre-fix session has no workspace and no history worth the risk of keeping. Run the drill gate-free with a built binary, an empty root outside the host temp directory, a model known live, and the owner away from this host's Muse; close this issue only when both legs pass.

Closing this doesn't move a slot lane to headless. Slots still refuse headless mode, no headless launch profile stands on the reporting team, and nothing carries a slot's cgroup, environment or wrapper unit across.
