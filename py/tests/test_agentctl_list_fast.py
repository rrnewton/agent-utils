"""Fleet listing bounds (#2573 agentctl-list-fast): parallel probes, a
per-agent deadline, the registry-only fast path, and one-pass children
counts. Every wait here is on a condition (a gate counter or an event);
no assertion reads a duration.
"""
from __future__ import annotations

import threading
from pathlib import Path
from typing import cast

import pytest

from agentctl.client import AgentPaneInfo, HerdrClient
from agentctl.sessions import Sessions
from .test_herdr_subagents import FakeManagedClient


def _fleet(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, names: list[str],
    *, native: bool = True,
) -> tuple[Sessions, FakeManagedClient, dict[str, str]]:
    """Adopt one codex agent per name on its own pane and session."""
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    fake = FakeManagedClient()
    fake.workspace = "w1"
    sessions = Sessions(cast(HerdrClient, fake), tmp_path / "registry")
    panes: dict[str, str] = {}
    for index, name in enumerate(names):
        fake.create_tab(workspace_id="w1", label=name, cwd=str(tmp_path))
        pane = fake.presentations[-1].pane_id
        fake.infos[pane] = AgentPaneInfo(
            pane, "w1", str(tmp_path), "codex", "idle",
            "codex" if native else None,
            f"native-session-{index}" if native else None)
        sessions.adopt(name, pane_id=pane, expected_workspace="subagents",
                       expected_cwd=str(tmp_path), harness="codex")
        panes[name] = pane
    return sessions, fake, panes


def test_no_probe_reads_the_registry_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a", "fleet-b"])
    panes_before, infos_before = fake.panes_calls, fake.pane_info_calls
    rows = sessions.list(no_probe=True)
    assert [row["name"] for row in rows] == ["fleet-a", "fleet-b"]
    assert all("lifecycle" in row for row in rows)
    assert all("agent_status" not in row for row in rows)
    assert all(row["probe"] == "skipped" for row in rows)
    assert all("launch_env_keys" in row for row in rows)
    assert all(row["children_count"] == 0 for row in rows)
    assert fake.panes_calls == panes_before, "the fast path listed panes"
    assert fake.pane_info_calls == infos_before, "the fast path probed a pane"


