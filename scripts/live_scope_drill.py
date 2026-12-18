#!/usr/bin/env python3
"""No-skip live-scope venue drill (#3146). Prepared, not authorised here.

Run inside the disposable guest only after the coordinator releases a
legal heavy window. The driver refuses without that release, runs the
exact validation node commands, and judges coverage records rather
than exit codes alone.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

EXPECTED = {
    "dagrun": ("pin-run:reserve-apply-release", "pin-run:signal-status"),
    "cpuset-alloc": (
        "selftest:mutation-verdict", "interop:py-then-rs", "interop:rs-then-py",
        "run:wrapped-help-passthrough", "run:signal-status",
    ),
}


def main() -> int:
    if os.environ.get("LIVE_SCOPE_DRILL_RELEASED") != "coordinator":
        print("live-scope drill: no coordinator release; nothing ran", file=sys.stderr)
        return 2
    for name in ("AGENT_UTILS_CROSS_ALLOW_SKIP", "DAGRUN_DELEGATED_CGROUP",
                 "DAGRUN_DELEGATED_UNBOXED"):
        if os.environ.get(name):
            print(f"live-scope drill: {name} must be unset", file=sys.stderr)
            return 2
    root = Path(__file__).resolve().parents[1]
    coverage = Path(os.environ["LIVE_SCOPE_DRILL_COVERAGE"])
    coverage.mkdir(parents=True, exist_ok=False)
    env = {**os.environ, "AGENT_UTILS_CROSS_COVERAGE_DIR": str(coverage)}
    # Through the graph, dependencies included: placement is half the proof.
    done = subprocess.run(
        [str(root / "common/bin/dagrun"), "run", "--dag", "validation.dag.yaml",
         "--selected", "cross.dagrun.live-scope", "--keep-going"],
        cwd=root, env=env, check=False)
    if done.returncode != 0:
        print(f"live-scope drill: graph exited {done.returncode}", file=sys.stderr)
        return 1
    records = [json.loads(p.read_text()) for p in sorted(coverage.glob("*.json"))]
    for tool, labels in EXPECTED.items():
        mine = [r for r in records if r.get("tool") == tool]
        passed = tuple((mine[0].get("passed") or [])) if len(mine) == 1 else ()
        if len(mine) != 1 or mine[0].get("verdict") != "OK" or mine[0].get("skipped") or mine[0].get("node") != "cross.dagrun.live-scope" or passed != labels:
            print(f"live-scope drill: {tool} coverage isn't exact: {mine!r}", file=sys.stderr)
            return 1
    print("live-scope drill: seven checks passed, no skips")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
