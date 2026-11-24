"""A fenced finish waits for the state lock; a remove shares one deadline (#2146).

After the path fence, a validate finish used to re-take the state
lock with the caller's short `--wait-lock`: a holder such as a long
audit made the revalidate refuse, the rollback refuse the same way,
and the batch seal -- which blocks every validation admission while
its finish journal is outstanding -- was stranded for recover. The
post-fence takes now wait a bounded 600 s holding the writer-intent
turnstile, and refuse only at the bound, naming the phase and
keeping the journal and seal. Before the fence, every lock take of
a plain remove shares one overall deadline instead of each waiting
the full `--wait-lock`.

The proofs are condition-based: locks are held and released on
events the tests control, and no elapsed-time budget decides a
result (timeouts only keep a broken run from hanging).
"""

from __future__ import annotations

import threading
import time
from contextlib import AbstractContextManager
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    active_slots,
    create,
    make_project,
    mark_owner_dead,
    remove_completed_validation,
    set_liveness,
    stub_validate_batch_censuses,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _validate_project(tmp_path: Path) -> Path:
    project, _repository, _remote = make_project(tmp_path)
    made = create(project, slot="target", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    mark_owner_dead(project, slot="target")
    set_liveness(project, "dead")
    return project


def _hold_state_lock(
    config: wrkslots.Config, held: threading.Event, release: threading.Event
) -> threading.Thread:
    def hold() -> None:
        with wrkslots._locked(
            config.control / "ACTIVE", exclusive=True, wait_seconds=30
        ):
            held.set()
            release.wait(timeout=300)

    thread = threading.Thread(target=hold, daemon=True)
    thread.start()
    return thread


def _paused_remover(
    project: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[threading.Thread, list[int], threading.Event, threading.Event]:
    """A validate remove paused between its fence and its revalidate."""

    fenced = threading.Event()
    proceed = threading.Event()
    real_interrupt = wrkslots._interrupt_for_test

    def pausing_interrupt(point: str) -> None:
        if point == "after-validate-batch-fresh-census":
            fenced.set()
            proceed.wait(timeout=300)
        real_interrupt(point)

    monkeypatch.setattr(wrkslots, "_interrupt_for_test", pausing_interrupt)
    results: list[int] = []
    remover = threading.Thread(
        target=lambda: results.append(remove_completed_validation(project)),
        daemon=True,
    )
    remover.start()
    assert fenced.wait(timeout=120), "remove never fenced its checkout"
    return remover, results, fenced, proceed


def test_fenced_finish_waits_for_a_held_state_lock_and_completes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _validate_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    remover, results, _fenced, proceed = _paused_remover(project, monkeypatch)
    held, release = threading.Event(), threading.Event()
    holder = _hold_state_lock(config, held, release)
    try:
        # The holder takes the state lock after the fence; the
        # revalidate must now wait behind it instead of refusing.
        assert held.wait(timeout=120)
        proceed.set()
        assert remover.is_alive(), "remove refused at its post-fence revalidate"
    finally:
        proceed.set()
        release.set()
        remover.join(timeout=120)
        holder.join(timeout=120)
    assert results == [0]
    assert [row["slot"] for row in active_slots(project) if isinstance(row, dict)] == []
    assert wrkslots._validate_batch_seal_journals(config) == []
    assert wrkslots._outstanding_journals(config) == []


def test_fenced_finish_refuses_at_the_bound_with_journal_and_seal_kept(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project = _validate_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)
    monkeypatch.setattr(wrkslots, "_FENCED_FINISH_LOCK_WAIT_SECONDS", 0.25)

    remover, results, _fenced, proceed = _paused_remover(project, monkeypatch)
    held, release = threading.Event(), threading.Event()
    holder = _hold_state_lock(config, held, release)
    try:
        assert held.wait(timeout=120)
        proceed.set()
        remover.join(timeout=120)
    finally:
        proceed.set()
        release.set()
        remover.join(timeout=120)
        holder.join(timeout=120)
    assert results != [0]
    err = capsys.readouterr().err
    assert "fenced finish waited" in err
    assert "recover" in err
    # Nothing is stranded without recourse: the finish journal and
    # its seal are both kept, and the row is still active for the
    # recover pass the refusal names.
    assert wrkslots._validate_batch_seal_journals(config) != []
    assert wrkslots._outstanding_journals(config) != []
    assert [row["slot"] for row in active_slots(project) if isinstance(row, dict)] == [
        "target"
    ]


def test_remove_lock_takes_share_one_overall_deadline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _validate_project(tmp_path)
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    real_locks = wrkslots._mutation_locks
    takes: list[tuple[float, float | None]] = []

    def recording_locks(
        config: wrkslots.Config,
        wait_seconds: float,
        **kwargs: object,
    ) -> AbstractContextManager[None]:
        deadline = kwargs.get("deadline")
        takes.append(
            (wait_seconds, deadline if isinstance(deadline, float) else None)
        )
        return real_locks(config, wait_seconds, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_mutation_locks", recording_locks)
    assert remove_completed_validation(project) == 0
    shared = [deadline for _wait, deadline in takes if deadline is not None]
    # Seal, registry, completion and seal-retire takes: at least
    # four, and the pre-fence ones share the driver's one deadline
    # (post-fence takes wait the fenced bound instead).
    assert len(takes) >= 4
    assert len(shared) >= 2
    assert len(set(shared)) == 1


def test_remove_deadline_spent_names_lock_waited_and_phase(
    tmp_path: Path,
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = wrkslots._load_config(str(project), "testhost")

    held, release = threading.Event(), threading.Event()
    holder = _hold_state_lock(config, held, release)
    assert held.wait(timeout=120)
    try:
        scope: AbstractContextManager[None] = wrkslots._mutation_locks(
            config, 30.0, deadline=time.monotonic() - 1.0
        )
        with pytest.raises(
            wrkslots._LockBusy, match="take the registry lock"
        ) as excinfo:
            with wrkslots._remove_deadline_locks(
                scope,
                "take the registry lock",
                started=time.monotonic() - 5.0,
                total=30.0,
                subject=wrkslots._lock_path(config.control / "ACTIVE"),
            ):
                pass
        message = str(excinfo.value)
        assert "waited" in message
        assert "ACTIVE" in message
    finally:
        release.set()
        holder.join(timeout=120)
