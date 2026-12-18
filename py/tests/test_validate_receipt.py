"""Evidence receipts and their comparator (#3145), judged from fixtures.

No gate, spool, or live run is involved. Each fixture makes the three
inputs a real run would leave — a ledger row, validate's evidence
directory, and a runner journal — so the builder's refusals and the
comparator's directions can be tested without pretending a shadow
venue exists.
"""
from __future__ import annotations

import copy
import hashlib
import json
import sys
from pathlib import Path

import pytest

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))

import validate_receipt as vr  # noqa: E402

def _plan(*, keep_going: bool = True, base: str = "pinned") -> dict[str, object]:
    return {
        "schema": vr.PLAN_SCHEMA,
        "mode": "path",
        "base": base,
        "changed_paths": ["scripts/gate.py"],
        "options": {"keep_going": keep_going},
        "groups": [{"name": "python", "state": "run"}],
        "components": [],
        "cross": {},
        "phases": {"main": ["a.step", "cross.x"], "gate_exclusive": []},
        "dropped_steps": [],
        "expected_cross_nodes": ["cross.x"],
        "expected_timing_gates": ["a.step"],
        "resources": [],
    }


def _row(**changes: object) -> dict[str, object]:
    row: dict[str, object] = {
        "run_id": "run-1",
        "kind": "gate",
        "verdict": "pass",
        "exit_code": 0,
        "payload_started": True,
        "head_sha": "a" * 40,
        "tree_at_start": "c" * 40,
        "tree_at_end": "c" * 40,
        "head_sha_at_end": "a" * 40,
        "base": "pinned",
        "base_ref_sha": "b" * 40,
        "merge_base_sha": "d" * 40,
        "preflight": "passed",
        "passed_steps": ["a.step", "cross.x"],
        "failed_steps": [],
        "incomplete_steps": [],
        "known_red_match": {},
        "known_red_list_blob": "blob-1",
        "started_utc": "2026-12-16T00:00:00Z",
        "finished_utc": "2026-12-16T00:10:00Z",
    }
    row.update(changes)
    return row


def _evidence(
    root: Path,
    *,
    plan: dict[str, object] | None = None,
    cases: list[tuple[str, str]] | None = None,
    cross_skips: int = 0,
    missing_cross: list[str] | None = None,
    verdict: str = "pass",
    code: int = 0,
) -> Path:
    (root / "cross-coverage").mkdir(parents=True)
    (root / "case-timings").mkdir()
    (root / "plan.json").write_text(json.dumps(plan or _plan()), encoding="utf-8")
    (root / "cross-coverage" / "x.json").write_text(json.dumps({
        "tool": "x", "node": "cross.x", "verdict": "OK", "checks": 1,
        "skipped": [{"label": f"s{i}", "kind": "boxing"} for i in range(cross_skips)],
    }), encoding="utf-8")
    chosen = cases if cases is not None else [("t::one", "pass")]
    (root / "case-timings" / "a.json").write_text(json.dumps({
        "schema": vr.CASE_TIMING_SCHEMA, "runner": "pytest", "gate": "a.step",
        "nested": False, "inventory": [case for case, _ in chosen],
        "cases": [{"case_id": case, "outcome": outcome, "duration_s": 0.1}
                  for case, outcome in chosen],
    }), encoding="utf-8")
    files = []
    for path in sorted(root.rglob("*")):
        if path.is_file() and path.name != "plan.json":
            raw = path.read_bytes()
            files.append({"path": path.relative_to(root).as_posix(),
                          "bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    (root / "records.json").write_text(json.dumps({
        "schema": vr.RECORDS_SCHEMA, "verdict": verdict, "exit_code": code,
        "dag_exit_code": code,
        "cross_coverage": {
            "expected_nodes": ["cross.x"], "missing_nodes": missing_cross or [],
            "skipped_checks": cross_skips, "skipped_by_kind": {},
            "unreadable_records": 0, "lines": [], "measured_lines": [],
        },
        "case_timings": {"expected_gates": ["a.step"], "missing_gates": [],
                         "problems": [], "lines": []},
        "files": files,
    }), encoding="utf-8")
    return root


