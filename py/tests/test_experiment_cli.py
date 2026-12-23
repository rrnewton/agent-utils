"""Tests for the CLI parsing helpers, the breach-precedence classifier, and the dry plan-round
path (which needs no cgroups). Exercises requirement 4 (a clean kill that NAMES the breach)."""

from __future__ import annotations

import argparse
import json
import re
import sys
import types
from dataclasses import fields
from pathlib import Path
from typing import cast

import pytest

from dagrun import StepOutcome

from parallel_experiment_runner.cli import (
    _LIMIT_FIELDS,
    _MULTI_VALUE_FLAGS,
    _VALUE_FLAGS,
    _default_slice,
    _spec_from_args,
    _spec_from_file,
    build_parser,
    main,
    parse_seeds,
)
from parallel_experiment_runner import calibrate, execute
from parallel_experiment_runner.calibrate import LiveCapacity
from parallel_experiment_runner.execute import SweepResult, _classify_outcome
from parallel_experiment_runner.model import (
    STATUS_CANCELLED,
    STATUS_CPU_TIMEOUT,
    STATUS_HIT,
    STATUS_MEMORY_CAP,
    STATUS_PIDS_CAP,
    STATUS_TIMEOUT,
    STATUS_UNKNOWN,
    CostEstimate,
    ExperimentSpec,
    HitCondition,
    ResourceSlice,
    RoundResult,
    SeedOutcome,
    WorkerLimits,
)


def test_parse_seeds_ranges_singletons_order() -> None:
    assert parse_seeds("0-4,10,20-22") == (0, 1, 2, 3, 4, 10, 20, 21, 22)


def test_parse_seeds_single() -> None:
    assert parse_seeds("7") == (7,)


def test_parse_seeds_rejects_reversed_range() -> None:
    with pytest.raises(ValueError):
        parse_seeds("5-1")


def test_parse_seeds_rejects_empty() -> None:
    with pytest.raises(ValueError):
        parse_seeds(" , ")


def _spec(**kw: object) -> ExperimentSpec:
    base: dict[str, object] = {
        "name": "s",
        "command": ("run", "{seed}"),
        "worker_limits": WorkerLimits(cpu_cores=1, memory_bytes=4096, cpu_timeout_s=3, wall_timeout_s=60),
        "hit": HitCondition(hit_exit_codes=(0,)),
    }
    base.update(kw)
    return ExperimentSpec(**base)  # type: ignore[arg-type]


def _outcome(returncode: int = 0, *, aborted: bool = False, pids_events: int = 0) -> StepOutcome:
    return StepOutcome(
        tag="seed.3", ok=(returncode == 0 and not aborted), duration_s=1.0,
        summary="", returncode=returncode, oomed=False, oom_kills=0, timed_out=False,
        cpu_timed_out=False, aborted=aborted, pids_events=pids_events,
    )


def test_breach_cpu_timeout_named(tmp_path: Path) -> None:
    row = {"cpu_timed_out": True, "cpu.usage_usec": 3_000_000}
    res = _classify_outcome(_spec(), _outcome(returncode=1), row, tmp_path / "seed-3.log")
    assert res.status == STATUS_CPU_TIMEOUT
    assert res.cpu_s == 3.0
    assert "CPU-TIMEOUT" in res.breach and "budget 3s" in res.breach


def test_breach_memory_cap_named(tmp_path: Path) -> None:
    row = {"oom_kills": 1, "peak_bytes": 5000}
    res = _classify_outcome(_spec(), _outcome(returncode=137), row, tmp_path / "seed-3.log")
    assert res.status == STATUS_MEMORY_CAP
    assert "MEMORY-CAP" in res.breach


def test_breach_wall_timeout_named(tmp_path: Path) -> None:
    row = {"timed_out": True, "elapsed_s": 60.0}
    res = _classify_outcome(_spec(), _outcome(returncode=1), row, tmp_path / "seed-3.log")
    assert res.status == STATUS_TIMEOUT
    assert "TIMEOUT" in res.breach


