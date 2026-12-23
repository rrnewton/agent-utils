"""The pin inside `_save`, Python half.

A restart journal and a departure marker pin exact record bytes
the Rust edition's digest routes judge, and `_load` here knows
neither, so a writer in this edition used to break a digest the
other edition pinned. The guarded save is the default in both
editions now, and creation refuses a name a journal reserved.
"""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path

import pytest

from agentctl.client import HerdrClient
from agentctl.errors import AgentDeliveryError, AgentRefused
from agentctl.sessions import Sessions
from agentctl.subagents import ManagedAgents
from .test_agentctl_coordination_reader import _departure
from .test_agentctl_direct_reports import _record
from .test_agentctl_lifecycle import prepare_revive
from .test_agentctl_sessions import setup as sessions_setup


def _manager(tmp_path: Path) -> ManagedAgents:
    registry = tmp_path / "registry"
    registry.mkdir(mode=0o700, parents=True, exist_ok=True)
    return ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)


def _journal(registry: Path, token: str, document: dict[str, object]) -> None:
    directory = registry / ".restarts"
    directory.mkdir(mode=0o700, exist_ok=True)
    os.chmod(directory, 0o700)
    path = directory / f"{token}.json"
    path.write_text(json.dumps(document), encoding="utf-8")
    os.chmod(path, 0o600)


def _exiting(registry: Path, name: str = "worker", token: str | None = None) -> None:
    _journal(registry, token or f"tok-{name}", {
        "schema": "agentctl-restart/v1", "name": name,
        "old_token": token or f"tok-{name}", "session": "session-1",
        "started_at": 1.0, "phase": "exiting",
    })


def _rename_journal(
        registry: Path, token: str = "tok-worker",
        old: str = "worker", new: str = "reviewer") -> None:
    directory = registry / ".renames"
    directory.mkdir(mode=0o700, exist_ok=True)
    os.chmod(directory, 0o700)
    path = directory / f"{token}.json"
    path.write_text(json.dumps({
        "schema": "agentctl-rename/v1", "token": token,
        "old": old, "new": new, "adapter": "herdr",
        "pane_id": "w1:p1", "tab_id": "w1:t1", "terminal_id": None,
        "workspace_id": "w1",
        "journal_id": "0123456789abcdef0123456789abcdef",
        "started_at": 1.0,
    }), encoding="utf-8")
    os.chmod(path, 0o600)


def _planned_replace(registry: Path, name: str = "worker") -> None:
    _journal(registry, f"tok-{name}", {
        "schema": "agentctl-restart/v1", "name": name,
        "token": f"tok-{name}", "session": "session-1",
        "session_transcript": None, "started_at": 1.0,
        "harness_switch": {
            "from_harness": "claude", "harness": "muse", "arguments": [],
            "brief": None, "old_record": {},
        },
        "replace": {
            "new_name": f"{name}-next", "profile": None, "cwd": None,
            "model": None, "purpose": "the span", "managed_by": None,
            "takes_reports": False,
        },
        "phase": "planned",
    })


def _bytes(registry: Path, name: str) -> bytes:
    return (registry / "agents" / name / "agent.json").read_bytes()


def test_guarded_save_refuses_a_restart_journal_and_a_departure(
    tmp_path: Path,
) -> None:
    for kind in ("restart", "replace", "departure", "malformed"):
        root = tmp_path / kind
        manager = _manager(root)
        registry = manager.registry
        _record(registry, "worker")
        if kind == "restart":
            _exiting(registry)
        elif kind == "replace":
            _planned_replace(registry)
            _record(registry, "worker-next")
        elif kind == "departure":
            _departure(registry, "worker", "tok-worker")
        else:
            directory = registry / "departures"
            directory.mkdir(mode=0o700)
            (directory / "broken.json").write_text("{no")
            os.chmod(directory / "broken.json", 0o600)
        before = _bytes(registry, "worker")
        record = manager._load("worker")
        record.paused = True
        with pytest.raises(AgentDeliveryError) as raised:
            manager._save(record)
        assert ("restart journal" in str(raised.value)
                or "departure" in str(raised.value)), (kind, raised.value)
        assert _bytes(registry, "worker") == before
        # A replace reserves its new name as well as the old lane.
        if kind == "replace":
            other = manager._load("worker-next")
            other.paused = True
            with pytest.raises(AgentRefused):
                manager._save(other)
        assert _bytes(registry, "worker") == before
        # The owner writes.
        manager._save_as_owner(record)
        assert manager._load("worker").paused

    # An earlier generation's marker pins no successor.
    manager = _manager(tmp_path / "earlier")
    _record(manager.registry, "worker")
    _departure(manager.registry, "worker", "tok-earlier")
    record = manager._load("worker")
    record.paused = True
    manager._save(record)
    assert manager._load("worker").paused


