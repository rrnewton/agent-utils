---
title: 'vibe-talk-sink-full-queue-flake: a publish with a full queue test fails under load'
status: open
priority: 2
issue_type: bug
labels:
- vibe-talk
- tests
- flake-triage
created_at: 2026-11-29T21:20:00-05:00
updated_at: 2026-11-29T21:20:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The vibe-talk sink test `cache::sink::tests::a_publish_with_a_full_queue_never_waits_it_drops_the_offer_and_marks_the_channel_suspect` failed once in a full `cache::` run (293 tests, 292 passed) under CPUQuota 25% on 2026-11-29, at load1 219 (below the 237 hot threshold), while the rest of the suite passed. It was found during the #2581 diagnosis runs, not in a gate. The test's name states the behaviour: a publish with a full queue never waits; it drops the offer and marks the channel suspect. Under load some part of that sequence is being read before it has observably happened, or a bounded wait expires before the drop is recorded. Unassigned.

# Design

- Find the test's timing assumption: a bounded wait, or an assertion read before the dropped offer and the suspect mark have observably landed.
- Wait on the condition itself with a generous hang backstop: the offer counted as dropped, the channel marked suspect. The backstop only reports a hang; it never decides the verdict.
- Keep the product behaviour asserted exactly as named: the publish does not wait, the offer is dropped, the channel is marked suspect.

# Acceptance Criteria

- The test passes repeatedly (5x unloaded and 5x under CPUQuota 25%, and on a hot host at load1 >= 237 where available) with load1 recorded per run in Notes.
- No verdict is decided by a fixed wall-clock bound racing load; remaining durations are hang backstops only.
- The behaviours the test is named for stay asserted.

# Notes

Filed 2026-11-29. Evidence: one failure in a full `cache::` run under CPUQuota 25% during #2581 diagnosis (load1 219); not yet reproduced solo. Related: #2581, owner rule 346.
