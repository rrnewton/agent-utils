"""A verified snapshot of the folded log serves tail-only replays (#2567).

Costs are counts of event parses, never wall time; equivalence is that the
snapshot answer, including every refusal, is the full-replay answer.
"""

from __future__ import annotations

import dataclasses
import json
import os
import time
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import (
    allow_test_host_for_absent_validate_recovery,
    create,
    make_project,
    make_validate_row_absent,
    mark_recorded_owner_dead,
    run_absent_validate_recovery,
    write_absent_validate_input,
)


def _project_with_events(tmp_path: Path, count: int = 30) -> tuple[Path, cli.Config]:
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    cli._ensure_event_log(config)
    writer = cli._event_writer(config, "testhost")
    for _ in range(count // 2):
        writer.append("slot-held", {"slot": "bench", "reason": "measure"})
        writer.append("slot-hold-released", {"slot": "bench"})
    return project, config


def _locked_fold(config: cli.Config) -> object:
    # A locked streamed read, as doctor's locked snapshot makes: it folds
    # the companion folds too, so it can freeze the snapshot.
    with cli._event_memo_scope():
        cli._bound_event_retention()
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            return cli._states_from_events(config, config.machine)


def _snapshot_path(config: cli.Config) -> Path:
    return config.control / f"SNAPSHOT.{config.machine}.json"


def _write_snapshot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, count: int = 30) -> tuple[Path, cli.Config]:
    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    project, config = _project_with_events(tmp_path, count)
    _locked_fold(config)
    assert _snapshot_path(config).exists()
    return project, config


def _cold_fold(config: cli.Config) -> object:
    """The full-replay answer: no snapshot on disk, fresh scope."""

    path = _snapshot_path(config)
    if path.exists():
        path.unlink()
    with cli._event_memo_scope():
        return cli._states_from_events(config, config.machine)


def _companions_served_and_cold(config: cli.Config) -> tuple[dict[str, object], dict[str, object]]:
    """Every companion fold as the snapshot serves it, then cold (#2705)."""

    served: dict[str, object] = {}
    with cli._event_memo_scope():
        assert cli._load_event_snapshot(config, config.machine) is not None
        for spec in cli._COMPANION_FOLDS:
            state, _total = cli._resumable_event_fold(config, config.machine, spec)
            served[str(spec.name)] = state
    _snapshot_path(config).unlink()
    cold: dict[str, object] = {}
    with cli._event_memo_scope():
        for spec in cli._COMPANION_FOLDS:
            state, _total = cli._resumable_event_fold(config, config.machine, spec)
            cold[str(spec.name)] = state
    return served, cold


