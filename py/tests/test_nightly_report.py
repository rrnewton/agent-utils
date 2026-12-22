"""The nightly inventory, cold receipt and report (#3244)."""

from __future__ import annotations

import json
import sys
from collections.abc import Sequence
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
        {"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": ["rust.a"]}))
    previous = tmp_path / "previous.json"
    previous.write_text(json.dumps({"red_steps": ["rust.a", "python.b"],
                                    "measured": True,
                                    "lanes": [{"name": "lane", "failed": ["rust.a", "python.b"],
                                               "planned": ["rust.a", "python.b"],
                                               "complete": True, "commit": "a" * 40, "verdict": "failed",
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
    (evidence / "records.json").write_text(json.dumps({"commit": "a" * 40, "verdict": "failed", "exit_code": 1}))
    result = nightly_report.report([f"lane={evidence}"], None)
    assert result["lanes"][0]["failed_steps_known"] is False  # type: ignore[index]


def test_an_unmeasured_lane_never_becomes_a_fixed_step(tmp_path: Path) -> None:
    evidence = tmp_path / "lane"
    evidence.mkdir()
    (evidence / "plan.json").write_text(json.dumps({"phases": {"main": ["rust.a"]}}))
    (evidence / "records.json").write_text(
        json.dumps({"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": None}))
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
        json.dumps({"commit": "a" * 40, "verdict": "pass", "exit_code": 0, "failed_steps": [],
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
        json.dumps({"commit": "a" * 40, "verdict": "pass", "exit_code": 0, "failed_steps": []}))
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
            {"commit": "a" * 40, "verdict": "failed" if failed else "pass", "exit_code": 1 if failed else 0,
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
            {"commit": "a" * 40, "verdict": "failed" if failed else "pass", "exit_code": 1 if failed else 0,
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
            {"commit": "a" * 40, "verdict": "failed" if failed else "pass",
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
            {"commit": "a" * 40, "verdict": verdict, "exit_code": code, "dag_exit_code": code, "files": []}))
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
            {"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": failed, "no_result_steps": [],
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
            {"commit": "a" * 40, "verdict": "failed" if failed else "pass",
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
        {"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": ["rust.a"],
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
        {"commit": "a" * 40, "verdict": "pass", "exit_code": 0, "failed_steps": [],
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

    tonight = lane("tonight", {"commit": "a" * 40, "verdict": "failed", "exit_code": 1,
                                "failed_steps": ["g.x"], "no_result_steps": [],
                                "not_launched": []})
    base: dict[str, object] = {
        "name": "lane", "planned": ["g.x"], "failed": [], "commit": "a" * 40, "verdict": "pass",
        "exit_code": 0, "no_result": [], "not_launched": [],
        "complete": True, "failed_steps_known": True, "unrun_known": True, "well": True}
    variants: list[dict[str, object]] = [
        {**base, "not_launched": ["g.x"]},
        {**base, "no_result": ["g.x"]},
        {**base, "exit_code": 1},
        {**base, "exit_code": True},
        {k: v for k, v in base.items() if k not in ("no_result", "not_launched")},
        {**base, "commit": "a" * 40, "verdict": "failed", "failed": ["g.x"], "exit_code": 0},
        {**base, "commit": "a" * 40, "verdict": "failed", "failed": ["g.x"], "exit_code": 1,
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
            {"commit": "a" * 40, "verdict": "pass", "exit_code": 1, "failed_steps": []},
            {"commit": "a" * 40, "verdict": "failed", "exit_code": 0, "failed_steps": ["g.x"]},
            {"commit": "a" * 40, "verdict": "pass", "exit_code": 0, "failed_steps": [],
             "not_launched": "g.x"},
            {"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": ["g.x"],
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
        [f"lane={lane('old', {'commit': 'a'*40, 'verdict': 'pass', 'exit_code': 0})}"], None)
    assert old["measured"] is True
    assert old["lanes"][0]["unrun_known"] is False  # type: ignore[index]
    saved = tmp_path / "old.json"
    saved.write_text(json.dumps(old))
    current = {"commit": "a" * 40, "verdict": "failed", "exit_code": 1, "failed_steps": ["g.x"],
               "no_result_steps": [], "not_launched": []}
    tonight = nightly_report.report([f"lane={lane('new', current)}"], str(saved))
    assert tonight["measured"] is True and tonight["comparable"] is False
    assert tonight["new_red"] is None
    saved.write_text(json.dumps(tonight))
    tomorrow = nightly_report.report([f"lane={lane('newer', current)}"], str(saved))
    assert tomorrow["comparable"] is True and tomorrow["still_red"] == ["lane/g.x"]


SHA = "a" * 40
BOX = {"label": "box", "kind": "boxing", "reason": "no cgroup", "allowed": True}
REQUIRED = {**BOX, "allowed": False}


def _record(verdict: str = "PARTIAL", skipped: list[object] | None = None,
            passed: list[str] | None = None, **kw: object) -> dict[str, object]:
    record: dict[str, object] = {"schema": 1, "tool": "dagrun", "node": "cross.a",
                                 "commit": "a" * 40, "verdict": verdict, "checks": 1,
                                 "skipped": [BOX] if skipped is None else skipped,
                                 "passed": passed or []}
    record.update(kw)
    return {k: v for k, v in record.items() if v != "DELETE"}


def _lane(tmp_path: Path, name: str, verdict: str = "partial",
          cross: Sequence[object] | None = None, failed: list[str] | None = None,
          unlaunched: list[str] | None = None, records: dict[str, object] | None = None,
          planned: list[str] | None = None, expected: list[str] | None = None,
          tools: dict[str, list[str]] | None = None, timing: bool = True,
          timing_files: dict[str, bytes] | None = None) -> str:
    """Evidence from the producer's own accounting, summaries included."""
    import hashlib
    import case_timings
    import validate
    root = tmp_path / name
    root.mkdir(parents=True)
    planned = planned or ["cross.a", "cross.live", "x.b"]
    expected = ["cross.a"] if expected is None else expected
    tools = tools or {tag: ["dagrun", "cpuset-alloc"] if tag == "cross.live" else ["dagrun"]
                      for tag in expected}
    only = [tag for tag in expected if tag == "cross.live"]
    (root / "plan.json").write_text(json.dumps({
        "schema": validate.EVIDENCE_PLAN_SCHEMA,
        "phases": {"main": planned, "gate_exclusive": []},
        "expected_cross_nodes": expected, "expected_timing_gates": ["x.b"],
        "expected_cross_tools": tools, "cross_only_kind_nodes": only}))
    for index, item in enumerate([_record()] if cross is None else cross):
        (root / "cross-coverage").mkdir(exist_ok=True)
        raw = item if isinstance(item, bytes) else json.dumps(item).encode()
        (root / f"cross-coverage/x{index}.json").write_bytes(raw)
    if timing and "x.b" not in (failed or []) and "x.b" not in (unlaunched or []):
        (root / "case-timings").mkdir(exist_ok=True)
        (root / "case-timings/t.json").write_text(json.dumps({
            "schema": case_timings.SCHEMA, "runner": "pytest", "gate": "x.b",
            "nested": False, "inventory": ["case"],
            "cases": [{"case_id": "case", "outcome": "pass", "duration_s": 0.1}]}))
    for rel, raw in (timing_files or {}).items():
        path = root / rel; path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
    cov = validate.cross_coverage_report(
        root / "cross-coverage", expected, bound=True, planned=frozenset(planned),
        failed_nodes=frozenset(failed or []), stranded_nodes=frozenset(unlaunched or []),
        expected_tools=tools, only_kind_nodes=frozenset(only))
    verified = case_timings.verify_directory(root / "case-timings", expected_gates=["x.b"],
                                             failed_gates=frozenset(failed or []))
    files = [{"path": path.relative_to(root).as_posix(), "bytes": path.stat().st_size,
              "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
             for sub in ("cross-coverage", "case-timings") if (root / sub).is_dir()
             for path in sorted((root / sub).rglob("*")) if path.is_file()]
    body: dict[str, object] = {
        "schema": validate.EVIDENCE_RECORDS_SCHEMA, "commit": SHA, "dirty": False,
        "verdict": verdict, "exit_code": 1 if failed else 0,
        "dag_exit_code": 1 if failed else 0,
        "failed_steps": failed or [], "failed": [{"tag": t} for t in failed or []],
        "no_result_steps": [], "not_launched": unlaunched or [], "runtime_skips": [],
        "cross_coverage": {"expected_nodes": expected, "missing_nodes": cov.missing,
                           "skipped_checks": cov.skipped, "skipped_by_kind": dict(cov.by_kind),
                           "unreadable_records": cov.unreadable, "lines": cov.lines,
                           "measured_lines": list(cov.measured), "problems": list(cov.problems)},
        "case_timings": {"expected_gates": ["x.b"], "missing_gates": list(verified.missing_gates),
                         "problems": verified.problems + validate.timing_contradictions(verified, frozenset(failed or [])),
                         "lines": case_timings.render_report(verified)},
        "files": files}
    body.update(records or {})
    (root / "records.json").write_text(json.dumps(
        {k: v for k, v in body.items() if v != "DELETE"}))
    return f"{name}={root}"


def _proof(tmp_path: Path, name: str = "r", labels: list[str] | None = None) -> str:
    return _lane(tmp_path, name, "pass", [_record("OK", [], labels or ["box"])])


def test_cross_obligations_compose_across_lanes(tmp_path: Path) -> None:
    hosted = _lane(tmp_path, "h")
    alone = nightly_report.report([hosted], None, SHA)
    assert not alone["measured"] and alone["unmeasured_lanes"] == ["h"]
    lane0 = alone["lanes"][0]  # type: ignore[index]
    # Well and named only by the owed term: deleting that term reds this.
    assert lane0["well"] is True and lane0["cross_owed"] == [["dagrun", "box", "boxing"]]
    assert nightly_report.report([hosted, _proof(tmp_path)], None, SHA)["measured"]
    no_commit = nightly_report.report([hosted, _proof(tmp_path, "r2")], None)
    assert not no_commit["measured"] and "commit" in str(no_commit["unmeasured_reason"])
    assert not nightly_report.report([hosted, _proof(tmp_path, "r3")], None, "b" * 40)["measured"]


def test_red_node_measures_with_its_record_and_owes_nothing(tmp_path: Path) -> None:
    for index, record in enumerate((
            _record("INCOMPLETE", [REQUIRED], ["ran"]),
            _record("FAILED", [BOX], ["ran"]), _record("FAILED", [], ["ran"]))):
        lane = _lane(tmp_path, f"red{index}", "failed", [record], failed=["cross.a"])
        for commit in (SHA, None):
            result = nightly_report.report([lane], None, commit)
            assert result["measured"] is True, (record, commit)
            assert result["lanes"][0]["cross_owed"] == []  # type: ignore[index]
    # Multi-tool siblings may pass beside the tool that failed.
    multi = _lane(tmp_path, "multi", "failed",
                  [_record("INCOMPLETE", [REQUIRED], ["ran"]),
                   _record("OK", [], ["box"], tool="cpuset-alloc")], failed=["cross.a"], tools={"cross.a": ["dagrun", "cpuset-alloc"]})
    assert nightly_report.report([multi], None, SHA)["measured"]
    # Live-scope joins tools with &&: OK-only and both-OK under a red are a
    # crash and a timeout, not contradictions. Red passes are real proof.
    for index, records_ in enumerate((
            [_record("OK", [], ["box"])],
            [_record("OK", [], ["live"], node="cross.live", only_kind="delegated-live-scope")],
            [_record("OK", [], ["live"], node="cross.live", only_kind="delegated-live-scope"),
             _record("OK", [], [], node="cross.live", tool="cpuset-alloc",
                     only_kind="delegated-live-scope")])):
        expected = ["cross.a"] if index == 0 else ["cross.live"]
        lane = _lane(tmp_path, f"okred{index}", "failed", records_,
                     failed=expected, expected=expected)
        assert nightly_report.report([lane], None, SHA)["measured"], index
    diverged = _lane(tmp_path, "diverged", "failed",
                     [_record("FAILED", [], ["box"])], failed=["cross.a"])
    assert nightly_report.report([_lane(tmp_path, "debtor"), diverged], None, SHA)["measured"]
    # The same red record in a passing or unrelated-failed lane refuses,
    # proof or no proof, and can't prove a partial either.
    for index, lane in enumerate((
            _lane(tmp_path, "pass", "pass", [_record("INCOMPLETE", [REQUIRED], ["ran"])]),
            _lane(tmp_path, "unrel", "failed", [_record("FAILED", [], ["box"])], failed=["x.b"]))):
        debtor = _lane(tmp_path, f"d{index}")
        result = nightly_report.report([debtor, lane], None, SHA)
        unmeasured = result["unmeasured_lanes"]; assert isinstance(unmeasured, list)
        assert not result["measured"] and set(unmeasured) == {f"d{index}", lane.split("=")[0]}


def test_stranded_records_never_prove_however_they_are_named(tmp_path: Path) -> None:
    stranded = _lane(tmp_path, "s", "failed", [], failed=["x.b"], unlaunched=["cross.a"],
                     records={"runtime_skips": [{"tag": "cross.a", "reason": "no host"}]})
    honest = nightly_report.report([stranded], None, SHA)
    assert honest["measured"] is True
    assert honest["lanes"][0]["absent_cross"] == {"cross.a": "no host"}  # type: ignore[index]
    for index, node in enumerate(("cross.a", None, 5, "cross.live", "cross.elsewhere", "")):
        debtor = _lane(tmp_path, f"d{index}")
        fake = _lane(tmp_path, f"f{index}", "failed",
                     [_record("OK", [], ["box"], node=node)], failed=["x.b"],
                     unlaunched=["cross.a"])
        result = nightly_report.report([debtor, fake], None, SHA)
        assert not result["measured"], node
        assert f"d{index}" in result["unmeasured_lanes"], node  # type: ignore[operator]


def test_malformed_and_lying_evidence_refuses_without_crashing(tmp_path: Path) -> None:
    cases: list[object] = [
        _record(skipped=[{"label": "box", "kind": ["boxing"], "reason": "x", "allowed": True}]),
        _record(skipped=[{"label": "box", "kind": {"b": 1}, "reason": "x", "allowed": True}]),
        _record(skipped=[{**BOX, "allowed": "true"}]), _record(skipped=[{**BOX, "allowed": 1}]),
        _record(skipped=[{k: v for k, v in BOX.items() if k != "allowed"}]),
        _record(tool="whatever"), {k: v for k, v in _record().items() if k != "passed"}, _record(schema=999),
        _record("OK", [BOX]), _record("PARTIAL", [REQUIRED]),
        _record("INCOMPLETE", [BOX]), b"{truncated",
    ]
    for index, case in enumerate(cases):
        lane = _lane(tmp_path, f"bad{index}", "pass", [case])
        assert not nightly_report.report([lane], None, SHA)["measured"], case
        assert not nightly_report.report([lane], None)["measured"], case
    # Summaries that lie, shrunk expectations, deleted timing inventory,
    # absent unrun fields and a stale legacy lane under a commit.
    lying = _lane(tmp_path, "lying", "failed", [], failed=["x.b"], unlaunched=["cross.a"],
                  records={"cross_coverage": {"expected_nodes": ["cross.a"], "missing_nodes": [],
                           "skipped_checks": 99, "skipped_by_kind": {}, "unreadable_records": 99,
                           "lines": [], "measured_lines": []}})
    shrunk = _lane(tmp_path, "shrunk", records={"cross_coverage": {
        "expected_nodes": [], "missing_nodes": [], "skipped_checks": 1, "skipped_by_kind": {},
        "unreadable_records": 0, "lines": [], "measured_lines": []}})
    unrun = _lane(tmp_path, "unrun", "failed", [_record("INCOMPLETE", [REQUIRED])],
                  failed=["cross.a"], records={"no_result_steps": "DELETE", "not_launched": "DELETE"})
    unknown = _lane(tmp_path, "unknown", records={"failed_steps": None})
    for lane in (lying, shrunk, unrun, unknown):
        result = nightly_report.report([lane, _proof(tmp_path, f"p{lane.split('=')[0]}")], None, SHA)
        assert not result["measured"] and result["unmeasured_lanes"], lane
    legacy = tmp_path / "legacy"; legacy.mkdir()
    (legacy / "plan.json").write_text('{"phases":{"main":["g.x"]}}')
    (legacy / "records.json").write_text(json.dumps(
        {"verdict": "pass", "exit_code": 0, "commit": "b" * 40, "dirty": True}))
    assert not nightly_report.report([f"legacy={legacy}"], None, SHA)["measured"]


def test_delegated_skip_is_judged_before_subtraction(tmp_path: Path) -> None:
    live = _record("OK", [], ["live"], node="cross.live", only_kind="delegated-live-scope")
    delegated = {"label": "live", "kind": "delegated-live-scope", "reason": "x", "allowed": True}
    live2 = _record("OK", [], [], node="cross.live", tool="cpuset-alloc",
                    only_kind="delegated-live-scope")
    genuine = _lane(tmp_path, "g", "pass", [_record(skipped=[delegated]), live, live2],
                    expected=["cross.a", "cross.live"])
    # Red live node whose OK record measured the delegated skip: validate
    # writes the bound summary, so producer evidence measures.
    red_live = _lane(tmp_path, "rl", "failed",
                     [_record(skipped=[delegated]), live,
                      _record("FAILED", [], [], node="cross.live", tool="cpuset-alloc",
                              only_kind="delegated-live-scope")],
                     failed=["cross.live"], expected=["cross.a", "cross.live"])
    assert nightly_report.report([red_live], None, SHA)["measured"]
    assert nightly_report.report([genuine], None, SHA)["measured"]
    absent_label = _lane(tmp_path, "a", "pass",
                         [_record(skipped=[{"kind": "delegated-live-scope", "reason": "x", "allowed": True}]),
                          _record("OK", [], ["None"], node="cross.live", only_kind="delegated-live-scope"), live2],
                         expected=["cross.a", "cross.live"])
    assert not nightly_report.report([absent_label], None, SHA)["measured"]


def test_previous_report_must_be_typed_and_honest(tmp_path: Path) -> None:
    tonight = _proof(tmp_path, "h")
    base: dict[str, object] = {"name": "h", "planned": ["cross.a", "x.b"], "verdict": "partial",
                               "exit_code": 0, "failed": [], "no_result": [], "not_launched": [],
                               "well": True, "failed_steps_known": True, "unrun_known": True,
                               "commit": SHA, "cross_owed": [["dagrun", "box", "boxing"]],
                               "cross_passed": []}
    for index, lane in enumerate((
            {**base, "cross_passed": 5}, {**base, "cross_owed": 5},
            {**base, "exit_code": 99, "failed": ["x.b"]},

            {**base, "cross_passed": [["dagrun", "box"]]},  # self-proved
            {**base, "cross_owed": []})):
        previous = tmp_path / f"prev{index}.json"
        previous.write_text(json.dumps({"measured": True, "commit": SHA,
                                        "red_steps": lane["failed"], "lanes": [lane]}))
        result = nightly_report.report([tonight], str(previous), SHA)
        assert result["comparable"] is False and result["no_longer_red"] is None, lane
    # A generated honest red night compares, and only then shows the fix.
    red = _lane(tmp_path, "red", "failed", [_record("INCOMPLETE", [REQUIRED], ["ran"])],
                failed=["cross.a"])
    saved = tmp_path / "red.json"
    saved.write_text(json.dumps(nightly_report.report([red], None, SHA)))
    result = nightly_report.report([_proof(tmp_path, "red2").replace("red2=", "red=", 1)],
                                   str(saved), SHA)
    assert result["comparable"] is True and result["no_longer_red"] == ["red/cross.a"]


def test_current_claims_tools_and_timing_cannot_be_deleted(tmp_path: Path) -> None:
    import json as _json
    def mutate(name: str, plan: dict[str, object] | None = None,
               records: dict[str, object] | None = None) -> str:
        lane = _proof(tmp_path, name)
        root = Path(lane.split("=", 1)[1])
        for filename, changes in (("plan.json", plan), ("records.json", records)):
            if changes is None:
                continue
            body = _json.loads((root / filename).read_text())
            body.update(changes)
            (root / filename).write_text(_json.dumps(
                {k: v for k, v in body.items() if v != "DELETE"}))
        return lane
    deleted = mutate("del", {"expected_cross_nodes": "DELETE", "expected_cross_tools": "DELETE"},
                     {"cross_coverage": "DELETE", "case_timings": "DELETE",
                      "runtime_skips": "DELETE", "files": "DELETE"})
    cases = [
        deleted, mutate("tools", {"expected_cross_tools": {}}),
        mutate("schema", {"schema": "garbage"}),
        _lane(tmp_path, "no-timing", "pass", [_record("OK", [], ["box"])], timing=False),
        # Missing tool, duplicate tool, self-measured delegated, checks None.
        _lane(tmp_path, "missing-tool", "pass",
              [_record("OK", [], ["live"], node="cross.live", only_kind="delegated-live-scope")],
              expected=["cross.live"]),
        _lane(tmp_path, "dup", "failed", [_record("FAILED", []), _record("OK", [], ["box"])],
              failed=["cross.a"]),
        _lane(tmp_path, "self", "pass",
              [_record(skipped=[{"label": "live", "kind": "delegated-live-scope",
                                 "reason": "x", "allowed": True}]),
               _record("OK", [], ["live"], only_kind="delegated-live-scope")]),
        _lane(tmp_path, "none", "pass", [_record("OK", [], ["box"], checks=None)]),
        _lane(tmp_path, "wrong-tool", "pass", [_record("OK", [], ["box"], tool="cpuset-alloc")]),
    ]
    for lane in cases:
        assert not nightly_report.report([lane], None, SHA)["measured"], lane
    # Garbage timing, inventoried and hashed, is still garbage.
    lane = _proof(tmp_path, "garbage-timing")
    root = Path(lane.split("=", 1)[1])
    (root / "case-timings/t.json").write_text('{"schema": "nope"}')
    import hashlib
    body = _json.loads((root / "records.json").read_text())
    for item in body["files"]:
        path = root / item["path"]
        item["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
        item["bytes"] = path.stat().st_size
    (root / "records.json").write_text(_json.dumps(body))
    assert not nightly_report.report([lane], None, SHA)["measured"]
    # Different commits don't measure together, owed or not.
    other = _lane(tmp_path, "other", "failed", [_record("FAILED", [])], failed=["cross.a"],
                  records={"commit": "b" * 40})
    assert not nightly_report.report([_proof(tmp_path, "clean"), other], None)["measured"]
    # Runtime skip outside not_launched, and a timing-kind previous whose
    # label another lane proves (deleting the kind check reds this).
    runtime = _lane(tmp_path, "runtime", "failed", [_record("OK", [], ["box"])], failed=["x.b"],
                    records={"runtime_skips": [{"tag": "cross.a", "reason": "no host"}]})
    assert not nightly_report.report([runtime], None, SHA)["measured"]
    previous = tmp_path / "timing-prev.json"
    lane_old: dict[str, object] = {"name": "h", "planned": ["cross.a", "x.b"], "verdict": "partial",
        "exit_code": 0, "failed": [], "no_result": [], "not_launched": [], "well": True,
        "failed_steps_known": True, "unrun_known": True, "commit": SHA,
        "cross_owed": [["dagrun", "box", "timing"]], "cross_passed": []}
    proof_old = {**lane_old, "name": "r", "verdict": "pass", "cross_owed": [],
                 "cross_passed": [["dagrun", "box"]]}
    previous.write_text(json.dumps({"measured": True, "commit": SHA, "red_steps": [],
                                    "lanes": [lane_old, proof_old]}))
    result = nightly_report.report([_proof(tmp_path, "h"), _proof(tmp_path, "r")],
                                   str(previous), SHA)
    assert result["comparable"] is False


def test_validate_itself_writes_bound_evidence_and_verdicts(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    """The seam: validate.main, not the fixture, does the bound reading."""
    import validate
    monkeypatch.setattr(validate.slot_root, "slot_root_problem", lambda *_a, **_k: None)  # type: ignore[attr-defined]
    monkeypatch.setattr(validate, "_evidence_identity", lambda: (SHA, False))
    monkeypatch.setattr(validate, "record_local_validate", lambda *_a, **_k: None)
    monkeypatch.setattr(validate, "record_local_validate_pass", lambda: None)
    monkeypatch.setattr(validate, "host_env", lambda _e: {})
    monkeypatch.setattr(validate, "selected_timing_gates", lambda *_a, **_k: [])
    a, live = "cross.dagrun.differential", "cross.dagrun.live-scope"
    delegated = {"label": "live", "kind": "delegated-live-scope", "reason": "x", "allowed": True}
    scenarios = [
        ("red-live", [a, live], 1, [[{"tag": live}]],
         [_record(skipped=[delegated], passed=["ran"], node=a),
          _record("OK", [], ["live"], node=live, only_kind="delegated-live-scope"),
          _record("FAILED", [], ["c"], node=live, tool="cpuset-alloc",
                  only_kind="delegated-live-scope")], True),
        ("missing-tool", [live], 0, [[]],
         [_record("OK", [], ["live"], node=live, only_kind="delegated-live-scope")], False),
    ]
    for name, expected, code, phases, records_, measures in scenarios:
        monkeypatch.setattr(validate, "selected_cross_nodes",
                            lambda *_a, _e=expected, **_k: list(_e))
        def fake(*_args: object, _r: list[dict[str, object]] = records_,
                 _c: int = code, _f: list[object] = phases, **kw: object) -> int:  # type: ignore[assignment]
            directory = kw["coverage_dir"]
            assert isinstance(directory, Path)
            for index, record in enumerate(_r):
                (directory / f"x{index}.json").write_text(json.dumps(record))
            failed_out = kw["failed_out"]
            assert isinstance(failed_out, list)
            failed_out.extend(_f)
            return _c
        monkeypatch.setattr(validate, "run", fake)
        evidence = tmp_path / name
        assert validate.main(["--all", "--evidence-dir", str(evidence)]) == code
        out = capsys.readouterr().out
        body = json.loads((evidence / "records.json").read_text())
        assert nightly_report.report([f"h={evidence}"], None, SHA)["measured"] is measures
        if measures:
            assert body["cross_coverage"]["skipped_checks"] == 0
        else:
            assert "validate: OK" not in out and body["verdict"] == "partial"
            assert body["cross_coverage"]["problems"]


def test_each_new_check_refuses_on_its_own(tmp_path: Path) -> None:
    def mutate(name: str, plan: dict[str, object] | None = None,
               records: dict[str, object] | None = None, lane: str | None = None) -> str:
        lane = lane or _proof(tmp_path, name)
        root = Path(lane.split("=", 1)[1])
        for filename, changes in (("plan.json", plan), ("records.json", records)):
            if changes is None:
                continue
            body = json.loads((root / filename).read_text())
            for key, value in changes.items():
                if isinstance(value, dict) and isinstance(body.get(key), dict):
                    body[key].update(value)
                else:
                    body[key] = value
            (root / filename).write_text(json.dumps(
                {k: v for k, v in body.items() if v != "DELETE"}))
        return lane
    cases = [
        mutate("null-tools", {"expected_cross_tools": None}),
        mutate("no-plan-key", {"expected_cross_tools": "DELETE"}),
        mutate("by-kind", records={"cross_coverage": {"skipped_by_kind": {"boxing": 99}}}),
        mutate("lines", records={"cross_coverage": {"lines": ["anything"]}}),
        mutate("dag", records={"dag_exit_code": None}),
        mutate("no-failed-steps", records={"failed_steps": "DELETE"}),
        # only_kind alone: right tool, right count, ordinary node.
        _lane(tmp_path, "only", "pass",
              [_record("OK", [], ["box"], only_kind="delegated-live-scope")]),
        _lane(tmp_path, "checks0", "pass", [_record("OK", [], ["box"], checks=0)]),
        _lane(tmp_path, "agentctl", "pass",
              [_record("OK", [], ["box"], tool="agentctl")],
              tools={"cross.a": ["agentctl"]}),
    ]
    for lane in cases:
        assert not nightly_report.report([lane], None, SHA)["measured"], lane
    # Garbage TAP, junk inventory, legacy beside current, mixed previous.
    tap = _lane(tmp_path, "tap", "pass", [_record("OK", [], ["box"])], timing=False)
    root = Path(tap.split("=", 1)[1])
    (root / "case-timings").mkdir(exist_ok=True)
    (root / "case-timings/node-x.b.tap").write_text("garbage")
    assert not nightly_report.report([tap], None, SHA)["measured"]
    legacy = tmp_path / "old"; legacy.mkdir()
    (legacy / "plan.json").write_text('{"phases":{"main":["g.x"]}}')
    (legacy / "records.json").write_text('{"verdict":"pass","exit_code":0}')
    assert not nightly_report.report(
        [_proof(tmp_path, "current"), f"old={legacy}"], None)["measured"]
    base: dict[str, object] = {"name": "h", "planned": ["x.b"], "verdict": "failed",
        "exit_code": 1, "failed": ["x.b"], "no_result": [], "not_launched": [],
        "well": True, "failed_steps_known": True, "unrun_known": True, "commit": SHA}
    previous = tmp_path / "mixed.json"
    previous.write_text(json.dumps({"measured": True, "red_steps": ["x.b"], "lanes": [
        base, {**base, "name": "r", "verdict": "pass", "exit_code": 0, "failed": [],
               "commit": "b" * 40}]}))
    result = nightly_report.report([_proof(tmp_path, "h"), _proof(tmp_path, "r")],
                                   str(previous), SHA)
    assert result["comparable"] is False


def test_empty_timing_and_malformed_commits_refuse(tmp_path: Path) -> None:
    import hashlib
    def with_file(name: str, rel: str, raw: bytes) -> str:
        return _lane(tmp_path, name, "pass", [_record("OK", [], ["box"])],
                     timing=False, timing_files={rel: raw})
    cases = [
        with_file("tap0", "case-timings/node-x.b.tap", b"1..0\n"),
        with_file("tapgarbage", "case-timings/node-x.b.tap", b"garbage\n"),
        with_file("emptyjson", "case-timings/t.json", json.dumps({
            "schema": "agent-utils-case-timing/v1", "runner": "pytest", "gate": "x.b",
            "nested": False, "inventory": [], "cases": []}).encode()),
        with_file("playwright", "case-timings/playwright-x.b.json", b'{"suites": []}'),
        _lane(tmp_path, "junk", "pass", [_record("OK", [], ["box"])],
              timing_files={"case-timings/junk.txt": b"junk"}),
        _lane(tmp_path, "unplanned", "pass", [_record("OK", [], ["box"])],
              timing_files={"case-timings/u.json": json.dumps({
                  "schema": "agent-utils-case-timing/v1", "runner": "pytest",
                  "gate": "nope", "nested": False, "inventory": ["c"],
                  "cases": [{"case_id": "c", "outcome": "pass", "duration_s": 0.1}]}).encode()}),
        with_file("failcase", "case-timings/t.json", json.dumps({
            "schema": "agent-utils-case-timing/v1", "runner": "pytest", "gate": "x.b",
            "nested": False, "inventory": ["c"],
            "cases": [{"case_id": "c", "outcome": "fail", "duration_s": 0.1}]}).encode()),
    ]
    for lane in cases:
        assert not nightly_report.report([lane], None, SHA)["measured"], lane
    # Malformed commits are unmeasured evidence, never a crash; a previous
    # with no commits can't invent a fix.
    legacy = tmp_path / "legacy"; legacy.mkdir()
    (legacy / "plan.json").write_text('{"phases":{"main":["g.x"]}}')
    (legacy / "records.json").write_text('{"verdict":"pass","exit_code":0,"commit":[]}')
    assert not nightly_report.report(
        [_proof(tmp_path, "current"), f"old={legacy}"], None)["measured"]
    commits: list[object] = [None, 5, [], {}]
    for index, commit in enumerate(commits):
        lane_old: dict[str, object] = {"name": "h", "planned": ["x.b"], "verdict": "failed",
            "exit_code": 1, "failed": ["x.b"], "no_result": [], "not_launched": [],
            "well": True, "failed_steps_known": True, "unrun_known": True}
        if commit is not None:
            lane_old["commit"] = commit
        previous = tmp_path / f"prev{index}.json"
        previous.write_text(json.dumps({"measured": True, "red_steps": ["x.b"],
                                        "lanes": [lane_old]}))
        result = nightly_report.report([_proof(tmp_path, f"h{index}").replace(f"h{index}=", "h=", 1)],
                                       str(previous), SHA)
        assert result["comparable"] is False and result["no_longer_red"] is None


def test_herdr_run_passes_are_recorded_by_the_producer() -> None:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "cross"))
    import herdr_differential
    report = herdr_differential.Report()
    report.require("e2e", True, "x")
    report.require("bad", False, "x")
    assert report.results == [("e2e", True), ("bad", False)]


def test_remaining_checks_each_refuse_alone(tmp_path: Path) -> None:
    def mutate(name: str, plan: dict[str, object] | None = None,
               records: dict[str, object] | None = None) -> str:
        lane = _proof(tmp_path, name)
        root = Path(lane.split("=", 1)[1])
        for filename, changes in (("plan.json", plan), ("records.json", records)):
            if changes is None:
                continue
            body = json.loads((root / filename).read_text())
            for key, value in changes.items():
                if isinstance(value, dict) and isinstance(body.get(key), dict):
                    body[key].update(value)
                else:
                    body[key] = value
            (root / filename).write_text(json.dumps(
                {k: v for k, v in body.items() if v != "DELETE"}))
        return lane
    cases = [
        mutate("plan-key", {"expected_timing_gates": "DELETE"}),
        mutate("problems", records={"cross_coverage": {"problems": ["invented"]}}),
        mutate("only-key", {"cross_only_kind_nodes": "DELETE"}),
    ]
    # Symlinked record directory, otherwise honest.
    lane = _proof(tmp_path, "symlink")
    root = Path(lane.split("=", 1)[1])
    (root / "real-cross").mkdir()
    for path in (root / "cross-coverage").iterdir():
        path.rename(root / "real-cross" / path.name)
    (root / "cross-coverage").rmdir()
    (root / "cross-coverage").symlink_to(root / "real-cross")
    cases.append(lane)
    for case in cases:
        assert not nightly_report.report([case], None, SHA)["measured"], case
    # Empty timing under a red gate, and nested empty, both measure.
    red = _lane(tmp_path, "red-empty", "failed", [_record("OK", [], ["box"])], failed=["x.b"],
                timing_files={"case-timings/t.json": json.dumps({
                    "schema": "agent-utils-case-timing/v1", "runner": "pytest",
                    "gate": "x.b", "nested": False, "inventory": [], "cases": []}).encode()})
    assert nightly_report.report([red], None, SHA)["measured"]
    nested = _lane(tmp_path, "nested", "pass", [_record("OK", [], ["box"])],
                   timing_files={"case-timings/n.json": json.dumps({
                       "schema": "agent-utils-case-timing/v1", "runner": "pytest",
                       "gate": "x.b", "nested": True, "inventory": [], "cases": []}).encode()})
    assert nightly_report.report([nested], None, SHA)["measured"]
    # Integer SHA and top-level mismatch, in either order.
    base: dict[str, object] = {"planned": ["x.b"], "verdict": "failed", "exit_code": 1,
        "failed": ["x.b"], "no_result": [], "not_launched": [], "well": True,
        "failed_steps_known": True, "unrun_known": True}
    for index, (lanes, top) in enumerate((
            ([{**base, "name": "h", "commit": "1" * 40},
              {**base, "name": "r", "commit": int("1" * 40)}], None),
            ([{**base, "name": "h", "commit": SHA},
              {**base, "name": "r", "commit": SHA}], "b" * 40))):
        previous = tmp_path / f"p{index}.json"
        previous.write_text(json.dumps({"measured": True, "commit": top,
                                        "red_steps": ["x.b"], "lanes": lanes}))
        result = nightly_report.report(
            [_proof(tmp_path, f"h{index}").replace(f"h{index}=", "h=", 1),
             _proof(tmp_path, f"r{index}").replace(f"r{index}=", "r=", 1)],
            str(previous), SHA)
        assert result["comparable"] is False


def test_herdr_group_skips_compose_with_an_honest_proof(tmp_path: Path) -> None:
    groups = ["reap/all", "sweep/all", "status/all", "unsafe-paths/all", "e2e/all"]
    partial = _lane(tmp_path, "h", "partial", [_record(
        skipped=[{"label": g, "kind": "c-compiler", "reason": "no cc", "allowed": True}
                 for g in groups], tool="herdr-run", checks=50)],
        tools={"cross.a": ["herdr-run"]})
    proof = _lane(tmp_path, "r", "pass",
                  [_record("OK", [], groups, tool="herdr-run", checks=50)],
                  tools={"cross.a": ["herdr-run"]})
    assert nightly_report.report([partial, proof], None, SHA)["measured"]
    # The producer earns /all only when every member passes.
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "cross"))
    import herdr_differential
    report = herdr_differential.Report()
    report.require("reap/empty", True, "x")
    outcome = herdr_differential.Outcome(0, "", "")
    report.exact("sweep/empty", outcome, outcome, expected_rc=0)
    report.same("e2e/run", outcome, outcome, allowed=frozenset({0}))
    assert [label for label, ok in report.results if ok] == [
        "reap/empty", "sweep/empty", "e2e/run"]


def test_herdr_producer_record_reads_bound(tmp_path: Path,
                                             monkeypatch: pytest.MonkeyPatch) -> None:
    """build_report -> compare_herdr_run -> bound reader, distinct labels."""
    import importlib.util
    import validate
    cross = Path(__file__).resolve().parents[2] / "cross"
    sys.path.insert(0, str(cross))
    spec = importlib.util.spec_from_file_location("differential_seam", cross / "differential.py")
    assert spec is not None and spec.loader is not None
    differential = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = differential
    spec.loader.exec_module(differential)
    import herdr_differential as herdr
    groups = {"_reap": "reap", "_sweep_idle": "sweep", "_status": "status",
               "_unsafe_paths": "unsafe-paths", "_end_to_end": "e2e"}
    functions = ["_prepare_account_shim", "_bootstrap", "_policy", "_cli_grammar", "_agents",
                 "_config_success", "_config_malformed", "_os_errors", "_non_utf8", "_locales",
                 "_output_failures", "_dry_run", "_spool", "_net_doctor", "_init", "_upgrades",
                 "_documentation", "_deleted_cwd", "_child_processes", "_sigchld_handed_over",
                 "_blocked_signals_not_handed_over", "_held_pipe", "_signals_and_limits",
                 "_unsafe_json", "_exec_format", "_launchers"]
    for name in functions:
        monkeypatch.setattr(herdr, name, lambda _h, _r: None)
    for name, group in groups.items():
        monkeypatch.setattr(herdr, name,
                            lambda _h, r, _g=group: r.require(f"{_g}/member", True, "x"))
    monkeypatch.setattr(differential, "build_herdr_run_report",
                        lambda py, rs: herdr.build_report(py, rs, launchers=False))
    coverage, timings = tmp_path / "cross", tmp_path / "timing"
    coverage.mkdir(); timings.mkdir()
    monkeypatch.setenv("AGENT_UTILS_CROSS_COVERAGE_DIR", str(coverage))
    monkeypatch.setenv("AGENT_UTILS_CASE_TIMING_DIR", str(timings))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "cross.a")
    assert differential.compare_herdr_run(["true"], ["true"]) == 0
    record = json.loads(next(coverage.glob("*.json")).read_text())
    assert record["checks"] == 10 and len(record["passed"]) == 10
    assert {f"{g}/all" for g in groups.values()} <= set(record["passed"])
    cov = validate.cross_coverage_report(
        coverage, ["cross.a"], bound=True, planned=frozenset({"cross.a"}),
        expected_tools={"cross.a": ["herdr-run"]})
    assert cov.unreadable == 0 and cov.missing == []
    timing = json.loads(next(timings.glob("*.json")).read_text())
    assert all(case["duration_s"] is None for case in timing["cases"])
    assert not any(case["case_id"].endswith("/all") for case in timing["cases"])
    # A producer record in a nightly pair, not a hand-written copy.
    proof_lane = _lane(tmp_path, "proof", "pass", [record], tools={"cross.a": ["herdr-run"]})
    groups_all = [f"{g}/all" for g in groups.values()]
    partial = _lane(tmp_path, "partial", "partial", [_record(
        skipped=[{"label": g, "kind": "c-compiler", "reason": "no cc", "allowed": True}
                 for g in groups_all], tool="herdr-run", checks=1)],
        tools={"cross.a": ["herdr-run"]})
    assert nightly_report.report([partial, proof_lane], None, SHA)["measured"]
    # Earning: mixed, skipped-inside and empty groups withhold /all.
    def scenario(name: str, reap: object) -> dict[str, object]:
        monkeypatch.setattr(herdr, "_reap", reap)
        directory = tmp_path / name; directory.mkdir()
        monkeypatch.setenv("AGENT_UTILS_CROSS_COVERAGE_DIR", str(directory))
        monkeypatch.setenv("AGENT_UTILS_CASE_TIMING_DIR", str(directory / "t"))
        (directory / "t").mkdir()
        differential.compare_herdr_run(["true"], ["true"])
        return dict(json.loads(next(directory.glob("*.json")).read_text()))
    mixed = scenario("mixed", lambda _h, r: (r.require("reap/a", True, "x"),
                                             r.require("reap/a", False, "x"),
                                             r.require("reap/b", True, "x")))
    assert "reap/all" not in str(mixed["passed"]) and "reap/a" not in str(mixed["passed"])
    timing = json.loads(next((tmp_path / "mixed/t").glob("*.json")).read_text())
    assert all(c["duration_s"] is None for c in timing["cases"] if c["outcome"] != "skip")
    skipped = scenario("skipped", lambda _h, r: (r.require("reap/a", True, "x"),
                                                 r.skip("reap/b", "c-compiler", "x")))
    assert "reap/all" not in str(skipped["passed"])
    empty = scenario("empty", lambda _h, _r: None)
    assert "reap/all" not in str(empty["passed"])
    # TAP ok lines without a plan, inventoried before summaries.
    lane = _lane(tmp_path, "tap-ok", "pass", [_record("OK", [], ["box"])], timing=False,
                 timing_files={"case-timings/node-x.b.tap": b"ok 1 - case\n"})
    assert not nightly_report.report([lane], None, SHA)["measured"]


def test_validate_failed_run_prints_problems_and_red_timing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    import validate
    monkeypatch.setattr(validate.slot_root, "slot_root_problem", lambda *_a, **_k: None)  # type: ignore[attr-defined]
    monkeypatch.setattr(validate, "record_local_validate", lambda *_a, **_k: None)
    monkeypatch.setattr(validate, "host_env", lambda _e: {})
    monkeypatch.setattr(validate, "selected_timing_gates", lambda *_a, **_k: ["x.b"])
    monkeypatch.setattr(validate, "selected_cross_nodes",
                        lambda *_a, **_k: ["cross.dagrun.differential"])
    def fake(*_args: object, **kw: object) -> int:
        coverage, timings = kw["coverage_dir"], kw["timing_dir"]
        assert isinstance(coverage, Path) and isinstance(timings, Path)
        for index in range(2):
            (coverage / f"x{index}.json").write_text(json.dumps(
                _record("OK", [], ["box"], node="cross.dagrun.differential")))
        (timings / "node-x.b.tap").write_text("1..0\n")
        failed_out = kw["failed_out"]
        assert isinstance(failed_out, list)
        failed_out.append([{"tag": "x.b"}])
        return 1
    monkeypatch.setattr(validate, "run", fake)
    assert validate.main(["--all"]) == 1
    captured = capsys.readouterr()
    assert "duplicate tool record" in captured.out
    assert "has no cases" not in captured.out + captured.err
