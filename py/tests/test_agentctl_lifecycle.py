"""Regression cases for queue transitions and generation-owned terminal lifecycle."""
from __future__ import annotations

import errno
import fcntl
import json
import os
import shlex
import stat
import subprocess
import threading
import time
from collections.abc import Callable, Iterator, Sequence
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from typing import Literal, cast

import pytest

from agentctl import agent, cli, legacy_cli
import agentctl.subagents as subagents_module
from agentctl.client import AgentPaneInfo, CustomProcessIdentity, HerdrClient, Pane, PaneShellProof
from agentctl.errors import AgentDeliveryError, HerdrUnavailable
from agentctl.sessions import Sessions
from agentctl.subagents import AgentRecord, ManagedAgents, token_marker
from .test_agentctl_adopt import prepare_legacy_dead, setup_foreign
from .test_agentctl_sessions import (
    _EdenLayout, _eden_layout, _eden_payload, _fake_wrkslots, _host_alias, _muse_slot_fake,
)
from .test_herdr_subagents import FakeManagedClient, oriented, setup


def test_send_queue_only_persists_pending_without_typing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="first task")
    submitted_before = list(fake.submitted)
    result = manager.queue_only("worker", "queued for later", message_id="queue-only-1")
    assert result.outcome == "pending"
    assert result.message_id == "queue-only-1"
    assert result.pending == ("queue-only-1",)
    assert fake.submitted == submitted_before
    queue = Path(manager._queue("worker"))
    assert (queue / "inbox" / "queue-only-1.json").is_file()
    # A same-id queue-only resend answers the pending prompt's definite
    # state and queues nothing new (#2874).
    resent = manager.queue_only("worker", "queued for later", message_id="queue-only-1")
    assert resent.outcome == "pending"
    assert resent.pending == ("queue-only-1",)
    assert len(list((queue / "inbox").glob("*.json"))) == 1
    assert fake.submitted == submitted_before
    # A drain pass types the parked prompt (#804): the watcher's interval does
    # exactly this, so nothing waits for another send.
    drained = manager.drain("worker", ready_timeout=0, deliver_while_working=True)
    assert drained.outcome == "delivered"
    assert drained.delivered == ("queue-only-1",)
    assert manager.queue_only("worker", "second", message_id="queue-only-2").pending == ("queue-only-2",)


def test_supersede_key_replaces_the_pending_copy_and_only_the_newest_is_typed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1156 queue-supersede-key: a newer queued prompt with the same key sets
    # aside the older undelivered one, which is never typed but kept in
    # cancelled/ marked superseded; unkeyed neighbours are untouched.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="first task")
    submitted_before = list(fake.submitted)
    first = manager.queue_only(
        "worker", "notice v1", message_id="notice-1", supersede_key="notice:worker",
    )
    assert first.superseded == ()
    manager.queue_only("worker", "unrelated", message_id="plain-1")
    second = manager.queue_only(
        "worker", "notice v2", message_id="notice-2", supersede_key="notice:worker",
    )
    assert second.superseded == ("notice-1",)
    queue = Path(manager._queue("worker"))
    assert not (queue / "inbox" / "notice-1.json").exists()
    replaced = json.loads((queue / "cancelled" / "notice-1.json").read_text(encoding="utf-8"))
    assert replaced["cancel_reason"] == "superseded"
    assert replaced["superseded_by"] == "notice-2"
    assert replaced["delivery_state"] == "cancelled"
    drained = manager.drain("worker", ready_timeout=0, deliver_while_working=True)
    assert drained.outcome == "delivered"
    assert set(drained.delivered) == {"notice-2", "plain-1"}
    assert fake.submitted[len(submitted_before):] != []
    typed = "\n".join(fake.submitted[len(submitted_before):])
    assert "notice v2" in typed
    assert "notice v1" not in typed
    # A malformed key is refused before anything is queued.
    with pytest.raises(AgentDeliveryError):
        manager.queue_only("worker", "bad", supersede_key="with\nnewline")


