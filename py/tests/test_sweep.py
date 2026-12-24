"""Pure planning tests for graph-wide parallel-scaling sweeps, and the workload they run."""

from __future__ import annotations

import dataclasses
import importlib.util
import json
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path
from types import ModuleType

import pytest

from dagrun.model import CmdType, Step
from dagrun.sweep import (
    CpuTopology,
    WidthSource,
    cpu_topology_from_core_ids,
    detect_cpu_topology,
    initial_widths,
    labeled_width_grid_for_pass,
    limit_topology,
    parse_target_duration,
    parse_widths,
    refine_width_grid,
    stable_topological_steps,
    workload_digest,
    width_grid_for_pass,
)


def test_stable_topological_order_preserves_ready_registration_order() -> None:
    steps = (
        Step("g", "independent", "", "true"),
        Step("g", "leaf", "", "true", deps=["g.root"]),
        Step("g", "root", "", "true"),
        Step("g", "after-independent", "", "true", deps=["g.independent"]),
    )

    ordered = stable_topological_steps(steps)

    assert [step.tag for step in ordered] == [
        "g.independent",
        "g.root",
        "g.leaf",
        "g.after-independent",
    ]


@pytest.mark.parametrize(
    ("steps", "message"),
    [
        (
            (Step("g", "same", "", "true"), Step("g", "same", "", "true")),
            "duplicate step tag",
        ),
        ((Step("g", "a", "", "true", deps=["g.missing"]),), "unknown dependencies"),
        (
            (
                Step("g", "a", "", "true", deps=["g.b"]),
                Step("g", "b", "", "true", deps=["g.a"]),
            ),
            "dependency cycle",
        ),
    ],
)
def test_stable_topological_order_rejects_invalid_graphs(
    steps: tuple[Step, ...], message: str
) -> None:
    with pytest.raises(ValueError, match=message):
        stable_topological_steps(steps)


def test_workload_digest_is_stable_and_sensitive_to_execution_inputs() -> None:
    step = Step(
        "g",
        "j",
        "",
        "echo hi",
        env={"B": "2", "A": "1"},
        jobs_flag="--workers=",
        jobs_env="N",
    )

    assert workload_digest(step, "-j", "") == "424d54398eaf4baa"
    reordered = Step(
        "g",
        "j",
        "",
        "echo hi",
        env={"A": "1", "B": "2"},
        jobs_flag="--workers=",
        jobs_env="N",
    )
    assert workload_digest(reordered, "-j", "") == "424d54398eaf4baa"
    changed = dataclasses.replace(step, cmd="echo changed")
    assert workload_digest(changed, "-j", "") != "424d54398eaf4baa"
    typed = dataclasses.replace(step, cmdtype=CmdType.GENERIC_WITH_FLAG)
    assert workload_digest(typed, "-j", "") != "424d54398eaf4baa"


def test_cpu_topology_counts_only_allowed_logical_cpus() -> None:
    # CPUs 0/4 and 1/5 are SMT siblings. The affinity excludes 4, so three allowed threads expose
    # three represented physical cores even though the host-wide map contains four threads.
    topology = cpu_topology_from_core_ids(
        (0, 1, 2),
        {0: (0, 0), 4: (0, 0), 1: (0, 1), 5: (0, 1), 2: (0, 2)},
    )

    assert topology.allowed_logical_cpus == (0, 1, 2)
    assert topology.logical_thread_count == 3
    assert topology.physical_core_count == 3


def test_cpu_topology_does_not_guess_from_partial_core_ids() -> None:
    topology = cpu_topology_from_core_ids((3, 7), {3: (0, 1)})

    assert topology.logical_thread_count == 2
    assert topology.physical_core_count is None


def _write_topology(root: Path, cpu: int, package: int, core: int) -> None:
    directory = root / f"cpu{cpu}" / "topology"
    directory.mkdir(parents=True)
    (directory / "physical_package_id").write_text(f"{package}\n", encoding="ascii")
    (directory / "core_id").write_text(f"{core}\n", encoding="ascii")


