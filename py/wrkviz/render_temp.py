"""Owned temporary render directories (#2140 wrkviz-export-temp-dirs-leak).

A render lives under the run's own output, named for its owner process,
so it counts against that run's disk and a later run can sweep the
leftovers of a dead owner. In the main thread, with default handlers
only, SIGTERM and SIGINT become ``SystemExit`` while the directory is
open, so ordinary cleanup runs; ignored or custom handlers, other
threads, SIGKILL, and a second signal during cleanup get no such proof.
Bytes are apparent file sizes, hard links and sparse files included.
"""

from __future__ import annotations

import errno
import os
import re
import shutil
import signal
import tempfile
import threading
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from types import FrameType

RENDER_ROOT = ".wrkviz-render"
_RENDER = re.compile(r"render-([0-9]+)-.+")
_MAX_PID = 2**31 - 1


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except OSError as error:
        return error.errno != errno.ESRCH
    return True


def _bytes(root: Path) -> int:
    total = 0
    for path in sorted(root.iterdir()):
        if path.is_symlink():
            continue
        if path.is_dir():
            total += _bytes(path)
        elif path.is_file():
            total += path.stat().st_size
    return total


def _state_root(output: Path) -> Path:
    state = output / RENDER_ROOT
    if state.is_symlink() or (state.exists() and not state.is_dir()):
        raise ValueError(f"temporary render root is not a directory: {state}")
    state.mkdir(parents=True, exist_ok=True, mode=0o700)
    if state.is_symlink() or not state.is_dir():
        raise ValueError(f"temporary render root is not a directory: {state}")
    return state


def sweep_stale_renders(state: Path) -> int:
    """Remove dead owners' renders; return apparent bytes proven removed.

    Malformed names, live or reused pids, symlinks, and kill doubt are
    kept. An unreadable or undeletable dead tree raises, never counts.
    """
    if state.is_symlink() or not state.is_dir():
        raise ValueError(f"temporary render root is not a directory: {state}")
    reclaimed = 0
    for path in sorted(state.iterdir()):
        match = _RENDER.fullmatch(path.name)
        if match is None or path.is_symlink() or not path.is_dir():
            continue
        pid = int(match.group(1))
        if not 1 <= pid <= _MAX_PID or _alive(pid):
            continue
        size = _bytes(path)
        shutil.rmtree(path)
        reclaimed += size
    return reclaimed


@contextmanager
def render_directory(output: Path) -> Iterator[tuple[Path, int]]:
    """One render directory under `output`, and stale bytes reclaimed first."""
    state = _state_root(output)
    reclaimed = sweep_stale_renders(state)
    previous: dict[signal.Signals, object] = {}
    if threading.current_thread() is threading.main_thread():

        def stop(signum: int, _frame: FrameType | None) -> None:
            raise SystemExit(128 + signum)

        for signum in (signal.SIGTERM, signal.SIGINT):
            current = signal.getsignal(signum)
            if current in (signal.SIG_DFL, signal.default_int_handler):
                previous[signum] = current
                signal.signal(signum, stop)
    try:
        with tempfile.TemporaryDirectory(
            prefix=f"render-{os.getpid()}-", dir=state
        ) as raw:
            yield Path(raw), reclaimed
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)  # type: ignore[arg-type]
        try:
            state.rmdir()
        except OSError:
            pass
