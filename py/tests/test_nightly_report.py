"""The nightly inventory, cold receipt and report (#3244)."""

from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

SCRIPTS = Path(__file__).resolve().parents[2] / "scripts"
sys.path.insert(0, str(SCRIPTS))

import nightly_report  # noqa: E402


def test_the_inventory_names_what_is_not_scheduled() -> None:
    result = nightly_report.inventory()
    assert result["enabled_steps"] < result["steps"]  # type: ignore[operator]
    assert result["disabled_optin"]
    assert "boxed-and-namespace" in result["unscheduled_lanes"]  # type: ignore[operator]
    assert "rust-msrv" in result["unscheduled_lanes"]  # type: ignore[operator]
    for lane in result["lanes"]:  # type: ignore[attr-defined]
        assert lane["note"], lane


def test_a_cache_with_anything_in_it_is_not_cold(tmp_path: Path) -> None:
    empty = tmp_path / "empty"
    empty.mkdir()
    learned = tmp_path / "learned"
    learned.mkdir()
    (learned / "profile.json").write_text("{}")
    assert nightly_report.cold_receipt([str(empty), str(tmp_path / "absent")])["cold"]
    receipt = nightly_report.cold_receipt([str(empty), str(learned)])
    assert not receipt["cold"]
    assert not nightly_report.cold_receipt([])["cold"]


def test_the_report_routes_reds_beside_last_night(tmp_path: Path) -> None:
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps(
        {"mode": "groups", "phases": {"main": ["rust.a", "python.b"]}}))
    (evidence / "records.json").write_text(json.dumps(
        {"verdict": "failed", "exit_code": 1, "failed_steps": ["rust.a"]}))
    previous = tmp_path / "previous.json"
    previous.write_text(json.dumps({"red_steps": ["rust.a", "python.b"],
                                    "measured": True,
                                    "lanes": [{"name": "lane", "failed": ["rust.a", "python.b"],
                                               "planned": ["rust.a", "python.b"],
                                               "complete": True, "verdict": "failed",
                                               "exit_code": 1, "no_result": [],
                                               "not_launched": [],
                                               "failed_steps_known": True, "unrun_known": True, "well": True}]}))
    result = nightly_report.report([f"lane={evidence}"], str(previous))
    assert result["red_steps"] == ["rust.a"]
    assert result["still_red"] == ["lane/rust.a"]
    assert result["no_longer_red"] == []  # a failed lane may not have run it
    assert result["new_red"] == []


def test_a_lane_without_failed_steps_is_unmeasured_not_clean(tmp_path: Path) -> None:
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps({"phases": {"main": ["rust.a"]}}))
    (evidence / "records.json").write_text(json.dumps({"verdict": "failed", "exit_code": 1}))
    result = nightly_report.report([f"lane={evidence}"], None)
    assert result["lanes"][0]["failed_steps_known"] is False  # type: ignore[index]


def test_an_unmeasured_lane_never_becomes_a_fixed_step(tmp_path: Path) -> None:
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps({"phases": {"main": ["rust.a"]}}))
    (evidence / "records.json").write_text(
        json.dumps({"verdict": "failed", "exit_code": 1, "failed_steps": None}))
    previous = tmp_path / "previous.json"
    previous.write_text(json.dumps({"red_steps": ["rust.a"], "measured": True}))
    result = nightly_report.report([f"lane={evidence}"], str(previous))
    assert result["measured"] is False
    assert result["no_longer_red"] is None and result["new_red"] is None
    assert result["unmeasured_lanes"]


def test_the_lane_inventory_covers_the_workflows() -> None:
    """A hardcoded tuple nobody pins is how a lane goes missing quietly."""
    workflows = Path(__file__).resolve().parents[2] / ".github" / "workflows"
    text = "\n".join(p.read_text() for p in sorted(workflows.glob("*.yml")))
    for job in ("rust-msrv:", "python-minimum:", "windows:", "musl:", "drift:",
                "container:", "msrv:", "contract:"):
        assert job in text, job
    names = {str(lane["name"]) for lane in nightly_report.LANES}
    assert {"rust-msrv", "python-minimum", "farmd-windows", "farmd-static",
            "name-drift", "vibe-talk-container", "vibe-talk-msrv",
            "portable-contract"} <= names


