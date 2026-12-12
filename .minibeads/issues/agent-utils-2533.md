---
title: 'wrkslots-lockless-reader-indexerror: a lifecycle test reader thread hits IndexError while an absent-validate batch holds the lock'
status: open
priority: 3
issue_type: bug
labels:
- wrkslots
- tests
- flake-triage
created_at: 2026-11-28T20:14:00-05:00
updated_at: 2026-11-28T20:14:00-05:00
---

# Description

`py/wrkslots/tests/test_lifecycle.py::test_a_lockless_reader_waits_out_an_absent_batch_between_its_archive_and_active_delete` (step `python-lifecycle.namespace.shard-2`) fails now and then on a full gate.

The test starts a lockless reader thread inside the gap between the absent-validate recovery's archive write and its ACTIVE delete. That thread calls `wrkslots._validate_global_state(config)`, which should wait out the batch's lock and then read a consistent state. In the failing runs the reader raises `IndexError('list index out of range')` instead, so the test's `assert "error" not in result` fails at line 53200:

    E       AssertionError: {'error': IndexError('list index out of range')}
    wrkslots/tests/test_lifecycle.py:53200: AssertionError

- **Seen on:** two distinct heads in 48 h, 3d421bfd and 534706b4. On 534706b4 (gate row 1795912056669620624-09b14e28) the shard ran 1 failed and 364 passed. The change on that head touched only Rust agentctl code.
- **Memory:** the failing shard's log reports `run_pytest_shard: memory peak 1280.0 MiB of the 1280.0 MiB cap`, so the shard sat at its memory cap during the run. The failure itself is an IndexError, not a MemoryError.
- **Not reproduced alone.** On 2026-11-28 the single test ran five times alone, in the shard's own environment: `with-private-tmp --host-temp`, `unshare --user --map-root-user --pid --fork --mount-proc` and `pid_namespace_init.py`, with TMPDIR unset and no gate queued.
  - On 534706b4: 5 of 5 passed, load1 191.98 to 197.59, 2.2 to 3.9 s each.
  - On its base 38510949: 5 of 5 passed, load1 193.90 to 196.13, 2.1 to 18.6 s each.
  - That load is below the 237 hot-host bar, so these runs do not reproduce gate-level load.

# Design

- Find where `_validate_global_state` (or `_validate_global_state_once`) can index an empty or half-written list while the absent-validate batch holds the lock. The reader is meant to wait out the batch, not read through it. Fix that path, or, if it is test-only, the test's gap simulation.
- Check whether the shard's 1280 MiB cap can change the timing (a slow, memory-bound reader racing the batch). Raise the cap or split the shard if so.
- Make the test prove the wait without depending on thread timing (owner rule 346): hold the batch until the reader is known to be blocked on the lock, rather than sleeping.

# Acceptance Criteria

- The reader never sees a partial state during the batch, and the test asserts that deterministically.
- The test passes repeatedly on a host above 75% CPU, inside its shard and under the shard's memory cap.

# Notes

Filed 2026-11-28 at the lead coordinator's request (number allocated by the coordinator, unassigned). Found while validating #2523.

[spacecraft-preview] 2026-12-12: cause found and fix prepared. The event memo was a process-wide list; the lockless reader thread could check it, then index it after the writer command's scope emptied it, which is the IndexError. It is now a context variable (plain threads see none, copied contexts share deliberately), with a deterministic context test. Reader test passes beside a gate at load about 60; the above-75% shard/memory-cap clause remains, so this stays open.