def _count_parses(monkeypatch: pytest.MonkeyPatch) -> list[int]:
    parses: list[int] = []
    parse = cli._event_from_path

    def counted(path: Path, machine: str, sequence: int, previous: str, **kwargs: object) -> dict[str, object]:
        parses.append(sequence)
        return parse(path, machine, sequence, previous, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(cli, "_event_from_path", counted)
    return parses


def test_snapshot_round_trip_replays_only_the_tail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, config = _write_snapshot(tmp_path, monkeypatch)
    writer = cli._event_writer(config, "testhost")
    writer.append(
        "operation-progress-recorded",
        {
            "slot": "bench",
            "operation": "heartbeat",
            "journal": {"schema": 1, "kind": "heartbeat", "slot": "bench", "generation": 1},
        },
    )
    parses = _count_parses(monkeypatch)
    with cli._event_memo_scope():
        cli._bound_event_retention()
        result = cli._states_from_events(config, config.machine)
    total = len(cli._event_files(cli._event_directory(config)))
    assert parses == [total], f"parsed {parses}, want only the tail event {total}"
    assert result == _cold_fold(config)


def test_corrupt_snapshot_falls_back_with_a_named_warning(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _project, config = _write_snapshot(tmp_path, monkeypatch)
    _snapshot_path(config).write_text('{"schema": 1, "machine": "testhost",', encoding="utf-8")
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_wrong_schema_snapshot_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _project, config = _write_snapshot(tmp_path, monkeypatch)
    payload = json.loads(_snapshot_path(config).read_text(encoding="utf-8"))
    payload["schema"] = 999
    _snapshot_path(config).write_text(json.dumps(payload), encoding="utf-8")
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_after_tail_truncation_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A recovery that forgets the chain tail makes the snapshot stale."""

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    directory = cli._event_directory(config)
    for path in cli._event_files(directory)[-5:]:
        path.unlink()
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result is not None
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_written_while_an_operation_is_pending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A pending operation no longer blocks the freeze (#2705).

    The pending map is a pure function of the verified prefix, so the
    snapshot freezes it with the fold; the snapshot answer, pending
    included, is the full-replay answer.
    """

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path)
    writer = cli._event_writer(config, "testhost")
    writer.append(
        "operation-progress-recorded",
        {
            "slot": "bench",
            "operation": "heartbeat",
            "journal": {"schema": 1, "kind": "heartbeat", "slot": "bench", "generation": 1},
        },
    )
    _locked_fold(config)
    assert _snapshot_path(config).exists()
    with cli._event_memo_scope():
        states = cli._states_from_events(config, config.machine)
    served, cold = _companions_served_and_cold(config)
    assert served == cold and served["pending-operations"]
    assert states == _cold_fold(config)


def test_oversize_snapshot_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    _project, config = _write_snapshot(tmp_path, monkeypatch)
    monkeypatch.setattr(cli, "_SNAPSHOT_MAX_BYTES", 64)
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_written_while_a_foreign_journal_is_pending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """An outstanding journal file no longer blocks the freeze (#2705).

    Journal files are discovered by globbing the control directory on
    every command; the snapshot encodes none of them, so freezing the
    fold cannot hide one — the journal is still outstanding afterwards
    and the snapshot answer is the full-replay answer.
    """

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path)
    journal = {
        "schema": 1,
        "kind": "heartbeat",
        "slot": "other-slot",
        "machine": "testhost",
        "generation": 1,
    }
    journal_path = cli._journal_path(config)
    cli._atomic_write_json(journal_path, journal)
    _locked_fold(config)
    assert _snapshot_path(config).exists()
    assert journal_path in cli._outstanding_journals(config)
    with cli._event_memo_scope():
        states = cli._states_from_events(config, config.machine)
    served, cold = _companions_served_and_cold(config)
    assert served == cold
    assert states == _cold_fold(config)
    assert journal_path in cli._outstanding_journals(config)