def test_creation_and_named_commands_refuse_a_replaces_names(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    sessions, _fake, calls = sessions_setup(tmp_path, monkeypatch)
    registry = sessions.registry
    _record(registry, "worker")
    _planned_replace(registry)
    before = _bytes(registry, "worker")

    # The headless start checked no journal at all. It now refuses
    # the replace's new name before a directory or a worker exists.
    with pytest.raises(AgentRefused, match="reserved"):
        sessions.start_session(
            "worker-next", cwd=str(tmp_path), mode="headless", harness="codex",
        )
    assert not (registry / "agents" / "worker-next").exists()
    assert calls == []

    # Stop and rename refuse out from under the replace too, with
    # its rerun named, and an ordinary named command agrees.
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        sessions.stop("worker")
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        sessions.rename("worker", "worker-moved")
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        sessions.pause("worker")
    assert _bytes(registry, "worker") == before
    assert not (registry / ".renames").exists()


def test_resume_writes_beside_a_handoff_journal_alone(tmp_path: Path) -> None:
    # The Python half of the circle a paused switch would otherwise
    # stand in. A handoff journal owes a notice the rerun can't
    # queue while the lane is paused, so the operator's explicit
    # resume writes beside that phase; pausing again, and resuming
    # under a journal that still finishes from the record, refuse.
    # Sessions, because its pause override is the CLI's and it
    # refused pins of its own before this.
    registry = tmp_path / "registry"
    registry.mkdir(mode=0o700, parents=True)
    manager = Sessions(HerdrClient(herdr_bin="absent-herdr"), registry)
    _record(registry, "worker")
    record = manager._load("worker")
    record.paused = True
    manager._save(record)
    _journal(registry, "tok-worker", {
        "schema": "agentctl-restart/v1", "name": "worker",
        "token": "tok-worker", "session": "session-1",
        "session_transcript": None, "started_at": 1.0,
        "harness_switch": {
            "from_harness": "claude", "harness": "muse", "arguments": [],
            "brief": None, "old_record": {},
        },
        "phase": "handoff",
    })
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        manager.pause("worker")
    assert manager.pause("worker", paused=False)["paused"] is False
    assert not manager._load("worker").paused

    exiting = _manager(tmp_path / "exiting")
    _record(exiting.registry, "worker")
    record = exiting._load("worker")
    record.paused = True
    exiting._save(record)
    _exiting(exiting.registry)
    with pytest.raises(AgentDeliveryError, match="restart journal"):
        exiting.pause("worker", paused=False)


def _pending_revive(manager: ManagedAgents, name: str = "worker") -> None:
    """One digest-pinned revive journal for `name`, candidate staged."""
    registry = manager.registry
    document = _record(registry, name)
    old = registry / "agents" / name
    revives = registry / ".revives"
    candidate = revives / f"tok-{name}" / "new"
    candidate.mkdir(mode=0o700, parents=True)
    for directory in (revives, revives / f"tok-{name}", candidate):
        os.chmod(directory, 0o700)
    staged = dict(document, token=f"tok-{name}-next", lifecycle="starting")
    (candidate / "agent.json").write_text(json.dumps(staged), encoding="utf-8")
    os.chmod(candidate / "agent.json", 0o600)
    digest = hashlib.sha256((old / "agent.json").read_bytes()).hexdigest()
    journal = {
        "schema": "agentctl-revive/v1", "name": name,
        "old_token": f"tok-{name}", "new_token": f"tok-{name}-next",
        "phase": "launching", "started_at": 0.0,
        "old_directory_device": old.stat().st_dev,
        "old_directory_inode": old.stat().st_ino,
        "new_directory_device": candidate.stat().st_dev,
        "new_directory_inode": candidate.stat().st_ino,
        "old_record_sha256": digest, "stopped_record_sha256": digest,
        "ready_record_sha256": None,
        "proof": {"kind": "missing", "pane_id": "w1:p1", "tab_id": "w1:t1",
                  "workspace_id": "w1", "cwd": document["cwd"],
                  "terminal_id": None, "reported_agent": None,
                  "reported_session_agent": None,
                  "reported_session_value": None, "shell": None,
                  "shell_executable": None},
    }
    path = revives / f"tok-{name}.json"
    path.write_text(json.dumps(journal), encoding="utf-8")
    os.chmod(path, 0o600)

def test_a_pending_revive_fences_the_pins_it_doesnt_own(tmp_path: Path) -> None:
    # The pending branch used to ask the coordination refusal only
    # where the old record still read, and that refusal names no
    # journal. This edition writes no restart journal and prepares
    # no departure, so a switch's revive journal beside its own
    # restart journal belongs to Rust, and completion here refuses
    # every neighbour before it touches a byte.
    for kind in ("rename", "restart", "departure", "malformed"):
        manager = _manager(tmp_path / kind)
        registry = manager.registry
        _pending_revive(manager)
        if kind == "rename":
            _rename_journal(registry)
        elif kind == "restart":
            _exiting(registry)
        elif kind == "departure":
            _departure(registry, "worker", "tok-worker")
        else:
            directory = registry / "departures"
            directory.mkdir(mode=0o700)
            (directory / "broken.json").write_text("{no")
            os.chmod(directory / "broken.json", 0o600)
        watched = [
            registry / ".revives" / "tok-worker.json",
            registry / ".revives" / "tok-worker" / "new" / "agent.json",
            registry / "agents" / "worker" / "agent.json",
        ]
        before = [path.read_bytes() for path in watched]
        with pytest.raises(AgentDeliveryError) as raised:
            manager.revive("worker")
        assert kind.split("-")[0] in str(raised.value) or (
            kind == "malformed" and "departure" in str(raised.value)
        ), (kind, raised.value)
        assert [path.read_bytes() for path in watched] == before
        assert not (registry / "archive" / "worker-tok-worker").exists()


def test_a_rename_rerun_fences_a_revive_journal_on_either_name(tmp_path: Path) -> None:
    # The probe the 2953 delta proved: the rerun's fence read only
    # restart journals and departures, so a pending revive for
    # `worker` beside a rename journal to `reviewer` completed,
    # deleted its journal, and left the revive standing over a
    # name that no longer existed. The rerun owns its rename
    # journal and no other pin, whichever name the revive holds.
    for held in ("worker", "reviewer"):
        manager = _manager(tmp_path / held)
        registry = manager.registry
        if held == "reviewer":
            _record(registry, "worker")
        _pending_revive(manager, held)
        _rename_journal(registry)
        watched = [
            registry / ".revives" / f"tok-{held}.json",
            registry / ".revives" / f"tok-{held}" / "new" / "agent.json",
            registry / ".renames" / "tok-worker.json",
            registry / "agents" / "worker" / "agent.json",
            registry / "agents" / held / "agent.json",
        ]
        before = [path.read_bytes() for path in watched]
        with pytest.raises(AgentRefused) as raised:
            manager.rename("worker", "reviewer")
        assert str(raised.value) == (
            f"rename refused: {held!r} also carries a pending revive "
            "journal, which pins its exact record bytes; rerun "
            f"`agentctl revive {held}` to finish it first; "
            "nothing was changed"), held
        assert [path.read_bytes() for path in watched] == before, held
        if held == "worker":
            assert not (registry / "agents" / "reviewer").exists()


def test_a_dry_pending_revive_blocks_on_the_neighbours_it_doesnt_own(
    tmp_path: Path,
) -> None:
    # The dry pending branch asked the coordination refusal alone,
    # and that refusal names no journal, so the plan could promise
    # a recovery the real completion refuses. It now asks the
    # real command's own neighbour fence, as Rust's dry branch
    # fences strangers with its own journal exempted.
    for kind, needle in (
            ("rename", "rerun `agentctl rename worker reviewer` first"),
            ("restart", "pending restart journal")):
        manager = _manager(tmp_path / kind)
        registry = manager.registry
        _pending_revive(manager)
        if kind == "rename":
            _rename_journal(registry)
        else:
            _exiting(registry)
        watched = [
            registry / ".revives" / "tok-worker.json",
            registry / "agents" / "worker" / "agent.json",
        ]
        before = [path.read_bytes() for path in watched]
        plan = manager.revive("worker", dry_run=True)
        assert plan["action"] == "blocked", (kind, plan)
        assert plan["transaction_phase"] == "launching", (kind, plan)
        assert needle in str(plan["reason"]), (kind, plan)
        assert "nothing was changed" in str(plan["reason"]), (kind, plan)
        assert [path.read_bytes() for path in watched] == before, kind


def test_a_dry_revive_blocks_on_a_journal_after_its_skips(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # No revive journal of its own, a dead recorded harness, and
    # a journal another route owns: the plan used to reach its
    # policy checks and promise `revive` where the real command
    # refuses and Rust returns `blocked`. The fence sits after
    # the skips, so a lane that's still alive still skips rather
    # than reading blocked in `--all`.
    for kind, needle in (
            ("rename", "rerun `agentctl rename worker reviewer`"),
            ("restart", "pending restart journal")):
        (tmp_path / kind).mkdir()
        manager, fake, old = prepare_revive(tmp_path / kind, monkeypatch)
        registry = manager.registry
        if kind == "rename":
            _rename_journal(registry, token=old.token)
        else:
            _exiting(registry, token=old.token)
        before = _bytes(registry, "worker")
        plan = manager.revive("worker", dry_run=True)
        assert plan["action"] == "blocked", (kind, plan)
        assert needle in str(plan["reason"]), (kind, plan)
        assert _bytes(registry, "worker") == before, kind
        assert not (registry / ".revives").exists(), kind
        if kind == "restart":
            def alive(_expected: object) -> str:
                return "alive"

            monkeypatch.setattr(fake, "process_liveness", alive)
            assert manager.revive("worker", dry_run=True)["action"] == "skip"
