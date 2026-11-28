---
title: 'dagrun-step-end-cpu-split: step_end records the user/system CPU split beside the total, in both schedulers'
status: closed
priority: 2
issue_type: feature
assignee: cl-redlogs
labels:
- dagrun
- journal
created_at: 2026-11-28T16:48:00-05:00
updated_at: 2026-11-28T18:56:00-05:00
---

# Description

A boxed step's `step_end` journal record carries its CPU use as `cpu_usage_usec`, with `cpu_nr_throttled` and `cpu_throttled_usec`. Both schedulers already read the step cgroup's whole `cpu.stat` and already use its `user_usec` and `system_usec` for profile rows. Their journal mappings keep only usage and the throttling counters, though.

So a surviving `step_end` can state a CPU total but cannot say whether growth was more program work (user) or more kernel and host overhead (system). The profile rows that do make that distinction are lost when a hard kill ends the run before the profile is written.

Contributed as a patch by a consuming project's team.

# Design

- Both schedulers' journal mappings gain `user_usec -> cpu_user_usec` and `system_usec -> cpu_system_usec`, right after usage. They use the same names, the same source (the one `cpu.stat` read already made) and the same absence rule: a counter the kernel did not publish is omitted, never written as 0. No counter is read again.
- The two keys are new fields in an existing journal record. Readers that treat records as JSON objects ignore them.
- The existing journal tests in both engines get full, coherent counters and assert the two new fields' presence and values. They also assert reconciliation: user + system is at most usage and within 2 usec of it. In cgroup v2, nice time is part of user, not a third remainder, so the gap is only the two fields' microsecond truncation. The partial-counter tests keep asserting absence.

# Acceptance Criteria

- Both engines write `cpu_user_usec` and `cpu_system_usec` in `step_end` when the kernel publishes them, omit them when it does not, and write identical keys.
- Tests: Rust `cpu_journal_fields_name_their_units_and_never_invent_a_zero`; Python `test_absent_counters_stay_absent_and_present_ones_keep_their_units`, `test_a_boxed_step_journals_what_it_consumed_and_what_it_was_allowed` and `test_a_partially_reporting_kernel_contributes_only_what_it_reported`.
- Every in-repository reader of `step_end` records tolerates the two new fields.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number pre-assigned); landed by cl-redlogs from the contributed patch.
Related: #2409 (red-step evidence copies these journal records), #2484 (dagrun attribution in both engines).

## Resolution

Landed as 6914e75e (the contributed patch, unchanged) and ffac7499 (a test fix from review). Gated on fccd4d63 as 1795903679487515391-8eb5b34d, with solo rerun 1795908527424652159-4b7e6098.
- Both engines write `cpu_user_usec` and `cpu_system_usec` in `step_end` after `cpu_usage_usec`, from the same `cpu.stat` read, and omit a counter the kernel did not publish. The named tests in both engines pass.
- A cold code review checked names, units, absence, which file is read and when, and parity; all held for this change.
  - It found one test made timing-sensitive by its fixture: the end-to-end fixture reported about 260 s of CPU against a 30 s budget, which the 1 Hz CPU monitor could act on. The fixture now stays under the budget (ffac7499).
  - Two older points it raised are #2516: the final read happens before the cgroup is empty, and the engines parse a malformed `cpu.stat` differently.
- Readers of `step_end` checked, all tolerant of the two new fields:
  - gate.py's evidence copy;
  - the landing tool;
  - merge-queue's journal reader (unknown fields ignored);
  - agentctl's work-state reader;
  - the local CI hub's planned-node reader;
  - the cross-engine differential, which compares no CPU fields.
- Off-path reds in the gate:
  - `rust.merge-queue.test` failed an overlap assertion (now #2524) and passed on the solo rerun;
  - `vibe-talk.check.discuss-browser` and `vibe-talk.check.read-pause-reply-browser` are known-red in an untouched component.
- Also seen while validating: a millisecond clock-equality assertion in a dagrun CLI test, now #2517.