def test_snapshot_then_absent_validate_recovery_never_serves_the_old_fold(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Recovery appends after a snapshot are replayed, never skipped (#2571).

    The recovery's archive and active-removal events land after the
    snapshot's covered prefix; the load replays that tail, so the answer
    is the post-recovery state, byte-equal to a snapshot-free replay.
    """

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    project, repository, _remote = make_project(tmp_path)
    made = create(
        project, slot="gone0", agent="validate-0", branch=None, slot_type="validate"
    )
    assert made.returncode == 0, made.stderr
    config = cli._load_config(str(project), "testhost")
    before = _locked_fold(config)
    assert _snapshot_path(config).exists()
    assert before is not None
    record = mark_recorded_owner_dead(project, "gone0")
    make_validate_row_absent(project, repository, record)
    input_path = write_absent_validate_input(project, [record])
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    assert run_absent_validate_recovery(project, input_path, apply=True) == 0
    covered = json.loads(_snapshot_path(config).read_text(encoding="utf-8"))["count"]
    total = len(cli._event_files(cli._event_directory(config)))
    assert covered < total, "the read must not use a snapshot rewritten mid-recovery"
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result is not None
    active, _archive = result
    assert active.slots == ()
    _snapshot_path(config).unlink()
    with cli._event_memo_scope():
        cold = cli._states_from_events(config, config.machine)
    assert cold == result
    assert cold != before


def test_snapshot_with_a_touched_prefix_file_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Same bytes, new timestamps: the identity sweep refuses the prefix."""

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    first = cli._event_files(cli._event_directory(config))[0]
    first.write_bytes(first.read_bytes())
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_after_truncation_and_reappend_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Count restored, tip moved: the snapshot is stale, never served."""

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    directory = cli._event_directory(config)
    for path in cli._event_files(directory)[-4:]:
        path.unlink()
    writer = cli._event_writer(config, "testhost")
    for _ in range(2):
        writer.append("slot-held", {"slot": "bench", "reason": "measure"})
        writer.append("slot-hold-released", {"slot": "bench"})
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_from_another_config_is_never_served(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A fold is configuration-dependent; another config replays cold."""

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    other = dataclasses.replace(
        config, default_landed_ref="refs/remotes/origin/other"
    )
    with cli._event_memo_scope():
        result = cli._states_from_events(other, other.machine)
    assert "wrkslots: event snapshot unusable (config)" in capsys.readouterr().err
    _snapshot_path(config).unlink()
    with cli._event_memo_scope():
        cold = cli._states_from_events(other, other.machine)
    assert result == cold


def test_lifecycle_answers_match_with_and_without_a_snapshot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Create, heartbeat and reads agree snapshot-served and cold (#2567)."""

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="slot01", agent="codex-1", branch="codex/task")
    assert made.returncode == 0, made.stderr
    config = cli._load_config(str(project), "testhost")
    _locked_fold(config)
    assert _snapshot_path(config).exists()
    with cli._event_memo_scope():
        served = cli._states_from_events(config, config.machine)
    assert served == _cold_fold(config)
    _locked_fold(config)
    heartbeat = cli.main(
        [
            "--project-root", str(project), "--machine", "testhost",
            "heartbeat", "slot01", "--agent", "codex-1",
            "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        ]
    )
    assert heartbeat == 0
    with cli._event_memo_scope():
        after = cli._states_from_events(config, config.machine)
    assert after == _cold_fold(config)


def test_snapshot_round_trips_holds_pending_and_releases(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Companion folds served from a snapshot equal their cold folds."""

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)
    writer = cli._event_writer(config, "testhost")
    writer.append("slot-held", {"slot": "bench", "reason": "kept"})
    writer.append(
        cli.OWNER_RELEASE_EVENT,
        {"slot": "bench", "generation": 1},
    )
    writer.append(
        "operation-progress-recorded",
        {
            "slot": "bench",
            "operation": "heartbeat",
            "journal": {"schema": 1, "kind": "heartbeat", "slot": "bench", "generation": 1},
        },
    )
    # Complete the operation so the write gate opens, then hold again so
    # every companion fold carries state worth round-tripping.
    writer.append(
        "operation-completed", {"slot": "bench", "operation": "heartbeat"}
    )
    writer.append("slot-held", {"slot": "bench", "reason": "kept"})
    with cli._event_memo_scope():
        cli._bound_event_retention()
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            cli._states_from_events(config, config.machine)
            for spec in cli._COMPANION_FOLDS:
                cli._resumable_event_fold(config, config.machine, spec)
    # The pending journal above completed, so no snapshot yet: reopen one.
    writer.append(
        "operation-progress-recorded",
        {
            "slot": "bench",
            "operation": "heartbeat",
            "journal": {"schema": 1, "kind": "heartbeat", "slot": "bench", "generation": 1},
        },
    )
    writer.append(
        "operation-completed", {"slot": "bench", "operation": "heartbeat"}
    )
    _locked_fold(config)
    assert _snapshot_path(config).exists()
    served: dict[str, object] = {}
    with cli._event_memo_scope():
        assert cli._load_event_snapshot(config, config.machine) is not None
        for spec in cli._COMPANION_FOLDS:
            state, _total = cli._resumable_event_fold(config, config.machine, spec)
            served[str(spec.name)] = state
    _snapshot_path(config).unlink()
    cold: dict[str, object] = {}
    with cli._event_memo_scope():
        for spec in cli._COMPANION_FOLDS:
            state, _total = cli._resumable_event_fold(config, config.machine, spec)
            cold[str(spec.name)] = state
    assert served["holds"] == cold["holds"] and served["holds"]
    assert served["owner-release-events"] == cold["owner-release-events"]
    assert served["owner-release-events"]
    assert served["pending-operations"] == cold["pending-operations"]


def test_snapshot_written_when_a_companion_fold_is_behind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Behind companions are folded from the verified events (#2705).

    In one command: read pending (the streamed pass folds every
    companion), append, then read only pending again — holds and
    releases still end at the old tip. A list-form state read under
    the lock now folds the missing companions from the events it just
    verified instead of leaving the snapshot unwritten, and every
    companion served from the snapshot equals its cold fold.
    """

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    later = cli._EVENT_MEMO_STABLE_NS * 10
    monkeypatch.setattr(cli, "_event_memo_clock_ns", lambda: time.time_ns() + later)
    _project, config = _project_with_events(tmp_path, count=6)
    writer = cli._event_writer(config, "testhost")
    with cli._event_memo_scope() as memo:
        cli._bound_event_retention()
        cli._resumable_event_fold(config, config.machine, cli._PENDING_FOLD)
        writer.append("slot-held", {"slot": "bench", "reason": "kept"})
        writer.append("slot-hold-released", {"slot": "bench"})
        cli._resumable_event_fold(config, config.machine, cli._PENDING_FOLD)
        # The write under test is the list-form one; unbound the scope so
        # the state read takes it, as a mutation command's read does.
        memo.bytes_limit = None
        memo.chain_limit = None
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            cli._states_from_events(config, config.machine)
    assert _snapshot_path(config).exists()
    served, cold = _companions_served_and_cold(config)
    assert served == cold


def test_snapshot_from_another_image_config_is_never_served(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The worktrees-image flag changes record refusals; it is digested."""

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    other = dataclasses.replace(config, worktrees_image_state="enabled")
    with cli._event_memo_scope():
        cli._states_from_events(other, other.machine)
    assert "wrkslots: event snapshot unusable (config)" in capsys.readouterr().err


def test_snapshot_holding_an_unnameable_record_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A hash-valid snapshot a stricter validator rejects still falls back.

    The record below fails _validate_name; serving it would refuse the
    read, so the load declines to a cold replay of the untouched log.
    """

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    path = _snapshot_path(config)
    payload = json.loads(path.read_text(encoding="utf-8"))
    payload["fold"]["active_records"] = [["bad slot!", payload["fold"]["active_records"][0][1]]] if payload["fold"]["active_records"] else [["bad slot!", {}]]
    payload.pop("sha256", None)
    payload["sha256"] = cli._event_digest(payload)
    path.write_text(json.dumps(payload), encoding="utf-8")
    with cli._event_memo_scope():
        result = cli._states_from_events(config, config.machine)
    assert result == _cold_fold(config)
    assert "wrkslots: event snapshot unusable" in capsys.readouterr().err


def test_snapshot_written_when_every_companion_is_current(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Positive control: companions at the tip, the snapshot freezes."""

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)
    _locked_fold(config)
    assert _snapshot_path(config).exists()


def test_snapshot_written_by_a_mutation_read_with_a_young_tail(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A mutation's list-form read freezes a just-appended log (#2705).

    The memo clock is frozen at the moment the fixture is built, so
    every event is younger than the stability window however slow the
    host is: no file is memo-kept and no verified chain is retained.
    The write uses the identities bracketed around this load's own
    parse-and-hash verification instead, and the snapshot answer —
    derived state and every companion — is the full-replay answer.
    """

    frozen_ns = time.time_ns()
    monkeypatch.setattr(cli, "_event_memo_clock_ns", lambda: frozen_ns)
    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)
    with cli._event_memo_scope():
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            result = cli._states_from_events(config, config.machine)
    assert _snapshot_path(config).exists()
    parses = _count_parses(monkeypatch)
    with cli._event_memo_scope():
        cli._bound_event_retention()
        served = cli._states_from_events(config, config.machine)
    assert served == result
    assert parses == [], f"snapshot-served read parsed {parses}, want none"
    served_folds, cold_folds = _companions_served_and_cold(config)
    assert served_folds == cold_folds
    assert result == _cold_fold(config)


def test_oversize_snapshot_write_warns_instead_of_silently_skipping(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """An oversize fold names why no snapshot appeared (#2705 review)."""

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    monkeypatch.setattr(cli, "_SNAPSHOT_MAX_BYTES", 64)
    _project, config = _project_with_events(tmp_path, count=6)
    _locked_fold(config)
    assert not _snapshot_path(config).exists()
    assert "event snapshot not written (oversize)" in capsys.readouterr().err


def test_corrupt_or_forged_snapshot_never_suppresses_rewriting(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """No claimed field is trusted for the threshold (#2705).

    A forged high count and deeply nested JSON each read through the
    bounded verified loader as no snapshot, so the next locked fold
    rewrites a valid one instead of skipping forever; a symlink is
    never followed by the loader or the atomic writer.
    """

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)
    path = _snapshot_path(config)
    total = len(cli._event_files(cli._event_directory(config)))
    for bad in ('{"count": 1000000000}', "[" * 10000 + "]" * 10000):
        path.write_text(bad, encoding="utf-8")
        _locked_fold(config)
        assert json.loads(path.read_text(encoding="utf-8"))["count"] == total
    target = tmp_path / "elsewhere.json"
    target.write_text('{"count": 1000000000}', encoding="utf-8")
    path.unlink()
    path.symlink_to(target)
    _locked_fold(config)
    assert path.is_symlink()
    assert target.read_text(encoding="utf-8") == '{"count": 1000000000}'


def test_snapshot_written_past_the_event_memo_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """One chain's bracketed identities are never cleared (#2705).

    The cap is shrunk below the log and the clock frozen so nothing is
    memo-kept: clearing on overflow (the old behaviour) lost the early
    identities and wrote nothing once a log passed 131k events.
    """

    frozen_ns = time.time_ns()
    monkeypatch.setattr(cli, "_event_memo_clock_ns", lambda: frozen_ns)
    monkeypatch.setattr(cli, "_EVENT_MEMO_ENTRIES_LIMIT", 3)
    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=12)
    with cli._event_memo_scope():
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            cli._states_from_events(config, config.machine)
    payload = json.loads(_snapshot_path(config).read_text(encoding="utf-8"))
    assert payload["count"] == len(cli._event_files(cli._event_directory(config)))
    assert len(payload["identities"]) == payload["count"]


def test_busy_snapshot_stays_inside_the_schema_one_older_reader_domain(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The busy snapshot keeps the schema-1 shape (#2705, #2698).

    Only pre-#2567 readers never look at the file. The busy-host
    snapshot (pending operation, outstanding journal, young tail)
    keeps the same schema, same exact key sets, a pending map the
    schema-1 deserializer parses, and event bytes untouched. A
    pre-#2698 reader still does not resume it: the #2698 config
    digest always carries ``validate_root``, so it falls back to a
    full replay at the config check, exactly as this reader does
    with a pre-#2698 snapshot.
    """

    frozen_ns = time.time_ns()
    monkeypatch.setattr(cli, "_event_memo_clock_ns", lambda: frozen_ns)
    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)
    writer = cli._event_writer(config, "testhost")
    writer.append(
        "operation-progress-recorded",
        {
            "slot": "bench",
            "operation": "heartbeat",
            "journal": {"schema": 1, "kind": "heartbeat", "slot": "bench", "generation": 1},
        },
    )
    cli._atomic_write_json(
        cli._journal_path(config),
        {"schema": 1, "kind": "heartbeat", "slot": "other", "machine": "testhost", "generation": 1},
    )
    before = {p.name: p.read_bytes() for p in cli._event_files(cli._event_directory(config))}
    with cli._event_memo_scope():
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            cli._states_from_events(config, config.machine)
    assert {p.name: p.read_bytes() for p in cli._event_files(cli._event_directory(config))} == before
    payload = json.loads(_snapshot_path(config).read_text(encoding="utf-8"))
    assert payload["schema"] == 1
    assert set(payload) == {"schema", "machine", "config", "count", "tip", "identities", "fold", "sha256"}
    assert set(payload["fold"]) == {
        "active_revision", "active_records", "active_agents", "archive_revision",
        "archive_records", "archive_ids", "archived_slots",
        "absent_validate_recoveries", "absent_agent_recoveries",
        "quarantined_records", "path_checks", "companions",
    }
    _fold, companions = cli._snapshot_fold_from_obj(payload["fold"])
    assert companions["pending-operations"]
    with cli._event_memo_scope():
        assert cli._load_event_snapshot(config, config.machine) is not None


def test_verified_snapshot_parsed_once_per_scope_until_append_or_stale(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The locked list read plus threshold check parse once (#2705).

    Every later below-threshold locked read in the scope reuses the
    verified load; this scope's own append forgets it (one re-parse),
    and a prefix file touched while no lock was held is caught by the
    reuse revalidation on reacquire, never served.
    """

    _project, config = _write_snapshot(tmp_path, monkeypatch)
    snapshot_parses: list[int] = []
    loads = json.loads

    def counted(text: str, **kwargs: object) -> object:
        if isinstance(text, str) and '"identities"' in text:
            snapshot_parses.append(1)
        return loads(text, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(json, "loads", counted)  # cli reads the same module
    with cli._event_memo_scope():
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            # Cold list read (snapshot load, then the writer's verified
            # threshold load in the same call) and later locked reads.
            answers = [cli._states_from_events(config, config.machine) for _ in range(3)]
            assert answers[0] == answers[1] == answers[2]
            assert len(snapshot_parses) == 1, snapshot_parses
            held = cli._load_event_snapshot(config, config.machine)
            assert held is not None
            # Callers fold tails into the answer; the kept fold is a copy.
            revision = held[2].active_revision
            held[2].active_revision = -1
            held[2].active_records.clear()
            again = cli._load_event_snapshot(config, config.machine)
            assert again is not None and again[2].active_revision == revision
            assert len(snapshot_parses) == 1
            # This scope's own append forgets the entry outright.
            writer = cli._event_writer(config, "testhost")
            writer.append("slot-held", {"slot": "bench", "reason": "again"})
            after_append = cli._load_event_snapshot(config, config.machine)
            assert after_append is not None and after_append[0] == held[0]
            assert len(snapshot_parses) == 2
            assert cli._load_event_snapshot(config, config.machine) is not None
            assert len(snapshot_parses) == 2
        # Touched while no lock was held: reuse revalidation on
        # reacquire refuses the kept snapshot instead of serving it.
        prefix = cli._event_files(cli._event_directory(config))[0]
        status = prefix.stat()
        os.utime(prefix, ns=(status.st_atime_ns, status.st_mtime_ns + 1_000_000_000))
        with cli._locked(cli._active_path(config), exclusive=True, wait_seconds=0):
            assert cli._load_event_snapshot(config, config.machine) is None
            assert len(snapshot_parses) == 2


def _path_check_record(slot: str, validate_root: str | None) -> cli.ActiveRecord:
    identity = cli.ProcessIdentity(
        pid=123,
        start_ticks=456,
        boot_id="aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        host_id="testhost",
        cgroup_path="/user.slice/test.scope",
    )
    return cli.ActiveRecord(
        slot=slot,
        agent="worker",
        task="task",
        purpose="test snapshot path check",
        slot_type="validate",
        machine="testhost",
        generation=1,
        created_at="2026-09-22T00:00:00+00:00",
        heartbeat_at="2026-09-22T00:00:00+00:00",
        heartbeat_ttl_seconds=600,
        owner=identity,
        coordinator_lease=identity,
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=(
            cli.Checkout(
                name="checkout",
                path=f"worktrees/validate/{slot}/checkout",
                repository="repo",
                branch="topic",
                start_point="1" * 40,
                remote="origin",
                remote_url_sha256="2" * 64,
                landed_ref="refs/remotes/origin/main",
                head="3" * 40,
            ),
        ),
        validate_root=validate_root,
    )


def test_snapshot_path_check_keys_round_trip_the_validate_root() -> None:
    """Set and unset roots survive the five-element key (#2698).

    The key gained ``validate_root`` before the checkouts; a
    serializer still iterating element three raised TypeError on a
    legacy row's None and would have shredded a set root's string
    into characters, so no snapshot with a path check was written.
    """

    records = (
        _path_check_record("leg01", None),
        _path_check_record("val01", "/scratch-root"),
    )
    fold = cli._ReplayFold(
        path_checks={cli._record_path_check_key(record): record for record in records}
    )
    encoded = json.loads(json.dumps(cli._snapshot_fold_obj(fold, {})))
    assert [key for key, _record in encoded["path_checks"]] == [
        [
            record.slot,
            "validate",
            None,
            record.validate_root,
            [[
                "checkout",
                f"worktrees/validate/{record.slot}/checkout",
                "repo",
                "origin",
                "refs/remotes/origin/main",
                "git",
            ]],
        ]
        for record in records
    ]
    restored, _companions = cli._snapshot_fold_from_obj(encoded)
    assert restored.path_checks == fold.path_checks
    # A key that disagrees with its own record is corrupt, not a
    # licence to skip that record's path check on the tail.
    encoded["path_checks"][1][0][3] = None
    with pytest.raises(cli.StateError, match="does not match its record"):
        cli._snapshot_fold_from_obj(encoded)


def test_pre_validate_root_snapshot_falls_back_at_the_config_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A pre-#2698 snapshot replays in full, never crashes (#2698).

    Its path-check keys have four elements and its config digest has
    no ``validate_root`` at all. The digest is checked before the
    fold is parsed, so the warning names the config, not corruption;
    the same four-element key re-signed under the current digest is
    corrupt instead. Either way the answer is the full replay's.
    """

    _project, config = _write_snapshot(tmp_path, monkeypatch, count=6)
    path = _snapshot_path(config)
    payload = json.loads(path.read_text(encoding="utf-8"))
    record = _path_check_record("leg01", None)
    key = cli._record_path_check_key(record)
    payload["fold"]["path_checks"] = [
        [
            [
                key[0],
                key[1],
                key[2],
                [[
                    "checkout",
                    "worktrees/validate/leg01/checkout",
                    "repo",
                    "origin",
                    "refs/remotes/origin/main",
                    "git",
                ]],
            ],
            cli._record_to_obj(record),
        ]
    ]
    current = payload["config"]
    assert config.worktrees_image is None and config.validate_root is None
    # The pre-#2698 digest: every current field except validate_root.
    payload["config"] = cli._event_digest(
        {
            "root": str(config.root),
            "worktrees": str(config.worktrees),
            "control": str(config.control),
            "machine": config.machine,
            "default_remote": config.default_remote,
            "default_landed_ref": config.default_landed_ref,
            "layout": config.layout,
            "eden_mount_root": str(cli._eden_mount_root(config)),
            "worktrees_image": None,
            "worktrees_image_state": config.worktrees_image_state,
        }
    )
    assert payload["config"] != current

    def resign() -> None:
        payload.pop("sha256", None)
        payload["sha256"] = cli._event_digest(payload)
        path.write_text(json.dumps(payload), encoding="utf-8")

    resign()
    with cli._event_memo_scope():
        assert cli._load_event_snapshot(config, config.machine) is None
        result = cli._states_from_events(config, config.machine)
    assert "event snapshot unusable (config)" in capsys.readouterr().err
    payload["config"] = current
    resign()
    with cli._event_memo_scope():
        assert cli._load_event_snapshot(config, config.machine) is None
    assert "event snapshot unusable (corrupt)" in capsys.readouterr().err
    assert result == _cold_fold(config)


def test_snapshot_writer_programming_error_warns_instead_of_vanishing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Advisory is not silent for a bug in the writer itself (#2698)."""

    monkeypatch.setattr(cli, "_SNAPSHOT_MIN_TAIL", 0)
    _project, config = _project_with_events(tmp_path, count=6)

    def broken(fold: object, companions: object) -> dict[str, object]:
        raise TypeError("'NoneType' object is not iterable")

    monkeypatch.setattr(cli, "_snapshot_fold_obj", broken)
    result = _locked_fold(config)
    assert result is not None
    assert not _snapshot_path(config).exists()
    assert "event snapshot not written (TypeError:" in capsys.readouterr().err
