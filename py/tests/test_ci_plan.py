"""CI lane decisions from the JSON plan (#3243)."""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import ci_plan  # noqa: E402


def _plan(steps: list[str], **over: object) -> dict[str, object]:
    plan: dict[str, object] = {
        "all_contract": False,
        "phases": {"main": steps, "gate_exclusive": []},
        "needs": {"rs_workspace": True, "browser": False, "components": ["farmd"]},
        "graph": {s: {"labels": ["component-farmd"]} for s in steps},
    }
    plan.update(over)
    return plan


def test_one_crate_names_only_itself() -> None:
    result = ci_plan.decide(_plan(["rust.farmd.test", "rust-packages.rust.farmd"]))
    assert result["crates"] == "-p farmd" and result["full"] == "false"


def test_a_global_plan_keeps_the_full_lane() -> None:
    result = ci_plan.decide(_plan(["rust.farmd.test"], all_contract=True))
    assert result["crates"] == "" and result["full"] == "true"
    assert result["python"] == "true"


def test_rust_without_a_named_crate_fails_closed() -> None:
    result = ci_plan.decide(_plan(["repository.check.rust-clippy"]))
    assert result["full"] == "true"


def test_the_graph_contract_alone_does_not_buy_python_shards() -> None:
    plan = _plan(["python.repository-infrastructure.validation-graph"],
                 needs={"rs_workspace": False, "browser": True, "components": []})
    assert ci_plan.decide(plan)["python"] == "false"
