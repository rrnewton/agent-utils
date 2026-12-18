from __future__ import annotations
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import live_scope_drill as drill  # noqa: E402

def _records() -> list[dict[str, object]]:
    records: list[dict[str, object]] = [{"tool": t, "verdict": "OK", "skipped": [], "node": "cross.dagrun.live-scope",
             "only_kind": "delegated-live-scope", "passed": sorted(labels)}
            for t, labels in drill.EXPECTED.items()]
    records += [{"tool": t, "verdict": "PARTIAL", "node": drill.SIBLINGS[t],
                 "skipped": [{"label": x, "kind": "delegated-live-scope"} for x in labels]}
                for t, labels in drill.EXPECTED.items()]
    return records

def test_green_cases_alone_do_not_unlock() -> None:
    assert drill.judge_coverage(_records()) is None
    guest: dict[str, object] = {
        "fingerprint": "f", "canaries_checked": ["/host/ledger.canary"],
        "canaries_visible": [], "sibling_checked": "/host/attempt-2",
        "sibling_visible": False, "lingering_unit": "u", "kernel": "k",
        "systemd": ["s"], "cgroup": "/sys/fs/cgroup/user.slice/job",
        "controllers": ["cpu", "memory"], "granted_cpus": 4, "online_cpus": 4}
    host: dict[str, object] = {
        "fingerprint": "f", "canaries": ["/host/ledger.canary"],
        "sibling": "/host/attempt-2", "lingering_unit": "u",
        "concurrent_attempt_seen": True, "lingering_active_before_teardown": True,
        "delegated_step_bus_reachable": False, "host_dbus_reachable": False,
        "host_ledger_reachable": False, "lingering_alive_after_teardown": False,
        "second_attempt_saw_first": False, "custody_checked": list(drill.CUSTODY),
        "survivors_after_teardown": [], "declared_cpus": 4,
        "host_cpu_bound": "quota", "guest_topology": {"vcpus": 4}}
    assert drill.judge_evidence(guest, host) is None
    # A missing field is an unrun check, never a falsy pass, on either side.
    for key in guest:
        assert drill.judge_evidence({k: v for k, v in guest.items() if k != key}, host), key
    for key in host:
        assert drill.judge_evidence(guest, {k: v for k, v in host.items() if k != key}), key
    for key, value in (("lingering_alive_after_teardown", True),
                       ("second_attempt_saw_first", True),
                       ("delegated_step_bus_reachable", True),
                       ("canaries", ["/other"]), ("lingering_unit", "other"),
                       ("survivors_after_teardown", ["holder"]),
                       ("custody_checked", list(drill.CUSTODY[:-1])),
                       ("declared_cpus", 8), ("fingerprint", "other")):
        assert drill.judge_evidence(guest, {**host, key: value}), key
    assert drill.judge_evidence({**guest, "online_cpus": 8}, host)
    bad = _records(); bad[0]["skipped"] = [{"kind": "boxing"}]
    assert drill.judge_coverage(bad)
    # A boxing skip beside the delegated labels means the split wasn't boxed.
    bad = _records()
    skipped = bad[2]["skipped"]
    assert isinstance(skipped, list)
    bad[2]["skipped"] = [*skipped, {"label": "x", "kind": "boxing"}]
    assert drill.judge_coverage(bad)
    assert drill.main(["guest"]) == 2