def test_a_cache_that_is_a_file_is_not_cold(tmp_path: Path) -> None:
    path = tmp_path / "cache"
    path.write_text("not a directory")
    assert not nightly_report.cold_receipt([str(path)])["cold"]


def test_a_bad_night_does_not_poison_the_chain(tmp_path: Path) -> None:
    """Tonight's measured flag describes tonight, or the chain never recovers."""
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps({"phases": {"main": ["rust.a"]}}))
    (evidence / "records.json").write_text(
        json.dumps({"verdict": "pass", "exit_code": 0, "failed_steps": [],
                    "no_result_steps": [], "not_launched": []}))
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps({"red_steps": ["rust.a"], "measured": False,
                               "lanes": [{"name": "lane", "failed": ["rust.a", "python.b"]}]}))
    tonight = nightly_report.report([f"lane={evidence}"], str(bad))
    assert tonight["measured"] is True and tonight["comparable"] is False
    assert tonight["no_longer_red"] is None
    saved = tmp_path / "tonight.json"
    saved.write_text(json.dumps(tonight))
    tomorrow = nightly_report.report([f"lane={evidence}"], str(saved))
    assert tomorrow["comparable"] is True and tomorrow["no_longer_red"] == []


def test_a_lane_left_out_is_not_comparable(tmp_path: Path) -> None:
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps({"phases": {"main": []}}))
    (evidence / "records.json").write_text(
        json.dumps({"verdict": "pass", "exit_code": 0, "failed_steps": []}))
    previous = tmp_path / "previous.json"
    previous.write_text(json.dumps({"red_steps": ["rust.a"], "measured": True,
                                    "lanes": [{"name": "lane"},
                                              {"name": "gone"}]}))
    result = nightly_report.report([f"lane={evidence}"], str(previous))
    assert result["comparable"] is False and result["no_longer_red"] is None


def test_fresh_directories_still_compare_and_a_dropped_step_is_not_fixed(
    tmp_path: Path,
) -> None:
    """Validate refuses a non-empty evidence directory, so tonight's path
    can't repeat last night's, and a step nobody planned didn't get fixed."""
    def night(name: str, planned: list[str], failed: list[str]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": planned}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": "failed" if failed else "pass", "exit_code": 1 if failed else 0,
             "failed_steps": failed, "no_result_steps": [],
             "not_launched": []}))
        return root

    first = nightly_report.report(
        [f"lane={night('run-1', ['rust.a', 'rust.b'], ['rust.a', 'rust.b'])}"], None)
    saved = tmp_path / "first.json"
    saved.write_text(json.dumps(first))
    second = nightly_report.report(
        [f"lane={night('run-2', ['rust.a'], [])}"], str(saved))
    assert second["comparable"] is True
    assert second["no_longer_red"] == ["lane/rust.a"]
    assert second["not_planned_tonight"] == ["lane/rust.b"]


def test_overlapping_lanes_cannot_manufacture_a_fix(tmp_path: Path) -> None:
    def night(name: str, planned: list[str], failed: list[str]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": planned}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": "failed" if failed else "pass", "exit_code": 1 if failed else 0,
             "failed_steps": failed, "no_result_steps": [],
             "not_launched": []}))
        return root

    first = nightly_report.report(
        [f"boxed={night('b1', ['rust.a'], ['rust.a'])}",
         f"portable={night('p1', ['rust.a'], [])}"], None)
    saved = tmp_path / "first.json"
    saved.write_text(json.dumps(first))
    second = nightly_report.report(
        [f"boxed={night('b2', ['rust.b'], [])}",
         f"portable={night('p2', ['rust.a'], [])}"], str(saved))
    assert second["no_longer_red"] == []
    assert second["not_planned_tonight"] == ["boxed/rust.a"]


