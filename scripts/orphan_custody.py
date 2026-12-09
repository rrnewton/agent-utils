#!/usr/bin/env python3
"""Hold custody of a test suite's orphaned processes (#2759 test-orphan-signal-guard).

A runner that becomes a child subreaper (``prctl(PR_SET_CHILD_SUBREAPER)``) is
where its suite's orphans reparent instead of climbing to the user service
manager. An orphan that signals its parent then signals the runner, which
reports the cancellation, instead of stopping every user service.

Custody must never take an exit status the runner's own code waits for. The
reaper therefore *peeks* at exited children with ``waitid(WNOWAIT)``, which
leaves the zombie in place, and reaps by pid only a child it has positively
identified as an adopted orphan. For the script runners in this directory
that identification is leader exclusion: while their command runs they start
nothing else, so every exited child other than the registered leader is an
adoptee. ``dagrun`` cannot use that shortcut (it starts helpers beside its
steps), so its editions identify adoptees by step cgroup instead; the peek
loop and the cgroup comparison below are the shared shape of that logic.

The peek loop polls instead of blocking: a blocking ``waitid`` returns the
same non-adoptee zombie at once until its real waiter reaps it, which would
spin. Five milliseconds keeps zombie lifetimes short without adding load
that could widen unrelated fork/exec races (#2792).

Usage::

    custody = OrphanCustody()
    custody.start()            # subreaper on; reaps nothing until a leader registers
    proc = subprocess.Popen(...)
    custody.register_leader(proc.pid)
    try:
        rc = proc.wait()
    finally:
        custody.stop()         # drain adoptees, restore the previous subreaper flag
"""

from __future__ import annotations

import ctypes
import os
import sys
import threading
import time
from collections.abc import Callable
from pathlib import Path

_PR_SET_CHILD_SUBREAPER = 36
_PR_GET_CHILD_SUBREAPER = 37
_POLL_SECONDS = 0.005


def custody_available() -> bool:
    """Whether this platform can hold orphan custody (Linux with waitid)."""
    return sys.platform.startswith("linux") and hasattr(os, "waitid")


def _prctl(option: int, arg2: int) -> int:
    libc = ctypes.CDLL(None, use_errno=True)
    result = int(libc.prctl(option, arg2, 0, 0, 0))
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl({option}) failed: {os.strerror(error)}")
    return result


def get_child_subreaper() -> bool:
    """This process's current child-subreaper flag."""
    value = ctypes.c_int(0)
    libc = ctypes.CDLL(None, use_errno=True)
    result = int(libc.prctl(_PR_GET_CHILD_SUBREAPER, ctypes.byref(value), 0, 0, 0))
    if result != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl(PR_GET_CHILD_SUBREAPER) failed: {os.strerror(error)}")
    return bool(value.value)


def set_child_subreaper(enabled: bool) -> bool:
    """Set this process's child-subreaper flag; return the previous value."""
    previous = get_child_subreaper()
    _prctl(_PR_SET_CHILD_SUBREAPER, 1 if enabled else 0)
    return previous


def proc_cgroup_path(pid: int, proc_root: Path = Path("/proc")) -> str | None:
    """The unified (v2) cgroup path of ``pid`` from ``/proc/<pid>/cgroup``, or None.

    A zombie keeps this file readable, which is what lets a reaper classify an
    exited child before deciding whether to reap it. None means the process
    is gone or has no unified hierarchy line; callers must treat None as
    "not positively identified", never as an adoptee.
    """
    try:
        text = (proc_root / str(pid) / "cgroup").read_text(encoding="utf-8")
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("0::"):
            return line[3:]
    return None


def cgroup_is_within(child: str, parent: str) -> bool:
    """Whether cgroup path ``child`` equals ``parent`` or lies below it (lexically)."""
    child_norm = child.rstrip("/") or "/"
    parent_norm = parent.rstrip("/") or "/"
    if parent_norm == "/":
        return child_norm.startswith("/")
    return child_norm == parent_norm or child_norm.startswith(parent_norm + "/")


