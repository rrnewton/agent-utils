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

import contextlib
import fcntl
import os
import threading
import time
from collections.abc import Iterator
from contextlib import AbstractContextManager
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    active_slots,
    create,
    make_project,
    mark_owner_dead,
    prepare_dead_validate_slots,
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


def _intent_contended(config: wrkslots.Config) -> bool:
    """Whether a writer is waiting on the ACTIVE turnstile right now."""

    intent = wrkslots._registry_intent_path(config.control / "ACTIVE")
    assert intent is not None
    fd = os.open(intent, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        fcntl.flock(fd, fcntl.LOCK_UN)
        return False
    finally:
        os.close(fd)


def _remove_validate_with_wait(project: Path, wait_lock: str) -> int:
    return wrkslots.main(
        [
            "--project-root",
            str(project),
            "--wait-lock",
            wait_lock,
            "remove",
            "target",
            "--validate-complete",
            "--coordinator-authorized",
            "--coordinator-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
        ]
    )


def test_fenced_finish_waits_for_a_held_state_lock_and_completes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _validate_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    # --wait-lock 0 makes every ordinary take fail fast, so only the
    # fenced bound can carry the revalidate past the holder; on the
    # old per-take code this same run refuses at the revalidate.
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
        target=lambda: results.append(_remove_validate_with_wait(project, "0")),
        daemon=True,
    )
    remover.start()
    assert fenced.wait(timeout=120), "remove never fenced its checkout"
    held, release = threading.Event(), threading.Event()
    holder = _hold_state_lock(config, held, release)
    try:
        assert held.wait(timeout=120)
        proceed.set()
        # Proof the remover is blocked on the lock, not merely
        # running: a writer holds the turnstile intent exclusively
        # for the whole wait, so a non-blocking probe of it fails
        # exactly while the remover waits.
        deadline = time.monotonic() + 120
        while not _intent_contended(config):
            assert remover.is_alive(), "remove refused at its post-fence revalidate"
            assert time.monotonic() < deadline, "remove never waited on the lock"
            time.sleep(0.05)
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


def test_grouped_revalidate_refusal_rolls_its_fence_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A grouped slot whose revalidate refuses is rolled back, not left fenced."""

    project, _repository, _remote = make_project(tmp_path)
    prepare_dead_validate_slots(project, ["a", "b"])
    config = wrkslots._load_config(str(project), "testhost")
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    real_revalidate = wrkslots._revalidate_prepared_private_finish

    def refusing_revalidate(
        config_arg: wrkslots.Config, prepared: object, *args: object, **kwargs: object
    ) -> object:
        if prepared.record.slot == "a":  # type: ignore[attr-defined]
            raise wrkslots.Refusal("probe revalidate refusal")
        return real_revalidate(config_arg, prepared, *args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(
        wrkslots, "_revalidate_prepared_private_finish", refusing_revalidate
    )
    result = wrkslots.main(
        [
            "--project-root",
            str(project),
            "remove-validate-batch",
            "--coordinator-pid",
            str(os.getpid()),
            "--slot",
            "a=1",
            "--slot",
            "b=1",
        ]
    )
    assert result != 0
    # Slot a was rolled back (still active, fence restored, no
    # journal), slot b was removed, and no seal outlives its batch.
    assert [row["slot"] for row in active_slots(project) if isinstance(row, dict)] == [
        "a"
    ]
    assert wrkslots._validate_batch_seal_journals(config) == []
    assert wrkslots._outstanding_journals(config) == []


def test_remove_lock_takes_share_one_overall_deadline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _validate_project(tmp_path)
    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    real_locks = wrkslots._mutation_locks
    takes: list[tuple[float, object]] = []

    @contextlib.contextmanager
    def recording_locks(
        config: wrkslots.Config,
        wait_seconds: float,
        **kwargs: object,
    ) -> Iterator[None]:
        takes.append((wait_seconds, wrkslots._ACTIVE_REMOVE_LOCK_BUDGET.get()))
        with real_locks(config, wait_seconds, **kwargs):  # type: ignore[arg-type]
            yield

    monkeypatch.setattr(wrkslots, "_mutation_locks", recording_locks)
    assert remove_completed_validation(project) == 0
    shared = [budget for _wait, budget in takes if budget is not None]
    # Seal, registry, revalidate, completion and seal-retire takes:
    # at least four, and the pre-fence ones share the driver's one
    # lock-wait budget object (post-fence takes use the fenced bound).
    assert len(takes) >= 4
    assert len(shared) >= 2
    assert len({id(budget) for budget in shared}) == 1


def test_seal_retire_busy_with_nothing_removed_still_retires_the_seal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The seal-retire take's own wait is fresh, and its busy fallback retires."""

    project = _validate_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    census_ran = threading.Event()

    held, release = threading.Event(), threading.Event()

    def refusing_census(
        paths: object, **_kwargs: object
    ) -> wrkslots._ProcessPathCensus:
        census_ran.set()
        # Park until the holder owns the state lock (deterministic
        # ordering), then let wall time pass the old shared deadline:
        # the retire take certainly meets the holder busy, in the
        # spent state the review reproduced.
        held.wait(timeout=300)
        time.sleep(1.5)
        raise wrkslots.Refusal("probe census refusal: nothing is removed")

    monkeypatch.setattr(wrkslots, "_capture_process_path_census", refusing_census)
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    results: list[int] = []
    remover = threading.Thread(
        target=lambda: results.append(_remove_validate_with_wait(project, "1")),
        daemon=True,
    )
    remover.start()
    assert census_ran.wait(timeout=120)
    # Hold the state lock across the seal-retire take: nothing was
    # removed and no finish is outstanding, so the owned seal must
    # still be retired (without the lock) instead of stranded.
    holder = _hold_state_lock(config, held, release)
    try:
        assert held.wait(timeout=120)
        deadline = time.monotonic() + 120
        while not _intent_contended(config):
            assert remover.is_alive(), "remove never reached its seal-retire take"
            assert time.monotonic() < deadline, "remove never waited to retire"
            time.sleep(0.05)
    finally:
        release.set()
        remover.join(timeout=120)
        holder.join(timeout=120)
    assert results != [0]
    assert wrkslots._validate_batch_seal_journals(config) == []