def test_a_failed_lane_cannot_show_a_step_is_no_longer_red(tmp_path: Path) -> None:
    def night(name: str, planned: list[str], failed: list[str]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": planned}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": "failed" if failed else "pass",
             "exit_code": 1 if failed else 0, "failed_steps": failed, "no_result_steps": [],
             "not_launched": []}))
        return root

    first = nightly_report.report([f"lane={night('a', ['g.a', 'g.b'], ['g.b'])}"], None)
    saved = tmp_path / "first.json"
    saved.write_text(json.dumps(first))
    # g.a fails tonight, so g.b may never have launched.
    second = nightly_report.report([f"lane={night('b', ['g.a', 'g.b'], ['g.a'])}"], str(saved))
    assert second["no_longer_red"] == []
    corrupt = tmp_path / "corrupt.json"
    corrupt.write_text("{truncated")
    assert nightly_report.report([f"lane={tmp_path / 'b'}"], str(corrupt))["comparable"] is False


def test_a_slash_in_a_lane_name_refuses(tmp_path: Path) -> None:
    with pytest.raises(SystemExit):
        nightly_report.report([f"hosted/portable={tmp_path}"], None)
    (tmp_path / "plan.json").write_bytes(b'{"phases": {"main": ["caf\xc3')
    assert nightly_report._read_json(tmp_path / "plan.json") == {}


def test_validates_real_shape_measures_a_pass_and_not_a_failure(tmp_path: Path) -> None:
    """Records carry no failed_steps yet, and a clean pass already proves it."""
    def lane(name: str, verdict: str, code: int) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps(
            {"mode": "path", "phases": {"main": ["rust.a"], "gate_exclusive": []}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": verdict, "exit_code": code, "dag_exit_code": code, "files": []}))
        return root

    assert nightly_report.report([f"gate={lane('ok', 'pass', 0)}"], None)["measured"] is True
    failed = nightly_report.report([f"gate={lane('bad', 'failed', 1)}"], None)
    assert failed["measured"] is False and failed["unmeasured_lanes"] == ["gate"]


def test_a_skipped_dependent_is_not_a_regression(tmp_path: Path) -> None:
    def night(name: str, failed: list[str]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": ["g.a", "g.b"]}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": "failed", "exit_code": 1, "failed_steps": failed, "no_result_steps": [],
             "not_launched": []}))
        return root

    first = nightly_report.report([f"lane={night('a', ['g.a'])}"], None)
    saved = tmp_path / "first.json"
    saved.write_text(json.dumps(first))
    second = nightly_report.report([f"lane={night('b', ['g.b'])}"], str(saved))
    assert second["new_red"] == []
    assert second["red_after_failed_lane"] == ["lane/g.b"]