def test_list_probes_agents_in_parallel(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, fake, _panes = _fleet(
        tmp_path, monkeypatch, ["fleet-a", "fleet-b", "fleet-c", "fleet-d"])
    original = fake.pane_info
    condition = threading.Condition()
    state = {"in_flight": 0, "entered": 0, "max_in_flight": 0, "released": False}

    def gated(pane_id: str) -> AgentPaneInfo:
        with condition:
            state["in_flight"] += 1
            state["entered"] += 1
            state["max_in_flight"] = max(state["max_in_flight"], state["in_flight"])
            condition.notify_all()
            # Hold every probe until three are in flight at once; the
            # timed wait is only a safety release so a serial listing
            # fails the count below instead of hanging.
            condition.wait_for(
                lambda: state["entered"] >= 3 or state["released"],
                timeout=10)
            state["in_flight"] -= 1
        return original(pane_id)

    monkeypatch.setattr(fake, "pane_info", gated)
    try:
        rows = sessions.list()
    finally:
        with condition:
            state["released"] = True
            condition.notify_all()
    assert state["max_in_flight"] >= 3, f"probes overlapped {state['max_in_flight']} at once"
    assert len(rows) == 4
    assert all(row["probe_error"] is None for row in rows)


def test_list_reports_a_probe_past_its_deadline_as_timed_out(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """With the deadline already passed (timeout=0, as the Rust test
    uses Duration::ZERO), the probe makes no Herdr call and its row
    names the timeout. No duration is ever asserted."""
    sessions, fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a"])
    infos_before = fake.pane_info_calls
    rows = sessions.list(timeout=0)
    assert len(rows) == 1
    assert rows[0]["agent_status"] == "unknown"
    assert rows[0]["probe_error"] == "probe timed out after 0ms"
    assert rows[0]["probe_timed_out"] is True
    assert fake.pane_info_calls == infos_before, "a past-deadline probe called Herdr"


def test_list_converts_a_future_timeout_to_a_timeout_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A probe whose future raises the futures TimeoutError class (a
    distinct class before Python 3.11) becomes that agent's timeout
    row, never an exception out of list()."""
    import concurrent.futures

    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a", "fleet-b"])
    original_status = sessions.status

    def raising(name: str, **kwargs: object) -> dict[str, object]:
        if name == "fleet-a":
            raise concurrent.futures.TimeoutError()
        return original_status(name, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(sessions, "status", raising)
    rows = sessions.list()
    by_name = {str(row["name"]): row for row in rows}
    assert by_name["fleet-a"]["agent_status"] == "unknown"
    assert by_name["fleet-a"]["probe_error"] == "probe timed out after 15s"
    assert by_name["fleet-a"]["probe_timed_out"] is True
    assert by_name["fleet-b"]["probe_error"] is None


def test_list_keeps_a_late_answer_and_marks_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The probe's drift read waits on a condition until the test
    releases it after the (seconds-long) deadline has passed, so no
    stage ever has to beat a timer: however long the earlier stages
    take, the probe is still inside the read when its deadline
    passes, then finishes with a complete answer, kept and marked
    late. The release is sent only after the read has entered (which
    is after the probe started) plus a wait longer than the deadline,
    so the ordering is guaranteed, not timed."""
    import time as _time

    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a"])
    entered = threading.Event()
    release = threading.Event()

    def gated_drift(_record: object) -> None:
        entered.set()
        release.wait()
        return None

    monkeypatch.setattr(sessions, "_profile_drift", gated_drift)
    outcome: dict[str, object] = {}

    def run() -> None:
        outcome["rows"] = sessions.list(timeout=5)

    thread = threading.Thread(target=run)
    thread.start()
    try:
        assert entered.wait(timeout=30), "the probe never reached its drift read"
        _time.sleep(6)
    finally:
        release.set()
    thread.join()
    raw = outcome["rows"]
    assert isinstance(raw, list)
    rows = cast(list[dict[str, object]], raw)
    assert len(rows) == 1
    assert rows[0]["probe_late"] is True
    assert rows[0]["probe_error"] is None
    assert rows[0]["agent_status"] != "unknown"


def test_list_counts_children_in_one_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a", "fleet-b"])
    # Record fleet-b as managed by fleet-a, in the raw edge shape the
    # count reads from agent.json.
    import json as _json
    import os as _os

    registry = sessions.registry
    parent = _json.loads((registry / "agents" / "fleet-a" / "agent.json").read_text())
    child_path = registry / "agents" / "fleet-b" / "agent.json"
    child = _json.loads(child_path.read_text())
    child["managed_by"] = {
        "agent": "fleet-a", "token": parent["token"],
        "registry": _os.path.realpath(registry),
    }
    child_path.write_text(_json.dumps(child))

    def boom(_name: str) -> int:
        raise AssertionError("list re-read the registry per agent")

    monkeypatch.setattr(sessions, "_children_count", boom)
    rows = sessions.list()
    by_name = {str(row["name"]): row for row in rows}
    assert by_name["fleet-a"]["children_count"] == 1
    assert by_name["fleet-b"]["children_count"] == 0
    rows = sessions.list(no_probe=True)
    by_name = {str(row["name"]): row for row in rows}
    assert by_name["fleet-a"]["children_count"] == 1


def test_list_rows_match_across_worker_counts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["fleet-a", "fleet-b", "fleet-c"])
    # One worker against eight over the same fixture (parity with the
    # pre-change serial listing was measured against the base binary
    # on the synthetic registry, not in this test).
    assert sessions.list(workers=1) == sessions.list(workers=8)


def test_report_counts_are_cycle_safe_and_count_descendants_once() -> None:
    counts = Sessions._report_counts({"a": "b", "b": "a", "c": "a", "d": "deep", "e": "d"})
    assert counts["a"] == (2, 2)
    assert counts["b"] == (1, 2)
    assert counts["deep"] == (1, 2)


def test_list_orders_by_the_owner_policy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2948 agentctl-tab-ordering-policy: lead, liaison seat,
    subcoord by transitive count, thread-pinned worker, then workers
    by name; an ended binding does not pin."""
    import json as _json
    import os as _os

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    names = ["lead", "liaison", "sub", "leaf", "pinned-one", "ended-one", "aardvark"]
    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, names)
    registry = tmp_path / "registry"

    def document(name: str) -> dict[str, object]:
        return cast("dict[str, object]", _json.loads(
            (registry / "agents" / name / "agent.json").read_text()))

    def set_manager(child: str, parent: str) -> None:
        path = registry / "agents" / child / "agent.json"
        record = document(child)
        record["managed_by"] = {
            "agent": parent, "token": document(parent)["token"],
            "registry": _os.path.realpath(registry), "proof": "assigned",
        }
        path.write_text(_json.dumps(record))

    set_manager("sub", "lead")
    set_manager("leaf", "sub")
    (registry / "coordinator.json").write_text(_json.dumps({
        "schema": "agentctl-coordinator/v1", "name": "lead",
        "token": document("lead")["token"], "set_at": 0,
    }))
    state = registry / "bridges" / "slack"
    (state / "requests").mkdir(parents=True)
    (state / "replies").mkdir()
    (state / "bridge.json").write_text(_json.dumps({
        "version": 1,
        "config": {
            "subscription_plugin": "fixture",
            "channel_ids": ["spaces/example"],
            "allowed_senders": ["users/owner"],
            "agent_name": "liaison",
            "agent_label": "liaison",
            "outbound_enabled": False,
        },
    }))

    def binding(thread: str, name: str, state_name: str) -> dict[str, object]:
        return {
            "channel_id": "c1", "thread_id": thread, "agent_name": name,
            "agent_token": document(name)["token"], "root_message_id": f"m-{thread}",
            "opened_at_millis": 1, "state": state_name,
            "parent_notice_id": f"chat-bind-{thread}", "parent_notified": True,
        }

    (state / "thread-bindings.json").write_text(_json.dumps({
        "schema": "agentctl-chat-bindings/v1",
        "bindings": [
            binding("t1", "pinned-one", "active"),
            binding("t2", "ended-one", "ended"),
        ],
    }))

    rows = sessions.list(no_probe=True)
    assert [row["name"] for row in rows] == [
        "lead", "liaison", "sub", "pinned-one", "aardvark", "ended-one", "leaf",
    ]