def test_detect_cpu_topology_reads_injected_sysfs_and_affinity(tmp_path: Path) -> None:
    _write_topology(tmp_path, 2, 0, 7)
    _write_topology(tmp_path, 6, 0, 7)
    _write_topology(tmp_path, 9, 1, 3)
    # cpu99 exists nowhere and is outside the injected affinity, so it is irrelevant.

    topology = detect_cpu_topology((9, 2, 6), sysfs_root=tmp_path)

    assert topology.allowed_logical_cpus == (2, 6, 9)
    assert topology.logical_thread_count == 3
    assert topology.physical_core_count == 2


def test_initial_widths_match_316_thread_158_core_machine() -> None:
    topology = CpuTopology(tuple(range(316)), physical_core_count=158)

    assert initial_widths(topology) == (1, 2, 4, 8, 16, 32, 64, 128, 158, 316)


def test_limit_topology_caps_logical_and_physical_counts() -> None:
    topology = CpuTopology(tuple(range(316)), physical_core_count=158)

    quota_limited = limit_topology(topology, 64)

    assert quota_limited.logical_thread_count == 64
    assert quota_limited.physical_core_count == 64
    assert initial_widths(quota_limited) == (1, 2, 4, 8, 16, 32, 64)


def test_limit_topology_keeps_unknown_physical_count_unknown() -> None:
    topology = CpuTopology(tuple(range(32)), physical_core_count=None)

    limited = limit_topology(topology, 12)

    assert limited.logical_thread_count == 12
    assert limited.physical_core_count is None
    assert limit_topology(topology, 64) is topology


def test_limit_topology_rejects_nonpositive_budget() -> None:
    with pytest.raises(ValueError, match="logical CPU limit must be positive"):
        limit_topology(CpuTopology((0,), physical_core_count=1), 0)


def test_initial_width_labels_retain_overlapping_reasons() -> None:
    topology = CpuTopology(tuple(range(16)), physical_core_count=8)
    points = {point.inner_jobs: point for point in labeled_width_grid_for_pass(topology, 1)}

    assert points[1].source_label == "power-of-two"
    assert points[8].sources == (WidthSource.POWER_OF_TWO, WidthSource.PHYSICAL_CORES)
    assert points[8].source_label == "power-of-two+physical-cores"
    assert points[16].source_label == "logical-threads"
    assert all(point.introduced_in_pass == 1 for point in points.values())


def test_explicit_width_source_has_a_stable_label() -> None:
    assert WidthSource.EXPLICIT.value == "explicit"


def test_unknown_physical_topology_uses_powers_through_logical_limit() -> None:
    topology = CpuTopology(tuple(range(12)), physical_core_count=None)

    assert initial_widths(topology) == (1, 2, 4, 8, 12)


def test_second_pass_is_the_cumulative_midpoint_grid() -> None:
    first = (1, 2, 4, 8, 16, 32, 64, 128, 158, 316)

    assert refine_width_grid(first) == (
        1,
        2,
        3,
        4,
        6,
        8,
        12,
        16,
        24,
        32,
        48,
        64,
        96,
        128,
        143,
        158,
        237,
        316,
    )
    assert width_grid_for_pass(first, 2) == refine_width_grid(first)


def test_later_passes_retain_width_origin_and_introduction_pass() -> None:
    topology = CpuTopology(tuple(range(8)), physical_core_count=4)

    second = {point.inner_jobs: point for point in labeled_width_grid_for_pass(topology, 2)}
    third = {point.inner_jobs: point for point in labeled_width_grid_for_pass(topology, 3)}

    assert tuple(second) == (1, 2, 3, 4, 6, 8)
    assert second[3].source_label == "midpoint"
    assert second[3].introduced_in_pass == 2
    assert third[3].introduced_in_pass == 2
    assert third[5].introduced_in_pass == 3
    assert third[4].source_label == "power-of-two+physical-cores"


