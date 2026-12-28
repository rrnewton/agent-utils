"""Partition a contract by step namespace (#3244).

Groups overlap by design, so group shards run 534 step-runs for 409
steps. Namespaces don't: every step belongs to exactly one, and only
shared dependencies repeat, which takes the same contract to 418. The
plan job generates this from validate's own --all --cross-all --json, so
a new step can't be forgotten by a hand-written matrix.

A correct partition isn't a faster night on its own. Vibe-talk still
holds 247 of the 409 steps in one shard and the cold Rust launcher build
repeats in five. Each shard does say whether its own closure needs a
browser, though, so eight of the ten don't install Chromium and its
system libraries for work that never opens one.

`--change` splits the plan of one push or pull request the same way (#700):
as a single job that contract was cut off at 90 minutes with steps unrun,
while the ten nightly shards end within an hour.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

#: Declared by ci_plan.py, the same requirement the per-push workflow reads.
USER_NAMESPACE_LABEL = "needs-user-namespace"
#: A step that needs a hard CPU pin: its job runs ci_runner_cpuset.py first.
USER_CPUSET_LABEL = "needs-user-cpuset"


def partition(plan: dict[str, object]) -> list[dict[str, str]]:
    phases, options, graph = plan.get("phases"), plan.get("options"), plan.get("graph")
    # Mode, not all_contract alone: --groups naming everything also sets
    # that, and a night built from the wrong plan should fail loudly. An
    # unknown phase refuses too, rather than dropping its steps in silence.
    if not isinstance(phases, dict) or set(phases) != {"main", "gate_exclusive"} \
            or plan.get("mode") != "all" or plan.get("all_contract") is not True \
            or not isinstance(options, dict) or options.get("cross_all") is not True \
            or options.get("cross_differentials") is not False \
            or options.get("include_disabled") is not False \
            or not isinstance(graph, dict):
        raise SystemExit("nightly_partition: want an --all --cross-all --json plan")
    return _shards(phases, graph)


def partition_change(plan: dict[str, object]) -> dict[str, str]:
    """The shards of a push's or pull request's own plan, and the base it was judged against.

    A shard runs with `--base BASE --steps ...`: the steps that read the change's commits take
    them from that base, and with any other they would check nothing and still pass."""
    phases, options, graph = plan.get("phases"), plan.get("options"), plan.get("graph")
    base = plan.get("base")
    # --steps can't ask for the opt-ins, so a plan that used one can't be split faithfully.
    if not isinstance(phases, dict) or set(phases) != {"main", "gate_exclusive"} \
            or plan.get("mode") not in ("range", "all") \
            or not isinstance(options, dict) \
            or options.get("cross_differentials") is not False \
            or options.get("include_disabled") is not False \
            or phases["gate_exclusive"] != [] \
            or not isinstance(base, str) or not base or base != base.strip() \
            or not isinstance(graph, dict):
        raise SystemExit("nightly_partition: want a `range` or --all --json plan without opt-ins")
    return {"validate_base": base, "validate_shards": json.dumps(_shards(phases, graph))}


def _shards(phases: dict[str, object], graph: dict[str, object]) -> list[dict[str, str]]:
    named: list[str] = []
    for key in ("main", "gate_exclusive"):
        phase = phases[key]
        if not isinstance(phase, list) or not all(isinstance(x, str) for x in phase):
            raise SystemExit(f"nightly_partition: phases.{key} isn't a list of steps")
        named += phase
    steps = set(named)
    if not steps or len(named) != len(steps) \
            or any(not s or "," in s or s != s.strip() for s in steps) \
            or set(graph) != steps:
        raise SystemExit("nightly_partition: the phases and graph don't name one contract")

    def closure(wanted: set[str]) -> set[str]:
        """Named work plus the dependencies validate will add to it."""
        chosen, pending = set(wanted), list(wanted)
        while pending:
            node = graph[pending.pop()]
            if not isinstance(node, dict):
                raise SystemExit("nightly_partition: a graph node isn't an object")
            after, artifacts = node.get("after"), node.get("artifact_deps")
            if not isinstance(after, list) or not isinstance(artifacts, list) \
                    or not all(isinstance(d, str) and d in steps for d in after) \
                    or not all(isinstance(d, dict) and isinstance(d.get("step"), str)
                               for d in artifacts):
                raise SystemExit("nightly_partition: a graph node lacks its edges")
            for dep in [*after, *(d["step"] for d in artifacts)]:
                if dep in steps and dep not in chosen:
                    chosen.add(dep); pending.append(dep)
        return chosen

    def browser(final: set[str]) -> bool:
        # The plan's own resources, as ci_plan reads them. Guessing from a
        # namespace would break the first time a browser step moves, and a
        # node without resources refuses instead of skipping Chromium.
        found = False
        for tag in sorted(final):
            node = graph[tag]
            resources = node.get("resources") if isinstance(node, dict) else None
            amount = resources.get("browser", 0) if isinstance(resources, dict) else None
            # Every node, whatever the order: a malformed amount mustn't
            # read as no browser just because another step said yes first.
            if not isinstance(amount, int) or isinstance(amount, bool) or amount < 0:
                raise SystemExit(f"nightly_partition: {tag} has no honest resources")
            found = found or amount > 0
        return found

    def labelled(final: set[str], label: str) -> bool:
        # The shard's own closure, as for the browser: the job runs those steps, so it is the one
        # that must prepare its runner first (#3460). Every node is read, so a malformed
        # label list can't hide behind another step's yes.
        found = False
        for tag in sorted(final):
            node = graph[tag]
            labels = node.get("labels") if isinstance(node, dict) else None
            if not isinstance(labels, list) or not all(isinstance(x, str) for x in labels):
                raise SystemExit(f"nightly_partition: {tag} has no honest labels")
            found = found or label in labels
        return found

    rows = []
    for name in sorted({s.split(".")[0] for s in steps}):
        own = {s for s in steps if s.split(".")[0] == name}
        closed = closure(own)
        rows.append({"name": name, "steps": ",".join(sorted(own)),
                     "browser": str(browser(closed)).lower(),
                     "userns": str(labelled(closed, USER_NAMESPACE_LABEL)).lower(),
                     "cpuset": str(labelled(closed, USER_CPUSET_LABEL)).lower()})
    return rows


def main(argv: list[str]) -> int:
    change = argv[:1] == ["--change"]
    if len(argv) != 1 + change:
        raise SystemExit("usage: nightly_partition.py [--change] PLAN.json")
    plan = json.loads(Path(argv[-1]).read_text())
    if not isinstance(plan, dict):
        raise SystemExit("nightly_partition: the plan isn't a JSON object")
    if change:
        for key, value in partition_change(plan).items():
            print(f"{key}={value}")
    else:
        print(json.dumps(partition(plan)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
