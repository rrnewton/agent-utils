---
title: 'wrkviz-codex-crossfile-usage: tally and dedupe replayed token-count rows across a thread''s rollout files'
status: open
priority: 2
issue_type: bug
labels:
- wrkviz
created_at: 2026-12-12T07:24:00-08:00
updated_at: 2026-12-12T07:24:00-08:00
---

# Description

Follow-up to #2684 wrkviz-model-token-usage, whose notes record this as
not yet tallied. Codex ingest sums each `token_count` row's
`last_token_usage`, skipping only a row whose cumulative
`total_token_usage` equals the previous row seen for that thread (the
rate-limit-only repeat). That previous-total state does carry across a
thread's rollout files within one ingest, but it remembers one total,
not the totals already counted: if a resumed non-root thread file
re-emits earlier rows (say cumulative 1200, then 1750, after the
original file already ended at 1750), neither replayed row equals its
predecessor, so both count a second time and `wrkviz query usage`
overstates that thread. A configured root cannot hit this, because
ingest refuses a second rollout for it outright.

What is known (counted in place from real Codex rollouts on
2026-12-04, tallies only, recorded in #2684
wrkviz-model-token-usage): of 716 rollout files carrying
`token_count` rows (465 of them forked), cumulative
`total_token_usage` never decreases and never replays an earlier
value inside one file. Restarts therefore arrive across files.
Whether a resumed non-root thread file re-emits earlier
`token_count` rows is still untallied, so the double-count is a
possibility to settle, not an observed one.

# Design

- First tally, in place and counts only, same-thread cumulative
  totals across that thread's rollout files on a real host: how many
  threads have more than one file carrying `token_count` rows, and
  whether any cumulative total seen in an earlier file reappears in a
  later one. Nothing from real transcripts beyond those tallies is
  committed.
- If no replay exists, close this issue with the tally as the
  evidence and keep the current rule, including the in-file resume
  fixture in #2684 wrkviz-model-token-usage that pins a replayed
  earlier total counting again.
- If replays exist, dedupe on cumulative totals across a thread's
  files instead of remembering only the previous total, and say
  explicitly what a genuinely restarted counter (a new sequence that
  reuses an old total for different calls) does under the new rule,
  since totals alone cannot tell that apart from a replay.
- Editions: the Python and Rust editions carry the same rule in
  `py/wrkviz/codex.py` and `rs/wrkviz/src/codex.rs`
  (`session_totals` in both), so any change lands in both editions in
  the same commit, with the Codex ingest differential extended to the
  cross-file shape rather than one edition being fixed alone.

# Acceptance Criteria

- A counts-only tally of same-thread cross-file cumulative totals is
  recorded here, settling whether resumed non-root files re-emit
  earlier `token_count` rows.
- If replays exist: a synthetic two-file fixture for one non-root
  thread, the second file replaying earlier rows before new calls,
  counts each call once in both editions, and the ingest
  differential covers it.
- If no replays exist: this issue closes on the tally, with no code
  change and the current previous-total rule left as #2684
  wrkviz-model-token-usage pinned it.

# Notes

[muse spacecraft-preview] Filed from #2684 wrkviz-model-token-usage
while adding its sessions-without-usage coverage, so that issue's
"a follow-up (to be filed)" has a number before it lands.