def test_refinement_reaches_a_fixed_point_when_every_width_is_present() -> None:
    assert refine_width_grid((1, 2, 3, 4)) == (1, 2, 3, 4)
    assert width_grid_for_pass((1, 4), 3) == (1, 2, 3, 4)
    assert width_grid_for_pass((1, 4), 20) == (1, 2, 3, 4)


@pytest.mark.parametrize(
    ("raw", "widths"),
    [
        ("4", (1, 2, 3, 4)),
        ("2..4", (2, 3, 4)),
        ("1,4,8", (1, 4, 8)),
        ("1,3..5,8,3", (1, 3, 4, 5, 8)),
    ],
)
def test_parse_widths_supports_legacy_ranges_and_sparse_target_grids(
    raw: str, widths: tuple[int, ...]
) -> None:
    assert parse_widths(raw) == widths


@pytest.mark.parametrize("raw", ["", "0", "5..2", "1,,4", "1,two", "1..2..3"])
def test_parse_widths_rejects_invalid_specs(raw: str) -> None:
    with pytest.raises(ValueError, match="invalid --jobs"):
        parse_widths(raw)


@pytest.mark.parametrize(
    ("raw", "seconds"),
    [
        ("0", 0.0),
        ("0s", 0.0),
        ("250ms", 0.25),
        ("1", 1.0),
        ("1.5s", 1.5),
        ("2m", 120.0),
        ("1.25H", 4500.0),
    ],
)
def test_parse_target_duration(raw: str, seconds: float) -> None:
    assert parse_target_duration(raw) == seconds


@pytest.mark.parametrize("raw", ["", "-1s", "nan", "inf", "1 day", "1m30s"])
def test_parse_target_duration_rejects_negative_nonfinite_or_malformed(raw: str) -> None:
    with pytest.raises(ValueError, match="invalid --target-time"):
        parse_target_duration(raw)


# The shipped scaling workload (examples/dagrun-scaling-workload.py), which
# example 07 runs at every width a sweep plans. Its checksums depend only on
# the shape, so these cases pin them exactly, and its command line refuses a
# shape it won't run rather than clamping it into a measurement (#3431
# scaling-workload-cli).

WORKLOAD = Path(__file__).resolve().parents[2] / "examples" / "dagrun-scaling-workload.py"


def _load_workload() -> ModuleType:
    spec = importlib.util.spec_from_file_location("_dagrun_scaling_workload_test", WORKLOAD)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _workload_run(*words: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(WORKLOAD), *words],
        capture_output=True,
        text=True,
        timeout=60,
    )


@pytest.mark.parametrize("word", ["-h", "--help"])
def test_scaling_workload_help_runs_nothing(word: str) -> None:
    done = _workload_run(word)
    assert done.returncode == 0, done.stderr
    assert done.stderr == ""
    assert "30000000" in done.stdout
    assert "Exit codes:" in done.stdout
    assert not done.stdout.startswith("kind=")


@pytest.mark.parametrize(
    ("kind", "jobs", "work", "memory", "active", "checksum"),
    [
        ("parallel", 1, 10, 0, 1, "c882006a096e9370"),
        ("parallel", 4, 100, 0, 4, "f4d8e3d20ace13fb"),
        ("parallel", 3, 100, 1, 3, "8c7cbfd18e3f9f46"),
        ("four-core", 8, 100, 0, 4, "f4d8e3d20ace13fb"),
        ("four-core", 2, 100, 0, 2, "734c2a094213b3fa"),
        ("sequential", 1, 100, 0, 1, "2a954f83ced29dfa"),
        ("sequential", 4, 100, 0, 1, "6762175cec1bac6e"),
        ("parallel", 1, 0, 0, 1, "0000000000000001"),
    ],
)
def test_scaling_workload_text_line_is_unchanged(
    kind: str, jobs: int, work: int, memory: int, active: int, checksum: str
) -> None:
    # The line a sweep's log has always carried, checksum included: nothing
    # about the shapes, the splitting or the memory touch may move.
    done = _workload_run(
        "--kind", kind, "--jobs", str(jobs), "--work", str(work),
        "--memory-per-worker-mib", str(memory),
    )
    assert done.returncode == 0, done.stderr
    assert done.stderr == ""
    assert re.fullmatch(
        rf"kind={kind} requested_jobs={jobs} active_workers={active} "
        rf"work={work} checksum={checksum} pid=[0-9]+\n",
        done.stdout,
    ), done.stdout