def _journal(root: Path, outcomes: dict[str, bool] | None = None) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    lines = []
    for tag, ok in (outcomes or {"a.step": True, "cross.x": True}).items():
        lines.append(json.dumps({
            "event": "step_end", "step": tag, "ok": ok, "aborted": "false",
            "timed_out": "false", "cpu_timed_out": "false",
            "tests_started": "1", "tests_completed": "1",
            "memory_peak_bytes": "100", "memory_max_bytes": "200",
            "cap_from_baseline": "true", "memory_events_max": "3",
        }))
        (root / f"{tag}.log").write_text("output\n", encoding="utf-8")
    (root / "journal.jsonl").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return root


def _receipt(
    tmp_path: Path, name: str, venue: str, *,
    plan: dict[str, object] | None = None,
    cases: list[tuple[str, str]] | None = None,
    cross_skips: int = 0,
    missing_cross: list[str] | None = None,
    outcomes: dict[str, bool] | None = None,
    cohort: str = "burn-in-1",
    **row_changes: object,
) -> dict[str, object]:
    evidence = _evidence(
        tmp_path / name / "evidence", plan=plan, cases=cases,
        cross_skips=cross_skips, missing_cross=missing_cross,
        verdict=str(row_changes.get("verdict", "pass")),
        code=int(str(row_changes.get("exit_code", 0))),
    )
    return vr.build_receipt(
        _row(**row_changes), venue=venue, evidence_dir=evidence,
        journal_dir=_journal(tmp_path / name / "logs", outcomes),
        cohort=cohort, allowlist_id="allow-1",
        normalisation_id="norm-1", granted_cpus=48,
        known_red_date="2026-12-16",
    )


def test_the_schemas_are_validates_own() -> None:
    import case_timings
    import validate

    assert vr.PLAN_SCHEMA == validate.EVIDENCE_PLAN_SCHEMA
    assert vr.RECORDS_SCHEMA == validate.EVIDENCE_RECORDS_SCHEMA
    assert vr.CASE_TIMING_SCHEMA == case_timings.SCHEMA


def test_the_builder_refuses_evidence_that_cannot_carry_a_verdict(tmp_path: Path) -> None:
    """#3145: no identity, no payload marker, a missing marker, an unnamed
    rerun, and records that don't match their hashes all refuse."""
    evidence = _evidence(tmp_path / "evidence")
    journal = _journal(tmp_path / "logs")
    rows = [
        _row(tree_at_start=None, tree_sha=None),
        {k: v for k, v in _row().items() if k != "payload_started"},
        _row(kind="preflight-refused", preflight="local-preflight-missing",
             payload_started=False),
        _row(kind="exclusive-rerun"),
    ]
    for row in rows:
        with pytest.raises(vr.ReceiptError):
            vr.build_receipt(row, evidence_dir=evidence, journal_dir=journal)
    (evidence / "cross-coverage" / "x.json").write_text("{}", encoding="utf-8")
    with pytest.raises(vr.ReceiptError, match="does not match its hash"):
        vr.build_receipt(_row(), evidence_dir=evidence, journal_dir=journal)
    receipt = vr.build_receipt(
        _row(kind="exclusive-rerun"), evidence_dir=_evidence(tmp_path / "clean"),
        journal_dir=journal, rescues_run_id="gate-1")
    assert receipt["credit_class"] == "none" and receipt["rescues_run_id"] == "gate-1"


