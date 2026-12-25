---
title: 'hosted-runner-userns: a hosted job that runs a step needing a user namespace lifts AppArmor''s restriction on its disposable runner, and says so'
status: open
priority: 1
issue_type: task
assignee: cl-hosted
labels:
- ci
- wrkslots
depends_on:
  agent-utils-2685: discovered-from
created_at: 2026-12-25T14:56:37.735067250+00:00
updated_at: 2026-12-25T14:56:37.735067250+00:00
---

# Description

Some validation steps can't pass on a runner that refuses unprivileged user namespaces: the standalone wrkslots check and the wrkslotsd library tests refuse without one (the latter panics unless `WRKSLOTS_TEST_ALLOW_HOST_CENSUS=1`, which no workflow sets), and the 22 namespace shards take the host shape on a refusing runner until #2685 slice 2 removes that fallback.

A one-job probe on 2026-12-25 found that refusal on the GitHub-hosted `ubuntu-latest` runner (image `ubuntu26/20261214.36.1`, kernel 7.0.0-1024-azure): `kernel.apparmor_restrict_unprivileged_userns` was 1, the shards' own `unshare --user --map-root-user --pid --fork --mount-proc true` failed with "write failed /proc/self/uid_map: Operation not permitted", and `sudo -n sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` made the same command succeed. The runner allows `sudo -n`.

# Design

- One declared requirement: the label `needs-user-namespace` marks a step that needs the namespace shape of a runner that allows unprivileged user namespaces. Either it refuses without one, with no skip and no host-census opt-in set (`packages.standalone.wrkslots` and the two steps that run the wrkslotsd crate's tests, `rust.wrkslots.test` and `repository.check.wrkslots-debug-test`), or it is one of the 22 namespace shards, which on this base still fall back to the host shape and which #2685 slice 2 stops letting fall back. It is a label of its own because `validation-python-namespace-tests` is the group label that selects the shards by path, and declaring a need must not change what a path selects.
- Steps that create a namespace but may skip or fall back are not labelled; `scripts/ci_plan.py` lists each of those files and how it copes (the cross live pid-namespace check under its allowance, `make test`'s fallback, the PID-namespace probes that skip, the e2e stress run that takes the host shape, the git stand-in, the agentctl console tests, dagrun's own tests). Relaxing a runner for them stays a decision someone made, and in a job that relaxes it they now run where they used to skip. The lifecycle cases that assert, not skip (the pidns holder, the private-mount recovery), carry no `ordinary_environment` mark and so run inside the labelled shards. The minimum-Python lanes run the whole tree bare, aren't relaxed, and keep whatever colour those cases have today.
- The contract tests derive the labelled set three ways and require them to be equal: from the steps' own commands, parsed as shell words so quoting, `&&`, `;`, `-U -r`, `-Urmpf`, `--map-root-user`, `--map-current-user`, `--map-auto`, `--argv0` before `--user` and a nested `sh -c` all read; from every `check_standalone.py` run in a command whose subsets ask for a PID namespace (`--list` and help check nothing, `--json` does run); and from a crate registry (`NAMESPACE_CRATES`, today `wrkslotsd`) that makes every cargo step running a registered crate, or the whole workspace, carry the label. Every tracked file carrying a spelling of creating a user namespace that the inventory knows must be listed as required, allowed to skip or fall back, or not a test creating one, and every file carrying the host-census opt-in must be a labelled route. The spellings are `--map-root-user`, `--map-current-user`, `--map-auto`, `CLONE_NEWUSER`, `os.unshare`, `unshare -r`, `-U` or `-c` spaced or as a quoted argv word, and dagrun's `--pid-namespaces` (39 files today); a numeric clone flag, bubblewrap and Podman are outside it. A new creator in a known spelling or a new opt-in fails the tests until someone classifies it. What they can't see is a refusal written some other way inside a test, which is why the first hosted run is read whole.
- `scripts/ci_plan.py` reports `userns` (any chosen step carries the label) and a `userns` flag on each MSRV crate shard; `scripts/nightly_partition.py` reports it per nightly shard over the shard's closure. Both refuse a plan whose chosen steps have no readable labels, as they do for any plan they don't recognise.
- `scripts/ci_runner_userns.py` runs as the step before the graph in the per-push workflow's `validate` job when `userns` is true, in the nightly's `contract` shards whose `userns` is true, and in the MSRV test job's shards whose `userns` is true (the wrkslotsd shard only). No other job runs it. It prints the runner image, kernel and the setting before and after, changes nothing when the key is absent or already 0, otherwise runs `sudo -n sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` (nothing broader), reads the value back, and fails the job when the command fails, times out, or the value isn't 0. It then runs the shards' own namespace command once and prints the uid and gid maps inside it; a probe that fails or can't answer also fails the job, because a job chosen for steps that need a namespace must not go green on a runner that has none, whatever policy refuses it.
- Order against slice 2: main's shard commands still fall back to the host shape when their `unshare` probe fails, so on the hosted runner they take that fallback today. Landing this first flips them to the namespace shape (the shape local gates already run, never yet seen hosted); slice 2 then removes the fallback. Landing both together has no such window.

# Acceptance Criteria

- A job whose chosen graph includes a labelled step runs the setup before it, and a job that chooses none doesn't; the nightly decides per shard, and the MSRV test job per crate shard.
- A runner whose setting can't be lifted, or whose namespaces can't be made, fails that step by name, not as red shards.
- The first hosted run after landing must show: the log's before and after values and the setup probe's uid and gid maps; the standalone check green with no "PID namespace unavailable" refusal and no host-census notice; `real_python_fixtures_run_in_a_pid_namespace` passing in the nightly `rust` or `repository` shard and in the MSRV `wrkslotsd` shard; and a named lifecycle shard and a named wrkslots shard finishing. A green shard proves its own namespace route only once slice 2's fallback is gone (the maps in the log are the setup probe's, and no shard prints identity), so until then it is an inference from the probe and the command text. The whole run is read for the skip-or-fall-back tests that now run.
- Until that run exists the limits stand: one image, one day, no real shard run, no map read inside a shard.

# Notes

Filed 2026-12-25 from the #2685 slice 2 landing question; first numbered 3458 and renumbered after a collision. The probe's run and log are the evidence for the runner facts; the workflow comments say the same and carry the same limits. The cross checks' `AGENT_UTILS_CROSS_ALLOW_SKIP` allowance for `pid-namespace` is left as it was: with the setting lifted, a graph that chooses a labelled step may run that live check instead of skipping it, which is new on a hosted runner and unproved.
