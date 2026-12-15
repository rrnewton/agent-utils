# Cross-harness in-place switch (#3090 agentctl-harness-switch-in-place)

[spacecraft-preview]

## What restart already proves

`restart_stopping` exits at an idle boundary, journals planned, exiting,
and exited, then revives with pane reuse. Revive creates a new generation,
carries queued prompts under their own IDs, archives the old generation,
and the restart re-pins, restores the Herdr name, transfers the slot, and
queues a re-arm notice. That machinery, not stop plus start, is the base.

Chat needs no binding rewrite when the name survives. The bridge target is
`agent_name`, and thread bindings match by name or by current and former
generation tokens. The catch is `succeed`: it keeps a former token only
when an edge or designation references it. A switch must force former-token
succession, because chat bindings live outside the registry.

## Contract

| Thing | Switch result |
|---|---|
| Name, pane, tab | Same; pane reuse is required, never a fresh tab |
| Queue, slot, edges | Carried and transferred as restart does |
| Chat channel and threads | Same name, former token retained |
| Token | New generation; old token in `former_tokens` |
| Conversation | Fresh, with a handoff brief |
| Background work | Does not survive; named in re-arm notice |

The native conversation cannot move. Muse chooses a session ID, Muse
mints its own, and neither can resume the other's transcript. The brief
names the old harness, session, slot, queue, and where the transcript is,
without claiming context carried over.

## Apply design

1. Preflight while the old harness runs: exact token, local interactive
   pane, target profile, Muse and Claude only, launch plan for a fresh
   target session in the recorded pane, slot and queue readable, no pending
   revive, rename, or move.
2. Write the restart journal with target profile, fresh session where the
   target accepts one, old harness and session, and handoff digest before
   exit. Older builds ignore additive keys, but must refuse a switch journal
   rather than revive the old harness; that fence needs its own test.
3. Exit through `exit_to_shell_stopping`, prove the process gone, then
   rewrite only launch identity: harness, profile, model, effort,
   environment names, arguments, launch spec without a native session, and
   a fresh-revive marker. Clear model and argument overrides, resolved
   model, goal session, and every old session selector together.
4. Revive in the recorded pane, force former-token succession, verify the
   target harness and pane, transfer the slot, restore the name, drain the
   carried queue, and queue the handoff and re-arm notice.
5. Any failure after exit leaves the journal and shell. Rerunning the same
   switch finishes it; a different target refuses.

## Codex limits

Codex has no `fresh_arguments`, so agentctl cannot choose its fresh
conversation or prove the candidate by that ID. It needs observed-session
capture at anchor, duplicate-session refusal, and a real disposable smoke
before either direction opens. Headless, cloud, tmux, relay, and foreign
panes stay refused in the first apply slice.

## This slice

`restart NAME --switch-profile PROFILE --dry-run --expected-token TOKEN`
plans Muse to Claude or Claude to Muse and changes nothing. Apply now uses that journal and rewrite. A real disposable pane reached Claude's trust dialog in the same pane; the journal stayed for resume.
