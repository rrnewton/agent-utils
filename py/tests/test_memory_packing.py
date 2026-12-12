"""Modeled in-run memory packing for #1592 dagrun-scheduler-memory-admission.

The fixtures use file barriers, not elapsed time: a step announces that it
started and then waits until the test releases it.  Scheduler state read
under its lock distinguishes "not admitted" from "admitted but slow to
spawn", which a started-file check alone cannot do.
"""

from __future__ import annotations

import argparse
import shlex
import threading
import time
from pathlib import Path

import pytest

from dagrun import DagConfig, ResourceHint, RunResult, Step, dag_to_json
from dagrun.cgroup import Cgroups, NoopCgroups
from dagrun.cli import _clamp_max_mem_to_outer_scope, _select_max_steps, main
from dagrun.model import StepClass
from dagrun.scheduler import Runner, run_dag_limited
from dagrun.sizing import jobs_for_budget

_DEADLINE_S = 30.0


def _barrier_cmd(tmp_path: Path, job: str) -> str:
    started = shlex.quote(str(tmp_path / f"{job}.started"))
    release = shlex.quote(str(tmp_path / f"{job}.release"))
    # The bound only keeps a failed run from wedging the suite; the test
    # releases every barrier in a finally block long before it can fire.
    return (
        f"touch {started}; "
        f"for _ in $(seq 1 6000); do [ -e {release} ] && exit 0; sleep 0.01; done; "
        "exit 9"
    )


def _step(
    tmp_path: Path, job: str, cap: int, *, cmd: str | None = None
) -> Step:
    return Step(
        "g",
        job,
        "",
        _barrier_cmd(tmp_path, job) if cmd is None else cmd,
        hint=ResourceHint(hard_mem_max_bytes=cap),
    )


def _cfg(
    steps: tuple[Step, ...], *, floor: int = 0, safety: float = 1.0
) -> DagConfig:
    return DagConfig(
        steps=steps,
        mem_cap_factor=1.0,
        mem_cap_floor_bytes=floor,
        outer_mem_safety_factor=safety,
    )


def _runner(
    cfg: DagConfig,
    *,
    budget: int | None,
    order: list[str],
    keep_going: bool = False,
    max_cpus: int = 4,
) -> Runner:
    return Runner(
        cfg,
        max_steps=4,
        max_cpus=max_cpus,
        cgroups=NoopCgroups(),
        verbosity=0,
        order=order,
        keep_going=keep_going,
        max_mem_bytes=budget,
    )


def _start(runner: Runner) -> tuple[threading.Thread, list[bool]]:
    box: list[bool] = []
    thread = threading.Thread(target=lambda: box.append(runner.run()), daemon=True)
    thread.start()
    return thread, box


def _wait_started(tmp_path: Path, *jobs: str) -> None:
    deadline = time.monotonic() + _DEADLINE_S
    while not all((tmp_path / f"{job}.started").exists() for job in jobs):
        assert time.monotonic() < deadline, f"steps never started: {jobs}"
        time.sleep(0.01)


def _wait_active(runner: Runner, count: int) -> None:
    # A child can touch its barrier before its supervisor registers the
    # Popen, so the measured-concurrency count needs its own rendezvous.
    deadline = time.monotonic() + _DEADLINE_S
    while True:
        with runner.lock:
            if runner.active_processes == count:
                return
        assert time.monotonic() < deadline, f"active processes never reached {count}"
        time.sleep(0.01)


def _release(tmp_path: Path, *jobs: str) -> None:
    for job in jobs:
        (tmp_path / f"{job}.release").touch()


def _finish(thread: threading.Thread, box: list[bool]) -> bool:
    thread.join(timeout=_DEADLINE_S)
    assert not thread.is_alive(), "runner.run() did not return"
    assert len(box) == 1
    return box[0]


