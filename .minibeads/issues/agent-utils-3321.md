---
title: 'headless-reply-capture: an answer written before delivery is confirmed is discarded, and the emoji never comes'
status: open
priority: 0
issue_type: bug
labels:
- agentctl
- chat
created_at: 2026-12-17T22:41:08.992936191+00:00
updated_at: 2026-12-17T22:41:08.992936191+00:00
---

# Description

[galaxy_preview_int] A bound headless agent answered in under three seconds on 2026-12-17, and the owner saw nothing: no reply in the thread, and no delivery emoji either. The reader wasn't stalled and nothing was paced or dropped by the provider. Capture discarded a real answer on a timestamp, and the receipt check didn't recognise the proof a headless wrapper writes. Both bugs live in the same bound-headless path, so they share this issue.

## The answer capture threw away

All times UTC, from the bridge's request record and the agent's event log.

- 22:31:05.523: the owner sent the message. The bridge admitted it 0.987s later and started delivery at +1.211s.
- 22:31:06.759: the headless wrapper queued the input, and turn 6 started 73ms after that.
- 22:31:08.270: the agent wrote its ACK between the marker lines, 2.747s after the owner sent the message. The turn completed at +4.412s.
- 22:31:16.992: the bridge recorded `delivered_at`, 8.722 seconds after the answer already existed.

`answerable_since` returned `delivered_at` for a delivered request, and `merge_transcript_blocks` drops any transcript block written before that moment. The principle is sound, because an agent can't answer an ID it hasn't seen, but confirmation is the wrong moment to judge it against. A headless wrapper can finish a whole short turn before the submit call returns. The previous message in the same thread survived only because its text landed 1.121 seconds after `delivered_at`, and a discarded candidate isn't counted as a capture miss, so health showed the reader running with nothing wrong.

The printed `chat reply` command recovered that ACK once, with no restart and no duplicate, because the request held zero replies and nothing had been withheld.

## The emoji that never came

`receipt_when_started` is a property of the whole bridge state, decided from the target. This bridge's target is a TUI, so it's false, and a bound headless agent falls back to `verified_submission`. That check recognised the drainer's stamp, a transcript proof, and a paste label. The headless processed record instead carries `started_at`, `confirmed_at`, and `harness_input_id`, so no receipt was saved for either message; the reactions directory was empty, with nothing lost or refused. The answered-request receipt path only runs while resolving an uncertain delivery after thirty minutes, so a delivered request never gets a second chance.

The wrapper writes `started_at` only when the harness started or admitted the input, batch members included, and `recovered: "transcript"` only when the session's own transcript proved a replayed input. Both are proof of exactly the kind the check wants.

## Fix

Attribution now runs from delivery start for a delivered prompt as much as an uncertain one, so a block written before delivery began still can't answer it, and the submission check counts the headless stamps. No restart or repointing is needed to deploy it beyond the ordinary service refresh.

# Acceptance Criteria

- [x] A transcript answer written after delivery started but before it was confirmed is captured once, while a block from before delivery began still cannot answer the request.
- [x] A bound headless agent under a TUI target earns its delivery emoji from the wrapper started_at or transcript-recovery stamp.
- [x] Regressions for both fail before the fix.
