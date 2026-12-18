import gzip, json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import dag_partition as dp
import pytest
GRAPH: dict[str, dp.Node]={"a":{"publishes":[{"name":"x","measured_bytes":100}]},"b":{},
 "c":{"after":["a"],"artifact_deps":[{"step":"a","artifact":"x"}]},"d":{"after":["b"]}}
COSTS: dict[str, dp.Cost]={s:{"wall_s":10.0} for s in GRAPH}
def test_parallel_fused_and_no_best() -> None:
 got=dp.candidates(GRAPH,COSTS,jobs=2,exclusive=frozenset(),transfer_bytes_per_s=1000,setup_s=1,total_width=24)
 assert [c["name"] for c in got["candidates"]]==["fused","split-2"]
 assert got["candidates"][0]["makespan_s"]==21 and "best" not in got
def test_missing_and_edges() -> None:
 assert dp.candidates(GRAPH,{"a":{"wall_s":1}},jobs=2,exclusive=frozenset(),transfer_bytes_per_s=1,setup_s=0)["candidates"]==[]
 graph: dict[str, dp.Node]={"a":{},"c":{"after":["a"],"artifact_deps":[{"step":"a","artifact":"x"}]}}
 got=dp.candidates(graph,{s:{"wall_s":1} for s in graph},jobs=2,exclusive=frozenset(),transfer_bytes_per_s=1,setup_s=0)
 assert [c["name"] for c in got["candidates"]]==["fused"] and got["missing"]["unknown_transfers"]
 assert dp.candidates({"a":{"after":["z"]}},{"a":{"wall_s":1}},jobs=2,exclusive=frozenset(),transfer_bytes_per_s=1,setup_s=0)["missing"]["undeclared_steps"]==["z"]
def test_coverage_all_phases(tmp_path: Path) -> None:
 s,j,p=tmp_path/"s",tmp_path/"j",tmp_path/"p"
 for d in (s,j,p): d.mkdir()
 (s/"1.json").write_text(json.dumps({"run_id":"r","plan":{"mode":"all","phases":{"main":["a"],"gate_exclusive":["x"]},"graph":{"a":{"after":[]},"x":{"after":["a"]}}}}))
 (s/"counters.json").write_text(json.dumps({"dropped_bounds_by_stratum":{"gate:fail":2}}))
 with gzip.open(j/"a.jsonl.gz","wt") as f: f.write(json.dumps({"event":"step_end","step":"a"})+"\n")
 cell=p/"step_profiles_x.csv"; cell.write_text("step,ok,elapsed_s,user_s,sys_s,peak_bytes\na,true,10,,,\n")
 got=dp.coverage(s,j,p,cell)
 assert got["plans"][0]["steps"]==2 and got["plans"][0]["edges"]==1 and got["plans"][0]["missing_steps"]==["x"]
 assert dp.profile_costs(cell)["a"]["cpu_s"] is None
 with pytest.raises(FileNotFoundError): dp.coverage(tmp_path/"no",j,p)
def test_intervals() -> None:
 assert dp.prediction_interval([]) is None
 one=dp.prediction_interval([10,10]); assert one is not None and one["low_s"]<10<one["high_s"]
 assert dp.backtest([9,10,11]*4)["coverage"]==1
 with pytest.raises(ValueError): dp.prediction_interval([0])

def test_split_does_not_buy_parallelism() -> None:
    graph: dict[str, dp.Node] = {f"s{n}": {} for n in range(48)}
    got = dp.candidates(graph, {s: {"wall_s": 10.0} for s in graph}, jobs=2,exclusive=frozenset(),
                        transfer_bytes_per_s=1000, setup_s=100, total_width=24)
    fused, split = got["candidates"]
    assert fused["makespan_s"] <= split["makespan_s"]
    graph = {"a": {"write_domains": ["tree"]}, "b": {"write_domains": ["tree"]}}
    got = dp.candidates(graph, {s: {"wall_s": 1.0} for s in graph}, jobs=2,exclusive=frozenset(),
                        transfer_bytes_per_s=1, setup_s=0, total_width=2)
    assert len(set(got["candidates"][1]["assignment"].values())) == 1
    got = dp.candidates({"a": {"after": ["b"]}, "b": {"after": ["a"]}},
                        {s: {"wall_s": 1.0} for s in "ab"}, jobs=2,exclusive=frozenset(),
                        transfer_bytes_per_s=1, setup_s=0)
    assert got["missing"]["cycle"]

