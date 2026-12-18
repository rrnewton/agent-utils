#!/usr/bin/env python3
"""No-skip live-scope venue drill (#3146), guest and host halves.

`guest` runs the node through the validation graph, collects the
machine facts, plants a lingering scope only teardown can kill, and
proves planted canaries aren't visible. `verify` judges that record
beside host evidence. A green guest alone unlocks nothing.

The release variable is an accidental-run guard, not proof of a
coordinator decision; the operator still needs the legal window.
"""
from __future__ import annotations

import json
import os
import platform
import subprocess
import sys
from pathlib import Path
from typing import cast

EXPECTED = {
    "dagrun": ("pin-run:reserve-apply-release", "pin-run:signal-status"),
    "cpuset-alloc": (
        "selftest:mutation-verdict", "interop:py-then-rs", "interop:rs-then-py",
        "run:wrapped-help-passthrough", "run:signal-status",
    ),
}
TIMEOUT_S = 19200  # the differential sibling node timeout


SIBLINGS = {"dagrun": "cross.dagrun.differential",
            "cpuset-alloc": "cross.dagrun.cpuset-differential"}


def judge_coverage(records: list[dict[str, object]]) -> str | None:
    if len(records) != 4 or {str(r.get("tool")) for r in records} != set(EXPECTED):
        return "coverage isn't live-scope plus both delegated siblings"
    for tool, labels in EXPECTED.items():
        live = [r for r in records if r.get("tool") == tool
                and r.get("node") == "cross.dagrun.live-scope"]
        sibling = [r for r in records if r.get("tool") == tool
                   and r.get("node") == SIBLINGS[tool]]
        if len(live) != 1 or len(sibling) != 1:
            return f"{tool} placement records aren't exact"
        r = live[0]
        if (r.get("verdict") != "OK" or r.get("skipped")
                or r.get("only_kind") != "delegated-live-scope"
                or tuple(cast(list[str], r.get("passed") or [])) != tuple(sorted(labels))):
            return f"{tool} coverage isn't exact"
        skipped = {str(x.get("label")) for x in cast(list[dict[str, object]], sibling[0].get("skipped") or [])
                   if x.get("kind") == "delegated-live-scope"}
        if skipped != set(labels):
            return f"{tool} sibling didn't stay delegated"
    return None


def judge_evidence(guest: dict[str, object], host: dict[str, object]) -> str | None:
    """Containment, not just green cases: every claim needs both sides."""
    if guest.get("fingerprint") != host.get("fingerprint") or not guest.get("fingerprint"):
        return "fingerprint doesn't match the declared production shape"
    if guest.get("canaries_visible") or guest.get("sibling_visible"):
        return "a planted canary or concurrent attempt was visible"
    if not guest.get("lingering_unit") or host.get("lingering_alive_after_teardown"):
        return "lingering scope wasn't planted or survived teardown"
    if host.get("host_dbus_reachable") or host.get("host_ledger_reachable"):
        return "host machinery was reachable"
    if not host.get("host_cpu_bound") or host.get("concurrent_attempt_seen") is not True:
        return "host CPU bound or concurrent attempt wasn't proved"
    for field in ("kernel", "systemd", "controllers", "granted_cpus"):
        if not guest.get(field):
            return f"guest {field} wasn't recorded"
    return None


def _run(argv: list[str], cwd: Path | None = None,
         env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, check=False,
                          timeout=TIMEOUT_S, cwd=cwd, env=env)


def guest() -> int:
    if os.environ.get("LIVE_SCOPE_DRILL_RELEASED") != "coordinator":
        print("live-scope drill: no release guard; nothing ran", file=sys.stderr)
        return 2
    for name in ("AGENT_UTILS_CROSS_ALLOW_SKIP", "DAGRUN_DELEGATED_CGROUP",
                 "DAGRUN_DELEGATED_UNBOXED", "LIVE_SCOPE_DRILL_COVERAGE",
                 "LIVE_SCOPE_DRILL_EVIDENCE", "LIVE_SCOPE_DRILL_FINGERPRINT"):
        present = bool(os.environ.get(name))
        if present != name.startswith("LIVE_SCOPE_DRILL_"):
            print(f"live-scope drill: {name} has the wrong presence", file=sys.stderr)
            return 2
    root = Path(__file__).resolve().parents[1]
    coverage = Path(os.environ["LIVE_SCOPE_DRILL_COVERAGE"])
    coverage.mkdir(parents=True, exist_ok=False)
    env = {**os.environ, "AGENT_UTILS_CROSS_COVERAGE_DIR": str(coverage)}
    done = _run([str(root / "common/bin/dagrun"), "run", "--dag", "validation.dag.yaml",
                 "--max-steps", os.environ.get("VALIDATE_MAX_STEPS", "24"),
                 "--max-cpus", os.environ.get("VALIDATE_MAX_CPUS", "32"),
                 "--planner", "critical-path", "--profile", "--selected",
                 "cross.dagrun.live-scope,cross.dagrun.differential,"
                 "cross.dagrun.cpuset-differential", "--keep-going"], cwd=root, env=env)
    if done.returncode != 0:
        print(done.stdout + done.stderr, file=sys.stderr)
        return 1
    records = [json.loads(p.read_text()) for p in sorted(coverage.glob("*.json"))]
    if problem := judge_coverage(records):
        print(f"live-scope drill: {problem}", file=sys.stderr)
        return 1
    canaries = [Path(p) for p in os.environ.get("LIVE_SCOPE_DRILL_CANARIES", "").split(":") if p]
    sibling = os.environ.get("LIVE_SCOPE_DRILL_SIBLING", "")
    unit = f"live-scope-drill-lingering-{os.getpid()}.service"
    planted = _run(["systemd-run", "--user", f"--unit={unit}", "sleep", "infinity"])
    active = _run(["systemctl", "--user", "is-active", unit])
    if planted.returncode != 0 or active.stdout.strip() != "active":
        print("live-scope drill: lingering scope didn't linger", file=sys.stderr)
        return 1
    controllers = Path("/sys/fs/cgroup/cgroup.controllers")
    evidence = {
        "kernel": platform.release(),
        "systemd": _run(["systemctl", "--version"]).stdout.splitlines()[:1],
        "controllers": controllers.read_text().split() if controllers.exists() else [],
        "granted_cpus": len(os.sched_getaffinity(0)),
        "fingerprint": os.environ["LIVE_SCOPE_DRILL_FINGERPRINT"],
        "canaries_visible": [str(p) for p in canaries if p.exists()],
        "sibling_visible": bool(sibling and Path(sibling).exists()),
        "lingering_unit": unit,
        "coverage": records,
    }
    Path(os.environ["LIVE_SCOPE_DRILL_EVIDENCE"]).write_text(
        json.dumps(evidence, indent=2, sort_keys=True) + "\n")
    print("live-scope drill: guest evidence written; sampling isn't unlocked")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = argv if argv is not None else sys.argv[1:]
    if args[:1] == ["verify"] and len(args) == 3:
        guest_data, host = (json.loads(Path(p).read_text()) for p in args[1:])
        problem = judge_coverage(guest_data.get("coverage") or []) or judge_evidence(guest_data, host)
        print(f"live-scope drill: {problem or 'venue proved at this fingerprint'}",
              file=sys.stderr if problem else sys.stdout)
        return 1 if problem else 0
    return guest() if args in ([], ["guest"]) else 2


if __name__ == "__main__":
    raise SystemExit(main())
