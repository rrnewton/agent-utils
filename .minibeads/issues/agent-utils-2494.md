---
title: 'python-wrapper-post-fork-hang: on hosts where python3 is a launcher that runs the interpreter as its child, the launcher can hang after the child exits, at zero CPU with SIGTERM blocked, holding a gate step until its wall timeout'
status: closed
priority: 1
issue_type: bug
assignee: cl-flaketriage
labels:
- validation
- gate
- hot-host
created_at: 2026-11-28T14:14:00-05:00
updated_at: 2026-11-28T19:26:00-05:00
closed_at: 2026-11-28T19:26:00-05:00
---

# Description

On some hosts `python3` is not the interpreter itself but a launcher.
- `python3 X`, or a script whose first line is `#!/usr/bin/env python3`, starts a launcher process. The launcher runs the real interpreter as its child and stays alive as that child's parent for the whole run.
- It installs handlers for almost every signal, to forward them to the child.
- Its allocator runs a jemalloc background thread.
- The child interpreter has neither the catch-all handlers nor the allocator thread. It catches only what the program asks for.

Twice on 2026-11-28 such a launcher was seen hung after its child had exited:
- the launcher of `scripts/with-private-tmp --host-temp ...`, at load1 above 230. The wrapped command (a namespaced pytest) had passed, and the with-private-tmp interpreter had exited.
- the launcher of an operator's own loop script.

Both had the same signature:
- the launcher's main thread blocked in `__futex_wait`;
- its `jemalloc_bg_thd` thread also in `__futex_wait`;
- its child, the finished interpreter, a zombie, never reaped;
- SIGTERM and SIGCHLD pending but blocked (`SigBlk` 0x24000), so a `timeout` around the command could not end it. Only SIGKILL did.

The program's own code had already returned. The hang is in the launcher, after or while its child exits. A fix inside a wrapper's Python code cannot reach it: the hung process is that code's parent.

Why it matters: every `python3 ...` command in the validation DAG, and every `#!/usr/bin/env python3` script it runs (`scripts/with-private-tmp`, `scripts/case_timings.py`, the component runners, gate.py itself), has such a launcher parent on these hosts. A launcher hung this way:
- holds its step until the step's wall timeout, often hours;
- uses about 0 CPU, so the CPU timeout never fires;
- ignores SIGTERM.

The rate is low:
- No hang in 460 repro runs on 2026-11-28: 300 short wrapper runs and 160 in the observed shape.
- The one natural hang came in about 110 runs.
- dagrun's "wall-stalled cpu=0.0Xs" reports in recent kept logs are something else: wrappers waiting on live children, in steps that hit their CPU timeout.

# Design

- (a) Repro: a large background run in the observed shape. Capture a hung launcher by exact PID: its native stacks (gdb `thread apply all bt`, py-spy `--native`), `/proc/<pid>/status` (SigBlk, SigPnd, ShdPnd, SigCgt) and its threads.
- (b) Survey every DAG step and wrapper that starts through `python3 ...` or `#!/usr/bin/env python3`, and mark which are long-lived (alive for a whole step).
- (c) Mitigate in code: long-lived DAG wrapper commands run the resolved interpreter directly (`os.path.realpath(sys.executable)`, resolved once), so no launcher parent lives for a whole step.
  - The namespaced lifecycle steps already do this for their inner pytest.
  - First cut: with-private-tmp's own child, and `case_timings.py`. Broader edits only after that.
  - Portable: on a host where `python3` is the interpreter itself, the resolved path is the same binary, and behaviour is unchanged.
- (d) Evidence, since the natural rate is about 1 in 100+:
  - the mechanism: a process tree during a step, before and after, showing no launcher parent alive for the step;
  - a large-N run in the observed shape, with load1 recorded per run.
- No wall-clock budget (owner rule 346).

# Acceptance Criteria

- A hung launcher's stacks are captured and named, or the hang stays unreproduced after a large N and the mechanism evidence stands alone.
- The long-lived wrappers in the first cut run with no launcher parent during a step, shown by a process tree, and behave the same where `python3` is the interpreter.
- A large-N run in the observed shape shows no hang after the change.
- The gate stays green.

# Notes

Filed by `cl-flaketriage` at the coordinator's request (2026-11-28; number pre-assigned), from the #2488 churn repro. Corrected the same day: the hung process is the interpreter launcher, not with-private-tmp's own code. The system python (no launcher, no allocator thread) has not hung in this lane's loops since they moved to it.

