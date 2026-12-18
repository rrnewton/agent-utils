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
    guest = {"fingerprint": "f", "canaries_visible": [], "sibling_visible": False,
             "lingering_unit": "u", "kernel": "k", "systemd": ["s"],
             "controllers": ["cpu"], "granted_cpus": 4}
    host = {"fingerprint": "f", "lingering_alive_after_teardown": False,
            "host_dbus_reachable": False, "host_ledger_reachable": False,
            "host_cpu_bound": "quota", "concurrent_attempt_seen": True}
    assert drill.judge_evidence(guest, host) is None
    for key, value in (("lingering_alive_after_teardown", True),
                       ("host_cpu_bound", None), ("concurrent_attempt_seen", False),
                       ("fingerprint", "other")):
        assert drill.judge_evidence(guest, {**host, key: value})
    bad = _records(); bad[0]["skipped"] = [{"kind": "boxing"}]
    assert drill.judge_coverage(bad)
    assert drill.main(["guest"]) == 2
