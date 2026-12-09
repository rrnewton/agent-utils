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
    # Record fleet-b as managed by fleet-a, in the well-formed edge
    # shape the count resolves from the readable records.
    import json as _json
    import os as _os

    registry = sessions.registry
    parent = _json.loads((registry / "agents" / "fleet-a" / "agent.json").read_text())
    child_path = registry / "agents" / "fleet-b" / "agent.json"
    child = _json.loads(child_path.read_text())
    child["managed_by"] = {
        "agent": "fleet-a", "token": parent["token"],
        "registry": _os.path.realpath(registry), "proof": "assigned",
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
    """#2950 agentctl-tab-ordering-policy: lead, liaison seat,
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
    _os.chmod(registry / "coordinator.json", 0o600)
    state = registry / "bridges" / "slack"
    (state / "requests").mkdir(parents=True)
    (state / "replies").mkdir()
    for directory in (state, state / "requests", state / "replies"):
        _os.chmod(directory, 0o700)
    (state / "bridge.json").write_text(_json.dumps({
        "version": 1,
        "config": {
            "subscription_plugin": "fixture",
            "channel_ids": ["spaces/example"],
            "allowed_senders": ["users/owner"],
            "agent_name": "liaison",
            "agent_label": "liaison",
            "outbound_enabled": False,
            "ack_reaction": None,
        },
    }))
    _os.chmod(state / "bridge.json", 0o600)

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


def _ordering_record(registry: Path, name: str) -> dict[str, object]:
    import json as _json

    return cast("dict[str, object]", _json.loads(
        (registry / "agents" / name / "agent.json").read_text()))


def _ordering_designate(registry: Path, name: str, *, schema: str = "agentctl-coordinator/v1",
                        token: str | None = None) -> None:
    import json as _json
    import os as _os

    (registry / "coordinator.json").write_text(_json.dumps({
        "schema": schema, "name": name,
        "token": token if token is not None else _ordering_record(registry, name)["token"],
        "set_at": 0,
    }))
    _os.chmod(registry / "coordinator.json", 0o600)


def _ordering_manage(registry: Path, child: str, parent: str) -> None:
    import json as _json
    import os as _os

    path = registry / "agents" / child / "agent.json"
    record = _ordering_record(registry, child)
    record["managed_by"] = {
        "agent": parent, "token": _ordering_record(registry, parent)["token"],
        "registry": _os.path.realpath(registry), "proof": "assigned",
    }
    path.write_text(_json.dumps(record))


def _ordering_bridge(state: Path, agent_name: str,
                     bindings: list[dict[str, object]]) -> None:
    """One private bridge state as the Rust inspection accepts it."""
    import json as _json
    import os as _os

    (state / "requests").mkdir(parents=True, exist_ok=True)
    (state / "replies").mkdir(exist_ok=True)
    for directory in (state, state / "requests", state / "replies"):
        _os.chmod(directory, 0o700)
    (state / "bridge.json").write_text(_json.dumps({
        "version": 1,
        "config": {
            "subscription_plugin": "fixture",
            "channel_ids": ["spaces/example"],
            "allowed_senders": ["users/owner"],
            "agent_name": agent_name,
            "agent_label": agent_name,
            "outbound_enabled": False,
            "ack_reaction": None,
        },
    }))
    _os.chmod(state / "bridge.json", 0o600)
    (state / "thread-bindings.json").write_text(_json.dumps({
        "schema": "agentctl-chat-bindings/v1", "bindings": bindings,
    }))


def _ordering_binding(thread: str, name: str, token: str) -> dict[str, object]:
    return {
        "channel_id": "c1", "thread_id": thread, "agent_name": name,
        "agent_token": token, "root_message_id": f"m-{thread}",
        "opened_at_millis": 1, "state": "active",
        "parent_notice_id": f"chat-bind-{thread}", "parent_notified": True,
    }


def _listed_names(sessions: Sessions) -> list[object]:
    return [row["name"] for row in sessions.list(no_probe=True)]


def test_loose_permission_bridge_does_not_order(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950: a bridge state the Rust inspection rejects (a loose
    state directory) neither marks its target lead nor pins its
    bindings, in either edition."""
    import os as _os

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "liaison", "pinned-one", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_designate(registry, "lead")
    state = registry / "bridges" / "slack"
    _ordering_bridge(state, "liaison", [
        _ordering_binding(
            "t1", "pinned-one", str(_ordering_record(registry, "pinned-one")["token"])),
    ])
    # The bridge seat outranks the designated lead at equal (zero)
    # report counts.
    assert _listed_names(sessions) == ["liaison", "lead", "pinned-one", "aardvark"]
    _os.chmod(state, 0o750)
    assert _listed_names(sessions) == ["lead", "aardvark", "liaison", "pinned-one"]
    _os.chmod(state, 0o700)
    _os.chmod(state / "bridge.json", 0o640)
    assert _listed_names(sessions) == ["lead", "aardvark", "liaison", "pinned-one"]


def test_invalid_designation_does_not_lead(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950: a designation the Rust schema validation rejects — a
    wrong schema, or a token no live record answers to — designates
    nobody, so the bridge liaison alone holds the lead class."""
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "liaison", "sub", "leaf", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_manage(registry, "sub", "lead")
    _ordering_manage(registry, "leaf", "sub")
    _ordering_bridge(registry / "bridges" / "slack", "liaison", [])
    _ordering_designate(registry, "lead")
    assert _listed_names(sessions) == ["lead", "liaison", "sub", "aardvark", "leaf"]
    _ordering_designate(registry, "lead", schema="agentctl-coordinator/v2")
    assert _listed_names(sessions) == ["liaison", "lead", "sub", "aardvark", "leaf"]
    _ordering_designate(registry, "lead", token="archived-generation-token")
    assert _listed_names(sessions) == ["liaison", "lead", "sub", "aardvark", "leaf"]


def test_cross_registry_bridge_does_not_mark_or_pin(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950: a bridge serving another registry, found through the
    index, cannot mark a same-named local agent lead or pin it; the
    same bridge counts once its index entry names this registry."""
    import hashlib
    import json as _json
    import os as _os

    index = tmp_path / "index"
    index.mkdir()
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "aardvark", "leaf", "aa-worker"])
    registry = tmp_path / "registry"
    _ordering_designate(registry, "lead")
    state = tmp_path / "other-state"
    _ordering_bridge(state, "aardvark", [
        _ordering_binding(
            "t1", "leaf", str(_ordering_record(registry, "leaf")["token"])),
    ])

    def register_index(serving: Path) -> None:
        canonical_state = _os.path.realpath(state)
        name = hashlib.sha256(canonical_state.encode()).hexdigest()[:16]
        (index / f"{name}.json").write_text(_json.dumps({
            "schema": "agentctl-chat-bridge-index/v1",
            "state": canonical_state,
            "registry": _os.path.realpath(serving),
            "updated_at_millis": 1,
        }))

    register_index(tmp_path / "other-registry")
    assert _listed_names(sessions) == ["lead", "aa-worker", "aardvark", "leaf"]
    register_index(registry)
    assert _listed_names(sessions) == ["aardvark", "lead", "leaf", "aa-worker"]


