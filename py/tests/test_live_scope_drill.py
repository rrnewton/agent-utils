from __future__ import annotations
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import live_scope_drill as drill  # noqa: E402
import pytest

def _records() -> list[dict[str, object]]:
    records: list[dict[str, object]] = [{"tool": t, "verdict": "OK", "skipped": [], "node": "cross.dagrun.live-scope",
             "only_kind": "delegated-live-scope", "passed": sorted(labels), "schema": 1, "checks": 5}
            for t, labels in drill.EXPECTED.items()]
    records += [{"tool": t, "verdict": "PARTIAL", "node": drill.SIBLINGS[t],
                 "skipped": [{"label": x, "kind": "delegated-live-scope", "allowed": True} for x in labels], "schema": 1, "checks": 50}
                for t, labels in drill.EXPECTED.items()]
    return records

def test_green_cases_alone_do_not_unlock() -> None:
    assert drill.judge_coverage(_records()) is None
    guest: dict[str, object] = {
        "fingerprint": "f", "canaries_checked": ["/host/ledger.canary"],
        "canaries_visible": [], "sibling_checked": "/host/attempt-2",
        "sibling_visible": False, "lingering_unit": "u", "kernel": "k",
        "systemd": ["s"], "cgroup": "/sys/fs/cgroup/user.slice/job",
        "controllers": ["cpu", "memory"], "delegated_controllers": ["cpu", "memory"], "granted_cpus": 16, "online_cpus": 16, "invocation": {"max_steps": 16, "max_cpus": 16, "extra_flags": ""}}
    host: dict[str, object] = {
        "fingerprint": "f", "canaries": ["/host/ledger.canary"],
        "sibling": "/host/attempt-2", "lingering_unit": "u",
        "concurrent_attempt_seen": True, "lingering_active_before_teardown": True,
        "delegated_step_bus_reachable": False, "ordinary_step_bus_reachable": False, "host_dbus_reachable": False,
        "host_ledger_reachable": False, "lingering_alive_after_teardown": False,
        "second_attempt_saw_first": False, "custody_checked": list(drill.CUSTODY),
        "survivors_after_teardown": [], "declared_cpus": 16, "machine_id": "m", "attempt_id": "a", "canary_hashes": {"/host/ledger.canary": "h"}, "started_at": 1, "concurrent_started_at": 2, "graph_finished_at": 3, "concurrent_finished_at": 4, "teardown_at": 5, "second_attempt_id": "b",
        "host_cpu_bound": "quota", "guest_topology": {"vcpus": 16}}
    shape: dict[str, object] = {"fingerprint": "f", "kernel": "k", "systemd": ["s"], "controllers": ["cpu", "memory"], "delegated_controllers": ["cpu", "memory"], "cpus": 16, "host_cpu_bound": "quota", "guest_topology": {"vcpus": 16}, "invocation": {"max_steps": 16, "max_cpus": 16, "extra_flags": ""}}
    assert drill.judge_evidence(guest, host, shape) is None
    # A missing field is an unrun check, never a falsy pass, on either side.
    for key in guest:
        assert drill.judge_evidence({k: v for k, v in guest.items() if k != key}, host, shape), key
    for key in host:
        assert drill.judge_evidence(guest, {k: v for k, v in host.items() if k != key}, shape), key
    for key in shape:
        assert drill.judge_evidence(guest, host, {k: v for k, v in shape.items() if k != key}), key
    assert drill.judge_evidence(guest, {**host, "teardown_at": 0}, shape)
    assert drill.judge_evidence(guest, {**host, "second_attempt_id": "a"}, shape)
    for key, value in (("lingering_alive_after_teardown", True),
                       ("second_attempt_saw_first", True),
                       ("delegated_step_bus_reachable", True),
                       ("canaries", ["/other"]), ("lingering_unit", "other"),
                       ("survivors_after_teardown", ["holder"]),
                       ("custody_checked", list(drill.CUSTODY[:-1])),
                       ("declared_cpus", 4), ("declared_cpus", -16), ("fingerprint", "other")):
        assert drill.judge_evidence(guest, {**host, key: value}, shape), key
    assert drill.judge_evidence({**guest, "online_cpus": 8}, host, shape)
    assert drill.judge_evidence({**guest, "cgroup": "/sys/fs/cgroup"}, host, shape)
    assert drill.judge_evidence(guest, {**host, "ordinary_step_bus_reachable": True}, shape)
    assert drill.judge_evidence(guest, host, {**shape, "cpus": "16", "guest_topology": {"vcpus": "16"}})
    for flags in ("--allow-cgroup-failure", "--unsafe-no-cgroups", "--dag x", "--cores 1"):
        bad_inv = {"max_steps": 16, "max_cpus": 16, "extra_flags": flags}
        assert drill.judge_evidence({**guest, "invocation": bad_inv}, host,
                                    {**shape, "invocation": bad_inv}), flags
    assert drill.judge_evidence({**guest, "controllers": [["cpu"]]}, host,
                                {**shape, "controllers": [["cpu"]]})
    assert drill.judge_evidence(guest, {**host, "teardown_at": float("inf")}, shape)
    assert drill.judge_evidence(guest, {**host, "canary_hashes": {"/host/ledger.canary": 123}}, shape)
    bad = _records(); bad[0]["skipped"] = [{"kind": "boxing"}]
    assert drill.judge_coverage(bad)
    # A boxing skip beside the delegated labels means the split wasn't boxed.
    bad = _records()
    skipped = bad[2]["skipped"]
    assert isinstance(skipped, list)
    bad[2]["skipped"] = [*skipped, {"label": "x", "kind": "boxing"}]
    assert drill.judge_coverage(bad)
    import os
    saved = {k: v for k, v in os.environ.items() if k.startswith("LIVE_SCOPE_")}
    for k in saved: del os.environ[k]
    try: assert drill.main(["guest"]) == 2
    finally: os.environ.update(saved)