Cause, named from a captured hang (2026-11-28). The repro caught one launcher hung in the observed shape, and gdb showed its main thread, innermost first:
- waiting in a C++ function-static initialization guard, inside the launcher's interposed `kill()`;
- under a second signal handler frame;
- inside `dlsym`, which that same `kill()` had called to resolve the real `kill` on first use;
- under a first signal handler frame;
- interrupting the launcher's `wait4` for its interpreter child.
So the launcher forwards a signal through a `kill()` that resolves the real one lazily, under a static-initialization guard. A second signal during that first resolution re-enters the handler and waits on the guard its own interrupted frame holds: a self-deadlock, in a handler that is not async-signal-safe. Only the launcher's first forwarded signal has that window, hence the low rate. The blocked SIGTERM and SIGCHLD are the handler-time signal mask. The allocator thread sat idle in its normal sleep and is not involved. The defect belongs to the launcher's owner; the coordinator has reported it. It is not named here.

Mitigation (this change): `scripts/private_tmp.py` gains `direct_python_environment`. gate.py's child environment (the admitted command and the preflight) and validate.py's dagrun run use it.
- It resolves the running interpreter once (`os.path.realpath(sys.executable)`).
- It puts a `python3` link to it, in the run's private root (#2383), first on PATH. Every other variable is kept as it is.
- So every `python3 ...` and `#!/usr/bin/env python3` below gate.py or validate.py starts the interpreter directly: no launcher parent lives through a step.
- Where `python3` already is the interpreter, it changes nothing.
- The operator's own top-level `python3 scripts/gate.py` launch, above everything, stays outside this run's control.
- Evidence: four real step commands, run with and without the helper, gave the same results. Two run component tests that import from `py/` with pytest from site packages; one goes through with-private-tmp; one through case_timings. Their sampled process trees showed one or two launcher-parent pairs each without the helper, and none with it. In the observed shape, before: 560 runs with 1 hang (the captured one), and the launcher's allocator thread seen on the wrapper in 185 samples. On the change: 200 runs at load1 285-339, 0 hangs, and no wrapper with a launcher parent.

Found by the first gate on this change (2026-11-28) and fixed with it. Starting the interpreter directly changes three things a launcher had been doing for every child:
- Process ids shift by one in a PID namespace. The wrkslots seal-ownership scan test used small fake pids, one of which could be its own; it now uses pids no real process can have.
- The parent of a `python3` child is its real caller, not a fresh launcher per call. The wrkviz stateful fake summarizer keyed its state on the parent pid; it now keys it on its own.
- The launcher resets the blocked-signal mask of the interpreter it starts. Without it, in the gate the two herdr-run editions handed different blocked masks to their children (the Python edition's child had SIGINT, SIGTERM and SIGCHLD blocked, the native edition's SIGCHLD), so the differential's raw-environment case diverged. Neither edition cleared the mask for a child; each handed on what it held. Both editions now clear the mask in the child just before `exec`: herdr-run's children no longer inherit a blocked mask. A unit test in each edition and a differential case (a parent with SIGINT and SIGTERM blocked; each edition's child must have none blocked) pin it.

Related:
- #2383: the private temp root that `with-private-tmp` sets up.
- #2472: a stopped gate leaves its dagrun scope running (a separate defect in the stop path).

## Resolution

Landed as 9daff6f6 (four commits: fe38bb6e, the direct interpreter for gate and validate children; 9453f815 and 93edac29, the two tests the first gate showed depended on the launcher; 9daff6f6, herdr-run's children start with no signal blocked in both editions). Gated as 3c75921d:
- Gate 1795905931500938120-3b106c8b (full selection): 364 of 366 passed.
  - The in-gate launcher test passed inside the gate. `python.repository-infrastructure.test` showed 414 passed, 0 skipped (the 409 baseline plus this change's 5 tests).
  - Both reds were page steps, not caused by this change: each fails the same way without the direct interpreter. `vibe-talk.check.search-bucket-pinned-browser` is the walk racing the page's server search (#2531); `vibe-talk.shots.screenshots-phones` scene 154 is a one-off (#2065 notes).
- Exclusive rerun 1795911406681764296-4d6d6428 of exactly those two steps on the unchanged commit: 6 of 6 passed.
- The first gate on db4ceb4e (1795897571672309957-0f81dc60) was red on four steps. Three were caused and fixed in this change: the seal-ownership pids, the wrkviz parent pid, and the herdr-run mask. The fourth, `rust.dagrun.test`, was not caused.

From this landing on, gates launched from worktrees based on main run their steps with the direct interpreter.

Harness-only observation (no change needed, the coordinator's call):
- With the direct interpreter AND SIGINT, SIGTERM and SIGCHLD blocked for the whole herdr-run differential harness, `output/sigint/userguide` times out in both editions alike (rc 124 each), instead of dying on SIGINT. The harness starts that case's editions without a preexec, so they inherit its blocked SIGINT, and its SIGINT never arrives.
- Gate steps run with no signal blocked: of the processes read live in running gate steps, all but bash, which blocks SIGCHLD, and the PID-namespace shard init showed SigBlk 0. So a gate does not meet this.
- The differential agreed on all 1873 paired checks with and without the direct interpreter.