def test_scaling_workload_json_names_the_same_shape() -> None:
    done = _workload_run("--kind=sequential", "--jobs=4", "--work", "100",
                         "--memory-per-worker-mib", "0", "--json")
    assert done.returncode == 0, done.stderr
    document = json.loads(done.stdout)
    pid = document.pop("pid")
    assert isinstance(pid, int) and pid > 0
    assert document == {
        "schema": "dagrun-scaling-workload/v1",
        "kind": "sequential",
        "requested_jobs": 4,
        "active_workers": 1,
        "work": 100,
        "memory_per_worker_mib": 0,
        "checksum": "6762175cec1bac6e",
    }


def test_scaling_workload_defaults_and_spellings() -> None:
    workload = _load_workload()
    options = workload._parse(["--kind", "parallel", "--jobs", "4"])
    assert (options.work, options.memory_per_worker_mib, options.as_json) == (30_000_000, 1, False)
    # Leading zeros aren't digits of the value, however many of them arrive.
    padded = workload._parse(["--kind=parallel", "--jobs", "0" * 5000 + "4", "--work=00010"])
    assert (padded.jobs, padded.work) == (4, 10)
    assert workload._parse(["--kind", "parallel", "--jobs", "4096"]).jobs == 4096


@pytest.mark.parametrize(
    ("words", "message"),
    [
        (("--kind", "parallel", "--jobs", "1", "--work", "-5"), "--work may not be negative"),
        (("--kind", "parallel", "--jobs", "1", "--memory-per-worker-mib", "-3"),
         "--memory-per-worker-mib may not be negative"),
        (("--kind", "parallel", "--jobs", "0"), "--jobs must be positive"),
        (("--kind", "parallel", "--jobs", "-1"), "--jobs must be positive"),
        (("--kind", "parallel", "--jobs", "4097"), "--jobs may be at most 4096"),
        (("--kind", "parallel", "--jobs", "9" * 5000), "--jobs has too many digits"),
        (("--kin", "parallel", "--jobs", "1"), "doesn't take '--kin'"),
        (("--kind", "parallel", "--kind", "sequential", "--jobs", "1"),
         "--kind was given more than once"),
        (("--kind", "parallel", "--jobs", "1", "--jobs=2"), "--jobs was given more than once"),
        (("--kind", "parallel", "--jobs", "1", "--json", "--json"),
         "--json was given more than once"),
        (("--help", "extra"), "help takes no other arguments"),
        (("--kind", "parallel", "--jobs", "1", "extra"), "doesn't take 'extra'"),
        (("--", "--kind", "parallel"), "doesn't take '--'"),
        (("--kind", "wide", "--jobs", "1"), "--kind must be one of parallel"),
        (("--jobs", "1"), "the workload needs --kind"),
        (("--kind", "parallel"), "the workload needs --jobs"),
        ((), "the workload needs --kind and --jobs"),
        (("--kind", "parallel", "--jobs"), "--jobs needs a value"),
        (("--kind", "parallel", "--jobs", "1", "--json=yes"), "--json takes no value"),
        (("--kind", "parallel", "--jobs", "1.5"), "plain decimal digits"),
        (("--kind", "parallel", "--jobs", "+1"), "plain decimal digits"),
        (("--kind", "parallel", "--jobs", "1_0"), "plain decimal digits"),
        (("--kind", "parallel", "--jobs", " 1 "), "plain decimal digits"),
        (("--kind", "parallel", "--jobs", "١"), "plain decimal digits"),
        (("--kind", "parallel", "--jobs="), "plain decimal digits"),
    ],
)
def test_scaling_workload_refuses_a_line_it_doesnt_take(
    words: tuple[str, ...], message: str
) -> None:
    done = _workload_run(*words)
    assert done.returncode == 2, (done.stdout, done.stderr)
    assert message in done.stderr
    assert "Traceback" not in done.stderr
    if "--json" not in words:
        assert done.stdout == ""


