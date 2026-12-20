"""Partition the whole contract by step namespace (#3244).

Groups overlap by design, so group shards run 534 step-runs for 409
steps. Namespaces don't: every step belongs to exactly one, and only
shared dependencies repeat, which takes the same contract to 418. The
plan job generates this from validate's own --all --json, so a new step
can't be forgotten by a hand-written matrix.

A correct partition isn't a faster night on its own. Vibe-talk still
holds 247 of the 409 steps in one shard, the cold Rust launcher build
repeats in five shards, and every shard pays the full tooling setup.
Balancing that shard against recorded evidence is the next slice.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path


def partition(plan: dict[str, object]) -> list[dict[str, str]]:
    phases = plan.get("phases")
    # Mode, not all_contract alone: --groups naming everything also sets
    # that, and a night built from the wrong plan should fail loudly.
    if not isinstance(phases, dict) or plan.get("mode") != "all" \
            or plan.get("all_contract") is not True:
        raise SystemExit("nightly_partition: want an --all --json plan")
    steps: set[str] = set()
    for key in ("main", "gate_exclusive"):
        named = phases.get(key)
        if not isinstance(named, list) or not all(isinstance(x, str) for x in named):
            raise SystemExit(f"nightly_partition: phases.{key} isn't a list of steps")
        steps |= set(named)
    if not steps:
        raise SystemExit("nightly_partition: the plan names no steps")
    return [{"name": name,
             "steps": ",".join(sorted(s for s in steps if s.split(".")[0] == name))}
            for name in sorted({s.split(".")[0] for s in steps})]


def main(argv: list[str]) -> int:
    if len(argv) != 1:
        raise SystemExit("usage: nightly_partition.py PLAN.json")
    plan = json.loads(Path(argv[0]).read_text())
    if not isinstance(plan, dict):
        raise SystemExit("nightly_partition: the plan isn't a JSON object")
    print(json.dumps(partition(plan)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
