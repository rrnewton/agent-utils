"""Gate ledger host-load summary (#2747): histogram median, hot flag, nulls."""

from __future__ import annotations

import importlib.util
import json
import sys
from pathlib import Path

GATE_SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "gate.py"
_spec = importlib.util.spec_from_file_location("gate_under_test", GATE_SCRIPT)
assert _spec and _spec.loader
gate = importlib.util.module_from_spec(_spec)
sys.modules["gate_under_test"] = gate
_spec.loader.exec_module(gate)


def _journal(tmp_path: Path, records: list[dict[str, object]]) -> Path:
    log_dir = tmp_path / "logs"
    log_dir.mkdir(parents=True)
    (log_dir / "journal.jsonl").write_text(
        "".join(json.dumps(record) + "\n" for record in records)
    )
    return log_dir


def test_load_summary_hot_and_cold(tmp_path: Path) -> None:
    hot = _journal(tmp_path / "hot", [
        {"event": "step_start", "step": "a", "load1_start": "240.00"},
        {"event": "step_end", "step": "a", "load1_end": "260.00",
         "load1_min": "240.00", "load1_max": "260.00", "load1_hist": "240:1,260:1"},
    ])
    summary = gate._load_summary(hot)
    assert summary == {"load1_min": 240.0, "load1_median": 240.0,
                       "load1_max": 260.0, "hot_whole_run": True}

    cold = _journal(tmp_path / "cold", [
        {"event": "step_start", "step": "a", "load1_start": "300.00"},
        {"event": "step_end", "step": "a", "load1_end": "100.00",
         "load1_min": "100.00", "load1_max": "300.00", "load1_hist": "100:1,300:1"},
    ])
    summary = gate._load_summary(cold)
    assert summary["load1_min"] == 100.0 and summary["load1_max"] == 300.0
    assert summary["hot_whole_run"] is False


def test_load_summary_median_is_weighted_by_samples_not_steps(tmp_path: Path) -> None:
    # One long hot step (39 samples at 300) and one brief cold sample at
    # 150: the run median is the hot bucket, not the cold one.
    log_dir = _journal(tmp_path, [
        {"event": "step_end", "step": "long", "load1_min": "300.00",
         "load1_max": "300.00", "load1_hist": "300:39"},
        {"event": "step_end", "step": "brief", "load1_min": "150.00",
         "load1_max": "150.00", "load1_hist": "150:1"},
    ])
    summary = gate._load_summary(log_dir)
    assert summary["load1_median"] == 300.0
    assert summary["load1_min"] == 150.0 and summary["hot_whole_run"] is False


def test_load_summary_no_samples_is_null_unknown(tmp_path: Path) -> None:
    empty = _journal(tmp_path / "empty", [
        {"event": "step_end", "step": "a", "load1_end": None, "load1_min": None},
    ])
    expected = {"load1_min": None, "load1_median": None,
                "load1_max": None, "hot_whole_run": None}
    assert gate._load_summary(empty) == expected
    assert gate._load_summary(tmp_path / "no-such-dir") == expected
    assert gate._load_summary(None) == expected
    assert gate.HOT_LOAD1_THRESHOLD == 237.0
