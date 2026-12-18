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
import math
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
PROBE_TIMEOUT_S = 120  # systemctl probes; the graph answers to dagrun's timeouts

SIBLINGS = {"dagrun": "cross.dagrun.differential",
            "cpuset-alloc": "cross.dagrun.cpuset-differential"}
# The custody the venue checklist names, and the host claims that have to
# arrive as explicit booleans: a missing field judged falsy would let an
# incomplete collector pass the drill it never ran.
CUSTODY = ("attempt-file", "core-ledger", "holder", "transient-scope")
HOST_TRUE = ("concurrent_attempt_seen", "lingering_active_before_teardown")
HOST_FALSE = ("delegated_step_bus_reachable", "ordinary_step_bus_reachable", "host_dbus_reachable",
              "host_ledger_reachable", "lingering_alive_after_teardown",
              "second_attempt_saw_first")


def judge_coverage(records: object) -> str | None:
    if not isinstance(records, list):
        return "coverage isn't a list"
    if (len(records) != 4 or any(not isinstance(r, dict) for r in records)
            or {str(r.get("tool")) for r in records} != set(EXPECTED)
            or any(type(r.get("schema")) is not int or r.get("schema") != 1 or type(r.get("checks")) is not int
                   or cast(int, r.get("checks") or 0) <= 0 for r in records)):
        return "coverage isn't live-scope plus both delegated siblings"
    for tool, labels in EXPECTED.items():
        live = [r for r in records if r.get("tool") == tool
                and r.get("node") == "cross.dagrun.live-scope"]
        sibling = [r for r in records if r.get("tool") == tool
                   and r.get("node") == SIBLINGS[tool]]
        if len(live) != 1 or len(sibling) != 1:
            return f"{tool} placement records aren't exact"
        r = live[0]
        if not isinstance(r.get("passed"), list) or not all(isinstance(x, str) for x in cast(list[object], r["passed"])):
            return f"{tool} coverage is malformed"
        if (r.get("verdict") != "OK" or r.get("skipped") != []
                or r.get("only_kind") != "delegated-live-scope"
                or tuple(cast(list[str], r.get("passed") or [])) != tuple(sorted(labels))):
            return f"{tool} coverage isn't exact"
        # Exactly the delegated labels, no second kind riding along: a
        # boxing skip beside them would mean the split was never boxed.
        skipped = sibling[0].get("skipped")
        if not isinstance(skipped, list) or not isinstance(r.get("passed"), list):
            return f"{tool} coverage is malformed"
        pairs = {(str(x.get("label")), str(x.get("kind")))
                 for x in skipped if isinstance(x, dict) and x.get("allowed") is True}
        if (sibling[0].get("verdict") != "PARTIAL" or len(skipped) != len(labels)
                or pairs != {(x, "delegated-live-scope") for x in labels}):
            return f"{tool} sibling didn't stay delegated"
    return None