def test_malformed_and_insane_evidence_refuses() -> None:
    bad = _records(); bad[0]["passed"] = 5
    assert drill.judge_coverage(bad)
    assert drill.judge_coverage(5)

def test_degenerate_scratch_roots_refuse_before_outputs(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    import os
    mp = monkeypatch
    base = {
        "LIVE_SCOPE_DRILL_RELEASED": "coordinator",
        "LIVE_SCOPE_DRILL_CANARIES": str(tmp_path / "canary"),
        "LIVE_SCOPE_DRILL_SIBLING": str(tmp_path / "sibling"),
        "LIVE_SCOPE_DRILL_COVERAGE": str(tmp_path / "coverage"),
        "LIVE_SCOPE_DRILL_EVIDENCE": str(tmp_path / "evidence.json"),
        "LIVE_SCOPE_DRILL_FINGERPRINT": "f",
        "GIT_CONFIG_NOSYSTEM": "1", "AGENTCTL_LAYOUT_AUTO_MIGRATE": "0",
    }
    scratch = ("GIT_CONFIG_GLOBAL", "AGENTCTL_REGISTRY", "PYTEST_DEBUG_TEMPROOT",
               "DAGRUN_NO_RESULT_FILE", "AGENT_UTILS_CASE_TIMING_DIR")
    for root in ("", "relative", "/"):
        for key in list(os.environ):
            if key.startswith(("LIVE_SCOPE_", "VALIDATE_", "BOX_", "DAGRUN_", "AGENT_UTILS_")):
                mp.delenv(key, raising=False)
        for key, value in base.items(): mp.setenv(key, value)
        for key in scratch: mp.setenv(key, str(tmp_path / key.lower()))
        if root: mp.setenv("LIVE_SCOPE_DRILL_SCRATCH_ROOT", root)
        assert drill.main(["guest"]) == 2
        assert not (tmp_path / "coverage").exists()
