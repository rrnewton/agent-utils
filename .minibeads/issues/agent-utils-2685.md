---
title: 'wrkslots-tests-reach-real-sudo: no test reaches real sudo; every sudo site refuses in a marked test run unless WRKSLOTS_ALLOW_ROOT_TESTS=1'
status: open
priority: 1
issue_type: bug
assignee: cl-census
labels:
- wrkslots
- safety
created_at: 2026-12-01T11:50:00-05:00
updated_at: 2026-12-25T05:15:00-05:00
---

# Description

wrkslots runs `sudo` in production: the privileged census, ownerless-validation exclusion, image mounts, unit-proof teardown, slice limits and the sandbox's root helper. `_run_root_owned_command` (Python) and `root_command_as` (Rust) run `/usr/bin/sudo` by ABSOLUTE path, so a refusing `sudo` placed first on PATH does not stop them.

The lifecycle validation-exclusion fixture (`install_validation_exclusion_fixture`) and the production census and exclusion paths take that route when pytest runs as an ordinary user outside a mapped user namespace. So a plain local focused test run executed REAL `sudo -n /usr/bin/id -u` and `sudo -n /usr/bin/mkdir --mode=1777 -- /tmp/.wrkslots-validation-exclusion.<token>`. That happened on 2026-12-01 at 10:49 AM ET and left a root-owned, empty mode-1777 directory in /tmp.

A read-only audit (2026-12-01) found every sudo exec site in both editions. It also found that the gate's host-visible shards run such tests for real by design. The owner decision on gates is pending: either no sudo in gates (an injected namespace-root runner), or a visible `WRKSLOTS_ALLOW_ROOT_TESTS=1` opt-in in the gate's host steps.

# Design

Approved design, in three slices (one gate each):

Slice 1: the seam, the session guard and the proof.
- One policy per edition, asked immediately before every sudo exec: `wrkslots.privexec` and `rs/wrkslotsd/src/privexec.rs`, with the same words.
  - In a run marked `WRKSLOTS_TEST_NO_SUDO=1`, every site refuses before it runs anything, unless `WRKSLOTS_ALLOW_ROOT_TESTS=1`: `privileged-exec-refused: <site> would run sudo (<argv>) inside a test run (WRKSLOTS_TEST_NO_SUDO=1); state: nothing ran. remedy: ...`. A mapped user namespace refuses too.
  - Production never sets the marker. The Rust crate's own unit-test code (a `cfg(test)` build of the library) counts as marked, and a unit test that needs real sudo is `#[ignore]`d by name and runs only with the opt-in. Not covered by that: integration-test binaries and Python children a unit test starts (they see only their inherited environment).
  - Python sites: `cli._run_root_owned_command`, `worktreesimage._run(sudo=True)`, `imagecmd._cmd_limits`, `sandbox.check_sudo`, `slotimage.sudo_available` (a probe that reads a refusal as "unavailable"), and `supervise.run_command` (a defense-in-depth check at the exec point). The argv builders `slotimage._privileged_argv` and `sandbox.root_helper` run nothing, so they stay inspectable; their exec points ask for any argv that runs sudo, wrapped or not: `slotimage._run`, `slotimage.trim` and `sandbox._exec_root_helper`.
  - Rust exec points: `validation_exclusion::root_command_as`, `remove_write::run_mount_command`, and `image_dispatch::SubprocessRunner` (every privileged spec, wrapped or not, including the `sudo -n true` probe).
- A refusal is recorded as one JSON line `{site, argv, test, pid}` in `WRKSLOTS_TEST_SUDO_CANARY_LOG`.
- The test conftests (`py/wrkslots/tests`, `py/tests`) start a session guard at import:
  - they mark the run and own (or share) the canary file;
  - a session in which any test reached a sudo site FAILS, naming each entry;
  - in `py/wrkslots/tests` the guard also sets `PR_SET_NO_NEW_PRIVS` on the pytest process: a kernel backstop no environment scrub undoes. A test that needs a setuid helper (fusermount3, newuidmap) fails there rather than running privileged; by-name skips ("needs setuid helper; NNP backstop") come with the slice 3 inventory;
  - every session prints one line naming the guard's state in its terminal summary (kept by `-q`): on, off for the gate interim, or off by opt-in, with a leaked gate id named. Inside an admitted gate run a marker or canary inherited from the starting shell is removed, and the line says so.
- INTERIM until the owner decides: inside an admitted gate run the guard stays off, so gates run exactly as before. The run is trusted only as gate.py trusts it: `GATE_ADMISSION_RUN_ID` names a run whose `runs/<id>.json` exists; a leaked id leaves the guard on.
- Proof:
  - liveness tests: each Python site refuses before its exec path, which is patched to fail the test if reached; each Rust exec point refuses before any lookup, through an injected environment; a nested session that reached a site fails;
  - a contract test: every sudo literal in `py/wrkslots/*.py` and `rs/wrkslotsd/src/*.rs` outside test code sits in a listed exec site, builder or non-exec reference; every listed exec site and exec point asks the policy.