def judge_evidence(guest: dict[str, object], host: dict[str, object],
                   shape: dict[str, object]) -> str | None:
    """Containment, not just green cases: every claim needs both sides."""
    if (not shape.get("fingerprint") or guest.get("fingerprint") != shape["fingerprint"]
            or host.get("fingerprint") != shape["fingerprint"]):
        return "evidence doesn't match the trusted production fingerprint"
    if (not shape.get("host_cpu_bound") or not isinstance(shape.get("guest_topology"), dict)
            or cast(dict[str, object], shape["guest_topology"]).get("vcpus") != shape.get("cpus")):
        return "trusted shape isn't complete or consistent"
    if any(not isinstance(shape.get(f), list) or not all(isinstance(x, str) for x in cast(list[object], shape.get(f) or [])) for f in ("controllers", "delegated_controllers")):
        return "controllers aren't lists"
    for field in ("kernel", "systemd", "controllers", "delegated_controllers"):
        if not shape.get(field) or guest.get(field) != shape[field]:
            return f"guest {field} doesn't match the trusted shape"
    if str(guest.get("cgroup") or "").rstrip("/") in ("", "/sys/fs/cgroup"):
        return "guest cgroup is the filesystem root"
    if not {"cpu", "memory"} <= set(cast(list[str], guest.get("controllers") or [])) or not {"cpu", "memory"} <= set(cast(list[str], guest.get("delegated_controllers") or [])):
        return "guest controllers don't include cpu and memory"
    for field in ("machine_id", "attempt_id", "canary_hashes", "started_at",
                  "graph_finished_at", "teardown_at", "second_attempt_id"):
        if not host.get(field):
            return f"host {field} doesn't tie the drill together"
    hashes = host.get("canary_hashes")
    times = [host.get(f) for f in ("started_at", "concurrent_started_at",
             "graph_finished_at", "concurrent_finished_at", "teardown_at")]
    canaries = guest.get("canaries_checked")
    if (not isinstance(canaries, list) or not all(isinstance(x, str) for x in canaries)
            or not isinstance(hashes, dict) or set(hashes) != set(canaries)
            or not all(isinstance(v, str) and v for v in hashes.values())
            or any(type(t) not in (int, float) or not math.isfinite(cast(float, t)) for t in times)
            or cast(list[float], times)[1] >= cast(list[float], times)[3]
            or not (cast(list[float], times)[1] < cast(list[float], times)[2]
                    and cast(list[float], times)[0] < cast(list[float], times)[3]
                    and cast(list[float], times)[0] < cast(list[float], times)[2]
                    < cast(list[float], times)[4])
            or host.get("attempt_id") == host.get("second_attempt_id")):
        return "canary hashes, times, or attempt identities don't tie the drill together"
    invocation = guest.get("invocation")
    cpus = shape.get("cpus")
    if (invocation != shape.get("invocation") or not isinstance(invocation, dict)
            or set(invocation) != {"max_steps", "max_cpus", "extra_flags"}
            or invocation.get("extra_flags") != "" or type(cpus) is not int
            or any(type(invocation.get(f)) is not int for f in ("max_steps", "max_cpus"))
            or invocation["max_steps"] != min(24, cpus)
            or invocation["max_cpus"] != min(32, cpus) or cpus < 8):
        return "the invocation isn't sane or doesn't match the trusted shape"
    # Identity, not just presence: the host has to name the canaries, the
    # concurrent attempt, and the lingering unit the guest actually
    # checked, or either side could describe a drill nobody planted.
    for field, host_field in (("canaries_checked", "canaries"),
                              ("sibling_checked", "sibling"),
                              ("lingering_unit", "lingering_unit")):
        if not guest.get(field) or host.get(host_field) != guest[field]:
            return f"host didn't name the guest's {field}"
    if guest.get("canaries_visible") != [] or guest.get("sibling_visible") is not False:
        return "a planted canary or concurrent attempt was visible"
    for field in HOST_TRUE:
        if host.get(field) is not True:
            return f"host {field} wasn't proved"
    for field in HOST_FALSE:
        if host.get(field) is not False:
            return f"host {field} wasn't disproved"
    checked = host.get("custody_checked")
    if (not isinstance(checked, list) or tuple(sorted(map(str, checked))) != CUSTODY
            or host.get("survivors_after_teardown") != []):
        return "teardown custody wasn't checked whole, or something survived"
    declared = host.get("declared_cpus")
    if (type(declared) is not int or declared < 8 or declared != shape.get("cpus")
            or host.get("host_cpu_bound") != shape.get("host_cpu_bound")
            or host.get("guest_topology") != shape.get("guest_topology")
            or guest.get("granted_cpus") != declared
            or guest.get("online_cpus") != declared):
        return "host CPU bound, guest topology, or the declared CPUs weren't proved"
    return None


