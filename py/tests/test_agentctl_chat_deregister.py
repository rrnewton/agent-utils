"""The Python journal fence and Rust-only deregister (#3085)."""

from __future__ import annotations

import fcntl
import hashlib
import json
import os
import threading
import time
from pathlib import Path

import pytest

import agentctl.chat as chat
from agentctl.agent import Target
from agentctl.client import HerdrClient
from agentctl.errors import AgentDeliveryError, AgentRefused
from agentctl.subagents import (
    ManagedAgents,
    _chat_state_read_lock,
    _deregistration_code,
    _queue_bang_post,
)


def _write_journal(state: Path, journal: dict[str, object]) -> None:
    path = state / "deregistration.json"
    path.write_text(json.dumps(journal), encoding="utf-8")
    path.chmod(0o600)


def _valid_journal(
    state: Path, registry: Path, destination: Path, *, stage: str = "complete",
) -> dict[str, object]:
    """The journal the Rust command writes, field for field: the
    whole plan, its digest, object rows, and a completion time where
    the stage is complete."""
    canonical = Path(os.path.realpath(state))
    metadata = canonical.stat()
    plan: dict[str, object] = {
        "registry": str(Path(os.path.realpath(registry))),
        "state": str(canonical),
        "device": str(metadata.st_dev),
        "inode": str(metadata.st_ino),
        "bridge_id": "0123456789abcdef",
        "target_agent": "coordinator",
        "bridge_json_sha256": "a" * 64,
        "claims": [{"kind": "registry", "path": str(canonical)}],
        "successor": None,
        "destination": str(destination),
        "open_work": {},
        "inert_evidence": {},
        "open_requests": [],
        "discovery": {"index_on": False, "counts": {}, "limit": "fixture"},
        "restore_units": {"early": [], "late": []},
        "bridge_alerts_opt_out": [],
        "unknown_state_entries": 0,
    }
    return {
        "schema": "agentctl-chat-deregistration/v1",
        "deregistration_id": "b" * 32,
        "stage": stage,
        "plan": plan,
        "plan_sha256": hashlib.sha256(json.dumps(
            plan, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
        ).encode("utf-8")).hexdigest(),
        "reason": "stale duplicate",
        "author": "operator",
        "write_off_open_work": True,
        "requires_write_off": True,
        "queue_rows": [],
        "claim_outcomes": [{"path": str(canonical), "outcome": "removed"}],
        "started_at_millis": 1_700_000_000_000,
        "updated_at_millis": 1_700_000_001_000,
        "completed_at_millis": 1_700_000_001_000 if stage == "complete" else None,
        "blocked_reason": None,
        # Unknown v1 fields stand in both editions.
        "future_field": {"kept": True},
    }


def _state(tmp_path: Path, name: str = "state") -> Path:
    state = tmp_path / name
    state.mkdir(mode=0o700, parents=True)
    state.chmod(0o700)
    return state


def test_deregister_is_refused_with_exit_two(capsys: pytest.CaptureFixture[str]) -> None:
    assert chat.run_cli(["deregister", "--bridge", "old"]) == 2
    assert "Rust-only" in capsys.readouterr().err


def test_any_journal_fences_writers(tmp_path: Path) -> None:
    state = _state(tmp_path)
    (state / "deregistration.json").write_text("{", encoding="utf-8")
    assert _deregistration_code(state) == "deregistration_unreadable"
    with pytest.raises(AgentDeliveryError, match="deregistration journal"):
        chat._write(state / "bridge.json", {"version": 1})
    assert not (state / ".mutation.lock").exists()


def test_valid_complete_journal_is_deregistered(tmp_path: Path) -> None:
    state = _state(tmp_path)
    _write_journal(state, _valid_journal(state, tmp_path, tmp_path / "archive"))
    assert _deregistration_code(state) == "deregistered"


