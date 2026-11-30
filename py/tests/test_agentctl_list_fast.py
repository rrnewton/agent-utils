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


def test_list_reports_a_blocked_probe_as_timed_out(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Session-less records resolve by pane alone, so blocking one pane
    # stalls only its own agent's probe; a session resolve would scan
    # (and stall on) every pane.
    sessions, fake, panes = _fleet(
        tmp_path, monkeypatch, ["fleet-a", "fleet-b"], native=False)
    original = fake.pane_info
    entered = threading.Event()
    release = threading.Event()
    slow_pane = panes["fleet-a"]

    def blocking(pane_id: str) -> AgentPaneInfo:
        if pane_id == slow_pane:
            entered.set()
            # Released only after the listing has reported the timeout,
            # so the outcome never depends on a duration.
            release.wait()
        return original(pane_id)

    monkeypatch.setattr(fake, "pane_info", blocking)
    try:
        rows = sessions.list(timeout=0.2)
    finally:
        release.set()
    by_name = {str(row["name"]): row for row in rows}
    assert entered.is_set()
    assert by_name["fleet-a"]["agent_status"] == "unknown"
    assert by_name["fleet-a"]["probe_error"] == "probe timed out after 200ms"
    assert by_name["fleet-b"]["probe_error"] is None


def test_list_counts_children_in_one_pass(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["fleet-a", "fleet-b"])

    def boom(_name: str) -> int:
        raise AssertionError("list re-read the registry per agent")

    monkeypatch.setattr(sessions, "_children_count", boom)
    rows = sessions.list()
    assert all(row["children_count"] == 0 for row in rows)
    rows = sessions.list(no_probe=True)
    assert all(row["children_count"] == 0 for row in rows)


def test_list_rows_match_serial_rows(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["fleet-a", "fleet-b", "fleet-c"])
    assert sessions.list(workers=1) == sessions.list(workers=8)