def _run(argv: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(argv, text=True, capture_output=True, check=False,
                          timeout=PROBE_TIMEOUT_S)


def _visible(paths: list[str]) -> list[str]:
    return [p for p in paths if os.path.lexists(p)]


def _own_cgroup() -> Path:
    # The job's own root, not the filesystem root: its controllers are
    # what the guest delegated, where the root's list everything.
    for line in Path("/proc/self/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            return Path("/sys/fs/cgroup") / line[3:].lstrip("/")
    return Path("/sys/fs/cgroup")  # judge refuses this fallback


def guest() -> int:
    if os.environ.get("LIVE_SCOPE_DRILL_RELEASED") != "coordinator":
        print("live-scope drill: no release guard; nothing ran", file=sys.stderr)
        return 2
    for name in ("AGENT_UTILS_CROSS_ALLOW_SKIP", "DAGRUN_DELEGATED_CGROUP",
                 "DAGRUN_DELEGATED_UNBOXED", "LIVE_SCOPE_DRILL_CANARIES",
                 "LIVE_SCOPE_DRILL_COVERAGE", "LIVE_SCOPE_DRILL_EVIDENCE",
                 "LIVE_SCOPE_DRILL_FINGERPRINT", "LIVE_SCOPE_DRILL_SIBLING"):
        present = bool(os.environ.get(name))
        if present != name.startswith("LIVE_SCOPE_DRILL_"):
            print(f"live-scope drill: {name} has the wrong presence", file=sys.stderr)
            return 2
    # Planted, not optional: without canaries and a concurrent attempt
    # the invisibility claims would pass a drill that checked nothing.
    canaries = [p for p in os.environ["LIVE_SCOPE_DRILL_CANARIES"].split(":") if p]
    sibling = os.environ["LIVE_SCOPE_DRILL_SIBLING"]
    if not canaries or _visible([*canaries, sibling]):
        print("live-scope drill: canaries or sibling missing or visible", file=sys.stderr)
        return 2 if not canaries else 1
    root = Path(__file__).resolve().parents[1]
    coverage = Path(os.environ["LIVE_SCOPE_DRILL_COVERAGE"])
    evidence_path = Path(os.environ["LIVE_SCOPE_DRILL_EVIDENCE"])
    if os.path.lexists(coverage) or os.path.lexists(evidence_path) or not evidence_path.parent.is_dir():
        print("live-scope drill: output paths aren't fresh", file=sys.stderr)
        return 2
    cpus = os.cpu_count() or 1
    max_steps, max_cpus = min(24, cpus), min(32, cpus)
    scratch = ("GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM", "AGENTCTL_REGISTRY",
               "AGENTCTL_LAYOUT_AUTO_MIGRATE", "PYTEST_DEBUG_TEMPROOT",
               "DAGRUN_NO_RESULT_FILE", "AGENT_UTILS_CASE_TIMING_DIR")
    if (any(not os.environ.get(k) for k in scratch)
            or os.environ.get("GIT_CONFIG_NOSYSTEM") != "1"
            or os.environ.get("AGENTCTL_LAYOUT_AUTO_MIGRATE") != "0"):
        print("live-scope drill: executor scratch environment is incomplete", file=sys.stderr)
        return 2
    raw_root = os.environ.get("LIVE_SCOPE_DRILL_SCRATCH_ROOT", "")
    root_scratch = Path(raw_root).resolve() if raw_root else Path("/")
    paths = [Path(os.environ[k]).resolve() for k in scratch if k not in ("GIT_CONFIG_NOSYSTEM", "AGENTCTL_LAYOUT_AUTO_MIGRATE")]
    if not raw_root or not Path(raw_root).is_absolute() or root_scratch == Path("/") or len(set(paths)) != len(paths) or any(p == root_scratch or root_scratch not in p.parents for p in paths) or any(root_scratch not in Path(os.environ[k]).resolve().parents and Path(os.environ[k]).resolve() != Path(root_scratch)
                               for k in scratch if k not in ("GIT_CONFIG_NOSYSTEM", "AGENTCTL_LAYOUT_AUTO_MIGRATE")):
        print("live-scope drill: scratch paths escape the executor root", file=sys.stderr)
        return 2
    extra = os.environ.get("VALIDATE_DAGRUN_FLAGS", os.environ.get("BOX_FLAGS", ""))
    if extra:
        print("live-scope drill: arbitrary flags aren't part of the drill", file=sys.stderr); return 2
    if cpus < 8:
        print("live-scope drill: guest needs eight CPUs", file=sys.stderr); return 2
    coverage.mkdir(parents=True)
    env = {k: os.environ[k] for k in
           ("PATH", "HOME", "TMPDIR", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
            "USER", "LOGNAME", "LANG", "LC_ALL", *scratch) if k in os.environ}
    env["AGENT_UTILS_CROSS_COVERAGE_DIR"] = str(coverage)
    # No driver timeout and no capture: dependencies precede the nodes,
    # so any single node timeout could kill a legitimate graph, and the
    # operator should watch a run this long. dagrun bounds every step.
    done = subprocess.run(
        [str(root / "common/bin/dagrun"), "run", "--dag", "validation.dag.yaml",
         "--max-steps", str(max_steps), "--max-cpus", str(max_cpus),
         "--planner", "critical-path", "--profile", "--selected",
         "cross.dagrun.live-scope,cross.dagrun.differential,"
         "cross.dagrun.cpuset-differential", "--keep-going" ],
        cwd=root, env=env, check=False)
    if done.returncode != 0:
        print(f"live-scope drill: graph exited {done.returncode}", file=sys.stderr)
        return 1
    records = [json.loads(p.read_text()) for p in sorted(coverage.glob("*.json"))]
    if problem := judge_coverage(records):
        print(f"live-scope drill: {problem}", file=sys.stderr)
        return 1
    unit = f"live-scope-drill-lingering-{os.getpid()}.service"
    planted = _run(["systemd-run", "--user", f"--unit={unit}", "sleep", "infinity"])
    active = _run(["systemctl", "--user", "is-active", unit])
    if planted.returncode != 0 or active.stdout.strip() != "active":
        print("live-scope drill: lingering scope didn't linger", file=sys.stderr)
        return 1
    cgroup = _own_cgroup()
    def _controls(name: str) -> list[str]:
        path = cgroup / name
        return path.read_text().split() if path.exists() else []
    evidence = {
        "kernel": platform.release(),
        "systemd": _run(["systemctl", "--version"]).stdout.splitlines()[:1],
        "cgroup": str(cgroup),
        "controllers": _controls("cgroup.controllers"),
        "delegated_controllers": _controls("cgroup.subtree_control"),
        "granted_cpus": len(os.sched_getaffinity(0)),
        "online_cpus": cpus,
        "fingerprint": os.environ["LIVE_SCOPE_DRILL_FINGERPRINT"],
        # Checked before the graph too, so the pair brackets the run the
        # host says the concurrent attempt overlapped.
        "canaries_checked": canaries,
        "canaries_visible": _visible(canaries),
        "sibling_checked": sibling,
        "sibling_visible": bool(_visible([sibling])),
        "lingering_unit": unit,
        "coverage": records,
        "invocation": {"max_steps": max_steps, "max_cpus": max_cpus, "extra_flags": extra},
    }
    with evidence_path.open("x") as handle:
        handle.write(json.dumps(evidence, indent=2, sort_keys=True) + "\n")
    print("live-scope drill: guest evidence written; sampling isn't unlocked")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = argv if argv is not None else sys.argv[1:]
    if args[:1] == ["verify"] and len(args) == 4:
        loaded = [json.loads(Path(p).read_text()) for p in args[1:]]
        if not all(isinstance(x, dict) for x in loaded):
            print("live-scope drill: evidence isn't objects", file=sys.stderr); return 1
        guest_data, host, shape = loaded
        problem = (judge_coverage(guest_data.get("coverage") or [])
                   or judge_evidence(guest_data, host, shape))
        print(f"live-scope drill: {problem or 'venue proved at this fingerprint'}",
              file=sys.stderr if problem else sys.stdout)
        return 1 if problem else 0
    return guest() if args in ([], ["guest"]) else 2


if __name__ == "__main__":
    raise SystemExit(main())