def test_breach_pids_cap_named(tmp_path: Path) -> None:
    # A fork-bomb worker: StepOutcome.pids_events > 0 means forks were denied at the inner
    # pids.max (carried in-memory, deliberately NOT a CSV column).
    spec = _spec(
        worker_limits=WorkerLimits(cpu_cores=1, cpu_timeout_s=3, wall_timeout_s=60, pids_max=64)
    )
    res = _classify_outcome(
        spec, _outcome(returncode=1, pids_events=12), {}, tmp_path / "seed-3.log"
    )
    assert res.status == STATUS_PIDS_CAP
    assert res.is_breach
    assert "PIDS-CAP" in res.breach
    assert "12 fork/clone(s) denied" in res.breach and "pids.max 64" in res.breach


def test_breach_precedence_cancel_beats_cpu_timeout(tmp_path: Path) -> None:
    # An eager-cancel outranks a same-round cpu-timeout signal: a killed sibling is CANCELLED.
    row = {"cpu_timed_out": True, "cpu.usage_usec": 3_000_000}
    res = _classify_outcome(_spec(), _outcome(returncode=1, aborted=True), row, tmp_path / "s.log")
    assert res.status == STATUS_CANCELLED


def test_breach_precedence_oom_beats_pids_cap(tmp_path: Path) -> None:
    # A worker that both OOM-killed and hit its pids cap is reported by the kill-based axis (OOM),
    # which is a more definitive cause than a denied fork.
    row = {"oom_kills": 1, "peak_bytes": 5000}
    spec = _spec(
        worker_limits=WorkerLimits(cpu_cores=1, cpu_timeout_s=3, wall_timeout_s=60, pids_max=64)
    )
    res = _classify_outcome(
        spec, _outcome(returncode=137, pids_events=4), row, tmp_path / "seed-3.log"
    )
    assert res.status == STATUS_MEMORY_CAP


def test_breach_precedence_pids_cap_beats_wall_timeout(tmp_path: Path) -> None:
    # A denied fork is a more specific cause than a plain wall hang, so pids-cap outranks timeout.
    # This is the case the reason-string precedence would MASK (it reaps as TIMEOUT); the
    # in-memory pids_events lets the classifier still name the fork-bomb.
    row = {"timed_out": True, "elapsed_s": 60.0}
    spec = _spec(
        worker_limits=WorkerLimits(cpu_cores=1, cpu_timeout_s=3, wall_timeout_s=60, pids_max=64)
    )
    res = _classify_outcome(
        spec, _outcome(returncode=1, pids_events=3), row, tmp_path / "seed-3.log"
    )
    assert res.status == STATUS_PIDS_CAP


def test_unknown_exit_193_with_matching_log_is_not_a_hit(tmp_path: Path) -> None:
    spec = _spec(hit=HitCondition(regex="DIVERGENCE"))
    log = tmp_path / "seed-3.log"
    log.write_text("DIVERGENCE detected\n")
    res = _classify_outcome(spec, _outcome(returncode=193), {}, log)
    assert res.status == STATUS_UNKNOWN
    assert res.is_hit is False
    assert "UNKNOWN" in res.breach


def test_clean_zero_is_hit_when_default(tmp_path: Path) -> None:
    res = _classify_outcome(_spec(), _outcome(returncode=0), {}, tmp_path / "seed-3.log")
    assert res.status == STATUS_HIT  # default hit condition is exit 0
    assert res.breach == ""


def test_plan_round_dry_runs_without_cgroups(capsys: pytest.CaptureFixture[str]) -> None:
    code = main([
        "plan-round", "--name", "demo", "--seeds", "0-3",
        "--cpu-cores", "1", "--memory", "1G", "--max-concurrency", "2",
        "--slice-cpu", "8", "--slice-memory", "16G", "--slice-disk", "100G",
        "--", "/bin/true", "{seed}",
    ])
    assert code == 0
    out = capsys.readouterr().out
    assert "resolved width:" in out
    assert "profile key:" in out


def test_leading_double_dash_is_stripped_from_command(tmp_path: Path) -> None:
    # argparse REMAINDER keeps a leading "--"; plan-round must not treat it as argv[0].
    code = main([
        "plan-round", "--seeds", "0", "--slice-cpu", "4", "--slice-memory", "8G",
        "--slice-disk", "50G", "--", "echo", "{seed}",
    ])
    assert code == 0


def _parsed_spec(*extra: str) -> ExperimentSpec:
    ns = build_parser().parse_args(
        ["run", "--name", "s", "--seeds", "0", *extra, "--", "run", "{seed}"]
    )
    spec = _spec_from_args(ns)
    assert isinstance(spec, ExperimentSpec)
    return spec


