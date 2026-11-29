---
title: 'watch-api-error-resume-nudge: a guarded one-shot resume nudge for an agent whose turn ended on a transient API error that is no longer on screen'
status: open
priority: 2
issue_type: feature
assignee: unassigned
labels:
- agentctl
- watch
- harness
created_at: 2026-11-28T19:26:00-05:00
updated_at: 2026-11-29T00:21:00-05:00
---

# Description

#2523 (landed 2b2f4478) made `watch-agents` raise an idle agent whose last turn ended on a model-provider error, read from its transcript, as the new `api-error` episode, even when the error has scrolled off the screen. #2523's design also proposed an optional bounded resume nudge; it was deliberately NOT added.

Why it was left out: the existing opt-in transient recovery (`recover_transient` in `rs/agentctl/src/agent_watch.rs`) re-reads the screen and refuses unless the screen classifier (`stuck::classify`) shows the same cause. For a transcript-only error the screen shows nothing, so recovery would refuse, and `recover_due` would leave that agent's receipt "uncertain", blocking later recovery until an operator clears it. #2523 therefore keeps transcript-only errors as `api-error` notices and leaves recovery untouched.

The motivating case (2026-11-28): a 429 "shared model capacity ... temporarily exhausted upstream" ended a consumer lane's turn at about 9:00 AM ET; nothing woke it for about 9 h. Two lanes here lost about an hour each the same way. The notice now reports such an agent; nothing yet resumes it.

# Design

- A separate path for the `api-error` episode, with its own receipt kind, not routed through `recover_transient`.
- Preconditions, all checked at send time: the agent is idle; its transcript's last turn still ends on an API error that the harness marked transient (or a configured set of statuses such as 429 and 5xx); no prompt or model output since the error; the episode's cool-off has passed (configurable, off by default; 10 min when on, as #2523 proposed).
- At most ONE nudge per error episode, never a loop: the receipt records the episode, the time and the outcome, and a second pass sends nothing. A new error after the nudge starts a new episode (with its own cool-off), and the notice says how many nudges the agent has had.
- The nudge text is a short resume prompt that names the error and its time.
- Harnesses: Claude Code and Muse record the error in their transcripts (#2523); Codex does not, so the nudge does not apply to it (screen recognizers only). Update `common/docs/agentctl/harness-support-matrix.md` in the same commit.
- Persisted values (a new receipt kind in the watch state) follow the reader-skew rule: tell the consumer before landing, and an older watcher must fall back safely.

# Acceptance Criteria

- Fixture tests, no live model calls and no wall-clock budgets (owner rule 346): with the option on, an idle Claude-transcript fixture ending on a transient API error gets exactly one resume prompt after the cool-off, and a second pass sends nothing.
- A non-transient error, a later prompt or output, a busy agent, or the option off: no nudge.
- A failed delivery records its own receipt and never blocks the existing screen-cause recovery (no "uncertain" receipt in `recover_transient`'s state).
- The harness support matrix states which harnesses get the nudge.

# Notes

Follow-up of #2523's design note, allocated by the lead coordinator on 2026-11-28; unassigned. Related: #2523 (api-error episode), #2533 (an off-path flake in #2523's gate), `stuck::classify` and the retry-banner check.
