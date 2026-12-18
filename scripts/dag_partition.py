"""Offline DAG partitioning over recorded evidence (#3184).

Coverage comes first because the evidence is partial in ways that
matter: older plans lack graphs, profiles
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


def coverage(spool: Path, journals: Path, profiles: Path,
             profile_cell: Path | None = None) -> dict[str, object]:
    for path in (spool, journals, profiles):
        if not path.is_dir():
            raise FileNotFoundError(f"evidence directory absent: {path}")
    costs = profile_costs(profile_cell) if profile_cell else {}
    journal_steps: set[str] = set()
    torn = 0
    for path in journals.glob("*.jsonl.gz"):
        try:
            for line in gzip.open(path, "rt", encoding="utf-8"):
                event = json.loads(line)
                if event.get("event") == "step_end":
                    journal_steps.add(event.get("step"))
        except (OSError, json.JSONDecodeError):
            torn += 1
    per_plan, dropped, unavailable = [], 0, 0
    for path in sorted(spool.glob("*.json")):
        try:
            entry = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            torn += 1; continue
        if not isinstance(entry, dict):
            torn += 1; continue
        if path.name == "counters.json":
            dropped = sum(entry.get("dropped_bounds_by_stratum", {}).values()); continue
        if entry.get("plan_unavailable"):
            unavailable += 1
        plan = entry.get("plan")
        if not isinstance(plan, dict):
            continue
        phases = plan.get("phases") or {}
        steps = set(phases.get("main") or []) | set(phases.get("gate_exclusive") or [])
        graph = plan.get("graph") or {}
        per_plan.append({
            "run_id": entry.get("run_id"), "mode": plan.get("mode"),
            "steps": len(steps), "exclusive_steps": len(phases.get("gate_exclusive") or []),
            "edges": sum(len(node.get("after") or []) for node in graph.values()),
            "missing_steps": sorted(steps - set(costs)),
            "complete": set(graph) == steps and not (steps - set(costs)),
        })
    return {"schema": SCHEMA, "plans": per_plan, "dropped_entries": dropped,
            "plan_unavailable": unavailable, "torn_files": torn,
            "journal_steps": len(journal_steps),
            "profile_cell": str(profile_cell) if profile_cell else None,
            "limits": ["walls were measured beside other steps, not isolated",
                       "one profile cell only; shapes aren't comparable",
                       "older plans have no graph"]}

def profile_costs(cell: Path | None) -> dict[str, dict[str, float | None]]:
    """One machine/container cell, blanks left blank."""
    if cell is None:
        return {}
    rows: dict[str, list[dict[str, str]]] = {}
    for row in csv.DictReader(cell.open(encoding="utf-8")):
        if row.get("ok") == "true" and row.get("elapsed_s"):
            rows.setdefault(row["step"], []).append(row)
    def med(found: list[dict[str, str]], *fields: str) -> float | None:
        vals = [sum(float(r[f]) for f in fields) for r in found if all(r.get(f) for f in fields)]
        return statistics.median(vals) if vals else None
    return {step: {"wall_s": med(found, "elapsed_s"),
                   "cpu_s": med(found, "user_s", "sys_s"),
                   "peak_bytes": max((float(r["peak_bytes"]) for r in found if r.get("peak_bytes")), default=None),
                   "samples": float(len(found)),
                   "walls": [float(r["elapsed_s"]) for r in found]}  # type: ignore[dict-item]
            for step, found in rows.items()}

def _critical(graph: Mapping[str, Mapping[str, Any]],
              costs: Mapping[str, Mapping[str, float]],
              assignment: Mapping[str, int], rate: float, setup: float,
              order: list[str] | None = None, width: int = 1) -> dict[str, float]:
    """List-schedule under within-job parallelism and setup per job."""
    done: dict[str, float] = {}
    job_free: dict[int, list[float]] = {}
    # Steps run in rank order where given, else by name among the ready.
    wanted = order or sorted(graph)
    while len(done) < len(graph):
        ready = [s for s in wanted if s in graph and s not in done
                 and all(d in done for d in graph[s].get("after", []))]
        if not ready:
            raise ValueError("graph has a cycle or an undeclared step")
        step = ready[0]
        slots = job_free.setdefault(assignment[step], [setup] * width)
        start = min(slots)
        for dep in graph[step].get("after", []):
            moved = done[dep]
            if assignment[dep] != assignment[step]:
                sizes = {str(x.get("name")): x.get("measured_bytes")
                         for x in graph[dep].get("publishes", [])}
                moved += sum(float(sizes[str(d.get("artifact"))]) / rate
                             for d in graph[step].get("artifact_deps", [])
                             if str(d.get("step")) == dep)
            start = max(start, moved)
        done[step] = start + float(costs[step]["wall_s"] or 0)
        slots[slots.index(min(slots))] = done[step]
    return done

def candidates(graph: Mapping[str, Mapping[str, Any]],
               costs: Mapping[str, Mapping[str, float]],
               *, jobs: int, transfer_bytes_per_s: float,
               setup_s: float, total_width: int = 24,
               exclusive: frozenset[str]) -> dict[str, object]:
    """Same total parallelism either way; no best until rates are recorded."""
    undeclared = sorted({d for n in graph.values() for d in n.get("after", [])} - set(graph))
    unmeasured = sorted(s for s in graph if not costs.get(s, {}).get("wall_s")
                        or not __import__("math").isfinite(float(costs[s]["wall_s"] or 0))
                        or float(costs[s]["wall_s"] or 0) <= 0)
    transfers = []
    for step, node in graph.items():
        for dep in node.get("artifact_deps", []):
            producer = graph.get(str(dep.get("step")), {})
            sizes = {str(x.get("name")): x.get("measured_bytes") for x in producer.get("publishes", [])}
            if sizes.get(str(dep.get("artifact"))) is None:
                transfers.append(f"{dep.get('step')}:{dep.get('artifact')}")
    missing = {"unmeasured_steps": unmeasured, "unknown_transfers": sorted(transfers),
               "undeclared_steps": undeclared}
    import math
    constrained = sorted(s for s, n in graph.items() if n.get("unchosen_after"))
    missing["unchosen_dependencies"] = constrained
    if (jobs < 1 or total_width < jobs or not math.isfinite(transfer_bytes_per_s)
            or transfer_bytes_per_s <= 0 or not math.isfinite(setup_s) or setup_s < 0
            or unmeasured or undeclared or constrained):
        return {"schema": SCHEMA, "candidates": [], "missing": missing}
    children = {s: [c for c, n in graph.items() if s in n.get("after", [])] for s in graph}
    rank: dict[str, float] = {}
    remaining_rank = set(graph)
    while remaining_rank:
        ready = [s for s in remaining_rank if all(c in rank for c in children[s])]
        if not ready:
            return {"schema": SCHEMA, "candidates": [],
                    "missing": {**missing, "cycle": sorted(remaining_rank)}}
        for step in ready:
            rank[step] = float(costs[step]["wall_s"] or 0) + max(
                (rank[c] for c in children[step]), default=0.0)
            remaining_rank.remove(step)
    order = sorted(graph, key=lambda s: (-rank[s], s))
    fused = {step: 0 for step in graph}
    scored: list[dict[str, object]] = [{
        "name": "fused", "jobs": 1,
        "makespan_s": (max(_critical({s: n for s, n in graph.items() if s not in exclusive},
            costs, {s: 0 for s in graph if s not in exclusive}, transfer_bytes_per_s,
            setup_s, [s for s in order if s not in exclusive], width=total_width).values(),
            default=setup_s)
            + sum(float(costs[s]["wall_s"] or 0) for s in exclusive if s in graph)),
        "assignment": fused}]
    if jobs > 1 and not transfers and not exclusive:
        width = total_width // jobs

        assignment: dict[str, int] = {}
        # Respect dependencies even when ranks tie.
        remaining = set(graph)
        while remaining:
            ready = [s for s in remaining
                     if all(d in assignment for d in graph[s].get("after", []))]
            if not ready:
                return {"schema": SCHEMA, "candidates": [],
                        "missing": {**missing, "cycle": sorted(remaining)}}
            step = next(s for s in order if s in ready)
            component = {step}
            changed = True
            while changed:
                changed = False
                domains = {d for s in component for d in graph[s].get("write_domains") or []}
                for other in graph:
                    if other not in component and domains & set(graph[other].get("write_domains") or []):
                        component.add(other); changed = True
            placed = {assignment[s] for s in component if s in assignment}
            allowed = sorted(placed) if placed else list(range(jobs))
            best = min(allowed, key=lambda job: (
                _critical({s: graph[s] for s in [*assignment, step]}, costs,
                          {**assignment, step: job}, transfer_bytes_per_s, setup_s,
                          [*assignment, step], width=width)[step], job))
            assignment[step] = best
            remaining.remove(step)
        scored.append({"name": f"split-{jobs}", "jobs": jobs,
                       "makespan_s": max(_critical(graph, costs, assignment,
                                               transfer_bytes_per_s, setup_s,
                                               list(assignment), width=width).values(), default=setup_s),
                       "assignment": assignment})
    if len(scored) > 1:
        # A fused job can run any shared-width split schedule, so a worse
        # greedy fused score measures the heuristic, not partitioning.
        best_split = min(float(str(c["makespan_s"])) for c in scored[1:])
        if float(str(scored[0]["makespan_s"])) > best_split:
            scored[0]["heuristic_gap_s"] = float(str(scored[0]["makespan_s"])) - best_split
            scored[0]["makespan_s"] = best_split
    return {"schema": SCHEMA, "parameters": {"jobs": jobs, "total_width": total_width,
            "transfer_bytes_per_s": transfer_bytes_per_s, "setup_s": setup_s,
            "exclusive_steps": len(exclusive)}, "model": "within-job parallelism, setup per job; "
            "transfer rate, setup and total width have no recorded provenance yet; "
            "exclusive phases and unknown artifacts keep splits unscored",
            "candidates": scored, "missing": missing}


def prediction_interval(walls: list[float], *, confidence: float = 0.9) -> dict[str, float] | None:
    """A log-normal interval from completed walls (#3185).

    This rescues the interval core from an unlanded branch without its
    quiet-reservation or machine-probing halves. One sample still gets
    a wide interval rather than false precision, and no sample gets
    None, because missing stays missing.
    """
    import math
    if confidence not in (0.9, 0.95) or any(not math.isfinite(v) or v <= 0 for v in walls):
        raise ValueError("walls must be finite and positive; confidence 0.9 or 0.95")
    values = walls
    if not values:
        return None
    logs = [math.log(value) for value in values]
    mean = statistics.mean(logs)
    spread = max(statistics.stdev(logs) if len(values) > 1 else 0.5, 0.05)
    t90 = [6.314,2.920,2.353,2.132,2.015,1.943,1.895,1.860,1.833,1.812,1.796,1.782,1.771,1.761,1.753,1.746,1.740,1.734,1.729,1.725,1.721,1.717,1.714,1.711,1.708,1.706,1.703,1.701,1.699,1.697,1.696,1.694,1.692,1.691,1.690,1.688,1.687,1.686,1.685,1.684]
    t95 = [12.706,4.303,3.182,2.776,2.571,2.447,2.365,2.306,2.262,2.228,2.201,2.179,2.160,2.145,2.131,2.120,2.110,2.101,2.093,2.086,2.080,2.074,2.069,2.064,2.060,2.056,2.052,2.048,2.045,2.042,2.040,2.037,2.035,2.032,2.030,2.028,2.026,2.024,2.023,2.021]
    table = t90 if confidence == 0.9 else t95
    df = max(1, len(values) - 1)
    quantile = table[min(df, len(table)) - 1]
    half = quantile * spread * math.sqrt(1 + 1 / len(values))
    return {"n": float(len(values)), "geometric_mean_s": math.exp(mean),
            "low_s": math.exp(mean - half), "high_s": math.exp(mean + half)}


def backtest(series: list[float], *, confidence: float = 0.9) -> dict[str, float | None]:
    """How often each wall landed inside the interval before it."""
    covered = total = 0
    for index, wall in enumerate(series):
        prior = prediction_interval(series[:index], confidence=confidence)
        if prior and wall > 0:
            total += 1
            covered += prior["low_s"] <= wall <= prior["high_s"]
    return {"n": float(total), "coverage": covered / total if total else None}


def candidates_from_plan(plan: Mapping[str, Any], costs: Mapping[str, Mapping[str, float]],
                         **kwargs: Any) -> dict[str, object]:
    """The plan supplies exclusivity, so a caller can't forget it."""
    phases = plan.get("phases")
    graph = plan.get("graph")
    if (not isinstance(phases, dict) or not isinstance(graph, dict) or not graph
            or not isinstance(phases.get("main"), list)
            or not isinstance(phases.get("gate_exclusive"), list)):
        return {"schema": SCHEMA, "candidates": [],
                "missing": {"plan": "graph, main or gate_exclusive absent"}}
    main, exclusive = set(phases["main"]), frozenset(phases["gate_exclusive"])
    if main & exclusive or main | exclusive != set(graph):
        return {"schema": SCHEMA, "candidates": [],
                "missing": {"phases_not_graph": sorted((main | exclusive) ^ set(graph)
                                                       or main & exclusive)}}
    return candidates(plan.get("graph") or {}, costs,
                      exclusive=exclusive, **kwargs)