def test_pids_flag_flows_into_worker_limits() -> None:
    limits = _parsed_spec("--pids", "128", "--cpu-timeout", "10").worker_limits
    assert limits.pids_max == 128


def test_pids_flag_omitted_is_no_cap() -> None:
    assert _parsed_spec("--cpu-timeout", "10").worker_limits.pids_max is None


def test_wall_timeout_omitted_derives_from_cpu_budget() -> None:
    # No --wall-timeout + a --cpu-timeout -> the derived ~3x backstop, never a hardcoded default.
    limits = _parsed_spec("--cpu-timeout", "10").worker_limits
    assert limits.wall_timeout_s is None
    assert limits.resolved_wall_timeout_s() == 30


def test_wall_timeout_explicit_is_honoured() -> None:
    limits = _parsed_spec("--cpu-timeout", "10", "--wall-timeout", "200").worker_limits
    assert limits.wall_timeout_s == 200
    assert limits.resolved_wall_timeout_s() == 200


def test_memory_reserve_reaches_live_slice(tmp_path: Path) -> None:
    ns = build_parser().parse_args(
        [
            "plan-round",
            "--memory-reserve",
            "2G",
            "--slice-memory",
            "8G",
            "--",
            "run",
            "{seed}",
        ]
    )
    slice_ = cast(ResourceSlice, _default_slice(tmp_path, ns))
    assert slice_.memory_reserve_bytes == 2 * 1024**3


def test_detached_report_flags_reach_spec() -> None:
    spec = _parsed_spec(
        "--memory",
        "1G",
        "--cpu-timeout",
        "5",
        "--pids",
        "10",
        "--detached-resource-report",
        "/tmp/worker-{seed}.txt",
        "--detached-unit-prefix",
        "worker-",
    )
    assert spec.resource_report_path(7) == "/tmp/worker-7.txt"
    assert spec.detached_unit_prefix == "worker-"


def test_quickstart_and_version() -> None:
    assert main(["quickstart"]) == 0
    with pytest.raises(SystemExit) as exc:
        main(["--version"])
    assert exc.value.code == 0


# --- the canonical example says one thing, in three places -------------------------------------
#
# `--help`, the shipped user guide and the agent-facing skill card each print the SAME headline
# invocation, and nothing used to compare them. They drifted: a redaction sweep rewrote the target
# program as `./workload` in two of them and left `target-runner ... ./demo` in the third, so the
# tool's own canonical command had two names and two arities depending on where you read it. A
# reader who copies the wrong one gets a command this project never ran.

_REPO_ROOT = Path(__file__).resolve().parents[2]

_CANONICAL_SOURCES = {
    "cli --help": _REPO_ROOT / "py" / "parallel_experiment_runner" / "cli.py",
    "USER_GUIDE.md": _REPO_ROOT / "common" / "docs" / "parallel-experiment-runner" / "USER_GUIDE.md",
    "SKILL.md": _REPO_ROOT / "skills" / "parallel-experiment-runner" / "SKILL.md",
}


def _canonical_target(text: str) -> str:
    """The `-- <program and args>` tail of the canonical `run` example in one file.

    Anchored on `image=demo5`, which only the canonical example carries, and tolerant of the three
    layouts it appears in: a help string whose continuations are escaped backslashes, a fenced
    shell block, and a single backticked line in Markdown. `{{seed}}` is the help string's
    escaping of `{seed}`.
    """
    match = re.search(r"image=demo5[\s\\]*--\s+([^\n`]+)", text)
    assert match is not None, "the canonical `run` example is gone"
    return match.group(1).strip().replace("{{", "{").replace("}}", "}")


def test_the_canonical_run_example_is_the_same_command_everywhere() -> None:
    found = {
        where: _canonical_target(path.read_text(encoding="utf-8"))
        for where, path in _CANONICAL_SOURCES.items()
    }
    assert len(set(found.values())) == 1, f"the canonical example disagrees with itself: {found}"
    # Named literally, not read from one of the three: a test that only compared them to each other
    # would go green on three copies of the wrong command.
    assert set(found.values()) == {"./workload --chaos --seed {seed}"}


# --- --json, and a line that's judged before anything is boxed --------------------------------
#
# `--format json` used to be accepted by both commands and honest on neither: a plan printed
# prose anyway, and a sweep printed its progress, dagrun's re-exec and the scheduler's status
# lines in front of the document. A cap that didn't parse was worse, because it read exactly
# like an omitted one. These cases parse stdout once, whole, so one stray line fails them, and
# they pin live capacity rather than asking a hot host what width it feels like giving.

