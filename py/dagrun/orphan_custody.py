"""Hold custody of a boxed run's orphaned step processes (#2759 test-orphan-signal-guard).

When ``dagrun`` runs from its command line with per-step cgroups, it becomes
a child subreaper for the run, so an orphan a step leaves reparents to dagrun
instead of to the user service manager. The reaper thread peeks at exited
children with ``waitid(WNOWAIT)`` and reaps by pid only a child positively
identified as an adoptee: its cgroup is, or lies below, a step cgroup of
this run registered together with its leader pid, and it is not that leader.
dagrun's own helpers never live in a step cgroup and leaders are excluded by
pid, so the reaper can never take an exit status one of dagrun's waiters
expects. A step cgroup registered before its leader spawns is *pending*: no
child in it is reaped until the leader registers, which closes the race
where a fast-exiting leader could be mistaken for an adoptee.

One pass reaps every adoptee it can see (#3002 orphan-reaper-latency).
``WNOWAIT`` reports one zombie and, while that zombie stays, reports it
again, so peeking alone can neither enumerate nor skip past a leader or
helper zombie whose waiter is slow. A pass therefore drains the adoptees
the peek yields -- reaping one is what lets the next peek move on -- and,
when the peek blocks on a non-adoptee, takes one ``/proc`` snapshot and
reaps every positively identified adoptee in it. Reaping one adoptee per
scan, as this did before, cost a read of every process's ``stat`` per
adoptee, so under load a batch of adoptee zombies outlived the liveness
probes waiting for them to be gone. Scans are also paced: the peek path
stays at the poll cadence, but a pass that scanned does not scan again
until a short pause has elapsed, so
a lingering non-adoptee zombie with no adoptees behind it cannot keep a
core reading ``/proc``.

An unboxed run never activates custody (without a step cgroup an adoptee
cannot be told from a helper), and neither does library or in-process use:
only the CLI starts it, and it restores the previous subreaper flag when the
run ends. The native edition implements the same registry, predicate
and peek loop.
"""

from __future__ import annotations

import ctypes
import os
import sys
import threading
import time
from dataclasses import dataclass
from pathlib import Path

__all__ = [
    "custody_active",
    "drain_and_unregister_step",
    "is_adoptee",
    "register_step_leader",
    "register_step_pending",
    "start_custody",
    "stop_custody",
    "unregister_step",
]

_PR_SET_CHILD_SUBREAPER = 36
_PR_GET_CHILD_SUBREAPER = 37
_POLL_SECONDS = 0.005
#: Pause after a ``/proc`` snapshot before the reaper may take another.
#: Reading every process's ``stat`` is the one expensive step a pass can
#: take; without the pause a non-adoptee zombie that lingers while its
#: waiter is descheduled would be rescanned at the poll cadence. Only the
#: scan is paced -- adoptees the peek itself yields are still reaped at
#: once -- and the pause is short against the seconds a probe waits for a
#: zombie to be gone, while freeing the core for the waiter that unblocks
#: the peek.
_PROC_SCAN_PAUSE_SECONDS = 0.05
_CGROUP_ROOT = Path("/sys/fs/cgroup")


def _custody_available() -> bool:
    return sys.platform.startswith("linux") and hasattr(os, "waitid")


def _get_child_subreaper() -> bool:
    value = ctypes.c_int(0)
    libc = ctypes.CDLL(None, use_errno=True)
    if int(libc.prctl(_PR_GET_CHILD_SUBREAPER, ctypes.byref(value), 0, 0, 0)) != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl(PR_GET_CHILD_SUBREAPER) failed: {os.strerror(error)}")
    return bool(value.value)


def _set_child_subreaper(enabled: bool) -> bool:
    previous = _get_child_subreaper()
    libc = ctypes.CDLL(None, use_errno=True)
    if int(libc.prctl(_PR_SET_CHILD_SUBREAPER, 1 if enabled else 0, 0, 0, 0)) != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl(PR_SET_CHILD_SUBREAPER) failed: {os.strerror(error)}")
    return previous


