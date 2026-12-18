import json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import dag_partition as dp

GRAPH = {"a": {"output_bytes": 100}, "b": {"output_bytes": 100},
         "c": {"after": ["a"], "output_bytes": 0}, "d": {"after": ["b"]}}
COSTS = {s: {"wall_s": 10.0} for s in GRAPH}

def test_fused_is_a_candidate_and_split_can_win() -> None:
    got = dp.candidates(GRAPH, COSTS, jobs=2, transfer_bytes_per_s=1000, setup_s=1)
    assert [c["name"] for c in got["candidates"]] == ["fused", "split-2"]
    assert got["candidates"][0]["makespan_s"] == 40
    assert got["best"] == "split-2"

def test_expensive_transfer_keeps_fused() -> None:
    graph = {"a": {"output_bytes": 10**9}, "c": {"after": ["a"]}}
    got = dp.candidates(graph, {s: {"wall_s": 10.0} for s in graph}, jobs=2,
                        transfer_bytes_per_s=1000, setup_s=1)
    assert got["best"] == "fused"

def test_missing_stays_missing() -> None:
    got = dp.candidates(GRAPH, {"a": {"wall_s": 1.0}}, jobs=2,
                        transfer_bytes_per_s=1, setup_s=0)
    assert got["candidates"] == [] and got["missing"]["unmeasured_steps"]
    graph = {"a": {}, "c": {"after": ["a"]}}
    got = dp.candidates(graph, {s: {"wall_s": 1.0} for s in graph}, jobs=2,
                        transfer_bytes_per_s=1, setup_s=0)
    assert [c["name"] for c in got["candidates"]] == ["fused"]
    assert got["missing"]["unknown_transfers"] == ["a"]

def test_coverage_names_the_gaps(tmp_path: Path) -> None:
    spool, journals, profiles = tmp_path/"s", tmp_path/"j", tmp_path/"p"
    for d in (spool, journals, profiles): d.mkdir()
    (spool/"1.json").write_text(json.dumps({"plan": {"mode": "path", "phases": {"main": ["a", "b"], "gate_exclusive": []}}}))
    (spool/"counters.json").write_text(json.dumps({"dropped_bounds_by_stratum": {"gate:fail": 2}}))
    got = dp.coverage(spool, journals, profiles)
    assert got["plans"] == 1 and got["dropped_entries"] == 2
    assert got["unmeasured_steps"] == ["a", "b"] and got["edges_in_plans"] == 0