def test_minimal_forged_complete_is_unreadable(tmp_path: Path) -> None:
    # A correct digest over almost nothing was this file's first
    # fixture; the Rust edition refuses it, and so does this one.
    state = _state(tmp_path)
    canonical = Path(os.path.realpath(state))
    metadata = canonical.stat()
    plan = {
        "state": str(tmp_path / "old"),
        "destination": str(canonical),
        "device": str(metadata.st_dev),
        "inode": str(metadata.st_ino),
    }
    _write_journal(state, {
        "schema": "agentctl-chat-deregistration/v1",
        "stage": "complete",
        "plan": plan,
        "plan_sha256": hashlib.sha256(json.dumps(
            plan, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
        ).encode("utf-8")).hexdigest(),
    })
    assert _deregistration_code(state) == "deregistration_unreadable"


def test_journal_rows_completion_and_links_are_checked(tmp_path: Path) -> None:
    state = _state(tmp_path)
    for change in (
        {"queue_rows": ["junk"]},
        {"claim_outcomes": [1]},
        {"completed_at_millis": None},
    ):
        journal = _valid_journal(state, tmp_path, tmp_path / "archive")
        journal.update(change)
        _write_journal(state, journal)
        assert _deregistration_code(state) == "deregistration_unreadable", change
    # A linked journal is never followed, however valid its target.
    _write_journal(state, _valid_journal(state, tmp_path, tmp_path / "archive"))
    target = tmp_path / "elsewhere.json"
    (state / "deregistration.json").replace(target)
    (state / "deregistration.json").symlink_to(target)
    assert _deregistration_code(state) == "deregistration_unreadable"


def test_exclusive_holder_blocks_a_mutation_which_then_meets_the_fence(
    tmp_path: Path,
) -> None:
    # Deregister is the only exclusive holder. A mutation that
    # arrives during apply waits at the shared gate, and the fence
    # rechecked after the flock refuses it: the bang directory,
    # which no _write backstop covers, is never created.
    state = _state(tmp_path)
    gate = state / ".mutation.lock"
    gate.touch(mode=0o600)
    gate.chmod(0o600)
    holder = os.open(gate, os.O_RDWR)
    fcntl.flock(holder, fcntl.LOCK_EX)
    started = threading.Event()
    outcome: list[object] = []

    def mutate() -> None:
        started.set()
        try:
            _queue_bang_post(state, {
                "operation_id": "notice-one", "channel_id": "c",
                "thread_id": "t", "body": "renamed",
            })
        except BaseException as exc:
            outcome.append(exc)
        else:
            outcome.append("queued")

    worker = threading.Thread(target=mutate)
    worker.start()
    try:
        assert started.wait(timeout=5)
        time.sleep(0.2)
        assert worker.is_alive() and not outcome
        assert not (state / "bang-posts").exists()
        _write_journal(state, _valid_journal(state, tmp_path, tmp_path / "archive"))
    finally:
        os.close(holder)
    worker.join(timeout=5)
    assert not worker.is_alive()
    assert len(outcome) == 1 and isinstance(outcome[0], AgentDeliveryError)
    assert not (state / "bang-posts").exists()


def test_direct_writers_and_audit_are_fenced(tmp_path: Path) -> None:
    state = _state(tmp_path)
    (state / "deregistration.json").write_text("{", encoding="utf-8")
    with pytest.raises(AgentDeliveryError, match="deregistration journal"):
        chat._reply_item_path(state, "a" * 64, 0, sent=False, create=True)
    assert not (state / "replies").exists()
    descriptor = os.open(state / ".run.lock", os.O_CREAT | os.O_RDWR, 0o600)
    try:
        with pytest.raises(AgentDeliveryError, match="deregistration journal"):
            chat._audit_chat_temporaries(state, descriptor)
    finally:
        os.close(descriptor)
    assert not (state / ".atomic").exists()
    assert not (state / ".mutation.lock").exists()


def test_a_read_creates_no_lock_file(tmp_path: Path) -> None:
    state = _state(tmp_path)
    with _chat_state_read_lock(state):
        pass
    assert list(state.iterdir()) == []


