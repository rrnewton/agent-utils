"""Offline DAG partitioning over recorded evidence (#3184).

Coverage comes first because the evidence is partial in ways that
matter: structured plans name steps and phases but not edges, profiles
cover one CPU shape, and a step nobody measured has no honest cost.
Missing stays missing. A candidate that needs an unmeasured wall, an
unknown transfer, or an edge the graph didn't declare isn't scored,
and one fused job is always among the candidates that are.
"""
from __future__ import annotations

import csv
import gzip
import json
import statistics
from collections.abc import Mapping
from pathlib import Path
from typing import Any

SCHEMA = "agent-utils-dag-partition/v1"


def coverage(spool: Path, journals: Path, profiles: Path) -> dict[str, object]:
    plans, exclusive = 0, 0
    steps: set[str] = set()
    modes: dict[str, int] = {}
    entries = dropped = 0
    for path in sorted(spool.glob("*.json")):
        if path.name == "counters.json":
            dropped = sum(json.loads(path.read_text()).get("dropped_bounds_by_stratum", {}).values())
            continue
        entries += 1
        entry = json.loads(path.read_text())
        plan = entry.get("plan")
        if not isinstance(plan, dict):
            continue
        plans += 1
        modes[str(plan.get("mode"))] = modes.get(str(plan.get("mode")), 0) + 1
        phases = plan.get("phases") or {}
        steps.update(phases.get("main") or [])
        exclusive += bool(phases.get("gate_exclusive"))
    costs = profile_costs(profiles)
    journal_steps = set()
    for path in journals.glob("*.jsonl.gz"):
        for line in gzip.open(path, "rt", encoding="utf-8"):
            event = json.loads(line)
            if event.get("event") in ("step_end", "step_start"):
                journal_steps.add(event.get("step"))
    return {
        "schema": SCHEMA, "entries": entries, "dropped_entries": dropped,
        "plans": plans, "plan_modes": modes, "plans_with_exclusive": exclusive,
        "plan_steps": len(steps), "profiled_steps": len(steps & set(costs)),
        "journal_steps": len(steps & journal_steps),
        "unmeasured_steps": sorted(steps - set(costs)),
        "edges_in_plans": 0,
        "limits": ["plans name steps and phases, not edges or declared data",
                   "profiles cover the CPU shapes present, no others",
                   "no exclusive phase means no full-gate shape"],
    }


def profile_costs(profiles: Path) -> dict[str, dict[str, float]]:
    rows: dict[str, list[dict[str, str]]] = {}
    for path in profiles.glob("step_profiles_*.csv"):
        for row in csv.DictReader(path.open(encoding="utf-8")):
            if row.get("ok") == "true" and row.get("elapsed_s"):
                rows.setdefault(row["step"], []).append(row)
    costs = {}
    for step, found in rows.items():
        costs[step] = {
            "wall_s": statistics.median(float(r["elapsed_s"]) for r in found),
            "cpu_s": statistics.median(float(r["user_s"] or 0) + float(r["sys_s"] or 0)
                                       for r in found),
            "peak_bytes": max(float(r["peak_bytes"] or 0) for r in found),
            "samples": float(len(found)),
        }
    return costs


def _critical(graph: Mapping[str, Mapping[str, Any]],
              costs: Mapping[str, Mapping[str, float]],
              assignment: Mapping[str, int], rate: float, setup: float,
              order: list[str] | None = None) -> float:
    """List-schedule one assignment: a job runs one step at a time."""
    done: dict[str, float] = {}
    job_free: dict[int, float] = {}
    # Steps run in rank order where given, else by name among the ready.
    wanted = order or sorted(graph)
    while len(done) < len(graph):
        ready = [s for s in wanted if s in graph and s not in done
                 and all(d in done for d in graph[s].get("after", []))]
        if not ready:
            raise ValueError("graph has a cycle or an undeclared step")
        step = ready[0]
        start = job_free.get(assignment[step], 0.0)
        for dep in graph[step].get("after", []):
            moved = done[dep]
            if assignment[dep] != assignment[step]:
                moved += setup + float(graph[dep]["output_bytes"]) / rate
            start = max(start, moved)
        done[step] = start + costs[step]["wall_s"]
        job_free[assignment[step]] = done[step]
    return max(done.values(), default=0.0)

def candidates(graph: Mapping[str, Mapping[str, Any]],
               costs: Mapping[str, Mapping[str, float]],
               *, jobs: int, transfer_bytes_per_s: float,
               setup_s: float) -> dict[str, object]:
    """Score fused and split candidates, or say exactly what's missing."""
    unmeasured = sorted(set(graph) - set(costs))
    transfers = sorted(step for step, node in graph.items()
                       if any(step in other.get("after", []) for other in graph.values())
                       and node.get("output_bytes") is None)
    missing = {"unmeasured_steps": unmeasured, "unknown_transfers": transfers}
    if unmeasured:
        return {"schema": SCHEMA, "candidates": [], "missing": missing}
    fused = {step: 0 for step in graph}
    scored: list[dict[str, object]] = [{
        "name": "fused", "jobs": 1,
        "makespan_s": _critical(graph, costs, fused, transfer_bytes_per_s, setup_s),
        "assignment": fused}]
    if jobs > 1 and not transfers:
        # HEFT-style: longest upward rank first, each step to the job
        # that finishes it earliest under transfer cost.
        rank: dict[str, float] = {}

        def upward(step: str) -> float:
            if step not in rank:
                children = [s for s, n in graph.items() if step in n.get("after", [])]
                rank[step] = costs[step]["wall_s"] + max(
                    (setup_s + float(graph[step]["output_bytes"] or 0)
                     / transfer_bytes_per_s + upward(c) for c in children), default=0.0)
            return rank[step]

        assignment: dict[str, int] = {}
        # Respect dependencies even when ranks tie.
        remaining = set(graph)
        while remaining:
            ready = [s for s in remaining
                     if all(d in assignment for d in graph[s].get("after", []))]
            if not ready:
                raise ValueError("graph has a cycle or an undeclared step")
            step = max(ready, key=lambda s: (upward(s), s))
            best = min(range(jobs), key=lambda job: (
                _critical({s: graph[s] for s in [*assignment, step]}, costs,
                          {**assignment, step: job}, transfer_bytes_per_s, setup_s,
                          [*assignment, step]), job))
            assignment[step] = best
            remaining.remove(step)
        scored.append({"name": f"split-{jobs}", "jobs": jobs,
                       "makespan_s": _critical(graph, costs, assignment,
                                               transfer_bytes_per_s, setup_s,
                                               list(assignment)),
                       "assignment": assignment})
    return {"schema": SCHEMA, "candidates": scored, "missing": missing,
            "best": min(scored, key=lambda c: float(str(c["makespan_s"])))["name"]}
