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
    _ordering_grant(registry, "fleet-a", root="fleet-a")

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
    _ordering_grant(registry, "sub")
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


def _ordering_grant(registry: Path, name: str, root: str = "lead") -> None:
    """A current manager grant: these fixtures mean real managers, and
    an assigned edge alone creates no authority any more. A nested
    row keeps the role in its extensions, where its fields live."""
    import json as _json
    import os as _os

    path = registry / "agents" / name / "agent.json"
    record = _ordering_record(registry, name)
    root_token = str(_ordering_record(registry, root)["token"]) if root != name else str(record["token"])
    role = {
        "schema": "agentctl-manager-role/v1", "state": "granted",
        "grant_id": "0123456789abcdef0123456789abcdef",
        "root": {"name": root, "registry": _os.path.realpath(registry),
                 "token": root_token},
        "changed_at": 1.0,
        "proof": {"kind": "designated-coordinator", "agent": root,
                  "token": root_token},
        "charter_attempt": 1,
    }
    if str(record.get("schema", "")).startswith("agentctl-session/"):
        extensions = record.setdefault("extensions", {})
        assert isinstance(extensions, dict)
        extensions["manager_role"] = role
    else:
        record["manager_role"] = role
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
    # The role-effective tree hangs every parentless lane under the
    # designated lead, so its transitive count outranks the bridge
    # seat; the liaison still holds the lead class and the binding pins.
    assert _listed_names(sessions) == ["lead", "liaison", "pinned-one", "aardvark"]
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
    _ordering_grant(registry, "sub")
    _ordering_bridge(registry / "bridges" / "slack", "liaison", [])
    _ordering_designate(registry, "lead")
    assert _listed_names(sessions) == ["lead", "liaison", "sub", "aardvark", "leaf"]
    # With nobody designated the granted sub is the only coordinator:
    # its edge to the lead authorizes nothing, since the lead holds
    # no grant of its own.
    _ordering_designate(registry, "lead", schema="agentctl-coordinator/v2")
    assert _listed_names(sessions) == ["liaison", "sub", "aardvark", "lead", "leaf"]
    _ordering_designate(registry, "lead", token="archived-generation-token")
    assert _listed_names(sessions) == ["liaison", "sub", "aardvark", "lead", "leaf"]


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
    index.mkdir(mode=0o700)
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
        (index / f"{name}.json").chmod(0o600)

    register_index(tmp_path / "other-registry")
    assert _listed_names(sessions) == ["lead", "aa-worker", "aardvark", "leaf"]
    register_index(registry)
    # The bridge now marks aardvark lead and pins leaf; the designated
    # lead's transitive count (every parentless lane hangs under it)
    # still outranks the bridge seat.
    assert _listed_names(sessions) == ["lead", "aardvark", "leaf", "aa-worker"]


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
    _ordering_grant(registry, "sub")
    _ordering_designate(registry, "lead")
    assert _listed_names(sessions) == ["lead", "sub", "aardvark", "leaf"]
    assert sessions._children_count("sub") == 1
    path = registry / "agents" / "leaf" / "agent.json"
    record = _ordering_record(registry, "leaf")
    record["token"] = "Bad Token!"
    path.write_text(_json.dumps(record))
    assert _listed_names(sessions) == ["lead", "aardvark", "leaf", "sub"]
    rows = {str(row["name"]): row for row in sessions.list(no_probe=True)}
    # The corrupt leaf counts for nobody; aardvark hangs under the
    # root beside the sub, as the role-effective tree places it.
    assert rows["lead"]["children_count"] == 2
    assert rows["sub"]["children_count"] == 0
    assert rows["leaf"]["children_count"] == 0
    assert sessions._children_count("sub") == 0
    assert sessions._children_counts() == {"lead": 2, "sub": 0, "aardvark": 0}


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
    _ordering_grant(registry, "sub")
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
        "lead": 2, "sub": 2, "aardvark": 0,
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
    row's extensions edge counts. Round 3: the field source is the
    record kind's — a flat record's edge or former tokens sitting
    only in `extensions` count for nobody, a nested row's edge or
    former tokens sitting only at the top level count for nobody
    (and a malformed top-level `managed_by` does not shadow a valid
    extensions edge), a child naming a nested parent's
    `extensions.former_tokens` entry counts, an edge registry
    spelled with `..`, through a symlink, relatively, or with a
    NUL byte resolves to no parent, and a trailing-slash spelling
    of the canonical registry still does."""
    import os as _os

    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["lead"])
    registry = _os.path.realpath(tmp_path / "registry")
    _os.symlink(registry, tmp_path / "registry-link")

    def edge(**overrides: object) -> dict[str, object]:
        base: dict[str, object] = {
            "agent": "lead", "registry": registry,
            "token": "t-lead", "proof": "assigned",
        }
        base.update(overrides)
        return base

    def child(token: str, managed_by: object) -> dict[str, object]:
        return {"schema": 1, "token": token, "managed_by": managed_by}

    nested = "agentctl-session/v2"
    proofless = edge()
    del proofless["proof"]
    documents: dict[str, dict[str, object]] = {
        "lead": {"schema": 1, "token": "t-lead",
                 "former_tokens": [123, "t-lead-old"]},
        "nested-parent": {
            "schema": nested, "token": "t-nested-parent",
            "extensions": {"former_tokens": ["t-nested-parent-old"]},
        },
        "flat-parent": {
            "schema": 1, "token": "t-flat-parent",
            "extensions": {"former_tokens": ["t-flat-parent-old"]},
        },
        "good": child("t1", edge()),
        "renamed": child("t2", edge(agent="old-lead", token="t-lead-old")),
        "ext-good": {"schema": nested, "token": "t3",
                     "extensions": {"managed_by": edge()}},
        "flat-ext-only": {"schema": 1, "token": "t10",
                          "extensions": {"managed_by": edge()}},
        "nested-top-only": {"schema": nested, "token": "t11",
                            "managed_by": edge(), "extensions": {}},
        "nested-shadowed": {"schema": nested, "token": "t12",
                            "managed_by": "not-an-edge",
                            "extensions": {"managed_by": edge()}},
        "nested-former-child": child(
            "t13", edge(agent="nested-parent", token="t-nested-parent-old")),
        "flat-former-child": child(
            "t14", edge(agent="flat-parent", token="t-flat-parent-old")),
        "dotdot-spelling": child(
            "t15", edge(registry=f"{registry}/agents/..")),
        "symlink-spelling": child(
            "t18", edge(registry=str(tmp_path / "registry-link"))),
        "relative-spelling": child("t19", edge(registry="registry")),
        "nul-registry": child("t16", edge(registry="x\u0000y")),
        "slash-spelling": child("t17", edge(registry=f"{registry}/")),
        "proofless": child("t4", proofless),
        "bad-name": child("t5", edge(agent="Bad Name")),
        "reserved-name": child("t6", edge(agent="agents")),
        "numeric-token": child("t7", edge(token=123)),
        "numeric-former": child("t8", edge(token="123")),
        "empty-token": child("t9", edge(token="")),
    }
    assert sessions._order_parents(documents) == {
        "good": "lead", "renamed": "lead", "ext-good": "lead",
        "nested-shadowed": "lead", "slash-spelling": "lead",
        "nested-former-child": "nested-parent",
    }


def test_record_field_source_is_the_record_kinds() -> None:
    """#2950 round 3: `_record_field` feeds edges, former tokens,
    and the liaison role from where the record kind keeps them — a
    flat record's top level, a nested row's extensions — never the
    other place, so a flat `extensions.role` marks no liaison and a
    nested top-level `role` marks none either."""
    flat: dict[str, object] = {
        "schema": 1, "role": "worker", "former_tokens": ["t-old"],
        "extensions": {"role": "liaison", "former_tokens": ["t-ext-old"]},
    }
    nested: dict[str, object] = {
        "schema": "agentctl-session/v3", "role": "liaison",
        "former_tokens": ["t-top-old"], "token": "t-nested",
        "extensions": {"role": "worker", "former_tokens": ["t-ext-old"]},
    }
    assert Sessions._record_field(flat, "role") == "worker"
    assert Sessions._record_field(nested, "role") == "worker"
    flat_ext_only: dict[str, object] = {
        "schema": 1, "extensions": {"role": "liaison"},
    }
    assert Sessions._record_field(flat_ext_only, "role") is None
    assert Sessions._record_tokens(flat) == {"t-old"}
    assert Sessions._record_tokens(nested) == {"t-nested", "t-ext-old"}


def test_field_source_cases_order_nobody_in_a_registry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950 round 3, on real records: a flat leaf whose edge sits
    only in `extensions` and a nested leaf whose edge sits only at
    the top level report to nobody; a nested leaf whose malformed
    top-level `managed_by` shadows nothing counts its extensions
    edge; a child naming a nested parent's extensions former token
    makes that parent a coordinator; a NUL-byte edge registry and a
    `..` spelling resolve to no parent and never crash `list`."""
    import json as _json
    import os as _os

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "sub", "leaf", "aardvark"])
    registry = tmp_path / "registry"
    registry_text = _os.path.realpath(registry)
    _ordering_manage(registry, "sub", "lead")
    _ordering_manage(registry, "leaf", "sub")
    _ordering_grant(registry, "sub")
    _ordering_designate(registry, "lead")
    sub_token = str(_ordering_record(registry, "sub")["token"])
    edge = {
        "agent": "sub", "token": sub_token,
        "registry": registry_text, "proof": "assigned",
    }

    def write_agent(name: str, document: dict[str, object]) -> None:
        directory = registry / "agents" / name
        directory.mkdir(mode=0o700)
        (directory / "agent.json").write_text(_json.dumps(document))
        _os.chmod(directory / "agent.json", 0o600)

    def flat_clone(name: str, extra: dict[str, object]) -> dict[str, object]:
        document = dict(_ordering_record(registry, "leaf"))
        document.update({
            "name": name, "token": f"{name}-generation",
            "pane_id": f"w1:p-{name}", "tab_id": f"w1:t-{name}",
        })
        document.pop("managed_by", None)
        document.update(extra)
        return document

    write_agent("flat-ext-leaf", flat_clone(
        "flat-ext-leaf", {"extensions": {"managed_by": edge}}))
    template = _ordering_record(registry, "leaf")
    nested_top = _nested_v2_record(template, "nested-top-leaf",
                                    "nested-top-generation", {})
    nested_top["managed_by"] = edge
    write_agent("nested-top-leaf", nested_top)
    nested_shadow = _nested_v2_record(
        template, "nested-shadow-leaf", "nested-shadow-generation",
        {"managed_by": edge})
    nested_shadow["managed_by"] = "not-an-edge"
    write_agent("nested-shadow-leaf", nested_shadow)
    write_agent("nested-parent", _nested_v2_record(
        template, "nested-parent", "nested-parent-generation",
        {"former_tokens": ["nested-parent-old-generation"]}))
    write_agent("former-child", flat_clone("former-child", {
        "managed_by": {
            "agent": "nested-parent",
            "token": "nested-parent-old-generation",
            "registry": registry_text, "proof": "assigned",
        },
    }))
    write_agent("nul-leaf", flat_clone("nul-leaf", {
        "managed_by": {**edge, "registry": "x\u0000y"},
    }))
    write_agent("dotdot-leaf", flat_clone("dotdot-leaf", {
        "managed_by": {**edge, "registry": f"{registry_text}/agents/.."},
    }))
    _ordering_grant(registry, "nested-parent")

    rows = sessions.list(no_probe=True)
    counts = {str(row["name"]): row["children_count"] for row in rows}
    # Seven lanes hang under the root: the sub and the nested parent
    # beside every lane whose edge resolved to nobody.
    assert counts["lead"] == 7
    assert counts["sub"] == 2, counts
    assert counts["nested-parent"] == 1, counts
    for name in ("flat-ext-leaf", "nested-top-leaf", "nul-leaf",
                 "dotdot-leaf", "former-child"):
        assert counts[name] == 0, counts
    assert _listed_names(sessions) == [
        "lead", "sub", "nested-parent", "aardvark", "dotdot-leaf",
        "flat-ext-leaf", "former-child", "leaf", "nested-shadow-leaf",
        "nested-top-leaf", "nul-leaf",
    ]