def test_seal_retire_waits_fresh_after_the_work_passed_the_wait_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Work longer than --wait-lock does not make seal-retire a zero-wait try."""

    project = _validate_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    census_done = threading.Event()

    def slow_shared(
        paths: object, **_kwargs: object
    ) -> wrkslots._ProcessPathCensus:
        # The sleep is fixture duration, not an assertion: it puts
        # the batch's elapsed time past its --wait-lock budget.
        time.sleep(1.5)
        census_done.set()
        return wrkslots._ProcessPathCensus((), ())

    def fresh(
        _paths: object, **_kwargs: object
    ) -> wrkslots._ProcessPathCensus:
        return wrkslots._ProcessPathCensus((), ())

    monkeypatch.setattr(wrkslots, "_capture_process_path_census", slow_shared)
    monkeypatch.setattr(wrkslots, "_capture_lsof_process_path_census", slow_shared)
    monkeypatch.setattr(wrkslots, "_capture_same_uid_process_path_census", fresh)
    monkeypatch.setattr(
        wrkslots,
        "_scoped_validation_run_cgroup_state",
        lambda _record: ("empty", None, "stubbed empty owner cgroup"),
    )
    monkeypatch.setattr(wrkslots, "_assert_slot_unused", lambda *_a, **_k: None)

    completed = threading.Event()
    real_complete = wrkslots._complete_prepared_private_finish

    def signalling_complete(*args: object, **kwargs: object) -> object:
        result = real_complete(*args, **kwargs)  # type: ignore[arg-type]
        completed.set()
        return result

    monkeypatch.setattr(
        wrkslots, "_complete_prepared_private_finish", signalling_complete
    )
    # Park the seal-retire take (the first lock take after the item
    # completes) until a holder owns the state lock, so the take
    # meets it busy deterministically. On the spent-deadline code
    # that take was a single non-blocking try and the seal was
    # stranded; the retire take's own fresh wait must carry the
    # remover past this holder once released.
    held, release = threading.Event(), threading.Event()
    real_locks = wrkslots._mutation_locks

    def parking_locks(
        config_arg: wrkslots.Config,
        wait_seconds: float,
        **kwargs: object,
    ) -> AbstractContextManager[None]:
        if completed.is_set():
            held.wait(timeout=120)
        return real_locks(config_arg, wait_seconds, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots, "_mutation_locks", parking_locks)

    def hold_after_completion() -> None:
        completed.wait(timeout=300)
        with wrkslots._locked(
            config.control / "ACTIVE", exclusive=True, wait_seconds=30
        ):
            held.set()
            release.wait(timeout=300)

    holder = threading.Thread(target=hold_after_completion, daemon=True)
    holder.start()
    results: list[int] = []
    remover = threading.Thread(
        target=lambda: results.append(_remove_validate_with_wait(project, "1")),
        daemon=True,
    )
    remover.start()
    assert census_done.wait(timeout=120)
    try:
        assert held.wait(timeout=120)
        deadline = time.monotonic() + 120
        while not _intent_contended(config):
            assert remover.is_alive(), "remove never reached its seal-retire take"
            assert time.monotonic() < deadline, "remove never waited to retire"
            time.sleep(0.05)
    finally:
        release.set()
        remover.join(timeout=120)
        holder.join(timeout=120)
    assert results == [0]
    assert wrkslots._validate_batch_seal_journals(config) == []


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
        budget = wrkslots._RemoveLockBudget(total=30.0, spent_waiting=5.0)
        with pytest.raises(
            wrkslots._LockBusy, match="take the registry lock"
        ) as excinfo:
            with wrkslots._remove_deadline_locks(
                scope,
                "take the registry lock",
                budget=budget,
                subject=wrkslots._lock_path(config.control / "ACTIVE"),
            ):
                pass
        message = str(excinfo.value)
        assert "waited" in message
        assert "ACTIVE" in message
    finally:
        release.set()
        holder.join(timeout=120)