def test_scaling_workload_json_refusal_needs_an_exact_flag() -> None:
    done = _workload_run("--bogus", "--json")
    assert done.returncode == 2
    document = json.loads(done.stdout)
    assert document["schema"] == "dagrun-scaling-workload-error/v1"
    assert document["exit_code"] == 2
    assert "doesn't take '--bogus'" in document["message"]
    # A --json somebody handed --kind as its value isn't a flag.
    swallowed = _workload_run("--kind", "--json", "--jobs", "1")
    assert swallowed.returncode == 2
    assert swallowed.stdout == ""
    assert "--kind must be one of" in swallowed.stderr


@pytest.mark.parametrize(
    ("kind", "jobs", "work", "memory"),
    [
        ("parallel", 1, -5, 0),
        ("parallel", 1, 10, -1),
        ("parallel", 0, 10, 0),
        ("parallel", 4097, 10, 0),
        ("parallel", True, 10, 0),
        ("wide", 1, 10, 0),
    ],
)
def test_scaling_workload_library_refuses_the_same_shapes(
    kind: str, jobs: int, work: int, memory: int
) -> None:
    with pytest.raises(ValueError):
        _load_workload().run(kind, jobs, work, memory)


def test_scaling_workload_memory_it_cant_have_is_exit_1() -> None:
    done = _workload_run("--kind", "parallel", "--jobs", "1", "--work", "0",
                         "--memory-per-worker-mib", "1" + "0" * 30, "--json")
    assert done.returncode == 1, (done.stdout, done.stderr)
    assert json.loads(done.stdout)["exit_code"] == 1
    assert "Traceback" not in done.stderr


def test_scaling_workload_unwritable_stdout_refuses_before_the_work() -> None:
    # The work would run for far longer than the timeout, so finishing at
    # all is the evidence that stdout was judged first.
    descriptor = os.open(WORKLOAD, os.O_RDONLY)
    try:
        done = subprocess.run(
            [sys.executable, str(WORKLOAD), "--kind", "parallel", "--jobs", "1",
             "--work", "1000000000000"],
            stdout=descriptor, stderr=subprocess.PIPE, text=True, timeout=30,
        )
    finally:
        os.close(descriptor)
    assert done.returncode == 2
    assert "cannot write the answer to stdout" in done.stderr


def test_scaling_workload_interrupt_is_130() -> None:
    process = subprocess.Popen(
        [sys.executable, str(WORKLOAD), "--kind", "parallel", "--jobs", "2",
         "--work", "1000000000000", "--json"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    try:
        # Wait on the condition, not the clock: the pool's workers stand
        # once the workload is really running, and a signal before that
        # would land in the interpreter's own startup.
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            parents = []
            for path in Path("/proc").glob("[0-9]*/status"):
                try:
                    parents.append(path.read_text(encoding="utf-8").split("PPid:")[1].split()[0])
                except (OSError, IndexError):
                    continue
            if str(process.pid) in parents:
                break
            time.sleep(0.01)
        process.send_signal(signal.SIGINT)
        stdout, stderr = process.communicate(timeout=30)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate(timeout=30)
    assert process.returncode == 130, (stdout, stderr)
    assert json.loads(stdout)["exit_code"] == 130
