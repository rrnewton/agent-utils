---
title: 'foreign-cleanup-census-deadline-flake: external_cleanup_reaches_session_and_generation_members fails under parallel load because the census did not converge before its deadline'
status: closed
priority: 2
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T09:15:00-05:00
updated_at: 2026-11-30T20:21:00-05:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `foreign::ownership::tests::external_cleanup_reaches_session_and_generation_members` failed in 8 of 14 parallel library runs on 2026-11-30 with:

    3 process(es) signalled; the census did not converge before the deadline

It panics at the assert on `foreign/ownership.rs:4189`, right after `kill_harness_tree(&record, None, false, false, Some(Duration::from_secs(5)))` (line 4188; the test begins at line 4147). The kill itself worked: all three members of the tree were signalled. The verdict comes from `report.converged`, and `kill_harness_tree` sets it only if its census rounds find no new member before `census_deadline`, which is half the bound (2.5 s of host wall time). On a loaded host the rounds take longer, and the window closes first.

The runs: release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230. Of the 14, 11 ran every library test; 5 of those carried a scratch change to one `subagents` test, which this test does not touch. The other 3 skipped only the `subagents::` tests. In the 7 kept gate logs of that step (4 test threads), it passed every time.

# Design

- Find what decides the verdict: the 2.5 s census window inside `kill_harness_tree`, or a slow `/proc` scan under load. Test the behaviour, not the speed: every member is signalled, and every member is gone.
- Wait on that condition with a generous hang backstop that only reports a hang (rule 346). If convergence within a bound is the product behaviour under test, drive the bound with the test's own clock or an explicit signal, not host wall time.
- If the test cannot be made condition-based promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- The test passes repeatedly in a full parallel library run at the default thread count: 5x unloaded and 5x under a CPU quota, plus on a hot host at load1 >= 237 where one is available. Record load1 per run in Notes.
- No verdict in the test is decided by a wall-clock window racing parallel load; any remaining duration is a hang backstop only.
- It still shows that external cleanup reaches the session and generation members, and that every member is gone afterwards.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, found during the `#2575 agentctl-lib-tests-parallel-flake` runs; the number is from coordb. Related: `#2575`, `#2563`, owner rule 346. cl-flaketriage keeps the run logs.

## Resolution

Fixed in c7a924009 (2026-11-30, cl-flaketriage). It landed as ee6de8b34 replayed onto main; the change's one file is identical to the gated one:

    $ git rev-parse ee6de8b34:rs/agentctl/src/foreign/ownership.rs c7a924009:rs/agentctl/src/foreign/ownership.rs
    9ef3a46843134ee28575579103180de28e48829f
    9ef3a46843134ee28575579103180de28e48829f

- Cause: `kill_harness_tree` gives its census half the wait bound (`census_deadline = started + bound / 2`). The test passed 5 s, so a first full /proc scan longer than 2.5 s ended the census before a second round could show it had converged. Every member was signalled, but `converged` reported host speed.
- Fix, test-only: the test passes a 600 s bound, a hang backstop; the census still stops at the first round that finds no new member. The PID-publish wait and the shared `wait_gone` helper are 120 s backstops that return as soon as their condition holds. The product's default bound is unchanged.
- Red first on main: the bound cut to 1 ms fails with the gate's exact message, "3 process(es) signalled; the census did not converge before the deadline". Negative: a record pinned on a decoy outside the tree fails at once ("1 process(es) signalled"), so the test still asserts that the cleanup reaches the tree.
- Gate pass on ee6de8b34: 54 path-selected steps, none failed, incomplete or known-red; the test ran ok in `rust.agentctl.test`.
- Evidence: the test alone 10/10 and the `foreign::` module 5/5; full 316-thread library runs 5/5. Main's own version also passed those slower full runs, so they show no regression but do not prove the fix; the red-first does. fmt and clippy clean.
- FOLLOW-UP, coverage gap: with a record of the WRONG generation, the test still passes. This tree's members are all reachable without the generation path, because the `setsid` child is still the leader's child, so the test does not exercise generation-only reach. A tree member reachable only by its generation (for example one re-parented away from the leader) would cover it. It is not filed separately yet.
- Related: whether production cleanup should converge on a hot host inside half its default bound is a product question, left open.