def test_the_red_split_needs_proof_the_command_ran(tmp_path: Path) -> None:
    """#3153: identity plus a started payload is a verdict-only red in its
    own stratum, whatever the flags say. Without that proof it's unknown,
    and the answer names the side because the denominators differ."""
    local = _receipt(tmp_path, "local", "local", verdict="fail", exit_code=1)
    shadow = _receipt(tmp_path, "shadow", "shadow")
    answer = vr.compare_receipts(local, shadow)
    assert answer["outcome"] == "loose_candidate"
    assert answer["pair_kind"] == "verdict_only"
    assert answer["stratum"] == "failure-naming-no-step"
    # The mirror isn't unknown either: stricter discordance needs a cause.
    green = _receipt(tmp_path, "green", "local")
    nameless = _receipt(tmp_path, "nameless", "shadow", verdict="fail", exit_code=1)
    assert vr.compare_receipts(green, nameless)["outcome"] == "discordant_safe"
    # Both sides said no, with no step to wave through.
    assert vr.compare_receipts(local, nameless)["outcome"] == "discordant"
    # The mirror of the loose case: a shadow that executed nothing and
    # failed naming no step doesn't agree with a named local failure, and
    # it doesn't relabel that failure's stratum either.
    import copy as _mirror_copy
    named = _receipt(tmp_path, "named", "local", verdict="fail", exit_code=1,
                     failed_steps=["a.step"], passed_steps=[])
    empty = _mirror_copy.deepcopy(nameless)
    steps = empty["steps"]
    assert isinstance(steps, dict)
    empty["steps"] = {tag: {"outcome": "not_executed"} for tag in steps}
    empty["cases"] = []
    empty["receipt_sha256"] = vr._canonical_hash(
        {k: v for k, v in empty.items() if k != "receipt_sha256"})
    answer = vr.compare_receipts(named, empty)
    assert answer["outcome"] == "discordant" and answer["reasons"]
    assert answer["stratum"] is None

    import copy as _copy
    for change in ({"payload_started": False}, {"exit_code": 0},
                   {"failed_steps": None}, {"kind": "exclusive-rerun"}):
        broken = _copy.deepcopy(local)
        broken.update(change)
        broken["receipt_sha256"] = vr._canonical_hash(
            {k: v for k, v in broken.items() if k != "receipt_sha256"})
        answer = vr.compare_receipts(broken, shadow)
        assert answer["outcome"] == "unknown" and answer["unknown_side"] == "local"


def test_exact_pairs_name_loose_blocking_and_measured_more_work(tmp_path: Path) -> None:
    """#3145: direction is part of the answer, not a reader's inference."""
    local = _receipt(
        tmp_path, "local", "local", verdict="fail", exit_code=1,
        passed_steps=["cross.x"], failed_steps=["a.step"],
        outcomes={"a.step": False, "cross.x": True}, cases=[("t::one", "fail")])
    shadow = _receipt(tmp_path, "shadow", "shadow")
    answer = vr.compare_receipts(local, shadow)
    assert answer["outcome"] == "loose_candidate" and answer["pair_kind"] == "exact"
    assert answer["loose_steps"] == ["a.step"]

    green = _receipt(tmp_path, "green", "local")
    shrunken = _receipt(tmp_path, "shrunken", "shadow", cases=[])
    assert vr.compare_receipts(green, shrunken)["outcome"] == "deterministic_blocker"
    extra = _receipt(tmp_path, "extra", "shadow",
                     cases=[("t::one", "pass"), ("t::two", "pass")])
    answer = vr.compare_receipts(green, extra)
    assert answer["outcome"] == "measured_more" and answer["measured_more"]
    missing = _receipt(tmp_path, "missing", "shadow", missing_cross=["cross.x"])
    assert vr.compare_receipts(green, missing)["outcome"] == "deterministic_blocker"
    assert vr.compare_receipts(green, _receipt(tmp_path, "same", "shadow"))["outcome"] == "agree"


def test_the_comparator_declines_different_experiments_and_plans(tmp_path: Path) -> None:
    """#3145: cohort, width, ineligible steps, tampering, and a plan beyond
    the frozen allowlist stop the judgement in that order."""
    local = _receipt(tmp_path, "local", "local")
    shadow = _receipt(tmp_path, "shadow", "shadow", plan=_plan(base="other"))
    assert vr.compare_receipts(local, shadow)["outcome"] == "deterministic_blocker"
    assert vr.compare_receipts(
        local, shadow, plan_allowlist=["base"])["outcome"] == "agree"
    assert vr.compare_receipts(
        local, shadow, ineligible_steps=["cross.x"])["outcome"] == "ineligible"
    tampered = copy.deepcopy(shadow)
    tampered["verdict"] = "fail"
    assert vr.compare_receipts(local, tampered)["outcome"] == "declined"
    assert vr.compare_receipts(
        local, _receipt(tmp_path, "other", "shadow", cohort="burn-in-2"))["outcome"] == "declined"
    moved = _receipt(tmp_path, "moved", "shadow",
                     invalid_reason="working tree changed a -> b")
    assert vr.compare_receipts(local, moved)["outcome"] == "invalid"


