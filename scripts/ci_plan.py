#!/usr/bin/env python3
"""Turn validate's JSON plan into CI lane decisions (#3243).

The workflow used to grep group names out of the human plan. This reads
the chosen steps and the run groups instead, and it refuses a plan it
doesn't recognise rather than quietly turning every lane off.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

PYTHON_GROUPS = {"python", "python-component-tests", "pytest-shards",
                 "python-packages", "workspace"}


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


def _object(value: object) -> dict[str, object]:
    return value if isinstance(value, dict) else {}


def decide(plan: dict[str, object]) -> dict[str, str]:
    needs = _object(plan.get("needs"))
    phases = _object(plan.get("phases"))
    groups = plan.get("groups")
    if (not isinstance(needs.get("rs_workspace"), bool)
            or not isinstance(needs.get("browser"), bool)
            or not isinstance(plan.get("all_contract"), bool)
            or not isinstance(groups, list)
            or not all(isinstance(g, dict) and isinstance(g.get("name"), str)
                       and isinstance(g.get("state"), str) for g in groups)
            or not isinstance(plan.get("graph"), dict)
            or any(not isinstance(phases.get(key), list)
                   or not all(isinstance(x, str) for x in phases[key])  # type: ignore[attr-defined]
                   for key in ("main", "gate_exclusive"))):
        raise SystemExit("ci_plan: this isn't a validate --json plan; refusing to guess")
    steps = {x for key in ("main", "gate_exclusive") for x in _strings(phases.get(key))}
    graph = _object(plan.get("graph"))
    if any(not isinstance(graph.get(tag), dict)
           or not isinstance(_object(graph.get(tag)).get("unnamed_crates"), bool)
           or not isinstance(_object(graph.get(tag)).get("packages"), list)
           or len(_strings(_object(graph.get(tag)).get("packages"))) != len(
               _object(graph.get(tag)).get("packages") or [])  # type: ignore[arg-type]
           for tag in steps):
        raise SystemExit("ci_plan: a chosen step has no crate scope; refusing to guess")
    raw_groups = plan.get("groups")
    run_groups = {str(g["name"]) for g in (raw_groups if isinstance(raw_groups, list) else [])
                  if isinstance(g, dict) and g.get("state") == "run"}
    crates = {p for tag in steps for p in _strings(_object(graph.get(tag)).get("packages"))}
    # The whole contract is full, and so is a plan whose cargo-test step
    # doesn't name its crates. A plan naming no crates at all used to read
    # the same way, so narrowing rustfmt to its two fmt steps bought a
    # whole-workspace MSRV test run in CI — the opposite of the point.
    # No crates means no MSRV tests; the workspace check still runs.
    unnamed = any(_object(graph.get(tag)).get("unnamed_crates") is True
                  for tag in steps)
    full = bool(plan["all_contract"]) or unnamed
    return {
        "browser": str(bool(needs.get("browser"))).lower(),
        # Crates or unnamed cargo work turn the lane on by themselves,
        # since rs_workspace is a tag allowlist a new repository step
        # could sit outside while still testing the workspace.
        "rust": str(bool(needs.get("rs_workspace")) or bool(crates) or full).lower(),
        # Run groups, not components: shared pytest infrastructure selects
        # groups with no component, and a Rust-only change to a tool with
        # Python steps shouldn't buy six shards.
        "python": str(bool(run_groups & PYTHON_GROUPS)).lower(),
        "contract": str("vibe-talk.check.contract" in steps).lower(),
        "crates": "" if full else " ".join(f"-p {c}" for c in sorted(crates)),
        "full": str(full).lower(),
    }


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("usage: ci_plan.py PLAN.json", file=sys.stderr)
        return 2
    plan: object = json.loads(Path(argv[0]).read_text(encoding="utf-8"))
    if not isinstance(plan, dict):
        print("ci_plan: the plan isn't an object", file=sys.stderr)
        return 2
    for key, value in decide(plan).items():
        print(f"{key}={value}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
