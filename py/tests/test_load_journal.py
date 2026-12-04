"""Host load in the step journal and the gate ledger (#2747).

Every case uses an injected fake loadavg source: no wall-clock timing,
no real host load. A missing source records null and never fails a step.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from dagrun import DagConfig, Runner, Step
from dagrun.ambient import parse_loadavg, try_read_loadavg
from dagrun.attribution import LOG_DIR_ENV
from dagrun.cgroup import NoopCgroups
from dagrun.scheduler import (
    _LoadTracker,
    _load_hist_field,
    _load_journal_fields,
    _load_minmax_fields,
)


def test_parse_loadavg_reads_first_three_fields() -> None:
    assert parse_loadavg("300.00 250.50 200.25 3/123 456\n") == (300.0, 250.5, 200.25)
    assert parse_loadavg("1.0 2.0\n") is None
    assert parse_loadavg("hot host load\n") is None
    assert parse_loadavg("") is None
    assert parse_loadavg("nan inf 1.0 1/2 3\n") is None


def test_try_read_loadavg_missing_source_is_none(tmp_path: Path) -> None:
    assert try_read_loadavg(tmp_path / "no-such-file") is None
    fake = tmp_path / "loadavg"
    fake.write_text("237.00 100.00 50.00 1/2 3\n")
    assert try_read_loadavg(fake) == (237.0, 100.0, 50.0)
    fake.write_text("garbage\n")
    assert try_read_loadavg(fake) is None
    fake.write_bytes(b"\xff\xfe 1.0 2.0 3.0\n")
    assert try_read_loadavg(fake) is None


def test_load_journal_fields_render_or_null() -> None:
    assert _load_journal_fields("start", (300.0, 250.5, 1.0)) == [
        ("load1_start", "300.00"),
        ("load5_start", "250.50"),
    ]
    assert _load_journal_fields("end", None) == [
        ("load1_end", None),
        ("load5_end", None),
    ]
    assert _load_minmax_fields([300.0, 240.0]) == [
        ("load1_min", "240.00"),
        ("load1_max", "300.00"),
    ]
    assert _load_minmax_fields([]) == [("load1_min", None), ("load1_max", None)]
    assert _load_hist_field([300.4, 300.6, 240.0]) == ("load1_hist", "240:1,300:2")
    assert _load_hist_field([]) == ("load1_hist", None)


def test_load_tracker_counts_every_noted_sample() -> None:
    tracker = _LoadTracker((100.0, 0.0, 0.0))
    tracker.note((200.0, 0.0, 0.0))
    tracker.note(None)
    tracker.note((300.0, 0.0, 0.0))
    samples = tracker.snapshot()
    assert samples == [100.0, 200.0, 300.0]
    assert _load_hist_field(samples) == ("load1_hist", "100:1,200:1,300:1")


def _run_one_step(
    monkeypatch: pytest.MonkeyPatch, log_dir: Path, loadavg_path: Path
) -> list[dict[str, object]]:
    cfg = DagConfig(
        steps=(Step("g", "quick", "does a little", "true", timeout=45),),
    )
    monkeypatch.setenv(LOG_DIR_ENV, str(log_dir))
    runner = Runner(cfg, max_steps=1, max_cpus=1, cgroups=NoopCgroups(),
                    loadavg_path=loadavg_path)
    assert runner.run()
    return [
        json.loads(line)
        for line in (log_dir / "journal.jsonl").read_text().splitlines()
        if line.strip()
    ]


def test_step_journal_records_fake_load_start_end_and_minmax(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    fake = tmp_path / "loadavg"
    fake.write_text("300.00 250.00 200.00 3/123 456\n")
    records = _run_one_step(monkeypatch, tmp_path / "logs", fake)
    start = next(r for r in records if r.get("event") == "step_start")
    end = next(r for r in records if r.get("event") == "step_end")
    assert start["load1_start"] == "300.00" and start["load5_start"] == "250.00"
    assert end["load1_end"] == "300.00" and end["load5_end"] == "250.00"
    assert end["load1_min"] == "300.00" and end["load1_max"] == "300.00"
    hist = end["load1_hist"]
    assert isinstance(hist, str) and hist.startswith("300:")
    assert end["ok"] is True


def test_step_journal_missing_load_source_records_null_and_passes(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    records = _run_one_step(monkeypatch, tmp_path / "logs", tmp_path / "absent-loadavg")
    start = next(r for r in records if r.get("event") == "step_start")
    end = next(r for r in records if r.get("event") == "step_end")
    assert start["load1_start"] is None and start["load5_start"] is None
    assert end["load1_end"] is None and end["load5_end"] is None
    assert end["load1_min"] is None and end["load1_max"] is None
    assert end["load1_hist"] is None
    assert end["ok"] is True
