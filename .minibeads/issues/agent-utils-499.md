---
title: 'agentctl-fixture-poison-flake: one exiting-process stat flake fails a second client.rs test through a poisoned fixture lock'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
- flake
- validation
created_at: 2026-10-24T15:05:44.537667807+00:00
updated_at: 2026-12-13T13:24:16.000000000+00:00
closed_at: 2026-12-13T13:24:16.000000000+00:00
---

# Description

[opus 5.5] Found by #498 suite-a-la-carte on 2026-10-24, in a full-graph gate of 0e438c48 on the loaded validation host (log /tmp/cl-modular-gate-0e438c48.log on that host, lines 505-516). rust.agentctl.test failed 2 of 1350 cases. client::tests::real_supported_shell_with_background_descendant_is_not_idle panicked at rs/agentctl/src/client.rs:4832 with AdapterError "cannot parse process stat for pid N" (Unavailable). That is the root cause #495 revive-stat-parse-flake already tracks (parse_process_stat refuses an empty or truncated /proc/<pid>/stat of a process exiting at that moment), here in a unit test rather than the cross differential. The panic happened while the test held the EXECUTABLE_FIXTURE guard (client.rs:3469, held by FakeExecutable), so the lock was poisoned and client::tests::workspace_allocation_passes_literal_environment then failed at client.rs:3861 on EXECUTABLE_FIXTURE.lock().unwrap() with PoisonError, a second red test from one flake. The commit under test changed no Rust; both tests passed 3 of 3 when rerun alone, and the next gate of the same tree passed.

# Acceptance Criteria

The fixture locks in client.rs tests (EXECUTABLE_FIXTURE, SIGNAL_FIXTURE) recover from poisoning (lock().unwrap_or_else(PoisonError::into_inner)), so one panicking test fails alone; the exiting-process stat case itself is fixed under #495, and this unit test is named there as a second site.

## Resolution

[spacecraft-preview] 2026-12-13: most of this had already landed without closing it. `FakeExecutable` has recovered a poisoned `EXECUTABLE_FIXTURE` since 0eb12726c, and the three hooks-dialog tests that take that lock directly were written the same way, so the reported second red test can no longer come from that fixture. The one remaining site was `SIGNAL_FIXTURE.lock().expect(...)` in `poll_interruptions_do_not_extend_the_absolute_deadline`, its only user.

All five sites now take their lock through one test helper, `lock_fixture`, which is the `lock().unwrap_or_else(PoisonError::into_inner)` the acceptance names. One helper rather than a fifth copy, so a deterministic test can prove the form every site uses and a later site has an obvious thing to call. Recovery is safe here because both fixtures are `Mutex<()>` serialisation only and guard no data, each user works in its own sequence-unique root, and no client test changes the process environment or directory, so a poisoned lock holds no half-finished state the next test could misread. The lock is not cleared, because poisoning is sticky and every later user recovers the same way.

Recovering the signal lock alone would not have made that test fail alone. On a panic in its poll loop, before its explicit stop and join, the bare join handle detached and its thread kept sending `SIGUSR1` to the test thread every millisecond, after the handler guard had restored the previous action: where that action is the default one, the whole test binary dies instead of one test failing. The sender is now a `SignalSenderGuard`, declared after the handler guard, so it is stopped and joined first on every path and no signal can arrive after the previous handler is back. The normal path still captures the elapsed time first and still expects the join, so a sender that itself panicked still fails the test, and the deadline and EINTR assertions are unchanged.

Two tests, neither of which poisons a real fixture or sends a real signal, so test order cannot matter: `a_panicking_fixture_user_does_not_fail_the_next_one` plants a panic under a local lock taken through the helper, asserts the lock really is poisoned, and then takes it twice more; `a_panicking_signal_test_stops_its_sender_before_unwinding_past_it` panics past a guard whose thread records that it finished, and asserts it had finished by the time the unwind was caught, which a detached thread would not have done. No product code changed, so no guide, version or changelog change.

The exiting-process stat case is untouched here. `real_supported_shell_with_background_descendant_is_not_idle` is now named in #495 revive-stat-parse-flake as its second site, with a note that the stat readers have changed since both issues were filed, so that issue's owner can judge what of it remains rather than this change closing it by the back door.

Evidence here is limited: a validation gate was running on this host throughout, so no Cargo, clippy or `make validate` ran and the Rust tests are unrun in this commit. They are the two new tests above, `poll_interruptions_do_not_extend_the_absolute_deadline`, the three hooks-dialog tests, `real_supported_shell_with_background_descendant_is_not_idle` and `workspace_allocation_passes_literal_environment`. Rustfmt on the edited Rust file, client-names, confidential-names, issue-parse, issue-numbers and the diff check were clean, and a static probe counted four executable sites and one signal site through the helper, no fixture lock taken any other way, none in the compatibility submodule, and the poll test ordering fixture, handler, sender, finish. That probe is not the Rust tests, and the new code is uncompiled here.
