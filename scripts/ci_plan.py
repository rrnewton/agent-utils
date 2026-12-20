#!/usr/bin/env python3
"""Turn validate's JSON plan into CI lane decisions (#3243).

The workflow used to grep group names out of the human plan, and groups
aren't the question. A documentation change whose component steps include
Rust tests reported `rust=false` and skipped the MSRV lane, while one
crate's file earned a whole-workspace test run. This reads the chosen
steps instead, and it fails closed: a global plan, or a Rust plan that
names no crate, keeps the full lane.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


def _object(value: object) -> dict[str, object]:
    return value if isinstance(value, dict) else {}


def decide(plan: dict[str, object]) -> dict[str, str]:
    raw_phases = plan.get("phases")
    phases: dict[str, object] = raw_phases if isinstance(raw_phases, dict) else {}
    steps = {
        x for key in ("main", "gate_exclusive")
        for x in _strings(phases.get(key))
    }
    raw_needs = plan.get("needs")
    needs: dict[str, object] = raw_needs if isinstance(raw_needs, dict) else {}
    raw_graph = plan.get("graph")
    graph: dict[str, object] = raw_graph if isinstance(raw_graph, dict) else {}
    labels = {
        label for step in graph.values() if isinstance(step, dict)
        for label in (step.get("labels") or []) if isinstance(label, str)
    }
    # Step names aren't always package names, and a name this table
    # doesn't know keeps the full lane rather than guessing.
    packages = {"wrkslots": "wrkslotsd", "planner": "pr-landing-planner"}
    known = {"agent-harness", "agent-queue", "agent-teams", "agent-usage", "agentctl",
             "build-stamp", "change-classifier", "chat-subscription",
             "claude-stream-session", "dagrun", "dirsize", "farmd", "gh-paced",
             "herdr-run", "local-ci-hub", "merge-queue", "term-backend",
             "tick-hub", "wrkviz", *packages}
    crates: set[str] = set()
    unknown = False
    for tag in steps:
        parts = tag.split(".")
        name = (parts[1] if len(parts) >= 3 and parts[0] == "rust" and parts[1] != "rust-only"
                else parts[2] if len(parts) >= 3 and parts[:2] == ["rust-packages", "rust"]
                else None)
        if name is not None:
            if name in known:
                crates.add(packages.get(name, name))
            else:
                unknown = True
    components = needs.get("components") if isinstance(needs, dict) else []
    components = [c for c in components if isinstance(c, str)] if isinstance(components, list) else []
    rust = bool(needs.get("rs_workspace")) if isinstance(needs, dict) else False
    full = bool(plan.get("all_contract")) or not crates or unknown
    return {
        "browser": str(bool(needs.get("browser")) if isinstance(needs, dict) else False).lower(),
        "rust": str(rust).lower(),
        # A component the change touched that has Python steps. The graph
        # contract rides in almost every plan, so step presence alone would
        # send vibe-talk changes through six shards.
        "python": str(bool(plan.get("all_contract")) or any(
            tag.startswith(("python.", "python-lifecycle."))
            and {f"component-{c}" for c in components}
            & set(_strings(_object(graph.get(tag)).get("labels")))
            for tag in steps)).lower(),
        "contract": str("vibe-talk.check.contract" in steps).lower(),
        "crates": "" if full else " ".join(f"-p {c}" for c in sorted(crates)),
        "full": str(full).lower(),
        "labels": ",".join(sorted(labels)),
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