def _proc_cgroup_path(pid: int) -> str | None:
    """Unified cgroup path of ``pid`` (readable on a zombie), or None if unknown."""
    try:
        text = Path(f"/proc/{pid}/cgroup").read_text(encoding="utf-8")
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("0::"):
            return line[3:]
    return None


def _cgroup_is_within(child: str, parent: str) -> bool:
    child_norm = child.rstrip("/") or "/"
    parent_norm = parent.rstrip("/") or "/"
    if parent_norm == "/":
        return child_norm.startswith("/")
    return child_norm == parent_norm or child_norm.startswith(parent_norm + "/")


def _unified_path(step_cgroup: Path) -> str | None:
    """The ``/proc/<pid>/cgroup`` form of a step cgroup filesystem path, or None."""
    try:
        relative = step_cgroup.relative_to(_CGROUP_ROOT)
    except ValueError:
        return None
    return "/" + relative.as_posix()


@dataclass
class _StepEntry:
    cgroup: str | None
    leader: int | None = None
    pending: bool = True


class _Custody:
    def __init__(self) -> None:
        self._steps: dict[str, _StepEntry] = {}
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None
        self._previous_subreaper: bool | None = None
        self.active = False
        self.reaped_adoptees: list[int] = []
        #: ``/proc`` snapshots taken. Diagnostic, like ``reaped_adoptees``:
        #: one blocked pass must cost one snapshot however many adoptees
        #: it reaps, which is the #3002 regression test's whole assertion.
        self.proc_scans = 0
        # Serializes whole reaping passes: the reaper thread and a step
        # thread draining at teardown both run them, and two passes
        # interleaving between a snapshot and its waitpids could each
        # claim the other's zombies. Registration never takes this lock,
        # so a pass holding it can still read the registry.
        self._reap_lock = threading.Lock()
        self._next_scan_at = 0.0

    def start(self) -> bool:
        if self.active:
            return True
        if not _custody_available():
            return False
        try:
            self._previous_subreaper = _set_child_subreaper(True)
        except OSError as error:
            print(
                f"[dagrun] WARNING: could not become a child subreaper ({error}); "
                "orphans will reparent above this runner",
                file=sys.stderr,
            )
            return False
        self._stop.clear()
        self._thread = threading.Thread(
            target=self._reap_loop, name="dagrun-orphan-custody", daemon=True
        )
        self._thread.start()
        self.active = True
        return True

    def stop(self) -> None:
        if not self.active:
            return
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=5.0)
            self._thread = None
        try:
            self._drain_all()
        finally:
            with self._lock:
                self._steps.clear()
            self.active = False
            previous, self._previous_subreaper = self._previous_subreaper, None
            if previous is not None:
                _set_child_subreaper(previous)

    def register_pending(self, tag: str, step_cgroup: Path | None) -> None:
        if not self.active:
            return
        unified = _unified_path(step_cgroup) if step_cgroup is not None else None
        with self._lock:
            self._steps[tag] = _StepEntry(cgroup=unified)

    def register_leader(self, tag: str, pid: int) -> None:
        if not self.active:
            return
        with self._lock:
            entry = self._steps.get(tag)
            if entry is None:
                self._steps[tag] = _StepEntry(cgroup=None, leader=pid, pending=False)
            else:
                entry.leader = pid
                entry.pending = False

    def unregister(self, tag: str) -> None:
        with self._lock:
            self._steps.pop(tag, None)

    def is_adoptee(self, pid: int, cgroup: str | None = None) -> bool:
        """Positively an adoptee: in a registered step cgroup, not its leader.

        ``cgroup`` overrides the ``/proc`` reading for tests. An unknown
        cgroup, a pending step, and every registered leader are all *not*
        adoptees: the reaper fails safe and leaves the zombie to whoever
        waits for it.
        """
        resolved = _proc_cgroup_path(pid) if cgroup is None else cgroup
        if resolved is None:
            return False
        with self._lock:
            entries = list(self._steps.values())
        for entry in entries:
            if entry.leader is not None and pid == entry.leader:
                return False
        for entry in entries:
            if entry.cgroup is None or not _cgroup_is_within(resolved, entry.cgroup):
                continue
            if entry.pending:
                return False
            return True
        return False

    def _peek_exited_child(self) -> int | None:
        try:
            info = os.waitid(os.P_ALL, 0, os.WEXITED | os.WNOWAIT | os.WNOHANG)
        except (ChildProcessError, InterruptedError):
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
        one is to reap it, and a non-adoptee is never reaped. A leader or
        helper zombie ahead of adoptees therefore blocks the peek until its
        own waiter runs, and must not starve them meanwhile: the pass then
        takes one ``/proc`` snapshot -- at most one per pause interval --
        and reaps every positively identified adoptee in it, never the
        blocker, a leader, a helper, or a child whose cgroup is unknown.
        Adoptees that exit after the snapshot are the next pass's work.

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
                if not self.is_adoptee(pid):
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
            self._next_scan_at = time.monotonic() + _PROC_SCAN_PAUSE_SECONDS
            return self._reap_from_snapshot(snapshot, blocker=pid) or reaped

    def _reap_from_snapshot(self, candidates: list[int], *, blocker: int) -> bool:
        """Reap every adoptee in one ``/proc`` snapshot, except its blocker."""
        reaped = False
        for candidate in candidates:
            if candidate != blocker and self.is_adoptee(candidate):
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

    def _drain_all(self, timeout: float = 2.0) -> None:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self._reap_adoptees():
                continue
            if self._peek_exited_child() is None:
                return
            time.sleep(_POLL_SECONDS)

    def drain_and_unregister(self, tag: str, timeout: float = 2.0) -> None:
        """Reap this step's adoptees (bounded), then drop its registration.

        Called after the step's teardown kill and leader wait, before the
        step cgroup is removed, so adopted leftovers the kill ended do not
        linger as zombies owned by a forgotten registration.
        """
        if not self.active:
            return
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self._reap_adoptees():
                continue
            pid = self._peek_exited_child()
            if pid is None:
                break
            if not self._step_has_adoptee_zombie(tag):
                break
            time.sleep(_POLL_SECONDS)
        self.unregister(tag)

    def _step_has_adoptee_zombie(self, tag: str) -> bool:
        """Whether one of our zombie children is an adoptee of ``tag``'s step.

        Scans ``/proc`` rather than trusting one ``waitid`` peek: the peek
        returns a single zombie, and a leader or helper zombie ahead of this
        step's adoptee must not end the drain early.
        """
        with self._lock:
            entry = self._steps.get(tag)
        if entry is None or entry.cgroup is None:
            return False
        for pid in self._zombie_children():
            cgroup = _proc_cgroup_path(pid)
            if (
                cgroup is not None
                and _cgroup_is_within(cgroup, entry.cgroup)
                and self.is_adoptee(pid, cgroup)
            ):
                return True
        return False