_PLAN = [
    "--seeds", "0-1", "--cpu-cores", "1", "--memory", "1G",
    "--slice-cpu", "4", "--slice-memory", "8G", "--slice-disk", "50G",
    "--", "/bin/true", "{seed}",
]


def _pin_live(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(
        calibrate, "live_capacity",
        lambda _work_dir: LiveCapacity(
            cpu_cores=8, available_cpu_cores=8,
            mem_available_bytes=64 * 1024**3, disk_free_bytes=100 * 1024**3,
        ),
    )


def _document(capsys: pytest.CaptureFixture[str]) -> tuple[dict[str, object], str]:
    captured = capsys.readouterr()
    document = json.loads(captured.out)
    assert isinstance(document, dict)
    return document, captured.err


def _error(
    capsys: pytest.CaptureFixture[str], command: str | None, code: int, needle: str
) -> None:
    document, err = _document(capsys)
    assert set(document) == {"schema", "command", "error", "exit_code"}
    assert document["schema"] == "parallel-experiment-runner-error/v1"
    assert document["command"] == command
    assert document["exit_code"] == code
    assert needle in str(document["error"])
    assert needle in err


@pytest.mark.parametrize("spelling", [
    ["--json", "plan-round"], ["plan-round", "--json"],
    ["plan-round", "--format", "json"], ["plan-round", "--format=json"],
])
def test_plan_round_answers_one_document_in_every_spelling(
    spelling: list[str], monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _pin_live(monkeypatch)
    assert main([*spelling, *_PLAN]) == 0
    document, err = _document(capsys)
    assert err == ""
    assert set(document) == {
        "schema", "profile_key", "ephemeral", "resolved_width",
        "limiting_dimension", "cpu_slots", "mem_slots", "disk_slots",
        "ceiling", "first_round",
    }
    assert document["schema"] == "parallel-experiment-runner-plan-round/v1"
    assert document["resolved_width"] == 4
    assert document["limiting_dimension"] == "cpu"
    assert document["cpu_slots"] == 4
    assert document["mem_slots"] == 8
    assert document["first_round"] == {
        "seeds": [0, 1], "width": 4, "steps": ["seed.0", "seed.1"],
    }


def test_a_box_too_small_is_still_a_plan(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _pin_live(monkeypatch)
    code = main([
        "plan-round", "--json", "--seeds", "0", "--memory", "8G",
        "--slice-cpu", "1", "--slice-memory", "1M", "--slice-disk", "50G",
        "--", "/bin/true", "{seed}",
    ])
    assert code == 0
    document, _err = _document(capsys)
    assert document["resolved_width"] == 0
    assert document["limiting_dimension"] == "memory"
    assert document["first_round"] is None


def test_the_plan_names_steps_not_the_workload_environment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _pin_live(monkeypatch)
    spec = tmp_path / "sweep.json"
    spec.write_text(json.dumps({
        "name": "demo", "command": ["/bin/true", "{seed}"],
        "worker_limits": {"cpu_cores": 1, "memory_bytes": 1024**3},
        "env": {"EXAMPLE_TOKEN": "do-not-print-me"},
    }), encoding="utf-8")
    assert main([
        "--json", "plan-round", "--spec", str(spec), "--seeds", "0",
        "--slice-cpu", "4", "--slice-memory", "8G", "--slice-disk", "50G",
    ]) == 0
    out = capsys.readouterr().out
    assert "do-not-print-me" not in out
    assert json.loads(out)["first_round"]["steps"] == ["seed.0"]


def _talking_sweep(monkeypatch: pytest.MonkeyPatch) -> None:
    """Boxing and a sweep that talk on stdout the way the real ones do.

    The boxing line stands in for dagrun's re-exec print and the scheduler
    line for its status lines, neither of which this tool owns. No cgroup is
    established here, so this proves the CLI's stream choice, not containment.
    """
    outcome = SeedOutcome(
        seed=0, status=STATUS_CPU_TIMEOUT, returncode=1, wall_s=3.0, cpu_s=3.0,
        peak_bytes=4096, tasks_peak=2, breach="CPU-TIMEOUT: used 3.0s cpu >= budget 3s",
        log_path="ignored/logs/seed-0.log",
    )
    sweep = SweepResult(
        spec_name="demo", profile_key="ephemeral.x", ephemeral=True,
        up_front=CostEstimate.unset(),
        rounds=(RoundResult(
            width=1, seeds=(0,), outcomes=(outcome,), wall_s=3.0, cpu_s=3.0,
            slice_revision=0, limiting_dimension="cpu",
        ),),
        outcomes=(outcome,), total_wall_s=3.0, total_cpu_s=3.0,
    )

    def boxing(_allow: bool) -> tuple[None, int, None]:
        print("[parallel-experiment] re-exec inside transient systemd scope")
        print("parallel-experiment-runner: containment ACTIVE", file=sys.stderr)
        return None, 0, None

    def run(*_args: object, **kwargs: object) -> SweepResult:
        print("[seed.0] scheduler status line")
        emit = kwargs["emit"]
        assert callable(emit)
        emit("SWEEP DONE 'demo'")
        return sweep

    monkeypatch.setattr(execute, "_resolve_cgroup_manager", boxing)
    monkeypatch.setattr(execute, "run_sweep", run)


_RUN = ["--name", "demo", "--seeds", "0", "--memory", "1G", "--cpu-timeout", "3",
        "--", "/bin/true", "{seed}"]


@pytest.mark.parametrize("spelling", [["--json", "run"], ["run", "--json"],
                                      ["run", "--format", "json"]])
def test_a_sweep_document_is_the_whole_of_stdout(
    spelling: list[str], monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _talking_sweep(monkeypatch)
    # A breach stays the sweep at exit 1; the outcomes are the report.
    assert main([*spelling, *_RUN]) == 1
    document, err = _document(capsys)
    assert set(document) == {
        "spec", "profile_key", "ephemeral", "estimate", "total_wall_s",
        "total_cpu_s", "throughput_seeds_per_s", "hits", "rounds",
    }
    rounds = document["rounds"]
    assert isinstance(rounds, list)
    assert rounds[0]["outcomes"][0]["breach"].startswith("CPU-TIMEOUT")
    for line in ("re-exec inside", "scheduler status line", "SWEEP DONE", "ACTIVE"):
        assert line in err


def test_a_text_sweep_keeps_every_line_where_it_was(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _talking_sweep(monkeypatch)
    assert main(["run", *_RUN]) == 1
    captured = capsys.readouterr()
    for line in ("re-exec inside", "scheduler status line", "SWEEP DONE"):
        assert line in captured.out
    assert "ACTIVE" in captured.err


@pytest.mark.parametrize("argv", [["--json", "run"], ["run", "--format", "json"]])
def test_containment_refusal_answers_its_document_at_three(
    argv: list[str], monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    message = ("ERROR: resource containment could not be established: cgroup-v2 "
               "is unavailable. Re-run with --allow-cgroup-failure.")
    monkeypatch.setattr(
        execute, "_resolve_cgroup_manager", lambda _allow: (None, 3, message))
    assert main([*argv, *_RUN]) == 3
    _error(capsys, "run", 3, "resource containment could not be established")


@pytest.mark.parametrize("flag", [
    "--memory", "--disk", "--slice-memory", "--slice-disk", "--memory-reserve",
])
def test_a_size_that_doesnt_parse_refuses_by_name(
    flag: str, capsys: pytest.CaptureFixture[str]
) -> None:
    assert main(["plan-round", "--json", "--seeds", "0", flag, "bogus",
                 "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "plan-round", 2, f"{flag} 'bogus' isn't a size")


def test_a_bad_line_never_reaches_the_boxing(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def unexpected(_allow: bool) -> tuple[None, int, None]:
        raise AssertionError("a refused line must not establish containment")

    monkeypatch.setattr(execute, "_resolve_cgroup_manager", unexpected)
    for argv, needle in (
        (["run", "--json", "--seeds", "0", "--memory", "bogus",
          "--", "/bin/true", "{seed}"], "--memory 'bogus' isn't a size"),
        (["run", "--json", "--spec", "/nonexistent.json"], "No such file"),
        (["run", "--json", "--seeds", "0", "--hit-regex", "[",
          "--", "/bin/true", "{seed}"], "doesn't compile"),
    ):
        assert main(argv) == 2
        _error(capsys, "run", 2, needle)


@pytest.mark.parametrize("extra,needle", [
    (["--hit-regex", "["], "doesn't compile"),
    (["--max-concurrency", "0"], "--max-concurrency must be at least 1"),
    (["--max-concurrency", "-2"], "--max-concurrency must be at least 1"),
    (["--slice-cpu", "-1"], "envelope values must be non-negative"),
    (["--memory", "0"], "memory_bytes must be positive"),
    (["--seeds", "5-1"], "has hi < lo"),
])
def test_the_other_refused_lines(
    extra: list[str], needle: str, capsys: pytest.CaptureFixture[str]
) -> None:
    assert main(["plan-round", "--json", "--seeds", "0", *extra,
                 "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "plan-round", 2, needle)


def test_a_spec_beside_a_workload_refuses_before_the_file_is_read(
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert main(["plan-round", "--json", "--spec", "/nonexistent.json",
                 "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "plan-round", 2, "contradict each other")


def test_a_spec_regex_that_doesnt_compile_refuses(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    spec = tmp_path / "sweep.json"
    spec.write_text(json.dumps({
        "command": ["/bin/true", "{seed}"], "hit": {"regex": "["},
    }), encoding="utf-8")
    assert main(["plan-round", "--json", "--spec", str(spec)]) == 2
    _error(capsys, "plan-round", 2, "doesn't compile")


@pytest.mark.parametrize("limits,needle", [
    # Copied across from --memory, or merely quoted: every one of these
    # used to read as an omitted cap and sweep uncapped.
    ({"memory_bytes": "4G"}, "worker_limits.memory_bytes '4G' isn't an integer"),
    ({"cpu_timeout_s": "120"}, "worker_limits.cpu_timeout_s '120' isn't an integer"),
    ({"pids_max": "512"}, "worker_limits.pids_max '512' isn't an integer"),
    ({"wall_timeout_s": "360"}, "worker_limits.wall_timeout_s '360' isn't an integer"),
    ({"disk_bytes": "8G"}, "worker_limits.disk_bytes '8G' isn't an integer"),
    ({"cpu_cores": "2"}, "worker_limits.cpu_cores '2' isn't an integer"),
    ({"memory_bytes": "4G", "cpu_timeout_s": "120", "pids_max": "512",
      "disk_bytes": "8G"}, "worker_limits.memory_bytes"),
    # A boolean became a one-byte cap and a fraction truncated.
    ({"memory_bytes": True}, "worker_limits.memory_bytes True isn't an integer"),
    ({"cpu_cores": True}, "worker_limits.cpu_cores True isn't an integer"),
    ({"memory_bytes": 4.9}, "worker_limits.memory_bytes 4.9 isn't an integer"),
    ({"cpu_cores": 1.5}, "worker_limits.cpu_cores 1.5 isn't an integer"),
    ({"memory_bytes": [4294967296]}, "worker_limits.memory_bytes"),
    # The neighbouring shapes that also dropped the whole envelope.
    ("4G", "'worker_limits' must be a mapping, got '4G'"),
    ({"memory": "4G"}, "unknown field(s) memory"),
    ({"memory_bytess": 4294967296}, "unknown field(s) memory_bytess"),
])
def test_a_spec_cap_that_isnt_an_integer_refuses_by_field(
    limits: object, needle: str, tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    spec = tmp_path / "sweep.json"
    spec.write_text(json.dumps({
        "command": ["/bin/true", "{seed}"], "worker_limits": limits,
    }), encoding="utf-8")
    assert main(["plan-round", "--json", "--spec", str(spec)]) == 2
    _error(capsys, "plan-round", 2, needle)


def test_a_spec_leaves_omitted_and_null_limits_unset(tmp_path: Path) -> None:
    # The envelope a spec may spell is the model's, so a new limit can't be
    # added there and refused here as an unknown field.
    assert tuple(field.name for field in fields(WorkerLimits)) == _LIMIT_FIELDS
    specs: dict[str, object] = {
        "nulls": {"cpu_cores": None, "memory_bytes": None, "cpu_timeout_s": None,
                  "pids_max": None, "wall_timeout_s": None, "disk_bytes": None},
        "null-envelope": None,
        "numbers": {"cpu_cores": 2.0, "memory_bytes": 4e9, "cpu_timeout_s": 120,
                    "pids_max": 512, "disk_bytes": 8e9},
    }
    loaded = {}
    for name, limits in specs.items():
        path = tmp_path / f"{name}.json"
        path.write_text(json.dumps({
            "command": ["/bin/true", "{seed}"], "worker_limits": limits,
        }), encoding="utf-8")
        spec = _spec_from_file(path)
        assert isinstance(spec, ExperimentSpec)
        loaded[name] = spec.worker_limits
    omitted = tmp_path / "omitted.json"
    omitted.write_text(json.dumps({"command": ["/bin/true", "{seed}"]}), encoding="utf-8")
    spec = _spec_from_file(omitted)
    assert isinstance(spec, ExperimentSpec)
    # cpu_cores: null used to reach int(None) and answer a traceback.
    assert loaded["nulls"] == loaded["null-envelope"] == spec.worker_limits
    assert spec.worker_limits.cpu_cores == 1
    assert spec.worker_limits.memory_bytes is None
    # An integral float names exactly one integer, so it still passes.
    assert loaded["numbers"] == WorkerLimits(
        cpu_cores=2, memory_bytes=4_000_000_000, cpu_timeout_s=120,
        pids_max=512, disk_bytes=8_000_000_000)


def test_a_malformed_yaml_spec_refuses_with_a_document(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # PyYAML isn't installed in every environment that runs this suite, and
    # the point is the exception class: YAMLError is neither ValueError nor
    # OSError, so the real one used to escape as a traceback.
    fake = types.ModuleType("yaml")

    class YAMLError(Exception):
        pass

    def safe_load(_text: str) -> object:
        raise YAMLError("mapping values are not allowed here")

    fake.YAMLError = YAMLError  # type: ignore[attr-defined]
    fake.safe_load = safe_load  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "yaml", fake)
    spec = tmp_path / "sweep.yaml"
    spec.write_text("command: [unclosed\n", encoding="utf-8")
    assert main(["plan-round", "--json", "--spec", str(spec)]) == 2
    _error(capsys, "plan-round", 2, "isn't valid YAML")


def test_an_empty_spec_names_no_file(capsys: pytest.CaptureFixture[str]) -> None:
    # It used to mean "no spec" and fall through to the workload, even
    # beside one a real --spec would contradict.
    assert main(["plan-round", "--json", "--spec", "",
                 "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "plan-round", 2, "--spec '' names no file")


def test_a_detached_report_already_there_refuses_before_the_boxing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    def unexpected(_allow: bool) -> tuple[None, int, None]:
        raise AssertionError("a refused sweep must not establish containment")

    monkeypatch.setattr(execute, "_resolve_cgroup_manager", unexpected)
    argv = [
        "run", "--json", "--memory", "1G", "--cpu-timeout", "3", "--pids", "512",
        "--detached-resource-report", str(tmp_path / "worker-{seed}.txt"),
        "--detached-unit-prefix", "worker-",
    ]
    (tmp_path / "worker-0.txt").write_text("stale\n", encoding="utf-8")
    assert main([*argv, "--seeds", "0", "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "run", 2, "must not exist before launch")
    # A repeated seed would otherwise meet its own report in a later round.
    assert main([*argv, "--seeds", "1,1", "--", "/bin/true", "{seed}"]) == 2
    _error(capsys, "run", 2, "must be unique per seed")
    # A plan stays dry, though: a leftover report doesn't change a width.
    _pin_live(monkeypatch)
    assert main(["plan-round", *argv[1:], "--seeds", "0", "--slice-cpu", "4",
                 "--slice-memory", "8G", "--slice-disk", "50G",
                 "--", "/bin/true", "{seed}"]) == 0
    document, _err = _document(capsys)
    assert document["schema"] == "parallel-experiment-runner-plan-round/v1"


def test_the_prescan_knows_every_flag_the_parser_takes() -> None:
    # The prescan's two sets are hand-maintained beside the parser, so a new
    # flag has to fail here rather than quietly cost a broken line its
    # document, or let that flag's value ask for one.
    value: set[str] = set()
    multi: set[str] = set()
    parsers = [build_parser()]
    while parsers:
        for action in parsers.pop()._actions:
            if isinstance(action, argparse._SubParsersAction):
                parsers.extend(action.choices.values())
                continue
            options = [o for o in action.option_strings if o.startswith("--")]
            if not options or action.nargs == 0:
                continue
            (multi if action.nargs in ("*", "+") else value).update(options)
    assert value == set(_VALUE_FLAGS)
    assert multi == set(_MULTI_VALUE_FLAGS)


@pytest.mark.parametrize("argv,command,needle", [
    (["--json", "plan-round", "--bogus"], "plan-round", "--bogus"),
    (["--bogus", "--json"], None, "--bogus"),
    (["--json", "nonsense", "run"], None, "invalid choice: 'nonsense'"),
    (["plan-round", "--json", "--cpu-cores", "abc"], "plan-round", "invalid int value"),
    (["plan-round", "--json", "--hit-exit-codes", "abc"], "plan-round", "invalid int value"),
    (["plan-round", "--json", "--name"], "plan-round", "expected one argument"),
    (["--json", "quickstart", "extra"], "quickstart", "extra"),
    (["plan-round", "--format", "yaml"], None, "invalid choice: 'yaml'"),
])
def test_argparse_own_errors_carry_the_document(
    argv: list[str], command: str | None, needle: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The last case earns no document, and that's the point of naming it here:
    # --format yaml never asked for JSON, so stdout has to stay empty.
    with pytest.raises(SystemExit) as exc:
        main(argv)
    assert exc.value.code == 2
    if argv[-1] == "yaml":
        captured = capsys.readouterr()
        assert captured.out == ""
        assert needle in captured.err
    else:
        _error(capsys, command, 2, needle)


@pytest.mark.parametrize("argv", [
    ["plan-round", "--bogus"],
    ["plan-round", "--cpu-cores", "abc", "--", "/bin/true", "{seed}", "--json"],
    ["plan-round", "--name", "--json"],
    ["--json=true", "plan-round"],
])
def test_lines_that_never_asked_leave_stdout_empty(
    argv: list[str], capsys: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit) as exc:
        main(argv)
    assert exc.value.code == 2
    assert capsys.readouterr().out == ""


def test_the_workloads_own_json_isnt_ours(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _pin_live(monkeypatch)
    for argv in (
        ["plan-round", *_PLAN, "--json"],
        ["plan-round", "--seeds", "0", "--slice-cpu", "4", "--slice-memory", "8G",
         "--slice-disk", "50G", "/bin/true", "{seed}", "--json"],
    ):
        assert main(argv) == 0
        out = capsys.readouterr().out
        assert out.startswith("profile key:")
        with pytest.raises(json.JSONDecodeError):
            json.loads(out)


@pytest.mark.parametrize("argv,command,needle", [
    (["--userguide", "--json", "run"], "run", "--userguide takes no command"),
    (["--json", "quickstart"], "quickstart", "the guides are text"),
    (["--json", "userguide"], "userguide", "the guides are text"),
    (["--json"], None, "the guides are text"),
    (["plan-round", "--json", "--format", "human"], "plan-round", "contradict"),
    (["--json", "plan-round", "--format=human"], "plan-round", "contradict"),
])
def test_contradictions_refuse_before_anything_runs(
    argv: list[str], command: str | None, needle: str,
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert main(argv) == 2
    _error(capsys, command, 2, needle)


def test_plain_refusals_and_text_guides(capsys: pytest.CaptureFixture[str]) -> None:
    assert main(["plan-round", "--seeds", "0", "--memory", "bogus",
                 "--", "/bin/true", "{seed}"]) == 2
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "isn't a size" in captured.err
    for argv in (["userguide"], ["--userguide"]):
        assert main(argv) == 0
        assert capsys.readouterr().out.startswith("# parallel-experiment-runner")
    for argv in (["--json", "--help"], ["run", "--json", "--help"], ["--json", "--version"]):
        with pytest.raises(SystemExit) as exc:
            main(argv)
        assert exc.value.code == 0
        out = capsys.readouterr().out
        with pytest.raises(json.JSONDecodeError):
            json.loads(out)


def test_help_names_the_json_flag_and_hides_the_aliases(
    capsys: pytest.CaptureFixture[str],
) -> None:
    screens = {}
    for argv in (["--help"], ["run", "--help"], ["plan-round", "--help"]):
        with pytest.raises(SystemExit):
            main(argv)
        screens[argv[0]] = capsys.readouterr().out
    for screen in screens.values():
        assert "--json" in screen
        assert "--format" not in screen
        assert "--userguide" not in screen
    assert "Exit status:" in screens["--help"]
    assert "userguide" in screens["--help"]
    assert "exit 3" in screens["run"]
    assert "dry" in screens["plan-round"]
