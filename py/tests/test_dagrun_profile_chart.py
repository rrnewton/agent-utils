"""Focused contracts for the dependency-free dagrun profile chart utility."""

from __future__ import annotations

import csv
import importlib.util
import json
import os
import re
import stat
import subprocess
import sys
import xml.etree.ElementTree as ET
from collections.abc import Callable
from pathlib import Path
from types import FrameType, ModuleType

import pytest


REPO_ROOT = Path(__file__).resolve().parents[2]
_Trace = Callable[[FrameType, str, object], "_Trace | None"]
TRACE_COLUMNS = (
    "timestamp",
    "machine_id",
    "container_class",
    "git_sha",
    "outer_jobs",
    "profile_base_sha",
    "enforcement_kind",
    "runner_name",
    "run_id",
    "step",
    "inner_jobs",
    "sample_index",
    "sample_kind",
    "elapsed_s",
    "interval_s",
    "cpu_usage_s",
    "user_s",
    "sys_s",
    "effective_cores",
    "user_cores",
    "system_cores",
    "throttled_s",
    "interval_throttled_s",
    "thread_count",
)


def _load_chart() -> ModuleType:
    path = REPO_ROOT / "scripts" / "dagrun_profile_chart.py"
    spec = importlib.util.spec_from_file_location("_dagrun_profile_chart_test", path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _model(step_entries: list[object]) -> dict[str, object]:
    return {"schema": 2, "machine_id": "test", "steps": step_entries}


def _speedup_entry(step: str = "build.main") -> dict[str, object]:
    return {
        "step": step,
        "baseline_inner_jobs": 1,
        "recommended_inner_jobs": 4,
        "regression_inner_jobs": 8,
        "levels": [
            {"inner_jobs": 8, "speedup": "3.200", "cpu_s": "18.0", "peak_bytes": 80 << 20},
            {"inner_jobs": 1, "speedup": "1.000", "cpu_s": "8.0", "peak_bytes": 20 << 20},
            {"inner_jobs": 4, "speedup": "3.500", "cpu_s": "10.0", "peak_bytes": 44 << 20},
            {"inner_jobs": 2, "speedup": "1.900", "cpu_s": "8.4", "peak_bytes": 28 << 20},
        ],
    }


def _write_json(path: Path, value: object) -> None:
    path.write_text(json.dumps(value), encoding="utf-8")


def _trace_row(
    *,
    step: str = "build.main",
    run_id: str = "run-a",
    inner_jobs: str = "4",
    sample_index: str = "0",
    sample_kind: str = "start",
    elapsed_s: str = "0",
    interval_s: str = "",
    effective_cores: str = "",
    thread_count: str = "1",
) -> dict[str, str]:
    row = {column: "" for column in TRACE_COLUMNS}
    row.update(
        {
            "timestamp": "2026-08-28T00:00:00Z",
            "machine_id": "test-machine",
            "container_class": "test-container",
            "git_sha": "abc123",
            "outer_jobs": "1",
            "profile_base_sha": "abc123",
            "enforcement_kind": "cgroup-v2",
            "runner_name": "dagrun",
            "run_id": run_id,
            "step": step,
            "inner_jobs": inner_jobs,
            "sample_index": sample_index,
            "sample_kind": sample_kind,
            "elapsed_s": elapsed_s,
            "interval_s": interval_s,
            "effective_cores": effective_cores,
            "thread_count": thread_count,
        }
    )
    return row


def _write_trace(path: Path, rows: list[dict[str, str]], *, columns: tuple[str, ...] = TRACE_COLUMNS) -> None:
    with path.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(
            handle, fieldnames=columns, extrasaction="ignore", lineterminator="\n"
        )
        writer.writeheader()
        writer.writerows(rows)


def test_speedup_filters_model_and_renders_stable_accessible_svg(tmp_path: Path) -> None:
    chart = _load_chart()
    model_path = tmp_path / "model.json"
    _write_json(model_path, _model([_speedup_entry(), _speedup_entry("other.step")]))

    series = chart.load_speedup_series(model_path, "build.main")
    assert [point.inner_jobs for point in series.points] == [1, 2, 4, 8]
    assert series.recommended_inner_jobs == 4
    assert series.regression_inner_jobs == 8

    first = chart.render_speedup_svg(series)
    second = chart.render_speedup_svg(series)
    assert first == second
    assert ET.fromstring(first).tag == "{http://www.w3.org/2000/svg}svg"
    assert 'role="img" aria-labelledby="chart-title chart-desc"' in first
    assert '<title id="chart-title">Parallel speedup: build.main</title>' in first
    assert 'data-series="observed-speedup"' in first
    assert 'data-series="ideal-speedup" data-clipped="true"' in first
    assert 'data-marker="recommended"' in first
    assert 'data-marker="regression"' in first
    assert "CPU-growth / memory context" in first
    assert "Peak memory:" in first

    positions = [
        float(position)
        for _width, position in re.findall(r'data-width="(\d+)" cx="([0-9.]+)"', first)
    ]
    assert len(positions) == 4
    assert positions[1] - positions[0] == pytest.approx(positions[2] - positions[1], abs=0.02)
    assert positions[2] - positions[1] == pytest.approx(positions[3] - positions[2], abs=0.02)

    csv_path = tmp_path / "speedup.csv"
    chart.write_speedup_csv(csv_path, series)
    rows = list(csv.DictReader(csv_path.open(newline="", encoding="utf-8")))
    assert [row["inner_jobs"] for row in rows] == ["1", "2", "4", "8"]
    assert [row["recommended"] for row in rows] == ["false", "false", "true", "false"]
    assert rows[-1]["ideal_speedup"] == "5.0"


def test_speedup_refuses_missing_or_ambiguous_step(tmp_path: Path) -> None:
    chart = _load_chart()
    model_path = tmp_path / "model.json"
    _write_json(model_path, _model([_speedup_entry(), _speedup_entry()]))
    with pytest.raises(chart.ChartDataError, match="selection is ambiguous"):
        chart.load_speedup_series(model_path, "build.main")
    with pytest.raises(chart.ChartDataError, match="available steps"):
        chart.load_speedup_series(model_path, "missing.step")


def test_timeline_filters_step_skips_baseline_and_preserves_sample_kind(tmp_path: Path) -> None:
    chart = _load_chart()
    trace_path = tmp_path / "trace.csv"
    rows = [
        _trace_row(step="other.step"),
        _trace_row(),
        _trace_row(
            sample_index="1",
            sample_kind="periodic",
            elapsed_s="0.5",
            interval_s="0.5",
            effective_cores="2.25",
            thread_count="5",
        ),
        _trace_row(
            sample_index="2",
            sample_kind="final",
            elapsed_s="1.0",
            interval_s="0.5",
            effective_cores="3.5",
            thread_count="7",
        ),
    ]
    # Current traces carry memory columns before the sweep tail; the chart needs only the
    # older prefix, so both forms load.
    _write_trace(
        trace_path,
        rows,
        columns=(
            *TRACE_COLUMNS,
            "anon_bytes",
            "shmem_bytes",
            "memory_current_bytes",
            "sweep_pass",
        ),
    )

    series = chart.load_timeline_series(trace_path, "build.main")
    assert [point.sample_kind for point in series.points] == ["periodic", "final"]
    assert [point.effective_cores for point in series.points] == [2.25, 3.5]
    assert [point.thread_count for point in series.points] == [5, 7]

    first = chart.render_timeline_svg(series)
    assert first == chart.render_timeline_svg(series)
    assert ET.fromstring(first).tag == "{http://www.w3.org/2000/svg}svg"
    assert '<title id="chart-title">Parallelism over time: build.main</title>' in first
    assert 'data-series="effective-cores"' in first
    assert 'data-series="requested-inner-jobs"' in first
    assert 'stroke-dasharray="8 5"' in first
    assert 'data-series="thread-count"' in first
    assert "Thread count (right axis)" in first

    csv_path = tmp_path / "timeline.csv"
    chart.write_timeline_csv(csv_path, series)
    plotted = list(csv.DictReader(csv_path.open(newline="", encoding="utf-8")))
    assert [row["sample_kind"] for row in plotted] == ["periodic", "final"]
    assert [row["effective_cores"] for row in plotted] == ["2.25", "3.5"]
    assert [row["inner_jobs"] for row in plotted] == ["4", "4"]


def test_timeline_refuses_wrong_schema_and_ambiguous_runs(tmp_path: Path) -> None:
    chart = _load_chart()
    malformed = tmp_path / "malformed.csv"
    _write_trace(malformed, [_trace_row()], columns=TRACE_COLUMNS[1:])
    with pytest.raises(chart.ChartDataError, match="expected fixed prefix"):
        chart.load_timeline_series(malformed, "build.main")

    ambiguous = tmp_path / "ambiguous.csv"
    rows = [
        _trace_row(
            run_id="run-a",
            sample_index="1",
            sample_kind="periodic",
            elapsed_s="0.5",
            interval_s="0.5",
            effective_cores="2",
        ),
        _trace_row(
            run_id="run-b",
            sample_index="1",
            sample_kind="periodic",
            elapsed_s="0.5",
            interval_s="0.5",
            effective_cores="2",
        ),
    ]
    _write_trace(ambiguous, rows)
    with pytest.raises(chart.ChartDataError, match="selection is ambiguous"):
        chart.load_timeline_series(ambiguous, "build.main")


def test_timeline_refuses_a_step_without_plottable_intervals(tmp_path: Path) -> None:
    chart = _load_chart()
    trace_path = tmp_path / "trace.csv"
    _write_trace(trace_path, [_trace_row()])
    with pytest.raises(chart.ChartDataError, match="no rows with numeric interval_s"):
        chart.load_timeline_series(trace_path, "build.main")


def test_timeline_keeps_effective_cores_when_thread_count_is_missing(tmp_path: Path) -> None:
    chart = _load_chart()
    trace_path = tmp_path / "trace.csv"
    _write_trace(
        trace_path,
        [
            _trace_row(),
            _trace_row(
                sample_index="1",
                sample_kind="final",
                elapsed_s="0.5",
                interval_s="0.5",
                effective_cores="2.25",
                thread_count="",
            ),
        ],
    )

    series = chart.load_timeline_series(trace_path, "build.main")
    assert series.points[0].effective_cores == 2.25
    assert series.points[0].thread_count is None
    assert 'data-series="effective-cores"' in chart.render_timeline_svg(series)

    csv_path = tmp_path / "timeline.csv"
    chart.write_timeline_csv(csv_path, series)
    rows = list(csv.DictReader(csv_path.open(newline="", encoding="utf-8")))
    assert rows[0]["thread_count"] == ""


SCRIPT = REPO_ROOT / "scripts" / "dagrun_profile_chart.py"


def _cli(*args: object, timeout: float = 30) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *map(str, args)],
        capture_output=True, text=True, timeout=timeout,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})


