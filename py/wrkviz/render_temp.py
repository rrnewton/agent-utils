"""Owned temporary render directories (#2140).

A render lives under the run's own output, named for its owner process,
so it counts against that run's disk and a later run can sweep the
leftovers of a dead owner. SIGTERM and SIGINT become an exception while
the directory is open, so ordinary cleanup runs instead of the process
dying around an uncompressed render.
"""

from __future__ import annotations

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

_RENDER = re.compile(r"render-(\d+)-")


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _bytes(root: Path) -> int:
    total = 0
    for path in root.rglob("*"):
        if path.is_file() and not path.is_symlink():
            total += path.stat().st_size
    return total


def sweep_stale_renders(state: Path) -> int:
    """Remove render directories whose owner is dead; return bytes reclaimed.

    A live or reused pid keeps its directory: doubt never deletes.
    """
    if not state.is_dir():
        return 0
    reclaimed = 0
    for path in sorted(state.iterdir()):
        match = _RENDER.match(path.name)
        if match is None or path.is_symlink() or not path.is_dir():
            continue
        if _alive(int(match.group(1))):
            continue
        reclaimed += _bytes(path)
        shutil.rmtree(path)
    return reclaimed


@contextmanager
def render_directory(output: Path) -> Iterator[tuple[Path, int]]:
    """One render directory under `output`, and stale bytes reclaimed first."""
    state = output / ".wrkviz-render"
    state.mkdir(parents=True, exist_ok=True)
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
