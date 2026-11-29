---
title: 'watch-api-error-ended-turn: watch-agents misses an agent whose last turn ended on an upstream API error and left it idle with no verdict'
status: open
priority: 1
issue_type: bug
assignee: cl-redlogs
labels:
- agentctl
- watch
- harness
created_at: 2026-11-28T19:05:00-05:00
updated_at: 2026-11-28T19:05:00-05:00
---

# Description

When a model provider refuses a request, the harness can end the turn on the error and leave the agent idle, with nothing on screen that the watch recognises. An example is a 429 saying the shared model capacity is temporarily exhausted upstream.

Today `watch-agents` raises API errors only from the screen. `stuck::classify` reads `API Error:` and `■` rows near the current turn, and the retry-banner check (`repeated_activity`) catches "retrying" rows. Once the error row has scrolled away, or the harness prints no retry banner, the agent is just idle without a DONE:/BLOCKED: verdict. That notice needs the agent to have had a message delivered and nothing pending, so an agent idle after an API error can go unreported.

On 2026-11-28 one consuming project's lane sat idle for about 9 h this way, and two lanes here lost about an hour each.

What each harness's transcript records:
- **Claude Code** ends such a turn with a synthetic assistant entry: `isApiErrorMessage: true`, `model: "<synthetic>"`, `error` (for example `rate_limit`), `apiErrorStatus` (for example 429) and `apiErrorIsTransient`. agentctl's Claude transcript reader keeps the record but ignores the flag; it even counts the entry as model output.
- **Codex**: no API-error record was found in this host's recent rollouts; the decoder keeps only `task_complete` among `event_msg` types. Whether Codex persists such errors at all is to be confirmed from its rollout schema.
- **Muse**: the run's `terminal` event is decoded as a turn end. Whether it carries the failure (an error or outcome field) is to be confirmed.

# Design

- **Transcript fact.** The harness adapters' transcript readers record, per agent, "the last turn ended on an API error": when it ended, the status code and the error kind, and whether the harness called it transient. Any later model output or a new prompt clears it.
  - Claude: the `isApiErrorMessage` entry. The entry no longer counts as model output.
  - Codex and Muse: their equivalents, if their transcripts record one. If not, they rely on the existing screen recognizers, and the harness support matrix says so.
- **Notice.** For an idle agent whose last turn ended that way, `watch-agents` raises a needs-attention notice with its own episode kind, deduplicated like the others: "API error (429 rate_limit) ended the turn N min ago; idle since …". It shows even when the screen shows no error and no verdict.
- **Optional bounded nudge.** One resume prompt after a configurable cool-off (default off; 10 min when on). It is sent at most once per error episode, never in a loop, and recorded in the watch state and the notice.
- Update `common/docs/agentctl/harness-support-matrix.md` in the same commit, with a row for API-error detection per harness.

# Acceptance Criteria

- A fixture Claude transcript whose last assistant entry has `isApiErrorMessage: true` makes the watch raise the new notice for an idle agent, with no error on the screen fixture.
- A later output or prompt in the fixture clears it.
- With the nudge on, exactly one resume prompt is sent per episode after the cool-off. A second pass sends nothing more.
- Codex and Muse: tests for whatever their transcripts record, or the matrix states the screen-only behaviour.
- No live model calls and no wall-clock budgets in the tests (owner rule 346).

# Notes

Filed 2026-11-28 at the lead coordinator's request (number pre-assigned).
Related: `stuck::classify` (screen recognizers for rate limit and capacity), the retry-banner check, #2510 (the watch units should be on current builds when this lands).