def test_claimed_complete_is_unchecked_in_discovery_and_rename_scan(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The claim still stands under bridges/, so a valid complete
    # archive is unchecked evidence, and unchecked in the rename
    # scan refuses: the guard doesn't proceed past bindings it
    # cannot judge, and it doesn't write the archive either.
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", "off")
    registry = tmp_path / "registry"
    state = _state(registry / "bridges", "old-bridge")
    _write_journal(state, _valid_journal(
        state, registry, registry / "archive" / "bridges" / "0123456789abcdef"))
    assert _deregistration_code(state) == "deregistered"
    manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
    candidates, unchecked = manager._bridge_discovery()
    canonical = Path(os.path.realpath(state))
    assert candidates == []
    assert unchecked == [canonical]
    for explicit in ((), (state,)):
        with pytest.raises(AgentRefused, match="unchecked chat bridges"):
            manager._scan_chat_bindings("old", set(), explicit)
    # An explicit archive no claim names refuses the same way.
    elsewhere = _state(tmp_path, "elsewhere")
    _write_journal(elsewhere, _valid_journal(elsewhere, registry, tmp_path / "archive"))
    empty = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), tmp_path / "empty")
    with pytest.raises(AgentRefused, match="unchecked chat bridge .*deregistered stage complete"):
        empty._scan_chat_bindings("old", set(), (elsewhere,))
    assert not (state / ".mutation.lock").exists()
    assert not (state / ".state.lock").exists()


def test_a_conflict_journal_is_unchecked_in_ordering_and_the_listing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Claims name this registry and another (#3085). Discovery
    # used to stop at the conflict, so tab order consumed
    # candidates alone and the journal vanished; now the journal
    # is judged first and every list row names it unchecked.
    index = tmp_path / "index"
    index.mkdir(mode=0o700)
    index.chmod(0o700)
    monkeypatch.setenv("AGENTCTL_CHAT_BRIDGE_INDEX", str(index))
    registry = tmp_path / "registry"
    registry.mkdir(mode=0o700)
    registry.chmod(0o700)
    other = tmp_path / "other"
    other.mkdir(mode=0o700)
    state = _state(registry / "bridges", "old-bridge")
    _write_journal(state, _valid_journal(
        state, registry, registry / "archive" / "bridges" / "0123456789abcdef",
        stage="planned"))
    entry = index / "old.json"
    entry.write_text(json.dumps({
        "schema": "agentctl-chat-bridge-index/v1",
        "state": os.path.realpath(state), "registry": os.path.realpath(other),
        "updated_at_millis": 1,
    }), encoding="utf-8")
    entry.chmod(0o600)
    # One corrupt record, so the listing has a row to carry it.
    bad = registry / "agents" / "bad"
    bad.mkdir(mode=0o700, parents=True)
    bad.chmod(0o700)
    (bad / "agent.json").write_text("{", encoding="utf-8")
    (bad / "agent.json").chmod(0o600)

    manager = ManagedAgents(HerdrClient(herdr_bin="absent-herdr"), registry)
    candidates, unchecked, journaled = manager._bridge_discovery_evidence()
    assert candidates == []
    assert Path(os.path.realpath(state)) in unchecked
    assert [(code, stage, conflict) for _p, code, stage, conflict in journaled] == [
        ("deregistration_incomplete", "planned", True)]
    rows = manager.list(no_probe=True)
    assert len(rows) == 1
    assert rows[0]["unchecked_bridges"] == manager.unchecked_bridges
    assert "deregistration_incomplete stage planned, conflict claims" \
        in manager.unchecked_bridges[0]
    with pytest.raises(AgentRefused, match="unchecked chat bridges"):
        manager._scan_chat_bindings("old", set(), ())


def test_python_status_and_history_create_no_lock_file(tmp_path: Path) -> None:
    # Reads create nothing (#3085): no layout directory, no lock
    # of either name, and no delivery lock under a queue that does
    # not stand. A standing lock is still taken, which the lock
    # helper's own callers cover.
    state = tmp_path / "state"
    target = Target(pane_id="fixture:1", expected_agent="codex",
                    expected_cwd="/work/project", expected_workspace="project")
    chat.Bridge.initialize(
        state,
        chat.Config("spaces/test", ("users/owner",), target, "fixture-agent",
                    event_command=("fixture-events",)),
        after="2026-01-01T00:00:00Z")
    for name in (".bridge.lock", ".mutation.lock"):
        (state / name).unlink()
    before = sorted(path.name for path in state.iterdir())
    status = chat.Bridge(state, read_only=True).status()
    assert status["requests"] == []
    with pytest.raises((OSError, ValueError)):
        chat.read_reply_history(state, "a" * 64)
    assert sorted(path.name for path in state.iterdir()) == before