def test_light_steps_backfill_around_a_memory_blocked_step(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # Budget 10 with caps 6, 5, 2, 2: the worst pair, 6 + 5,
    # busts the budget, so the static planning count is one.  The
    # actual running set 6 + 2 + 2 fits exactly.
    jobs = ("six", "five", "two-a", "two-b")
    cfg = _cfg(
        tuple(
            _step(tmp_path, job, cap)
            for job, cap in zip(jobs, (6, 5, 2, 2), strict=True)
        )
    )
    assert jobs_for_budget(cfg, 10) == (1, 6)
    runner = _runner(cfg, budget=10, order=[f"g.{job}" for job in jobs])
    thread, box = _start(runner)
    try:
        _wait_started(tmp_path, "six", "two-a", "two-b")
        with runner.lock:
            assert runner.running == {"g.six", "g.two-a", "g.two-b"}
            assert runner.memory_reserved_bytes == {
                "g.six": 6,
                "g.two-a": 2,
                "g.two-b": 2,
            }
        assert not (tmp_path / "five.started").exists()
        _wait_active(runner, 3)
        _release(tmp_path, "six", "two-a", "two-b")
        _wait_started(tmp_path, "five")
        _release(tmp_path, "five")
        assert _finish(thread, box)
    finally:
        _release(tmp_path, *jobs)
        thread.join(timeout=_DEADLINE_S)
    assert runner.memory_reserved_bytes == {}
    assert runner.result().max_concurrent_steps == 3
    out = capsys.readouterr().out
    assert out.count("[g.five] WAIT memory:") == 1
    assert (
        "[g.five] WAIT memory: modeled footprint 11 bytes "
        "(running caps 6 bytes + step cap 5 bytes, with floor/safety) does not fit budget 10 bytes"
    ) in out


def test_absent_budget_admits_the_same_steps_unchanged(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    jobs = ("six", "five", "two-a", "two-b")
    cfg = _cfg(
        tuple(
            _step(tmp_path, job, cap)
            for job, cap in zip(jobs, (6, 5, 2, 2), strict=True)
        )
    )
    runner = _runner(cfg, budget=None, order=[f"g.{job}" for job in jobs])
    thread, box = _start(runner)
    try:
        _wait_started(tmp_path, *jobs)
        with runner.lock:
            assert runner.running == {f"g.{job}" for job in jobs}
            assert runner.memory_reserved_bytes == {}
        _release(tmp_path, *jobs)
        assert _finish(thread, box)
    finally:
        _release(tmp_path, *jobs)
        thread.join(timeout=_DEADLINE_S)
    assert "WAIT memory" not in capsys.readouterr().out


def test_safety_factor_bounds_the_actual_running_set(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # Raw caps 3 + 3 fit budget 10, but the existing footprint function
    # applies the outer safety factor first: 2 x 6 = 12 does not.
    cfg = _cfg(
        (_step(tmp_path, "first", 3), _step(tmp_path, "second", 3)),
        safety=2.0,
    )
    runner = _runner(cfg, budget=10, order=["g.first", "g.second"])
    thread, box = _start(runner)
    try:
        _wait_started(tmp_path, "first")
        with runner.lock:
            assert runner.running == {"g.first"}
            assert runner.memory_reserved_bytes == {"g.first": 3}
        _release(tmp_path, "first")
        _wait_started(tmp_path, "second")
        _release(tmp_path, "second")
        assert _finish(thread, box)
    finally:
        _release(tmp_path, "first", "second")
        thread.join(timeout=_DEADLINE_S)
    out = capsys.readouterr().out
    assert out.count("[g.second] WAIT memory:") == 1
    assert "modeled footprint 12 bytes" in out


def test_footprint_floor_is_a_lower_bound_not_an_addend(tmp_path: Path) -> None:
    # max(floor 9, caps 6 + 4) = 10 fits; charging the floor on top of
    # the caps would refuse a set the planning footprint admits.
    cfg = _cfg(
        (_step(tmp_path, "six", 6), _step(tmp_path, "four", 4)), floor=9
    )
    runner = _runner(cfg, budget=10, order=["g.six", "g.four"])
    thread, box = _start(runner)
    try:
        _wait_started(tmp_path, "six", "four")
        with runner.lock:
            assert runner.memory_reserved_bytes == {"g.six": 6, "g.four": 4}
        _release(tmp_path, "six", "four")
        assert _finish(thread, box)
    finally:
        _release(tmp_path, "six", "four")
        thread.join(timeout=_DEADLINE_S)


def test_reservation_uses_the_width_scaled_cap(tmp_path: Path) -> None:
    # A CPU-bound 2-byte baseline at width 8 reserves 4, exactly the cap
    # spawn enforces, so 4 + 5 busts budget 8 where the unscaled 2 + 5
    # would have fitted.
    wide = Step(
        "g",
        "wide",
        "",
        _barrier_cmd(tmp_path, "wide"),
        hint=ResourceHint(
            rss_baseline_bytes=2,
            classification=StepClass.CPU_BOUND,
            preferred_inner_jobs=8,
        ),
        jobs_flag="",
    )
    cfg = _cfg((wide, _step(tmp_path, "five", 5)))
    runner = _runner(cfg, budget=8, order=["g.wide", "g.five"], max_cpus=8)
    thread, box = _start(runner)
    try:
        _wait_started(tmp_path, "wide")
        with runner.lock:
            assert runner.running == {"g.wide"}
            assert runner.memory_reserved_bytes == {"g.wide": 4}
        _release(tmp_path, "wide")
        _wait_started(tmp_path, "five")
        _release(tmp_path, "five")
        assert _finish(thread, box)
    finally:
        _release(tmp_path, "wide", "five")
        thread.join(timeout=_DEADLINE_S)


def test_spawn_failure_retires_its_reservation_exactly_once(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # The NUL in the environment makes Popen itself refuse.  Five was
    # blocked by six in the admission scan, so it can run afterwards
    # only if the spawn-failure retire handed the reservation back.
    six = Step(
        "g",
        "six",
        "",
        "true",
        env={"BAD": "embedded\0nul"},
        hint=ResourceHint(hard_mem_max_bytes=6),
    )
    cfg = _cfg((six, _step(tmp_path, "five", 5, cmd="true")))
    runner = _runner(
        cfg, budget=10, order=["g.six", "g.five"], keep_going=True
    )
    assert not runner.run()
    outcomes = {outcome.tag: outcome for outcome in runner.result().outcomes}
    assert "spawn failed" in outcomes["g.six"].summary
    assert outcomes["g.five"].ok
    assert runner.memory_reserved_bytes == {}
    with runner.lock:
        assert not runner._retire(runner.steps["g.six"])
    assert runner.memory_reserved_bytes == {}
    assert capsys.readouterr().out.count("[g.five] WAIT memory:") == 1


def test_infeasible_single_step_is_refused_before_scheduling(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    cfg = _cfg((_step(tmp_path, "eleven", 11, cmd="true"),))
    ns = argparse.Namespace(max_steps=4, max_mem="10")
    assert _select_max_steps(cfg, ns, 4) == 0
    assert (
        "REFUSED — minimum runnable footprint 11 bytes cannot fit safely "
        "within budget 10 bytes"
    ) in capsys.readouterr().err


def test_cli_threads_the_effective_and_inherited_budget(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    jobs = ("six", "five", "two-a", "two-b")
    cfg = _cfg(
        tuple(
            _step(tmp_path, job, cap, cmd="true")
            for job, cap in zip(jobs, (6, 5, 2, 2), strict=True)
        )
    )
    dag = tmp_path / "dag.json"
    dag.write_text(dag_to_json(cfg), encoding="utf-8")
    observed: list[dict[str, object]] = []
    floors: list[int] = []

    def fake_run(sized: DagConfig, **kwargs: object) -> RunResult:
        floors.append(sized.mem_cap_floor_bytes)
        observed.append(kwargs)
        return RunResult(ok=True, wall_s=0.0)

    monkeypatch.setattr("dagrun.cli.run_dag_limited", fake_run)
    common = [
        "run",
        "--dag",
        str(dag),
        "--max-steps",
        "4",
        "--max-cpus",
        "4",
        "--unsafe-no-cgroups",
        "--no-profile",
        "--no-profile-feedback",
        "--quiet",
    ]
    assert main([*common, "--max-mem", "10"]) == 0
    monkeypatch.setattr(
        "dagrun.cli._inherited_delegated_limits", lambda: (4, 10, None)
    )
    # A floor above the inherited ceiling is bounded to it before
    # planning, so packing must read the clamped floor, not the authored
    # one that would make every step infeasible alone.
    dag.write_text(
        dag_to_json(_cfg(cfg.steps, floor=100)), encoding="utf-8"
    )
    assert main(common) == 0
    assert floors == [0, 10]
    # The static planning count is one in both runs, but the runtime
    # ceiling stays the caller's four and packing gets the same budget.
    assert [call["max_steps"] for call in observed] == [4, 4]
    assert [call["max_mem_bytes"] for call in observed] == [10, 10]
    err = capsys.readouterr().err
    assert err.count("modeled static ceiling 1 active steps") == 2
    assert err.count("final --max-steps 4") == 2


def test_library_keyword_reaches_the_scheduler(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # The barrier tests drive Runner and the CLI test captures the call,
    # so pin the link between them: without the keyword reaching the
    # ready loop there is no WAIT line to count.
    six = Step(
        "g",
        "six",
        "",
        "true",
        env={"BAD": "embedded\0nul"},
        hint=ResourceHint(hard_mem_max_bytes=6),
    )
    cfg = _cfg((six, _step(tmp_path, "five", 5, cmd="true")))
    result = run_dag_limited(
        cfg,
        max_steps=4,
        max_cpus=4,
        verbosity=0,
        order=["g.six", "g.five"],
        keep_going=True,
        max_mem_bytes=10,
    )
    assert not result.ok
    assert capsys.readouterr().out.count("[g.five] WAIT memory:") == 1


def test_verified_outer_scope_clamps_planning_and_packing(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # --max-mem only tightens the derived host boundary, so the live scope
    # can be smaller than the request. The smaller number must govern the
    # planning line and the scheduler, not only the kernel.
    manager = Cgroups()
    manager.verified_outer_memory_max_bytes = 10
    assert _clamp_max_mem_to_outer_scope(None, manager) is None
    assert _clamp_max_mem_to_outer_scope(100, None) == 100
    assert _clamp_max_mem_to_outer_scope(10, manager) == 10
    cfg = _cfg(
        (
            _step(tmp_path, "six", 6, cmd="true"),
            _step(tmp_path, "five", 5, cmd="true"),
        )
    )
    dag = tmp_path / "dag.json"
    dag.write_text(dag_to_json(cfg), encoding="utf-8")
    observed: list[dict[str, object]] = []

    def fake_run(_sized: DagConfig, **kwargs: object) -> RunResult:
        observed.append(kwargs)
        return RunResult(ok=True, wall_s=0.0)

    monkeypatch.setattr("dagrun.cli.run_dag_limited", fake_run)
    monkeypatch.setattr(
        "dagrun.cli._resolve_cgroup_manager", lambda *_a, **_k: (manager, 0)
    )
    assert (
        main(
            [
                "run",
                "--dag",
                str(dag),
                "--max-steps",
                "4",
                "--max-cpus",
                "4",
                "--max-mem",
                "100",
                "--no-profile",
                "--no-profile-feedback",
                "--quiet",
            ]
        )
        == 0
    )
    assert [call["max_mem_bytes"] for call in observed] == [10]
    err = capsys.readouterr().err
    assert "verified outer scope MemoryMax 10 bytes" in err
    assert "effective --max-mem 10 bytes -> modeled static ceiling 1" in err
