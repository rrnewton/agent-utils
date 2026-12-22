"""A heartbeat judges only its own row (#2570, #2571, #1799).

While a foreign recover-absent-validate-rows batch is half-applied
(its archive events durable, its ACTIVE rows not yet removed), every
other slot's heartbeat used to refuse: busy (75) while the batch actor
lived, interrupted (3) once it was dead, and the registry overlap text
on the lock-free path.  The batch now commits archive plus removal as
one commit (#2571), and a heartbeat records beside a foreign journal
of any liveness, naming it and its finisher; only the batch's own
slot still refuses.  A live foreign finish journal likewise no longer
reads as interrupted to a heartbeat (#1799).
"""

from __future__ import annotations

import os
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    age_heartbeat,
    allow_test_host_for_absent_validate_recovery,
    command,
    create,
    finish,
    make_project,
    make_validate_row_absent,
    mark_owner_dead,
    mark_recorded_owner_dead,
    run_absent_validate_recovery,
    set_liveness,
    write_absent_validate_input,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _heartbeat(project: Path, slot: str, agent: str) -> int:
    return wrkslots.main(
        [
            "--project-root",
            str(project),
            "heartbeat",
            slot,
            "--agent",
            agent,
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
        ]
    )


def _half_applied_project(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[Path, wrkslots.ActiveRecord]:
    """Caller + validate slot, recovery stopped between its writes."""

    project, repository, _remote = make_project(tmp_path)
    caller = create(project, slot="caller", agent="worker-a", branch="worker/task")
    assert caller.returncode == 0, caller.stderr
    age_heartbeat(project, "caller")
    made = create(
        project, slot="gone", agent="validate-a", branch=None, slot_type="validate"
    )
    assert made.returncode == 0, made.stderr
    record = mark_recorded_owner_dead(project, "gone")
    make_validate_row_absent(project, repository, record)
    config = wrkslots._load_config(str(project), "testhost")
    input_path = write_absent_validate_input(project, [record])
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    def refuse_removal(*_args: object, **_kwargs: object) -> object:
        raise wrkslots.Refusal("probe stop between archive write and active removal")

    monkeypatch.setattr(wrkslots, "_append_active_rows_removed", refuse_removal)
    assert run_absent_validate_recovery(project, input_path, apply=True) != 0
    monkeypatch.undo()
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    _loaded, journal = wrkslots._load_journal(config)
    assert journal.get("kind") == "recover-absent-validate-rows"
    # The cursor advances only past a chunk whose archive and removal
    # appends both landed (#2571), so the stopped batch still shows 0.
    assert journal.get("cursor") == 0
    folded_archive = wrkslots._load_archive(config)
    assert [entry.get("slot") for entry in folded_archive.records] == ["gone"]
    active = wrkslots._load_active_snapshot(config, require_repository=False)
    assert [row.slot for row in active.slots] == ["caller", "gone"]
    return project, record


def test_heartbeat_records_beside_live_absent_batch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project, _record = _half_applied_project(tmp_path, monkeypatch)
    config = wrkslots._load_config(str(project), "testhost")
    before = wrkslots._load_active_snapshot(
        config, require_repository=False
    ).slots[0].heartbeat_at
    capsys.readouterr()
    assert _heartbeat(project, "caller", "worker-a") == 0
    captured = capsys.readouterr()
    assert "heartbeat slot=caller" in captured.out
    assert "ACTIVE.testhost.journal" in captured.err
    assert "'wrkslots recover' will finish it" in captured.err
    after = wrkslots._load_active_snapshot(
        config, require_repository=False
    ).slots[0].heartbeat_at
    assert after != before


def test_heartbeat_records_beside_dead_absent_batch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project, _record = _half_applied_project(tmp_path, monkeypatch)

    def fail_recovery(*_args: object, **_kwargs: object) -> object:
        raise wrkslots.Refusal("probe: recovery cannot run here")

    monkeypatch.setattr(wrkslots, "_recover_absent_validate_rows", fail_recovery)
    monkeypatch.setattr(
        wrkslots,
        "_journal_actor_proven_dead",
        lambda _raw: (True, "probe: actor proven dead"),
    )
    monkeypatch.setattr(
        wrkslots,
        "_journal_blocker",
        lambda _raw, _path: ("dead", None, None, "probe: actor proven dead"),
    )
    capsys.readouterr()
    assert _heartbeat(project, "caller", "worker-a") == 0
    captured = capsys.readouterr()
    assert "heartbeat slot=caller" in captured.out
    assert "'wrkslots recover' will finish it" in captured.err


def test_heartbeat_for_absent_batchs_own_slot_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project, _record = _half_applied_project(tmp_path, monkeypatch)
    capsys.readouterr()
    assert _heartbeat(project, "gone", "validate-a") == 3
    captured = capsys.readouterr()
    assert "heartbeat slot=gone" not in captured.out


def test_heartbeat_records_beside_live_finish_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#1799: a live remove journal must not read as interrupted."""

    project, _repository, _remote = make_project(tmp_path)
    caller = create(project, slot="caller", agent="worker-a", branch="worker/task")
    assert caller.returncode == 0, caller.stderr
    victim = create(project, slot="victim", agent="worker-b", branch="worker/other")
    assert victim.returncode == 0, victim.stderr
    # A real remove journal (interrupted after its journal write);
    # its recorded removing process is reported live, as in #1799.
    handed_off = finish(project, "victim", agent="worker-b")
    assert handed_off.returncode == 0, handed_off.stderr
    mark_owner_dead(project, slot="victim")
    set_liveness(project, "dead")
    interrupted = command(
        project,
        "remove",
        "victim",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-finish-journal"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    config = wrkslots._load_config(str(project), "testhost")
    _loaded, raw = wrkslots._load_journal(config)
    assert raw.get("kind") == "finish"
    owner = wrkslots._identity_from_obj(raw["owner"], "finish journal.owner")
    assert owner is not None
    original_state = wrkslots._process_state

    def live_remover(identity: object) -> tuple[str, str]:
        if getattr(identity, "pid", None) == owner.pid:
            return "live", "probe: recorded remover is live"
        return original_state(identity)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_process_state", live_remover)
    classification, _actor, _since, _reason = wrkslots._journal_blocker(
        raw, _loaded
    )
    assert classification == "live"
    capsys.readouterr()
    assert _heartbeat(project, "caller", "worker-a") == 0
    captured = capsys.readouterr()
    assert "heartbeat slot=caller" in captured.out
    assert "'wrkslots recover' will finish it" in captured.err


def test_scoped_slots_fail_closed_on_unproven_scope(tmp_path: Path) -> None:
    """Only a verified scope may be stepped past (#2570 review)."""

    project, _repository, _remote = make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    path = wrkslots._journal_path(config)
    # A finish whose raw slot disagrees with its embedded record is
    # unscoped: the raw field alone never proves scope.
    mismatched = {
        "kind": "finish",
        "machine": "testhost",
        "slot": "victim",
        "record": {"slot": "caller", "machine": "testhost"},
    }
    assert wrkslots._journal_scoped_slots(config, mismatched, path) is None
    agent_row = {"kind": "recover-absent-agent-row", "slot": "victim"}
    assert wrkslots._journal_scoped_slots(config, agent_row, path) == frozenset(
        {"victim"}
    )
    create = {"kind": "create", "slot": "victim"}
    assert wrkslots._journal_scoped_slots(config, create, path) is None


def test_safety_refusal_before_first_append_writes_no_events(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2571: every check precedes the first append, so a safety
    refusal leaves the event log exactly as it was."""

    project, repository, _remote = make_project(tmp_path)
    made = create(
        project, slot="gone", agent="validate-a", branch=None, slot_type="validate"
    )
    assert made.returncode == 0, made.stderr
    record = mark_recorded_owner_dead(project, "gone")
    make_validate_row_absent(project, repository, record)
    config = wrkslots._load_config(str(project), "testhost")
    input_path = write_absent_validate_input(project, [record])
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    before = [
        (event["sequence"], event["kind"]) for event in wrkslots._load_events(config)
    ]

    def refuse_safety(*_args: object, **_kwargs: object) -> object:
        raise wrkslots.Refusal("probe safety refusal before any append")

    monkeypatch.setattr(
        wrkslots, "_assert_absent_validate_rows_safe", refuse_safety
    )
    assert run_absent_validate_recovery(project, input_path, apply=True) != 0
    after = [
        (event["sequence"], event["kind"]) for event in wrkslots._load_events(config)
    ]
    assert after == before
    active = wrkslots._load_active_snapshot(config, require_repository=False)
    assert [row.slot for row in active.slots] == ["gone"]
    archive = wrkslots._load_archive_snapshot(config)
    assert [entry.get("slot") for entry in archive.records] == []


def test_crash_between_appends_recovers_and_heartbeat_records(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2571 crash window: durable archive event, no snapshot overlap."""

    project, record = _half_applied_project(tmp_path, monkeypatch)
    config = wrkslots._load_config(str(project), "testhost")
    # Neither snapshot shows the half-applied row as archived yet: the
    # commit materializes snapshots only after both appends.
    snapshot_archive = wrkslots._load_archive_snapshot(config)
    assert [entry.get("slot") for entry in snapshot_archive.records] == []
    # A heartbeat for an unrelated slot still records in the window.
    capsys.readouterr()
    assert _heartbeat(project, "caller", "worker-a") == 0
    assert "heartbeat slot=caller" in capsys.readouterr().out
    # Recover finishes the interrupted commit deterministically.
    input_path = write_absent_validate_input(project, [record])
    capsys.readouterr()
    assert run_absent_validate_recovery(project, input_path, apply=True) == 0
    assert not wrkslots._journal_path(config).exists()
    active = wrkslots._load_active_snapshot(config, require_repository=False)
    assert [row.slot for row in active.slots] == ["caller"]
    archive = wrkslots._load_archive_snapshot(config)
    assert [entry.get("slot") for entry in archive.records] == ["gone"]