def test_verdict_only_and_preflight_pairs(tmp_path: Path) -> None:
    """#3145: without keep-going only work both sides executed is judged,
    and a shadow that ran over a content refusal is a loose candidate."""
    plan = _plan(keep_going=False)
    local = _receipt(
        tmp_path, "local", "local", plan=plan, verdict="fail", exit_code=1,
        passed_steps=[], failed_steps=["a.step"], outcomes={"a.step": False},
        cases=[("t::one", "fail")], missing_cross=["cross.x"])
    shadow = _receipt(
        tmp_path, "shadow", "shadow", plan=plan, verdict="fail", exit_code=1,
        passed_steps=["a.step"], failed_steps=["cross.x"],
        outcomes={"a.step": True, "cross.x": False})
    answer = vr.compare_receipts(local, shadow)
    assert answer["pair_kind"] == "verdict_only"
    assert answer["outcome"] == "loose_candidate" and answer["blockers"] == []

    common = {
        "cohort": "burn-in-1", "allowlist_id": "allow-1",
        "normalisation_id": "norm-1", "granted_cpus": 48,
        "known_red_date": "2026-12-16",
    }
    refused = vr.build_receipt(_row(
        kind="preflight-refused", preflight="failed", payload_started=False,
        verdict="fail", exit_code=65, passed_steps=[], failed_steps=["x.check"],
    ), venue="local", **common)  # type: ignore[arg-type]
    ran = _receipt(tmp_path, "ran", "shadow")
    assert vr.compare_receipts(refused, ran)["outcome"] == "loose_candidate"
    same = vr.build_receipt(_row(
        kind="preflight-refused", preflight="failed", payload_started=False,
        verdict="fail", exit_code=65, passed_steps=[], failed_steps=["x.check"],
    ), venue="shadow", **common)  # type: ignore[arg-type]
    assert vr.compare_receipts(refused, same)["outcome"] == "agree"


def test_a_real_rerun_receipt_needs_no_evidence_directory(tmp_path: Path) -> None:
    """Gate.py only gives validate.py evidence, so a dagrun rerun's journal
    carries its steps and the comparator judges those."""
    row = _row(kind="exclusive-rerun", verdict="fail", exit_code=1,
               passed_steps=[], failed_steps=["a.step"])
    local = vr.build_receipt(
        row, journal_dir=_journal(tmp_path / "logs", {"a.step": False}),
        rescues_run_id="gate-1", granted_cpus=48, known_red_date="2026-12-16")
    shadow_row = _row(kind="exclusive-rerun", passed_steps=["a.step"], failed_steps=[])
    shadow = vr.build_receipt(
        shadow_row, venue="shadow", journal_dir=_journal(tmp_path / "logs2", {"a.step": True}),
        rescues_run_id="gate-1", granted_cpus=48, known_red_date="2026-12-16")
    answer = vr.compare_receipts(
        local, shadow, cohort="c", allowlist_id="a", normalisation_id="n")
    assert answer["pair_kind"] == "rerun" and answer["outcome"] == "loose_candidate"


