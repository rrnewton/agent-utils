#!/usr/bin/env python3
"""Turn validate's JSON plan into CI lane decisions (#3243).

The workflow used to grep group names out of the human plan. This reads
the chosen steps and the run groups instead, and it refuses a plan it
doesn't recognise rather than quietly turning every lane off.
"""

from __future__ import annotations

import json
import sys
if sys.version_info >= (3, 11):
    import tomllib
else:  # Python 3.10: the tomli package provides the same API
    import tomli as tomllib
from pathlib import Path

PYTHON_GROUPS = {"python", "python-component-tests", "pytest-shards",
                 "python-packages", "workspace"}
# Full MSRV tests in one job timed out at 45 minutes before seven crates
# ran (50742502371). Groups are explicit, never everything-else: a new
# workspace member must fail the contract until someone places it.
MSRV_SHARDS = (
    ("agentctl", ("agentctl",)),
    ("merge-queue", ("merge-queue",)),
    ("wrkslotsd", ("wrkslotsd",)),
    ("viz-planning", ("wrkviz", "tick-hub", "pr-landing-planner")),
    ("dagrun", ("dagrun", "dagrun-model", "testrun-core")),
    ("small", ("build-stamp", "herdr-run", "agent-queue", "agent-harness",
               "claude-stream-session", "term-backend", "chat-subscription",
               "chat-subscription-plugin", "chat-subscription-fake",
               "chat-subscription-slack", "chat-subscription-discord",
               "gh-paced", "agent-usage", "agent-teams", "change-classifier",
               "local-ci-hub", "dirsize", "farmd")),
)
# A merge-queue donor refuses to start without the commit it was built
# from (#3199 head-provenance-stamping), so the validation graph stamps
# that suite's donor and test binaries between Cargo's build and the
# first test. The MSRV lane ran bare `cargo test` instead, which left
# every donor case waiting for a job the queue had already refused to
# publish (50850395178). The runner stamps one package, so a shard
# that ever held two of these has to refuse rather than pick one.
MSRV_STAMP_PACKAGES = ("merge-queue",)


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
    unnamed = any(_object(graph.get(tag)).get("unnamed_crates") is True for tag in steps)
    full = bool(plan["all_contract"]) or unnamed
    known = {c for _, group in MSRV_SHARDS for c in group}
    if crates - known:
        raise SystemExit(f"ci_plan: ungrouped MSRV crates {sorted(crates - known)}")
    if unknown_stamps := set(MSRV_STAMP_PACKAGES) - known:
        # The tuple is the sole record of which suites spawn a donor
        # that needs provenance, so a name no shard holds -- a typo,
        # or a crate regrouped away -- refuses here rather than
        # evaporating in the intersection below. decide, not
        # check_partition, because only main calls the latter.
        raise SystemExit(
            f"ci_plan: MSRV stamp packages in no shard {sorted(unknown_stamps)}")
    shards = []
    for name, group in MSRV_SHARDS:
        selected = [c for c in group if full or c in crates]
        if not selected:
            continue
        # Derived from what this shard actually tests, never from its
        # name, so regrouping a crate carries its stamp with it.
        stamped = [c for c in selected if c in MSRV_STAMP_PACKAGES]
        if len(stamped) > 1:
            raise SystemExit(f"ci_plan: MSRV shard {name} needs stamps for "
                             f"{sorted(stamped)}, and the runner stamps one package")
        shards.append({"name": name,
                       "crates": " ".join(f"-p {c}" for c in selected),
                       "stamp": stamped[0] if stamped else ""})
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
        "msrv_shards": json.dumps(shards),
    }


def check_partition(manifest: Path | None = None) -> None:
    path = manifest or Path(__file__).resolve().parents[1] / "rs/Cargo.toml"
    members = tomllib.loads(path.read_text(encoding="utf-8"))["workspace"]["members"]
    grouped = [c for _, group in MSRV_SHARDS for c in group]
    if sorted(grouped) != sorted(members) or len(grouped) != len(set(grouped)):
        raise SystemExit("ci_plan: MSRV shards don't partition workspace members; "
                         f"missing={sorted(set(members)-set(grouped))} "
                         f"extra={sorted(set(grouped)-set(members))}")


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        print("usage: ci_plan.py PLAN.json", file=sys.stderr)
        return 2
    check_partition()
    plan: object = json.loads(Path(argv[0]).read_text(encoding="utf-8"))
    if not isinstance(plan, dict):
        print("ci_plan: the plan isn't an object", file=sys.stderr)
        return 2
    for key, value in decide(plan).items():
        print(f"{key}={value}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