def test_greedy_gap_bridge_and_plan_exclusive() -> None:
    walls = [12, 3, 15, 17, 4, 6, 17, 13]
    graph: dict[str, dp.Node] = {f"s{n}": {} for n in range(8)}
    graph["s3"] = {"after": ["s2"]}; graph["s6"] = {"after": ["s1"]}
    got = dp.candidates(graph, {s: {"wall_s": float(walls[int(s[1:])])} for s in graph},
                        jobs=2, exclusive=frozenset(), transfer_bytes_per_s=1000,
                        setup_s=0, total_width=2)
    assert got["candidates"][0]["heuristic_gap_s"] == 6.0
    assert got["candidates"][0]["makespan_s"] == got["candidates"][1]["makespan_s"]
    bridge: dict[str, dp.Node] = {"a": {"write_domains": ["x"]}, "b": {"write_domains": ["y"]},
              "c": {"write_domains": ["x", "y"]}}
    got = dp.candidates(bridge, {s: {"wall_s": 10.0} for s in bridge}, jobs=2,
                        exclusive=frozenset(), transfer_bytes_per_s=1, setup_s=0, total_width=2)
    assert len(set(got["candidates"][1]["assignment"].values())) == 1
    plan = {"phases": {"main": ["a"], "gate_exclusive": ["x"]},
            "graph": {"a": {"after": [], "publishes": [], "artifact_deps": []},
                      "x": {"after": [], "publishes": [], "artifact_deps": []}}}
    got = dp.candidates_from_plan(plan, {s: {"wall_s": 10.0} for s in "ax"}, jobs=2,
                                  transfer_bytes_per_s=1, setup_s=0, total_width=4)
    assert [c["name"] for c in got["candidates"]] == ["fused"]
    assert got["candidates"][0]["makespan_s"] == 20
    assert dp.candidates_from_plan({}, {}, jobs=2, transfer_bytes_per_s=1,
                                   setup_s=0)["missing"]["plan"]
    interval = dp.prediction_interval([9.0, 10.0, 11.0] * 4)
    assert interval is not None
    assert interval["high_s"] > 11.69  # df=11 table value, not the low approximation


def test_emitted_plan_shape_feeds_partitioner() -> None:
    import importlib.util
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location("validate", root / "scripts" / "validate.py")
    assert spec is not None and spec.loader is not None
    validate = importlib.util.module_from_spec(spec); spec.loader.exec_module(validate)
    steps = {"a": {"deps": [], "hint": {"resources": {}}, "publishes": [{"name": "x", "measured_bytes": 10}]},
             "b": {"deps": ["a"], "hint": {"resources": {}}, "artifact_deps": [{"step": "a", "artifact": "x"}],
                   "write_domains": ["tree"]}}
    plan = validate._structured_plan(
        mode="all", base="origin/main", changed=[], options={}, selected=frozenset(),
        because={}, components=frozenset(), component_because={}, all_contract=True,
        steps=steps, phases=(["a", "b"], []), dropped=[], cross={},
        expected_cross=[], expected_timing=[])
    got = dp.candidates_from_plan(plan, {s: {"wall_s": 1.0} for s in steps}, jobs=2,
                                  transfer_bytes_per_s=10, setup_s=0, total_width=2)
    graph = plan["graph"]
    assert isinstance(graph, dict)
    node = graph["b"]
    assert isinstance(node, dict) and node["artifact_deps"] and got["candidates"]

def test_plan_phases_must_be_exactly_the_graph() -> None:
    for plan in ({"phases": {"main": ["a"]}, "graph": {"a": {}}},
                 {"phases": {"main": [], "gate_exclusive": ["x"]}, "graph": {"a": {}}},
                 {"phases": {"main": ["a"], "gate_exclusive": ["a"]}, "graph": {"a": {}}}):
        got = dp.candidates_from_plan(plan, {"a": {"wall_s": 1.0}}, jobs=2,
                                      transfer_bytes_per_s=1, setup_s=0)
        assert got["candidates"] == [] and got["missing"]