def test_a_real_regression_still_reads_as_new(tmp_path: Path) -> None:
    """The gate works per lane: one lane passed, the other didn't."""
    def night(name: str, failed: list[str]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": ["g.a", "g.b"]}}))
        (root / "records.json").write_text(json.dumps(
            {"verdict": "failed" if failed else "pass",
             "exit_code": 1 if failed else 0, "failed_steps": failed, "no_result_steps": [],
             "not_launched": []}))
        return root

    first = nightly_report.report(
        [f"good={night('g1', [])}", f"bad={night('b1', ['g.a'])}"], None)
    saved = tmp_path / "first.json"
    saved.write_text(json.dumps(first))
    second = nightly_report.report(
        [f"good={night('g2', ['g.b'])}", f"bad={night('b2', ['g.b'])}"], str(saved))
    assert second["new_red"] == ["good/g.b"]
    assert second["red_after_failed_lane"] == ["bad/g.b"]


def test_a_mixed_lane_does_not_read_as_measured(tmp_path: Path) -> None:
    """One failure beside a no-result step used to hide the second."""
    root = tmp_path / "lane"
    root.mkdir()
    (root / "plan.json").write_text(json.dumps(
        {"phases": {"main": ["rust.a", "rust.b"], "gate_exclusive": ["cross.x"]}}))
    (root / "records.json").write_text(json.dumps(
        {"verdict": "failed", "exit_code": 1, "failed_steps": ["rust.a"],
         "failed": [{"tag": "rust.a", "reason": "exit 1"}],
         "no_result_steps": ["rust.b"]}))
    result = nightly_report.report([f"gate={root}"], None)
    assert result["measured"] is False
    assert result["lanes"][0]["no_result"] == ["rust.b"]  # type: ignore[index]


def test_a_passing_lane_with_stranded_steps_is_not_measured(tmp_path: Path) -> None:
    root = tmp_path / "lane"
    root.mkdir()
    (root / "plan.json").write_text(json.dumps(
        {"phases": {"main": ["g.x", "setup.node22"]}}))
    (root / "records.json").write_text(json.dumps(
        {"verdict": "pass", "exit_code": 0, "failed_steps": [],
         "not_launched": ["g.x", "setup.node22"]}))
    result = nightly_report.report([f"gate={root}"], None)
    assert result["measured"] is False


def test_a_previous_report_answers_to_tonights_standard(tmp_path: Path) -> None:
    """#3244: a pre-fix passing lane that stranded g.x can't make g.x a
    new regression tonight, and neither can a pass that exited nonzero."""
    def lane(name: str, records: dict[str, object]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": ["g.x"]}}))
        (root / "records.json").write_text(json.dumps(records))
        return root

    tonight = lane("tonight", {"verdict": "failed", "exit_code": 1,
                                "failed_steps": ["g.x"], "no_result_steps": [],
                                "not_launched": []})
    base: dict[str, object] = {
        "name": "lane", "planned": ["g.x"], "failed": [], "verdict": "pass",
        "exit_code": 0, "no_result": [], "not_launched": [],
        "complete": True, "failed_steps_known": True, "unrun_known": True, "well": True}
    variants: list[dict[str, object]] = [
        {**base, "not_launched": ["g.x"]},
        {**base, "no_result": ["g.x"]},
        {**base, "exit_code": 1},
        {**base, "exit_code": True},
        {k: v for k, v in base.items() if k not in ("no_result", "not_launched")},
        {**base, "verdict": "failed", "failed": ["g.x"], "exit_code": 0},
        {**base, "verdict": "failed", "failed": ["g.x"], "exit_code": 1,
         "not_launched": ["g.x"]},
        {**base, "not_launched": ["g.elsewhere"]},
    ]
    for index, old_lane in enumerate(variants):
        previous = tmp_path / f"previous-{index}.json"
        previous.write_text(json.dumps({
            "red_steps": old_lane["failed"], "measured": True, "lanes": [old_lane]}))
        result = nightly_report.report([f"lane={tonight}"], str(previous))
        assert result["comparable"] is False, old_lane
        assert result["new_red"] is None, old_lane
    # The honest previous pass still compares, regression and all.
    previous = tmp_path / "honest.json"
    previous.write_text(json.dumps(
        {"red_steps": [], "measured": True, "lanes": [base]}))
    result = nightly_report.report([f"lane={tonight}"], str(previous))
    assert result["comparable"] is True and result["new_red"] == ["lane/g.x"]
    # Tonight answers to it as well.
    for index, records in enumerate((
            {"verdict": "pass", "exit_code": 1, "failed_steps": []},
            {"verdict": "failed", "exit_code": 0, "failed_steps": ["g.x"]},
            {"verdict": "pass", "exit_code": 0, "failed_steps": [],
             "not_launched": "g.x"},
            {"verdict": "failed", "exit_code": 1, "failed_steps": ["g.x"],
             "not_launched": ["g.x"]})):
        bad = lane(f"bad-{index}", records)
        assert nightly_report.report([f"lane={bad}"], None)["measured"] is False, records


def test_backfilled_old_evidence_cannot_invent_a_regression(tmp_path: Path) -> None:
    """#3244: evidence that predates the unrun fields still measures its
    own night, but its empty lists aren't evidence the next night can
    compare against. The chain recovers a night later."""
    def lane(name: str, records: dict[str, object]) -> Path:
        root = tmp_path / name
        root.mkdir()
        (root / "plan.json").write_text(json.dumps({"phases": {"main": ["g.x"]}}))
        (root / "records.json").write_text(json.dumps(records))
        return root

    old = nightly_report.report(
        [f"lane={lane('old', {'verdict': 'pass', 'exit_code': 0})}"], None)
    assert old["measured"] is True
    assert old["lanes"][0]["unrun_known"] is False  # type: ignore[index]
    saved = tmp_path / "old.json"
    saved.write_text(json.dumps(old))
    current = {"verdict": "failed", "exit_code": 1, "failed_steps": ["g.x"],
               "no_result_steps": [], "not_launched": []}
    tonight = nightly_report.report([f"lane={lane('new', current)}"], str(saved))
    assert tonight["measured"] is True and tonight["comparable"] is False
    assert tonight["new_red"] is None
    saved.write_text(json.dumps(tonight))
    tomorrow = nightly_report.report([f"lane={lane('newer', current)}"], str(saved))
    assert tomorrow["comparable"] is True and tomorrow["still_red"] == ["lane/g.x"]


def test_cross_obligations_compose_across_lanes(tmp_path: Path) -> None:
    import hashlib, json
    def lane(name: str, verdict: str, cross: dict[str, object]) -> str:
        root=tmp_path/name; (root/"cross-coverage").mkdir(parents=True)
        raw=json.dumps(cross).encode(); (root/"cross-coverage/x.json").write_bytes(raw)
        (root/"plan.json").write_text(json.dumps({"phases":{"main":["cross.a"],"gate_exclusive":[]}}))
        (root/"records.json").write_text(json.dumps({"verdict":verdict,"exit_code":0,"failed_steps":[],"no_result_steps":[],"not_launched":[],"commit":"a"*40,"dirty":False,"schema":1,"cross_coverage":{},"case_timings":{},"files":[{"path":"cross-coverage/x.json","sha256":hashlib.sha256(raw).hexdigest()}]}))
        return f"{name}={root}"
    hosted=lane("h","partial",{"tool":"dagrun","verdict":"PARTIAL","skipped":[{"label":"box","kind":"boxing","reason":"no cgroup"}],"passed":[]})
    assert not nightly_report.report([hosted],None,"a"*40)["measured"]
    real=lane("r","pass",{"tool":"dagrun","verdict":"OK","skipped":[],"passed":["box"]})
    assert nightly_report.report([hosted,real],None,"a"*40)["measured"]
    assert not nightly_report.report([hosted,real],None,"stale")["measured"]


def test_deleted_cross_record_refuses(tmp_path: Path) -> None:
    root=tmp_path/"lane"; root.mkdir()
    (root/"plan.json").write_text('{"phases":{"main":["cross.a"],"gate_exclusive":[]}}')
    (root/"records.json").write_text('{"verdict":"partial","exit_code":0,"failed_steps":[],"no_result_steps":[],"not_launched":[],"schema":1,"dirty":false,"commit":"'+'a'*40+'","cross_coverage":{},"case_timings":{},"files":[{"path":"cross-coverage/x.json","sha256":"x"}]}')
    assert not nightly_report.report([f"lane={root}"],None,"a"*40)["measured"]


def test_unproved_lane_is_named(tmp_path: Path) -> None:
    root=tmp_path/"lane"; (root/"cross-coverage").mkdir(parents=True)
    import hashlib
    raw=json.dumps({"tool":"dagrun","node":"cross.a","verdict":"INCOMPLETE","skipped":[{"label":"box","kind":"boxing"}],"passed":[]}).encode()
    (root/"cross-coverage/x.json").write_bytes(raw)
    (root/"plan.json").write_text('{"phases":{"main":["cross.a"]}}')
    (root/"records.json").write_text(json.dumps({"verdict":"failed","exit_code":1,"failed_steps":["cross.a"],"no_result_steps":[],"not_launched":[],"schema":1,"dirty":False,"commit":"a"*40,"cross_coverage":{"expected_nodes":["cross.a"]},"case_timings":{},"files":[{"path":"cross-coverage/x.json","sha256":hashlib.sha256(raw).hexdigest()}]}))
    result=nightly_report.report([f"lane={root}"],None,"a"*40)
    lanes=result["lanes"]; assert isinstance(lanes,list) and isinstance(lanes[0],dict) and lanes[0]["well"] is True and lanes[0]["complete"] is True and lanes[0]["cross_owed"]==[["dagrun","box","boxing"]] and not result["measured"] and result["unmeasured_lanes"]==["lane"]


def test_stranded_record_cannot_prove(tmp_path: Path) -> None:
    import hashlib
    root=tmp_path/"lane"; (root/"cross-coverage").mkdir(parents=True)
    raw=json.dumps({"tool":"dagrun","node":"cross.a","verdict":"OK","skipped":[],"passed":["box"]}).encode()
    (root/"cross-coverage/x.json").write_bytes(raw)
    (root/"plan.json").write_text('{"phases":{"main":["cross.a","rust.b"]}}')
    (root/"records.json").write_text(json.dumps({"verdict":"failed","exit_code":1,"failed_steps":["rust.b"],"no_result_steps":[],"not_launched":["cross.a"],"schema":1,"dirty":False,"commit":"a"*40,"cross_coverage":{"expected_nodes":["cross.a"]},"case_timings":{},"files":[{"path":"cross-coverage/x.json","sha256":hashlib.sha256(raw).hexdigest()}]}))
    result=nightly_report.report([f"lane={root}"],None,"a"*40)
    assert not result["measured"] and result["unmeasured_lanes"]==["lane"]


def _lane(tmp_path: Path, name: str, verdict: str, cross: dict[str, object], failed: list[str], unlaunched: list[str] | None = None) -> str:
    import hashlib
    root=tmp_path/name; (root/"cross-coverage").mkdir(parents=True)
    raw=json.dumps(cross).encode(); (root/"cross-coverage/x.json").write_bytes(raw)
    (root/"plan.json").write_text('{"phases":{"main":["cross.a"]}}')
    (root/"records.json").write_text(json.dumps({"verdict":verdict,"exit_code":1 if failed else 0,"failed_steps":failed,"no_result_steps":[],"not_launched":unlaunched or [],"schema":1,"dirty":False,"commit":"a"*40,"cross_coverage":{"expected_nodes":["cross.a"]},"case_timings":{},"files":[{"path":"cross-coverage/x.json","sha256":hashlib.sha256(raw).hexdigest()}]}))
    return f"{name}={root}"


def test_red_and_partial_proof_directions(tmp_path: Path) -> None:
    red=_lane(tmp_path,"red","failed",{"tool":"dagrun","node":"cross.a","verdict":"INCOMPLETE","skipped":[{"label":"box","kind":"boxing","allowed":False}],"passed":[]},["cross.a"])
    proof=_lane(tmp_path,"proof","pass",{"tool":"dagrun","node":"cross.a","verdict":"OK","skipped":[],"passed":["box"]},[])
    assert nightly_report.report([red,proof],None,"a"*40)["measured"] is True
    partial=_lane(tmp_path,"partial","partial",{"tool":"dagrun","node":"cross.a","verdict":"PARTIAL","skipped":[{"label":"box","kind":"boxing","allowed":True}],"passed":[]},[])
    result=nightly_report.report([partial],None,"a"*40)
    assert result["unmeasured_lanes"]==["partial"]
    assert nightly_report.report([partial,proof],None,"a"*40)["unmeasured_lanes"]==[]


def test_stranded_proof_beside_debtor(tmp_path: Path) -> None:
    partial=_lane(tmp_path,"partial","partial",{"tool":"dagrun","node":"cross.a","verdict":"PARTIAL","skipped":[{"label":"box","kind":"boxing","allowed":True}],"passed":[]},[])
    stranded=_lane(tmp_path,"stranded","failed",{"tool":"dagrun","node":"cross.a","verdict":"OK","skipped":[],"passed":["box"]},[], ["cross.a"])
    result=nightly_report.report([partial,stranded],None,"a"*40)
    assert result["measured"] is False
