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

One pass reaps every adoptee it can see (#3002 orphan-reaper-latency).
``WNOWAIT`` reports one zombie and, while that zombie stays, reports it
again, so peeking alone can neither enumerate nor skip past a leader zombie
whose waiter is slow -- and with no way past it, this reaper used to leave
every adoptee behind a leader zombie unreaped until that waiter ran, however
long load descheduled it. A pass therefore drains the adoptees the peek
yields -- reaping one is what lets the next peek move on -- and, when the
peek blocks on a non-adoptee, takes one ``/proc`` snapshot and reaps every
positively identified adoptee in it, exactly as dagrun's editions do.
Reaping one adoptee per scan would cost a read of every process's ``stat``
per adoptee, so under load a batch of adoptee zombies outlived the liveness
probes waiting for them to be gone. Scans are also paced: the peek path
stays at the poll cadence, but a pass that scanned does not scan again until
a short pause has elapsed, so a lingering leader zombie with no adoptees
behind it cannot keep a core reading ``/proc``.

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
#: Pause after a ``/proc`` snapshot before the reaper may take another.
#: Reading every process's ``stat`` is the one expensive step a pass can
#: take; without the pause a leader zombie that lingers while its waiter
#: is descheduled would be rescanned at the poll cadence. Only the scan is
#: paced -- adoptees the peek itself yields are still reaped at once -- and
#: the pause is short against the seconds a probe waits for a zombie to be
#: gone, while freeing the core for the waiter that unblocks the peek.
_PROC_SCAN_PAUSE_SECONDS = 0.05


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
        #: ``/proc`` snapshots taken. Diagnostic, like ``reaped_adoptees``:
        #: one blocked pass must cost one snapshot however many adoptees
        #: it reaps, which is the #3002 regression test's whole assertion.
        self.proc_scans = 0
        # Serializes whole reaping passes, so a drain can never interleave
        # between the reaper thread's snapshot and its waitpids and claim
        # the same zombies. Registration never takes this lock, so a pass
        # holding it can still read the registry.
        self._reap_lock = threading.Lock()
        self._next_scan_at = 0.0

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

    def _reap_pid(self, pid: int) -> bool:
        try:
            reaped, _status = os.waitpid(pid, os.WNOHANG)
        except (ChildProcessError, InterruptedError):
            return False
        if reaped != pid:
            return False
        self.reaped_adoptees.append(pid)
        return True

    def _reap_adoptees(self) -> bool:
        """Reap every adoptee zombie one pass can see; True when any went.

        The peek is drained first: ``WNOWAIT`` leaves the zombie it reports
        in place and reports that same zombie again, so the only way past
        one is to reap it, and a non-adoptee is never reaped. A leader
        zombie ahead of adoptees therefore blocks the peek until its own
        waiter runs, and must not starve them meanwhile: the pass then
        takes one ``/proc`` snapshot -- at most one per pause interval,
        process-wide, this being the only scan custody runs (the drain
        below decides from passes and the peek, never a probe of its own)
        -- and reaps every positively identified adoptee in it, never the
        blocker or a registered leader. Adoptees that exit after the
        snapshot are the next pass's work. The pause is armed only once
        that reaping is done, so a reap phase longer than the pause cannot
        license an immediate rescan.

        A snapshotted zombie's pid cannot be reused under the pass: the
        zombie pins it until its parent reaps it, this process is that
        parent, the only waiters for adoptees are these serialized passes,
        and every other waiter waits for its own exact pid, which positive
        identification excludes. ``waitpid`` is by exact pid regardless, so
        a candidate already gone answers ``ECHILD`` and is skipped, never
        a reason to abandon the rest of the snapshot. No start-time
        recheck could do better: it would only shrink a window the pinned
        zombie already closes.
        """
        with self._reap_lock:
            reaped = False
            while True:
                pid = self._peek_exited_child()
                if pid is None or pid <= 0:
                    return reaped
                if not self._is_adoptee(pid):
                    break
                if not self._reap_pid(pid):
                    # Gone already, or interrupted: the peek would report
                    # the same zombie again, so end the pass instead of
                    # spinning on it. The caller's poll is the retry.
                    return reaped
                reaped = True
            if time.monotonic() < self._next_scan_at:
                return reaped
            snapshot = self._zombie_children()
            snapshot_reaped = self._reap_from_snapshot(snapshot, blocker=pid)
            self._next_scan_at = time.monotonic() + _PROC_SCAN_PAUSE_SECONDS
            return snapshot_reaped or reaped

    def _reap_from_snapshot(self, candidates: list[int], *, blocker: int) -> bool:
        """Reap every adoptee in one ``/proc`` snapshot, except its blocker."""
        reaped = False
        for candidate in candidates:
            if candidate != blocker and self._is_adoptee(candidate):
                reaped = self._reap_pid(candidate) or reaped
        return reaped

    def _zombie_children(self) -> list[int]:
        self.proc_scans += 1
        own_pid = os.getpid()
        zombies: list[int] = []
        try:
            names = os.listdir("/proc")
        except OSError:
            return zombies
        for name in names:
            if not name.isdecimal():
                continue
            pid = int(name)
            try:
                stat = Path(f"/proc/{pid}/stat").read_bytes()
            except OSError:
                continue
            tail = stat[stat.rfind(b") ") + 2 :].split()
            if len(tail) >= 2 and tail[0] == b"Z" and tail[1] == str(own_pid).encode():
                zombies.append(pid)
        return zombies

    def _reap_loop(self) -> None:
        while not self._stop.is_set():
            if not self._reap_adoptees():
                self._stop.wait(_POLL_SECONDS)

    def drain(self, timeout: float = 2.0) -> None:
        """Reap adoptees until none remain (bounded); leaders are never touched."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self._reap_adoptees():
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
