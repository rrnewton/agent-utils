"""The report-only translator (#3148), judged from spool fixtures."""
from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import validate_request as vr  # noqa: E402

SHA = "a" * 40


def _entry(**changes: object) -> dict[str, object]:
    entry: dict[str, object] = {
        "schema": vr.SPOOL_SCHEMA,
        "run_id": "r1",
        "kind": "gate",
        "argv": ["python3", "scripts/validate.py", "--keep-going",
                 "--evidence-dir", "/state/evidence/r1"],
        "gate_options": {"class": "shared", "rerun": False, "priority": "normal"},
        "environment": {"modelled": {}, "present": [], "invalid": [],
                        "validate_env": {"keys": [], "values_sha256": None}},
        "identity": {"head_sha": SHA, "tree_at_start": "c" * 40,
                     "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40},
        "head_tree_sha": "c" * 40,
        "spool_facts": {"recognised_validate": True, "effective_base": "origin/main",
                        "effective_base_ref_sha": "b" * 40,
                        "effective_merge_base_sha": "d" * 40,
                        "duplicate_options": []},
        "plan": {"mode": "path", "options": {"keep_going": True},
                 "phases": {"main": ["a.step"], "gate_exclusive": []}},
        "gate_date": "2026-12-16",
        "ledger_row": {"preflight": "passed", "verdict": "pass", "exit_code": 0, "known_red_list_blob": "blob",
                       "failed_steps": []},
    }
    entry.update(changes)
    return entry


def test_the_common_landing_shape_translates_without_a_literal_base() -> None:
    request = vr.translate(_entry())
    assert request["kind"] == "shadow-gate" and request["selection"] == "path"
    assert request["identity"]["base_ref_sha"] == "b" * 40  # type: ignore[index]
    assert "credited" not in json.dumps(request)


def test_refusals_name_the_shape_they_cannot_carry() -> None:
    cases = [
        (_entry(argv=["python3", "scripts/validate.py", "--all"]), "unsupported-option:--all"),
        (_entry(head_tree_sha="e" * 40), "dirty-tree"),
        (_entry(spool_facts={}), "unsupported-command"),
        (_entry(plan={"mode": "path", "phases": {
            "main": ["cross.dagrun.live-scope"], "gate_exclusive": []}}),
         "ineligible-step:cross.dagrun.live-scope"),
        (_entry(environment={"modelled": {}, "present": ["VALIDATE_DAGRUN_FLAGS"],
                             "invalid": [], "validate_env": {}}),
         "unsupported-environment:VALIDATE_DAGRUN_FLAGS"),
    ]
    for entry, reason in cases:
        with pytest.raises(vr.Refusal, match=reason.replace(".", r"\.")):
            vr.translate(entry)


def test_reruns_preflight_and_free_text(tmp_path: Path) -> None:
    rerun = _entry(
        kind="exclusive-rerun", plan=None, rescues_run_id="gate-1",
        gate_options={"class": "exclusive", "rerun": True,
                      "priority_reason": "owner asked in words"},
        argv=["/repo/common/bin/dagrun", "run", "--dag", "/repo/validation.dag.yaml",
              "--keep-going", "--selected=a.step,b.step"])
    request = vr.translate(rerun)
    assert request["selected_steps"] == ["a.step", "b.step"]
    assert "owner asked" not in json.dumps(request)
    with pytest.raises(vr.Refusal, match="unsupported-rerun-option"):
        vr.translate(_entry(
            rescues_run_id="gate-1", gate_options={"rerun": True},
            argv=["dagrun", "run", "--dag", "validation.dag.yaml",
                  "--no-profile", "--selected", "a.step"]))

    refused = _entry(kind="preflight-refused", plan=None,
                     ledger_row={"preflight": "failed", "failed_steps": ["x.check"]})
    assert vr.translate(refused)["stop_after_preflight"] is True
    for name, entry in (("a", _entry()), ("b", refused), ("c", _entry(spool_facts={}))):
        (tmp_path / f"{name}.json").write_text(json.dumps(entry), encoding="utf-8")
    (tmp_path / "counters.json").write_text('{"dropped_bounds": 2}', encoding="utf-8")
    result = vr.report(tmp_path)
    assert result["entries"] == 3 and result["translated"] == 2
    assert result["refusals"] == {"unsupported-command": 1}
    assert vr.main(["report", str(tmp_path)]) == 0


def test_identity_disagreement_refuses() -> None:
    cases = [
        _entry(spool_facts={"recognised_validate": True,
                            "effective_base_ref_sha": "e" * 40}),
        _entry(spool_facts={"recognised_validate": True,
                            "effective_merge_base_sha": "e" * 40}),
        _entry(receipt={"identity": {"head_sha": SHA, "tree_at_start": "c" * 40,
                                     "base_ref_sha": "e" * 40}}),
        _entry(receipt={"identity": {"head_sha": "e" * 40}}),
        _entry(ledger_row={"head_sha": "e" * 40}),
        _entry(ledger_row={"base_ref_sha": "e" * 40}),
    ]
    for entry in cases:
        with pytest.raises(vr.Refusal, match="identity-disagreement"):
            vr.translate(entry)
    agreeing = _entry(receipt={"identity": {
        "head_sha": SHA, "tree_at_start": "c" * 40,
        "base_ref_sha": "b" * 40, "merge_base_sha": "d" * 40}})
    assert vr.translate(agreeing)["identity"]["merge_base_sha"] == "d" * 40  # type: ignore[index]
    old = _entry(identity={"head_sha": SHA, "tree_at_start": "c" * 40,
                           "base_ref_sha": None, "merge_base_sha": None})
    with pytest.raises(vr.Refusal, match="identity-unbound"):
        vr.translate(old)
