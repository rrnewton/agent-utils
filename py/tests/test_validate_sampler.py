"""The sampler counting core (#3163), fixtures only and no submission."""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))

import validate_sampler as vs  # noqa: E402
import importlib.util as _ilu  # noqa: E402

_spec = _ilu.spec_from_file_location(
    "validate_request_fixtures", Path(__file__).with_name("test_validate_request.py"))
assert _spec is not None and _spec.loader is not None
_fixtures = _ilu.module_from_spec(_spec)
_spec.loader.exec_module(_fixtures)
_entry = _fixtures._entry


def _receipt(entry: dict[str, object]) -> dict[str, object]:
    raw = entry["ledger_row"]
    row = dict(raw) if isinstance(raw, dict) else {}
    return {
        "schema": "agent-utils-validate-receipt/v1", "venue": "local",
        "kind": entry["kind"], "verdict": row.get("verdict", "pass"),
        "exit_code": row.get("exit_code", 0), "payload_started": True,
        "identity": {"run_id": entry["run_id"],
                     **entry["identity"]},  # type: ignore[dict-item]
        "failed_steps": row.get("failed_steps", []),
        "incomplete_steps": row.get("incomplete_steps", []),
    }


def _spooled(**changes: object) -> dict[str, object]:
    entry = _entry(**changes)
    entry["receipt"] = _receipt(entry)
    return dict(entry)


def _state(tmp_path: Path, **cohort: object) -> vs.SamplerState:
    return vs.SamplerState(tmp_path / "sampler", vs.Cohort(
        "c1", "a1", "n1", **cohort))  # type: ignore[arg-type]


def test_a_local_unknown_does_not_consume_its_head(tmp_path: Path) -> None:
    state = _state(tmp_path)
    unknown = _spooled(ledger_row={"preflight": "passed", "verdict": "fail",
                                   "exit_code": 1, "failed_steps": [],
                                   "incomplete_steps": []})
    unknown["receipt"]["payload_started"] = False  # type: ignore[index]
    assert state.ingest(unknown) == "excluded"
    assert state.ingest(_spooled(run_id="r2")) == "sampled"
    assert state.report()["exclusions"] == {"local-unknown": 1}


def test_selection_expiry_and_shadow_unknown(tmp_path: Path) -> None:
    state = _state(tmp_path, narrow_green_fraction=1.0, backlog_limit=1)
    green = _spooled()
    assert state.ingest(green) == "sampled"
    red = _spooled(
        run_id="r2",
        identity={"head_sha": "f" * 40, "tree_at_start": "c" * 40},
        ledger_row={"preflight": "passed", "verdict": "fail", "exit_code": 1,
                    "failed_steps": ["a.step"], "incomplete_steps": []})
    red["receipt"]["identity"] = {"run_id": "r2", "head_sha": "f" * 40,  # type: ignore[index]
                                  "tree_at_start": "c" * 40}
    assert state.ingest(red) == "sampled"
    report = state.report()
    # The green expired first, even though the red arrived later.
    assert report["drops"] == {"backlog-expiry": 1}
    assert report["by_stratum"]["named-failure"] == {"sampled": 1}  # type: ignore[index]
    assert state.record_shadow("f" * 40, outcome="unknown") == "dropped"
    assert state.report()["drops"] == {"backlog-expiry": 1, "shadow-unknown": 1}

    narrow = _state(tmp_path / "n", narrow_green_fraction=0.0)
    assert narrow.ingest(_spooled()) == "unsampled-green"
    assert narrow.report()["drops"] == {}


def test_no_submission_path_exists() -> None:
    source = (Path(__file__).resolve().parents[2] / "scripts"
              / "validate_sampler.py").read_text(encoding="utf-8")
    for word in ("subprocess", "urllib", "socket", "farmdctl", "credit_class"):
        assert word not in source
