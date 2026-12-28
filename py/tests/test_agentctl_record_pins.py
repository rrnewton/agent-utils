"""The pin inside `_save`, Python half.

Only a revive journal pins exact record bytes by digest. A restart
journal reserves the name and still owes its operation, and a
departure marker owns the record; `_load` here knows neither, so a
writer in this edition used to take a record from the other
edition's standing operation. The guarded save is the default in both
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


_OPERATION = "0123456789abcdef0123456789abcdef"


def _handoff_document(phase: str, **changes: object) -> dict[str, object]:
    """One switch-and-replace journal as the Rust writer leaves it,
    starting from `former-generation`. The handoff copy is this
    document whole with its phase changed, so a pair plants it
    twice and moves only what later writes may move."""
    document: dict[str, object] = {
        "schema": "agentctl-restart/v1", "name": "worker",
        "token": "former-generation", "session": "switch-session",
        "phase": phase, "operation_id": _OPERATION,
        "attempt_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "discarded_queued_input": [], "stopped_background_items": [],
        "harness_switch": {
            "from": "codex", "from_session": "codex-session",
            "harness": "codex", "profile": "codex-fast",
            "session": "switch-session",
        },
        "replace": {
            "new_name": "worker-next", "profile": None, "cwd": None,
            "model": None, "purpose": "the span", "managed_by": None,
            "takes_reports": False,
        },
        "orphan_custody_unrestored": ["handoff-prompt-1"],
    }
    document.update(changes)
    return document


def _handoff_pair(
        registry: Path, phase: str = "exited", *,
        original: dict[str, object] | None = None,
        copy: dict[str, object] | None = None,
        original_stem: str = "former-generation") -> None:
    _journal(registry, original_stem,
             _handoff_document(phase) if original is None else original)
    _journal(registry, "tok-worker",
             _handoff_document("handoff") if copy is None else copy)


def test_resume_writes_beside_a_proved_handoff_pair(tmp_path: Path) -> None:
    # A kill between the handoff copy and the original's removal
    # leaves both files, and this edition still required handoff
    # of every reserving file after Rust learned the pair. Resume
    # is a second place a marker-matched copy doesn't fence its
    # own operation, in both editions: the rerun needs the lane
    # unpaused to queue the notice the pair still owes. Every phase
    # the copy can leave behind qualifies, and the four things
    # later writes may move — the attempt stamp, a legacy
    # journal's operation id, an owed brief, the unrestored set —
    # don't break the proof. Pausing again still refuses, because
    # only the operator's explicit resume earns the exception.
    for phase in ("planned", "exiting", "exited"):
        registry = tmp_path / phase / "registry"
        registry.mkdir(mode=0o700, parents=True)
        manager = Sessions(HerdrClient(herdr_bin="absent-herdr"), registry)
        # The published candidate, marker and lineage standing: the
        # copy really is marker-matched, not merely pair-shaped.
        _record(registry, "worker", extra={
            "former_tokens": ["former-generation"],
            "harness_switch": {
                "from": "codex", "from_session": "codex-session",
                "session": "switch-session", "profile": "codex-fast",
                "sever_bindings": False,
            },
        })
        record = manager._load("worker")
        record.paused = True
        manager._save(record)
        original = _handoff_document(phase)
        copy = _handoff_document(
            "handoff",
            attempt_id="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            orphan_custody_unrestored=[])
        assert isinstance(copy["replace"], dict)
        copy["replace"]["brief_owed"] = True
        if phase == "exited":
            # A legacy original carries no operation id, and the
            # claim stamps the copy.
            del original["operation_id"]
        _handoff_pair(registry, phase, original=original, copy=copy)
        journals = {path.name: path.read_bytes()
                    for path in (registry / ".restarts").iterdir()}
        assert manager.pause("worker", paused=False)["paused"] is False, phase
        assert not manager._load("worker").paused, phase
        assert {path.name: path.read_bytes()
                for path in (registry / ".restarts").iterdir()} == journals
        with pytest.raises(AgentDeliveryError, match="restart journal"):
            manager.pause("worker")


def test_resume_fences_a_second_handoff_or_an_unproved_clone(
    tmp_path: Path,
) -> None:
    # The allowance is exactly one handoff beside the one original
    # it proves whole, so each shape below breaks one check and
    # nothing else. Rust's cleanup finishes an exact second handoff
    # prompts-first, while this edition deletes nothing, so its
    # limit stays strict and phase alone can't qualify a file;
    # custody beside either file is
    # older than the copy by production's own order, and a dangling
    # link counts as standing there.
    kinds = ("second-handoff", "different-terms", "custody-original",
             "custody-handoff", "operation", "malformed-operation",
             "unbound", "live-new-name", "second-earlier")
    for kind in kinds:
        manager = _manager(tmp_path / kind)
        registry = manager.registry
        _record(registry, "worker")
        record = manager._load("worker")
        record.paused = True
        manager._save(record)
        original = _handoff_document("exited")
        copy = _handoff_document("handoff")
        stem = "former-generation"
        if kind == "different-terms":
            assert isinstance(original["replace"], dict)
            original["replace"]["purpose"] = "another span entirely"
        elif kind == "operation":
            copy["operation_id"] = "f" * 32
        elif kind == "malformed-operation":
            copy["operation_id"] = "not-an-operation"
        elif kind == "unbound":
            stem = "elsewhere-generation"
        _handoff_pair(registry, original=original, copy=copy,
                      original_stem=stem)
        if kind == "second-handoff":
            _journal(registry, "clone-generation",
                     _handoff_document("handoff"))
        elif kind == "second-earlier":
            _journal(registry, "older-generation", {
                **_handoff_document("exited"), "token": "older-generation"})
        elif kind in ("custody-original", "custody-handoff"):
            custody = registry / ".restarts" / "custody"
            custody.mkdir(mode=0o700)
            os.chmod(custody, 0o700)
            if kind == "custody-original":
                path = custody / "former-generation.json"
                path.write_text("{}", encoding="utf-8")
                os.chmod(path, 0o600)
            else:
                (custody / "tok-worker.json").symlink_to("gone.json")
        elif kind == "live-new-name":
            _record(registry, "worker-next")
        before = _bytes(registry, "worker")
        journals = {str(path.relative_to(registry)): path.read_bytes()
                    for path in (registry / ".restarts").rglob("*")
                    if path.is_file() and not path.is_symlink()}
        with pytest.raises(AgentDeliveryError, match="restart journal"):
            manager.pause("worker", paused=False)
        assert _bytes(registry, "worker") == before, kind
        assert manager._load("worker").paused, kind
        assert {str(path.relative_to(registry)): path.read_bytes()
                for path in (registry / ".restarts").rglob("*")
                if path.is_file() and not path.is_symlink()} == journals, kind


def test_a_new_name_only_reservation_names_the_source_lane(
    tmp_path: Path,
) -> None:
    # The reader used to collapse each journal to a set of names, so
    # a name reserved only as a replace's `new_name` sent the
    # operator to a Rust revive, restart or switch rerun without
    # saying whose — and a revive of the refused name finds no
    # record and no archive. The journal keeps the lane it names
    # now, and both halves of the remedy name that lane.
    manager = _manager(tmp_path)
    registry = manager.registry
    _record(registry, "worker")
    _planned_replace(registry)
    assert not (registry / "agents" / "worker-next").exists()
    with pytest.raises(AgentRefused) as raised:
        manager._refuse_reserved_name("worker-next", "start")
    message = str(raised.value)
    assert ("rerun that restart, switch, or replace for 'worker' with "
            "the same flags in the Rust edition to finish it first"
            in message), message
    assert ("a Rust revive, restart, or switch rerun of 'worker' "
            "retires it into `.restarts/custody/retired/`"
            in message), message
    assert "rerun of 'worker-next'" not in message, message
    assert "replace for 'worker-next'" not in message, message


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


# Loser retirement (#3437), Python half. This edition has no token
# lineage, carry or strict id reader, so it can't tell an owed
# switch from a superseded copy by anything but the name — and the
# name is exactly the attribution the Rust scope exists to refuse.
# It therefore retires nothing, names no custody ids, and sends the
# lane to a Rust owner route in these words.
_RUST_REMEDY = (
    "rerun that restart, switch, or replace for 'worker' with the "
    "same flags in the Rust edition to finish it first; if it's a "
    "superseded switch or replace copy no operation can finish, a "
    "Rust revive, restart, or switch rerun of 'worker' retires it into "
    "`.restarts/custody/retired/` and reports it, and if it's an "
    "exited restart journal whose lane no longer stands, the Rust "
    "edition's `agentctl doctor` names it and "
    "`doctor --repair-orphan-restart-journals` retires it on the "
    "same terms; this edition won't retire it")
# A dry revive meets the named refusal first, because the strict
# reader proved a switch or replace stands and the loose discovery
# can word its exact rerun, inspected escape included. The
# retirement half still has to ride beside that command, since
# this edition can't tell the owed journal from a superseded copy.
_RUST_RETIREMENT = (
    "if it's a superseded switch or replace copy no operation can "
    "finish, a Rust revive, restart, or switch rerun of 'worker' "
    "retires it into `.restarts/custody/retired/` and reports it, "
    "and if it's an exited restart journal whose lane no longer "
    "stands, the Rust edition's `agentctl doctor` names it and "
    "`doctor --repair-orphan-restart-journals` retires it on the "
    "same terms; this edition won't retire it")


def _exited_switch(
        registry: Path, token: str, ids: list[str], *,
        session: str = "switch-session") -> Path:
    """One `exited` harness-switch journal as the Rust writer leaves
    it, holding `ids` in its custody copy. The document binds itself
    to the token that names its file, so the same journal under a
    former token is the loser a Rust route would retire and under
    the record's own token the owed switch it would fence; nothing
    here can tell the two apart."""
    _journal(registry, token, {
        "schema": "agentctl-restart/v1", "name": "worker",
        "token": token, "session": session, "phase": "exited",
        "discarded_queued_input": [], "stopped_background_items": [],
        "harness_switch": {
            "from": "codex", "from_session": "codex-session",
            "harness": "codex", "profile": "codex-fast",
            "session": session,
        },
        "replace": None, "orphan_custody_unrestored": ids,
    })
    return registry / ".restarts" / f"{token}.json"


def _tree(registry: Path) -> dict[str, bytes]:
    return {str(path.relative_to(registry)): path.read_bytes()
            for path in registry.rglob("*") if path.is_file()}


def test_custody_directory_is_exactly_the_restart_readers_only_exemption(
    tmp_path: Path,
) -> None:
    # Item 6 of the fence call. Queue custody, the carry and the
    # retired journals all live under `.restarts/custody/`, none of
    # them is a journal this edition may judge, and the reader
    # doesn't recurse, so whatever stands in there — malformed
    # files at journal-shaped names included — pins nobody. The
    # exemption is the real directory at that exact name and nothing
    # wider: a file or a symlink there, another directory beside
    # it, and a malformed `custody.json` all fail closed whole.
    manager = _manager(tmp_path / "real")
    registry = manager.registry
    _record(registry, "worker")
    custody = registry / ".restarts" / "custody"
    (custody / "retired").mkdir(mode=0o700, parents=True)
    for directory in (registry / ".restarts", custody, custody / "retired"):
        os.chmod(directory, 0o700)
    for relative in (
            "former-generation.json",
            "tok-worker.unrestored.json",
            "retired/former-generation."
            "0123456789abcdef0123456789abcdef"
            "0123456789abcdef0123456789abcdef.json",
            "retired/anything-at-all"):
        path = custody / relative
        path.write_bytes(b"{custody nobody in this edition reads")
        os.chmod(path, 0o600)
    assert manager._restart_journals() == []
    record = manager._load("worker")
    record.paused = True
    manager._save(record)
    assert manager._load("worker").paused
    # The exemption doesn't blind the reader to a journal standing
    # beside the directory.
    _exiting(registry)
    assert [(journal.name, journal.names, journal.phase)
            for journal in manager._restart_journals()] == [
                ("worker", frozenset({"worker"}), "exiting")]

    for kind in ("file", "symlink", "other-directory", "custody-json"):
        manager = _manager(tmp_path / kind)
        registry = manager.registry
        _record(registry, "worker")
        restarts = registry / ".restarts"
        restarts.mkdir(mode=0o700)
        os.chmod(restarts, 0o700)
        if kind == "file":
            (restarts / "custody").write_text("{}", encoding="utf-8")
        elif kind == "symlink":
            target = tmp_path / kind / "real-custody"
            target.mkdir(mode=0o700)
            (target / "former-generation.json").write_text(
                "{no", encoding="utf-8")
            (restarts / "custody").symlink_to(target, target_is_directory=True)
        elif kind == "other-directory":
            (restarts / "elsewhere").mkdir(mode=0o700)
        else:
            (restarts / "custody.json").write_text("{no", encoding="utf-8")
        with pytest.raises(
                AgentDeliveryError, match="invalid restart journal"):
            manager._restart_journals()
        # And a writer meets the same refusal, rather than saving
        # past a directory nobody can judge.
        record = manager._load("worker")
        record.paused = True
        with pytest.raises(
                AgentDeliveryError, match="invalid restart journal"):
            manager._save(record)
    # A torn journal masks its unshaped generation (#3492), while
    # a file at the custody name keeps that literal name above.
    manager = _manager(tmp_path / "torn")
    registry = manager.registry
    _record(registry, "worker")
    restarts = registry / ".restarts"
    restarts.mkdir(mode=0o700)
    os.chmod(restarts, 0o700)
    (restarts / "other-generation-secret.json").write_text(
        "{ torn", encoding="utf-8")
    with pytest.raises(AgentDeliveryError) as raised:
        manager._restart_journals()
    assert "other-generation-secret" not in str(raised.value)
    # Whatever follows the last dot isn't a suffix anyone may
    # print, and a non-UTF-8 name earns a marker from its bytes
    # rather than a UnicodeEncodeError where callers expect a
    # clean refusal. Rust pins the same set.
    for index, (name, shown) in enumerate((
            (b"stray.other-generation-secret", "sha256:d0c0cdda4bfb"),
            (b"other-generation-secret.txt", "sha256:fc466012a3b4"),
            (b"other-generation-secret-\xff.json",
             "sha256:3ce8495c59dd.json"),
            (b"stray-\xff", "sha256:e1506a40432f"))):
        manager = _manager(tmp_path / f"case-{index}")
        registry = manager.registry
        _record(registry, "worker")
        restarts = registry / ".restarts"
        restarts.mkdir(mode=0o700)
        os.chmod(restarts, 0o700)
        (restarts / os.fsdecode(name)).write_bytes(b"{ torn")
        with pytest.raises(AgentDeliveryError) as raised:
            manager._restart_journals()
        assert "other-generation-secret" not in str(raised.value)
        assert "stray" not in str(raised.value)
        # The exact marker Rust pins too.
        assert shown in str(raised.value)


def test_an_owed_exited_switch_blocks_a_dry_revive_and_names_the_rust_rerun(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Item 5, Python half. The journal stands under the record's
    # own token in its `exited` phase, which is what makes it owed
    # in Rust: the switch still owes its launch, slot rebind,
    # handoff notice and cleanup, and adoption alone wouldn't make
    # a bare revive equivalent to any of that. This edition can't
    # judge the lineage, so the plan blocks on the name, prints the
    # Rust rerun as the remedy, and names none of the prompts the
    # journal holds — reading ids out of a document by name alone
    # is the attribution the Rust scope exists to refuse.
    manager, _fake, old = prepare_revive(tmp_path, monkeypatch)
    registry = manager.registry
    _exited_switch(registry, old.token, ["owed-switch-prompt-1"])
    before = _tree(registry)

    plan = manager.revive("worker", dry_run=True)

    assert plan["action"] == "blocked", plan
    reason = str(plan["reason"])
    assert "pending restart journal" in reason, reason
    assert "agentctl restart worker --switch-profile codex-fast" in reason, reason
    assert "--orientation-inspected" in reason, reason
    assert _RUST_RETIREMENT in reason, reason
    assert "nothing was changed" in reason, reason
    assert "owed-switch-prompt-1" not in json.dumps(plan), plan
    assert "orphan_custody_unrestored" not in plan, plan
    assert "retired_switch_journals" not in plan, plan
    assert _tree(registry) == before
    assert not (registry / ".revives").exists()
    assert not (registry / ".restarts" / "custody").exists()


def test_python_doesnt_retire_a_former_token_copy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The one fence exception is Rust-only, and plainly so. This
    # copy really is a loser by the call's terms — its filename
    # token stands in the record's lineage but outside its current
    # generation, the document binds itself to that token, no
    # marker names its session and no queue custody stands beside
    # it — so a Rust revive would move its prompts into the carry
    # and file it under `custody/retired/`. Nothing here proves
    # any of that, so an ordinary write and a dry revive both
    # refuse beside it, each names the Rust route that would retire
    # it, neither names its prompts, and its bytes don't move. The
    # guarded save refusing is also what Rust does: ordinary writes
    # retire nothing in either edition.
    manager, _fake, _old = prepare_revive(tmp_path, monkeypatch)
    registry = manager.registry
    record = manager._load("worker")
    record._unknown["former_tokens"] = ["former-generation"]
    manager._save(record)
    journal = _exited_switch(
        registry, "former-generation", ["former-switch-prompt-1"],
        session="former-session")
    before = _tree(registry)

    record = manager._load("worker")
    record.paused = True
    with pytest.raises(AgentDeliveryError) as raised:
        manager._save(record)
    assert _RUST_REMEDY in str(raised.value), raised.value
    assert "former-switch-prompt-1" not in str(raised.value)
    assert _tree(registry) == before

    plan = manager.revive("worker", dry_run=True)
    assert plan["action"] == "blocked", plan
    assert _RUST_RETIREMENT in str(plan["reason"]), plan
    assert "former-switch-prompt-1" not in json.dumps(plan), plan
    assert "orphan_custody_unrestored" not in plan, plan
    assert "retired_switch_journals" not in plan, plan
    # The plan didn't even plan a retirement it could be mistaken
    # for: the journal stands byte for byte where it stood, no
    # custody directory appeared to receive it, and the rest of
    # the registry is exactly as found.
    assert journal.read_bytes() == before[".restarts/former-generation.json"]
    assert not (registry / ".restarts" / "custody").exists()
    assert not (registry / ".revives").exists()
    assert _tree(registry) == before