def _strict(text: str) -> dict[str, object]:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")

    document = json.loads(text, parse_constant=refuse)
    assert isinstance(document, dict)
    return document


def _model_file(tmp_path: Path, entry: dict[str, object] | None = None) -> Path:
    path = tmp_path / "model.json"
    _write_json(path, _model([entry or _speedup_entry()]))
    return path


def _trace_file(tmp_path: Path) -> Path:
    path = tmp_path / "trace.csv"
    _write_trace(path, [
        _trace_row(),
        _trace_row(sample_index="1", sample_kind="periodic", elapsed_s="0.5",
                   interval_s="0.5", effective_cores="2.25", thread_count="5"),
        _trace_row(sample_index="2", sample_kind="final", elapsed_s="1.0",
                   interval_s="0.5", effective_cores="3.5", thread_count="7"),
    ])
    return path


def test_json_names_the_outputs_and_the_points_behind_them(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    svg, plotted = tmp_path / "s.svg", tmp_path / "s.csv"
    done = _cli("--json", "speedup", "--model", model, "--step", "build.main",
                "--output", svg, "--csv-out", plotted)
    assert done.returncode == 0, done.stderr
    assert done.stderr == ""
    document = _strict(done.stdout)
    assert document["schema"] == "dagrun-profile-chart/v1"
    assert document["command"] == "speedup"
    assert document["step"] == "build.main"
    assert document["input"] == str(model)
    assert document["output"] == str(svg)
    assert document["csv_out"] == str(plotted)
    assert document["baseline_inner_jobs"] == 1
    assert document["recommended_inner_jobs"] == 4
    assert document["regression_inner_jobs"] == 8
    points = document["points"]
    assert isinstance(points, list)
    assert [point["inner_jobs"] for point in points] == [1, 2, 4, 8]
    # The document and the CSV are one series, not two derivations.
    rows = list(csv.DictReader(plotted.open(newline="", encoding="utf-8")))
    assert [float(row["speedup"]) for row in rows] == \
        [point["speedup"] for point in points]
    assert rows[-1]["ideal_speedup"] == repr(points[-1]["ideal_speedup"])
    assert ET.fromstring(svg.read_text()).tag.endswith("svg")

    trace = _trace_file(tmp_path)
    done = _cli("timeline", "--trace", trace, "--step", "build.main",
                "--output", tmp_path / "t.svg", "--json")
    assert done.returncode == 0, done.stderr
    document = _strict(done.stdout)
    assert document["command"] == "timeline"
    assert document["inner_jobs"] == 4
    assert document["csv_out"] is None
    points = document["points"]
    assert isinstance(points, list)
    assert [point["sample_kind"] for point in points] == ["periodic", "final"]
    assert [point["effective_cores"] for point in points] == [2.25, 3.5]

    # Without --json the chart still says nothing, the shape its callers read.
    done = _cli("speedup", "--model", model, "--step", "build.main",
                "--output", tmp_path / "quiet.svg")
    assert (done.returncode, done.stdout, done.stderr) == (0, "", "")
    # An abbreviation the parser finished still runs.
    done = _cli("speedup", "--mod", model, "--ste", "build.main",
                "--out", tmp_path / "abbr.svg", "--jso")
    assert done.returncode == 0, done.stderr
    assert _strict(done.stdout)["command"] == "speedup"


def test_a_bad_line_writes_nothing(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")
    for args in (
        ("speedup", "--model", model, "--step", "nope", "--step", "build.main",
         "--output", svg),
        ("speedup", "--model", model, "--step", "", "--output", svg),
        ("speedup", "--model", model, "--step", "build.main", "--output", svg,
         "--output", tmp_path / "other.svg"),
        ("speedup", "--model", model, "--step", "build.main"),
        ("timeline", "--model", model, "--step", "build.main", "--output", svg),
        ("speedup", "--model", model, "--step", "build.main", "--output", svg, "zzz"),
        (),
    ):
        done = _cli(*args)
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        assert svg.read_text() == "OLD"
    assert not (tmp_path / "other.svg").exists()
    # A very long bad word doesn't size the refusal.
    done = _cli("speedup", "--" + "x" * 5000)
    assert done.returncode == 2
    assert len(done.stderr) < 3000


def test_one_file_can_t_hold_two_roles(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    before = model.read_bytes()
    same = tmp_path / "same.out"
    same.write_text("OLD")
    link = tmp_path / "link.svg"
    link.symlink_to(model)
    hard = tmp_path / "hard.svg"
    os.link(model, hard)
    for output, extra in (
        (model, ()),
        (same, ("--csv-out", same)),
        (tmp_path / "sub" / ".." / "model.json", ()),
        (link, ()),
        (hard, ()),
        (tmp_path / "ok.svg", ("--csv-out", model)),
        (same, ("--csv-out", tmp_path / "." / "same.out")),
    ):
        done = _cli("speedup", "--model", model, "--step", "build.main",
                    "--output", output, *extra, "--json")
        assert done.returncode == 2, (output, extra, done.stdout, done.stderr)
        assert _strict(done.stdout)["exit_code"] == 2
        assert model.read_bytes() == before
        assert same.read_text() == "OLD"
    assert not (tmp_path / "ok.svg").exists()


def test_a_staging_failure_leaves_both_outputs_as_they_were(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    svg, plotted = tmp_path / "s.svg", tmp_path / "s.csv"
    svg.write_text("OLD SVG")
    plotted.write_text("OLD CSV")
    done = _cli("speedup", "--model", model, "--step", "build.main",
                "--output", svg, "--csv-out", tmp_path / "missing" / "s.csv", "--json")
    assert done.returncode == 1
    assert _strict(done.stdout)["schema"] == "dagrun-profile-chart-error/v1"
    assert svg.read_text() == "OLD SVG"
    assert plotted.read_text() == "OLD CSV"
    # Directories aren't created, and nothing staging-shaped is left behind.
    assert sorted(p.name for p in tmp_path.iterdir()) == ["model.json", "s.csv", "s.svg"]


def test_a_failure_between_the_renames_rolls_the_first_one_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    chart = _load_chart()
    model = _model_file(tmp_path)
    svg, plotted = tmp_path / "s.svg", tmp_path / "s.csv"
    svg.write_text("OLD SVG")
    plotted.write_text("OLD CSV")
    real_replace = os.replace

    def refuse_csv(source: object, destination: object, **kwargs: object) -> None:
        if Path(str(destination)) == plotted:
            raise OSError(28, "No space left on device")
        real_replace(source, destination)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "replace", refuse_csv)
    assert chart.main(["speedup", "--model", str(model), "--step", "build.main",
                       "--output", str(svg), "--csv-out", str(plotted)]) == 1
    assert svg.read_text() == "OLD SVG"
    assert plotted.read_text() == "OLD CSV"
    assert sorted(p.name for p in tmp_path.iterdir()) == ["model.json", "s.csv", "s.svg"]
    assert "restored" in capfd.readouterr().err

    # Where there was no SVG before, the rollback takes the new one away.
    svg.unlink()
    assert chart.main(["speedup", "--model", str(model), "--step", "build.main",
                       "--output", str(svg), "--csv-out", str(plotted)]) == 1
    assert not svg.exists()
    assert plotted.read_text() == "OLD CSV"


def test_a_rollback_that_fails_names_the_partial_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    chart = _load_chart()
    model = _model_file(tmp_path)
    svg, plotted = tmp_path / "s.svg", tmp_path / "s.csv"
    svg.write_text("OLD SVG")
    plotted.write_text("OLD CSV")
    real_replace = os.replace
    calls: list[Path] = []

    def refuse_late(source: object, destination: object, **kwargs: object) -> None:
        calls.append(Path(str(destination)))
        if len(calls) > 1:
            raise OSError(5, "Input/output error")
        real_replace(source, destination)  # type: ignore[arg-type]

    monkeypatch.setattr(os, "replace", refuse_late)
    assert chart.main(["speedup", "--model", str(model), "--step", "build.main",
                       "--output", str(svg), "--csv-out", str(plotted)]) == 1
    error = capfd.readouterr().err
    assert "partial" in error
    # The backup holding the old SVG stays, and the refusal names it.
    leftovers = [p for p in tmp_path.iterdir()
                 if p.name not in ("model.json", "s.csv", "s.svg")]
    assert len(leftovers) == 1
    assert leftovers[0].read_text() == "OLD SVG"
    assert leftovers[0].name in error


def test_outputs_keep_their_mode_and_new_ones_take_the_umask(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")
    svg.chmod(0o640)
    assert _cli("speedup", "--model", model, "--step", "build.main",
                "--output", svg).returncode == 0
    assert stat.S_IMODE(svg.stat().st_mode) == 0o640
    previous = os.umask(0o027)
    try:
        done = _cli("speedup", "--model", model, "--step", "build.main",
                    "--output", tmp_path / "new.svg")
    finally:
        os.umask(previous)
    assert done.returncode == 0
    assert stat.S_IMODE((tmp_path / "new.svg").stat().st_mode) == 0o640


@pytest.mark.skipif(not hasattr(os, "mkfifo"), reason="needs a FIFO")
def test_a_fifo_or_a_link_isn_t_an_input_or_an_output(tmp_path: Path) -> None:
    model = _model_file(tmp_path)
    fifo = tmp_path / "fifo"
    os.mkfifo(fifo)
    done = _cli("speedup", "--model", fifo, "--step", "s",
                "--output", tmp_path / "x.svg", timeout=8)
    assert done.returncode == 1
    assert "regular file" in done.stderr
    done = _cli("speedup", "--model", model, "--step", "build.main",
                "--output", fifo, timeout=8)
    assert done.returncode == 1
    target = tmp_path / "target.svg"
    target.write_text("OLD")
    link = tmp_path / "link.svg"
    link.symlink_to(target)
    done = _cli("speedup", "--model", model, "--step", "build.main", "--output", link)
    assert done.returncode == 1
    assert "symlink" in done.stderr
    assert target.read_text() == "OLD" and link.is_symlink()
    done = _cli("speedup", "--model", model, "--step", "build.main",
                "--output", tmp_path)
    assert done.returncode == 1
    done = _cli("speedup", "--model", tmp_path / "absent.json", "--step", "s",
                "--output", tmp_path / "x.svg")
    assert done.returncode == 1
    assert not (tmp_path / "x.svg").exists()


def test_the_model_is_judged_before_anything_writes(tmp_path: Path) -> None:
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")
    cases: list[object] = [
        b"\xff\xfe",
        '{"steps":[{"step":"other","step":"build.main","baseline_inner_jobs":1,'
        '"recommended_inner_jobs":1,"levels":[{"inner_jobs":1,"speedup":"1"}]}]}',
        '{"steps":[{"step":"build.main","baseline_inner_jobs":1,'
        '"recommended_inner_jobs":1,"levels":[{"inner_jobs":1,"speedup":1e999}]}]}',
    ]
    bad_levels: list[list[dict[str, object]]] = [
        [{"inner_jobs": 1, "speedup": 10**400}],
        [{"inner_jobs": 1, "speedup": "1e308"}],
        [{"inner_jobs": 1, "speedup": "1_0"}],
        [{"inner_jobs": 1, "speedup": "\u0661\u0662"}],
        [{"inner_jobs": 1, "speedup": " 1.0 "}],
        [{"inner_jobs": 1, "speedup": "inf"}],
        [{"inner_jobs": 1, "speedup": "1", "cpu_s": "1e-308"},
         {"inner_jobs": 4, "speedup": "2", "cpu_s": "1e15"}],
        [{"inner_jobs": 1, "speedup": "1"}, {"inner_jobs": 10**400, "speedup": "2"}],
        [{"inner_jobs": 1, "speedup": "1", "peak_bytes": 10**400}],
        [{"inner_jobs": True, "speedup": "1"}],
    ]
    for levels in bad_levels:
        entry = _speedup_entry()
        entry["levels"] = levels
        entry["recommended_inner_jobs"] = 1
        entry["regression_inner_jobs"] = None
        cases.append(_model([entry]))
    for index, case in enumerate(cases):
        model = tmp_path / f"bad{index}.json"
        if isinstance(case, bytes):
            model.write_bytes(case)
        elif isinstance(case, str):
            model.write_text(case)
        else:
            _write_json(model, case)
        done = _cli("speedup", "--model", model, "--step", "build.main",
                    "--output", svg, "--csv-out", tmp_path / "s.csv", "--json")
        assert done.returncode == 1, (index, done.stdout, done.stderr)
        assert _strict(done.stdout)["exit_code"] == 1
        assert "Traceback" not in done.stderr
        assert svg.read_text() == "OLD"
        assert not (tmp_path / "s.csv").exists()


def test_a_trace_suffix_can_t_shadow_the_fixed_columns(tmp_path: Path) -> None:
    svg = tmp_path / "t.svg"
    svg.write_text("OLD")
    row = _trace_row(sample_index="1", sample_kind="final", elapsed_s="0.5",
                     interval_s="0.5", effective_cores="2")
    shadowed = tmp_path / "shadowed.csv"
    with shadowed.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.writer(handle, lineterminator="\n")
        writer.writerow([*TRACE_COLUMNS, "step"])
        writer.writerow([row[c] for c in TRACE_COLUMNS] + ["other.step"])
    done = _cli("timeline", "--trace", shadowed, "--step", "build.main",
                "--output", svg)
    assert done.returncode == 1
    assert "step" in done.stderr
    for name, rows, columns in (
        ("extra", [[row[c] for c in TRACE_COLUMNS] + ["EXTRA"]], TRACE_COLUMNS),
        ("short", [[row[c] for c in TRACE_COLUMNS][:12]], TRACE_COLUMNS),
        ("dup-suffix", [[row[c] for c in TRACE_COLUMNS] + ["a", "b"]],
         (*TRACE_COLUMNS, "sweep_pass", "sweep_pass")),
        ("underscore", [[{**row, "inner_jobs": "1_0"}[c] for c in TRACE_COLUMNS]],
         TRACE_COLUMNS),
        ("signed", [[{**row, "inner_jobs": "+4"}[c] for c in TRACE_COLUMNS]],
         TRACE_COLUMNS),
        ("huge", [[{**row, "elapsed_s": "1e308", "interval_s": "1e308",
                    "effective_cores": "1e308"}[c] for c in TRACE_COLUMNS]],
         TRACE_COLUMNS),
        ("threads", [[{**row, "thread_count": str(10**400)}[c]
                      for c in TRACE_COLUMNS]], TRACE_COLUMNS),
    ):
        path = tmp_path / f"{name}.csv"
        with path.open("w", newline="", encoding="utf-8") as handle:
            writer = csv.writer(handle, lineterminator="\n")
            writer.writerow(columns)
            writer.writerows(rows)
        done = _cli("timeline", "--trace", path, "--step", "build.main",
                    "--output", svg, "--json")
        assert done.returncode == 1, (name, done.stdout, done.stderr)
        assert "Traceback" not in done.stderr
        assert svg.read_text() == "OLD"
    # The producers' own shapes still load: a blank line, CRLF, memory
    # columns and a sweep tail behind the prefix, an interval whose
    # counters reset (interval named, cores blank) skipped rather than
    # charted as zero.
    trace = _trace_file(tmp_path)
    text = trace.read_text().replace("\n", "\r\n") + "\r\n"
    trace.write_bytes(text.encode())
    assert _cli("timeline", "--trace", trace, "--step", "build.main",
                "--output", tmp_path / "crlf.svg").returncode == 0


def test_text_the_svg_can_t_carry_refuses_by_name(tmp_path: Path) -> None:
    entry = _speedup_entry("a\x01b\x1b[31m")
    model = _model_file(tmp_path, entry)
    done = _cli("speedup", "--model", model, "--step", "a\x01b\x1b[31m",
                "--output", tmp_path / "s.svg")
    assert done.returncode == 1
    assert "\x1b" not in done.stderr and "\x01" not in done.stderr
    assert not (tmp_path / "s.svg").exists()
    # Ordinary Unicode is a step name like any other.
    model = _model_file(tmp_path, _speedup_entry("b\u00fcld.\u4e3b"))
    done = _cli("speedup", "--model", model, "--step", "b\u00fcld.\u4e3b",
                "--output", tmp_path / "u.svg", "--json")
    assert done.returncode == 0, done.stderr
    assert _strict(done.stdout)["step"] == "b\u00fcld.\u4e3b"
    assert ET.fromstring((tmp_path / "u.svg").read_text()).tag.endswith("svg")
    trace = tmp_path / "kind.csv"
    _write_trace(trace, [_trace_row(sample_index="1", sample_kind="a\x01b",
                                    elapsed_s="0.5", interval_s="0.5",
                                    effective_cores="2")])
    done = _cli("timeline", "--trace", trace, "--step", "build.main",
                "--output", tmp_path / "t.svg")
    assert done.returncode == 1
    assert not (tmp_path / "t.svg").exists()


def test_the_error_document_carries_the_words_stderr_got(tmp_path: Path) -> None:
    messages: list[str] = []
    for word in (b"\xff", rb"\udcff", rb"\u005c"):
        done = subprocess.run(
            [sys.executable.encode(), str(SCRIPT).encode(), b"speedup",
             b"--json", b"--model", b"m.json", b"--step", b"s",
             b"--output", b"s.svg", b"--" + word],
            capture_output=True, timeout=30,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
        assert done.returncode == 2
        message = _strict(done.stdout.decode("utf-8"))["message"]
        assert isinstance(message, str)
        assert message in done.stderr.decode("utf-8")
        messages.append(message)
    assert len(set(messages)) == 3
    # A data failure takes the same one pass, and only the exact --json
    # before -- earns a document for a line the parser refuses itself.
    missing = _cli("speedup", "--model", tmp_path / "absent.json", "--step", "s",
                   "--output", tmp_path / "s.svg", "--json")
    assert missing.returncode == 1
    message = _strict(missing.stdout)["message"]
    assert isinstance(message, str)
    assert message + "\n" == missing.stderr
    bad = _cli("speedup", "--json=1")
    assert bad.returncode == 2 and bad.stdout == ""


def test_an_interrupt_is_130_and_writes_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    chart = _load_chart()
    model = _model_file(tmp_path)

    def interrupted(series: object) -> str:
        raise KeyboardInterrupt

    monkeypatch.setattr(chart, "render_speedup_svg", interrupted)
    assert chart.main(["speedup", "--model", str(model), "--step", "build.main",
                       "--output", str(tmp_path / "s.svg"), "--json"]) == 130
    captured = capfd.readouterr()
    assert _strict(captured.out)["exit_code"] == 130
    assert not (tmp_path / "s.svg").exists()


def test_the_help_names_its_arguments_exits_and_costs(tmp_path: Path) -> None:
    done = _cli("--help")
    assert done.returncode == 0
    for word in ("speedup", "timeline", "--json", "Exit 0", "Exit 1", "exit 2",
                 "130", "Examples", "directories"):
        assert word in done.stdout, word
    for command, words in (
        ("speedup", ("--model", "--step", "--output", "--csv-out", "scaling")),
        ("timeline", ("--trace", "--step", "--output", "--csv-out", "trace")),
    ):
        done = _cli(command, "--help")
        assert done.returncode == 0
        for word in (*words, "Exit 0", "Examples"):
            assert word in done.stdout, (command, word)
        # Every argument explains itself; a bare flag line isn't help.
        for line in done.stdout.splitlines():
            if re.match(r"\s+--\w", line):
                assert len(line.split()) > 2, line


def test_a_closed_stdout_isn_t_a_successful_help() -> None:
    done = subprocess.run(
        ["/bin/sh", "-c", 'exec 1>&-; exec "$0" "$1" --help',
         sys.executable, str(SCRIPT)],
        capture_output=True, text=True, timeout=30,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert done.returncode == 2
    assert "cannot write the help" in done.stderr


def _names(directory: Path) -> list[str]:
    return sorted(entry.name for entry in directory.iterdir())


def test_an_interrupt_says_what_the_outputs_look_like_wherever_it_lands(
    tmp_path: Path, capfd: pytest.CaptureFixture[str],
) -> None:
    # Each case drives main() with a signal injected at one syscall,
    # because that's where a real one can arrive: in the staging, on
    # either side of a rename, in the rollback, in the cleanup after a
    # chart that landed, and in the document write. The old code only
    # knew about the renames themselves, so a later signal answered
    # "nothing was written" over a partial or a landed pair, or left
    # as a traceback.
    chart = _load_chart()

    def setup(name: str) -> tuple[Path, Path, Path, list[str]]:
        directory = tmp_path / name
        directory.mkdir()
        model = _model_file(directory)
        svg, plotted = directory / "s.svg", directory / "s.csv"
        svg.write_text("OLD SVG")
        plotted.write_text("OLD CSV")
        return directory, svg, plotted, [
            "--json", "speedup", "--model", str(model), "--step",
            "build.main", "--output", str(svg), "--csv-out", str(plotted)]

    # A second signal during the rollback rename: the CSV rename
    # failed, the new SVG is in place, and the pair is partial with
    # the old SVG's backup named and kept.
    directory, svg, plotted, argv = setup("rollback")
    real_replace = os.replace
    calls = [0]

    def fail_then_interrupt(source: object, destination: object,
                            **kwargs: object) -> None:
        calls[0] += 1
        if calls[0] == 1:
            real_replace(source, destination)  # type: ignore[arg-type]
        elif calls[0] == 2:
            raise OSError(28, "No space left on device")
        else:
            raise KeyboardInterrupt

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(os, "replace", fail_then_interrupt)
        assert chart.main(argv) == 130
    captured = capfd.readouterr()
    assert _strict(captured.out)["exit_code"] == 130
    assert "partial" in captured.err and "nothing was written" not in captured.err
    assert svg.read_text().startswith("<?xml")
    assert plotted.read_text() == "OLD CSV"
    kept = [name for name in _names(directory)
            if name not in ("model.json", "s.csv", "s.svg")]
    assert len(kept) == 1 and kept[0] in captured.err
    assert (directory / kept[0]).read_text() == "OLD SVG"

    # The same signal after the rollback syscall landed reads as the
    # restore it was, since the destination is judged by inode.
    directory, svg, plotted, argv = setup("rollback-landed")
    calls = [0]

    def interrupt_after_restore(source: object, destination: object,
                                **kwargs: object) -> None:
        calls[0] += 1
        if calls[0] == 2:
            raise OSError(28, "No space left on device")
        real_replace(source, destination)  # type: ignore[arg-type]
        if calls[0] == 3:
            raise KeyboardInterrupt

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(os, "replace", interrupt_after_restore)
        assert chart.main(argv) == 130
    captured = capfd.readouterr()
    assert "restored" in captured.err and "partial" not in captured.err
    assert (svg.read_text(), plotted.read_text()) == ("OLD SVG", "OLD CSV")
    assert _names(directory) == ["model.json", "s.csv", "s.svg"]

    # An interrupt in the backup cleanup after both renames: the chart
    # has landed, both backups are named rather than the success
    # turning into "nothing was written".
    directory, svg, plotted, argv = setup("cleanup")

    def interrupt_discard(path: Path | None) -> None:
        raise KeyboardInterrupt

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(chart, "_discard", interrupt_discard)
        assert chart.main(argv) == 130
    captured = capfd.readouterr()
    assert _strict(captured.out)["exit_code"] == 130
    assert "has landed" in captured.err
    assert svg.read_text().startswith("<?xml") and "build.main" in plotted.read_text()
    left = [name for name in _names(directory)
            if name not in ("model.json", "s.csv", "s.svg")]
    assert len(left) == 2
    assert all(name in captured.err for name in left)

    # An interrupt while the JSON document is being written: 130 with
    # the landed chart named on stderr, and no second document after
    # the partial one.
    directory, svg, plotted, argv = setup("document")

    def interrupt_stdout(text: str, what: str) -> bool:
        raise KeyboardInterrupt

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(chart, "_stdout", interrupt_stdout)
        assert chart.main(argv) == 130
    captured = capfd.readouterr()
    assert captured.out == ""
    assert "has landed" in captured.err and str(svg) in captured.err
    assert svg.read_text().startswith("<?xml")

    # Before the first rename's syscall, the destination and its
    # backup are two links to one inode and renaming one onto the
    # other does nothing. The backup is removed with the rest of the
    # scratch instead of staying behind unnamed.
    directory, svg, plotted, argv = setup("before-rename")
    calls = [0]

    def interrupt_first_rename(source: object, destination: object,
                               **kwargs: object) -> None:
        calls[0] += 1
        if calls[0] == 1:
            raise KeyboardInterrupt
        real_replace(source, destination)  # type: ignore[arg-type]

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(os, "replace", interrupt_first_rename)
        assert chart.main(argv) == 130
    captured = capfd.readouterr()
    assert "nothing was written" in captured.err
    assert (svg.read_text(), plotted.read_text()) == ("OLD SVG", "OLD CSV")
    assert _names(directory) == ["model.json", "s.csv", "s.svg"]

    # Scratch names are recorded before the syscalls that create them,
    # so a signal just after the staging open or just after the hard
    # link still leaves a clean directory.
    directory, svg, plotted, argv = setup("after-link")
    real_link = os.link

    def interrupt_after_link(source: object, destination: object,
                             **kwargs: object) -> None:
        real_link(source, destination)  # type: ignore[arg-type]
        raise KeyboardInterrupt

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(os, "link", interrupt_after_link)
        assert chart.main(argv) == 130
    capfd.readouterr()
    assert (svg.read_text(), plotted.read_text()) == ("OLD SVG", "OLD CSV")
    assert _names(directory) == ["model.json", "s.csv", "s.svg"]

    directory, svg, plotted, argv = setup("after-open")
    real_open = os.open

    def interrupt_after_open(path: object, flags: int,
                             mode: int = 0o777) -> int:
        descriptor = real_open(path, flags, mode)  # type: ignore[arg-type]
        if flags & os.O_CREAT:
            os.close(descriptor)
            raise KeyboardInterrupt
        return descriptor

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(os, "open", interrupt_after_open)
        assert chart.main(argv) == 130
    capfd.readouterr()
    assert _names(directory) == ["model.json", "s.csv", "s.svg"]


def test_a_cleanup_refusal_names_what_is_still_there(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    chart = _load_chart()
    model = _model_file(tmp_path)
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")

    def refuse_discard(path: Path | None) -> None:
        raise OSError(5, "Input/output error")

    monkeypatch.setattr(chart, "_discard", refuse_discard)
    assert chart.main(["speedup", "--model", str(model), "--step",
                       "build.main", "--output", str(svg), "--json"]) == 1
    captured = capfd.readouterr()
    assert "has landed" in captured.err and "Traceback" not in captured.err
    assert svg.read_text().startswith("<?xml")
    left = [name for name in _names(tmp_path)
            if name not in ("model.json", "s.svg")]
    assert len(left) == 1 and left[0] in captured.err


@pytest.mark.parametrize(
    "case",
    ["first-rename-record", "second-rename-record", "final-tidy",
     "tidy-bookkeeping", "after-tidy", "publish-finished",
     "restore-bookkeeping"],
)
def test_an_interrupt_between_the_syscalls_still_gets_the_real_state(
    case: str, tmp_path: Path, capfd: pytest.CaptureFixture[str],
) -> None:
    # A signal arrives between bytecodes, not only inside a syscall,
    # and the bookkeeping between one syscall and the next is exactly
    # where two rounds of syscall-point probes stayed blind. The old
    # publish loop cleared its renaming flag before it appended a
    # landed rename to its list, so a signal at that append left the
    # output in neither record and the tidy pass deleted the backup
    # the restore needed; a boolean in main likewise learned about a
    # finished publish one line too late. Each case here traces the
    # script and interrupts it just before one of those lines. Where
    # the record itself is gone -- the loop header is now the first
    # line after a rename, and main goes straight to the document --
    # the anchor names the reviewed line too, so the same cases run
    # against the code that still kept the record.
    chart = _load_chart()
    model = _model_file(tmp_path)
    svg, plotted = tmp_path / "s.svg", tmp_path / "s.csv"
    svg.write_text("OLD SVG")
    plotted.write_text("OLD CSV")
    argv = ["--json", "speedup", "--model", str(model), "--step",
            "build.main", "--output", str(svg), "--csv-out", str(plotted)]
    source = SCRIPT.read_text(encoding="utf-8").splitlines()

    def line(text: str, after: int = 1) -> int:
        return next(number for number, row in enumerate(source, 1)
                    if number >= after and text in row)

    def maybe(text: str, after: int = 1) -> int | None:
        return next((number for number, row in enumerate(source, 1)
                     if number >= after and text in row), None)

    publish = line("def _publish")
    rename = line("os.replace(output.temporary, output.path)", publish)
    append = maybe("landed.append(output)", rename)
    if append is not None:
        records = [(append, 1), (append, 2)]
    else:
        loop = line("for output in outputs:",
                    line("current: _Output | None = None", publish))
        records = [(loop, 2), (loop, 3)]
    final_tidy = line("scratch, hit = _tidy(outputs)", rename)
    finished = maybe("landed = True", line("def main"))
    if finished is None:
        finished = line("if run.as_json:", line("_publish(run.outputs)"))
    targets = {
        "first-rename-record": records[0],
        "second-rename-record": records[1],
        "final-tidy": (final_tidy, 1),
        "tidy-bookkeeping": (
            line("problems: list[str] = []", line("def _tidy")), 1),
        "after-tidy": (line("if hit:", final_tidy), 1),
        "publish-finished": (finished, 1),
        "restore-bookkeeping": (
            line("moved = True", line("def _restore")), 1),
    }
    target, nth = targets[case]
    hits = [0]

    def tracer(frame: FrameType, event: str, arg: object) -> _Trace | None:
        if frame.f_code.co_filename != str(SCRIPT):
            return None
        if event == "line" and frame.f_lineno == target:
            hits[0] += 1
            if hits[0] == nth:
                sys.settrace(None)
                raise KeyboardInterrupt
        return tracer

    def run() -> int:
        sys.settrace(tracer)
        try:
            return int(chart.main(argv))
        finally:
            sys.settrace(None)

    if case == "restore-bookkeeping":
        # The second rename refuses, and the run's one signal arrives
        # in the restore's bookkeeping rather than in its rename.
        real_replace = os.replace
        calls = [0]

        def refuse_csv(source_path: object, destination: object,
                       **kwargs: object) -> None:
            calls[0] += 1
            if calls[0] == 2:
                raise OSError(28, "No space left on device")
            real_replace(source_path, destination)  # type: ignore[arg-type]

        with pytest.MonkeyPatch.context() as patch:
            patch.setattr(os, "replace", refuse_csv)
            assert run() == 130
    else:
        assert run() == 130
    assert hits[0] >= nth
    captured = capfd.readouterr()
    assert _strict(captured.out)["exit_code"] == 130
    error = captured.err
    assert "Traceback" not in error and "nothing was written" not in error
    leftovers = [name for name in _names(tmp_path)
                 if name not in ("model.json", "s.csv", "s.svg")]
    assert all(name in error for name in leftovers)
    if case.endswith("rename-record"):
        # Whatever renamed before the signal is put back, backup and
        # all, rather than the new chart standing beside the old one.
        assert "restored" in error
        assert (svg.read_text(), plotted.read_text()) == ("OLD SVG", "OLD CSV")
        assert leftovers == []
    elif case == "restore-bookkeeping":
        assert "partial" in error
        assert svg.read_text().startswith("<?xml")
        assert plotted.read_text() == "OLD CSV"
        assert len(leftovers) == 3
        assert any((tmp_path / name).read_text() == "OLD SVG"
                   for name in leftovers)
    elif case in ("final-tidy", "tidy-bookkeeping"):
        # Both renames landed and the cleanup didn't, so the chart is
        # landed with both backups named. The old handler answered
        # "nothing was written" here and named neither backup.
        assert "has landed" in error
        assert svg.read_text().startswith("<?xml")
        assert "build.main" in plotted.read_text()
        assert len(leftovers) == 2
    else:
        assert "has landed" in error
        assert svg.read_text().startswith("<?xml")
        assert "build.main" in plotted.read_text()
        assert leftovers == []


def test_the_json_loader_judges_its_own_limits(tmp_path: Path) -> None:
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")
    cases = {
        # Past Python's integer-string limit, in the selected entry
        # and in a field nobody reads alike.
        "huge-selected": (
            '{"steps":[{"step":"build.main","baseline_inner_jobs":'
            + "9" * 4301
            + ',"recommended_inner_jobs":1,'
            '"levels":[{"inner_jobs":1,"speedup":1}]}]}'),
        "huge-ignored": '{"x":' + "9" * 5000 + ',"steps":[]}',
        "deep": '{"x":' + "[" * 10000 + "]" * 10000 + ',"steps":[]}',
    }
    for name, raw in cases.items():
        model = tmp_path / f"{name}.json"
        model.write_text(raw)
        done = _cli("--json", "speedup", "--model", model, "--step",
                    "build.main", "--output", svg)
        assert done.returncode == 1, (name, done.stdout, done.stderr)
        assert _strict(done.stdout)["exit_code"] == 1
        assert "Traceback" not in done.stderr
        assert svg.read_text() == "OLD"
    # The recursion refusal itself, pinned without depending on how
    # deeply this Python's parser is willing to go.
    chart = _load_chart()
    model = _model_file(tmp_path)
    with pytest.MonkeyPatch.context() as patch:
        def too_deep(*args: object, **kwargs: object) -> object:
            raise RecursionError("maximum recursion depth exceeded")

        patch.setattr(chart.json, "loads", too_deep)
        with pytest.raises(chart.ChartDataError, match="nested too deeply"):
            chart.load_speedup_series(model, "build.main")
    # A duplicate key and a non-finite constant keep their own words,
    # since both are ValueErrors underneath the new catch.
    for name, raw, words in (
        ("dup", '{"steps":[],"steps":[]}', "duplicate JSON key"),
        ("nan", '{"x":NaN,"steps":[]}', "non-finite JSON constant"),
        ("inf", '{"x":Infinity,"steps":[]}', "non-finite JSON constant"),
    ):
        path = tmp_path / f"{name}.json"
        path.write_text(raw)
        done = _cli("--json", "speedup", "--model", path, "--step",
                    "build.main", "--output", svg)
        assert done.returncode == 1 and words in done.stderr, (name, done.stderr)


def test_the_csv_and_the_json_carry_the_same_points(tmp_path: Path) -> None:
    # Producer-shaped input is enough to drift: three-decimal CPU work
    # divides to a growth twelve significant digits can't hold.
    entry = _speedup_entry()
    entry["levels"] = [
        {"inner_jobs": 1, "speedup": "1.000", "cpu_s": "8.001",
         "peak_bytes": 20 << 20},
        {"inner_jobs": 4, "speedup": "1.123456789012345",
         "cpu_s": "10.123", "peak_bytes": 44 << 20},
    ]
    entry["regression_inner_jobs"] = None
    model = _model_file(tmp_path, entry)
    plotted = tmp_path / "s.csv"
    done = _cli("--json", "speedup", "--model", model, "--step",
                "build.main", "--output", tmp_path / "s.svg",
                "--csv-out", plotted)
    assert done.returncode == 0, done.stderr
    points = _strict(done.stdout)["points"]
    assert isinstance(points, list)
    rows = list(csv.DictReader(plotted.open(newline="", encoding="utf-8")))
    for row, point in zip(rows, points):
        for column in ("speedup", "ideal_speedup", "cpu_s", "cpu_growth"):
            assert float(row[column]) == point[column], column
            assert row[column] == repr(point[column]), column
    assert rows[1]["cpu_growth"] == repr(10.123 / 8.001)

    trace = tmp_path / "t.csv"
    _write_trace(trace, [_trace_row(
        sample_index="1", sample_kind="final",
        elapsed_s="1.123456789012345", interval_s="0.5000000000000001",
        effective_cores="2.123456789012345", thread_count="5")])
    plotted = tmp_path / "t-out.csv"
    done = _cli("--json", "timeline", "--trace", trace, "--step",
                "build.main", "--output", tmp_path / "t.svg",
                "--csv-out", plotted)
    assert done.returncode == 0, done.stderr
    points = _strict(done.stdout)["points"]
    assert isinstance(points, list)
    rows = list(csv.DictReader(plotted.open(newline="", encoding="utf-8")))
    for column in ("elapsed_s", "interval_s", "effective_cores"):
        assert rows[0][column] == repr(points[0][column]), column
    # The SVG's own data attribute carries the same number too.
    assert f'data-elapsed-s="{rows[0]["elapsed_s"]}"' in \
        (tmp_path / "t.svg").read_text()


def test_modes_drop_the_special_bits_and_a_directory_name_refuses(
    tmp_path: Path,
) -> None:
    model = _model_file(tmp_path)
    for mode in (0o4755, 0o2755, 0o1755):
        svg = tmp_path / f"m{mode:o}.svg"
        svg.write_text("OLD")
        svg.chmod(mode)
        assert _cli("speedup", "--model", model, "--step", "build.main",
                    "--output", svg).returncode == 0
        assert stat.S_IMODE(svg.stat().st_mode) == 0o755
    # A name that spells a directory isn't folded back to the file
    # beside it, on either side of the run.
    svg = tmp_path / "s.svg"
    svg.write_text("OLD")
    for args in (
        ("speedup", "--model", model, "--step", "build.main",
         "--output", f"{svg}/"),
        ("speedup", "--model", model, "--step", "build.main",
         "--output", f"{svg}/."),
        ("speedup", "--model", model, "--step", "build.main",
         "--output", tmp_path / "new" / ".." / "s.svg" / ".."),
        ("speedup", "--model", model, "--step", "build.main",
         "--output", svg, "--csv-out", f"{tmp_path / 's.csv'}/"),
        ("speedup", "--model", f"{model}/", "--step", "build.main",
         "--output", svg),
        ("speedup", "--model", model, "--step", "build.main",
         "--output", ""),
        ("speedup", "--model", model, "--step", "build.main",
         "--output", "."),
    ):
        done = _cli(*args, "--json")
        assert done.returncode == 1, (args, done.stdout, done.stderr)
        assert "Traceback" not in done.stderr
        assert svg.read_text() == "OLD"
    assert not (tmp_path / "s.csv").exists()


def test_trace_numbers_aren_t_trimmed_the_way_text_is(tmp_path: Path) -> None:
    svg = tmp_path / "t.svg"
    svg.write_text("OLD")
    base = _trace_row(sample_index="1", sample_kind="final", elapsed_s="0.5",
                      interval_s="0.5", effective_cores="2",
                      thread_count="5")
    for column in ("inner_jobs", "sample_index", "elapsed_s", "interval_s",
                   "effective_cores", "thread_count"):
        for spelling in (f" {base[column]} ", f"\t{base[column]}", " "):
            path = tmp_path / f"{column}.csv"
            _write_trace(path, [{**base, column: spelling}])
            done = _cli("timeline", "--trace", path, "--step", "build.main",
                        "--output", svg, "--json")
            assert done.returncode == 1, (column, spelling, done.stderr)
            assert "Traceback" not in done.stderr
            assert svg.read_text() == "OLD"
    # Text still trims, and an exactly empty interval still means the
    # counters reset rather than a number somebody decorated.
    trace = tmp_path / "text.csv"
    _write_trace(trace, [
        {**base, "sample_index": "1", "interval_s": "", "elapsed_s": "0.25"},
        {**base, "step": " build.main ", "run_id": " run-a ",
         "sample_kind": " final ", "sample_index": "2"},
    ])
    done = _cli("--json", "timeline", "--trace", trace, "--step",
                "build.main", "--output", tmp_path / "text.svg")
    assert done.returncode == 0, done.stderr
    points = _strict(done.stdout)["points"]
    assert isinstance(points, list)
    assert [point["sample_kind"] for point in points] == ["final"]
