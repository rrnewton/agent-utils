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
    receipt = {
        "schema": "agent-utils-validate-receipt/v1", "venue": "local",
        "kind": entry["kind"], "verdict": row.get("verdict", "pass"),
        "exit_code": row.get("exit_code", 0), "payload_started": True,
        "identity": {"run_id": entry["run_id"],
                     **entry["identity"]},  # type: ignore[dict-item]
        "failed_steps": row.get("failed_steps", []),
        "incomplete_steps": row.get("incomplete_steps", []),
        "credit_class": "none", "plan": entry.get("plan"),
        "preflight_steps": row.get("preflight_steps"),
    }
    import validate_receipt as _vr
    receipt["receipt_sha256"] = _vr._canonical_hash(receipt)
    return receipt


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
    import validate_receipt as _vr
    unknown["receipt"]["receipt_sha256"] = _vr._canonical_hash(  # type: ignore[index]
        {k: v for k, v in unknown["receipt"].items() if k != "receipt_sha256"})  # type: ignore[attr-defined]
    assert state.ingest(unknown) == "excluded"
    assert state.ingest(_spooled(run_id="r2")) == "sampled"
    assert state.report()["exclusions"] == {"local-unknown": 1}


def test_selection_expiry_and_shadow_unknown(tmp_path: Path) -> None:
    state = _state(tmp_path, narrow_green_fraction=1.0, backlog_limit=1)
    green = _spooled()
    assert state.ingest(green) == "sampled"
    red = _spooled(
        run_id="r2",
        identity={"head_sha": "f" * 40, "tree_at_start": "c" * 40, "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40},
        ledger_row={"preflight": "passed", "verdict": "fail", "exit_code": 1,
                    "failed_steps": ["a.step"], "incomplete_steps": []})
    red["receipt"]["identity"] = {"run_id": "r2", "head_sha": "f" * 40,  # type: ignore[index]
                                  "tree_at_start": "c" * 40,
                                  "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40}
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
    for word in ("subprocess", "urllib", "socket", "farmdctl"):
        assert word not in source


def test_only_judged_comparisons_pair_and_state_is_frozen(tmp_path: Path) -> None:
    """#3163 holes: a blocker drops in its stratum, corrupt state keeps its
    bytes, the cohort can't drift, and one lease owns the root."""
    import json as _json

    import pytest as _pytest

    state = _state(tmp_path)
    assert state.ingest(_spooled()) == "sampled"
    # A hand-made shadow receipt the comparator declines isn't a pair.
    assert state.record_shadow("a" * 40, outcome="paired", receipt={}) == "dropped"
    report = state.report()
    assert report["drops"] == {"comparison-declined": 1}
    assert report["comparisons_by_stratum"]["narrow-green"] == {"declined": 1}  # type: ignore[index]
    with _pytest.raises(ValueError, match="leased"):
        _state(tmp_path)
    state.close()
    with _pytest.raises(ValueError, match="frozen"):
        _state(tmp_path, narrow_green_fraction=0.5)
    (tmp_path / "sampler" / "lease.json").unlink(missing_ok=True)
    corrupt = tmp_path / "sampler" / "state.json"
    corrupt.write_text("{ torn", encoding="utf-8")
    with _pytest.raises(ValueError, match="preserved"):
        _state(tmp_path)
    assert corrupt.read_text() == "{ torn"
    # A dead owner is proof enough to recover a lease, age isn't.
    (tmp_path / "sampler" / "lease.json").write_text(
        _json.dumps({"pid": 2**22 + 12345}), encoding="utf-8")
    corrupt.unlink()
    recovered = _state(tmp_path)
    recovered.close()


def test_a_judged_pair_counts_and_bad_starts_leave_no_lease(tmp_path: Path) -> None:
    import importlib.util as ilu
    import json as _json

    import pytest as _pytest

    spec = ilu.spec_from_file_location(
        "receipt_fixtures", Path(__file__).with_name("test_validate_receipt.py"))
    assert spec is not None and spec.loader is not None
    fixtures = ilu.module_from_spec(spec)
    spec.loader.exec_module(fixtures)
    local = fixtures._receipt(tmp_path, "local", "local")
    shadow = fixtures._receipt(tmp_path, "shadow", "shadow")
    entry = _spooled(run_id="run-1")
    entry["receipt"] = local
    entry["identity"] = dict(local["identity"]) if isinstance(local.get("identity"), dict) else {}
    entry["plan"] = local.get("plan")
    entry["ledger_row"] = {**entry["ledger_row"], "preflight_steps": local.get("preflight_steps")}  # type: ignore[dict-item]
    entry["head_tree_sha"] = "c" * 40
    state = _state(tmp_path)
    assert state.ingest(entry) == "sampled"
    assert state.record_shadow("a" * 40, outcome="paired", receipt=shadow) == "paired"
    assert state.report()["comparisons_by_stratum"]["narrow-green"] == {"agree": 1}  # type: ignore[index]
    state.close()

    # A failed start releases its lease, and wrong-shape state refuses.
    path = tmp_path / "sampler" / "state.json"
    state_data = _json.loads(path.read_text())
    state_data["heads"] = []
    path.write_text(_json.dumps(state_data), encoding="utf-8")
    with _pytest.raises(ValueError, match="wrong shape"):
        _state(tmp_path)
    assert not (tmp_path / "sampler" / "lease.json").exists()


def test_unbound_receipts_and_unknown_verdicts_never_sample(tmp_path: Path) -> None:
    state = _state(tmp_path)
    tampered = _spooled()
    tampered["receipt"]["verdict"] = "fail"  # type: ignore[index]
    assert state.ingest(tampered) == "excluded"
    odd = _spooled(run_id="r2", ledger_row={
        "preflight": "passed", "verdict": "maybe", "exit_code": 0,
        "failed_steps": [], "incomplete_steps": []})
    assert state.ingest(odd) == "excluded"
    assert state.report()["heads"] == 0
    assert state.report()["exclusions"] == {
        "unbound-receipt": 1, "unknown-verdict": 1}
    state.close()


def test_reruns_outlive_greens_and_the_lease_fences_writes(tmp_path: Path) -> None:
    import json as _json

    import pytest as _pytest

    state = _state(tmp_path, narrow_green_fraction=1.0, backlog_limit=1)
    assert state.ingest(_spooled()) == "sampled"
    rerun = _spooled(
        run_id="r2", kind="exclusive-rerun", rescues_run_id="gate-1", plan=None,
        identity={"head_sha": "f" * 40, "tree_at_start": "c" * 40, "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40},
        gate_options={"class": "exclusive", "rerun": True},
        argv=["/repo/common/bin/dagrun", "run", "--dag", "/repo/validation.dag.yaml",
              "--selected=a.step"],
        ledger_row={"preflight": "skipped", "verdict": "fail", "exit_code": 1,
                    "failed_steps": ["a.step"], "incomplete_steps": []})
    assert state.ingest(rerun) == "sampled"
    assert state.report()["by_stratum"]["rerun"] == {"sampled": 1}  # type: ignore[index]
    # Unknown branches don't escape into a stratum.
    odd = _spooled(run_id="r3", kind="mystery",
                   identity={"head_sha": "e" * 40, "tree_at_start": "c" * 40, "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40})
    assert state.ingest(odd) == "excluded"
    # Another owner took the lease; this sampler can't write any more.
    lease = tmp_path / "sampler" / "lease.json"
    owner = _json.loads(lease.read_text())
    owner["token"] = "somebody-else"
    lease.write_text(_json.dumps(owner), encoding="utf-8")
    with _pytest.raises(ValueError, match="another owner"):
        state.ingest(_spooled(run_id="r4"))