_CUSTODY = _Custody()


def custody_active() -> bool:
    """Whether orphan custody is holding adoptees for this run."""
    return _CUSTODY.active


def start_custody() -> bool:
    """Become a subreaper for a boxed CLI run; False when unavailable/inactive."""
    return _CUSTODY.start()


def stop_custody() -> None:
    """End custody: drain adoptees and restore the subreaper flag."""
    _CUSTODY.stop()


def register_step_pending(tag: str, step_cgroup: Path | None) -> None:
    """Register a step cgroup before its leader spawns (reaps nothing yet)."""
    _CUSTODY.register_pending(tag, step_cgroup)


def register_step_leader(tag: str, pid: int) -> None:
    """Register a step's leader pid, opening its cgroup to adoptee reaping."""
    _CUSTODY.register_leader(tag, pid)


def unregister_step(tag: str) -> None:
    """Forget a step's cgroup and leader."""
    _CUSTODY.unregister(tag)


def drain_and_unregister_step(tag: str) -> None:
    """Reap the step's remaining adoptees, then forget the step."""
    _CUSTODY.drain_and_unregister(tag)


def is_adoptee(pid: int, cgroup: str | None = None) -> bool:
    """Whether ``pid`` is positively an adoptee of a registered step."""
    return _CUSTODY.is_adoptee(pid, cgroup)