def test_designation_corners_designate_nobody(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950 round 3: a designation naming a reserved registry name
    (`agents`) with a real agent's token, one with an empty token
    (even when a record's former tokens carry an empty string), and
    one with a non-finite `set_at` (`1e999`, and an integer beyond
    the f64 range) each designate nobody,
    as the Rust edition's designation read answers them; the bridge
    liaison alone holds the lead class in each case."""
    import json as _json
    import os as _os

    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    sessions, _fake, _panes = _fleet(
        tmp_path, monkeypatch, ["lead", "liaison", "sub", "leaf", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_manage(registry, "sub", "lead")
    _ordering_manage(registry, "leaf", "sub")
    _ordering_grant(registry, "sub")
    _ordering_bridge(registry / "bridges" / "slack", "liaison", [])
    nobody = ["liaison", "sub", "aardvark", "lead", "leaf"]
    lead_token = str(_ordering_record(registry, "lead")["token"])

    _ordering_designate(registry, "agents", token=lead_token)
    assert _listed_names(sessions) == nobody

    path = registry / "agents" / "lead" / "agent.json"
    record = _ordering_record(registry, "lead")
    record["former_tokens"] = [""]
    path.write_text(_json.dumps(record))
    _ordering_designate(registry, "lead", token="")
    assert _listed_names(sessions) == nobody

    (registry / "coordinator.json").write_text(
        '{"schema": "agentctl-coordinator/v1", "name": "lead", '
        f'"token": {_json.dumps(lead_token)}, "set_at": 1e999}}')
    _os.chmod(registry / "coordinator.json", 0o600)
    assert _listed_names(sessions) == nobody

    (registry / "coordinator.json").write_text(
        '{"schema": "agentctl-coordinator/v1", "name": "lead", '
        f'"token": {_json.dumps(lead_token)}, '
        f'"set_at": 1{"0" * 400}}}')
    _os.chmod(registry / "coordinator.json", 0o600)
    assert _listed_names(sessions) == nobody

    _ordering_designate(registry, "lead")
    assert _listed_names(sessions) == [
        "lead", "liaison", "sub", "aardvark", "leaf"]


def test_bridge_candidates_skip_nul_index_entries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2950 round 3: a bridge-index entry whose state or registry
    carries a NUL byte is skipped, never a crash out of `list`;
    the same bridge counts once its entry names this registry."""
    import json as _json
    import os as _os

    index = tmp_path / "index"
    index.mkdir(mode=0o700)
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    sessions, _fake, _panes = _fleet(tmp_path, monkeypatch, ["lead", "aardvark"])
    registry = tmp_path / "registry"
    _ordering_designate(registry, "lead")
    state = tmp_path / "bridge-state"
    _ordering_bridge(state, "aardvark", [])

    def write_index(name: str, state_value: str, registry_value: str) -> None:
        (index / f"{name}.json").write_text(_json.dumps({
            "schema": "agentctl-chat-bridge-index/v1",
            "state": state_value, "registry": registry_value,
            "updated_at_millis": 1,
        }))
        (index / f"{name}.json").chmod(0o600)

    write_index("nul-state", "x\u0000y", _os.path.realpath(registry))
    write_index("nul-registry", _os.path.realpath(state), "x\u0000y")
    assert sessions._bridge_candidates() == []
    assert _listed_names(sessions) == ["lead", "aardvark"]
    write_index("nul-registry", _os.path.realpath(state),
                _os.path.realpath(registry))
    # The bridge counts now; the order alone can't say so, because the
    # designated lead's transitive count outranks its seat either way.
    assert sessions._bridge_candidates() != []
    assert _listed_names(sessions) == ["lead", "aardvark"]


def _discovery_sessions(registry: Path) -> Sessions:
    registry.mkdir(parents=True, exist_ok=True)
    return Sessions(cast(HerdrClient, FakeManagedClient()), registry)


def _put_index(index: Path, name: str, raw: bytes) -> Path:
    import os as _os

    index.mkdir(mode=0o700, exist_ok=True)
    _os.chmod(index, 0o700)
    path = index / name
    path.write_bytes(raw)
    path.chmod(0o600)
    return path


def _entry_bytes(state: object, registry: object, updated: object = 1) -> bytes:
    import json as _json

    return _json.dumps({
        "schema": "agentctl-chat-bridge-index/v1", "state": state,
        "registry": registry, "updated_at_millis": updated}).encode()


def test_damaged_bridge_discovery_is_unchecked_never_raised(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3049 chat-lookup-state-failures: the Rust fixtures in this
    edition — sealed directories do not raise, and damaged entries
    are named unchecked for every registry."""
    import os as _os

    # Sealed bridges/ over a valid bridge, then a file and links.
    for label in ("sealed", "file", "dangling", "linked"):
        root = tmp_path / label
        registry, index = root / "registry", root / "index"
        sessions = _discovery_sessions(registry)
        monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
        bridges = registry / "bridges"
        if label == "sealed":
            _ordering_bridge(bridges / "slack", "lead", [])
            bridges.chmod(0o000)
        elif label == "file":
            bridges.write_text("x")
        elif label == "dangling":
            bridges.symlink_to(root / "gone")
        else:
            (root / "elsewhere").mkdir(parents=True)
            bridges.symlink_to(root / "elsewhere", target_is_directory=True)
        assert sessions._bridge_discovery() == ([], [bridges]), label
        if label == "sealed":
            bridges.chmod(0o700)
    # A sealed index, then every damaged entry shape at once.
    registry, index = tmp_path / "entries" / "registry", tmp_path / "entries" / "index"
    sessions = _discovery_sessions(registry)
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    index.mkdir(mode=0o700, parents=True)
    index.chmod(0o000)
    assert sessions._bridge_discovery() == ([], [index])
    index.chmod(0o700)
    state = tmp_path / "entries" / "state"
    _ordering_bridge(state, "lead", [])
    valid = _entry_bytes(str(state), str(registry))
    paths = [
        _put_index(index, "a.json", b"{"),
        _put_index(index, "b.json", _entry_bytes("relative", str(registry))),
        _put_index(index, "c.json", _entry_bytes(str(state), str(registry), 2**65)),
        _put_index(index, "d.json", valid + b" GARBAGE"),
        _put_index(index, "e.json", valid + b" " * (16384 - len(valid)) + b"GARBAGE"),
        _put_index(index, "f.json", b'{"schema":"x/v1","state":"/s",'
                   b'"registry":"/r","updated_at_millis":1}'),
    ]
    public = _put_index(index, "g.json", valid)
    public.chmod(0o644)
    paths.append(public)
    _os.mkfifo(index / "h.json", 0o600)
    paths.append(index / "h.json")
    (index / "i.json").symlink_to(paths[0])
    paths.append(index / "i.json")
    found, unchecked = sessions._bridge_discovery()
    assert found == []
    assert all(path in unchecked for path in paths), unchecked


def test_bridge_index_entry_json_is_one_strict_cross_edition_contract(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3049: the same fixtures as the Rust edition. Unknown fields
    stand for a newer build, but neither edition may prove an entry
    the other calls unchecked: duplicate keys at any depth (an
    escaped spelling included), non-standard or out-of-range numbers,
    a lone surrogate, nesting past serde's limit, and a time that is
    no u64 are all one refusal."""
    registry, index = tmp_path / "registry", tmp_path / "index"
    sessions = _discovery_sessions(registry)
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    state = tmp_path / "state"
    _ordering_bridge(state, "lead", [])
    valid = _entry_bytes(str(state), str(registry))

    def with_extra(extra: bytes) -> bytes:
        return valid[:-1] + b"," + extra + b"}"

    accepted = [
        ("unknown", with_extra(b'"x":{"y":[1,2.5,true,null]}')),
        ("past-u64-unknown", with_extra(b'"x":36893488147419103232')),
        ("minus-zero-unknown", with_extra(b'"x":-0')),
        ("deepest", with_extra(b'"x":' + b"[" * 126 + b"1" + b"]" * 126)),
    ]
    for label, raw in accepted:
        path = _put_index(index, f"ok-{label}.json", raw)
        assert Sessions._bridge_index_entry(path) is not None, label
        path.unlink()
    damaged = [
        ("duplicate-unknown", with_extra(b'"x":1,"x":2')),
        ("duplicate-escaped", with_extra(rb'"x":1,"\u0078":2')),
        ("duplicate-nested", with_extra(b'"x":{"y":1,"y":2}')),
        ("duplicate-known", with_extra(b'"state":"/other"')),
        ("nan", with_extra(b'"x":NaN')),
        ("infinity", with_extra(b'"x":Infinity')),
        ("minus-infinity", with_extra(b'"x":-Infinity')),
        ("surrogate-value", with_extra(rb'"x":"\ud800"')),
        ("surrogate-key", with_extra(rb'"\ud800":1')),
        ("out-of-range", with_extra(b'"x":1e999')),
        ("huge-integer", with_extra(b'"x":1' + b"0" * 400)),
        ("too-deep", with_extra(b'"x":' + b"[" * 127 + b"1" + b"]" * 127)),
        ("minus-zero-time",
         valid.replace(b'"updated_at_millis": 1', b'"updated_at_millis": -0')),
        ("float-time",
         valid.replace(b'"updated_at_millis": 1', b'"updated_at_millis": 1.0')),
    ]
    paths = []
    for label, raw in damaged:
        assert raw != valid, label
        path = _put_index(index, f"{label}.json", raw)
        assert Sessions._bridge_index_entry(path) is None, label
        paths.append(path)
    found, unchecked = sessions._bridge_discovery()
    assert found == []
    assert all(path in unchecked for path in paths), unchecked


def test_bridge_discovery_caps_conflicts_and_physical_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3049: temporary flood is noise, JSON and bridges floods name
    their truncation, conflicts choose nobody, and link spellings of
    one state or one gone state are one thing."""
    import os as _os
    import shutil

    registry, index = tmp_path / "registry", tmp_path / "index"
    sessions = _discovery_sessions(registry)
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    index.mkdir(mode=0o700)
    for number in range(600):
        (index / f".t{number}.tmp").write_text("x")
    state = tmp_path / "state"
    _ordering_bridge(state, "lead", [])
    _put_index(index, "zzzz.json", _entry_bytes(str(state), str(registry)))
    found, unchecked = sessions._bridge_discovery()
    assert len(found) == 1 and unchecked == []
    for number in range(300):
        _put_index(index, f"a{number:04}.json", b"{")
    found, unchecked = sessions._bridge_discovery()
    assert found == [] and index in unchecked
    shutil.rmtree(index)
    for number in range(300):
        (registry / "bridges" / f"a{number:04}").mkdir(parents=True)
    found, unchecked = sessions._bridge_discovery()
    assert registry / "bridges" in unchecked and len(unchecked) == 257
    shutil.rmtree(registry / "bridges")
    # Duplicate and placement conflicts, then one bridge by link spellings.
    other = tmp_path / "other"
    other.mkdir()
    _put_index(index, "000.json", _entry_bytes(str(state), str(other)))
    _put_index(index, "zzz.json", _entry_bytes(str(state), str(registry)))
    assert sessions._bridge_discovery() == ([], [state])
    shutil.rmtree(index)
    (registry / "bridges").mkdir()
    (registry / "bridges" / "slack").symlink_to(state, target_is_directory=True)
    _put_index(index, "a.json", _entry_bytes(str(state), str(other)))
    found, unchecked = sessions._bridge_discovery()
    assert found == [] and len(unchecked) == 1
    shutil.rmtree(index)
    alias, registry_alias = tmp_path / "alias", tmp_path / "registry-alias"
    alias.symlink_to(state, target_is_directory=True)
    registry_alias.symlink_to(registry, target_is_directory=True)
    _put_index(index, "a.json", _entry_bytes(str(alias), str(registry_alias)))
    found, unchecked = sessions._bridge_discovery()
    assert len(found) == 1 and unchecked == []
    # Hard links are the identity seam a bind mount exercises; every
    # spelling of one gone state is one unchecked path.
    (tmp_path / "one").write_text("x")
    _os.link(tmp_path / "one", tmp_path / "two")
    assert Sessions._bridge_path_key(tmp_path / "one") \
        == Sessions._bridge_path_key(tmp_path / "two")
    shutil.rmtree(index)
    shutil.rmtree(registry / "bridges")
    (registry / "bridges").mkdir()
    for name in ("a", "b"):
        (registry / "bridges" / name).symlink_to(tmp_path / "gone")
    _put_index(index, "a.json", _entry_bytes(str(tmp_path / "gone"), str(registry)))
    found, unchecked = sessions._bridge_discovery()
    assert found == [] and len(unchecked) == 1
