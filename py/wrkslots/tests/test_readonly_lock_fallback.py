"""Read-only lock fallback for shared takes in a slot box (#2935 Slice 3).

A slot box binds the control directory read-only, so a shared lock
open that insists on O_RDWR|O_CREAT fails EROFS before flock. The
fallback opens read-only (flock works on a read-only descriptor)
for shared takes only; exclusive takes keep refusing so in-box
writers still fail fast and relay verbs stay the only write path.
"""

from __future__ import annotations

import errno
import fcntl
import os
import threading
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

real_open = os.open


@pytest.fixture
def erofs(monkeypatch: pytest.MonkeyPatch) -> None:
    def fake_open(path: str | bytes | os.PathLike[str] | os.PathLike[bytes], flags: int, mode: int = 0o777) -> int:
        if flags & os.O_RDWR == os.O_RDWR and flags & os.O_CREAT:
            raise OSError(errno.EROFS, "Read-only file system")
        return real_open(path, flags, mode)

    monkeypatch.setattr(os, "open", fake_open)


def _subject(tmp_path: Path) -> Path:
    (tmp_path / "worktrees").mkdir(exist_ok=True)
    return tmp_path / "worktrees" / "ACTIVE"


def test_shared_lock_falls_back_on_erofs(tmp_path: Path, erofs: None) -> None:
    subject = _subject(tmp_path)
    lock_path = wrkslots_cli._lock_path(subject)
    lock_path.write_bytes(b"")
    with wrkslots_cli._locked(subject, exclusive=False, wait_seconds=1.0):
        fd = real_open(lock_path, os.O_RDWR)
        try:
            with pytest.raises(BlockingIOError):
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(fd)


def test_exclusive_lock_still_refuses_on_erofs(tmp_path: Path, erofs: None) -> None:
    subject = _subject(tmp_path)
    with pytest.raises(wrkslots_cli.Refusal):
        with wrkslots_cli._locked(subject, exclusive=True, wait_seconds=1.0):
            pass


def test_missing_lock_file_creates_nothing_on_erofs(tmp_path: Path, erofs: None) -> None:
    subject = _subject(tmp_path)
    lock_path = wrkslots_cli._lock_path(subject)
    with pytest.raises(wrkslots_cli.Refusal):
        with wrkslots_cli._locked(subject, exclusive=False, wait_seconds=1.0):
            pass
    assert not lock_path.exists()


def test_shared_lock_waits_for_writer(tmp_path: Path, erofs: None) -> None:
    subject = _subject(tmp_path)
    lock_path = wrkslots_cli._lock_path(subject)
    lock_path.write_bytes(b"")
    writer_fd = real_open(lock_path, os.O_RDWR)
    fcntl.flock(writer_fd, fcntl.LOCK_EX)
    acquired = threading.Event()

    def reader() -> None:
        with wrkslots_cli._locked(subject, exclusive=False, wait_seconds=30.0):
            acquired.set()

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    assert not acquired.wait(timeout=2.0), "reader must wait for the writer"
    fcntl.flock(writer_fd, fcntl.LOCK_UN)
    os.close(writer_fd)
    assert acquired.wait(timeout=30.0), "reader must acquire after the writer"
    thread.join(timeout=30.0)


def test_turnstile_reader_passes_missing_intent(tmp_path: Path, erofs: None) -> None:
    subject = _subject(tmp_path)
    lock_path = wrkslots_cli._lock_path(subject)
    lock_path.write_bytes(b"")
    with wrkslots_cli._locked(subject, exclusive=False, wait_seconds=1.0):
        pass
