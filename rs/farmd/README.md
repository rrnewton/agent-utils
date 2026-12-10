# farmd: lend a box's idle time without getting in its owner's way

A generic per-box governor for a shared job farm. Local use always comes first,
CI second, farm jobs last. Nothing here is specific to any project: projects and
pool endpoints live solely in external configuration files (see `examples/` and
`HANDOFF_PLAN.md`).

**Status (initial handoff transplant):** This directory is a standalone Rust
crate (zero external dependencies, not yet a member of the `rs/` workspace)
carrying the working prototype governor (`src/main.rs`, `src/policy.rs`), its
unit and stub tests (`tests/`), HTCondor templates (`htcondor/`), reference
Bash/PowerShell prototype scripts (`prototype/`), and the phased plan for
evolving it into a single static `farmd` binary managing containerized HTCondor
workers (`HANDOFF_PLAN.md`).

| Situation | What the governor does | Measured on Windows/WSL2 prototype |
|---|---|---|
| Nobody here | farm jobs run uncapped (backfill at idle CPU priority) | |
| Someone at the keyboard (input in the last 5 min) | whole farm capped to 50% of CPUs | |
| A game is running, or "I'm gaming" is clicked | backfill and GPU jobs stopped/would-kill, farm capped to 10% | 0.4–0.8 s |
| Programs outside the VM use the GPU (25%+ or 3 GB+) | as a game (catches borderless and controller-only play) | |
| Programs outside the VM use 25%+ of CPUs, or host free RAM < 4 GB | farm capped (batch/training kept) | |
| A CI job starts (a runner's cgroup in `farm-ci.slice` holds more than its 3 idle processes) | backfill cleared/would-kill | |
| A configured busy hook exits 0 | backfill cleared/would-kill | |
| The desktop helper goes silent | state `helper_lost`: Desktop cap, logged, `doctor` fails | |

Detection reads only aggregate, kernel-kept accounting: cgroup files on Linux;
one Process and one GPU counter-category read per second on Windows (about
40 ms, on a background thread), plus `GetLastInputInfo`. There is no per-process
crawl of `/proc` in the loop; `ps` runs only for forensic snapshots at state
changes and every 30 minutes while occupied. Measured cost: 0.55% of one CPU.

Memory: the backfill and GPU slices each have a hard ceiling (default 25% of
RAM) with `MemoryHigh` at 80% of the ceiling and swap disallowed (`MemorySwapMax=0`);
an out-of-memory kill stays inside them.

Log-only mode (`log_only = true`): decide and log everything, change nothing.
Use it first on boxes you do not own.

Every decision is one JSON line in `~/.local/state/farm/decisions.jsonl` with
the box, state (`idle` / `user-active` / `gaming` / `ci-busy`), triggering cause
and applied limits. `farm report [LOG...]` summarises one or more boxes and flags
anomalies (occupied over 12 h in one stretch, more than 20 state changes in an
hour; exit code 3).

## Safety rules: dry-run kills, throttle first, kill only what we started

1. **Every kill is dry-run by default.** `kill_mode = dryrun` is the default
   (only `kill_mode = live` enables kills). In dry-run, `farmd` never writes
   `cgroup.kill` and never runs `systemctl stop`; it records
   `WOULD kill <selfplay|train|htc> (kill_mode=dryrun)` and `WOULD stop <units>`
   in the decision log once per blocking episode, and prints a WARNING to its
   journal. Every decision record carries `"kill_mode"`. HTCondor's execute
   template sets `PREEMPT = False`, so HTCondor never evicts either.
2. **Throttle rather than kill.** Live levers are CPU throttling (`cpu.max`,
   `CPUWeight=idle`) and memory throttling (`MemoryHigh` at 80% of `MemoryMax`).
3. **Kill only what `farmd` started.** Before `kill_mode = live` is re-enabled,
   whole-slice kills must be replaced with per-job container stops targeting only
   containers `farmd` itself launched (see `HANDOFF_PLAN.md` phase 3).
4. **No secrets in git, argv, stdout, or logs.** Pool tokens arrive on stdin or
   live in mode-600 files only.

## Layout

```text
rs/farmd/
  Cargo.toml, Cargo.lock      standalone Rust crate (zero external dependencies)
  src/main.rs, src/policy.rs  governor daemon, CLI, policy engine, 12 unit tests
  HANDOFF_PLAN.md             phased implementation plan (phases 0-7)
  htcondor/                   execute.conf.in (parameterized), farm-level-probe.sh, README.md
  examples/                   cm.conf.example, cm-groups.conf.example, farmd.example.toml
  prototype/                  reference Bash installer, Windows PowerShell helper, host wrappers
  tests/                      unit/stub suites and live measurement harnesses
  jobs/                       synthetic CPU/RAM/GPU acceptance-test loads
```

## Tests (unit and stub-only — safe to run anywhere)

Run from `rs/farmd/`:

```sh
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR="$PWD/target" cargo test   # 12 passed, 0 failed
bash tests/test-leave.sh                                       # 9 passed, 0 failed (stubbed systemctl/podman/cgroups)
bash tests/test-join-htc.sh                                    # 21 passed, 0 failed (stubbed systemctl/podman/cargo/tarball)
python3 tests/test-measure.py                                  # 2 passed, 0 failed (stubbed condor_submit/condor_q/history)
mypy --strict tests/start-time.py tests/share-report.py tests/test-measure.py
```

## Prototype status at handoff (December 9, 2026)

| Component | Status | Evidence / Notes |
|---|---|---|
| Governor decision policy (`src/policy.rs`) | **DONE / TESTED** | 10 Rust unit tests pass; live-verified on Windows/WSL2 and native Fedora Linux (log-only). |
| Dry-run kill safety (`kill_mode = dryrun`, `PREEMPT = False`) | **DONE / TESTED** | 2 Rust unit tests (`kill_tests`); default in code and template; live-verified on Linux. |
| Governor daemon + CLI (`src/main.rs`) | **DONE / TESTED** | Live-verified (0.55% of 1 CPU on WSL2; active log-only on Linux). Phase 0 parameterizes report timezone and dedupes CI `procs={n}` log churn. |
| Safe `leave` guard (`prototype/setup/farm-setup.sh`) | **DONE / STUBBED** | Refuses while `farm-ci.slice` or HTCondor `jobs/` is populated (fail-closed); `test-leave.sh` 9/9. |
| Host installer `join --htcondor --log-only` + `doctor` | **DONE / TESTED** | `test-join-htc.sh` 21/21 (stubs) AND live-verified on native Fedora Linux (AlmaLinux 10 HTCondor 25.0.15 tarball ran `condor_version` cleanly). |
| Pool token hand-over (`token` subcommand) | **DONE / STUBBED** | `test-join-htc.sh` verifies stdin-only mode-600 storage and secret non-leakage. |
| Windows session helper (`prototype/windows/farm-helper.ps1`) | **DONE / TESTED** | Live-verified on Windows/WSL2; to be ported into native Windows `farmd` in phase 6. |
| HTCondor execute template + probe (`htcondor/`) | **DONE / TESTED** | Parameterized (`@CONDOR_HOST@`, `@TRUST_DOMAIN@`, `@UID_DOMAIN@`); live-verified on WSL2 and installed on Fedora. |
| Measurement scripts (`tests/start-time.py`, `share-report.py`) | **STUBBED** | `test-measure.py` 2/2 + `mypy --strict` pass; phase 0 turns project/group/target into CLI flags. |
| Single static `farmd` binary (`bootstrap`/`register`/`run`/`uninstall`, Linux + Windows) | **MISSING** | Phases 1 & 6 in `HANDOFF_PLAN.md`. |
| Containerized HTCondor execute daemon managed by `farmd` | **MISSING** | Phase 2 in `HANDOFF_PLAN.md`. |
| Per-job container kill isolation | **MISSING** | Phase 3 in `HANDOFF_PLAN.md`. |
| Worker registration + single-thread speed benchmark + timeout multiplier | **MISSING** | Phase 4 in `HANDOFF_PLAN.md`. |
| Native Linux desktop presence helper (`logind` / D-Bus) | **MISSING** | Phase 5 in `HANDOFF_PLAN.md`. |
| Non-SSH token enrollment + `submit`/`status` wrappers | **MISSING** | Phase 7 in `HANDOFF_PLAN.md`. |
