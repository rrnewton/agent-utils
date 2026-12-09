"""Stage D: the dedicated config.lock file, dual-locked with the legacy lock (#1808-D).

Mutations flock <control>/config.lock IN ADDITION TO the legacy project-root
directory flock, in that fixed order, so an upgraded and a legacy process
stay mutually exclusive through the legacy lock while new processes also
exclude on the new file. These tests probe both objects with independent
descriptors and wait on events, never on elapsed-time verdicts.
"""

from __future__ import annotations

import fcntl
import os
import threading
import time
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import create, make_project


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _held(path: Path) -> bool:
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        fcntl.flock(fd, fcntl.LOCK_UN)
        return False
    finally:
        os.close(fd)


def test_mutation_dual_locks_legacy_directory_and_config_lock_file(
    tmp_path: Path,
) -> None:
    """#2833: the config pair is held only to read+hash the config.

    The pair (legacy directory flock + config.lock) still dual-locks
    during that read, so legacy and upgraded processes exclude each
    other there; the mutation body then queues and runs holding
    neither, gated by the config SHA rechecked after the queue.
    """

    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = cli._load_config(str(project), "testhost")
    lock_file = config.control / "config.lock"

    seen: dict[str, bool] = {}
    real_load = cli._load_config_with_sha

    def recording_load(root: str, machine: str | None) -> object:
        seen["config_lock"] = _held(lock_file)
        seen["legacy_dir"] = _held(project)
        return real_load(root, machine)

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(cli, "_load_config_with_sha", recording_load)
        with cli._mutation_locks(config, 5.0):
            assert lock_file.is_file()
            assert not _held(lock_file), "config.lock released before the body"
            assert not _held(project), "legacy flock released before the body"
    assert seen == {"config_lock": True, "legacy_dir": True}
    assert oct(lock_file.stat().st_mode & 0o777) == "0o600"


def test_config_change_while_queueing_refuses(tmp_path: Path) -> None:
    """The SHA gate: a config rewrite during the queue refuses."""

    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = cli._load_config(str(project), "testhost")
    global_subject = config.control / "ACTIVE"

    entered = threading.Event()
    release = threading.Event()

    def hold_global() -> None:
        with cli._locked(global_subject, exclusive=True, wait_seconds=30.0):
            entered.set()
            release.wait(timeout=30)

    holder = threading.Thread(target=hold_global, daemon=True)
    holder.start()
    assert entered.wait(timeout=30)

    outcome: list[object] = []

    def mutate() -> None:
        try:
            with cli._mutation_locks(config, 30.0):
                outcome.append("entered")
        except BaseException as exc:  # noqa: BLE001 - recorded for the verdict
            outcome.append(exc)

    waiter = threading.Thread(target=mutate, daemon=True)
    waiter.start()
    # The waiter reads+hashes the config, then queues behind the
    # holder; rewrite the config bytes while it queues.
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if (config.control / "config.lock").exists():
            break
        time.sleep(0.02)
    time.sleep(0.2)
    with open(config.config_path, "a", encoding="utf-8") as handle:
        handle.write("# rewritten while queueing\n")
    release.set()
    holder.join(timeout=30)
    waiter.join(timeout=30)

    assert outcome and isinstance(outcome[0], cli.Refusal), outcome
    assert "changed while this command was queueing" in str(outcome[0])


def test_a_legacy_only_holder_still_blocks_an_upgraded_mutation(
    tmp_path: Path,
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = cli._load_config(str(project), "testhost")
    fd = os.open(project, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        with pytest.raises(cli._LockBusy):
            with cli._mutation_locks(config, 0.0):
                pass
    finally:
        fcntl.flock(fd, fcntl.LOCK_UN)
        os.close(fd)


def test_a_config_lock_only_holder_blocks_an_upgraded_mutation(
    tmp_path: Path,
) -> None:
    """An upgraded coordinator holding only config.lock excludes mutations."""
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = cli._load_config(str(project), "testhost")
    lock_file = config.control / "config.lock"
    lock_file.touch(mode=0o600, exist_ok=True)
    fd = os.open(lock_file, os.O_RDWR | os.O_CLOEXEC)
    fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        with pytest.raises(cli._LockBusy):
            with cli._mutation_locks(config, 0.0):
                pass
    finally:
        fcntl.flock(fd, fcntl.LOCK_UN)
        os.close(fd)


def test_no_ordering_cycle_between_the_two_locks(tmp_path: Path) -> None:
    """One process holds config.lock while another takes legacy-then-file:
    the second waits (no cycle, no refusal with a wait), then proceeds."""
    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    config = cli._load_config(str(project), "testhost")
    lock_file = config.control / "config.lock"
    lock_file.touch(mode=0o600, exist_ok=True)
    holder_fd = os.open(lock_file, os.O_RDWR | os.O_CLOEXEC)
    fcntl.flock(holder_fd, fcntl.LOCK_EX)
    acquired = threading.Event()

    def contender() -> None:
        with cli._mutation_locks(config, 30.0):
            acquired.set()

    thread = threading.Thread(target=contender, daemon=True)
    thread.start()
    # Condition: the contender holds the legacy flock while it waits
    # for the file (bounded probes, never a timed verdict).
    for _attempt in range(1000):
        if _held(project):
            break
        time.sleep(0.005)
    else:
        raise AssertionError("contender never took the legacy flock")
    fcntl.flock(holder_fd, fcntl.LOCK_UN)
    os.close(holder_fd)
    assert acquired.wait(30)
    thread.join(30)
