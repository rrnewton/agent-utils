---
title: 'wrkviz-model-token-usage: keep per-turn model and token counts at ingest and report them counts-only'
status: open
priority: 2
issue_type: feature
assignee: mu-vizusage
labels:
- wrkviz
created_at: 2026-12-01T12:45:00-05:00
updated_at: 2026-12-01T12:45:00-05:00
---

# Description

Standing model-usage footnote in weekly reports: each model's share of tokens for the week and for the project to date, per host. wrkviz cannot produce it today because ingest drops token counts. Codex per-turn `token_count` records are dropped (the `token-count` rule in the losslessness inventory, py and rs editions), Claude's `message.usage` is stripped during de-duplication (the streaming-fields exclusion in the Claude importer) and never read into the model, and the Muse importer has no token handling at all. No subcommand outputs counts by model or token type. agent-usage is not a substitute: it is host-wide, keeps about 25 hours, has no Muse source and no per-model split.

# Design

- At ingest, keep each turn's model id and its token counters by named field (input, output, cache read, cache creation) for Claude, Codex and Muse wherever the transcript carries them, in both the Python and Rust editions. Codex sums each turn's per-call usage rows (rows whose cumulative total is unchanged are rate-limit-only repeats and are skipped; the cumulative total itself is never summed). Claude takes usage from the final (stop-reason-bearing) copy when de-duplication sees partial and final copies of one record, or the last copy when none bears a stop reason. A turn's counters sum all its model calls and are attributed to the last model seen in the turn (a mid-turn model change is not split out).
- Normalize before storing (coordinator decisions, 2026-12-01, from real-log shapes checked into scratch only): Codex's cached-input counter is a subset of its input count and its cache-write counter is inside input too (cached + write <= input in every real row), so Codex stores input = input - cached - cache_write, cache_read = cached, cache_creation = cache_write. Claude's cache counters are separate from input, so Claude stores the four as they come. Muse carries per-step usage on its model-completed run events (input inclusive like Codex, with a duplicate cached counter equal to cache read): populate from it, store cache read once, and normalize input the same way. Reasoning stays inside output everywhere (a subset in every real row) and is never added again. Each source's mapping is pinned by a synthetic-fixture test per source.
- Report totals after normalization: total = input + output + cache_read + cache_creation (tokens processed, comparable across models; shares use this), plus an uncached column (input + output) so heavy caching stays visible. Both are named in the output header.
- A source without counters is reported as a named gap, never as zero: the stored turn carries no usage object, and the query names the gap (for example a Muse source with no usage fields, a Codex turn with no token-count row, or an archive ingested before this change).
- Stored counters are emitted only when present (no schema-version bump), so archives written before this change stay byte-identical until re-ingested; re-ingest re-parses from the retained source snapshots. Old archives report `pre-usage-archive`. The losslessness `token-count` rule flips from dropped to partial once ingest holds the counters (the same rows' rate-limit state remains unheld, so snapshots stay blocked from deletion on that rule).
- A counts-only query, `wrkviz query usage --by team,model,day --since D --until D`, prints only counts and coverage (sessions read, turns with and without usage fields, named gaps) and never transcript content. It runs per host against that host's archive, so each host gives its own table and the tables add up.

# Acceptance Criteria

- Ingest keeps each turn's model id and named token counters (input, output, cache read, cache creation) for Claude, Codex and Muse wherever the transcript carries them; a source without them is reported as a named gap, never as zero. Tests use synthetic or sanitized fixtures only.
- `wrkviz query usage --by team,model,day --since D --until D` prints only counts and coverage (sessions read, sessions without usage fields) and never transcript content; a test proves fixture transcript strings do not appear in the output.
- The query runs per host against the local archive, so each host gives its own table and the tables add up; an archive ingested before this change reports its turns under a named gap until re-ingested, not as zero.
- The losslessness inventory (both editions) no longer declares the Codex token-count rows dropped once ingest keeps them.

# Notes

Owner ask via the lead coordinator (weekly-report footnote: per-model token share for the week and project to date). Pre-assigned to mu-vizusage. Step 0 is a read-only design note to the coordinator; code starts after the coordinator's OK. Real transcripts may be read only to learn field shapes and only into lane scratch; nothing from them is committed.

Resume/replay shape (2026-12-04, counted in place from real Codex rollouts, tallies only): of 716 rollout files carrying `token_count` rows (465 of them forked), cumulative `total_token_usage` never decreases and never replays an earlier value inside one file. Restarts therefore arrive across files, and for a configured root thread ingest refuses a second rollout outright, so a same-root restart is exercised in-file by the resume fixture (restart, then a replayed earlier total, which counts again — only an unchanged total is skipped). Whether a resumed non-root thread file re-emits earlier `token_count` rows is not yet tallied; if it does, those rows are double-counted under the same rule (counted once in the original file, once in the resume). #3013 wrkviz-codex-crossfile-usage should tally same-thread cross-file totals in place; if replays exist, dedupe on cumulative totals across a thread's files.

Editions (2026-12-12): ingest counters, the losslessness flip and `query usage` are in both the Python and Rust editions, and the Rust differentials hold them to byte-identical query output and help text, so neither edition is the reference copy a reader may assume is ahead. Coverage names sessions as well as turns: `sessions_without_usage` counts a session only when none of its turns in the queried window carries counters, while `turns_without_usage` still counts every counter-less turn, so a mixed session raises the turn count alone. The field appears in the JSON/JSONL coverage object and in the text and Markdown coverage blocks of both editions.