def test_playwright_cases_reach_the_receipt_through_the_one_loader(tmp_path: Path) -> None:
    """#3145: the reporter's own shape normalizes in case_timings, so the
    receipt inventory doesn't silently lose browser cases."""
    evidence = _evidence(tmp_path / "evidence")
    (evidence / "case-timings" / "playwright-a.step.json").write_text(json.dumps({
        "suites": [{"specs": [{
            "title": "opens", "file": "x.spec.js", "line": 3,
            "tests": [{"results": [{"status": "skipped", "duration": 5}]}],
        }]}],
    }), encoding="utf-8")
    # Re-close the handover so the inventory hashes the new file too.
    records = json.loads((evidence / "records.json").read_text())
    raw = (evidence / "case-timings" / "playwright-a.step.json").read_bytes()
    records["files"].append({
        "path": "case-timings/playwright-a.step.json", "bytes": len(raw),
        "sha256": hashlib.sha256(raw).hexdigest()})
    (evidence / "records.json").write_text(json.dumps(records), encoding="utf-8")
    receipt = vr.build_receipt(_row(), evidence_dir=evidence,
                               journal_dir=_journal(tmp_path / "logs"))
    assert {"gate": "a.step", "case_id": "x.spec.js:3 opens",
            "outcome": "skip"} in receipt["cases"]  # type: ignore[operator]


def test_truncation_refuses_and_context_filling_copies(tmp_path: Path) -> None:
    import case_timings

    directory = tmp_path / "timings"
    directory.mkdir()
    for index in range(3):
        (directory / f"{index}.json").write_text("{}", encoding="utf-8")
    monkey = case_timings.MAX_FILES
    case_timings.MAX_FILES = 2
    try:
        problems: list[str] = []
        case_timings.primary_cases(directory, problems)
    finally:
        case_timings.MAX_FILES = monkey
    assert any("over the 2 bound" in problem for problem in problems)

    local = _receipt(tmp_path, "local", "local")
    shadow = _receipt(tmp_path, "shadow", "shadow")
    local["context"] = {"cohort": None, "allowlist_id": None,
                        "normalisation_id": None, "granted_cpus": 48}
    local["receipt_sha256"] = vr._canonical_hash(
        {k: v for k, v in local.items() if k != "receipt_sha256"})
    before = json.dumps(local, sort_keys=True)
    vr.compare_receipts(local, shadow, cohort="burn-in-1",
                        allowlist_id="allow-1", normalisation_id="norm-1")
    assert json.dumps(local, sort_keys=True) == before


def test_receipt_steps_carry_learned_caps(tmp_path: Path) -> None:
    receipt = _receipt(tmp_path, "local", "local")
    steps = receipt["steps"]
    assert isinstance(steps, dict)
    step = steps["a.step"]
    assert isinstance(step, dict)
    assert step["cap_from_baseline"] is True
    assert step["peak_bytes"] == 100
    assert step["memory_events"] == {"max": 3}
    assert step["memory_max_bytes"] == "200"


def test_memory_field_shapes_are_exact() -> None:
    def fields(**event: object) -> tuple[dict[str, object], list[str]]:
        reasons: list[str] = []
        return vr._memory_fields(event, "a.step", reasons), reasons

    absent, reasons = fields()
    assert not reasons
    assert absent == {"peak_bytes": None, "memory_max_bytes": None,
                      "cap_from_baseline": None, "memory_events": {}}
    # "max" beside true is coherent: the flag describes the hint, not a cap.
    unbounded, reasons = fields(memory_max_bytes="max", cap_from_baseline="true",
                                memory_peak_bytes="0", memory_events_max="0")
    assert not reasons
    assert unbounded["memory_max_bytes"] == "max"
    assert unbounded["cap_from_baseline"] is True
    assert unbounded["peak_bytes"] == 0 and unbounded["memory_events"] == {"max": 0}
    false, reasons = fields(cap_from_baseline="false", memory_max_bytes="0")
    assert not reasons and false["cap_from_baseline"] is False
    for event in (
        {"memory_max_bytes": 200}, {"memory_max_bytes": "\u00b2"},
        {"memory_max_bytes": "0200"}, {"memory_max_bytes": {"x": 1}},
        {"memory_max_bytes": True}, {"memory_max_bytes": "-1"},
        {"memory_peak_bytes": "-1"}, {"memory_peak_bytes": "garbage"},
        {"memory_peak_bytes": "\u00b2"}, {"memory_peak_bytes": True},
        {"memory_peak_bytes": "0100"}, {"memory_events_max": "x"},
        {"cap_from_baseline": "yes"}, {"cap_from_baseline": True},
    ):
        _got, reasons = fields(**event)
        assert reasons, event