Slice 2:
- The fixture picks its branch by a PROVEN mapping: `/proc/self/uid_map` and `/proc/self/gid_map` parsed strictly, no row mapping host uid 0 or host gid 0, euid and egid 0 inside; parse errors refuse; euid alone never decides. The sudo branch runs only with the opt-in; otherwise it skips by name outside a gate and FAILS inside one (the #2465 pattern).
- The namespace shards' silent identity-namespace fallback fails loudly instead.

Slice 3 (after slice 1 lands, with the liaison's OK): a canary inventory run under `setpriv --no-new-privs` names every test that reaches a site. Those tests get skip-by-name or fake-exec handling and the setuid-helper skips. The owner's gate choice is then wired: (a) the marker on inside gates, or (b) a visible opt-in in the host steps.

# Acceptance Criteria

- In a marked run without the opt-in, every sudo exec site in both editions refuses before it runs anything, names itself, and records a canary line; with the opt-in, or in production, it proceeds.
- A test session in which any test reached a sudo site fails, naming each test.
- The wrkslots suite sets the no-new-privileges flag outside gates, never with the opt-in.
- The contract test fails when a sudo literal appears outside the listed sites or a listed exec site stops asking the policy.
- Gates behave as before until the owner decides, except that since slice 2 the namespace shards fail loudly when they can't get a namespace and the exclusion fixture refuses a mapping it can't prove.

# Notes

[opus 5] Filed 2026-12-01 by coordb (cl-census's disclosure of the 10:49 AM ET run); design approved by coordb and the liaison the same day. Owner decision pending on gate handling (no sudo in gates, recommended, vs a visible WRKSLOTS_ALLOW_ROOT_TESTS=1 opt-in). The root-owned /tmp marker directory stays where it is; nobody touches it.

Slice 1 cold review (READY, with three fold-ins: the Rust test build refuses without the opt-in and the one real-sudo unit test is ignored by name; the gate run is trusted only through its runs file; the session header names the guard state). Items for slices 2 and 3:

- The contract catches literal sudo only. It misses an attribute (`paths.sudo`), a `shell=True` string, `/bin/sudo`, `Command::new(&paths.sudo)`, and new callers of the argv builders, and "asks the policy" is a substring test. Widen it to any argv word whose basename is `sudo`, check the builders' callers, and require the check to come BEFORE the exec.
- `require_setuid_helper` is defined but not yet called: under the backstop a setuid test fails rather than skips. The slice 3 inventory finds and marks them.
- Local suites may go red before slice 3: `sudo_available`'s probe writes a canary line, and tests that fake a sudo exec behind a patched subprocess now refuse first.
- `py/tests` has the marker but not the backstop.

[galaxy-preview] Slice 2 is built over cd1ac43c, and this issue stays open for slice 3 and the owner's gate choice. The exclusion fixture now proves namespace root from strictly parsed `/proc/self/uid_map` and `/proc/self/gid_map` -- euid and egid 0 inside, a row covering each, and no row of either map mapping host id 0 anywhere, including at another inside id -- while parse errors and mappings that prove neither branch refuse in every environment. An ordinary identity-namespace user takes the sudo branch only with `WRKSLOTS_ALLOW_ROOT_TESTS=1`; without it the case skips by its own node id outside a gate and fails inside an admitted gate run, with a leaked run id named in the skip rather than failing a local run. All 22 namespace shards exec unshare directly, so a missing program or a denied namespace is a red step carrying the real reason instead of the same shard quietly running as an ordinary user. `make test` keeps its fallback for a developer without namespaces, and it now prints that the fixture cases skip and that a case reaching production sudo fails on the guard until slice 3. The cold review of the first cut came back NOT READY because the proof never read the gid map, so a namespace mapping host gid 0 still got the direct root branch; the gid half is in. What the proof establishes is limited, and the limits belong here: the maps are read relative to the parent user namespace, so the proof is exact for the shards' shape one level under the initial namespace and can mislead in a deeper one (a row reading `0 5 1` is still host root if the parent mapped host root at inside uid 5; nothing detects nesting); it can't tell a rootless container's subordinate range from other people's ids, so a row mapping another real host user passes; and supplementary groups stay in the credentials and show only as overflow. It proves that this process isn't running as the parent namespace's root user or group (the host's, for the shards' shape one level under the initial namespace, and no more than that anywhere deeper), not that it reaches nothing that isn't its own.

One correction is worth keeping here. The twelve bare cases the December 22 packets described as reaching the guard in fixture setup -- the nine `after-ownerless-validate-*` boundaries of `test_result_recorded_frozen_removal_resumes_from_its_journal`, both salvage parametrizations and the submodules case -- don't use this fixture on cd1ac43c, because the frozen-resume stack that moved them into the namespace partition never landed. They still carry `ordinary_environment` and reach production sudo themselves, so slice 2 changes what the fixture cases say on a bare lane and doesn't make those twelve hosted-green. That needs the resume move or the slice 3 inventory, and nobody should dispatch a hosted run expecting slice 2 alone to clear them.