def test_start_holds_its_generation_lock_through_brief_and_returned_status(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    original_info = fake.pane_info

    def info(pane: str) -> AgentPaneInfo:
        descriptor = os.open(tmp_path / "registry/locks/worker.lock", os.O_RDONLY)
        try:
            with pytest.raises(BlockingIOError):
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
        return original_info(pane)

    monkeypatch.setattr(fake, "pane_info", info)
    result = manager.start("worker", cwd=str(tmp_path), brief="this generation's task")
    assert result["lifecycle"] == "running"
    assert fake.submitted == [oriented("worker", "this generation's task")]


def test_start_holds_registry_identity_lock_through_native_session_commit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    original_start = fake.start_agent

    def start_agent(
        name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
    ) -> None:
        descriptor = os.open(tmp_path / "registry/.identity.lock", os.O_RDONLY)
        try:
            with pytest.raises(BlockingIOError):
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(descriptor)
        original_start(name, kind, pane_id, arguments, timeout=timeout)

    monkeypatch.setattr(fake, "start_agent", start_agent)
    assert manager.start("worker", cwd=str(tmp_path))["lifecycle"] == "running"


def test_start_session_change_leaves_launch_failed_record_stoppable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    original_info = fake.pane_info
    record_path = tmp_path / "registry/agents/worker/agent.json"

    def info(pane: str) -> AgentPaneInfo:
        result = original_info(pane)
        if record_path.exists() and json.loads(record_path.read_text())["lifecycle"] == "running":
            return replace(result, session_value="replacement-session")
        return result

    monkeypatch.setattr(fake, "pane_info", info)
    with pytest.raises(AgentDeliveryError):
        manager.start("worker", cwd=str(tmp_path))
    failed = manager.get("worker")
    assert failed.lifecycle == "launch_failed"
    assert failed.session_agent is None and failed.session_value is None
    assert manager.stop("worker")["pane_closed"] is True


def test_start_refuses_unregistered_same_session_in_another_workspace_and_is_stoppable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.presentations.append(Pane("w2:p1", "w2:t1", "w2"))
    fake.infos["w2:p1"] = AgentPaneInfo(
        "w2:p1", "w2", str(tmp_path), "codex", "idle", "codex", "session-1",
    )
    with pytest.raises(AgentDeliveryError, match="not globally unique"):
        manager.start("worker", cwd=str(tmp_path))
    failed = manager.get("worker")
    assert failed.lifecycle == "launch_failed"
    assert failed.session_value is None
    assert manager.stop("worker")["pane_closed"] is True
    assert fake.presentations == [Pane("w2:p1", "w2:t1", "w2")]


def test_allocation_captures_pane_before_later_launch_failure(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.workspace = "w1"
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError, match="failed"):
        manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.tab_id == "w1:t1" and record.pane_id == "w1:p1"
    assert manager.stop("worker")["pane_closed"] is True


@pytest.mark.parametrize("claimed", [False, True])
def test_old_partial_allocation_is_recovered_only_for_the_original_unclaimed_shell(claimed: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError):
        manager.start("worker", cwd=str(tmp_path))
    manager._save(replace(manager.get("worker"), pane_id=None))
    if claimed:
        fake.infos["w1:p1"] = replace(fake.infos["w1:p1"], agent="claude")
        with pytest.raises(AgentDeliveryError, match="ownership changed"):
            manager.stop("worker")
        assert fake.closed == []
    else:
        result = manager.stop("worker")
        assert result["pane_closed"] is True
        archived = json.loads((Path(str(result["archive"])) / "agent.json").read_text())
        assert archived["pane_id"] == "w1:p1"


def test_stop_preserves_a_sibling_pane_added_during_output_capture(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    original_read = fake.read
    inserted = False

    def read(pane_id: str, *, source: str, lines: int) -> str:
        nonlocal inserted
        if not inserted:
            inserted = True
            fake.presentations.append(Pane("w1:human", "w1:t1", "w1"))
            fake.infos["w1:human"] = replace(fake.infos[pane_id], pane_id="w1:human", agent=None,
                session_agent=None, session_value=None)
        return original_read(pane_id, source=source, lines=lines)

    monkeypatch.setattr(fake, "read", read)
    result = manager.stop("worker")
    assert result["pane_closed"] is True and result["tab_closed"] is False
    assert fake.presentations == [Pane("w1:human", "w1:t1", "w1")]


def make_managed_dead(
    manager: ManagedAgents, fake: FakeManagedClient, tmp_path: Path,
) -> tuple[str, str]:
    started = manager.start("worker", cwd=str(tmp_path))
    pane = str(started["pane_id"])
    fake.infos[pane] = replace(
        fake.infos[pane], agent=None, status="unknown",
        session_agent=None, session_value=None,
    )
    return pane, str(started["token"])


def test_managed_dead_stop_requires_token_then_closes_exact_pane_and_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    pane, token = make_managed_dead(manager, fake, tmp_path)

    with pytest.raises(AgentDeliveryError, match="requires --expected-token"):
        manager.stop("worker")
    result = manager.stop("worker", expected_token=token)

    archive = Path(str(result["archive"]))
    assert result["managed_dead"] is True
    assert result["pane_closed"] is True and result["tab_closed"] is True
    assert fake.closed == ["w1:t1"]
    assert fake.presentations == []
    assert json.loads((archive / "agent.json").read_text())["lifecycle"] == "stopped"
    assert json.loads((archive / "output.json").read_text())["pane_id"] == pane


def test_managed_dead_stop_refuses_expanded_stopped_record_before_close(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    active = manager.registry / "agents" / "worker"
    record_path = active / "agent.json"
    document = json.loads(record_path.read_text())
    document["future_padding"] = ["x"] * 150_000
    raw = (json.dumps(document, separators=(",", ":")) + "\n").encode()
    stopped = dict(document)
    stopped["lifecycle"] = "stopped"
    assert len(raw) < subagents_module._MAX_AGENT_RECORD_BYTES
    assert len(agent._json_text(stopped).encode()) > subagents_module._MAX_AGENT_RECORD_BYTES
    record_path.write_bytes(raw)
    record_path.chmod(0o600)

    with pytest.raises(AgentDeliveryError, match="stopped agent record larger"):
        manager.stop("worker", expected_token=token)

    assert fake.closed == []
    assert record_path.read_bytes() == raw
    assert not (active / "output.json").exists()
    assert not (manager.registry / "archive" / f"worker-{token}").exists()


@pytest.mark.parametrize(
    "change",
    ["replacement", "session", "moved", "sibling", "shell", "record", "directory", "capture"],
)
def test_managed_dead_stop_refuses_identity_changes_without_closing_or_archiving(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    pane, token = make_managed_dead(manager, fake, tmp_path)
    original_read = fake.read
    if change == "session":
        fake.infos[pane] = replace(
            fake.infos[pane], session_agent="codex", session_value="replacement"
        )
    elif change == "moved":
        fake.presentations[0] = replace(fake.presentations[0], tab_id="w1:moved")
    elif change == "sibling":
        fake.presentations.append(Pane("w1:human", "w1:t1", "w1"))
    elif change == "capture":
        def fail_read(_pane_id: str, *, source: str, lines: int) -> str:
            del source, lines
            raise HerdrUnavailable("capture failed")
        monkeypatch.setattr(fake, "read", fail_read)
    else:
        def changing_read(pane_id: str, *, source: str, lines: int) -> str:
            if change == "replacement":
                fake.infos[pane_id] = replace(
                    fake.infos[pane_id], agent="codex", status="idle",
                    session_agent="codex", session_value="new-session",
                )
            elif change == "shell":
                fake.foreign_shell_identity = replace(
                    fake.foreign_shell_identity,
                    starttime_ticks=fake.foreign_shell_identity.starttime_ticks + 1,
                )
            elif change == "directory":
                active = manager.registry / "agents" / "worker"
                displaced = manager.registry / ".worker-displaced"
                if not displaced.exists():
                    active.rename(displaced)
                    active.mkdir(mode=0o700)
                    (active / "agent.json").write_bytes((displaced / "agent.json").read_bytes())
                    (active / "agent.json").chmod(0o600)
            else:
                path = manager.registry / "agents" / "worker" / "agent.json"
                document = json.loads(path.read_text())
                document["token"] = "replacement-generation"
                agent._atomic_json(str(path), document)
            return original_read(pane_id, source=source, lines=lines)
        monkeypatch.setattr(fake, "read", changing_read)

    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", expected_token=token)

    assert fake.closed == []
    assert (manager.registry / "agents" / "worker").is_dir()
    assert not list((manager.registry / "archive").glob("worker-*")) if (
        manager.registry / "archive"
    ).exists() else True


def test_managed_dead_stop_reproves_runtime_after_artifact_preparation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    record_path = manager.registry / "agents" / "worker" / "agent.json"
    original_record = record_path.read_bytes()
    original_atomic = ManagedAgents._atomic_snapshot_bytes
    changed = False

    def change_after_output_preparation(
        pinned: subagents_module._PinnedAgentDirectory,
        content: bytes,
        *,
        name: str = "output.json",
    ) -> subagents_module._InstalledArtifact:
        nonlocal changed
        installed = original_atomic(pinned, content, name=name)
        if name == "output.json" and not changed:
            changed = True
            fake.foreign_shell_identity = replace(
                fake.foreign_shell_identity,
                starttime_ticks=fake.foreign_shell_identity.starttime_ticks + 1,
            )
        return installed

    monkeypatch.setattr(
        ManagedAgents,
        "_atomic_snapshot_bytes",
        staticmethod(change_after_output_preparation),
    )
    with pytest.raises(AgentDeliveryError, match="immediately before close"):
        manager.stop("worker", expected_token=token)

    assert changed is True
    assert fake.closed == []
    assert record_path.read_bytes() == original_record
    assert not (manager.registry / "agents" / "worker" / "output.json").exists()
    assert not list((manager.registry / "archive").glob("worker-*"))


@pytest.mark.parametrize("change", ["record", "directory", "output"])
def test_managed_dead_stop_rechecks_registry_after_artifact_preparation(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    record_path = manager.registry / "agents" / "worker" / "agent.json"
    original_record = record_path.read_bytes()
    original_atomic = ManagedAgents._atomic_snapshot_bytes
    changed = False

    def change_after_output_preparation(
        pinned: subagents_module._PinnedAgentDirectory,
        content: bytes,
        *,
        name: str = "output.json",
    ) -> subagents_module._InstalledArtifact:
        nonlocal changed
        installed = original_atomic(pinned, content, name=name)
        if name != "output.json" or changed:
            return installed
        changed = True
        if change == "record":
            document = json.loads(record_path.read_text())
            document["goal"] = "replacement record"
            agent._atomic_json(str(record_path), document)
        elif change == "directory":
            displaced = manager.registry / ".worker-original"
            (manager.registry / "agents" / "worker").rename(displaced)
            (manager.registry / "agents" / "worker").mkdir(mode=0o700)
            replacement = manager.registry / "agents" / "worker" / "agent.json"
            replacement.write_bytes((displaced / "agent.json").read_bytes())
            replacement.chmod(0o600)
        else:
            output = manager.registry / "agents" / "worker" / "output.json"
            output.rename(manager.registry / "agents" / "worker" / ".prepared-output")
            output.write_bytes(b"replacement output")
            output.chmod(0o600)
        return installed

    monkeypatch.setattr(
        ManagedAgents,
        "_atomic_snapshot_bytes",
        staticmethod(change_after_output_preparation),
    )
    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", expected_token=token)

    assert changed is True
    assert fake.closed == []
    assert not list((manager.registry / "archive").glob("worker-*"))
    if change == "record":
        assert json.loads(record_path.read_text())["goal"] == "replacement record"
        assert record_path.read_bytes() != original_record
        assert not (manager.registry / "agents" / "worker" / "output.json").exists()
    elif change == "directory":
        displaced = manager.registry / ".worker-original"
        assert (displaced / "agent.json").read_bytes() == original_record
        assert not (displaced / "output.json").exists()
        assert (manager.registry / "agents" / "worker").is_dir()
    else:
        assert record_path.read_bytes() == original_record
        assert (manager.registry / "agents" / "worker" / "output.json").read_bytes() == (
            b"replacement output"
        )


@pytest.mark.parametrize("change", ["record", "directory"])
def test_managed_dead_stop_rechecks_registry_during_final_record_proof(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    active = manager.registry / "agents" / "worker"
    record_path = active / "agent.json"
    original_record = record_path.read_bytes()
    original_record_bytes = manager._record_bytes
    changed = False

    def record_bytes(
        pinned: subagents_module._PinnedAgentDirectory,
        *, require_active_name: bool = True,
    ) -> bytes:
        nonlocal changed
        if not changed and (active / "output.json").exists():
            changed = True
            if change == "record":
                document = json.loads(record_path.read_text())
                document["goal"] = "replacement after proof"
                agent._atomic_json(str(record_path), document)
            else:
                displaced = manager.registry / ".worker-original"
                active.rename(displaced)
                active.mkdir(mode=0o700)
                replacement = active / "agent.json"
                replacement.write_bytes((displaced / "agent.json").read_bytes())
                replacement.chmod(0o600)
        return original_record_bytes(
            pinned, require_active_name=require_active_name,
        )

    monkeypatch.setattr(manager, "_record_bytes", record_bytes)
    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", expected_token=token)

    assert changed is True
    assert fake.closed == []
    if change == "record":
        assert json.loads(record_path.read_text())["goal"] == "replacement after proof"
        assert not (active / "output.json").exists()
    else:
        displaced = manager.registry / ".worker-original"
        assert (displaced / "agent.json").read_bytes() == original_record
        assert not (displaced / "output.json").exists()
        assert active.is_dir()


@pytest.mark.parametrize(
    ("change", "expected_error"),
    [
        ("sibling", "recorded tab is not the exact one-pane tab"),
        ("agent", "pane still reports agent 'codex'"),
    ],
)
def test_managed_dead_stop_rechecks_pane_after_final_record_proof(
    change: str, expected_error: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    pane, token = make_managed_dead(manager, fake, tmp_path)
    active = manager.registry / "agents" / "worker"
    original_record_bytes = manager._record_bytes
    changed = False

    def record_bytes(
        pinned: subagents_module._PinnedAgentDirectory,
        *, require_active_name: bool = True,
    ) -> bytes:
        nonlocal changed
        result = original_record_bytes(
            pinned, require_active_name=require_active_name,
        )
        if not changed and (active / "output.json").exists():
            changed = True
            if change == "sibling":
                presentation = next(
                    item for item in fake.presentations if item.pane_id == pane
                )
                sibling = Pane("w1:human", presentation.tab_id, presentation.workspace_id)
                fake.presentations.append(sibling)
                fake.infos[sibling.pane_id] = replace(
                    fake.infos[pane], pane_id=sibling.pane_id,
                )
            else:
                fake.infos[pane] = replace(fake.infos[pane], agent="codex")
        return result

    monkeypatch.setattr(manager, "_record_bytes", record_bytes)
    with pytest.raises(AgentDeliveryError, match=expected_error):
        manager.stop("worker", expected_token=token)

    assert changed is True
    assert fake.closed == []
    assert active.is_dir()
    assert not (active / "output.json").exists()
    assert not list((manager.registry / "archive").glob("worker-*"))


@pytest.mark.parametrize(
    ("change", "expected_error"),
    [
        ("sibling", "recorded tab is not the exact one-pane tab"),
        ("agent", "pane still reports agent 'codex'"),
    ],
)
def test_managed_dead_stop_rechecks_pane_after_final_shell_proof(
    change: str, expected_error: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    pane, token = make_managed_dead(manager, fake, tmp_path)
    active = manager.registry / "agents" / "worker"
    original_shell_proof = fake.pane_idle_shell_identity
    changed = False

    def shell_proof(pane_id: str) -> PaneShellProof | None:
        nonlocal changed
        result = original_shell_proof(pane_id)
        if not changed and (active / "output.json").exists():
            changed = True
            if change == "sibling":
                presentation = next(
                    item for item in fake.presentations if item.pane_id == pane
                )
                sibling = Pane("w1:human", presentation.tab_id, presentation.workspace_id)
                fake.presentations.append(sibling)
                fake.infos[sibling.pane_id] = replace(
                    fake.infos[pane], pane_id=sibling.pane_id,
                )
            else:
                fake.infos[pane] = replace(fake.infos[pane], agent="codex")
        return result

    monkeypatch.setattr(fake, "pane_idle_shell_identity", shell_proof)
    with pytest.raises(AgentDeliveryError, match=expected_error):
        manager.stop("worker", expected_token=token)

    assert changed is True
    assert fake.closed == []
    assert active.is_dir()
    assert not (active / "output.json").exists()
    assert not list((manager.registry / "archive").glob("worker-*"))


def test_managed_dead_stop_retries_after_close_result_is_uncertain(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    original_close = fake.close_pane
    failed = False

    def close_then_fail(pane_id: str) -> None:
        nonlocal failed
        original_close(pane_id)
        if not failed:
            failed = True
            raise HerdrUnavailable("injected result loss after close")

    monkeypatch.setattr(fake, "close_pane", close_then_fail)
    with pytest.raises(HerdrUnavailable, match="result loss after close"):
        manager.stop("worker", expected_token=token)

    active = manager.registry / "agents" / "worker"
    assert json.loads((active / "agent.json").read_text())["lifecycle"] == "running"
    assert not fake.presentations
    monkeypatch.setattr(fake, "close_pane", original_close)
    result = manager.stop("worker", expected_token=token)
    archive = Path(str(result["archive"]))
    assert not active.exists()
    assert json.loads((archive / "agent.json").read_text())["lifecycle"] == "stopped"


def test_managed_dead_stop_preflights_archive_and_snapshot_failures_before_close(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    for failure in ("collision", "snapshot"):
        root = tmp_path / failure
        root.mkdir()
        manager, fake = setup(root, monkeypatch)
        _pane, token = make_managed_dead(manager, fake, root)
        if failure == "collision":
            destination = manager.registry / "archive" / f"worker-{token}"
            destination.mkdir(parents=True)
        else:
            original_atomic = ManagedAgents._atomic_snapshot_bytes
            failed = False

            def fail_output(
                pinned: subagents_module._PinnedAgentDirectory,
                content: bytes, *, name: str = "output.json",
            ) -> subagents_module._InstalledArtifact:
                nonlocal failed
                if name == "output.json" and not failed:
                    failed = True
                    raise AgentDeliveryError("injected snapshot failure")
                return original_atomic(pinned, content, name=name)

            monkeypatch.setattr(
                ManagedAgents, "_atomic_snapshot_bytes", staticmethod(fail_output)
            )
        with pytest.raises(AgentDeliveryError):
            manager.stop("worker", expected_token=token)
        assert fake.closed == []
        assert (manager.registry / "agents" / "worker").is_dir()


def test_managed_dead_stop_recovers_a_stopping_record_only_on_the_shell_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3050 stopping-recovery: the pane a half-finished stop left at its
    # idle shell may still carry a Herdr agent name, so the exact shell
    # proof -- held under the lifecycle lock the first stop released --
    # is the recovery, with the token a running record needs.
    manager, fake = setup(tmp_path, monkeypatch)
    pane, token = make_managed_dead(manager, fake, tmp_path)
    path = manager.registry / "agents" / "worker" / "agent.json"
    document = json.loads(path.read_text())
    document["lifecycle"] = "stopping"
    agent._atomic_json(str(path), document)

    fake.custom_at_idle_shell = False
    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", expected_token=token)
    assert fake.closed == [] and path.is_file()
    fake.custom_at_idle_shell = True
    with pytest.raises(AgentDeliveryError, match="requires --expected-token"):
        manager.stop("worker")
    assert fake.closed == [] and path.is_file()
    result = manager.stop("worker", expected_token=token)
    assert result["managed_dead"] is True and result["pane_closed"] is True
    assert fake.closed == ["w1:t1"]
    archive = Path(str(result["archive"]))
    assert json.loads((archive / "agent.json").read_text())["lifecycle"] == "stopped"
    assert json.loads((archive / "output.json").read_text())["pane_id"] == pane
    assert not path.exists()


@pytest.mark.parametrize(("field", "value"), [("mode", "headless"), ("backend", "tmux")])
def test_managed_dead_stop_refuses_crossed_mode_or_backend(
    field: str, value: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    path = manager.registry / "agents" / "worker" / "agent.json"
    document = json.loads(path.read_text())
    document[field] = value
    agent._atomic_json(str(path), document)

    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", expected_token=token)
    assert fake.closed == []
    assert path.is_file()


def test_managed_dead_stop_rename_race_preserves_truthful_stopped_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    real_rename = subagents_module._rename_directory_noreplace_at

    def collide(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        if destination_name.startswith("worker-"):
            destination = manager.registry / "archive" / destination_name
            destination.symlink_to(tmp_path / "missing-archive-target", target_is_directory=True)
        real_rename(source_parent, source_name, destination_parent, destination_name)

    monkeypatch.setattr(subagents_module, "_rename_directory_noreplace_at", collide)
    with pytest.raises(AgentDeliveryError, match="existing agent archive"):
        manager.stop("worker", expected_token=token)

    active = manager.registry / "agents" / "worker"
    assert fake.closed == ["w1:t1"]
    assert json.loads((active / "agent.json").read_text())["lifecycle"] == "stopped"
    assert (active / "output.json").is_file()
    assert os.path.lexists(manager.registry / "archive" / f"worker-{token}")


@pytest.mark.parametrize(
    "failing_label", ["published agent archive", "published agent registry"],
)
def test_managed_dead_stop_fsync_failure_attempts_both_and_leaves_one_complete_archive(
    failing_label: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    real_fsync = subagents_module._fsync_pinned_directory
    calls: list[str] = []

    def fail_one(descriptor: int, label: str) -> None:
        calls.append(label)
        if label == failing_label:
            raise OSError("injected publication fsync failure")
        real_fsync(descriptor, label)

    monkeypatch.setattr(subagents_module, "_fsync_pinned_directory", fail_one)
    with pytest.raises(AgentDeliveryError, match="published.*durability is uncertain"):
        manager.stop("worker", expected_token=token)
    destination = manager.registry / "archive" / f"worker-{token}"
    assert fake.closed == ["w1:t1"]
    assert not (manager.registry / "agents" / "worker").exists()
    assert json.loads((destination / "agent.json").read_text())["lifecycle"] == "stopped"
    assert (destination / "output.json").is_file()
    assert calls[-2:] == ["published agent archive", "published agent registry"]


@pytest.mark.parametrize("target_kind", ["agent", "parent"])
@pytest.mark.parametrize("replacement", ["private", "public", "missing"])
def test_directory_pin_rejects_validate_to_open_replacement(
    target_kind: str, replacement: str,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    if target_kind == "agent":
        target = manager.registry / "agents" / "foreign"
    else:
        target = manager.registry / "archive"
        target.mkdir(mode=0o700)
    displaced = target.with_name(f".{target.name}-original")
    real_open = os.open
    swapped = False

    def open_after_swap(path: os.PathLike[str] | str, flags: int, *args: object,
                        **kwargs: object) -> int:
        nonlocal swapped
        if not swapped and Path(path) == target and kwargs.get("dir_fd") is None:
            swapped = True
            target.rename(displaced)
            if replacement != "missing":
                target.mkdir(mode=0o700)
                target.chmod(0o700 if replacement == "private" else 0o755)
        return real_open(path, flags, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr("agentctl.subagents.os.open", open_after_swap)
    with pytest.raises(AgentDeliveryError):
        if target_kind == "agent":
            with manager._pinned_agent_directory("foreign"):
                pytest.fail("replacement directory was pinned")
        else:
            with manager._pinned_parent_directory(target, label="agent archive"):
                pytest.fail("replacement directory was pinned")

    assert swapped is True
    assert displaced.is_dir()
    if replacement == "missing":
        assert not target.exists()
    else:
        assert target.is_dir()


@pytest.mark.parametrize("target_kind", ["agent", "parent"])
def test_pinned_directory_recheck_refuses_postopen_permission_change(
    target_kind: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    if target_kind == "agent":
        target = manager.registry / "agents" / "foreign"
        with manager._pinned_agent_directory("foreign") as pinned:
            target.chmod(0o755)
            with pytest.raises(AgentDeliveryError):
                manager._verify_pinned_agent_directory(pinned)
    else:
        target = manager.registry / "archive"
        target.mkdir(mode=0o700)
        with manager._pinned_parent_directory(
            target, label="agent archive",
        ) as pinned:
            target.chmod(0o755)
            with pytest.raises(AgentDeliveryError):
                manager._verify_pinned_parent_directory(
                    pinned, label="agent archive",
                )


def test_atomic_snapshot_close_failure_is_delivery_and_retains_installed_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    real_close = os.close
    injected = False

    with manager._pinned_agent_directory("foreign") as pinned:
        def fail_staging_close(descriptor: int) -> None:
            nonlocal injected
            if not injected and descriptor != pinned.descriptor:
                injected = True
                real_close(descriptor)
                raise OSError(errno.EIO, "injected staging close failure")
            real_close(descriptor)

        monkeypatch.setattr("agentctl.subagents.os.close", fail_staging_close)

        with pytest.raises(AgentDeliveryError) as raised:
            manager._atomic_snapshot_bytes(pinned, b'{"new":true}\n')

    assert raised.value.exit_code == 75
    assert "registry artifact cleanup failed" in str(raised.value)
    assert injected is True
    assert (active / "output.json").read_bytes() == b'{"new":true}\n'


def test_atomic_snapshot_never_unlinks_reused_temp_name_after_install(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    real_replace = os.replace
    reused: Path | None = None

    def install_then_reuse(
        source: os.PathLike[str] | str,
        destination: os.PathLike[str] | str,
        *args: object,
        **kwargs: object,
    ) -> None:
        nonlocal reused
        real_replace(source, destination, *args, **kwargs)  # type: ignore[arg-type]
        if str(source).startswith(".output.json-recovery-"):
            reused = active / str(source)
            reused.write_bytes(b"replacement owner")
            reused.chmod(0o600)

    monkeypatch.setattr("agentctl.subagents.os.replace", install_then_reuse)
    with manager._pinned_agent_directory("foreign") as pinned:
        manager._atomic_snapshot_bytes(pinned, b'{"new":true}\n')

    assert (active / "output.json").read_bytes() == b'{"new":true}\n'
    assert reused is not None and reused.read_bytes() == b"replacement owner"


def test_atomic_snapshot_reports_primary_and_cleanup_failures(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    real_unlink = os.unlink

    def fail_write(_descriptor: int, _content: bytes) -> int:
        raise OSError(errno.ENOSPC, "injected write failure")

    def fail_cleanup_unlink(
        path: os.PathLike[str] | str, *args: object, **kwargs: object,
    ) -> None:
        if str(path).startswith(".output.json-recovery-"):
            raise OSError(errno.EIO, "injected cleanup failure")
        real_unlink(path, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr("agentctl.subagents.os.write", fail_write)
    monkeypatch.setattr("agentctl.subagents.os.unlink", fail_cleanup_unlink)
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError) as raised:
            manager._atomic_snapshot_bytes(pinned, b'{"new":true}\n')

    message = str(raised.value)
    assert raised.value.exit_code == 75
    assert "cannot write pinned registry artifact" in message
    assert "registry artifact cleanup failed" in message
    assert not (manager.registry / "agents" / "foreign" / "output.json").exists()


@pytest.mark.parametrize("collision", ["file", "symlink"])
def test_atomic_snapshot_never_unlinks_unowned_staging_collision(
    collision: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    nonce = "0" * 32
    temporary = (
        manager.registry / "agents" / "foreign"
        / f".output.json-recovery-{os.getpid()}-{nonce}"
    )
    if collision == "file":
        temporary.write_bytes(b"sentinel")
        temporary.chmod(0o600)
    else:
        victim = tmp_path / "sentinel-target"
        victim.write_bytes(b"sentinel")
        temporary.symlink_to(victim)
    monkeypatch.setattr(
        "agentctl.subagents.uuid.uuid4", lambda: SimpleNamespace(hex=nonce),
    )

    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="cannot write pinned"):
            manager._atomic_snapshot_bytes(pinned, b'{"new":true}\n')

    assert os.path.lexists(temporary)
    if collision == "file":
        assert temporary.read_bytes() == b"sentinel"
    else:
        assert temporary.is_symlink()


def test_atomic_snapshot_refuses_replaced_owned_staging_name_and_preserves_replacement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    held = active / ".held-original-staging"
    content = b'{"new":true}\n'
    real_write = os.write
    injected = False

    def swap_after_write(descriptor: int, data: bytes) -> int:
        nonlocal injected
        written = real_write(descriptor, data)
        if not injected:
            injected = True
            temporary = next(active.glob(".output.json-recovery-*"))
            temporary.rename(held)
            temporary.write_bytes(b"x" * len(content))
            temporary.chmod(0o600)
        return written

    monkeypatch.setattr("agentctl.subagents.os.write", swap_after_write)
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError, match="staging generation changed",
        ) as raised:
            manager._atomic_snapshot_bytes(pinned, content)

    assert "replacement was preserved" in str(raised.value)
    assert injected is True
    assert held.read_bytes() == content
    replacement = next(active.glob(".output.json-recovery-*"))
    assert replacement.read_bytes() == b"x" * len(content)
    assert not (active / "output.json").exists()


def test_atomic_snapshot_reproves_installed_generation_and_preserves_new_temp_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    held = active / ".held-installed-output"
    content = b'{"new":true}\n'
    real_replace = os.replace
    stale_temp: Path | None = None

    def replace_then_swap_installed(
        source: os.PathLike[str] | str,
        destination: os.PathLike[str] | str,
        *args: object,
        **kwargs: object,
    ) -> None:
        nonlocal stale_temp
        real_replace(source, destination, *args, **kwargs)  # type: ignore[arg-type]
        if str(source).startswith(".output.json-recovery-"):
            (active / str(destination)).rename(held)
            (active / str(destination)).write_bytes(b"replacement")
            (active / str(destination)).chmod(0o600)
            stale_temp = active / str(source)
            stale_temp.write_bytes(b"new-temp-owner")
            stale_temp.chmod(0o600)

    monkeypatch.setattr("agentctl.subagents.os.replace", replace_then_swap_installed)
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError, match="was not the staged generation",
        ):
            manager._atomic_snapshot_bytes(pinned, content)

    assert held.read_bytes() == content
    assert (active / "output.json").read_bytes() == b"replacement"
    assert stale_temp is not None and stale_temp.read_bytes() == b"new-temp-owner"


@pytest.mark.parametrize("phase", ["before-rename", "after-rename"])
def test_legacy_recovery_never_restores_over_replaced_artifact_generations(
    phase: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    prior = b'{"prior":true}\n'
    (active / "output.json").write_bytes(prior)
    (active / "output.json").chmod(0o600)
    held = active / f".held-recovery-{phase}"
    injected = False
    if phase == "before-rename":
        real_write = os.write

        def swap_staging_after_write(descriptor: int, data: bytes) -> int:
            nonlocal injected
            written = real_write(descriptor, data)
            if not injected:
                injected = True
                temporary = next(active.glob(".output.json-recovery-*"))
                temporary.rename(held)
                temporary.write_bytes(b"replacement owner")
                temporary.chmod(0o600)
            return written

        monkeypatch.setattr("agentctl.subagents.os.write", swap_staging_after_write)
    else:
        real_replace = os.replace

        def swap_installed_after_replace(
            source: os.PathLike[str] | str,
            destination: os.PathLike[str] | str,
            *args: object,
            **kwargs: object,
        ) -> None:
            nonlocal injected
            real_replace(source, destination, *args, **kwargs)  # type: ignore[arg-type]
            if not injected and str(source).startswith(".output.json-recovery-"):
                injected = True
                (active / str(destination)).rename(held)
                (active / str(destination)).write_bytes(b"replacement owner")
                (active / str(destination)).chmod(0o600)

        monkeypatch.setattr("agentctl.subagents.os.replace", swap_installed_after_replace)

    with pytest.raises(AgentDeliveryError, match="generation|replacement"):
        manager.stop(
            "foreign",
            expected_token=token,
            recover_legacy_adoption=True,
            expected_record_sha256=digest,
        )

    assert injected is True
    assert fake.closed == []
    assert (active / "agent.json").read_bytes() == raw
    assert not (manager.registry / "archive" / f"foreign-{token}").exists()
    if phase == "before-rename":
        assert (active / "output.json").read_bytes() == prior
    else:
        assert (active / "output.json").read_bytes() == b"replacement owner"
        assert held.is_file()


@pytest.mark.parametrize("phase", ["before-rename", "after-rename"])
def test_managed_dead_preparation_never_restores_over_replaced_artifact_generations(
    phase: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    active = manager.registry / "agents" / "worker"
    prior = b'{"prior":true}\n'
    (active / "output.json").write_bytes(prior)
    (active / "output.json").chmod(0o600)
    held = active / f".held-managed-{phase}"
    injected = False
    if phase == "before-rename":
        real_write = os.write

        def swap_staging_after_write(descriptor: int, data: bytes) -> int:
            nonlocal injected
            written = real_write(descriptor, data)
            if not injected:
                injected = True
                temporary = next(active.glob(".output.json-recovery-*"))
                temporary.rename(held)
                temporary.write_bytes(b"replacement owner")
                temporary.chmod(0o600)
            return written

        monkeypatch.setattr("agentctl.subagents.os.write", swap_staging_after_write)
    else:
        real_replace = os.replace

        def swap_installed_after_replace(
            source: os.PathLike[str] | str,
            destination: os.PathLike[str] | str,
            *args: object,
            **kwargs: object,
        ) -> None:
            nonlocal injected
            real_replace(source, destination, *args, **kwargs)  # type: ignore[arg-type]
            if not injected and str(source).startswith(".output.json-recovery-"):
                injected = True
                (active / str(destination)).rename(held)
                (active / str(destination)).write_bytes(b"replacement owner")
                (active / str(destination)).chmod(0o600)

        monkeypatch.setattr("agentctl.subagents.os.replace", swap_installed_after_replace)

    with pytest.raises(AgentDeliveryError, match="generation|replacement"):
        manager.stop("worker", expected_token=token)

    assert injected is True
    assert fake.closed == []
    assert (active / "agent.json").is_file()
    assert not (manager.registry / "archive" / f"worker-{token}").exists()
    if phase == "before-rename":
        assert (active / "output.json").read_bytes() == prior
    else:
        assert (active / "output.json").read_bytes() == b"replacement owner"
        assert held.is_file()


@pytest.mark.parametrize("record_read_fails", [False, True])
def test_publication_reconciles_successful_rename_reported_as_error(
    record_read_fails: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    (active / "output.json").write_bytes(b'{"prior":true}\n')
    (active / "output.json").chmod(0o600)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    real_rename = subagents_module._rename_directory_noreplace_at

    def rename_then_report_error(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if record_read_fails:
            (destination / "agent.json").unlink()
            (destination / "agent.json").symlink_to(tmp_path / "missing-record")
        raise AgentDeliveryError("injected lost successful rename result")

    monkeypatch.setattr(
        subagents_module, "_rename_directory_noreplace_at", rename_then_report_error,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError) as raised:
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert "reported failure" in str(raised.value)
    if record_read_fails:
        assert "record could not be proved" in str(raised.value)
    else:
        assert "proved generation was published" in str(raised.value)
    assert not active.exists()
    assert json.loads((destination / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_reconciles_late_destination_collision_and_restores_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    prior = b'{"prior":true}\n'
    (active / "output.json").write_bytes(prior)
    (active / "output.json").chmod(0o600)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"

    def create_late_collision() -> None:
        destination.mkdir(mode=0o700)
        (destination / "sentinel").write_bytes(b"other owner")

    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="existing agent archive"):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=create_late_collision,
            )

    assert active.is_dir()
    assert (active / "output.json").read_bytes() == prior
    assert (destination / "sentinel").read_bytes() == b"other owner"


@pytest.mark.parametrize("already_uncertain", [False, True])
def test_publication_parent_close_failure_retains_published_output(
    already_uncertain: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    (active / "output.json").write_bytes(b'{"prior":true}\n')
    (active / "output.json").chmod(0o600)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    archive_identity = (archive.stat().st_dev, archive.stat().st_ino)
    real_close = os.close
    injected = False

    def fail_archive_parent_close(descriptor: int) -> None:
        nonlocal injected
        try:
            identity = (os.fstat(descriptor).st_dev, os.fstat(descriptor).st_ino)
        except OSError:
            identity = (-1, -1)
        real_close(descriptor)
        if not injected and identity == archive_identity:
            injected = True
            raise OSError(errno.EIO, "injected archive-parent close failure")

    monkeypatch.setattr("agentctl.subagents.os.close", fail_archive_parent_close)
    if already_uncertain:
        monkeypatch.setattr(
            subagents_module,
            "_fsync_pinned_directory",
            lambda _descriptor, _label: (_ for _ in ()).throw(
                OSError(errno.EIO, "injected publication fsync failure")
            ),
        )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="published|publication state"):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert injected is True
    assert not active.exists()
    assert json.loads((destination / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_refuses_reappeared_source_without_mutating_published_archive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    real_rename = subagents_module._rename_directory_noreplace_at

    def reappear_after_publish(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if destination_name == destination.name:
            active.mkdir(mode=0o700)
            (active / "agent.json").write_bytes(raw)
            (active / "agent.json").chmod(0o600)

    monkeypatch.setattr(
        subagents_module, "_rename_directory_noreplace_at", reappear_after_publish,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="rollback was not attempted"):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert active.is_dir()
    assert destination.is_dir()
    assert json.loads((destination / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_refuses_postrename_permission_change(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    real_rename = subagents_module._rename_directory_noreplace_at

    def make_published_generation_public(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if destination_name == destination.name:
            destination.chmod(0o755)

    monkeypatch.setattr(
        subagents_module,
        "_rename_directory_noreplace_at",
        make_published_generation_public,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError, match="became unsafe.*rollback was not attempted",
        ):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert not (manager.registry / "agents" / "foreign").exists()
    assert stat.S_IMODE(destination.stat().st_mode) == 0o755
    assert json.loads((destination / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_maps_postrename_stat_failure_to_delivery_and_rolls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    real_stat = os.stat
    injected = False

    def fail_published_stat_once(
        path: os.PathLike[str] | str | int, *args: object, **kwargs: object,
    ) -> os.stat_result:
        nonlocal injected
        if (not injected and path == destination.name
                and kwargs.get("dir_fd") is not None):
            injected = True
            raise OSError(errno.EIO, "injected post-publication stat failure")
        return real_stat(path, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr("agentctl.subagents.os.stat", fail_published_stat_once)
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError, match="cannot inspect published agent directory",
        ):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert injected is True
    assert (manager.registry / "agents" / "foreign").is_dir()
    assert not destination.exists()
    assert not (manager.registry / "agents" / "foreign" / "output.json").exists()


def test_publication_never_promotes_replaced_archive_entry_during_rollback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    active = manager.registry / "agents" / "foreign"
    destination = archive / f"foreign-{token}"
    displaced = archive / ".held-original"
    real_rename = subagents_module._rename_directory_noreplace_at

    def replace_destination_after_publish(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if destination_name == destination.name:
            destination.rename(displaced)
            destination.mkdir(mode=0o700)
            (destination / "attacker-marker").write_text("replacement")

    monkeypatch.setattr(
        subagents_module,
        "_rename_directory_noreplace_at",
        replace_destination_after_publish,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="destination was replaced"):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert not active.exists()
    assert (destination / "attacker-marker").read_text() == "replacement"
    assert json.loads((displaced / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_reproves_generation_after_inverse_rollback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    active = manager.registry / "agents" / "foreign"
    destination = archive / f"foreign-{token}"
    displaced = manager.registry / ".foreign-after-rollback"
    real_rename = subagents_module._rename_directory_noreplace_at

    def move_generation_after_inverse_rename(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if source_name == destination.name and destination_name == "foreign":
            active.rename(displaced)

    monkeypatch.setattr(
        subagents_module,
        "_rename_directory_noreplace_at",
        move_generation_after_inverse_rename,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError, match="rollback state could not be proved",
        ):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw + b"mismatch",
                before_publish=lambda: None,
            )

    assert not active.exists()
    assert not destination.exists()
    assert json.loads((displaced / "output.json").read_text())["text"] == (
        "new retained output"
    )


def test_publication_refuses_replaced_archive_parent_and_rolls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    active = manager.registry / "agents" / "foreign"
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    displaced_archive = manager.registry / ".archive-original"
    destination = archive / f"foreign-{token}"
    real_rename = subagents_module._rename_directory_noreplace_at

    def swap_archive_parent_after_publish(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        real_rename(source_parent, source_name, destination_parent, destination_name)
        if destination_name == destination.name:
            archive.rename(displaced_archive)
            archive.mkdir(mode=0o700)

    monkeypatch.setattr(
        subagents_module,
        "_rename_directory_noreplace_at",
        swap_archive_parent_after_publish,
    )
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(AgentDeliveryError, match="agent archive directory changed"):
            manager._publish_pinned_directory(
                pinned, destination, expected_record=raw,
            )

    assert active.is_dir()
    assert not destination.exists()
    assert not (displaced_archive / destination.name).exists()


@pytest.mark.parametrize(
    "failing_label", ["agent archive rollback", "agent registry rollback"],
)
def test_publication_reports_each_rollback_fsync_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, failing_label: str,
) -> None:
    manager, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, _digest, raw = prepare_legacy_dead(manager, fake, pane)
    archive = manager.registry / "archive"
    archive.mkdir(mode=0o700)
    destination = archive / f"foreign-{token}"
    real_fsync = subagents_module._fsync_pinned_directory
    real_record_bytes = manager._record_bytes
    injected = False
    calls: list[str] = []

    def fail_published_record_proof_once(
        pinned: subagents_module._PinnedAgentDirectory,
        *, require_active_name: bool = True,
    ) -> bytes:
        nonlocal injected
        if not require_active_name and not injected:
            injected = True
            raise AgentDeliveryError("injected transient publication proof failure")
        return real_record_bytes(pinned, require_active_name=require_active_name)

    def fail_one_parent(descriptor: int, label: str) -> None:
        calls.append(label)
        if label == failing_label:
            raise OSError("injected rollback fsync failure")
        real_fsync(descriptor, label)

    monkeypatch.setattr(manager, "_record_bytes", fail_published_record_proof_once)
    monkeypatch.setattr(subagents_module, "_fsync_pinned_directory", fail_one_parent)
    with manager._pinned_agent_directory("foreign") as pinned:
        with pytest.raises(
            AgentDeliveryError,
            match=rf"rollback completed.*durability is uncertain.*{failing_label}",
        ):
            manager._publish_archive(
                pinned,
                destination,
                {"text": "new retained output"},
                expected_record=raw,
                before_publish=lambda: None,
            )

    assert injected is True
    assert calls[-2:] == ["agent archive rollback", "agent registry rollback"]
    assert (manager.registry / "agents" / "foreign").is_dir()
    assert not destination.exists()
    assert json.loads(
        (manager.registry / "agents" / "foreign" / "output.json").read_text()
    )["text"] == "new retained output"


def test_managed_dead_publication_refuses_postproof_directory_swap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    real_rename = subagents_module._rename_directory_noreplace_at
    swapped = False

    def swap_before_publish(
        source_parent: int, source_name: str,
        destination_parent: int, destination_name: str,
    ) -> None:
        nonlocal swapped
        if not swapped and destination_name.startswith("worker-"):
            swapped = True
            displaced = manager.registry / ".worker-original"
            active = manager.registry / "agents" / source_name
            active.rename(displaced)
            active.mkdir(mode=0o700)
            (active / "agent.json").write_bytes((displaced / "agent.json").read_bytes())
            (active / "agent.json").chmod(0o600)
        real_rename(source_parent, source_name, destination_parent, destination_name)

    monkeypatch.setattr(subagents_module, "_rename_directory_noreplace_at", swap_before_publish)
    with pytest.raises(AgentDeliveryError, match="published directory was not"):
        manager.stop("worker", expected_token=token)
    destination = manager.registry / "archive" / f"worker-{token}"
    displaced = manager.registry / ".worker-original"
    assert fake.closed == ["w1:t1"]
    assert not (manager.registry / "agents" / "worker").exists()
    assert (destination / "agent.json").is_file()
    assert json.loads((destination / "agent.json").read_text())["lifecycle"] == "stopped"
    assert (displaced / "agent.json").is_file()
    assert not (destination / "output.json").exists()
    assert (displaced / "output.json").is_file()


def test_postclose_probe_failure_does_not_prevent_archival(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    original_close = fake.close_pane

    def close(pane: str) -> None:
        original_close(pane)
        fake.offline = True

    monkeypatch.setattr(fake, "close_pane", close)
    result = manager.stop("worker")
    assert result["pane_closed"] is True and result["tab_closed"] is None
    assert Path(str(result["archive"])).is_dir()


def test_queue_binding_completes_while_this_process_holds_the_queue_locks(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # #1723: flock belongs to the open file description, so binding a queue
    # whose delivery+binding locks this process already holds — the state a
    # lifecycle path that calls back into queue code creates — must complete,
    # not wait on the process itself. On the old code this test hangs and
    # only the test runner's timeout (a backstop) ends it.
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    queue = manager._queue("worker")
    target = manager.get("worker").target()
    with manager._queue_locks("worker"):
        agent._bind_queue(queue, target)
        agent._bind_queue(queue, target)
    # And once the outer hold is gone, the binding still excludes others.
    agent._bind_queue(queue, target)


def test_explicit_send_serializes_id_reservation_against_delivery_transitions(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    fake = FakeManagedClient()
    manager = ManagedAgents(cast(HerdrClient, fake), tmp_path / "registry")
    monkeypatch.delenv("HERDR_WORKSPACE_ID", raising=False)
    manager.start("worker", cwd=str(tmp_path))
    queue = str(tmp_path / "queue")
    target = manager.get("worker").target()
    agent._bind_queue(queue, target)
    lock = agent._open_private_lock(str(Path(queue) / ".delivery.lock"), "test transaction")
    entered, wrote = threading.Event(), threading.Event()
    original_enqueue, original_create = agent._enqueue, agent._atomic_json_create

    def enqueue(*args: object, **kwargs: object) -> str:
        entered.set()
        return original_enqueue(*args, **kwargs)  # type: ignore[arg-type]

    def create(path: str, document: dict[str, object]) -> None:
        original_create(path, document)
        if path.endswith("inbox/reused-id.json"):
            wrote.set()

    monkeypatch.setattr(agent, "_enqueue", enqueue)
    monkeypatch.setattr(agent, "_atomic_json_create", create)
    errors: list[BaseException] = []
    results: list[agent.QueueResult] = []

    def sender() -> None:
        try:
            results.append(agent.send(
                cast(HerdrClient, fake), target, queue, "new task", message_id="reused-id"))
        except BaseException as exc:
            errors.append(exc)

    fcntl.flock(lock, fcntl.LOCK_EX)
    thread = threading.Thread(target=sender)
    thread.start()
    try:
        assert entered.wait(2)
        assert not wrote.wait(0.1), "explicit ID escaped the queue transition lock"
        agent._atomic_json(str(Path(queue) / "processed/reused-id.json"),
            {"id": "reused-id", "text": "previously submitted", "queued_at": 0, "delivery_attempts": 1})
    finally:
        os.close(lock)
        thread.join(2)
    assert not thread.is_alive()
    # The id became delivered while the sender waited on the transition
    # lock, so the send answers that definite state and types nothing
    # new (#2874); no second copy is left queued either.
    assert errors == []
    assert [result.outcome for result in results] == ["delivered"]
    assert results[0].delivered == ("reused-id",)
    assert not (Path(queue) / "inbox/reused-id.json").exists()
    assert fake.submitted == []


def test_unknown_metadata_survives_ownership_and_session_updates_without_a_wrapper(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _ = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    path = tmp_path / "registry/agents/worker/agent.json"
    record = json.loads(path.read_text())
    record["future_metadata"] = {"nested": [1, "preserve"]}
    agent._atomic_json(str(path), record)
    manager.pause("worker")
    manager.bind_session("worker", "session-1")
    saved = json.loads(path.read_text())
    assert saved["future_metadata"] == record["future_metadata"]
    assert "_unknown" not in saved
    assert manager.status("worker")["future_metadata"] == record["future_metadata"]
    invalid = manager.get("worker")
    invalid._unknown["paused"] = False
    with pytest.raises(AgentDeliveryError, match="conflicts"):
        manager._save(invalid)


def test_stop_refuses_native_identity_replacement_during_output_capture(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    original_read = fake.read

    def read(pane_id: str, *, source: str, lines: int) -> str:
        monkeypatch.setattr(fake, "agent_pane", lambda _: "w1:replacement")
        return original_read(pane_id, source=source, lines=lines)

    monkeypatch.setattr(fake, "read", read)
    with pytest.raises(HerdrUnavailable, match="no longer owns"):
        manager.stop("worker")
    assert not fake.closed
    assert manager.get("worker").lifecycle == "running"


def prepare_revive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, harness: str = "codex",
    profile: str | None = None, model: str | None = None,
    harness_args: tuple[str, ...] = (), environment: tuple[str, ...] = (),
) -> tuple[ManagedAgents, FakeManagedClient, AgentRecord]:
    """Model two distinct runtimes and positive old-process death, not a failed probe."""
    manager, fake = setup(tmp_path, monkeypatch)
    if harness == "muse":
        original_custom = fake.start_pane_agent

        def custom(
            name: str, kind: str, pane_id: str, arguments: tuple[str, ...], *, timeout: float,
            on_observed: Callable[[CustomProcessIdentity], None] | None = None,
            hooks_trust: str | None = None,
            on_hooks_trust: object = None,
            on_hooks_trust_refused: object = None,
        ) -> CustomProcessIdentity:
            fake.custom_identity = replace(fake.custom_identity, pid=200 + fake.serial,
                                           starttime_ticks=200 + fake.serial)
            identity = original_custom(name, kind, pane_id, arguments, timeout=timeout, on_observed=on_observed, hooks_trust=hooks_trust,
                on_hooks_trust=on_hooks_trust, on_hooks_trust_refused=on_hooks_trust_refused)
            conversation = arguments[-1] if len(arguments) >= 2 and arguments[-2] == "resume" else "muse-native"
            fake.infos[pane_id] = replace(fake.infos[pane_id], session_agent="muse", session_value=conversation)
            return identity

        monkeypatch.setattr(fake, "start_pane_agent", custom)
    # #1822: a revivable launch carries its harness's bypass flag.
    bypass = {
        "claude": ("--dangerously-skip-permissions",),
        "codex": ("--yolo",),
        "muse": ("--approval-mode=never",),
    }.get(harness, ())
    if not any(flag in harness_args for flag in bypass):
        harness_args = (*harness_args, *bypass)
    manager.start("worker", cwd=str(tmp_path), harness=harness, profile=profile,
                  model=model, harness_args=harness_args, environment=environment)
    old = manager.get("worker")
    assert old.native_session is not None and old.pane_id is not None
    process = old.harness_anchor if old.adapter == "herdr" else old.custom_process_identity
    assert process is not None

    def liveness(expected: CustomProcessIdentity) -> Literal["alive", "dead", "unknown"]:
        return "dead" if expected == process else "alive"

    monkeypatch.setattr(fake, "process_liveness", liveness, raising=False)
    original_info = fake.pane_info

    def info(pane_id: str) -> AgentPaneInfo:
        if not any(pane.pane_id == pane_id for pane in fake.presentations):
            raise HerdrUnavailable('pane get: {"error":{"code":"pane_not_found"}}')
        return original_info(pane_id)

    monkeypatch.setattr(fake, "pane_info", info)
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent=None, status="unknown",
                                      session_agent=None, session_value=None)
    fake.custom_running = False
    return manager, fake, old


def registry_bytes(registry: Path) -> dict[str, bytes]:
    return {str(path.relative_to(registry)): path.read_bytes()
            for path in registry.rglob("*") if path.is_file()}


def _record_session_disagreement(record: AgentRecord, top: str, spec_session: str) -> None:
    """Make the top field and launch spec name different conversations.

    ``session_value`` and ``resume`` stay aligned with the top field, so
    record loading accepts the row and only the spec disagrees (#1603
    agentctl-orphaned-harness).
    """
    assert record.native_session is not None
    spec = record.launch_spec
    assert spec is not None
    record.native_session = {**record.native_session, "value": top}
    record.session_agent, record.session_value, record.resume = record.harness, top, top
    record.goal_session_id = None
    record.set_launch_spec({**spec, "native_session": {
        "agent": record.harness, "value": spec_session, "source": "observed"}})


def _record_top_absent_selectors(
    record: AgentRecord, session_value: str | None, resume: str | None,
    goal_session_id: str | None, spec_session: str | None,
) -> None:
    """Drop the top field and leave only the named selectors (#1603
    agentctl-orphaned-harness)."""
    spec = record.launch_spec
    assert spec is not None
    record.native_session = None
    record.session_agent = record.harness if session_value is not None else None
    record.session_value, record.resume = session_value, resume
    record.goal_session_id = goal_session_id
    record.set_launch_spec({**spec, "native_session": (
        None if spec_session is None else {
            "agent": record.harness, "value": spec_session, "source": "observed"})})


def _set_spec_session(
    record: AgentRecord, session: str | None, source: str = "caller",
) -> None:
    spec = record.launch_spec
    assert spec is not None
    record.set_launch_spec({**spec, "native_session": (
        None if session is None else {
            "agent": record.harness, "value": session, "source": source})})


@pytest.mark.parametrize("shape", ["top-wrong", "spec-wrong"])
def test_revive_refuses_a_native_session_disagreement_naming_both_ids(
    shape: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: revive preferred the spec
    # silently, so one shape resumed the right conversation by luck and
    # the reverse resumed the wrong one. A new plan refuses either way.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.native_session is not None
    correct = old.native_session["value"]
    top, spec_session = (
        ("top-wrong-session", correct) if shape == "top-wrong"
        else (correct, "spec-wrong-session"))
    _record_session_disagreement(old, top, spec_session)
    manager._save(old)

    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked", plan
    assert top in str(plan["reason"]) and spec_session in str(plan["reason"])
    with pytest.raises(AgentDeliveryError) as refused:
        manager.revive("worker")
    assert top in str(refused.value) and spec_session in str(refused.value)
    assert len(fake.launched) == 1 and fake.closed == []
    assert not list((manager.registry / ".revives").glob("*.json"))


@pytest.mark.parametrize("shape", [
    "session-and-resume", "session-only", "resume-only", "goal-only",
    "session-vs-resume",
])
def test_revive_refuses_a_top_absent_session_disagreement_naming_both_ids(
    shape: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: comparing only the top field with
    # the spec missed a native_session of None, so revive silently took
    # the spec's conversation over session_value and resume. Every
    # recorded selector must agree, including goal_session_id, the
    # asserted form binding and ownership already count, and the two
    # top fields with no spec session at all.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded, other = old.native_session["value"], "other-session"
    selectors: dict[str, tuple[str | None, str | None, str | None, str | None]] = {
        "session-and-resume": (recorded, recorded, None, other),
        "session-only": (recorded, None, None, other),
        "resume-only": (None, recorded, None, other),
        "goal-only": (None, None, recorded, other),
        "session-vs-resume": (recorded, other, None, None),
    }
    _record_top_absent_selectors(old, *selectors[shape])
    manager._save(old)

    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked", plan
    assert recorded in str(plan["reason"]) and other in str(plan["reason"])
    with pytest.raises(AgentDeliveryError) as refused:
        manager.revive("worker")
    assert recorded in str(refused.value) and other in str(refused.value)
    if shape == "goal-only":
        assert "goal_session_id" in str(plan["reason"])
        assert "goal_session_id" in str(refused.value)
    assert len(fake.launched) == 1 and fake.closed == []
    assert not list((manager.registry / ".revives").glob("*.json"))


@pytest.mark.parametrize("harness", ["codex", "claude", "muse"])
def test_revive_resumes_exact_conversation_and_keeps_its_queue(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness=harness, model="chosen")
    old.goal, old.goal_message_id, old.goal_delivery = "finish the review", "old-task", "old-delivery"
    old.goal_session_id, old.goal_messages = old.native_session["value"] if old.native_session else None, {"old-task": "old-delivery"}
    old.paused = True
    old._unknown["future_metadata"] = {"preserve": True}
    manager._save(old)
    queue = manager._directory("worker") / "queue"
    agent.enqueue(str(queue), "queued while dead", message_id="pending-task")
    quarantine = queue / "quarantine"
    quarantine.mkdir(mode=0o700)
    agent._atomic_json(str(quarantine / "uncertain.json"), {"state": "possibly_submitted", "text": "ambiguous old input"})
    old_files = registry_bytes(manager._directory("worker"))

    result = manager.revive("worker", expected_token=old.token)

    new = manager.get("worker")
    archive = Path(str(result["archive"]))
    assert result["revived"] is True and result["previous_token"] == old.token
    assert result["pane_closed"] is True and result["tab_closed"] is True
    assert old.native_session is not None
    assert new.token != old.token and new.resume == old.native_session["value"]
    assert new.native_session is not None and new.native_session["value"] == new.resume
    assert new.model == old.model and new.paused is True and new.goal == old.goal
    assert new.goal_message_id is None and new.goal_delivery is None and new.goal_messages == {} and new.goal_session_id is None
    assert new._unknown["future_metadata"] == {"preserve": True} and new._unknown["revived_from"] == old.token
    assert new.pane_id != old.pane_id and fake.closed == [old.tab_id]
    assert len(fake.launched) == 2
    # Carried, never archived (#1413): the prompt queued while dead keeps its id in the
    # new generation's inbox. This agent is paused for human input, so the automated
    # drain correctly leaves it pending instead of typing it or archiving it.
    assert result["queued_pending"] == ["pending-task"], result
    assert result["queued_delivered"] == [], result
    assert result["archived_prompts"] == [], result
    assert "queued while dead" not in fake.submitted
    new_queue = manager._directory("worker") / "queue"
    assert (new_queue / "inbox" / "pending-task.json").is_file()
    for path, content in old_files.items():
        if path != "agent.json" and not path.startswith("queue/inbox"):
            assert (archive / path).read_bytes() == content
    archived = json.loads((archive / "agent.json").read_text())
    expected = json.loads(old_files["agent.json"])
    expected["lifecycle"] = "stopped"
    assert archived == expected
    assert not list((manager.registry / ".revives").glob("*.json"))
    arguments = tuple(new.arguments)
    if harness == "claude":
        assert arguments[:2] == ("--resume", new.resume) and "--session-id" not in arguments
    elif harness == "muse":
        assert arguments[-2:] == ("resume", new.resume)


def _settings_profile(tmp_path: Path) -> Path:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    path = directory / "profiles.json"
    path.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": {
        "claude-recovery": {"harness": "claude", "mode": "interactive", "model": "opus",
                            "argv": ["--dangerously-skip-permissions"], "env": {}},
    }}), encoding="utf-8")
    path.chmod(0o600)
    return path


def _gain_settings(path: Path) -> None:
    config = json.loads(path.read_text(encoding="utf-8"))
    config["profiles"]["claude-recovery"]["argv"] = [
        "--dangerously-skip-permissions", "--settings", "/private/lane-settings.json"]
    path.write_text(json.dumps(config), encoding="utf-8")
    path.chmod(0o600)


def test_revive_carries_settings_the_profile_gained_after_launch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1928 incident shape, Python edition: a lane launched before its
    # profile gained `--settings` is revived after the edit and carries
    # it; the refresh report names flags only, never their values.
    path = _settings_profile(tmp_path)
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    _gain_settings(path)
    drift = cast(dict[str, object], manager.status("worker")["profile_drift"])
    assert drift["fields"] == ["argv"]
    plan = manager.revive("worker", dry_run=True)
    plan_refresh = cast(dict[str, object], plan["profile_refresh"])
    assert plan["action"] == "revive" and plan_refresh["flags"] == ["--settings"], plan
    assert "lane-settings" not in json.dumps(plan_refresh)
    result = manager.revive("worker", expected_token=old.token)
    result_refresh = cast(dict[str, object], result["profile_refresh"])
    assert result_refresh["flags"] == ["--settings"], result
    assert "lane-settings" not in json.dumps(result_refresh)
    new = manager.get("worker")
    assert any(pair == ("--settings", "/private/lane-settings.json")
               for pair in zip(new.arguments, new.arguments[1:], strict=False))
    assert new.launch_spec is not None
    spec_argv = [str(value) for value in cast(list[object], new.launch_spec["argv"])]
    assert any(pair == ("--settings", "/private/lane-settings.json")
               for pair in zip(spec_argv, spec_argv[1:], strict=False))
    assert "profile_drift" not in manager.status("worker")


def test_restart_carries_settings_the_profile_gained_after_launch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1928: a plain restart refreshes through its revive.
    path = _settings_profile(tmp_path)
    manager, _fake, _old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    _gain_settings(path)
    result = manager.restart("worker")
    assert result["action"] == "restarted", result
    assert result["profile_refresh"] == ["argv"], result
    new = manager.get("worker")
    assert any(pair == ("--settings", "/private/lane-settings.json")
               for pair in zip(new.arguments, new.arguments[1:], strict=False))


def _live_model_failure_pane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[ManagedAgents, FakeManagedClient, AgentRecord]:
    # #2838 agentctl-model-failure-idle: a live Muse pane whose turn
    # ended on a model failure, while Herdr still reports working.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    process = old.harness_anchor if old.adapter == "herdr" else old.custom_process_identity
    assert process is not None
    alive = {"value": True}
    monkeypatch.setattr(
        fake, "process_liveness",
        lambda expected: "alive" if alive["value"] and expected == process else "dead",
        raising=False)
    fake.custom_running = True
    session = old.native_session["value"] if old.native_session else "muse-native"
    fake.infos[old.pane_id] = replace(
        fake.infos[old.pane_id], agent="muse", status="working",
        session_agent="muse", session_value=session)
    rule = "─" * 80
    screen = (
        "  End every turn with one verdict line.\n\n  context compaction cancelled\n\n"
        "◆ model failed: model `model-a` does not exist or you lack access [request_id=req-1]\n\n"
        f"{rule}\n❯\n{rule}\nmain · ↓ to select\n"
        "└ ◆ Watch build END  watching   39h 14m 00s\n"
        "  model-a-preview · max · ctx 84% · /home/user/work · YOLO\n"
    )
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    original_send_text = fake.send_text

    def send_text(pane_id: str, text: str, *, expect_terminal: str | None = None) -> None:
        original_send_text(pane_id, text, expect_terminal=expect_terminal)
        if text == "/exit":
            alive["value"] = False
            fake.custom_running = False
            fake.custom_at_idle_shell = True

    monkeypatch.setattr(fake, "send_text", send_text)
    return manager, fake, old


def test_restart_when_idle_exits_a_model_failure_pane_herdr_calls_working(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The verified status decides restart idle, so the pane exits. The
    # watching monitor is a live panel item (#2838 P1c), so the operator
    # confirms it stale and the report names it.
    manager, _fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)
    assert result["action"] == "restarted", result
    assert result["stopped_background_items"] == [
        "Watch build END (watching monitor)"], result


def test_restart_takes_the_operation_lock_the_rust_edition_takes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3437 review. The guide said one fresh or restart operation
    # runs on a lane at a time, but the lock had two callers and
    # both were Rust, so a Python restart could enter during a
    # Rust restart's idle wait. The same file, held the way Rust
    # holds it, refuses this restart before any input now.
    manager, fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    locks = tmp_path / "registry" / "locks"
    locks.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(locks / "worker.operation.lock", os.O_CREAT | os.O_RDWR, 0o600)
    submitted = list(fake.submitted)
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with pytest.raises(AgentDeliveryError, match="already running"):
            manager.restart(
                "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)
        assert fake.submitted == submitted
    finally:
        os.close(descriptor)
    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)
    assert result["action"] == "restarted", result


def test_restart_refuses_live_panel_items_and_the_flag_records_them(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838 agentctl-model-failure-idle (P1c): a running shell, a
    # watching monitor, and a collapsed row are captured by name before
    # /exit. Without the flag nothing is exited; with it the report and
    # the re-arm notice name every item. A finished row and a panel in
    # scrollback are not items.
    from agentctl.background_panel import background_items
    rule = "─" * 80
    screen = (
        f"◆ Waiting on the gate.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n"
        "├ ◈ Run the gate  running   19s\n"
        "├ ◆ Watch build END  watching   39h 14m 00s\n"
        "├ ◆ Old shell  ran 18s, exit 0      20s\n"
        "└ +2\n  model-a-preview · max · /home/user/work · YOLO\n"
    )
    items = [
        "Run the gate (running shell)",
        "Watch build END (watching monitor)",
        "+2 more panel item(s) the panel does not name (state not shown)",
    ]
    assert [item.label() for item in background_items(screen)] == items
    stale = screen + "◆ Later work\n◆ More\n❯\n  model-a · max · /work · YOLO\n"
    assert background_items(stale) == []
    manager, fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    with pytest.raises(AgentDeliveryError) as refused:
        manager.restart("worker", wait_timeout=5)
    for named in (*items, "--stop-background-tasks", "nothing was exited"):
        assert named in str(refused.value), refused.value
    assert "/exit" not in fake.submitted
    assert "/exit" not in fake.staged.values()
    result = manager.restart(
        "worker", wait_timeout=5, stop_background_tasks=True)
    assert result["stopped_background_items"] == items, result
    texts = "".join(
        path.read_text(errors="replace")
        for path in Path(manager._queue("worker")).rglob("*") if path.is_file())
    assert "re-arm what is still wanted" in texts, texts
    for item in items:
        assert item in texts, texts


def test_restart_names_a_live_subagent_and_fails_closed_on_unknown_rows(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838: the recorded stateless sub-agent row, under a parent
    # since gone idle, is a live panel item, and a row in no recorded
    # shape is failed closed on. The state is read from the right,
    # before the duration, so a title with its own double-space state
    # field keeps it and a finished row stays finished.
    from agentctl.background_panel import background_items
    rule = "─" * 80

    def panel(rows: str) -> str:
        return (
            f"◆ Waiting.\n{rule}\n❯\n{rule}\nmain · ↓ to select\n{rows}"
            "  model-a-preview · max · /home/user/work · YOLO\n"
        )

    for rows, labels in [
        ("└ ◆ Keep  running  jobs honest  watching  5s\n",
         ["Keep  running  jobs honest (watching monitor)"]),
        ("└ ◆ Keep  watching  jobs honest  running  5s\n",
         ["Keep  watching  jobs honest (running shell)"]),
        ("└ ◆ Keep  running  jobs  ran 3s, exit 0  20s\n", []),
        ("└ ◇ counter ·3  shared · count files  ran 3s, exit 0  5s\n", []),
        ("└ ◆ Mystery item  paused  5s\n",
         ["Mystery item  paused (unrecognised panel item, state not shown)"]),
    ]:
        assert [item.label() for item in background_items(panel(rows))] == labels
    recorded = (
        Path(__file__).resolve().parents[2]
        / "rs/agentctl/testdata/muse-busy/muse-subagent-panel.txt"
    ).read_text()
    row = next(
        line for line in recorded.splitlines()
        if line.startswith("└ ◇ counter ·3"))
    screen = panel(f"├{row[1:]}\n└ ◆ Mystery item  paused  5s\n")
    items = [item.label() for item in background_items(screen)]
    assert items[0].startswith("counter ·3  shared · Run the shell command"), items
    assert items[0].endswith("(live sub-agent)"), items
    assert items[1] == "Mystery item  paused (unrecognised panel item, state not shown)"
    manager, fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "read", lambda *_args, **_kwargs: screen)
    with pytest.raises(AgentDeliveryError) as refused:
        manager.restart("worker", wait_timeout=5)
    for named in (*items, "--stop-background-tasks", "nothing was exited"):
        assert named in str(refused.value), refused.value
    assert "/exit" not in fake.submitted
    result = manager.restart(
        "worker", wait_timeout=5, stop_background_tasks=True)
    assert result["stopped_background_items"] == items, result


def test_restart_launches_the_recorded_override_and_clears_resolved(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838: the override is visible before the restart, the relaunched
    # vector names it, and the withdrawn resolved model does not survive
    # capture (no journal is readable, so the declared model stands).
    manager, _fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    old.resolved_model = "model-a"
    old.model_override = "model-second"
    old.runtime_home = str(tmp_path / "empty-home")
    manager._save(old)
    monkeypatch.setenv("HOME", str(tmp_path / "empty-home"))
    monkeypatch.setenv("XDG_DATA_HOME", str(tmp_path / "empty-home" / ".local" / "share"))
    args = cast(list[str], manager.status("worker", show_argv=True)["effective_args"])
    assert args[args.index("--model") + 1] == "model-second"
    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)
    assert result["action"] == "restarted", result
    record = manager.get("worker")
    assert record.arguments[record.arguments.index("--model") + 1] == "model-second"
    assert record.resolved_model is None
    assert manager.status("worker")["effective_model"] == "model-second"


def test_restart_refuses_a_live_pane_with_a_queued_prompt(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838 agentctl-model-failure-idle: idle also means an empty
    # agentctl queue, in the lanes prompts really wait in.
    manager, fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    agent.enqueue(manager._queue("worker"), "still waiting", message_id="m-queued")
    with pytest.raises(AgentDeliveryError, match=r"1 prompt\(s\) queued"):
        manager.restart("worker", wait_timeout=5)
    assert "/exit" not in fake.submitted
    assert "/exit" not in fake.staged.values()


@pytest.mark.parametrize("change", ["pane", "token", "session"])
def test_restart_refuses_when_the_record_changes_during_the_idle_proof(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838 agentctl-model-failure-idle: the proof is bound to the
    # captured pane and generation, so a move or a reused registration
    # refuses instead of exiting whatever the capture pointed at. The
    # captured session is bound too (#1603 agentctl-orphaned-harness).
    manager, fake, _old = _live_model_failure_pane(tmp_path, monkeypatch)
    screen = fake.read
    changed = {"value": False}

    def read(pane_id: str, *, source: str, lines: int) -> str:
        if not changed["value"]:
            changed["value"] = True
            current = manager.get("worker")
            if change == "pane":
                current.pane_id = "w9:p9"
            elif change == "session":
                _record_top_absent_selectors(
                    current, None, None, "goal-only-session", None)
            else:
                current.token = "replacement-generation"
            manager._save(current)
        return screen(pane_id, source=source, lines=lines)

    monkeypatch.setattr(fake, "read", read)
    with pytest.raises(AgentDeliveryError, match="captured generation"):
        manager.restart("worker", when_idle=True, wait_timeout=5)
    assert "/exit" not in fake.submitted
    assert "/exit" not in fake.staged.values()


def test_restart_refuses_a_journal_that_lands_during_the_idle_wait(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The entry pin check holds no lock and the wait can run an
    # hour, while `_load` knows only revive and rename journals. A
    # Rust switch claiming its journal in that window used to meet
    # a `/exit` typed beside it, and the revive refused afterwards
    # with the harness already out. The final proof now holds the
    # lifecycle lock through the exit, so the journal refuses it.
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    screen = fake.read
    landed = {"value": False}

    def read(pane_id: str, *, source: str, lines: int) -> str:
        if not landed["value"]:
            landed["value"] = True
            directory = manager.registry / ".restarts"
            directory.mkdir(mode=0o700)
            path = directory / f"{old.token}.json"
            path.write_text(json.dumps({
                "schema": "agentctl-restart/v1", "name": "worker",
                "old_token": old.token, "session": "session-1",
                "started_at": 1.0, "phase": "exiting",
            }), encoding="utf-8")
            os.chmod(path, 0o600)
        return screen(pane_id, source=source, lines=lines)

    monkeypatch.setattr(fake, "read", read)
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        manager.restart(
            "worker", when_idle=True, wait_timeout=5,
            stop_background_tasks=True)
    assert "/exit" not in fake.submitted
    assert "/exit" not in fake.staged.values()
    assert (manager.registry / ".restarts" / f"{old.token}.json").exists()


@pytest.mark.parametrize(
    "top_absent", [False, True], ids=["top-present", "top-absent"])
def test_restart_refuses_a_native_session_disagreement_before_any_input(
    top_absent: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: Python restart has no revive
    # preflight, so checking only in revive would exit the live harness
    # first and refuse afterwards. With the top field absent it exited
    # and then revived the spec's conversation over session_value and
    # resume, so that shape refuses before any input too.
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.native_session is not None
    top = old.native_session["value"]
    if top_absent:
        _record_top_absent_selectors(old, top, top, None, "spec-wrong-session")
    else:
        _record_session_disagreement(old, top, "spec-wrong-session")
    manager._save(old)
    submitted, staged, keys = list(fake.submitted), dict(fake.staged), list(fake.keys_sent)

    with pytest.raises(AgentDeliveryError) as refused:
        manager.restart("worker", wait_timeout=5, stop_background_tasks=True)

    assert top in str(refused.value) and "spec-wrong-session" in str(refused.value)
    assert fake.submitted == submitted and fake.staged == staged
    assert fake.keys_sent == keys


def test_revive_refuses_a_sole_differing_goal_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: goal_session_id never selects the
    # conversation, but it still vetoes alone. A goal left behind by a
    # rebind written before the writer aligned it is, on disk, the same
    # shape as a record whose other fields were rewritten wrongly, so a
    # dead record is not silently healed by majority.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    _record_session_disagreement(old, recorded, recorded)
    old.goal_session_id = "goal-only-session"
    manager._save(old)

    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked", plan
    assert "goal_session_id" in str(plan["reason"])
    assert recorded in str(plan["reason"]) and "goal-only-session" in str(plan["reason"])
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_a_sole_goal_session_refuses_a_discovered_conversation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: a disagreement needs two ids, so
    # it cannot see a sole veto-only goal pin. Discovery by cwd must not
    # then choose another conversation for a new revive plan.
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    _record_top_absent_selectors(old, None, None, "goal-session", None)
    manager._save(old)
    monkeypatch.setattr(
        recovery, "_discover_muse_session", lambda _record: "discovered-session")

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "blocked", plan
    assert "goal_session_id" in str(plan["reason"])
    assert "goal-session" in str(plan["reason"])
    assert "discovered-session" in str(plan["reason"])
    with pytest.raises(AgentDeliveryError, match="goal_session_id"):
        manager.revive("worker")
    assert len(fake.launched) == 1 and fake.closed == []
    assert not list((manager.registry / ".revives").glob("*.json"))


def test_revive_pins_a_goal_only_discovery_for_the_whole_transaction(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the goal check discovered one
    # conversation and the candidate discovered again, so a neighbour
    # session becoming newest between them was resumed and the goal
    # pin cleared. The plan's choice is the only discovery.
    from agentctl import revive as recovery
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    _record_top_absent_selectors(old, None, None, "goal-session", None)
    manager._save(old)
    discoveries: list[str] = []

    def discover(_record: AgentRecord) -> str:
        discoveries.append("goal-session" if not discoveries else "other-session")
        return discoveries[-1]

    monkeypatch.setattr(recovery, "_discover_muse_session", discover)

    result = manager.revive("worker")

    assert result["revived"] is True, result
    assert discoveries == ["goal-session"]
    revived = manager.get("worker")
    assert revived.native_session is not None
    assert revived.native_session["value"] == revived.resume == "goal-session"
    assert revived.arguments[-2:] == ["resume", "goal-session"]


def test_revive_dry_runs_name_the_planned_and_candidate_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: fresh and abandoned revives
    # are Rust-only and this edition invents no auto-fresh session,
    # but its plan row still ignored the session a policy discovered
    # and the candidate a journal launched, naming only a top field
    # this record does not have.
    from agentctl import revive as recovery
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    _record_top_absent_selectors(old, None, None, "goal-session", None)
    manager._save(old)
    discovered = ["goal-session"]
    monkeypatch.setattr(
        recovery, "_discover_muse_session", lambda _record: discovered[0])

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "revive", plan
    # Discovery is observed, even though the goal pin it agrees with
    # was asserted; the candidate launched below is the asserted copy.
    assert plan["native_session"] == {
        "schema": "agentctl-native-session/v1", "agent": "muse",
        "value": "goal-session", "source": "observed"}
    write = recovery._write_journal

    def interrupt(journal_manager: ManagedAgents, journal: dict[str, object]) -> None:
        if journal["phase"] == "ready":
            raise AgentDeliveryError("interrupted before ready publication")
        write(journal_manager, journal)

    monkeypatch.setattr(recovery, "_write_journal", interrupt)
    with pytest.raises(AgentDeliveryError, match="interrupted before ready publication"):
        manager.revive("worker")
    discovered[0] = "other-session"
    before = registry_bytes(manager.registry)

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "recover", plan
    # The candidate's own structured pin, not a source inferred from
    # the old record: the old goal-only record selects nothing a
    # revive can resume, so inference downgraded this to observed.
    assert plan["native_session"] == {
        "schema": "agentctl-native-session/v1", "agent": "muse",
        "value": "goal-session", "source": "asserted"}
    assert registry_bytes(manager.registry) == before
    monkeypatch.setattr(recovery, "_write_journal", write)
    assert manager.revive("worker", expected_token=old.token)["revived"] is True
    revived = manager.get("worker")
    assert revived.native_session is not None
    assert revived.native_session["value"] == revived.resume == "goal-session"


@pytest.mark.parametrize(("shape", "source"), [
    ("session-only", "observed"),
    ("resume-only", "asserted"),
    ("spec-observed", "observed"),
    ("spec-caller", "asserted"),
    ("spec-argv", "asserted"),
    ("session-spec-caller", "observed"),
    ("resume-spec-observed", "asserted"),
])
def test_revive_dry_run_keeps_the_chosen_session_provenance(
    shape: str, source: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the plan row inferred a source
    # from whether the old record still selected the pinned id, so a
    # sole observed session_value was upgraded to asserted, and the
    # policy then called every spec selector asserted while an
    # unpinned row kept a spec-observed session observed. The pin
    # reuses that fallback, as in the Rust edition: caller and argv
    # spec sources are asserted, and a reported session or resume
    # naming the spec's conversation keeps the fallback's provenance.
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    selectors: dict[str, tuple[str | None, str | None, str | None, str | None]] = {
        "session-only": (recorded, None, None, None),
        "resume-only": (None, recorded, None, None),
        "spec-observed": (None, None, None, recorded),
        "spec-caller": (None, None, None, recorded),
        "spec-argv": (None, None, None, recorded),
        "session-spec-caller": (recorded, None, None, recorded),
        "resume-spec-observed": (None, recorded, None, recorded),
    }
    _record_top_absent_selectors(old, *selectors[shape])
    spec_source = {
        "spec-observed": "observed", "spec-caller": "caller",
        "spec-argv": "argv", "session-spec-caller": "caller",
        "resume-spec-observed": "observed",
    }.get(shape)
    if spec_source is not None:
        _set_spec_session(old, recorded, spec_source)
    manager._save(old)

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "revive", plan
    assert plan["native_session"] == {
        "schema": "agentctl-native-session/v1", "agent": old.harness,
        "value": recorded, "source": source}


@pytest.mark.parametrize("shape", ["spec", "profile-spec", "profile-spec-null"])
def test_revive_dry_run_keeps_an_observed_top_session_beside_a_spec(
    shape: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the Rust launch plan called a
    # spec's conversation asserted even when the top field had observed
    # that same conversation, and a profile refresh first copied the
    # top field into a null spec session as asserted. A spec or its
    # refresh changes the launch policy, not that provenance.
    if shape == "spec":
        manager, _fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    else:
        path = _settings_profile(tmp_path)
        manager, _fake, old = prepare_revive(
            tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
            model="opus", harness_args=("--dangerously-skip-permissions",))
        _gain_settings(path)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    old.native_session = {**old.native_session, "source": "observed"}
    old.session_agent = old.session_value = old.resume = old.goal_session_id = None
    _set_spec_session(old, None if shape == "profile-spec-null" else recorded)
    manager._save(old)

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "revive", plan
    assert plan["native_session"] == {
        "schema": "agentctl-native-session/v1", "agent": "claude",
        "value": recorded, "source": "observed"}
    if shape != "spec":
        assert "profile_refresh" in plan, plan


@pytest.mark.parametrize(("shape", "source"), [
    ("session-only", "observed"),
    ("resume-only", "asserted"),
    ("spec-observed", "observed"),
    ("spec-caller", "asserted"),
    ("spec-argv", "asserted"),
    ("goal-only", None),
    ("session-vs-resume", None),
    ("incomplete-provider", None),
])
def test_unpinned_revive_rows_name_the_recorded_session(
    shape: str, source: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: a blocked or skipped row has no
    # launch-plan pin, but this edition named only the top field while
    # the Rust edition fell back to the record's reported session,
    # resume or launch spec. The spec's caller and argv sources are
    # asserted in the top field's vocabulary; a veto-only goal, a
    # flat-field contradiction and an incomplete provider name none,
    # and no row discovers a session for the document alone.
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    selectors: dict[str, tuple[str | None, str | None, str | None, str | None]] = {
        "session-only": (recorded, None, None, None),
        "resume-only": (None, recorded, None, None),
        "spec-observed": (None, None, None, recorded),
        "spec-caller": (None, None, None, recorded),
        "spec-argv": (None, None, None, recorded),
        "goal-only": (None, None, recorded, None),
        "session-vs-resume": (recorded, "other-session", None, None),
        "incomplete-provider": (None, recorded, None, None),
    }
    _record_top_absent_selectors(old, *selectors[shape])
    if shape.startswith("spec-"):
        _set_spec_session(old, recorded, shape.removeprefix("spec-"))
    if shape == "incomplete-provider":
        old.session_agent = old.harness
    old.harness_identity = old.anchor_rule = None
    manager._save(old)
    expected = None if source is None else {
        "schema": "agentctl-native-session/v1", "agent": old.harness,
        "value": recorded, "source": source}

    blocked = manager.revive("worker", dry_run=True)
    assert blocked["action"] == "blocked", blocked
    assert blocked["native_session"] == expected, blocked
    old.lifecycle = "stopped"
    manager._save(old)
    skipped = manager.revive("worker", dry_run=True)
    assert skipped["action"] == "skip", skipped
    assert skipped["native_session"] == expected, skipped


@pytest.mark.parametrize("harness", ["claude", "codex"])
def test_restart_a_derived_only_session_refuses_before_any_input(
    harness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: no selector records the running
    # argv's session and this edition discovers none for Claude or
    # Codex, so restart exited the harness and revive then stranded it.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness=harness)
    assert old.pane_id is not None
    _record_top_absent_selectors(old, None, None, None, None)
    manager._save(old)
    fake.infos[old.pane_id] = replace(
        fake.infos[old.pane_id], agent=harness, status="idle",
        session_agent=None, session_value=None)
    fake.custom_at_idle_shell = True
    monkeypatch.setattr(
        fake, "foreground_session", lambda _pane, _harness: "running-session")
    submitted, staged, keys = list(fake.submitted), dict(fake.staged), list(fake.keys_sent)

    with pytest.raises(AgentDeliveryError, match="no usable native conversation"):
        manager.restart("worker", wait_timeout=5)

    assert fake.submitted == submitted and fake.staged == staged
    assert fake.keys_sent == keys


def test_restart_a_derived_only_muse_refuses_another_discovered_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the planned conversation is a
    # selector restart must agree with before the exit, not a
    # discovery revive makes once the running harness is gone.
    from agentctl import revive as recovery
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.pane_id is not None
    _record_top_absent_selectors(old, None, None, None, None)
    manager._save(old)
    fake.infos[old.pane_id] = replace(
        fake.infos[old.pane_id], session_agent="muse", session_value="running-session")
    monkeypatch.setattr(
        fake, "foreground_session", lambda _pane, _harness: "running-session")
    monkeypatch.setattr(
        recovery, "_discover_muse_session", lambda _record: "other-session")
    submitted, staged, keys = list(fake.submitted), dict(fake.staged), list(fake.keys_sent)

    with pytest.raises(AgentDeliveryError) as refused:
        manager.restart("worker", wait_timeout=5, stop_background_tasks=True)

    assert "running-session" in str(refused.value)
    assert "other-session" in str(refused.value)
    assert "bind-session" in str(refused.value)
    assert fake.submitted == submitted and fake.staged == staged
    assert fake.keys_sent == keys


def test_restart_pins_a_derived_only_muse_session_through_the_exit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: agreeing with discovery before
    # the exit is not enough while the idle wait can let a neighbour
    # become newest; the planned session itself is what revive resumes.
    from agentctl import revive as recovery
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.pane_id is not None
    _record_top_absent_selectors(old, None, None, None, None)
    manager._save(old)
    fake.infos[old.pane_id] = replace(
        fake.infos[old.pane_id], session_agent="muse", session_value="running-session")
    monkeypatch.setattr(
        fake, "foreground_session", lambda _pane, _harness: "running-session")
    discoveries: list[str] = []

    def discover(_record: AgentRecord) -> str:
        discoveries.append("running-session" if not discoveries else "other-session")
        return discoveries[-1]

    monkeypatch.setattr(recovery, "_discover_muse_session", discover)

    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)

    assert result["action"] == "restarted" and result["session"] == "running-session", result
    assert discoveries == ["running-session"]
    restarted = manager.get("worker")
    assert restarted.native_session is not None
    assert restarted.native_session["value"] == restarted.resume == "running-session"
    assert restarted.arguments[-2:] == ["resume", "running-session"]


@pytest.mark.parametrize("shape", ["goal-only", "spec-only"])
def test_restart_counts_a_goal_or_spec_session_before_any_input(
    shape: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: restart read only the top field,
    # session_value and resume, so a running argv naming another id
    # exited the harness before revive saw the goal or spec session. A
    # sole goal pin has no session revive can resume at all.
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    _record_top_absent_selectors(
        old, None, None,
        recorded if shape == "goal-only" else None,
        recorded if shape == "spec-only" else None)
    manager._save(old)
    monkeypatch.setattr(
        fake, "foreground_session", lambda _pane, _harness: "other-session")
    submitted, staged, keys = list(fake.submitted), dict(fake.staged), list(fake.keys_sent)

    with pytest.raises(AgentDeliveryError) as refused:
        manager.restart("worker", wait_timeout=5, stop_background_tasks=True)

    assert recorded in str(refused.value)
    assert ("goal_session_id" if shape == "goal-only" else "other-session") in str(refused.value)
    assert fake.submitted == submitted and fake.staged == staged
    assert fake.keys_sent == keys


def test_restart_resumes_a_spec_only_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: the launch spec is a session
    # revive resumes, so restart must not call it unknown when the
    # running argv names none.
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.native_session is not None
    recorded = old.native_session["value"]
    _record_top_absent_selectors(old, None, None, None, recorded)
    manager._save(old)
    monkeypatch.setattr(fake, "foreground_session", lambda _pane, _harness: None)

    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)

    assert result["action"] == "restarted" and result["session"] == recorded, result
    restarted = manager.get("worker")
    assert restarted.native_session is not None
    assert restarted.native_session["value"] == restarted.resume == recorded


def test_restart_after_a_new_conversation_rebind_with_a_bound_goal_session(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1603 agentctl-orphaned-harness: bind-session records the asserted
    # conversation in goal_session_id, so an authorised new-conversation
    # rebind that moved every other selector left the agent
    # unrestartable under the disagreement check.
    manager, fake, old = _live_model_failure_pane(tmp_path, monkeypatch)
    assert old.native_session is not None and old.pane_id is not None
    assert old.custom_process_identity is not None
    previous, process, pane = (
        old.native_session["value"], old.custom_process_identity, old.pane_id)
    old.goal_session_id = previous
    manager._save(old)
    monkeypatch.setattr(fake, "harness_identity", lambda _pane, _kind="": process)
    fake.command_lines[process.pid] = (
        "/usr/local/bin/muse", *old.arguments, "resume", "sess-new")
    fake.infos[pane] = replace(
        fake.infos[pane], session_agent="muse", session_value="sess-new")

    manager.anchor_new_conversation("worker", "sess-new")

    saved = manager.get("worker")
    assert saved.goal_session_id == "sess-new"
    assert saved.native_session is not None
    assert saved.native_session["value"] == saved.session_value == "sess-new"
    assert saved.resume in (None, "sess-new")
    assert saved.launch_spec is not None
    assert cast(dict[str, object], saved.launch_spec["native_session"])["value"] == "sess-new"
    assert saved._unknown["former_sessions"] == [previous]
    result = manager.restart(
        "worker", when_idle=True, wait_timeout=5, stop_background_tasks=True)
    assert result["action"] == "restarted" and result["session"] == "sess-new", result
    restarted = manager.get("worker")
    assert restarted.native_session is not None
    assert restarted.native_session["value"] == restarted.resume == "sess-new"


def test_revive_delivers_three_queued_prompts_in_order_and_archives_none(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1413 acceptance: queue three messages to a dead agent, revive it, and all three
    # are delivered in order, with none archived.
    manager, fake, _old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    for index, identifier in enumerate(("m-1", "m-2", "m-3")):
        agent.enqueue(str(queue), f"queued prompt {identifier}", message_id=identifier)
        item = queue / "inbox" / f"{identifier}.json"
        document = json.loads(item.read_text())
        # Oldest first, but inside the pending bound (#2874): a 1970
        # stamp would end each prompt as expired before revive types it.
        document["queued_at"] = time.time() - 60.0 + index
        agent._atomic_json(str(item), document)
    result = manager.revive("worker")
    assert result["queued_delivered"] == ["m-1", "m-2", "m-3"], result
    assert result["queued_archived"] == [], result
    assert [text for text in fake.submitted if text.startswith("queued prompt")] == [
        "queued prompt m-1", "queued prompt m-2", "queued prompt m-3"]


def test_revive_archives_an_expired_item_with_its_reason_and_status_counts_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1413: an expired item is archived with its reason, and status shows the count.
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch)
    queue = manager._directory("worker") / "queue"
    expired = queue / "inbox.v2"
    expired.mkdir(mode=0o700, parents=True, exist_ok=True)
    agent._atomic_json(str(expired / "m-expired.json"),
                       {"id": "m-expired", "text": "too late", "queued_at": 100.0, "not_after": 1})
    result = manager.revive("worker")
    archived = cast(list[dict[str, object]], result["queued_archived"])
    assert len(archived) == 1 and archived[0]["id"] == "m-expired", result
    assert archived[0]["reason"] == "expired", result
    assert result["queued_delivered"] == [], result
    assert (queue / "cancelled" / "m-expired.json").is_file() or (
        manager._directory("worker") / "queue" / "cancelled" / "m-expired.json").is_file()
    status = manager.status("worker")
    assert status["queued_archived_undelivered"] == 1, status


def test_revive_dry_run_is_byte_pure_and_does_not_create_locks_or_tabs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    before = registry_bytes(manager.registry)
    result = manager.revive_all(dry_run=True)
    assert result["dry_run"] is True and result["blocked"] == 0
    rows = cast(list[dict[str, object]], result["agents"])
    assert rows[0]["action"] == "revive" and rows[0]["token"] == old.token
    assert registry_bytes(manager.registry) == before
    assert len(fake.launched) == 1 and fake.closed == [] and fake.submitted == []
    assert not (manager.registry / ".revives").exists()


@pytest.mark.parametrize("liveness", ["alive", "unknown"])
def test_revive_never_launches_for_live_or_unverifiable_process(
    liveness: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "process_liveness", lambda _identity: liveness)
    before = registry_bytes(manager.registry)
    assert manager.revive("worker", dry_run=True)["action"] == ("skip" if liveness == "alive" else "blocked")
    with pytest.raises(AgentDeliveryError, match="death cannot be proved"):
        manager.revive("worker", expected_token=old.token)
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 1 and fake.closed == []


def _as_harness_wrapper(record: AgentRecord) -> AgentRecord:
    """Rewrite `record` as the headless record the wrapper writes (#1916):
    no pane, no custom identity, no anchor rule; the harness identity the
    wrapper recorded for its spawned process stays."""
    record.adapter = "harness-wrapper"
    record.mode = "headless"
    record.backend = "none"
    record.custom_process_identity = None
    record.anchor_rule = None
    record.pane_id = None
    record.tab_id = None
    record.workspace_id = None
    record.terminal_id = None
    return record


def test_old_process_uses_the_wrapper_recorded_harness_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1916 (Python parity): a harness-wrapper record's pinned process is
    # the harness identity the wrapper recorded, not the (absent) custom
    # identity. The Python loader refuses this adapter before the revive
    # plan can run, so the branch is exercised directly here; the
    # end-to-end skip-alive plan is covered by the Rust edition.
    from agentctl import revive as recovery
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch)
    record = _as_harness_wrapper(manager.get("worker"))
    assert recovery._old_process(record) is record.harness_identity
    record.harness_identity = None
    with pytest.raises(AgentDeliveryError):
        recovery._old_process(record)


@pytest.mark.skipif(not hasattr(os, "pidfd_open"), reason="Linux pidfd identity required")
def test_old_process_harness_wrapper_identity_tracks_a_real_child(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1916: spawn a real child, record its real /proc identity the way
    # the wrapper does, and watch the verdict follow the process.
    import subprocess
    from agentctl import revive as recovery
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch)
    record = _as_harness_wrapper(manager.get("worker"))
    client = HerdrClient(herdr_bin="absent-herdr", run=lambda *_a, **_k: (_ for _ in ()).throw(AssertionError("no herdr call")))
    process = subprocess.Popen([os.path.realpath("/usr/bin/sleep"), "300"])
    try:
        observed = client._process_identity(process.pid)
        assert observed is not None
        record.harness_identity = observed[0]
        identity = recovery._old_process(record)
        assert client.process_liveness(identity) == "alive"
        # A reused pid (same pid, another generation) is never Alive.
        reused = replace(identity, starttime_ticks=identity.starttime_ticks + 1)
        assert client.process_liveness(reused) != "alive"
        process.kill()
        process.wait(timeout=5)
        assert client.process_liveness(identity) == "dead"
    finally:
        if process.poll() is None:
            process.kill()
            process.wait(timeout=5)


def test_revive_distinguishes_explicit_missing_pane_from_server_outage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    fake.offline = True
    before = registry_bytes(manager.registry)
    assert manager.revive("worker", dry_run=True)["action"] == "blocked"
    assert registry_bytes(manager.registry) == before and fake.closed == []
    fake.offline = False
    fake.presentations.clear()
    result = manager.revive("worker")
    assert result["revived"] is True and result["pane_closed"] is False
    assert fake.closed == [] and len(fake.launched) == 2 and manager.get("worker").pane_id != old.pane_id


@pytest.mark.parametrize("change", ["session", "agent", "sibling", "shell", "name", "archive", "token"])
def test_revive_preflight_refuses_conflicting_ownership_without_launch(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.pane_id is not None and old.tab_id is not None
    if change == "session":
        fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], session_agent="codex", session_value="unrelated")
    elif change == "agent":
        fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="claude")
    elif change == "sibling":
        fake.presentations.append(Pane("w1:human", old.tab_id, "w1"))
    elif change == "shell":
        fake.custom_at_idle_shell = False
    elif change == "name":
        fake.moved_named_panes["worker"] = "w1:unrelated"
    elif change == "archive":
        archive = manager.registry / "archive"
        archive.mkdir(mode=0o700)
        (archive / f"worker-{old.token}").mkdir(mode=0o700)
    before = registry_bytes(manager.registry)
    token = "replacement" if change == "token" else old.token
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker", expected_token=token)
    assert len(fake.launched) == 1 and fake.closed == [] and registry_bytes(manager.registry) == before


def test_revive_candidate_answers_the_hooks_dialog_and_is_published(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    # The candidate Muse shows the plugin-hooks trust dialog, then its
    # composer (#1932): revive answers it inside the candidate flow and
    # the revive completes on its own.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    fake.hooks_dialog = True
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True
    assert fake.hooks_answers == [("decline", 39)]
    assert manager.get("worker").lifecycle == "running"
    assert "declined hook trust (39 hooks) per built-in default" in capsys.readouterr().err


def test_revive_verification_clears_a_candidate_already_at_the_dialog(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A candidate launched before the answer existed sits at the dialog
    # with an otherwise-ready record: verification clears it first.
    from agentctl import revive as recovery

    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse",
                  harness_args=("--approval-mode=never",))
    record = manager.get("worker")
    assert record.pane_id is not None
    fake.dialog_panes.add(record.pane_id)
    recovery._answer_candidate_hooks_trust(manager, record, record.pane_id)
    assert fake.hooks_answers == [("decline", 39)]
    assert record.pane_id not in fake.dialog_panes
    # A screen that is not the exact dialog is never answered.
    recovery._answer_candidate_hooks_trust(manager, record, record.pane_id)
    assert fake.hooks_answers == [("decline", 39)]


@pytest.mark.parametrize("phase", ["launched", "archived", "published", "close-unknown", "close-lost-ack"])
def test_revive_retry_reconciles_each_transaction_boundary_without_second_launch(
    phase: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    fired = False
    real_write = recovery._write_journal
    real_archive = manager._publish_pinned_directory
    real_close = fake.close_pane

    def write(journal_manager: ManagedAgents, journal: dict[str, object]) -> None:
        nonlocal fired
        if not fired and (phase == "launched" and journal["phase"] == "ready"
                          or phase == "published" and journal["phase"] == "published"):
            fired = True
            raise AgentDeliveryError("injected interrupted phase publication")
        real_write(journal_manager, journal)

    def archive(pinned: subagents_module._PinnedAgentDirectory, destination: Path, *, expected_record: bytes) -> None:
        nonlocal fired
        real_archive(pinned, destination, expected_record=expected_record)
        if phase == "archived" and not fired:
            fired = True
            raise AgentDeliveryError("injected interrupted old archival")

    def close(pane_id: str) -> None:
        nonlocal fired
        if phase in ("close-unknown", "close-lost-ack") and not fired:
            fired = True
            if phase == "close-lost-ack":
                real_close(pane_id)
            raise HerdrUnavailable("injected lost close reply")
        real_close(pane_id)

    monkeypatch.setattr(recovery, "_write_journal", write)
    monkeypatch.setattr(manager, "_publish_pinned_directory", archive)
    monkeypatch.setattr(fake, "close_pane", close)
    if phase == "close-lost-ack":
        assert manager.revive("worker")["revived"] is True
    else:
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker")
        before = registry_bytes(manager.registry)
        assert manager.revive("worker", dry_run=True)["action"] == "recover"
        assert registry_bytes(manager.registry) == before
        result = manager.revive("worker", expected_token=old.token)
        assert result["revived"] is True
    assert fired is True and len(fake.launched) == 2 and fake.closed == [old.tab_id]
    assert manager.get("worker").token != old.token
    assert not list((manager.registry / ".revives").glob("*.json"))


def test_revive_published_cleanup_does_not_require_replacement_still_alive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_close = fake.close_pane
    monkeypatch.setattr(fake, "close_pane", lambda _pane: (_ for _ in ()).throw(HerdrUnavailable("close unavailable")))
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert len(fake.launched) == 2
    latest = fake.launched[-1][2]
    fake.infos[latest] = replace(fake.infos[latest], agent=None, session_agent=None, session_value=None, status="unknown")
    monkeypatch.setattr(fake, "process_liveness", lambda _identity: "dead")
    monkeypatch.setattr(fake, "close_pane", real_close)
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True and len(fake.launched) == 2 and fake.closed == [old.tab_id]
    assert manager.get("worker").lifecycle == "running"


@pytest.mark.parametrize("change", ["shell", "pane", "stage-record", "stage-directory", "old-directory"])
def test_revive_refuses_changed_generation_after_launch_and_retains_evidence(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_launch = manager._launch_interactive

    def launch(
        record: AgentRecord, workspace_id: str | None, environment: Sequence[str],
        project_workspace: str | None, startup_timeout: float, slot_command: str | None, relay_command: str | None,
    ) -> None:
        real_launch(record, workspace_id, environment, project_workspace, startup_timeout, slot_command, relay_command)
        assert record._storage is not None and old.pane_id is not None
        stage = record._storage[0]
        if change == "shell":
            fake.foreign_shell_identity = replace(fake.foreign_shell_identity, starttime_ticks=999)
        elif change == "pane":
            fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], terminal_id="human-replacement")
        elif change == "stage-record":
            document = json.loads((stage / "agent.json").read_text())
            document["token"] = "replacement-stage"
            agent._atomic_json(str(stage / "agent.json"), document)
        elif change == "stage-directory":
            stage.rename(stage.parent / "held-candidate")
            stage.mkdir(mode=0o700)
            agent._atomic_json(str(stage / "agent.json"), record.to_document())
        else:
            active = manager._directory("worker")
            active.rename(manager.registry / ".held-old")
            active.mkdir(mode=0o700)
            agent._atomic_json(str(active / "agent.json"), old.to_document())

    monkeypatch.setattr(manager, "_launch_interactive", launch)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert len(fake.launched) == 2 and fake.closed == []
    assert list((manager.registry / ".revives").glob("*.json"))
    with pytest.raises(AgentDeliveryError, match="incomplete"):
        manager.send("worker", "must not reach either generation")
    assert fake.submitted == []


def test_revive_failed_allocation_is_reserved_and_never_relaunched(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    fake.fail_start = True
    with pytest.raises(AgentDeliveryError, match="revive launch failed"):
        manager.revive("worker")
    assert len(fake.launched) == 2
    fake.fail_start = False
    with pytest.raises(AgentDeliveryError, match="no second harness"):
        manager.revive("worker", expected_token=old.token)
    assert len(fake.launched) == 2 and fake.closed == []
    with pytest.raises(AgentDeliveryError, match="incomplete"):
        manager.stop("worker")


def test_revive_recovers_saved_live_pin_after_lifecycle_commit_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_launch = manager._launch_interactive

    def launch(
        record: AgentRecord, workspace_id: str | None, environment: Sequence[str],
        project_workspace: str | None, startup_timeout: float, slot_command: str | None, relay_command: str | None,
    ) -> None:
        real_launch(record, workspace_id, environment, project_workspace, startup_timeout, slot_command, relay_command)
        raise HerdrUnavailable("temporary outage after durable pin")

    monkeypatch.setattr(manager, "_launch_interactive", launch)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True and len(fake.launched) == 2 and fake.closed == [old.tab_id]


@pytest.mark.parametrize("phase", ["operation", "new", "stopped", "candidate", "temporary", "rust-temporary"])
def test_revive_quarantines_only_unlaunched_prejournal_setup_before_retry(
    phase: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    parent = manager.registry / ".revives"
    parent.mkdir(mode=0o700)
    operation = parent / old.token
    operation.mkdir(mode=0o700)
    if phase in ("new", "candidate", "temporary", "rust-temporary"):
        stage = operation / "new"
        stage.mkdir(mode=0o700)
        if phase in ("temporary", "rust-temporary"):
            partial = stage / (".agent.json-recovery-1-00000000000000000000000000000000" if phase == "temporary"
                              else ".agent.json-recovery-1-1234567890123456789-0")
            partial.write_bytes(b'{"schema":')
            partial.chmod(0o600)
        elif phase == "candidate":
            candidate = recovery._new_candidate(old, "unlaunched-candidate", recovery._policy(manager, old))
            agent._atomic_json(str(stage / "agent.json"), candidate.to_document())
    elif phase == "stopped":
        stopped = old.to_document()
        stopped["lifecycle"] = "stopped"
        agent._atomic_json(str(operation / "stopped.json"), stopped)
    evidence = registry_bytes(operation)
    assert manager.revive("worker", dry_run=True)["action"] == "revive"
    assert registry_bytes(operation) == evidence

    assert manager.revive("worker")["revived"] is True

    orphans = list(parent.glob(".orphan-*"))
    assert len(orphans) == 1 and registry_bytes(orphans[0]) == evidence
    assert len(fake.launched) == 2 and fake.closed == [old.tab_id]


def test_revive_preserves_prejournal_save_when_journal_write_is_interrupted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_write = recovery._write_journal
    fired = False

    def write(controller: ManagedAgents, journal: dict[str, object]) -> None:
        nonlocal fired
        if not fired:
            fired = True
            raise AgentDeliveryError("journal publication failed before runtime allocation")
        real_write(controller, journal)

    monkeypatch.setattr(recovery, "_write_journal", write)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    operation = manager.registry / ".revives" / old.token
    evidence = registry_bytes(operation)
    assert len(fake.launched) == 1
    assert manager.revive("worker")["revived"] is True
    orphan = next((manager.registry / ".revives").glob(".orphan-*"))
    assert registry_bytes(orphan) == evidence and len(fake.launched) == 2


@pytest.mark.parametrize("claim", ["pane", "unexpected"])
def test_revive_does_not_disarm_conflicting_orphan_claims(
    claim: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    parent = manager.registry / ".revives"
    parent.mkdir(mode=0o700)
    operation = parent / old.token
    operation.mkdir(mode=0o700)
    if claim == "pane":
        stage = operation / "new"
        stage.mkdir(mode=0o700)
        candidate = recovery._new_candidate(old, "candidate", recovery._policy(manager, old))
        candidate.pane_id = "w1:possibly-live"
        agent._atomic_json(str(stage / "agent.json"), candidate.to_document())
    else:
        agent._atomic_json(str(operation / "foreign.json"), {"claim": "unknown"})
    evidence = registry_bytes(operation)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert registry_bytes(operation) == evidence and len(fake.launched) == 1 and fake.closed == []


@pytest.mark.parametrize("field,value", [("mode", "headless"), ("backend", "tmux")])
def test_revive_does_not_publish_changed_mode_or_backend_on_retry(
    field: str, value: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_write = recovery._write_journal

    def write(controller: ManagedAgents, journal: dict[str, object]) -> None:
        if journal["phase"] == "ready":
            raise AgentDeliveryError("interrupted before ready publication")
        real_write(controller, journal)

    monkeypatch.setattr(recovery, "_write_journal", write)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    candidate_path = manager.registry / ".revives" / old.token / "new" / "agent.json"
    document = json.loads(candidate_path.read_text())
    document[field] = value
    agent._atomic_json(str(candidate_path), document)
    assert manager.revive("worker", dry_run=True)["action"] == "blocked"
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert len(fake.launched) == 2 and fake.closed == []


def test_revive_all_skips_live_and_nonrunning_but_continues_past_blocked_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    manager.start("live", cwd=str(tmp_path))
    manager.start("blocked", cwd=str(tmp_path))
    blocked = manager.get("blocked")
    manager._save(replace(blocked, harness_identity=None, anchor_rule=None))
    manager.start("failed", cwd=str(tmp_path))
    manager._save(replace(manager.get("failed"), lifecycle="launch_failed"))
    result = manager.revive_all()
    rows = cast(list[dict[str, object]], result["agents"])
    assert result["revived"] == 1 and result["blocked"] == 1
    assert {row["name"]: row.get("action", "revived") for row in rows} == {
        "worker": "revived", "live": "skip", "blocked": "blocked", "failed": "skip"}
    assert len(fake.launched) == 5 and fake.closed == [old.tab_id]


@pytest.mark.parametrize("change", [None, "model", "argv", "missing"])
def test_revive_reloads_matching_private_profile_and_preserves_literal_policy(
    change: str | None, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from .test_agentctl_sessions import _write_profiles
    configuration = tmp_path / ".agentctl"
    profile: dict[str, object] = {"harness": "claude", "mode": "interactive", "model": "chosen",
        "argv": ["--dangerously-skip-permissions"], "env": {"RECOVERY_MODE": "value=with spaces"}}
    path = configuration / "profiles.json"
    _write_profiles(tmp_path, {"owner-policy": profile})
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude", profile="owner-policy", model="chosen",
        harness_args=("--dangerously-skip-permissions",), environment=("RECOVERY_MODE=value=with spaces",))
    if change == "missing":
        path.rename(configuration / "profiles-held.json")
    elif change is not None:
        profile[change] = "different" if change == "model" else ["--dangerously-skip-permissions", "--changed"]
        agent._atomic_json(str(path), {"schema": "agentctl-profiles/v1", "profiles": {"owner-policy": profile}})
    if change == "missing":
        # The launch spec names the environment, whose values only the profile holds.
        assert manager.revive("worker", dry_run=True)["action"] == "blocked"
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker")
        assert len(fake.launched) == 1 and fake.closed == []
        return
    # A profile edited after launch rebuilds the revive launch (#1928):
    # the new generation carries the profile's current model and argv.
    result = manager.revive("worker")
    expected_model = "different" if change == "model" else "chosen"
    assert result["revived"] is True and result["profile"] == "owner-policy" and result["model"] == expected_model
    assert fake.environments == [("RECOVERY_MODE=value=with spaces",)] * 2
    record = manager.get("worker")
    assert record.environment_names == ["RECOVERY_MODE"]
    expected_arguments = ["--resume", old.native_session["value"] if old.native_session else "", "--model", expected_model, "--dangerously-skip-permissions"]
    if change == "argv":
        expected_arguments.append("--changed")
        assert cast(dict[str, object], result["profile_refresh"])["fields"] == ["argv"]
    assert record.arguments == expected_arguments
    assert all(b"value=with spaces" not in content for content in registry_bytes(manager.registry).values())


@pytest.mark.parametrize("change", ["model", "argv"])
def test_revive_without_a_launch_spec_still_refuses_a_changed_profile(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from .test_agentctl_sessions import _write_profiles
    profile: dict[str, object] = {"harness": "claude", "mode": "interactive", "model": "chosen",
        "argv": ["--dangerously-skip-permissions"]}
    _write_profiles(tmp_path, {"owner-policy": profile})
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude", profile="owner-policy",
        model="chosen", harness_args=("--dangerously-skip-permissions",))
    old.set_launch_spec(None)
    manager._save(old)
    profile[change] = "different" if change == "model" else ["--dangerously-skip-permissions", "--changed"]
    agent._atomic_json(str(tmp_path / ".agentctl" / "profiles.json"),
                       {"schema": "agentctl-profiles/v1", "profiles": {"owner-policy": profile}})
    assert manager.revive("worker", dry_run=True)["action"] == "blocked"
    with pytest.raises(AgentDeliveryError, match="profile policy changed"):
        manager.revive("worker")
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_refuses_masked_records_and_profiles_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3036: start already refused masks here, but every relaunch through
    # _policy (revive, restart, revive-all) dropped them. The record, a
    # lone override and a profile that gained masks since launch -- on the
    # refresh and the legacy branch alike -- refuse by name, while the
    # recorded empty override is the unmask and still plans.
    from agentctl import revive as recovery
    from .test_agentctl_sessions import _write_profiles
    profile: dict[str, object] = {"harness": "claude", "mode": "interactive",
        "argv": ["--dangerously-skip-permissions"]}
    _write_profiles(tmp_path, {"owner-policy": profile})
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude",
        profile="owner-policy", harness_args=("--dangerously-skip-permissions",))
    old.masked_paths = ["/off/limits"]
    with pytest.raises(AgentDeliveryError, match="masked_paths.*Rust edition"):
        recovery._policy(manager, old)
    old.masked_paths, old.masked_paths_override = [], ["/agent/only"]
    with pytest.raises(AgentDeliveryError, match="masked_paths.*Rust edition"):
        recovery._policy(manager, old)
    old.masked_paths, old.masked_paths_override = ["/off/limits"], []
    assert "--dangerously-skip-permissions" in recovery._policy(manager, old).arguments
    old.masked_paths, old.masked_paths_override = [], None
    profile["masked_paths"] = ["/off/limits"]
    agent._atomic_json(str(tmp_path / ".agentctl" / "profiles.json"),
                       {"schema": "agentctl-profiles/v1", "profiles": {"owner-policy": profile}})
    with pytest.raises(AgentDeliveryError, match="masked_paths.*Rust edition"):
        recovery._policy(manager, old)
    old.masked_paths_override = []
    assert "--dangerously-skip-permissions" in recovery._policy(manager, old).arguments
    old.set_launch_spec(None)
    old.masked_paths_override = None
    with pytest.raises(AgentDeliveryError, match="masked_paths.*Rust edition"):
        recovery._policy(manager, old)
    old.masked_paths_override = []
    assert "--dangerously-skip-permissions" in recovery._policy(manager, old).arguments
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_refuses_a_write_sandbox_profile_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1205, caught by #3195: the key was unknown here, so a lane the
    # Rust edition boxed -- or one whose profile gained the sandbox
    # since launch -- relaunched unboxed. No record field names a write
    # sandbox (Rust records only the slot it derived), so the profile
    # check is the whole of it, on the refresh and the legacy branch
    # alike; turning the key off plans again.
    from agentctl import revive as recovery
    from .test_agentctl_sessions import _write_profiles
    profile: dict[str, object] = {"harness": "claude", "mode": "interactive",
        "argv": ["--dangerously-skip-permissions"]}
    _write_profiles(tmp_path, {"owner-policy": profile})
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude",
        profile="owner-policy", harness_args=("--dangerously-skip-permissions",))
    assert "--dangerously-skip-permissions" in recovery._policy(manager, old).arguments
    profile["write_sandbox"] = True
    agent._atomic_json(str(tmp_path / ".agentctl" / "profiles.json"),
                       {"schema": "agentctl-profiles/v1", "profiles": {"owner-policy": profile}})
    with pytest.raises(AgentDeliveryError, match="write_sandbox.*Rust edition"):
        recovery._policy(manager, old)
    old.set_launch_spec(None)
    with pytest.raises(AgentDeliveryError, match="write_sandbox.*Rust edition"):
        recovery._policy(manager, old)
    profile["write_sandbox"] = False
    agent._atomic_json(str(tmp_path / ".agentctl" / "profiles.json"),
                       {"schema": "agentctl-profiles/v1", "profiles": {"owner-policy": profile}})
    assert "--dangerously-skip-permissions" in recovery._policy(manager, old).arguments
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_literal_environment_without_profile_is_unrecoverable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, _old = prepare_revive(tmp_path, monkeypatch, environment=("RECOVERY_MODE=private",))
    assert manager.revive("worker", dry_run=True)["action"] == "blocked"
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_replays_the_synthesized_ultra_gate_from_the_recorded_effort(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1412: start synthesizes the Muse ultra gate from the effort, not from the
    # profile's env; revive replays it or Muse falls back from ultra to xhigh.
    from .test_agentctl_sessions import _write_profiles
    _write_profiles(tmp_path, {"muse-ultra": {
        "harness": "muse", "mode": "interactive", "reasoning_effort": "ultra",
        "argv": ["--approval-mode=never"],
        "env": {"RECOVERY_MODE": "on"}}})
    manager, fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="muse", profile="muse-ultra",
        environment=("RECOVERY_MODE=on",))
    gate = "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT"
    old.reasoning_effort = "ultra"
    old.environment_names = [gate, "RECOVERY_MODE"]
    spec = old.launch_spec
    assert spec is not None
    old.set_launch_spec({**spec, "environment_names": [gate, "RECOVERY_MODE"]})
    manager._save(old)
    status = manager.status("worker")
    assert status["launch_env_keys"] == [gate, "RECOVERY_MODE"]
    result = manager.revive("worker")
    assert result["revived"] is True, result
    assert fake.environments[-1] == ("RECOVERY_MODE=on", f"{gate}=on")


@pytest.mark.parametrize("changed", [False, True])
def test_revive_rechecks_slot_mapping_and_reuses_recorded_boxing(
    changed: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    old.slot, old.slot_project, old.slot_isolation = "worker-slot", str(tmp_path), "userns"
    spec = old.launch_spec
    assert spec is not None
    old.set_launch_spec({**spec, "slot": old.slot, "slot_project": old.slot_project, "slot_isolation": old.slot_isolation})
    manager._save(old)
    calls: list[tuple[str, str]] = []
    monkeypatch.setattr(recovery, "_slot_shell_command",
        lambda *_args, **_kwargs: ("boxed-shell-command", str(tmp_path / "changed") if changed else str(tmp_path), "userns", str(tmp_path / "changed") if changed else str(tmp_path), None, "agent"))

    def sandbox(pane: str, command: str, *, timeout: float) -> None:
        assert timeout == 30
        calls.append((pane, command))

    monkeypatch.setattr(fake, "enter_slot_sandbox", sandbox, raising=False)
    if changed:
        with pytest.raises(AgentDeliveryError, match="mapping or isolation changed"):
            manager.revive("worker")
        assert calls == [] and len(fake.launched) == 1
    else:
        result = manager.revive("worker")
        assert result["revived"] is True
        # This edition has no rebind_slot, so the transfer is reported owed
        # (mirroring restart) rather than silently dropped (#1130).
        assert result["slot_owner"] == {
            "owed": "this edition cannot transfer slot ownership; run `agentctl rebind-slot`"}
        assert calls == [("w1:p2", "boxed-shell-command")]
        record = manager.get("worker")
        assert (record.slot, record.slot_project, record.slot_isolation) == (old.slot, old.slot_project, old.slot_isolation)


def _prepare_slotted_revive(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[ManagedAgents, FakeManagedClient, AgentRecord]:
    """A dead slotted worker whose boxed relaunch needs no real wrkslots."""
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    old.slot, old.slot_project, old.slot_isolation = "worker-slot", str(tmp_path), "userns"
    spec = old.launch_spec
    assert spec is not None
    old.set_launch_spec({**spec, "slot": old.slot, "slot_project": old.slot_project,
                         "slot_isolation": old.slot_isolation})
    manager._save(old)
    monkeypatch.setattr(recovery, "_slot_shell_command",
        lambda *_args, **_kwargs: ("boxed-shell-command", str(tmp_path), "userns", str(tmp_path), None, "agent"))
    monkeypatch.setattr(fake, "enter_slot_sandbox",
        lambda _pane, _command, *, timeout: None, raising=False)
    return manager, fake, old


def test_revive_transfers_slot_ownership_and_reports_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1130 restore-slot-rebind: a standalone revive rebinds like restart does.
    manager, _fake, _old = _prepare_slotted_revive(tmp_path, monkeypatch)
    rebound: list[str] = []
    monkeypatch.setattr(manager, "rebind_slot", rebound.append, raising=False)
    result = manager.revive("worker")
    assert result["revived"] is True
    assert result["slot_owner"] == "transferred"
    assert rebound == ["worker"]


def test_revive_reports_owed_when_the_slot_transfer_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake, _old = _prepare_slotted_revive(tmp_path, monkeypatch)

    def refuse(_name: str) -> None:
        raise AgentDeliveryError("slot rebind refused: transfer-owner refused: REFUSED")

    monkeypatch.setattr(manager, "rebind_slot", refuse, raising=False)
    result = manager.revive("worker")
    assert result["revived"] is True
    assert result["slot_owner"] == {
        "owed": "slot rebind refused: transfer-owner refused: REFUSED"}
    assert manager.get("worker").slot == "worker-slot"


@pytest.mark.parametrize(
    ("owner_matches", "owner_state"),
    [(True, "live"), (False, "live"), (True, "dead"), (True, "indeterminate"), (True, None)],
)
def test_live_slotted_revive_plan_reports_ownership_without_transferring(
    owner_matches: bool, owner_state: str | None,
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A second revive while the harness lives changes nothing: the plan
    # reads the slot owner and reports already-owned, or owed with the
    # rebind remedy, and never calls transfer-owner over a live harness.
    # A pid match beside anything but a live owner generation is a
    # reused pid or an unjudged row (#3328 review), so it owes the
    # bind too rather than reading as settled.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    old.slot, old.slot_project, old.slot_isolation = "worker-slot", str(tmp_path), "userns"
    spec = old.launch_spec
    assert spec is not None
    old.set_launch_spec({**spec, "slot": old.slot, "slot_project": old.slot_project,
                         "slot_isolation": old.slot_isolation})
    manager._save(old)
    monkeypatch.setattr(fake, "process_liveness", lambda _identity: "alive", raising=False)
    identity = old.harness_anchor if old.adapter == "herdr" else old.custom_process_identity
    assert identity is not None
    owner = identity.pid if owner_matches else 999999
    calls = tmp_path / "wrkslots-calls"
    script = tmp_path / "fake-wrkslots"
    row: dict[str, object] = {
        "slot": "worker-slot", "generation": 3, "agent": "slot-agent",
        "owner": {"pid": owner}}
    if owner_state is not None:
        row["owner_state"] = owner_state
    status = json.dumps({"active": [row]})
    script.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$*\" >> {str(calls)!r}\n"
        "case \"$*\" in *status*) "
        f"printf '%s\\n' {status!r}; exit 0 ;; "
        "*) echo unexpected >&2; exit 9 ;; esac\n",
        encoding="utf-8")
    script.chmod(0o755)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(script))
    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "skip"
    if owner_matches and owner_state == "live":
        assert plan["slot_owner"] == "already-owned"
    else:
        owed = plan["slot_owner"]
        assert isinstance(owed, dict) and "rebind-slot" in str(owed["owed"])
        if owner_matches:
            assert f"owner_state {owner_state or 'missing'}" in str(owed["owed"])
    logged = calls.read_text(encoding="utf-8")
    assert "status" in logged and "transfer-owner" not in logged


def test_revive_without_a_slot_reports_no_slot_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch)
    rebound: list[str] = []
    monkeypatch.setattr(manager, "rebind_slot", rebound.append, raising=False)
    result = manager.revive("worker")
    assert result["revived"] is True
    assert "slot_owner" not in result
    assert rebound == []


def test_revive_heals_a_slot_project_recorded_as_the_slot_itself(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1140: forcing the recorded root (the slot directory itself) resolves
    # double-nested; the policy retries unforced, records the discovered
    # holding root in the candidate and its spec, and _same_policy accepts
    # exactly that one-field heal on later verification.
    from agentctl import revive as recovery

    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    project = tmp_path / "project"
    slot_dir = project / "worktrees/slots/worker-slot"
    slot_dir.mkdir(parents=True)
    (project / ".wrkslots.yml").write_text("project\n", encoding="utf-8")
    (slot_dir / ".wrkslots.yml").write_text("slot copy\n", encoding="utf-8")
    slot_dir = slot_dir.resolve()
    old.cwd = str(slot_dir)
    old.slot, old.slot_project, old.slot_isolation = "worker-slot", str(slot_dir), "userns"
    spec = old.launch_spec
    assert spec is not None
    old.set_launch_spec({**spec, "cwd": old.cwd, "slot": old.slot,
                         "slot_project": old.slot_project, "slot_isolation": old.slot_isolation})
    manager._save(old)
    seen: list[bool] = []

    def shell_command(*_args: object, **kwargs: object) -> tuple[str, str, str, str, str | None, str]:
        explicit = bool(kwargs.get("explicit_project"))
        seen.append(explicit)
        nested = slot_dir / "worktrees/slots/worker-slot"
        held = str(nested if explicit else slot_dir)
        return "boxed-shell-command", held, "userns", held, None, "agent"

    monkeypatch.setattr(recovery, "_slot_shell_command", shell_command)
    policy = recovery._policy(manager, old)
    assert seen == [False]
    assert policy.healed_slot_project == str(project.resolve())
    candidate = recovery._new_candidate(old, "a" * 32, policy)
    assert candidate.slot_project == str(project.resolve())
    assert candidate.launch_spec is not None
    assert candidate.launch_spec["slot_project"] == str(project.resolve())
    assert recovery._same_policy(candidate, old)


def _muse_generations(
    fake: FakeManagedClient, monkeypatch: pytest.MonkeyPatch,
) -> list[CustomProcessIdentity]:
    """Positive death for the generations a test kills, as ``prepare_revive`` models it."""
    dead: list[CustomProcessIdentity] = []

    def liveness(expected: CustomProcessIdentity) -> Literal["alive", "dead", "unknown"]:
        return "dead" if expected in dead else "alive"

    monkeypatch.setattr(fake, "process_liveness", liveness, raising=False)
    original_info = fake.pane_info

    def info(pane_id: str) -> AgentPaneInfo:
        if not any(pane.pane_id == pane_id for pane in fake.presentations):
            raise HerdrUnavailable('pane get: {"error":{"code":"pane_not_found"}}')
        return original_info(pane_id)

    monkeypatch.setattr(fake, "pane_info", info)
    return dead


def _kill_generation(
    manager: ManagedAgents, fake: FakeManagedClient, dead: list[CustomProcessIdentity],
) -> AgentRecord:
    record = manager.get("worker")
    assert record.pane_id is not None and record.custom_process_identity is not None
    dead.append(record.custom_process_identity)
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], agent=None, status="unknown",
        session_agent=None, session_value=None)
    fake.custom_running = False
    return record


def test_an_eden_alias_muse_lane_starts_at_the_alias_and_revives_twice(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The #3195 agentctl-eden-slot-launch review's blocker: revive's
    # candidate spec dropped slot_path and the alias while its record
    # kept both, so the generation one revive created could never
    # revive again. The second revive is the regression. Muse is the
    # harness the matrix claims, in its userns form -- the runtime
    # launched directly with its own sandbox off.
    manager, fake = setup(tmp_path, monkeypatch)
    entered, boxed = _muse_slot_fake(fake, monkeypatch)
    dead = _muse_generations(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    with _host_alias(tmp_path) as alias:
        payload = _eden_payload(layout, "userns", alias=alias)
        monkeypatch.setenv(
            "AGENTCTL_WRKSLOTS_BIN",
            str(_fake_wrkslots(tmp_path, layout.slot, "eden", payload=payload)))
        status = manager.start(
            "worker", cwd=str(tmp_path), harness="muse",
            harness_args=("--approval-mode=never",), slot="eden-slot",
            slot_isolation="userns", slot_project=str(layout.project),
            slot_checkout_alias=str(alias))
        tokens = {str(status["token"])}
        for generation in ("start", "first revive", "second revive"):
            if generation != "start":
                _kill_generation(manager, fake, dead)
                status = manager.revive("worker")
                assert status["revived"] is True, generation
                assert str(status["token"]) not in tokens, generation
                tokens.add(str(status["token"]))
                # The recorded alias reached this revive's own
                # shell-command call, which the fake's argv file keeps.
                argv = (tmp_path / "argv-eden").read_text(encoding="utf-8").splitlines()
                assert argv[1:] == [
                    "--project-root", str(layout.project), "shell-command", "eden-slot",
                    "--isolation", "userns", "--checkout-alias", str(alias),
                    "--format", "json",
                ], generation
            record = manager.get("worker")
            assert record.pane_id is not None
            assert status["cwd"] == record.cwd == str(alias), generation
            assert fake.infos[record.pane_id].cwd == str(alias), generation
            assert (record.slot, record.slot_project, record.slot_isolation) == (
                "eden-slot", str(layout.project), "userns"), generation
            assert (record.slot_path, record.slot_checkout_alias) == (
                str(layout.slot), str(alias)), generation
            assert record.launch_spec is not None, generation
            assert record.launch_spec["cwd"] == str(alias), generation
            assert record.launch_spec["slot_path"] == str(layout.slot), generation
            assert record.launch_spec["slot_checkout_alias"] == str(alias), generation
            assert entered[-1] == (record.pane_id, payload["command"]), generation
            assert boxed[-1] == record.pane_id, generation
            name, kind, pane, arguments = fake.launched[-1]
            assert (name, kind, pane) == ("worker", "muse", record.pane_id), generation
            assert "--disable-sandbox" in arguments, generation
            if generation != "start":
                assert arguments[-2:] == ("resume", "muse-native"), generation
        assert len(tokens) == 3 and len(fake.launched) == 3


def test_a_new_git_slot_lane_revives_twice(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Every new slot start records a slot_path, so the dropped spec
    # field broke ordinary Git lanes one generation later too. The old
    # revive cases couldn't see it: their records carry null there.
    manager, fake = setup(tmp_path, monkeypatch)
    entered, boxed = _muse_slot_fake(fake, monkeypatch)
    dead = _muse_generations(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    payload: dict[str, object] = {
        "command": f"exec boxed-shell run eden-slot --cwd {layout.slot}",
        "slot_path": str(layout.slot), "isolation": "userns", "cwd": str(layout.slot),
    }
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN",
        str(_fake_wrkslots(tmp_path, layout.slot, "git-slot", payload=payload)))
    manager.start(
        "worker", cwd=str(tmp_path), harness="muse",
        harness_args=("--approval-mode=never",), slot="eden-slot",
        slot_isolation="userns", slot_project=str(layout.project))
    tokens = {manager.get("worker").token}
    for generation in ("first revive", "second revive"):
        _kill_generation(manager, fake, dead)
        status = manager.revive("worker")
        assert status["revived"] is True, generation
        record = manager.get("worker")
        assert record.token not in tokens, generation
        tokens.add(record.token)
        assert record.cwd == str(layout.slot) and record.pane_id is not None
        assert fake.infos[record.pane_id].cwd == str(layout.slot), generation
        assert (record.slot_path, record.slot_checkout_alias) == (str(layout.slot), None)
        assert record.launch_spec is not None
        assert record.launch_spec["slot_path"] == str(layout.slot), generation
        assert record.launch_spec["slot_checkout_alias"] is None, generation
        assert entered[-1] == (record.pane_id, payload["command"]), generation
        assert boxed[-1] == record.pane_id, generation
    assert len(tokens) == 3


def _start_eden_lane(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, isolation: str = "cgroup",
) -> tuple[ManagedAgents, FakeManagedClient, _EdenLayout, AgentRecord]:
    manager, fake = setup(tmp_path, monkeypatch)
    _muse_slot_fake(fake, monkeypatch)
    layout = _eden_layout(tmp_path)
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
            tmp_path, layout.slot, "eden", payload=_eden_payload(layout, isolation))))
    manager.start(
        "worker", cwd=str(tmp_path), harness="muse",
        harness_args=("--approval-mode=never",), slot="eden-slot",
        slot_isolation=isolation, slot_project=str(layout.project))
    return manager, fake, layout, manager.get("worker")


@pytest.mark.parametrize("isolation", ["cgroup", "root"])
def test_an_old_eden_record_refuses_its_relaunch_by_name_with_the_remedy(
    isolation: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # An old record works in its slot directory and carries neither new
    # field, in the record or its spec. Refusing is defensible; a bare
    # "mapping changed" wasn't, and a root lane earns the root refusal.
    manager, fake, layout, old = _start_eden_lane(tmp_path, monkeypatch)
    old.cwd, old.slot_path, old.slot_checkout_alias = str(layout.slot), None, None
    old.slot_isolation = isolation
    assert old.launch_spec is not None
    spec = {key: value for key, value in old.launch_spec.items()
            if key not in ("slot_path", "slot_checkout_alias")}
    spec["cwd"], spec["slot_isolation"] = str(layout.slot), isolation
    old.set_launch_spec(spec)
    manager._save(old)
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
            tmp_path, layout.slot, "eden-old", payload=_eden_payload(layout, isolation))))
    expected = ("under root isolation, which can't enter one.*--keep-slot" if isolation == "root"
                else "from before #3195.*stop worker --keep-slot.*--slot eden-slot")
    with pytest.raises(AgentDeliveryError, match=expected):
        manager.revive("worker")
    assert len(fake.launched) == 1 and len(fake.presentations) == 1


def test_a_record_naming_a_validate_slot_refuses_its_relaunch_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3132 slot-type-launch: revive asks shell-command again, so a
    # record an older pairing or a hand wrote meets the same named
    # refusal a start does, before a candidate or a pane stands.
    manager, fake, layout, _old = _start_eden_lane(tmp_path, monkeypatch)
    monkeypatch.setenv(
        "AGENTCTL_WRKSLOTS_BIN", str(_fake_wrkslots(
            tmp_path, layout.slot, "eden-validate",
            payload=_eden_payload(layout, "cgroup", slot_type="validate"))))
    with pytest.raises(
        AgentDeliveryError,
        match="is a validate slot, and agentctl binds lanes to agent slots only",
    ):
        manager.revive("worker")
    assert len(fake.launched) == 1 and len(fake.presentations) == 1
    assert manager.get("worker").slot == "eden-slot", "the record stands for a coordinator"


def test_eden_candidate_verification_covers_the_new_fields_and_the_heal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The healing compares against the slot directory, not the mount
    # the cwd now is, and a journal candidate with a different slot
    # path or alias doesn't verify.
    from agentctl import revive as recovery

    manager, _fake, layout, old = _start_eden_lane(tmp_path, monkeypatch)
    old.slot_project = str(layout.slot)
    assert old.launch_spec is not None
    old.set_launch_spec({**old.launch_spec, "slot_project": str(layout.slot)})
    manager._save(old)
    policy = recovery._policy(manager, old)
    argv = (tmp_path / "argv-eden").read_text(encoding="utf-8").splitlines()
    assert "--project-root" not in argv, "the heal retries unforced from the slot"
    assert Path(argv[0]).resolve() == layout.slot
    assert policy.healed_slot_project == str(layout.project)
    candidate = recovery._new_candidate(old, "a" * 32, policy)
    assert candidate.slot_project == str(layout.project)
    assert candidate.cwd == str(layout.mount)
    assert candidate.launch_spec is not None
    assert candidate.launch_spec["slot_path"] == str(layout.slot)
    assert recovery._same_policy(candidate, old)
    moved_alias = recovery._new_candidate(old, "b" * 32, policy)
    moved_alias.slot_checkout_alias = str(layout.project / "elsewhere")
    assert not recovery._same_policy(moved_alias, old)
    moved_slot = recovery._new_candidate(old, "c" * 32, policy)
    moved_slot.slot_path = str(layout.project)
    assert not recovery._same_policy(moved_slot, old)


def test_same_policy_accepts_the_recorded_generation_beside_a_drifted_refresh(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #1992: a candidate launched before the profile gained an
    # argument still verifies (recorded generation), and one
    # matching neither generation does not.
    from agentctl import revive as recovery

    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    policy = recovery._policy(manager, old)
    candidate = recovery._new_candidate(old, "a" * 32, policy)
    drifted = recovery._ProfileRefresh(
        arguments=(*candidate.arguments, "--settings", "drifted.json"),
        environment=(), environment_names=tuple(candidate.environment_names),
        model=candidate.model, reasoning_effort=candidate.reasoning_effort,
        fields=[], flags=[])
    assert recovery._same_policy(candidate, old, drifted)
    neither = recovery._new_candidate(old, "b" * 32, policy)
    neither.arguments = ["--resume", "other-session", "--bogus"]
    assert not recovery._same_policy(neither, old, drifted)


def test_same_policy_accepts_a_pre_override_journalled_candidate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2838: a non-profile candidate journalled before the revive
    # vector applied a recorded model override carries the recorded
    # vector alone and still verifies, so its journal is not
    # stranded; a fresh revive launches the override only, and no
    # other arguments verify.
    from agentctl import revive as recovery

    manager, _fake, old = prepare_revive(tmp_path, monkeypatch, model="model-first")
    assert old.profile is None
    old.model_override = "model-second"
    manager._save(old)
    policy = recovery._policy(manager, old)
    assert "model-second" in policy.arguments
    assert "model-first" not in policy.arguments
    fresh = recovery._new_candidate(old, "a" * 32, policy)
    assert recovery._same_policy(fresh, old)
    earlier = recovery._new_candidate(old, "b" * 32, policy)
    earlier.arguments = [
        "model-first" if argument == "model-second" else argument
        for argument in earlier.arguments]
    assert earlier.arguments != fresh.arguments
    assert recovery._same_policy(earlier, old)
    neither = recovery._new_candidate(old, "c" * 32, policy)
    neither.arguments = [*earlier.arguments, "--bogus"]
    assert not recovery._same_policy(neither, old)


def test_revive_cli_dry_run_and_batch_blocked_exit_are_reviewable_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import cli
    manager, fake, _old = prepare_revive(tmp_path, monkeypatch)
    monkeypatch.setattr(cli, "Sessions", lambda *_args, **_kwargs: manager)
    # Explicit tmp registry (#1499 tests-touch-live-registry): a bare revive
    # resolves the nearest ancestor .agentctl, which under a harness is live.
    root = ["--registry", str(manager.registry)]
    assert cli.main([*root, "revive", "worker", "--dry-run"]) == 0
    assert json.loads(capsys.readouterr().out)["action"] == "revive"
    monkeypatch.setattr(fake, "process_liveness", lambda _identity: "unknown")
    before = registry_bytes(manager.registry)
    assert cli.main([*root, "revive", "--all", "--dry-run"]) == 0
    assert json.loads(capsys.readouterr().out)["blocked"] == 1
    assert cli.main([*root, "revive", "--all"]) == 75
    assert json.loads(capsys.readouterr().out)["blocked"] == 1
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 1


@pytest.mark.parametrize("arguments", [[], ["worker", "--all"], ["--all", "--expected-token", "old"],
    ["worker", "--startup-timeout", "301"], ["worker", "--startup-timeout", "0"]])
def test_revive_cli_rejects_invalid_selection_before_persistent_changes(
    arguments: list[str], tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import cli
    manager, fake, _old = prepare_revive(tmp_path, monkeypatch)
    monkeypatch.setattr(cli, "Sessions", lambda *_args, **_kwargs: manager)
    before = registry_bytes(manager.registry)
    assert cli.main(["--registry", str(manager.registry), "revive", *arguments]) == 2
    assert capsys.readouterr().err.startswith("agentctl:")
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 1


@pytest.mark.parametrize("metadata", ["legacy-observed", "second-generation", "anchored-failure"])
def test_revive_preserves_conversation_provenance_and_unknown_metadata_across_retries(
    metadata: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    old._unknown["future_metadata"] = {"retained": "across-recovery"}
    if metadata == "legacy-observed":
        old.native_session = None
    manager._save(old)
    if metadata == "anchored-failure":
        real_launch = manager._launch_interactive

        def launch(
            record: AgentRecord, workspace_id: str | None, environment: Sequence[str],
            project_workspace: str | None, startup_timeout: float, slot_command: str | None, relay_command: str | None,
        ) -> None:
            real_launch(record, workspace_id, environment, project_workspace, startup_timeout, slot_command, relay_command)
            raise HerdrUnavailable("lost final launch response")

        monkeypatch.setattr(manager, "_launch_interactive", launch)
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker")
    assert manager.revive("worker")["revived"] is True
    if metadata == "second-generation":
        newest = manager.get("worker")
        assert newest.pane_id is not None
        fake.infos[newest.pane_id] = replace(fake.infos[newest.pane_id], agent=None, session_agent=None, session_value=None)
        process = newest.harness_anchor
        assert process is not None
        monkeypatch.setattr(fake, "process_liveness", lambda expected: "dead" if expected == process else "alive")
        assert manager.revive("worker")["revived"] is True
        assert len(fake.launched) == 3
    record = manager.get("worker")
    assert record._unknown["future_metadata"] == {"retained": "across-recovery"}
    assert record.native_session is not None and record.native_session["value"] == old.session_value


@pytest.mark.parametrize("operation", ["start", "adopt"])
def test_revive_candidate_retains_identity_claims_during_active_name_gap(
    operation: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_archive = manager._publish_pinned_directory

    def archive(pinned: subagents_module._PinnedAgentDirectory, destination: Path, *, expected_record: bytes) -> None:
        real_archive(pinned, destination, expected_record=expected_record)
        raise AgentDeliveryError("interrupted in active-name gap")

    monkeypatch.setattr(manager, "_publish_pinned_directory", archive)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert not manager._directory("worker").exists() and old.native_session is not None
    pane = fake.launched[-1][2]
    with pytest.raises(AgentDeliveryError, match="already registered"):
        if operation == "start":
            manager.start("other", cwd=str(tmp_path), resume=old.native_session["value"])
        else:
            manager.adopt("other", pane_id=pane, expected_workspace="subagents", expected_cwd=str(tmp_path),
                          harness="codex", session=old.native_session["value"])
    assert len(fake.launched) == 2 and fake.closed == [] and fake.submitted == []


@pytest.mark.parametrize("change", ["wrong-provider", "partial-session", "duplicate-census", "native-stale-report"])
def test_revive_rejects_ambiguous_native_identity_or_census(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.pane_id is not None
    if change in ("wrong-provider", "partial-session"):
        old.native_session = None
        # The legacy shape (#2731): no spec session either, as a
        # record written before start capture filled the spec.
        # Selection stays #1603 agentctl-orphaned-harness's, where a
        # spec session decides.
        _set_spec_session(old, None)
        old.session_agent = "claude" if change == "wrong-provider" else None
        manager._save(old)
    elif change == "duplicate-census":
        fake.presentations.extend([Pane("w1:unrelated", "w1:other", "w1")] * 2)
    else:
        fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="codex",
                                         session_agent=old.session_agent, session_value=old.session_value)
    before = registry_bytes(manager.registry)
    assert manager.revive("worker", dry_run=True)["action"] == "blocked"
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 1 and fake.closed == []


@pytest.mark.parametrize("owned_report", [False, True])
def test_revive_limits_stale_custom_reports_to_saved_report_ownership(
    owned_report: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    old.pane_reported_by_agentctl = owned_report
    manager._save(old)
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="muse",
                                     session_agent=old.session_agent, session_value=old.session_value)
    if owned_report:
        assert manager.revive("worker")["revived"] is True
        assert len(fake.launched) == 2
    else:
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker")
        assert len(fake.launched) == 1 and fake.closed == []


@pytest.mark.parametrize("value", [123, [], {}, "relative-shell"])
def test_revive_malformed_persisted_shell_proof_refuses_without_uncaught_type_error(
    value: object, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    proof = recovery._proof(manager, old)
    proof["shell_executable"] = value
    with pytest.raises(AgentDeliveryError, match="invalid revive"):
        recovery._validate_proof(proof)
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_keeps_old_pane_reserved_until_published_cleanup_finishes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.pane_id is not None
    monkeypatch.setattr(fake, "close_pane", lambda _pane: (_ for _ in ()).throw(HerdrUnavailable("close unavailable")))
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert manager._directory("worker").exists()
    assert (manager.registry / "archive" / f"worker-{old.token}").exists()
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="codex", status="idle")
    fake.harness_pids[old.pane_id] = 999
    with pytest.raises(AgentDeliveryError, match="already registered"):
        manager.adopt("other", pane_id=old.pane_id, expected_workspace="subagents", expected_cwd=str(tmp_path), harness="codex")
    assert not manager._directory("other").exists() and len(fake.launched) == 2 and fake.closed == []


def test_revive_dry_run_blocks_an_archive_restored_to_the_original_running_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    assert old.pane_id is not None
    original = (manager._directory("worker") / "agent.json").read_bytes()
    close = fake.close_pane
    monkeypatch.setattr(fake, "close_pane", lambda _pane: (_ for _ in ()).throw(HerdrUnavailable("close unavailable")))
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    close(old.pane_id)
    (manager.registry / "archive" / f"worker-{old.token}" / "agent.json").write_bytes(original)
    before = registry_bytes(manager.registry)
    result = manager.revive("worker", dry_run=True)
    assert result["action"] == "blocked" and "prepared stopped record" in str(result["reason"])
    with pytest.raises(AgentDeliveryError, match="prepared stopped record"):
        manager.revive("worker")
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 2


def test_revive_oversized_journal_timestamp_refuses_control_without_a_traceback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    monkeypatch.setattr(fake, "close_pane", lambda _pane: (_ for _ in ()).throw(HerdrUnavailable("close unavailable")))
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    journal_path = manager.registry / ".revives" / f"{old.token}.json"
    journal = json.loads(journal_path.read_bytes())
    journal["started_at"] = 10 ** 400
    journal_path.write_text(json.dumps(journal), encoding="utf-8")
    before = registry_bytes(manager.registry)
    with pytest.raises(AgentDeliveryError, match="invalid revive journal"):
        manager.revive("worker", dry_run=True)
    with pytest.raises(AgentDeliveryError, match="invalid revive journal"):
        manager.stop("worker")
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 2 and fake.closed == []


@pytest.mark.parametrize("drift", ["device", "inode", "sha"])
def test_revive_journal_survives_device_change_but_still_pins_inode_and_sha(
    drift: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #952 revive-device-pin: a journal written before a reboot names the
    # pre-reboot anonymous device (btrfs renumbers per mount). Rewriting only
    # the journal devices simulates that remount: the revive must proceed,
    # while a changed inode or record SHA must still refuse.
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    real_write = recovery._write_journal
    fired = False

    def write(journal_manager: ManagedAgents, journal: dict[str, object]) -> None:
        nonlocal fired
        if not fired and journal["phase"] == "ready":
            fired = True
            raise AgentDeliveryError("injected interrupted ready publication")
        real_write(journal_manager, journal)

    monkeypatch.setattr(recovery, "_write_journal", write)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    assert fired is True
    journal_path = manager.registry / ".revives" / f"{old.token}.json"
    journal = json.loads(journal_path.read_bytes())
    if drift == "device":
        for key in ("old_directory_device", "new_directory_device"):
            journal[key] += 100_000
    elif drift == "inode":
        journal["new_directory_inode"] += 1
    else:
        journal["old_record_sha256"] = "0" * 64
    journal_path.write_text(json.dumps(journal), encoding="utf-8")
    if drift == "device":
        assert manager.revive("worker", expected_token=old.token)["revived"] is True
        assert not journal_path.exists()
    else:
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker", expected_token=old.token)
        assert journal_path.exists()


def _stop_cli(
    edition: str, manager: ManagedAgents, monkeypatch: pytest.MonkeyPatch,
) -> Callable[[Sequence[str] | None], int]:
    sessions = manager if isinstance(manager, Sessions) else Sessions(manager.client, manager.registry)
    sessions.project_workspace = manager.project_workspace
    monkeypatch.setattr(cli, "Sessions", lambda *_args, **_kwargs: sessions)
    monkeypatch.setattr(legacy_cli, "ManagedAgents", lambda *_args, **_kwargs: manager)
    return cli.main if edition == "primary" else legacy_cli.main


def _stop_recovery_argv(stderr: str) -> list[str]:
    commands = [line.removeprefix("Recovery command: ") for line in stderr.splitlines()
                if line.startswith("Recovery command: ")]
    assert len(commands) == 1
    return shlex.split(commands[0])


@pytest.mark.parametrize("edition", ["primary", "legacy"])
def test_stop_refusal_managed_dead_command_is_quoted_and_bound_to_failed_generation(
    edition: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    _pane, token = make_managed_dead(manager, fake, tmp_path)
    selected = tmp_path / "registry space's $(literal)"
    manager.registry.rename(selected)
    manager.registry = selected
    record_path = selected / "agents/worker/agent.json"
    original = record_path.read_bytes()
    binary = "herdr path's $(literal); --literal"
    run = _stop_cli(edition, manager, monkeypatch)

    assert run(["--registry", str(selected), "--herdr-bin", binary, "stop", "worker"]) == 75
    captured = capsys.readouterr()
    assert captured.out == "" and "requires --expected-token" in captured.err
    recovery = _stop_recovery_argv(captured.err)
    assert recovery == [
        "agentctl", "--registry=" + str(selected), "--herdr-bin=" + binary,
        "stop", "worker", "--expected-token=" + token_marker(token),
    ]
    assert record_path.read_bytes() == original and fake.closed == []

    replacement = manager.get("worker")
    replacement.token = "replacement-generation"
    manager._save(replacement)
    replacement_bytes = record_path.read_bytes()
    assert cli.main(recovery[1:]) == 75
    refused = capsys.readouterr()
    assert "replaced" in refused.err
    assert _stop_recovery_argv(refused.err)[3:] == ["doctor"]
    assert record_path.read_bytes() == replacement_bytes and fake.closed == []

    record_path.write_bytes(original)
    assert cli.main(recovery[1:]) == 0
    stopped = json.loads(capsys.readouterr().out)
    assert stopped["managed_dead"] is True and fake.closed == ["w1:t1"]
    assert Path(stopped["archive"]).name == "worker-" + token_marker(token)


@pytest.mark.parametrize("edition", ["primary", "legacy"])
def test_stop_refusal_changed_pinned_snapshot_does_not_borrow_replacement_token(
    edition: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    make_managed_dead(manager, fake, tmp_path)
    run = _stop_cli(edition, manager, monkeypatch)
    # The primary facade has its own instance, so inject at the shared class's
    # actual bounded read, after both ordinary stop record loads have succeeded.
    original = ManagedAgents._managed_record_snapshot
    changed = False

    def replace_before_snapshot(
        instance: ManagedAgents, pinned: subagents_module._PinnedAgentDirectory, *, expected_token: str,
    ) -> subagents_module._ManagedRecordSnapshot:
        nonlocal changed
        if not changed:
            changed = True
            document = json.loads((manager.registry / "agents/worker/agent.json").read_text())
            document["token"] = "replacement-during-refusal"
            agent._atomic_json(str(manager.registry / "agents/worker/agent.json"), document)
        return original(instance, pinned, expected_token=expected_token)

    monkeypatch.setattr(ManagedAgents, "_managed_record_snapshot", replace_before_snapshot)
    assert run(["--registry", str(manager.registry), "stop", "worker"]) == 75
    captured = capsys.readouterr()
    assert _stop_recovery_argv(captured.err)[3:] == ["doctor"]
    assert manager.get("worker").token == "replacement-during-refusal"
    assert changed and fake.closed == []


@pytest.mark.parametrize("edition", ["primary", "legacy"])
def test_stop_refusal_legacy_adoption_command_binds_exact_raw_digest(
    edition: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, pane = setup_foreign(tmp_path, monkeypatch)
    token, digest, original = prepare_legacy_dead(sessions, fake, pane)
    run = _stop_cli(edition, sessions, monkeypatch)
    record_path = sessions.registry / "agents/foreign/agent.json"
    presentation = list(fake.presentations)

    assert run(["--registry", str(sessions.registry), "stop", "foreign"]) == 75
    captured = capsys.readouterr()
    assert "legacy record has no identity-bound" in captured.err
    recovery = _stop_recovery_argv(captured.err)
    assert recovery[3:] == [
        "stop", "foreign", "--expected-token=" + token_marker(token),
        "--recover-legacy-adoption", "--expected-record-sha256=" + digest,
    ]
    assert record_path.read_bytes() == original and fake.closed == []

    record_path.write_bytes(original + b"\n")
    assert cli.main(recovery[1:]) == 75
    refused = capsys.readouterr()
    assert _stop_recovery_argv(refused.err)[3:] == ["doctor"]
    assert record_path.read_bytes() == original + b"\n" and fake.presentations == presentation

    record_path.write_bytes(original)
    assert cli.main(recovery[1:]) == 0
    stopped = json.loads(capsys.readouterr().out)
    assert stopped["recovered_legacy_adoption"] is True
    archived = next((sessions.registry / "archive").glob("foreign-*"))
    assert archived.joinpath("agent.json").read_bytes() == original
    assert fake.closed == [] and fake.presentations == presentation


@pytest.mark.parametrize("case", ["null", "live", "session", "tab", "busy", "unavailable"])
def test_stop_refusal_ineligible_legacy_adoption_uses_doctor_and_preserves_status(
    case: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    sessions, fake, pane = setup_foreign(tmp_path, monkeypatch)
    prepare_legacy_dead(sessions, fake, pane)
    path = sessions.registry / "agents/foreign/agent.json"
    if case == "null":
        document = json.loads(path.read_text())
        document["foreign_shell_identity"] = None
        agent._atomic_json(str(path), document)
    elif case == "live":
        fake.infos[pane] = replace(fake.infos[pane], agent="codex")
    elif case == "session":
        fake.infos[pane] = replace(fake.infos[pane], session_agent="codex", session_value="still-reported")
    elif case == "tab":
        fake.presentations = [replace(fake.presentations[0], tab_id="w1:replacement-tab")]
    elif case == "busy":
        fake.custom_at_idle_shell = False
    else:
        def unavailable(_pane: str) -> PaneShellProof | None:
            raise HerdrUnavailable("shell probe unavailable")

        monkeypatch.setattr(fake, "pane_idle_shell_identity", unavailable)
    before = path.read_bytes()
    run = _stop_cli("primary", sessions, monkeypatch)
    assert run(["--registry", str(sessions.registry), "stop", "foreign"]) == 75
    captured = capsys.readouterr()
    assert "legacy record has no identity-bound" in captured.err
    assert _stop_recovery_argv(captured.err)[3:] == ["doctor"]
    assert path.read_bytes() == before and fake.closed == []


@pytest.mark.parametrize("edition", ["primary", "legacy"])
@pytest.mark.parametrize("case", ["unreadable", "invalid", "mismatched"])
def test_stop_refusal_corrupt_move_intent_has_readonly_advice_and_no_inline_mutation(
    edition: str, case: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    manager._write_move_intent(record, "w-project")
    path = manager.registry / "agents/worker/move.json"
    if case == "unreadable":
        path.write_bytes(b"{")
    elif case == "invalid":
        agent._atomic_json(str(path), {})
    else:
        document = json.loads(path.read_text())
        document["source_pane_id"] = "w1:another-pane"
        agent._atomic_json(str(path), document)
    before = path.read_bytes()
    run = _stop_cli(edition, manager, monkeypatch)

    assert run(["--registry", str(manager.registry), "stop", "worker"]) == 75
    captured = capsys.readouterr()
    assert "durable intent" in captured.err and "rerun `agentctl move" not in captured.err
    assert _stop_recovery_argv(captured.err)[3:] == ["doctor"]
    assert path.read_bytes() == before and fake.closed == [] and fake.moves == []
    assert "rerun `agentctl move" in str(manager.status("worker")["probe_error"])


@pytest.mark.parametrize("operation", ["rename", "move"])
def test_stop_refusal_pending_advice_stays_readonly_after_original_operation_and_replacement(
    operation: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    first = manager.start("worker", cwd=str(tmp_path), harness="claude")
    restore = fake.rename_tab
    if operation == "rename":
        def interrupt(_tab: str, _label: str) -> None:
            raise HerdrUnavailable("interrupted rename")

        monkeypatch.setattr(fake, "rename_tab", interrupt)
        with pytest.raises(HerdrUnavailable):
            manager.rename("worker", "reviewer")
    else:
        manager.project_workspace = "project-agents"
        manager._write_move_intent(manager.get("worker"), "w-project")
    run = _stop_cli("primary", manager, monkeypatch)
    assert run(["--registry", str(manager.registry), "stop", "worker"]) == 75
    captured = capsys.readouterr()
    assert "incomplete" in captured.err and "rerun `agentctl" not in captured.err
    recovery = _stop_recovery_argv(captured.err)
    assert recovery[3:] == ["doctor"]

    if operation == "rename":
        monkeypatch.setattr(fake, "rename_tab", restore)
        assert manager.rename("worker", "reviewer")["recovered"] is True
        manager.stop("reviewer")
    else:
        manager.move_to_project_workspace("worker")
        manager.stop("worker")
        manager.project_workspace = None
        # The fake retains moved-name entries after their pane closes. Reflect
        # the completed runtime retirement before starting the replacement.
        fake.moved_named_panes.pop("worker", None)
    replacement = manager.start("worker", cwd=str(tmp_path), harness="claude")
    assert replacement["token"] != first["token"]
    # Refresh the facade's policy to the current manager before replaying the
    # old printed command; the command itself remains a read-only diagnostic.
    _stop_cli("primary", manager, monkeypatch)
    before = registry_bytes(manager.registry)
    effects = (list(fake.closed), list(fake.moves), dict(fake.labels))
    assert cli.main(recovery[1:]) in (0, 1)
    capsys.readouterr()
    assert registry_bytes(manager.registry) == before
    assert (fake.closed, fake.moves, fake.labels) == effects
    assert manager.get("worker").token == replacement["token"]


@pytest.mark.parametrize("edition", ["primary", "legacy"])
@pytest.mark.parametrize("asserted", [False, True])
def test_stop_refusal_pending_revive_uses_only_the_journal_generation(
    edition: str, asserted: bool, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch)
    write = recovery._write_journal
    interrupted = False

    def interrupt(journal_manager: ManagedAgents, journal: dict[str, object]) -> None:
        nonlocal interrupted
        if journal["phase"] == "ready" and not interrupted:
            interrupted = True
            raise AgentDeliveryError("interrupted ready publication")
        write(journal_manager, journal)

    monkeypatch.setattr(recovery, "_write_journal", interrupt)
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker")
    run = _stop_cli(edition, manager, monkeypatch)
    options = ["--expected-token=another-generation"] if asserted else []
    before = registry_bytes(manager.registry)
    assert run(["--registry", str(manager.registry), "stop", "worker", *options]) == 75
    captured = capsys.readouterr()
    assert "revive" in captured.err and "incomplete" in captured.err
    advice = _stop_recovery_argv(captured.err)
    assert registry_bytes(manager.registry) == before and fake.closed == []
    if asserted:
        assert advice[3:] == ["doctor"]
    else:
        assert advice[3:] == ["revive", "worker", "--expected-token=" + token_marker(old.token)]
        assert cli.main(advice[1:]) == 0
        assert json.loads(capsys.readouterr().out)["revived"] is True
        assert len(fake.launched) == 2 and fake.closed == [old.tab_id]


def test_revive_retries_a_stale_native_report_without_relaxing_ordinary_session_routing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import agent, revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="muse",
                                     session_agent=old.session_agent, session_value=old.session_value)
    write = recovery._write_journal

    def interrupt(journal_manager: ManagedAgents, journal: dict[str, object]) -> None:
        if journal["phase"] == "ready":
            raise AgentDeliveryError("interrupted before ready publication")
        write(journal_manager, journal)

    monkeypatch.setattr(recovery, "_write_journal", interrupt)
    with pytest.raises(AgentDeliveryError, match="interrupted before ready publication"):
        manager.revive("worker")
    assert len(fake.launched) == 2 and fake.closed == []
    with pytest.raises(AgentDeliveryError, match="exactly one live pane"):
        agent.resolve_target(manager.client, agent.Target(session_agent=old.session_agent, session_value=old.session_value))
    before = registry_bytes(manager.registry)
    assert manager.revive("worker", dry_run=True)["action"] == "recover"
    assert registry_bytes(manager.registry) == before
    monkeypatch.setattr(recovery, "_write_journal", write)
    assert manager.revive("worker", expected_token=old.token)["revived"] is True
    assert len(fake.launched) == 2 and fake.closed == [old.tab_id]


@pytest.mark.parametrize("change", ["third-session", "old-shell", "old-alive"])
def test_revive_stale_session_exclusion_requires_the_same_dead_generation(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="muse",
                                     session_agent=old.session_agent, session_value=old.session_value)
    proof = recovery._proof(manager, old)
    guarded = recovery._candidate_manager(manager, old, proof).client
    if change == "third-session":
        fake.presentations.append(Pane("w1:third", "w1:third-tab", "w1"))
        fake.infos["w1:third"] = replace(fake.infos[old.pane_id], pane_id="w1:third", agent="muse", status="idle")
        with pytest.raises(AgentDeliveryError):
            manager.revive("worker")
        assert not (manager.registry / "archive" / f"worker-{old.token}").exists()
    else:
        if change == "old-shell":
            fake.foreign_shell_identity = replace(fake.foreign_shell_identity,
                                                   starttime_ticks=fake.foreign_shell_identity.starttime_ticks + 1)
        else:
            monkeypatch.setattr(fake, "process_liveness", lambda _identity: "alive")
        with pytest.raises(AgentDeliveryError):
            guarded.panes()
        assert len(fake.launched) == 1
    assert fake.closed == [] and fake.submitted == []


@pytest.mark.parametrize("change", ["duplicate", "tab", "workspace", "missing"])
def test_revive_exclusion_validates_the_exact_filtered_census(
    change: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    from agentctl import revive as recovery
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="muse",
                                     session_agent=old.session_agent, session_value=old.session_value)
    proof = recovery._proof(manager, old)
    guarded = recovery._candidate_manager(manager, old, proof).client
    census = fake.panes()
    if change == "duplicate":
        census = (*census, census[0])
    elif change == "missing":
        census = ()
    else:
        census = (replace(census[0], **{f"{change}_id": "changed"}),)
    monkeypatch.setattr(recovery, "_proof", lambda _manager, _record: proof)
    monkeypatch.setattr(fake, "panes", lambda: census)
    with pytest.raises(AgentDeliveryError, match="census"):
        guarded.panes()
    assert len(fake.launched) == 1 and fake.closed == []


def test_revive_retry_rechecks_native_uniqueness_in_other_workspaces(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="muse")
    assert old.pane_id is not None
    fake.infos[old.pane_id] = replace(fake.infos[old.pane_id], agent="muse",
                                     session_agent=old.session_agent, session_value=old.session_value)

    def interrupt(_pinned: subagents_module._PinnedAgentDirectory, _destination: Path, *, expected_record: bytes) -> None:
        raise AgentDeliveryError("interrupted before archival")

    monkeypatch.setattr(manager, "_publish_pinned_directory", interrupt)
    with pytest.raises(AgentDeliveryError, match="interrupted before archival"):
        manager.revive("worker")
    fake.presentations.append(Pane("w2:third", "w2:third-tab", "w2"))
    fake.infos["w2:third"] = replace(fake.infos[old.pane_id], pane_id="w2:third", workspace_id="w2",
                                     agent="muse", status="idle")

    def census(workspace: str | None = None) -> tuple[Pane, ...]:
        return tuple(pane for pane in fake.presentations if workspace is None or pane.workspace_id == workspace)

    monkeypatch.setattr(fake, "panes", census)
    before = registry_bytes(manager.registry)
    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked" and "exactly one live pane" in str(plan["reason"])
    with pytest.raises(AgentDeliveryError):
        manager.revive("worker", expected_token=old.token)
    assert registry_bytes(manager.registry) == before and len(fake.launched) == 2 and fake.closed == []


# Registry layout 2 (#593 registry-agents-subdir).

from agentctl import registry_layout  # noqa: E402


def _layout_one(registry: Path, *names: str) -> None:
    registry.mkdir(mode=0o700, exist_ok=True)
    for name in names:
        directory = registry / name
        directory.mkdir(mode=0o700)
        (directory / "agent.json").write_text(json.dumps({"name": name}), encoding="utf-8")
        for lock in (f".{name}.lock", f".{name}.rank.lock"):
            os.close(agent._open_private_lock(str(registry / lock), "test lock"))


def test_layout_migration_moves_idle_agents_once_and_keeps_fixed_items(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha", "beta")
    (registry / "profiles.json").write_text("{}", encoding="utf-8")
    for fixed in (".identity.lock", ".coordinator.lock", ".gone.lock"):
        os.close(agent._open_private_lock(str(registry / fixed), "test lock"))
    dry = registry_layout.migrate(registry, apply=False, wait=0)
    assert dry["would_move"] == ["alpha", "beta"] and dry["would_remove_lock_files"] == 5
    assert (registry / "alpha/agent.json").is_file()
    first = registry_layout.migrate(registry, apply=True, wait=0)
    assert (first["layout_before"], first["layout"]) == ("1", "2")
    assert first["moved"] == ["alpha", "beta"] and first["removed_lock_files"] == 5
    assert sorted(path.name for path in registry.iterdir()) == [
        ".coordinator.lock", ".identity.lock", ".renames", "agents", "aliases", "locks", "profiles.json",
    ]
    assert [path.name for path in (registry / ".renames").iterdir()] == [registry_layout.RENAMES_TRIPWIRE]
    assert registry_layout.is_tripwire(registry / "agents/agent.json")
    second = registry_layout.migrate(registry, apply=True, wait=0)
    assert second["moved"] == [] and second["removed_lock_files"] == 0
    assert registry_layout.auto_migrate(registry) is None


def test_layout_migration_never_moves_known_or_unknown_directories(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    reports = registry / "restore" / "reports"
    reports.mkdir(parents=True)
    (reports / "11111111-2222-3333-4444-555555555555.json").write_text('{"complete": true}', encoding="utf-8")
    mystery = registry / "mystery"
    mystery.mkdir(mode=0o700)
    (mystery / "notes.txt").write_text("not an agent", encoding="utf-8")
    report = registry_layout.migrate(registry, apply=True, wait=0)
    assert report["moved"] == ["alpha"] and report["strays"] == ["mystery"]
    assert (reports / "11111111-2222-3333-4444-555555555555.json").is_file()
    assert not (registry / "agents/restore").exists()
    assert (mystery / "notes.txt").is_file() and not (registry / "agents/mystery").exists()
    assert not registry_layout.is_agent_name("restore")
    assert not registry_layout.is_agent_name("restore-reports")


def test_layout_migration_leaves_busy_self_named_and_conflicting_agents(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "busy", "runner", "twice", "idle")
    (registry / "runner/agent.json").write_text(
        json.dumps({"name": "runner", "runtime_home": str(registry / "runner/runtime")}), encoding="utf-8")
    registry_layout.prepare(registry)
    (registry / "agents/twice").mkdir(mode=0o700)
    held = agent._open_private_lock(str(registry / ".busy.lock"), "test lock")
    try:
        fcntl.flock(held, fcntl.LOCK_EX)
        report = registry_layout.migrate(registry, apply=True, wait=0)
    finally:
        os.close(held)
    assert report["moved"] == ["idle"] and report["conflicts"] == ["twice"]
    reasons = {row["name"]: row["reason"] for row in cast(list[dict[str, str]], report["left"])}
    assert reasons["busy"] == "its lifecycle lock is busy"
    assert "runtime home" in reasons["runner"]
    assert report["layout"] == "mixed"
    notice = registry_layout.notice(report)
    assert notice is not None and "moved 1 agent(s)" in notice and "left 2" in notice
    with pytest.raises(AgentDeliveryError, match="both registry layouts"):
        registry_layout.directory(registry, "twice")
    assert registry_layout.migrate(registry, apply=True, wait=0)["moved"] == ["busy"]


def test_auto_migration_can_be_turned_off_and_a_stale_lock_is_retaken(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    assert registry_layout.auto_migrate(
        registry, lambda name: "0" if name == "AGENTCTL_LAYOUT_AUTO_MIGRATE" else None) is None
    path = registry_layout.lock_paths(registry, "alpha", registry_layout.LEGACY).lifecycle
    descriptor = agent._open_private_lock(str(path), "test lock")
    try:
        assert registry_layout.lock_still_current(registry, "alpha", registry_layout.LEGACY, descriptor, path)
        notice = registry_layout.auto_migrate(registry, lambda _name: None)
        assert notice is not None and "moved 1 agent(s)" in notice
        assert not registry_layout.lock_still_current(registry, "alpha", registry_layout.LEGACY, descriptor, path)
    finally:
        os.close(descriptor)
    assert registry_layout.locate(registry, "alpha") == registry_layout.CURRENT


def test_a_build_older_than_layout_two_fails_closed_on_the_tripwire(tmp_path: Path) -> None:
    """Layout-1 builds read every name-shaped entry as an agent and refuse a record that is not
    a JSON object when they prove pane ownership; the tripwire is exactly such a record."""
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    registry_layout.migrate(registry, apply=True, wait=0)
    names = [path.name for path in registry.iterdir() if subagents_module._NAME.fullmatch(path.name)
             and path.name != "archive"]
    assert sorted(names) == ["agents", "aliases", "locks"]
    document = json.loads((registry / "agents/agent.json").read_text(encoding="utf-8"))
    assert not isinstance(document, dict)


def test_new_agents_and_renames_use_layout_two(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="codex")
    assert (manager.registry / "agents/worker/agent.json").is_file()
    assert (manager.registry / "locks/worker.lock").is_file()
    assert not (manager.registry / "worker").exists()
    assert not (manager.registry / ".worker.lock").exists()
    with pytest.raises(AgentDeliveryError, match="reserved"):
        manager.start("locks", cwd=str(tmp_path), harness="codex")


def test_layout_migration_leaves_a_wrapper_held_agent_and_moves_an_identity_agent(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "served", "identity")
    held = agent._open_private_lock(str(registry / "served/headless.lock"), "test lock")
    try:
        fcntl.flock(held, fcntl.LOCK_EX)
        report = registry_layout.migrate(registry, apply=True, wait=0)
    finally:
        os.close(held)
    assert report["moved"] == ["identity"]
    left = cast(list[dict[str, str]], report["left"])
    # The holder is named when /proc/locks shows it; whether the lock is held never depends on
    # that read (#2636).
    assert left[0]["name"] == "served" and left[0]["reason"].startswith("in use")
    assert (registry / ".identity.lock").exists()
    assert registry_layout.migrate(registry, apply=True, wait=0)["moved"] == ["served"]


def test_layout_migration_leaves_a_held_agent_when_proc_locks_misses_the_holder(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2636 agentctl-layout-migration-held-check-fails-open: a read of /proc/locks can miss a
    held lock's line on a busy host. Hide every line: the held lock must still keep the agent
    where it is, in the report and in the move, and the reason says no holder was named."""
    registry = tmp_path / "registry"
    _layout_one(registry, "served", "idle")
    (registry / "served/queue/inflight").mkdir(mode=0o700, parents=True)
    monkeypatch.setattr(registry_layout, "_flock_holder", lambda _path: None)
    for held_name in ("headless.lock", "queue/.delivery.lock", "queue/inflight/item.json.claim"):
        held = agent._open_private_lock(str(registry / "served" / held_name), "test lock")
        try:
            fcntl.flock(held, fcntl.LOCK_EX)
            dry = registry_layout.migrate(registry, apply=False, wait=0)
            assert dry["would_move"] == ["idle"], (held_name, dry)
            assert dry["left"] == [{"name": "served", "reason": f"in use: another process holds {held_name}"}]
        finally:
            os.close(held)
    # A report writes nothing: the lock files a move creates ahead are not there.
    assert not (registry / "idle/headless.lock").exists()
    held = agent._open_private_lock(str(registry / "served/queue/.delivery.lock"), "test lock")
    try:
        fcntl.flock(held, fcntl.LOCK_EX)
        report = registry_layout.migrate(registry, apply=True, wait=0)
    finally:
        os.close(held)
    assert report["moved"] == ["idle"]
    assert report["left"] == [{"name": "served", "reason": "in use: another process holds queue/.delivery.lock"}]
    assert registry_layout.locate(registry, "served") == registry_layout.LEGACY
    # A report takes the locks and gives them back: once the holder is gone, it moves.
    assert registry_layout.migrate(registry, apply=True, wait=0)["moved"] == ["served"]


def test_layout_migration_lists_the_agent_lock_files_again_after_taking_them(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2636 (c): a lock file that appears after the first listing (taken by a process that came
    while the migration was taking the others) is found by the next listing and keeps the agent."""
    registry = tmp_path / "registry"
    _layout_one(registry, "served")
    real_take = registry_layout._take_lock_files
    late: list[int] = []

    def take_while_a_lock_appears(directory: Path, paths: list[Path], taken: list[int]) -> str | None:
        if not late:
            late.append(agent._open_private_lock(str(registry / "served/late.lock"), "test lock"))
            fcntl.flock(late[0], fcntl.LOCK_EX)
        return real_take(directory, paths, taken)

    monkeypatch.setattr(registry_layout, "_take_lock_files", take_while_a_lock_appears)
    try:
        report = registry_layout.migrate(registry, apply=True, wait=0)
    finally:
        for descriptor in late:
            os.close(descriptor)
    assert report["moved"] == []
    left = cast(list[dict[str, str]], report["left"])
    assert left[0]["name"] == "served" and left[0]["reason"].startswith("in use"), left
    assert left[0]["reason"].endswith("holds late.lock"), left
    assert registry_layout.locate(registry, "served") == registry_layout.LEGACY


@pytest.mark.parametrize(("unlistable", "held_name"), [
    ("", "headless.lock"),
    ("queue", "queue/.delivery.lock"),
    ("queue/inflight", "queue/inflight/item.json.claim"),
])
def test_layout_migration_leaves_an_agent_whose_lock_files_cannot_be_listed(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, unlistable: str, held_name: str) -> None:
    """#2636: a directory of the agent that cannot be listed (out of descriptors, out of memory)
    must not read as "no lock files": the lock held in it keeps the agent, in the report and the
    move, and the reason says the listing failed."""
    registry = tmp_path / "registry"
    _layout_one(registry, "served")
    (registry / "served/queue/inflight").mkdir(mode=0o700, parents=True)
    target = registry / "served" / unlistable if unlistable else registry / "served"
    real_iterdir = Path.iterdir

    def iterdir(self: Path) -> Iterator[Path]:
        if self == target:
            raise OSError(errno.EMFILE, "Too many open files", str(self))
        return real_iterdir(self)

    held = agent._open_private_lock(str(registry / "served" / held_name), "test lock")
    try:
        fcntl.flock(held, fcntl.LOCK_EX)
        monkeypatch.setattr(Path, "iterdir", iterdir)
        dry = registry_layout.migrate(registry, apply=False, wait=0)
        report = registry_layout.migrate(registry, apply=True, wait=0)
        monkeypatch.undo()
    finally:
        os.close(held)
    for outcome in (dry, report):
        left = cast(list[dict[str, str]], outcome["left"])
        assert [entry["name"] for entry in left] == ["served"], outcome
        assert left[0]["reason"].startswith("cannot list its lock files:"), left
        assert "Too many open files" in left[0]["reason"], left
    assert registry_layout.locate(registry, "served") == registry_layout.LEGACY


def test_layout_migration_holds_the_agent_locks_across_the_move(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2636: the migration takes every lock file in the agent directory and holds it through the
    rename, so a wrapper or drain starting mid-move is refused instead of running in a directory
    that is moving; every lock is free again once the move is done."""
    registry = tmp_path / "registry"
    _layout_one(registry, "served")
    (registry / "served/queue/inflight").mkdir(mode=0o700, parents=True)
    names = ("headless.lock", "queue/.binding.lock", "queue/.delivery.lock", "queue/inflight/item.json.claim")
    # The agent never ran headless and its queue locks were never made: a starter would create
    # them, so the move creates them first, inside the directory it moves (#2636 (c)).
    os.close(agent._open_private_lock(str(registry / "served/queue/inflight/item.json.claim"), "test lock"))
    real_rename = subagents_module._rename_directory_noreplace_at
    refused: list[str] = []
    go_read, go_write = os.pipe()
    children: list[int] = []

    def rename_with_a_taker(source: int, old: str, destination: int, new: str) -> None:
        for name in names:
            # A starter opens its lock file the way a starting wrapper does, creating it if
            # missing.
            taker = os.open(registry / "served" / name, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o600)
            try:
                fcntl.flock(taker, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                refused.append(name)
            finally:
                os.close(taker)
        # A child forked while the locks are held shares their open file descriptions until it
        # execs; this one never execs until told to. Released by close alone, every lock would
        # stay held through it (#2604).
        child = os.fork()
        if child == 0:
            try:
                os.close(go_write)
                os.read(go_read, 1)
            finally:
                os._exit(0)
        children.append(child)
        real_rename(source, old, destination, new)

    monkeypatch.setattr(subagents_module, "_rename_directory_noreplace_at", rename_with_a_taker)
    try:
        os.close(go_read)
        assert registry_layout.migrate(registry, apply=True, wait=0)["moved"] == ["served"]
        assert refused == list(names)
        assert len(children) == 1
        for path in [registry / "agents/served" / name for name in names] + [
                registry / "locks/served.lock", registry / ".identity.lock"]:
            taker = os.open(path, os.O_RDWR | os.O_CLOEXEC)
            try:
                fcntl.flock(taker, fcntl.LOCK_EX | fcntl.LOCK_NB)
            finally:
                os.close(taker)
    finally:
        os.close(go_write)
        for child in children:
            os.waitpid(child, 0)


def test_a_stray_left_by_an_older_queue_writer_is_reported_not_moved(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "coordinator")
    registry_layout.migrate(registry, apply=True, wait=0)
    (registry / "coordinator/queue/inbox").mkdir(parents=True)
    assert registry_layout.locate(registry, "coordinator") == registry_layout.CURRENT
    report = registry_layout.migrate(registry, apply=True, wait=0)
    assert (report["strays"], report["conflicts"], report["moved"]) == (["coordinator"], [], [])
    assert registry_layout.auto_migrate(registry, lambda _name: None) is None
    (registry / "agents/agent.json").write_text('{"name": "agents"}', encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="named 'agents'"):
        registry_layout.prepare(registry)


def test_layout_migration_refuses_agents_subdirectory_of_layout2_registry(tmp_path: Path) -> None:
    """Regression 2026-10-31: REGISTRY=<registry>/agents nested the whole fleet."""
    registry = tmp_path / "reg"
    agents = registry / "agents"
    agents.mkdir(parents=True)
    (agents / "agent.json").write_text('"sentinel"')
    (agents / "lane-a").mkdir()
    with pytest.raises(AgentDeliveryError, match="agents/ subdirectory"):
        registry_layout.migrate(agents, apply=True, wait=0)
    assert (agents / "lane-a").is_dir()
    assert not (agents / "agents").exists()
    assert registry_layout.auto_migrate(agents) is None or "could not move" in (registry_layout.auto_migrate(agents) or "")
    assert (agents / "lane-a").is_dir()


# Python ordinary lifecycle-lock deference (#2834 agentctl-delivery-lag,
# Slice B). Direct flock fixtures only, no Rust binary: a registered
# ranked waiter is a shared hold on its gate, and every wait is
# synchronised by the parked sleep that probes gate and lock state and
# then changes it, never by an elapsed-time verdict.


def _flock_free(path: Path) -> bool:
    descriptor = os.open(path, os.O_RDWR | os.O_CLOEXEC)
    try:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        return True
    finally:
        os.close(descriptor)


def _hold_flock(path: Path, operation: int) -> int:
    descriptor = agent._open_private_lock(str(path), "test lock")
    fcntl.flock(descriptor, operation)
    return descriptor


def _let_flock_go(descriptor: int) -> None:
    fcntl.flock(descriptor, fcntl.LOCK_UN)
    os.close(descriptor)


def _counted_sleeps(hook: Callable[[int], None]) -> tuple[list[float], Callable[[float], None]]:
    sleeps: list[float] = []

    def sleep(seconds: float) -> None:
        sleeps.append(seconds)
        hook(len(sleeps))

    return sleeps, sleep


def _parked_ordinary_sleeps(monkeypatch: pytest.MonkeyPatch,
                            hook: Callable[[int], None]) -> list[float]:
    """The real ordinary acquisition, with its sleep parked on `hook`."""
    original = agent._acquire_ordinary_flocks
    sleeps, sleep = _counted_sleeps(hook)

    def acquire(locks: Sequence[tuple[int, int, int]], *, counted: bool,
                deadline: float | None = None) -> list[bool] | None:
        return original(locks, counted=counted, deadline=deadline, sleep=sleep)

    monkeypatch.setattr(agent, "_acquire_ordinary_flocks", acquire)
    return sleeps


def _ordinary_descriptors(root: Path, count: int) -> tuple[list[tuple[Path, Path, Path]],
                                                           list[tuple[int, int, int]]]:
    root.mkdir(mode=0o700, parents=True)
    paths = [(root / f"{index}.lock", root / f"{index}.rank.lock", root / f"{index}.watcher.lock")
             for index in range(count)]
    return paths, [(agent._open_private_lock(str(lock), "test lock"),
                    agent._open_private_lock(str(urgent), "test lock"),
                    agent._open_private_lock(str(watcher), "test lock"))
                   for lock, urgent, watcher in paths]


def _close_descriptors(sets: Sequence[tuple[int, int, int]]) -> None:
    for descriptors in sets:
        for descriptor in descriptors:
            os.close(descriptor)


def test_ordinary_acquisition_tries_urgent_gates_then_watcher_gates_then_locks(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    _paths, sets = _ordinary_descriptors(tmp_path / "set", 2)
    (legacy, legacy_urgent, legacy_watcher), (current, current_urgent, current_watcher) = sets
    original = fcntl.flock
    calls: list[tuple[int, int]] = []

    def recorded(descriptor: int, operation: int) -> None:
        calls.append((descriptor, operation))
        original(descriptor, operation)

    monkeypatch.setattr(fcntl, "flock", recorded)
    try:
        assert agent._acquire_ordinary_flocks(sets, counted=False) == [True, True]
        # Not per-layout pairs, and no gate let go before the lock
        # attempts it guards: every urgent gate, every watcher gate, the
        # locks in set order, and only then the gates.
        attempt = fcntl.LOCK_EX | fcntl.LOCK_NB
        assert calls == [(descriptor, attempt) for descriptor in (
            legacy_urgent, current_urgent, legacy_watcher, current_watcher, legacy, current
        )] + [(descriptor, fcntl.LOCK_UN) for descriptor in (
            legacy_urgent, current_urgent, legacy_watcher, current_watcher)]
    finally:
        monkeypatch.undo()
        agent._unlock_flocks([legacy, current])
        _close_descriptors(sets)


def test_ordinary_acquisition_error_releases_partial_holds_and_counts_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    paths, sets = _ordinary_descriptors(tmp_path / "set", 2)
    original = fcntl.flock

    def planted(descriptor: int, operation: int) -> None:
        if descriptor == sets[1][0] and operation & fcntl.LOCK_EX:
            raise OSError("planted lock failure")
        original(descriptor, operation)

    monkeypatch.setattr(fcntl, "flock", planted)
    try:
        with pytest.raises(OSError, match="planted lock failure"):
            agent._acquire_ordinary_flocks(sets, counted=True)
        assert all(_flock_free(path) for one in paths for path in one)
        monkeypatch.undo()
        # Nothing was counted either: the same set is taken for real, not
        # answered as a nested hold of a lock nobody holds.
        assert agent._acquire_ordinary_flocks(sets, counted=True) == [True, True]
        assert not _flock_free(paths[0][0]) and not _flock_free(paths[1][0])
        for lock, _urgent, _watcher in sets:
            agent._release_flock(lock, True)
    finally:
        monkeypatch.undo()
        _close_descriptors(sets)


def test_ordinary_deference_cap_is_sticky_and_resets_on_a_free_gate_poll(tmp_path: Path) -> None:
    assert agent._PRIORITY_DEFERENCE_SECONDS == 300.0
    # Sticky: the cap is reached while the lock is busy, and the next
    # gate-refusal poll tries the lock again instead of deferring anew.
    paths, sets = _ordinary_descriptors(tmp_path / "sticky", 1)
    lock, urgent, _watcher = paths[0]
    gate = _hold_flock(urgent, fcntl.LOCK_SH)
    blocker: list[int] = []
    clock = [0.0]

    def sticky(count: int) -> None:
        if count == 1:
            assert _flock_free(lock)  # deferred before the cap, lock free
            blocker.append(_hold_flock(lock, fcntl.LOCK_EX))
            clock[0] = 5.0
        elif count == 2:
            _let_flock_go(blocker.pop())
        else:
            raise AssertionError(f"unexpected sleep {count}")

    sleeps, sleep = _counted_sleeps(sticky)
    try:
        assert agent._acquire_ordinary_flocks(
            sets, counted=False, deference=5.0, sleep=sleep,
            monotonic=lambda: clock[0]) == [True]
        # Taken at the cap with no gates held: the shared gate is still
        # there, and it alone would have refused an exclusive gate.
        assert sleeps == [0.01, 0.01] and not _flock_free(lock) and not _flock_free(urgent)
        agent._unlock_flocks([sets[0][0]])
    finally:
        _let_flock_go(gate)
        _close_descriptors(sets)

    # Reset: a poll that obtains every gate clears the cap even when its
    # lock is then busy, so a busy lock with free gates consumes none of
    # it and a later registered waiter is deferred to in full.
    paths, sets = _ordinary_descriptors(tmp_path / "reset", 1)
    lock, urgent, _watcher = paths[0]
    holders = [_hold_flock(urgent, fcntl.LOCK_SH)]
    clock = [0.0]

    def reset(count: int) -> None:
        if count == 1:
            assert _flock_free(lock)
            _let_flock_go(holders.pop())
            holders.append(_hold_flock(lock, fcntl.LOCK_EX))
            clock[0] = 100.0  # long past the cap, but the gates are free
        elif count == 2:
            _let_flock_go(holders.pop())
            holders.append(_hold_flock(urgent, fcntl.LOCK_SH))
        elif count == 3:
            assert _flock_free(lock)  # reset, so this waiter defers again
            _let_flock_go(holders.pop())
        else:
            raise AssertionError(f"unexpected sleep {count}")

    sleeps, sleep = _counted_sleeps(reset)
    try:
        assert agent._acquire_ordinary_flocks(
            sets, counted=False, deference=5.0, sleep=sleep,
            monotonic=lambda: clock[0]) == [True]
        assert sleeps == [0.01, 0.01, 0.01] and not _flock_free(lock)
        agent._unlock_flocks([sets[0][0]])
    finally:
        _close_descriptors(sets)


def test_ordinary_deadline_attempts_first(tmp_path: Path) -> None:
    def unexpected(_count: int) -> None:
        raise AssertionError("a deadline already past is exactly one attempt")

    _sleeps, sleep = _counted_sleeps(unexpected)
    paths, sets = _ordinary_descriptors(tmp_path / "deadline", 1)
    lock, urgent, _watcher = paths[0]
    try:
        # A deadline already past: free succeeds, a held gate or a held
        # lock is busy, and none of them sleeps.
        assert agent._acquire_ordinary_flocks(
            sets, counted=False, deadline=0.0, sleep=sleep, monotonic=lambda: 0.0) == [True]
        agent._unlock_flocks([sets[0][0]])
        for path, operation in ((urgent, fcntl.LOCK_SH), (lock, fcntl.LOCK_EX)):
            held = _hold_flock(path, operation)
            try:
                assert agent._acquire_ordinary_flocks(
                    sets, counted=False, deadline=0.0, sleep=sleep,
                    monotonic=lambda: 0.0) is None
            finally:
                _let_flock_go(held)
        # The sleep is untruncated and the attempt comes before the
        # check, so an attempt just after the deadline can still succeed
        # -- and one that finds the lock busy then gives up, unslept.
        for freed in (True, False):
            blocker = [_hold_flock(lock, fcntl.LOCK_EX)]
            clock = [0.0]

            def overshoot(count: int, blocker: list[int] = blocker, clock: list[float] = clock,
                          freed: bool = freed) -> None:
                assert count == 1
                clock[0] = 6.0
                if freed:
                    _let_flock_go(blocker.pop())

            sleeps, parked = _counted_sleeps(overshoot)
            outcome = agent._acquire_ordinary_flocks(
                sets, counted=False, deadline=5.0, sleep=parked, monotonic=lambda: clock[0])
            assert outcome == ([True] if freed else None) and sleeps == [0.01]
            if freed:
                agent._unlock_flocks([sets[0][0]])
            else:
                _let_flock_go(blocker.pop())
    finally:
        _close_descriptors(sets)


def test_python_lifecycle_lock_is_ordinary_in_both_layouts(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)

    def unexpected(count: int) -> None:
        raise AssertionError(f"a free lock slept {count} time(s)")

    _parked_ordinary_sleeps(monkeypatch, unexpected)
    # Layout 2 alone, an absent agent included: taken at once, the gates
    # created and free while the body runs, the lock held.
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    with manager._lock("alpha"):
        assert all(path.is_file() for path in current)
        assert not _flock_free(current.lifecycle)
        assert _flock_free(current.urgent_gate) and _flock_free(current.watcher_gate)
    assert _flock_free(current.lifecycle)
    # Layout 1: both locks held, all four gates free.
    _layout_one(manager.registry, "beta")
    legacy = registry_layout.lock_paths(manager.registry, "beta", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "beta", registry_layout.CURRENT)
    with manager._lock("beta"):
        assert all(path.is_file() for path in (*legacy, *current))
        assert not _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
        assert all(_flock_free(gate) for gate in (
            legacy.urgent_gate, legacy.watcher_gate, current.urgent_gate, current.watcher_gate))
    assert _flock_free(legacy.lifecycle) and _flock_free(current.lifecycle)


@pytest.mark.parametrize("index", [0, 1, 2, 3],
                         ids=["legacy-urgent", "current-urgent", "legacy-watcher", "current-watcher"])
def test_each_gate_alone_defers_a_layout_one_python_lock(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, index: int) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "alpha")
    registry_layout.prepare_locks(manager.registry)
    legacy = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    gates = [legacy.urgent_gate, current.urgent_gate, legacy.watcher_gate, current.watcher_gate]
    waiter = [_hold_flock(gates[index], fcntl.LOCK_SH)]

    def parked(count: int) -> None:
        assert count == 1
        # A free lifecycle lock, waited on: the failed attempt left no
        # gate and no lock held, only the waiter's own shared gate.
        assert _flock_free(legacy.lifecycle) and _flock_free(current.lifecycle)
        assert [_flock_free(gate) for gate in gates] == [one != index for one in range(4)]
        _let_flock_go(waiter.pop())

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    with manager._lock("alpha"):
        assert not _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
    assert sleeps == [0.01]


def test_a_busy_second_lock_leaves_no_partial_python_hold(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "alpha")
    registry_layout.prepare_locks(manager.registry)
    legacy = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    blocker = [_hold_flock(current.lifecycle, fcntl.LOCK_EX)]

    def parked(count: int) -> None:
        assert count == 1
        # The first lock was let go before sleeping, and the gates with it.
        assert _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
        assert all(_flock_free(gate) for gate in (
            legacy.urgent_gate, legacy.watcher_gate, current.urgent_gate, current.watcher_gate))
        _let_flock_go(blocker.pop())

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    with manager._lock("alpha"):
        assert not _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
    assert sleeps == [0.01]


def test_a_nested_python_lock_never_defers_to_its_own_waiter(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "alpha", "identity")

    def unexpected(count: int) -> None:
        raise AssertionError(f"a nested hold slept {count} time(s)")

    _parked_ordinary_sleeps(monkeypatch, unexpected)
    legacy = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    with manager._lock("alpha"):
        # A ranked waiter registers behind the outer hold. The nested
        # hold is the holder, not a new waiter: it checks no gate, so it
        # neither stalls to the cap nor flocks against itself.
        waiter = _hold_flock(current.urgent_gate, fcntl.LOCK_SH)
        try:
            with manager._lock("alpha"):
                assert not _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
            # The inner exit keeps the locks; only the outer one frees them.
            assert not _flock_free(legacy.lifecycle) and not _flock_free(current.lifecycle)
        finally:
            _let_flock_go(waiter)
    assert _flock_free(legacy.lifecycle) and _flock_free(current.lifecycle)
    # A layout-1 `identity` agent's lock is the registry identity lock,
    # so the identity transaction nested under it stays reentrant.
    with manager._lock("identity"), manager._identity_transaction():
        assert not _flock_free(manager.registry / ".identity.lock")


def test_a_partly_held_python_set_checks_the_gates_and_skips_the_held_lock(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "identity")
    registry_layout.prepare_locks(manager.registry)
    current = registry_layout.lock_paths(manager.registry, "identity", registry_layout.CURRENT)
    with manager._identity_transaction():
        # The legacy lock is already this thread's, the current one is
        # not, so the whole gate set is checked: a registered watcher
        # defers the set, and the held lock is never flocked again.
        waiter = [_hold_flock(current.watcher_gate, fcntl.LOCK_SH)]

        def parked(count: int) -> None:
            assert count == 1
            assert not _flock_free(manager.registry / ".identity.lock")
            assert _flock_free(current.lifecycle)
            _let_flock_go(waiter.pop())

        sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
        with manager._lock("identity"):
            assert not _flock_free(current.lifecycle)
        assert sleeps == [0.01]
        # The lifecycle exit frees only what it took.
        assert _flock_free(current.lifecycle)
        assert not _flock_free(manager.registry / ".identity.lock")
    assert _flock_free(manager.registry / ".identity.lock")


def test_a_move_that_went_first_leaves_the_layout_two_lock_held(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "alpha")
    legacy = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    blocker = [_hold_flock(legacy.lifecycle, fcntl.LOCK_EX)]

    def parked(count: int) -> None:
        assert count == 1
        _let_flock_go(blocker.pop())
        report = registry_layout.migrate(manager.registry, apply=True, wait=0)
        assert report["moved"] == ["alpha"]

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    with manager._lock("alpha"):
        assert registry_layout.locate(manager.registry, "alpha") == registry_layout.CURRENT
        assert not _flock_free(current.lifecycle)
        assert _flock_free(current.urgent_gate) and _flock_free(current.watcher_gate)
        assert not legacy.lifecycle.exists()
    assert sleeps == [0.01] and _flock_free(current.lifecycle)

    # No retake, proved on the set itself: the kept lock is the very
    # descriptor the acquisition took, still held, and only the stale
    # legacy lock is let go. A competitor never gets a window.
    registry = tmp_path / "unit"
    _layout_one(registry, "alpha")
    registry_layout.prepare(registry)
    legacy = registry_layout.lock_paths(registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(registry, "alpha", registry_layout.CURRENT)
    files = registry_layout._open_lifecycle_locks(registry, "alpha", registry_layout.LEGACY)
    assert registry_layout._acquire_lifecycle_locks(files, counted=True)
    (registry / "alpha").rename(registry / "agents" / "alpha")
    kept = registry_layout._current_lifecycle_locks(registry, "alpha", files)
    assert kept is not None and [file.lock for file in kept] == [files[1].lock]
    assert not _flock_free(current.lifecycle) and _flock_free(legacy.lifecycle)
    registry_layout._close_lifecycle_locks(kept, counted=True)
    assert _flock_free(current.lifecycle)
    # An error in the still-current check lets the whole set go.
    files = registry_layout._open_lifecycle_locks(registry, "alpha", registry_layout.CURRENT)
    assert registry_layout._acquire_lifecycle_locks(files, counted=True)
    _layout_one(registry, "alpha")
    with pytest.raises(AgentDeliveryError, match="both registry layouts"):
        registry_layout._current_lifecycle_locks(registry, "alpha", files)
    assert files == [] and _flock_free(current.lifecycle)


def test_a_move_that_went_first_keeps_hardlinked_layout_locks_held(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    _layout_one(manager.registry, "alpha")
    registry_layout.prepare(manager.registry)
    legacy = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    os.link(legacy.lifecycle, current.lifecycle)
    assert os.path.samefile(legacy.lifecycle, current.lifecycle)
    blocker = [_hold_flock(legacy.lifecycle, fcntl.LOCK_EX)]

    def parked(count: int) -> None:
        assert count == 1
        _let_flock_go(blocker.pop())
        (manager.registry / "alpha").rename(manager.registry / "agents" / "alpha")

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    with manager._lock("alpha"):
        # The counted set took one real flock on the shared inode, through
        # the legacy name. Letting the stale name go must not close that
        # descriptor: a competitor still cannot take the current lock.
        assert registry_layout.locate(manager.registry, "alpha") == registry_layout.CURRENT
        assert not _flock_free(current.lifecycle)
        with manager._lock("alpha"):
            assert not _flock_free(current.lifecycle)
        assert not _flock_free(current.lifecycle)
    assert sleeps == [0.01] and _flock_free(current.lifecycle)


def test_a_set_no_lock_of_which_is_current_is_taken_again(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.registry.mkdir(mode=0o700, parents=True)
    registry_layout.prepare_locks(manager.registry)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    blocker = [_hold_flock(current.lifecycle, fcntl.LOCK_EX)]

    def parked(count: int) -> None:
        assert count == 1
        _let_flock_go(blocker.pop())
        # The opened lock is unlinked and a fresh file takes its path:
        # the acquisition holds an inode the path no longer names.
        current.lifecycle.unlink()
        os.close(agent._open_private_lock(str(current.lifecycle), "test lock"))

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    with manager._lock("alpha"):
        assert not _flock_free(current.lifecycle)
    assert sleeps == [0.01]


def test_opening_a_lifecycle_set_leaks_no_descriptor(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    registry_layout.prepare_locks(registry)
    original = agent._open_private_lock
    opened: list[int] = []

    def planted(path: str, purpose: str) -> int:
        if len(opened) == 4:
            raise AgentDeliveryError("planted lock open failure")
        opened.append(original(path, purpose))
        return opened[-1]

    monkeypatch.setattr(agent, "_open_private_lock", planted)
    with pytest.raises(AgentDeliveryError, match="planted lock open failure"):
        registry_layout._open_lifecycle_locks(registry, "alpha", registry_layout.LEGACY)
    assert len(opened) == 4
    for descriptor in opened:
        with pytest.raises(OSError):
            os.fstat(descriptor)


@pytest.mark.parametrize("index", [0, 1, 2, 3],
                         ids=["legacy-urgent", "current-urgent", "legacy-watcher", "current-watcher"])
def test_each_gate_alone_leaves_a_migrating_agent_where_it_is(tmp_path: Path, index: int) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    registry_layout.prepare(registry)
    legacy = registry_layout.lock_paths(registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(registry, "alpha", registry_layout.CURRENT)
    gates = [legacy.urgent_gate, current.urgent_gate, legacy.watcher_gate, current.watcher_gate]
    waiter = _hold_flock(gates[index], fcntl.LOCK_SH)
    try:
        report = registry_layout.migrate(registry, apply=True, wait=0)
        assert report["moved"] == []
        assert report["left"] == [{"name": "alpha", "reason": "its lifecycle lock is busy"}]
        assert (registry / "alpha/agent.json").is_file()
        assert _flock_free(legacy.lifecycle) and _flock_free(current.lifecycle)
        assert [_flock_free(gate) for gate in gates] == [one != index for one in range(4)]
    finally:
        _let_flock_go(waiter)
    assert registry_layout.migrate(registry, apply=True, wait=0)["moved"] == ["alpha"]


def test_migration_waits_with_no_partial_hold_and_is_not_reentrant(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha")
    registry_layout.prepare(registry)
    legacy = registry_layout.lock_paths(registry, "alpha", registry_layout.LEGACY)
    current = registry_layout.lock_paths(registry, "alpha", registry_layout.CURRENT)
    blocker = [_hold_flock(current.lifecycle, fcntl.LOCK_EX)]

    def parked(count: int) -> None:
        assert count == 1
        # One acquisition within the one --wait: the legacy lock is not
        # held while the current one is waited on, and no gate is either.
        assert _flock_free(legacy.lifecycle)
        assert all(_flock_free(gate) for gate in (
            legacy.urgent_gate, legacy.watcher_gate, current.urgent_gate, current.watcher_gate))
        _let_flock_go(blocker.pop())

    sleeps = _parked_ordinary_sleeps(monkeypatch, parked)
    assert registry_layout.migrate(registry, apply=True, wait=10)["moved"] == ["alpha"]
    assert sleeps == [0.01]

    # Non-reentrant: a thread already holding the lifecycle lock finds
    # it busy within the wait, and does not rename under its own hold.
    (tmp_path / "held").mkdir()
    manager, _fake = setup(tmp_path / "held", monkeypatch)
    _layout_one(manager.registry, "alpha")
    with manager._lock("alpha"):
        report = registry_layout.migrate(manager.registry, apply=True, wait=0)
    assert report["moved"] == []
    assert report["left"] == [{"name": "alpha", "reason": "its lifecycle lock is busy"}]
    assert (manager.registry / "alpha/agent.json").is_file()


def test_migration_counts_a_watcher_companion_that_was_there(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    _layout_one(registry, "alpha", "identity")
    for watcher in (".alpha.watcher.lock", ".identity.watcher.lock"):
        os.close(agent._open_private_lock(str(registry / watcher), "test lock"))
    dry = registry_layout.migrate(registry, apply=False, wait=0)
    # Alpha's three, and the identity agent's two gates: its bare lock is
    # the registry's fixed identity lock, in no count.
    assert dry["would_remove_lock_files"] == 5
    report = registry_layout.migrate(registry, apply=True, wait=0)
    assert report["moved"] == ["alpha", "identity"] and report["removed_lock_files"] == 5
    assert (registry / ".identity.lock").is_file()
    assert registry_layout.legacy_lock_files(registry) == []
    for name in ("alpha", "identity"):
        assert all(path.is_file() for path in
                   registry_layout.lock_paths(registry, name, registry_layout.CURRENT))
    # A companion the ranked attempt itself created is removed and not
    # counted, which the idle-agents case above pins at 5, dry and apply.


def test_a_watcher_only_residue_and_fixed_stem_gates_are_swept(tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    registry.mkdir(mode=0o700)
    for lock in (".gone.watcher.lock", ".identity.rank.lock", ".identity.watcher.lock",
                 ".coordinator.watcher.lock", ".identity.lock", ".coordinator.lock",
                 ".restore.lock"):
        os.close(agent._open_private_lock(str(registry / lock), "test lock"))
    assert registry_layout.legacy_lock_files(registry) == [
        ("coordinator", registry / ".coordinator.watcher.lock"),
        ("gone", registry / ".gone.watcher.lock"),
        ("identity", registry / ".identity.rank.lock"),
        ("identity", registry / ".identity.watcher.lock"),
    ]
    # The watcher-only residue makes the automatic migration run on the
    # next write, and the sweep takes every gate, no bare fixed lock.
    assert registry_layout.auto_migrate(registry, lambda _name: None) is None
    assert registry_layout.legacy_lock_files(registry) == []
    assert sorted(path.name for path in registry.iterdir()) == [
        ".coordinator.lock", ".identity.lock", ".restore.lock"]


def test_an_interrupted_python_lock_cleans_up_and_another_thread_contends(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.registry.mkdir(mode=0o700, parents=True)
    registry_layout.prepare_locks(manager.registry)
    current = registry_layout.lock_paths(manager.registry, "alpha", registry_layout.CURRENT)
    waiter = _hold_flock(current.urgent_gate, fcntl.LOCK_SH)

    def interrupted(count: int) -> None:
        assert count == 1
        raise KeyboardInterrupt

    _parked_ordinary_sleeps(monkeypatch, interrupted)
    try:
        with pytest.raises(KeyboardInterrupt), manager._lock("alpha"):
            raise AssertionError("an interrupted wait entered the body")
        assert _flock_free(current.lifecycle) and _flock_free(current.watcher_gate)
    finally:
        _let_flock_go(waiter)
    monkeypatch.undo()
    # No count or descriptor was left behind, and counted holds are this
    # thread's only: another thread finds the held lock busy at once.
    paths, sets = _ordinary_descriptors(tmp_path / "thread", 1)
    try:
        assert agent._acquire_ordinary_flocks(sets, counted=True) == [True]
        outcome: list[list[bool] | None] = []

        def contend() -> None:
            # Fresh descriptors: a flock belongs to the open file
            # description, so the holder's own would simply re-lock.
            theirs = [(agent._open_private_lock(str(paths[0][0]), "test lock"),
                       agent._open_private_lock(str(paths[0][1]), "test lock"),
                       agent._open_private_lock(str(paths[0][2]), "test lock"))]
            try:
                outcome.append(agent._acquire_ordinary_flocks(
                    theirs, counted=True, deadline=0.0, monotonic=lambda: 0.0,
                    sleep=lambda _seconds: (_ for _ in ()).throw(
                        AssertionError("a past deadline slept"))))
            finally:
                _close_descriptors(theirs)

        other = threading.Thread(target=contend)
        other.start()
        other.join(5)
        assert not other.is_alive() and outcome == [None]
        assert not _flock_free(paths[0][0])
        agent._release_flock(sets[0][0], True)
    finally:
        _close_descriptors(sets)
    with manager._lock("alpha"):
        assert not _flock_free(current.lifecycle)


def test_revive_refuses_a_hand_edited_non_listed_override(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 MUST5 (Python): an override outside the allow-list refuses
    # the relaunch instead of launching as written.
    path = _settings_profile(tmp_path)
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    old.args_override = ["--settings", "/evil.json"]
    manager._save(old)
    with pytest.raises(AgentDeliveryError, match="not allowed with set"):
        manager.revive("worker")


def test_revive_uses_record_effort_over_profile_effort(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 MUST6 (Python): one effort, the record's, in the launched
    # vector and the candidate record.
    path = _settings_profile(tmp_path)
    config = json.loads(path.read_text(encoding="utf-8"))
    config["profiles"]["claude-recovery"]["reasoning_effort"] = "high"
    path.write_text(json.dumps(config), encoding="utf-8")
    path.chmod(0o600)
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    old.reasoning_effort = "low"
    manager._save(old)
    result = manager.revive("worker")
    assert result["revived"] is True, result
    new = manager.get("worker")
    assert new.reasoning_effort == "low"
    efforts = [pair for pair in zip(new.arguments, new.arguments[1:], strict=False)
               if pair[0] == "--effort"]
    assert efforts == [("--effort", "low")], new.arguments


def test_python_allow_list_matches_rust_rules() -> None:
    # #2558 round 10: the same refused vectors in both editions.
    from agentctl.profiles import check_set_allow_list

    with pytest.raises(AgentDeliveryError, match="--strict-mcp-config|absolute path"):
        check_set_allow_list(
            "claude",
            ["--dangerously-skip-permissions", "--mcp-config", "/tmp/x.json"],
            ["--dangerously-skip-permissions", "--mcp-config", "/tmp/x.json"],
        )
    with pytest.raises(AgentDeliveryError, match="not allowed with set"):
        check_set_allow_list(
            "codex",
            ["--yolo"],
            ["--yolo", "--strict-mcp-config"],
        )


def test_python_save_stamps_a_set_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round 10: Python writes keep the v2-set stamp.
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile=None,
        harness_args=("--dangerously-skip-permissions",))
    old.args_override = ["--dangerously-skip-permissions"]
    manager._save(old)
    document = json.loads(
        (tmp_path / "registry/agents/worker/agent.json").read_text(encoding="utf-8"))
    assert document["launch_spec"]["schema"] == "agentctl-launch-spec/v2-set"


def _codex_profiles(tmp_path: Path, profiles: dict[str, object]) -> None:
    subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
    (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(mode=0o700)
    path = directory / "profiles.json"
    path.write_text(json.dumps({"schema": "agentctl-profiles/v1", "profiles": profiles}),
                    encoding="utf-8")
    path.chmod(0o600)


def test_status_redacts_the_last_change_log(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round-12 MUST (#1937), Python edition: the last-change log's
    # vectors redact in human-facing rows, as the top-level ones do.
    token = "sk-test-token-2558"
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude",
        harness_args=("--dangerously-skip-permissions",))
    old._unknown["args_change"] = {
        "change": "set", "by": "cli", "at": 0.0,
        "previous": ["--dangerously-skip-permissions", f"--api-key={token}"],
        "arguments": ["--dangerously-skip-permissions", f"--api-key={token}",
                      "--strict-mcp-config", "--mcp-config=/private-servers-2558.json"],
        "previous_reasoning_effort": None, "reasoning_effort": None,
        "effort_before_override": None,
    }
    manager._save(old)
    shown = manager.status("worker")
    for text in (json.dumps(shown), json.dumps(manager.list())):
        assert token not in text
        assert "private-servers-2558" not in text
    change = cast(dict[str, object], shown["args_change"])
    assert change["previous"] == ["--dangerously-skip-permissions", "--api-key=<set>"]
    assert token in json.dumps(manager.status("worker", show_argv=True))


def test_python_codex_override_status_composes_like_a_relaunch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round 11/12 SHOULD, Python edition: the composed vector of a
    # Codex set record (--no-alt-screen once, structured effort, base).
    _codex_profiles(tmp_path, {"codex-p": {
        "harness": "codex", "mode": "interactive", "reasoning_effort": "high",
        "argv": ["--yolo"], "env": {}}})
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="codex", profile="codex-p", harness_args=("--yolo",))
    old.args_override = ["--yolo"]
    old.reasoning_effort = "low"
    manager._save(old)
    assert manager.status("worker", show_argv=True)["effective_args"] == [
        "--no-alt-screen", "--config", "model_reasoning_effort=low", "--yolo"]
    assert manager.status("worker")["effective_args"] == [
        "--no-alt-screen", "--config", "<set>", "--yolo"]


def test_python_codex_no_mcp_status_renders_like_the_rust_edition(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round 11/12 SHOULD: as the Rust renderer, recorded per-server
    # disables are stripped before the current ones are added, so a stale
    # or repeated disable never shows.
    import agentctl.profiles as profiles_module

    _codex_profiles(tmp_path, {"codex-quiet": {
        "harness": "codex", "mode": "interactive", "reasoning_effort": "high",
        "argv": ["--yolo"], "env": {}, "no_mcp_servers": True}})
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="codex", profile="codex-quiet", harness_args=("--yolo",))
    original = list(old.arguments)
    stale = "mcp_servers.agentctl-test-absent.enabled=false"
    old.arguments = [*original, "-c", stale, "-c", stale]
    manager._save(old)
    monkeypatch.setattr(profiles_module, "codex_mcp_server_names", lambda: ["alpha", "beta"])
    # raising=False: the same test runs against a build without the helper.
    monkeypatch.setattr(profiles_module, "_codex_provider_mux_present", lambda: False,
                        raising=False)
    shown = manager.status("worker", show_argv=True)["effective_args"]
    assert shown == [*original, "-c", "mcp_servers.alpha.enabled=false",
                     "-c", "mcp_servers.beta.enabled=false"], shown


def test_python_codex_server_names_match_the_rust_parsing() -> None:
    # #2558 parity with profiles.rs codex_server_names_take_the_table_head_once_sorted.
    from agentctl.profiles import codex_mcp_server_names_in

    text = "[mcp_servers.beta.env]\nX = 1\n[mcp_servers.\"alpha\"]\n  [mcp_servers.beta]\n[other]\n"
    assert codex_mcp_server_names_in(text) == ["alpha", "beta"]


def test_python_revive_refuses_a_hand_edited_override_carrying_effort(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round-12 NIT, Python edition: set never stores effort in the
    # override, so a relaunch refuses one that carries it.
    _settings_profile(tmp_path)
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    old.args_override = ["--dangerously-skip-permissions", "--effort=max"]
    manager._save(old)
    with pytest.raises(AgentDeliveryError, match="effort argument '--effort=max'"):
        manager.revive("worker")


def test_python_status_reports_a_refused_next_launch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round-12 NIT, Python edition: a vector the next launch would
    # refuse is an error in status, never the recorded vector.
    _settings_profile(tmp_path)
    manager, _fake, old = prepare_revive(
        tmp_path, monkeypatch, harness="claude", profile="claude-recovery",
        model="opus", harness_args=("--dangerously-skip-permissions",))
    old.args_override = ["--dangerously-skip-permissions", "--settings=/hand-edited.json"]
    manager._save(old)
    shown = manager.status("worker")
    assert shown["effective_args"] is None
    assert shown["effective_args_error"] == subagents_module.EFFECTIVE_ARGS_REFUSED
    full = manager.status("worker", show_argv=True)
    assert full["effective_args"] is None
    assert "not allowed with set" in cast(str, full["effective_args_error"])


def test_python_codex_mux_probe_skips_an_unreadable_path_entry(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2558 round-13 NIT: as the Rust probe, a PATH entry that cannot be
    # read is skipped, never an error.
    if os.geteuid() == 0:
        pytest.skip("root reads a mode-000 directory, so nothing is unreadable")
    import agentctl.profiles as profiles_module

    closed = tmp_path / "closed"
    closed.mkdir()
    closed.chmod(0)
    try:
        monkeypatch.setenv("PATH", f"{closed}{os.pathsep}{tmp_path / 'absent'}")
        assert profiles_module._codex_provider_mux_present() is False
    finally:
        closed.chmod(0o700)
