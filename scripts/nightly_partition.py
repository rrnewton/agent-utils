"""Partition the whole contract by step namespace (#3244).

Groups overlap by design, so group shards run 534 step-runs for 409
steps. Namespaces don't: every step belongs to exactly one, and only
shared dependencies repeat, which takes the same contract to 418. The
plan job generates this from validate's own --all --json, so a new step
can't be forgotten by a hand-written matrix.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path


def partition(plan: dict[str, object]) -> list[dict[str, str]]:
    phases = plan.get("phases")
    if not isinstance(phases, dict) or plan.get("all_contract") is not True:
        raise SystemExit("nightly_partition: want an --all --json plan")
    steps = {x for key in ("main", "gate_exclusive")
             for x in (phases.get(key) or []) if isinstance(x, str)}
    if not steps:
        raise SystemExit("nightly_partition: the plan names no steps")
    return [{"name": name,
             "steps": ",".join(sorted(s for s in steps if s.split(".")[0] == name))}
            for name in sorted({s.split(".")[0] for s in steps})]


def main(argv: list[str]) -> int:
    plan = json.loads(Path(argv[0]).read_text())
    print(json.dumps(partition(plan)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