class OrphanCustody:
    """Subreaper custody with an adoptee-only peek reaper.

    ``adoptee_check`` decides, for one exited child pid, whether it is
    positively an adopted orphan. The default check is leader exclusion: a
    pid that is not a registered leader is an adoptee. That is sound only
    for a runner that starts nothing else while custody is active (the
    script runners here; dagrun passes a step-cgroup check instead).

    Nothing is reaped before the first leader registers: between ``start``
    and ``register_leader`` a just-spawned leader that exited at once must
    not be mistaken for an adoptee.
    """

    def __init__(self, adoptee_check: Callable[[int], bool] | None = None) -> None:
        self._adoptee_check = adoptee_check
        self._leaders: set[int] = set()
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._previous_subreaper: bool | None = None
        self._leader_expected = False
        self.active = False
        self.reaped_adoptees: list[int] = []

    def start(self, *, expect_leader: bool = True) -> bool:
        """Become a subreaper and start the reaper thread. False when unavailable."""
        if self.active:
            return True
        if not custody_available():
            return False
        try:
            self._previous_subreaper = set_child_subreaper(True)
        except OSError as error:
            # Custody is protective, not load-bearing for the suite's own
            # verdict: degrade loudly instead of failing the runner.
            print(
                f"orphan-custody: WARNING: could not become a child subreaper ({error}); "
                "orphans will reparent above this runner",
                file=sys.stderr,
            )
            return False
        self._leader_expected = expect_leader
        self._stop.clear()
        self._thread = threading.Thread(
            target=self._reap_loop, name="orphan-custody-reaper", daemon=True
        )
        self._thread.start()
        self.active = True
        return True

    def register_leader(self, pid: int) -> None:
        """Exclude ``pid`` (a child this process's own code waits for) from reaping."""
        with self._lock:
            self._leaders.add(pid)
            self._leader_expected = False

    def unregister_leader(self, pid: int) -> None:
        with self._lock:
            self._leaders.discard(pid)

    def leaders(self) -> frozenset[int]:
        with self._lock:
            return frozenset(self._leaders)

    def _is_adoptee(self, pid: int) -> bool:
        with self._lock:
            if self._leader_expected:
                return False
            if pid in self._leaders:
                return False
        if self._adoptee_check is not None:
            return self._adoptee_check(pid)
        return True

    def _peek_exited_child(self) -> int | None:
        try:
            info = os.waitid(os.P_ALL, 0, os.WEXITED | os.WNOWAIT | os.WNOHANG)
        except ChildProcessError:
            return None
        except InterruptedError:
            return None
        return None if info is None else int(info.si_pid)

    def _reap_one_adoptee(self) -> bool:
        """Reap one positively-identified adoptee; True when one was reaped."""
        pid = self._peek_exited_child()
        if pid is None or pid <= 0:
            return False
        if not self._is_adoptee(pid):
            return False
        try:
            reaped, _status = os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            return False
        except InterruptedError:
            return False
        if reaped != pid:
            return False
        self.reaped_adoptees.append(pid)
        return True

    def _reap_loop(self) -> None:
        while not self._stop.is_set():
            if not self._reap_one_adoptee():
                self._stop.wait(_POLL_SECONDS)

    def drain(self, timeout: float = 2.0) -> None:
        """Reap adoptees until none remain (bounded); leaders are never touched."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self._reap_one_adoptee():
                continue
            if self._peek_exited_child() is None:
                return
            time.sleep(_POLL_SECONDS)

    def stop(self) -> None:
        """Stop the reaper, drain remaining adoptees, restore the subreaper flag."""
        if not self.active:
            return
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=5.0)
            self._thread = None
        try:
            self.drain()
        finally:
            self.active = False
            previous, self._previous_subreaper = self._previous_subreaper, None
            if previous is not None:
                set_child_subreaper(previous)
