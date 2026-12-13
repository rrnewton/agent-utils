---
title: 'skill-install-liar-argv-flake: muse_install_uses_the_native_manager_and_proves_its_result finds no argv file after the lying-manager run under parallel load'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
- tests
- flake-triage
created_at: 2026-11-30T09:15:00-05:00
updated_at: 2026-12-13T14:02:40.478644592+00:00
---

# Description

Owner rule 346: tests are fast, high signal and robust on a hot machine. The `rs/agentctl` library test `skill_install::tests::muse_install_uses_the_native_manager_and_proves_its_result` failed in 1 of 14 parallel library runs on 2026-11-30 with:

    called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }

That is `fs::read_to_string(&argv).unwrap()` on `skill_install.rs:573` (the test begins at line 528). It runs right after `install_muse_with(&liar, ...)` (line 571), which the test requires to fail. The lying manager script never wrote its argv file, so the install failed before the script ran its first line. The test checks only that an error came back, not which error, so the real failure is not printed.

A likely candidate, not yet shown: the test's `executable` helper (line 407) writes each script with `fs::write` and runs it moments later. While another test thread is between `fork` and `exec`, the child holds an inherited copy of the write descriptor, and the kernel refuses to run the file with `ETXTBSY` ("Text file busy"). That race is well known in multithreaded test processes. The 30 s `INSTALL_TIMEOUT` expiring first is a less likely second candidate.

The runs: release build of main as the gate's `rust.agentctl.test` step builds it, 316 test threads (the default), TMPDIR in a fresh `/dev/shm` directory as the step sets it, host load1 160 to 230. Of the 14, 11 ran every library test (5 of them with a scratch change to one `subagents` test this test does not touch), and 3 skipped only the `subagents::` tests. In the 7 kept gate logs of that step (4 test threads), it passed every time.

# Design

- Make the red name its cause: assert on the lying run's error text, and print it.
- If it is `ETXTBSY`, write test scripts so that no concurrent `fork` can hold a write descriptor at exec time: write to a temporary name, close it, then rename into place, or retry exec on `ETXTBSY` with a hang backstop. Then check that the other tests using `executable` get the same treatment.
- Keep the behaviours asserted: the native manager is used, an identical skill is reported unchanged without running the manager, and a manager that claims success without writing the skill is not believed.
- If the test cannot be fixed promptly, disable only this test with `#[ignore]`, naming this issue, and keep the issue open for its return.

# Acceptance Criteria

- The lying-manager assertion names the error it got.
- The test passes repeatedly in a full parallel library run at the default thread count: 5x unloaded and 5x under a CPU quota, plus on a hot host at load1 >= 237 where one is available. Record load1 per run in Notes.
- The three behaviours above stay asserted.

# Notes

Filed 2026-11-30 by cl-flaketriage for coordb, found during the `#2575 agentctl-lib-tests-parallel-flake` runs; the number is from coordb. Related: `#2575`, owner rule 346. cl-flaketriage keeps the run logs.

## Code change, many-run proof pending

[spacecraft-preview] 2026-12-13: the lying run now asserts its error text
before it reads the argv file, and a missing argv file also prints that
error. So a failure before the script's first line names itself, instead of
reporting only the absent file. The test-only `executable` helper writes
each script through a short-lived `sh`, in the same shape as the
`subagents` test writer, so no descriptor open for writing to the script
ever exists in the test process and no concurrent fork can inherit one.
The design's rename was not used, because such a descriptor is held on the
inode, not the name; no exec retry or production code was needed. Every
user of the helper gets this, including the output-bound, deadline,
hostile-path and symlinked-destination tests, and the mode stays `0o700`.

The original red's cause stays unproved, because that red never printed
its error. This removes the `ETXTBSY` class for these scripts by
construction, but a 30 s install timeout or another pre-script failure is
only named now, not removed. The three behaviours stay asserted: the
native manager's arguments and installed skill, an identical skill
reported unchanged without running it again, and a lying manager refused
both with `--force` over divergent content and with the skill absent.

This issue stays open, because its acceptance runs were not done: no 5
unloaded and 5 CPU-quota full parallel library runs at the default thread
count, no hot-host run at load1 at or above 237, and so no load1 per run
to record. Focused evidence only: a kernel probe showed the old shape
refused with `ETXTBSY` while a forked sibling held the write descriptor,
and the writer-subprocess shape running with its sibling still alive;
rustfmt check, issue-parse, issue-numbers and client-names were clean. A
validation gate was running, so no cargo ran here at all: the focused Rust
test, clippy and the broad gate are all still to run.