def test_reused_name_binding_does_not_pin(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950: an archived generation's binding does not pin the new
    agent that reused its name; only an empty-token binding resolves
    by name."""
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["lead", "reused", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_designate(registry, "lead")
    state = registry / "bridges" / "slack"
    _ordering_bridge(state, "lead", [
        _ordering_binding("t1", "reused", "archived-generation-token"),
    ])
    assert _listed_names(sessions) == ["lead", "aardvark", "reused"]
    _ordering_bridge(state, "lead", [_ordering_binding("t1", "reused", "")])
    assert _listed_names(sessions) == ["lead", "reused", "aardvark"]


def test_corrupt_record_orders_nobody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950: a record the Rust readable-records filter excludes (an
    invalid token) contributes no reports, so its manager ranks as a
    worker rather than a coordinator, and the children counts read
    the same readable records: the corrupt leaf counts for nobody."""
    import json as _json

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "sub", "leaf", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_manage(registry, "sub", "lead")
    _ordering_manage(registry, "leaf", "sub")
    _ordering_designate(registry, "lead")
    assert _listed_names(sessions) == ["lead", "sub", "aardvark", "leaf"]
    assert sessions._children_count("sub") == 1
    path = registry / "agents" / "leaf" / "agent.json"
    record = _ordering_record(registry, "leaf")
    record["token"] = "Bad Token!"
    path.write_text(_json.dumps(record))
    assert _listed_names(sessions) == ["lead", "aardvark", "leaf", "sub"]
    rows = {str(row["name"]): row for row in sessions.list(no_probe=True)}
    assert rows["lead"]["children_count"] == 1
    assert rows["sub"]["children_count"] == 0
    assert rows["leaf"]["children_count"] == 0
    assert sessions._children_count("sub") == 0
    assert sessions._children_counts() == {"lead": 1, "sub": 0, "aardvark": 0}


def _nested_v2_record(
    template: dict[str, object], name: str, token: str,
    extensions: dict[str, object],
) -> dict[str, object]:
    """A nested v2 row cloned from a flat template record, carrying
    `extensions` (where a nested row keeps its control edges)."""
    from agentctl.subagents import harness_arguments

    harness = str(template["harness"])
    model = cast("str | None", template.get("model"))
    resume = cast("str | None", template.get("resume"))
    return {
        "schema": "agentctl-session/v2",
        "name": name,
        "token": token,
        "created_at": template["created_at"],
        "lifecycle": template["lifecycle"],
        "launch": {
            "schema": "agentctl-launch/v1",
            "harness": harness,
            "cwd": template["cwd"],
            "adapter": "herdr",
            "mode": "interactive",
            "backend": "herdr",
            "model": model,
            "resume": resume,
            "profile": template.get("profile"),
            "argv": [harness, *harness_arguments(harness, model=model, resume=resume)],
            "environment_names": [],
            "runtime_home": None,
            "runtime_ownership": "owned",
            "executable": None,
        },
        "workspace_id": template.get("workspace_id"),
        "tab_id": f"w1:t-{name}",
        "pane_id": f"w1:p-{name}",
        "startup_warning": None,
        "effective_reasoning_effort": None,
        "resolved_model": None,
        "model_override": None,
        "args_override": None,
        "user_args": None,
        "masked_paths": [],
        "masked_paths_override": None,
        "error": None,
        "paused": False,
        "pane_reported_by_agentctl": False,
        "foreign_shell_identity": None,
        "runner_identity": None,
        "extensions": extensions,
        "session_agent": None,
        "session_value": None,
        "goal": None,
        "goal_delivery": None,
        "goal_session_id": None,
        "goal_command": None,
        "goal_messages": {},
        "goal_message_id": None,
        "custom_process_identity": None,
    }


def test_children_counts_read_extension_edges_and_skip_corrupt_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950 re-review: children counts resolve parents from the
    readable documents, so a nested row's extensions edge counts
    (as the Rust edition counts it) and a corrupt-token leaf
    reporting to the same manager does not."""
    import json as _json
    import os as _os

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "sub", "leaf", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_manage(registry, "sub", "lead")
    _ordering_manage(registry, "leaf", "sub")
    _ordering_designate(registry, "lead")
    sub_token = str(_ordering_record(registry, "sub")["token"])
    edge = {
        "agent": "sub", "token": sub_token,
        "registry": _os.path.realpath(registry), "proof": "assigned",
    }
    ext_directory = registry / "agents" / "ext-leaf"
    ext_directory.mkdir(mode=0o700)
    (ext_directory / "agent.json").write_text(_json.dumps(_nested_v2_record(
        _ordering_record(registry, "leaf"), "ext-leaf", "ext-leaf-generation",
        {"managed_by": edge})))
    _os.chmod(ext_directory / "agent.json", 0o600)
    corrupt = dict(_ordering_record(registry, "leaf"))
    corrupt.update({
        "name": "corrupt-leaf", "token": "Bad Token!",
        "pane_id": "w1:p-corrupt", "tab_id": "w1:t-corrupt",
        "managed_by": edge,
    })
    corrupt_directory = registry / "agents" / "corrupt-leaf"
    corrupt_directory.mkdir(mode=0o700)
    (corrupt_directory / "agent.json").write_text(_json.dumps(corrupt))
    _os.chmod(corrupt_directory / "agent.json", 0o600)

    rows = sessions.list(no_probe=True)
    assert [row["name"] for row in rows] == [
        "lead", "sub", "aardvark", "corrupt-leaf", "ext-leaf", "leaf",
    ]
    counts = {str(row["name"]): row["children_count"] for row in rows}
    assert counts == {
        "lead": 1, "sub": 2, "aardvark": 0,
        "corrupt-leaf": 0, "ext-leaf": 0, "leaf": 0,
    }
    assert sessions._children_count("sub") == 2
    assert sessions._children_count("corrupt-leaf") == 0


def test_order_parents_reject_malformed_edges(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950 re-review: parent resolution mirrors the Rust edge
    decode — a proof-less edge, an invalid named agent, and a
    numeric token resolve to no parent (with no token fallback),
    while a renamed parent still resolves by token and a nested
    row's extensions edge counts."""
    import os as _os

    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["lead"])
    registry = _os.path.realpath(tmp_path / "registry")

    def edge(**overrides: object) -> dict[str, object]:
        base: dict[str, object] = {
            "agent": "lead", "registry": registry,
            "token": "t-lead", "proof": "assigned",
        }
        base.update(overrides)
        return base

    def child(token: str, managed_by: object) -> dict[str, object]:
        return {"token": token, "managed_by": managed_by}

    proofless = edge()
    del proofless["proof"]
    documents: dict[str, dict[str, object]] = {
        "lead": {"token": "t-lead", "former_tokens": [123, "t-lead-old"]},
        "good": child("t1", edge()),
        "renamed": child("t2", edge(agent="old-lead", token="t-lead-old")),
        "ext-good": {"token": "t3", "extensions": {"managed_by": edge()}},
        "proofless": child("t4", proofless),
        "bad-name": child("t5", edge(agent="Bad Name")),
        "reserved-name": child("t6", edge(agent="agents")),
        "numeric-token": child("t7", edge(token=123)),
        "numeric-former": child("t8", edge(token="123")),
        "empty-token": child("t9", edge(token="")),
    }
    assert sessions._order_parents(documents) == {
        "good": "lead", "renamed": "lead", "ext-good": "lead",
    }
