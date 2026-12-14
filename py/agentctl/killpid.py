"""Guarded single-PID signalling (#1420 guarded-kill-pid).

The 2026-11-11 outage began when an agent sent SIGTERM to a PID it took for a
stale script's parent; the PID was the host's ``systemd --user`` manager and
every user unit stopped. This module makes the safe kill mechanical: a PID may
be signalled only when its command line and start time still match what the
operator recorded (so a reused PID is refused), and never when it is a thread,
the user manager (the ``user@UID.service`` main process, proved by its exact
program and first argument or by its ``init.scope`` cgroup, because a
``systemctl --user`` query never lists that system unit), the Herdr server, the
main PID of a systemd unit the caller's team does not own, or a process the
caller's team cannot prove it owns. Ownership is an allowlist: the process's
working directory must sit under the caller's team root (the directory holding
the registry, which covers its own slots), or it must be the main PID of a unit
the team's own registry configuration names. Everything else is refused.

State that cannot be proved refuses too (#3051 kill-pid-state-failures): the
registry, the host PID namespace, the relevant configuration, one coherent
process snapshot, the whole unit list and the kill log are proved before any
signal, in that order, and the process is read again after the unit list.
The log is opened, proved and locked before the signal. A unit role can still
change after the list is read: the pidfd proves the same process, not the same
role, so this guard is not atomic.

All system access goes through the :class:`ProcView`, :class:`UnitView` and
:class:`Killer` protocols, so tests replace ``/proc`` and ``systemctl`` with
fixtures and never signal a process they did not spawn. The real killer
re-reads the full process identity and signals through a pidfd pinned
before the recheck where the kernel has them; a numeric signal remains
only where pidfds do not exist at all. The refusal reasons are the same
in both editions.
"""
from __future__ import annotations

import errno
import fcntl
import hashlib
import json
import math
import os
import re
import selectors
import signal
import stat
import subprocess
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol

from agentctl.procstat import parse_process_stat

__all__ = [
    "KillRefused",
    "KillReport",
    "Killer",
    "OwnedContext",
    "ProcessInfo",
    "ProcView",
    "RealKiller",
    "RealProcView",
    "RealUnitView",
    "RegistryConfig",
    "SIGNALS",
    "UnitInfo",
    "UnitView",
    "guarded_kill",
    "load_registry_config",
]

#: Signal names ``kill-pid`` accepts; anything else is a usage error.
SIGNALS: dict[str, int] = {
    "TERM": int(signal.SIGTERM),
    "KILL": int(signal.SIGKILL),
    "INT": int(signal.SIGINT),
    "HUP": int(signal.SIGHUP),
    "QUIT": int(signal.SIGQUIT),
    "USR1": int(signal.SIGUSR1),
    "USR2": int(signal.SIGUSR2),
    "CONT": int(signal.SIGCONT),
}

# Above the kernel's argument limit, so a long prompt in argv is read whole.
_MAX_CMDLINE_BYTES = 8 << 20
_MAX_STAT_BYTES = 8192
_MAX_STATUS_BYTES = 64 << 10
_MAX_CGROUP_BYTES = 64 << 10
_MAX_CONFIG_BYTES = 1 << 20
# Generous for a large host; past it the list refuses, never empties.
_MAX_UNITS = 65_536
_MAX_UNIT_STDOUT_BYTES = 8 * 1024 * 1024
_MAX_UNIT_STDERR_BYTES = 64 * 1024
_UNIT_QUERY_TIMEOUT = 30.0
# The fixed post-kill bound Rust's runner takes, and the grace after the
# query deadline for that cleanup and the supervisor's result.
_UNIT_QUERY_CLEANUP_TIMEOUT = 2.0
_UNIT_QUERY_RESULT_GRACE = 5.0
_MAX_UNIT_QUERY_HEADER_BYTES = 64 << 10
_LOG_NAME = "kill-pid.jsonl"


@dataclass(frozen=True)
class ProcessInfo:
    """One process as the guard needs to see it.

    ``argv`` is the lossy vector that always was, empty arguments dropped:
    the documented expectation and the v2 log digest. The raw digests are
    for the in-process recheck only and are never logged or printed. A
    ``tgid`` of None, as an older test double builds it, is the PID itself.
    """

    pid: int
    argv: tuple[str, ...]
    starttime: int
    cwd: str | None
    cgroup: str
    comm: str
    tgid: int | None = None
    state: str = "S"
    raw_cmdline_sha256: str = ""
    # Exact cwd bytes: two non-UTF-8 siblings can share a lossy spelling.
    cwd_bytes: bytes | None = None
    cwd_unreadable: bool = False
    cgroup_sha256: str = ""
    cgroup_lossy: bool = False
    comm_sha256: str = ""
    executable: str | None = None
    executable_sha256: str = ""
    executable_unreadable: bool = False

    @property
    def cmdline(self) -> str:
        """The argument vector joined the way an operator would record it."""
        return " ".join(self.argv)

    @property
    def leader(self) -> int:
        """The thread-group leader."""
        return self.pid if self.tgid is None else self.tgid


def _cmdline_sha256(argv: tuple[str, ...]) -> str:
    """Full lowercase hex SHA-256 of argv joined by one NUL (#2290).

    No trailing NUL, identical in both editions. The NUL keeps
    ``("a b", "c")`` apart from ``("a", "b c")``, which a space-joined
    digest would collide. This digests the already-lossy decoded argv
    :class:`ProcessInfo` holds, not the raw ``/proc`` bytes, and it
    proves no identity: matching and the pidfd recheck do that.
    """
    return hashlib.sha256("\0".join(argv).encode("utf-8")).hexdigest()


def _bytes_sha256(raw: bytes) -> str:
    return hashlib.sha256(raw).hexdigest()


@dataclass(frozen=True)
class UnitInfo:
    """One systemd user unit and its main PID (0 when it has none)."""

    name: str
    main_pid: int


@dataclass(frozen=True)
class RegistryConfig:
    """The registry facts this guard uses, and no others."""

    owned_units: frozenset[str] = frozenset()
    herdr_unit: str | None = None


@dataclass(frozen=True)
class OwnedContext:
    """What the caller's team owns: its root directory and its unit names."""

    team_root: Path
    owned_units: frozenset[str]
    self_pid: int
    herdr_unit: str | None = None


@dataclass(frozen=True)
class KillReport:
    """A kill that was performed and logged."""

    pid: int
    signal_name: str
    comm: str
    cmdline_sha256: str
    starttime: int
    cwd: str | None
    log_path: Path


class KillRefused(Exception):
    """The guard refused to signal the PID; ``reason`` says why, mechanically."""

    def __init__(self, reason: str, detail: str) -> None:
        super().__init__(f"{reason}: {detail}")
        self.reason = reason
        self.detail = detail


def _plain_u64(text: str) -> int | None:
    """A plain canonical decimal: digits, a leading zero only for zero."""
    if not text or len(text) > 20 or not text.isascii() or not text.isdigit():
        return None
    if len(text) > 1 and text.startswith("0"):
        return None
    value = int(text)
    return value if value < 1 << 64 else None


def _pid_in_range(pid: int) -> bool:
    """A PID the kernel can name, checked before any cast can wrap it."""
    return 1 <= pid <= (1 << 31) - 1


def _thread_refused(pid: int, tgid: int) -> KillRefused:
    return KillRefused(
        "not-a-process",
        f"pid {pid} is a thread of pid {tgid}, not a process; "
        "a signal to it reaches the whole process")


def _dead_refused(pid: int, state: str) -> KillRefused:
    return KillRefused(
        "dead-process",
        f"pid {pid} is dead (state {state}); there is nothing to signal")


class ProcView(Protocol):
    """Read access to one process's identity, replaced by test doubles."""

    def host_pid_namespace(self) -> None:
        """Prove the host PID namespace, or raise ``pid-namespace``."""
        ...

    def process(self, pid: int) -> ProcessInfo | None:
        """One coherent snapshot, None when absent, else a refusal.

        The real view refuses a thread and a dead process by name
        before the command line; a test double may still hand either
        to ``evaluate``, which refuses them the same way.
        """
        ...


class UnitView(Protocol):
    """Read access to the user manager's units, replaced by test doubles."""

    def units(self) -> tuple[UnitInfo, ...]:
        """Every user service, or raise ``units-unproved``."""
        ...


class Killer(Protocol):
    """The one signal send, replaced by test doubles."""

    def send(self, pid: int, signum: int, view: ProcView, expected: ProcessInfo) -> None:
        """Signal `pid`, re-verifying it still is `expected` first."""
        ...


def _read_bounded(path: Path, cap: int) -> bytes:
    """One bounded regular file through a nonblocking descriptor.

    A pipe where a fact belongs refuses by its type instead of hanging
    the guard. The cap is judged on the bytes read, because procfs
    reports no length.
    """
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise OSError(errno.EINVAL, "not a regular file")
        chunks: list[bytes] = []
        total = 0
        while total <= cap:
            chunk = os.read(descriptor, min(64 << 10, cap + 1 - total))
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
        if total > cap:
            raise OSError(errno.EINVAL, f"more than {cap} bytes")
        return b"".join(chunks)
    finally:
        os.close(descriptor)


def _status_values(raw: bytes, key: str) -> list[list[str]]:
    # Only a newline ends a line, and the whitespace is Rust's ASCII
    # set: a vertical tab, which bytes.split would take, is not one.
    prefix = f"{key}:".encode("ascii")
    return [
        [token.decode("utf-8", errors="replace")
         for token in re.split(rb"[ \t\n\f\r]+", line[len(prefix):]) if token]
        for line in raw.split(b"\n")
        if line.startswith(prefix)
    ]


def _status_pid(raw: bytes, key: str) -> int | None:
    values = _status_values(raw, key)
    if len(values) != 1 or len(values[0]) != 1:
        return None
    pid = _plain_u64(values[0][0])
    return pid if pid is not None and _pid_in_range(pid) else None


def _namespace_refused(cause: str) -> KillRefused:
    return KillRefused(
        "pid-namespace",
        f"{cause}; the user manager's main PIDs name host processes, so run "
        "kill-pid on the host or queue the team driver's kill-pid action "
        "with team act",
    )


class RealProcView:
    """The real view, read from a procfs root (``/proc`` unless a fixture root is given)."""

    def __init__(self, root: str = "/proc") -> None:
        self._root = Path(root)

    def host_pid_namespace(self) -> None:
        """Prove the host namespace from ``NSpid``, as the driver reads it."""
        if not sys.platform.startswith("linux"):
            return
        try:
            raw = _read_bounded(self._root / "self" / "status", _MAX_STATUS_BYTES)
        except OSError:
            raise _namespace_refused(
                "this process's PID namespace cannot be read") from None
        values = _status_values(raw, "NSpid")
        tokens = values[0] if len(values) == 1 else []
        pids = [_plain_u64(token) for token in tokens]
        if not tokens or any(pid is None or not _pid_in_range(pid) for pid in pids):
            raise _namespace_refused("this process's PID namespace cannot be proved")
        if len(tokens) != 1:
            raise _namespace_refused("kill-pid runs in a descendant PID namespace")

    def process(self, pid: int) -> ProcessInfo | None:
        """One coherent snapshot at `pid`, or None when it is not there."""
        base = self._root / str(pid)

        def unproved(fact: str, error: OSError) -> KillRefused:
            return KillRefused(
                "process-unproved", f"pid {pid} {fact} cannot be proved: {error}")

        try:
            stat_raw = _read_bounded(base / "stat", _MAX_STAT_BYTES)
        except OSError as error:
            if error.errno in (errno.ENOENT, errno.ESRCH):
                return None
            raise unproved("stat", error) from None
        parsed = parse_process_stat(stat_raw)
        if parsed is None or parsed.pid != pid:
            raise KillRefused(
                "process-unproved",
                f"pid {pid} stat cannot be proved: not its stat record")
        # A thread and a dead process refuse by name here, before the
        # command line and every fact after it, so an unreadable or
        # past-cap command line or a damaged cgroup can never rename
        # them. Stat alone proves a dead process, so damaged status
        # does not rename one either; a dead thread is still a thread,
        # as evaluate has it, when its status proves the leader.
        dead = parsed.state in ("Z", "X", "x")

        def status_unproved(refusal: KillRefused) -> KillRefused:
            return _dead_refused(pid, parsed.state) if dead else refusal

        try:
            status = _read_bounded(base / "status", _MAX_STATUS_BYTES)
        except OSError as error:
            raise status_unproved(unproved("status", error)) from None
        # A thread has its leader's command line and directory, and the
        # unit list names only the leader, so the leader is in the snapshot.
        named, tgid = _status_pid(status, "Pid"), _status_pid(status, "Tgid")
        if named is None or tgid is None:
            raise status_unproved(KillRefused(
                "process-unproved",
                f"pid {pid} status cannot be proved: no plain Pid and Tgid"))
        if named != pid:
            raise status_unproved(KillRefused(
                "process-unproved",
                f"pid {pid} status cannot be proved: it names another pid"))
        if tgid != pid:
            raise _thread_refused(pid, tgid)
        if dead:
            raise _dead_refused(pid, parsed.state)
        try:
            raw_cmdline = _read_bounded(base / "cmdline", _MAX_CMDLINE_BYTES)
        except OSError as error:
            raise KillRefused(
                "cmdline-unproved",
                f"pid {pid} command line cannot be proved: {error}") from None
        argv = tuple(
            item.decode("utf-8", errors="replace")
            for item in raw_cmdline.rstrip(b"\0").split(b"\0")
            if item
        ) if raw_cmdline else ()

        def link(name: str) -> tuple[str | None, bytes | None, bool]:
            try:
                raw = os.readlink(os.fsencode(base / name))
            except FileNotFoundError:
                return None, None, False
            except OSError:
                return None, None, True
            return raw.decode("utf-8", errors="replace"), raw, False

        cwd, cwd_bytes, cwd_unreadable = link("cwd")
        try:
            cgroup_raw = _read_bounded(base / "cgroup", _MAX_CGROUP_BYTES)
        except OSError as error:
            raise unproved("cgroup", error) from None
        executable, executable_bytes, executable_unreadable = link("exe")
        # Exec keeps start ticks, so the facts above can still join two
        # programs in one read; the second stat at least proves no reuse
        # crossed it, and the pinned recheck compares every fact again.
        try:
            again = parse_process_stat(_read_bounded(base / "stat", _MAX_STAT_BYTES))
        except OSError:
            again = None
        if again is None or again.pid != pid or again.starttime != parsed.starttime:
            raise KillRefused("process-unproved", f"pid {pid} changed while it was read")
        comm_raw = b""
        opening, closing = stat_raw.find(b" ("), stat_raw.rfind(b")")
        if 0 <= opening < closing:
            comm_raw = stat_raw[opening + 2:closing]
        comm = comm_raw.decode("utf-8", errors="replace")
        try:
            cgroup = cgroup_raw.decode("utf-8")
            cgroup_lossy = False
        except UnicodeDecodeError:
            cgroup = cgroup_raw.decode("utf-8", errors="replace")
            cgroup_lossy = True
        return ProcessInfo(
            pid=pid, argv=argv, starttime=parsed.starttime, cwd=cwd,
            cgroup=cgroup, comm=comm, tgid=tgid, state=parsed.state,
            raw_cmdline_sha256=_bytes_sha256(raw_cmdline),
            cwd_bytes=cwd_bytes, cwd_unreadable=cwd_unreadable,
            cgroup_sha256=_bytes_sha256(cgroup_raw), cgroup_lossy=cgroup_lossy,
            comm_sha256=_bytes_sha256(comm_raw), executable=executable,
            executable_sha256=(_bytes_sha256(executable_bytes)
                               if executable_bytes is not None else ""),
            executable_unreadable=executable_unreadable)


def _units_unproved(cause: object) -> KillRefused:
    # The cause, never the raw output: a unit list names other teams' units.
    return KillRefused(
        "units-unproved",
        f"the user manager's unit list cannot be proved: {cause}; not signalling")


def _unit_name(value: object) -> bool:
    """A unit name systemctl takes literally, as the restore rule has it."""
    return (
        isinstance(value, str) and bool(value) and len(value) <= 256
        and not value.startswith("-") and "." in value
        and all(glyph.isascii() and (glyph.isalnum() or glyph in "@._-:\\")
                for glyph in value))


def _parse_units(raw: bytes) -> tuple[UnitInfo, ...]:
    """One ``systemctl --user show`` list, strictly (#3051).

    Each block carries one ``Id`` and one ``MainPID``, a plain service
    name and a PID that is 0 or in range, with no duplicate key, unit or
    main process and no garbage line. A well formed extra ``Key=value``
    is ignored for a future ``systemctl``. Nothing is salvaged from a
    list that does not parse whole.
    """
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError:
        raise _units_unproved("systemctl printed output that is not UTF-8") from None
    if not text:
        return ()
    malformed = _units_unproved("systemctl printed a malformed list")
    # No output is a proved empty list; a blank one is not a list. One
    # trailing blank line stands, a leading or repeated one does not.
    if (not text.endswith("\n") or text.startswith("\n") or "\n\n\n" in text
            or any((ord(glyph) < 32 or 127 <= ord(glyph) < 160)
                   and glyph not in "\n\t" for glyph in text)):
        raise malformed
    if text.endswith("\n\n"):
        text = text[:-1]
    # The proved final newline, folded above to one, is no line of its
    # own. Only a newline ends a line below: splitlines would also end
    # one at a Unicode separator Rust keeps in the value.
    text = text[:-1]
    units: list[UnitInfo] = []
    names: set[str] = set()
    mains: set[int] = set()
    for block in text.split("\n\n"):
        if not block:
            raise malformed
        keys: set[str] = set()
        name: str | None = None
        main_pid: int | None = None
        for line in block.split("\n"):
            key, equals, value = line.partition("=")
            if (not equals or not key or not key[0].isascii()
                    or not key[0].isalpha()
                    or not all(glyph.isascii() and glyph.isalnum() for glyph in key)
                    or key in keys):
                raise malformed
            keys.add(key)
            if key == "Id":
                name = value
            elif key == "MainPID":
                main_pid = _plain_u64(value)
                if main_pid is None or not (main_pid == 0 or _pid_in_range(main_pid)):
                    raise malformed
        if (name is None or main_pid is None or not _unit_name(name)
                or not name.endswith(".service") or len(name) <= len(".service")
                or name.startswith(".") or name in names
                or (main_pid != 0 and main_pid in mains)):
            raise malformed
        names.add(name)
        if main_pid:
            mains.add(main_pid)
        units.append(UnitInfo(name=name, main_pid=main_pid))
        if len(units) > _MAX_UNITS:
            raise _units_unproved(f"systemctl listed more than {_MAX_UNITS} services")
    return tuple(units)


def _systemctl_program() -> str:
    """The ``AGENTCTL_SYSTEMCTL`` seam, as tab gardening mirrors it.

    Under a test harness an unset seam refuses by resolving to a path
    that cannot run, so no test can reach a real user manager by
    forgetting the seam.
    """
    seam = os.environ.get("AGENTCTL_SYSTEMCTL")
    if seam:
        return seam
    if "AGENTCTL_TEST_HARNESS" in os.environ:
        return "/nonexistent/agentctl-test-harness-refusal"
    return "systemctl"


class _ChildLost(Exception):
    """The leader was reaped elsewhere: its status and group are unproved."""


class _QueryAbandoned(Exception):
    """The parent closed the lifeline: an interrupt, or the parent died."""


# A supervisor that does not exit within its bound is retained, never
# signalled by number: by then its number alone proves nothing.
_RETAINED_UNIT_SUPERVISORS: list[subprocess.Popen[bytes]] = []


def _require_waitable_child() -> None:
    # Linux only, as Rust's bounded runner is, and inherited SIG_IGN or
    # SA_NOCLDWAIT would let a failed query vanish without a status,
    # which Popen would report as success.
    if (not sys.platform.startswith("linux") or not hasattr(os, "waitid")
            or not hasattr(os, "WNOWAIT")):
        raise _units_unproved("the bounded unit query requires Linux")
    from agentctl.chat import _require_waitable_sigchld_children

    try:
        _require_waitable_sigchld_children("unit query")
    except (OSError, ValueError) as error:
        raise _units_unproved(str(error)) from None


def _child_exited(child: subprocess.Popen[bytes]) -> bool:
    # Without reaping it: in the supervisor, the query's only waiter,
    # the zombie leader keeps its process-group number until the group
    # has been ended, so no kill can reach a reused group.
    try:
        return os.waitid(
            os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None
    except OSError:
        raise _ChildLost from None


def _end_child(
        child: subprocess.Popen[bytes],
        timeout: float = _UNIT_QUERY_CLEANUP_TIMEOUT) -> int:
    """End the pinned group, then reap the leader within one bound.

    A D-state leader or a group kill that does not end it refuses
    naming the uncertain cleanup, as Rust's shutdown does: the wait
    is never unbounded and its expiry is never success.
    """
    group_error: OSError | None = None
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass  # the group is proved gone
    except OSError as error:
        group_error = error
        # The leader is still unreaped, so its number is still its own:
        # end it at least, and name the group cleanup uncertain below.
        try:
            os.kill(child.pid, signal.SIGKILL)
        except OSError:
            pass
    try:
        code = child.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        raise _units_unproved(
            "systemctl did not exit after bounded process-group "
            "termination; process cleanup is uncertain") from None
    if group_error is not None:
        raise _units_unproved(
            f"systemctl process group could not be ended: {group_error}; "
            "process cleanup is uncertain")
    return code


def _run_unit_query_supervised(
        argv: list[str], timeout: float, deadline: float,
        lifeline: int) -> tuple[int, bytes, bytes]:
    """The query itself, in the trusted supervisor and nowhere else.

    This process is single-threaded and the query's only waiter, so
    the leader cannot be reaped elsewhere: live or zombie, it pins
    its process-group number until the group has been ended and only
    then reaped, within the fixed cleanup bound. A check-then-kill in
    the parent could prove no such thing, because another thread
    there can reap the leader between the check and the kill.
    """
    def timed_out() -> KillRefused:
        return _units_unproved(
            f"systemctl did not finish within {timeout:g} seconds")

    os.set_blocking(lifeline, False)
    try:
        os.read(lifeline, 1)
    except BlockingIOError:
        pass
    except OSError:
        raise _QueryAbandoned from None
    else:
        raise _QueryAbandoned
    if time.monotonic() >= deadline:
        raise timed_out()
    try:
        child = subprocess.Popen(
            argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, start_new_session=True)
    except OSError as error:
        raise _units_unproved(f"systemctl could not be run: {error}") from None
    assert child.stdout is not None and child.stderr is not None
    caps = {"stdout": _MAX_UNIT_STDOUT_BYTES, "stderr": _MAX_UNIT_STDERR_BYTES}
    held: dict[str, bytearray] = {"stdout": bytearray(), "stderr": bytearray()}
    open_pipes = {"stdout", "stderr"}
    selector = selectors.DefaultSelector()
    primary: BaseException | None = None
    lost = False
    try:
        selector.register(lifeline, selectors.EVENT_READ, "lifeline")
        for name, pipe in (("stdout", child.stdout), ("stderr", child.stderr)):
            os.set_blocking(pipe.fileno(), False)
            selector.register(pipe, selectors.EVENT_READ, name)
        while True:
            if not open_pipes and _child_exited(child):
                break
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise timed_out()
            for key, _mask in selector.select(min(remaining, 0.05)):
                name = str(key.data)
                if name == "lifeline":
                    raise _QueryAbandoned
                try:
                    chunk = os.read(
                        key.fd, min(64 << 10, caps[name] + 1 - len(held[name])))
                except BlockingIOError:
                    continue
                if not chunk:
                    selector.unregister(key.fileobj)
                    open_pipes.discard(name)
                    continue
                held[name].extend(chunk)
                if len(held[name]) > caps[name]:
                    raise _units_unproved(f"systemctl {name} exceeds its output cap")
    except _ChildLost:
        # Never end a group whose number is no longer pinned. The
        # supervisor is the only waiter, so this is a kernel refusal
        # to observe the leader, not a competing reaper.
        lost = True
        primary = _units_unproved("systemctl was reaped elsewhere")
    except OSError as error:
        primary = _units_unproved(f"systemctl output could not be read: {error}")
    except BaseException as error:
        primary = error
    # Every other path: a valid answer, a deadline, a cap, a setup or
    # read error and an abandoned lifeline all end the pinned group
    # within the cleanup bound, and the leader is reaped only there.
    code: int | None = None
    cleanup: KillRefused | None = None
    if not lost:
        try:
            code = _end_child(child)
        except KillRefused as error:
            cleanup = error
    selector.close()
    child.stdout.close()
    child.stderr.close()
    if primary is not None:
        if cleanup is not None and isinstance(primary, KillRefused):
            raise KillRefused(
                primary.reason,
                f"{primary.detail}; process cleanup is uncertain")
        raise primary
    if cleanup is not None:
        raise cleanup
    assert code is not None
    return code, bytes(held["stdout"]), bytes(held["stderr"])


def _unit_query_frame(
        code: int | None, error: str | None, stdout: bytes, stderr: bytes) -> bytes:
    header = json.dumps(
        {"error": error, "returncode": code, "stderr": len(stderr),
         "stdout": len(stdout), "version": 1},
        sort_keys=True).encode("utf-8")
    return header + b"\n" + stdout + stderr


def _supervise_unit_query(
        argv: list[str], timeout: float, deadline: float,
        lifeline: int) -> bytes | None:
    """One framed result for the parent, or None when it abandoned us."""
    try:
        code, stdout, stderr = _run_unit_query_supervised(
            argv, timeout, deadline, lifeline)
    except _QueryAbandoned:
        return None
    except KillRefused as error:
        return _unit_query_frame(None, error.detail, b"", b"")
    except BaseException as error:
        return _unit_query_frame(
            None,
            _units_unproved(
                f"unit query supervisor failed: {type(error).__name__}").detail,
            b"", b"")
    return _unit_query_frame(code, None, stdout, stderr)


def _read_unit_query_result(descriptor: int, deadline: float) -> bytes:
    cap = (_MAX_UNIT_QUERY_HEADER_BYTES + 1 + _MAX_UNIT_STDOUT_BYTES
           + _MAX_UNIT_STDERR_BYTES)
    os.set_blocking(descriptor, False)
    selector = selectors.DefaultSelector()
    chunks: list[bytes] = []
    total = 0
    try:
        selector.register(descriptor, selectors.EVENT_READ)
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise _units_unproved(
                    "unit query supervisor did not finish within its bound; "
                    "process cleanup is uncertain")
            if not selector.select(remaining):
                continue
            try:
                chunk = os.read(descriptor, min(64 << 10, cap + 1 - total))
            except BlockingIOError:
                continue
            except OSError as error:
                raise _units_unproved(
                    f"unit query supervisor result could not be read: {error}"
                ) from None
            if not chunk:
                return b"".join(chunks)
            chunks.append(chunk)
            total += len(chunk)
            if total > cap:
                raise _units_unproved(
                    "unit query supervisor printed past its result cap")
    finally:
        selector.close()


def _parse_unit_query_result(raw: bytes) -> tuple[int, bytes, bytes]:
    malformed = _units_unproved("unit query supervisor printed a malformed result")
    header, separator, body = raw.partition(b"\n")
    if not separator or len(header) > _MAX_UNIT_QUERY_HEADER_BYTES:
        raise malformed
    try:
        document: object = json.loads(
            header.decode("utf-8"), object_pairs_hook=_unique_object)
    except (ValueError, RecursionError):
        raise malformed from None
    if (not isinstance(document, dict)
            or set(document) != {"error", "returncode", "stderr", "stdout", "version"}):
        raise malformed
    error, code = document["error"], document["returncode"]
    stdout_len, stderr_len = document["stdout"], document["stderr"]
    if (not isinstance(document["version"], int)
            or isinstance(document["version"], bool)
            or document["version"] != 1
            or not isinstance(stdout_len, int) or isinstance(stdout_len, bool)
            or not isinstance(stderr_len, int) or isinstance(stderr_len, bool)
            or not 0 <= stdout_len <= _MAX_UNIT_STDOUT_BYTES
            or not 0 <= stderr_len <= _MAX_UNIT_STDERR_BYTES
            or len(body) != stdout_len + stderr_len):
        raise malformed
    if error is not None:
        if not isinstance(error, str) or not error or code is not None or body:
            raise malformed
        raise KillRefused("units-unproved", error)
    if not isinstance(code, int) or isinstance(code, bool) or not -64 <= code <= 255:
        raise malformed
    return code, body[:stdout_len], body[stdout_len:]


def _wait_unit_supervisor(supervisor: subprocess.Popen[bytes], timeout: float) -> bool:
    try:
        supervisor.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        _RETAINED_UNIT_SUPERVISORS.append(supervisor)
        return False
    return True


def _run_unit_query(argv: list[str], timeout: float) -> tuple[int, bytes, bytes]:
    """One deadline, both pipes drained in it, under a pinned supervisor.

    A hung manager, a descendant holding a pipe and output past a cap
    all refuse inside the bound, where a plain capture hung for as long
    as they liked or held the whole spew. The query runs in the trusted
    ``_unit_query_supervisor``, its only waiter, so a competing reaper
    in this process cannot release the leader's group number while a
    descendant holds a pipe; the group ends on every path, a valid
    answer with a descendant that closed both pipes included, and the
    leader is reaped only within the fixed cleanup bound after it. An
    interrupt or a dead parent closes the lifeline, and the supervisor
    ends the group it alone can reap. Nothing here signals a number.
    """
    _require_waitable_child()
    if not math.isfinite(timeout) or not sys.executable:
        raise _units_unproved("the bounded unit query cannot be run here")
    deadline = time.monotonic() + timeout
    try:
        lifeline_read, lifeline_write = os.pipe2(os.O_CLOEXEC)
    except OSError as error:
        raise _units_unproved(
            f"unit query supervisor could not be run: {error}") from None
    supervisor: subprocess.Popen[bytes] | None = None
    try:
        try:
            supervisor = subprocess.Popen(
                [sys.executable,
                 str(Path(__file__).with_name("_unit_query_supervisor.py")),
                 str(deadline), str(timeout), str(lifeline_read), *argv],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, start_new_session=True,
                pass_fds=(lifeline_read,))
        except OSError as error:
            raise _units_unproved(
                f"unit query supervisor could not be run: {error}") from None
        os.close(lifeline_read)
        lifeline_read = -1
        assert supervisor.stdout is not None
        raw = _read_unit_query_result(
            supervisor.stdout.fileno(), deadline + _UNIT_QUERY_RESULT_GRACE)
    except BaseException:
        if lifeline_write >= 0:
            os.close(lifeline_write)
            lifeline_write = -1
        if supervisor is not None:
            if supervisor.stdout is not None:
                supervisor.stdout.close()
            _wait_unit_supervisor(
                supervisor, _UNIT_QUERY_CLEANUP_TIMEOUT + 2.0)
        raise
    finally:
        if lifeline_read >= 0:
            os.close(lifeline_read)
        if lifeline_write >= 0:
            os.close(lifeline_write)
    assert supervisor is not None and supervisor.stdout is not None
    supervisor.stdout.close()
    if not _wait_unit_supervisor(supervisor, _UNIT_QUERY_CLEANUP_TIMEOUT):
        raise _units_unproved(
            "unit query supervisor did not exit within its bound; "
            "process cleanup is uncertain")
    return _parse_unit_query_result(raw)


class RealUnitView:
    """The real view: ``systemctl --user show`` for every loaded service."""

    def __init__(self, systemctl: str | None = None,
                 timeout: float = _UNIT_QUERY_TIMEOUT) -> None:
        self._systemctl = _systemctl_program() if systemctl is None else systemctl
        self._timeout = timeout

    def units(self) -> tuple[UnitInfo, ...]:
        """Every loaded user service, or a refusal; never an empty failure."""
        code, stdout, _stderr = _run_unit_query(
            [self._systemctl, "--user", "show", "--all",
             "--property=Id,MainPID", "--type=service"], self._timeout)
        if code != 0:
            raise _units_unproved(
                f"systemctl exited with {code if code > 0 else 'a signal'}")
        return _parse_units(stdout)


def _same_identity(left: ProcessInfo, right: ProcessInfo) -> bool:
    """The same process, fact for fact, state aside.

    Leader, start, raw and lossy command line, directory, cgroup, comm
    and executable, with an unreadable fact never equal to an absent one.
    """
    return (
        left.pid == right.pid and left.leader == right.leader
        and left.starttime == right.starttime and left.argv == right.argv
        and left.raw_cmdline_sha256 == right.raw_cmdline_sha256
        and left.cwd == right.cwd and left.cwd_bytes == right.cwd_bytes
        and left.cwd_unreadable == right.cwd_unreadable
        and left.cgroup == right.cgroup
        and left.cgroup_sha256 == right.cgroup_sha256
        and left.cgroup_lossy == right.cgroup_lossy and left.comm == right.comm
        and left.comm_sha256 == right.comm_sha256
        and left.executable == right.executable
        and left.executable_sha256 == right.executable_sha256
        and left.executable_unreadable == right.executable_unreadable)


def _recheck(view: ProcView, pid: int, expected: ProcessInfo) -> None:
    try:
        now = view.process(pid)
    except KillRefused:
        now = None
    if now is None or not _same_identity(now, expected):
        raise KillRefused(
            "changed-before-signal",
            f"pid {pid} changed, or could not be proved again, between the "
            "check and the signal; not signalling")


class RealKiller:
    """Signal through a pidfd pinned before the identity recheck."""

    def _numeric(self, pid: int, signum: int, view: ProcView,
                 expected: ProcessInfo) -> None:
        # Only where pidfds do not exist at all. The number can still be
        # reused after the recheck, which is why Linux never takes this
        # path for a refused descriptor.
        _recheck(view, pid, expected)
        try:
            os.kill(pid, signum)
        except OSError as error:
            raise KillRefused(
                "signal-failed", f"signal to pid {pid} failed: {error}") from None

    def send(self, pid: int, signum: int, view: ProcView, expected: ProcessInfo) -> None:
        """Signal `pid` through its pinned pidfd, or refuse."""
        if not _pid_in_range(pid):
            raise KillRefused("protected-pid", f"pid {pid} is never a kill-pid target")
        if not (hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal")):
            self._numeric(pid, signum, view, expected)
            return
        try:
            descriptor = os.pidfd_open(pid, 0)
        except OSError as error:
            if error.errno == errno.ENOSYS:
                self._numeric(pid, signum, view, expected)
                return
            # A thread, a gone process, no descriptor room and a kernel
            # refusal all land here. None is a reason to signal the bare
            # number, which reaches a thread's whole process.
            raise KillRefused(
                "signal-failed",
                f"signal to pid {pid} failed: pidfd_open refused: {error}") from None
        try:
            _recheck(view, pid, expected)
            try:
                signal.pidfd_send_signal(descriptor, signum)
            except OSError as error:
                raise KillRefused(
                    "signal-failed",
                    f"signal to pid {pid} failed: pidfd signal refused: {error}") from None
        finally:
            os.close(descriptor)


def _config_unproved(path: Path, cause: object) -> KillRefused:
    return KillRefused(
        "config-unproved",
        f"the registry configuration {path} cannot be proved: {cause}; not signalling")


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    document: dict[str, object] = {}
    for key, value in pairs:
        if key in document:
            raise ValueError(f"duplicate JSON object key {key[:80]!r}")
        document[key] = value
    return document


def _read_config(path: Path) -> dict[str, object] | None:
    """One configuration file: absence alone is empty.

    A present file is a regular file under the cap, read whole through a
    nonblocking descriptor, with duplicate keys refused at every depth
    and a length that changed while it was read refused.
    """
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
    except FileNotFoundError:
        # A dangling link is present damage, not absence.
        try:
            os.lstat(path)
        except FileNotFoundError:
            return None
        except OSError as error:
            raise _config_unproved(path, error) from None
        raise _config_unproved(path, "a link to a missing file") from None
    except OSError as error:
        raise _config_unproved(path, error) from None
    try:
        info = os.fstat(descriptor)
        if not stat.S_ISREG(info.st_mode):
            raise _config_unproved(path, "not a regular file")
        if info.st_size > _MAX_CONFIG_BYTES:
            raise _config_unproved(path, f"more than {_MAX_CONFIG_BYTES} bytes")
        chunks: list[bytes] = []
        while sum(map(len, chunks)) <= _MAX_CONFIG_BYTES:
            chunk = os.read(descriptor, 64 << 10)
            if not chunk:
                break
            chunks.append(chunk)
    except OSError as error:
        raise _config_unproved(path, error) from None
    finally:
        os.close(descriptor)
    raw = b"".join(chunks)
    if len(raw) != info.st_size:
        raise _config_unproved(path, "it changed while it was read")

    def constant(value: str) -> object:
        raise ValueError(f"non-standard JSON constant {value!r}")

    try:
        document: object = json.loads(
            raw.decode("utf-8"), object_pairs_hook=_unique_object,
            parse_constant=constant)
    except (ValueError, RecursionError) as error:
        raise _config_unproved(path, error) from None
    if not isinstance(document, dict):
        raise _config_unproved(path, "not a JSON object")
    return document


def _config_schema(document: dict[str, object], path: Path, schema: str) -> None:
    if document.get("schema") != schema:
        raise _config_unproved(path, f"schema must be {schema}")


def _config_units(document: dict[str, object], path: Path, key: str) -> list[str]:
    if key not in document:
        return []
    items = document[key]
    if not isinstance(items, list):
        raise _config_unproved(path, f"{key} is not a list")
    units: list[str] = []
    for item in items:
        if not isinstance(item, str) or not _unit_name(item):
            raise _config_unproved(
                path, f"{key} names a unit that is not a plain systemd unit name")
        units.append(item)
    return units


def _config_herdr_unit(
        document: dict[str, object], path: Path) -> tuple[bool, str | None]:
    """Presence and value, because the watch loader refuses both files."""
    if "herdr_unit" not in document:
        return False, None
    value = document["herdr_unit"]
    if value is None:
        return True, None
    if not isinstance(value, str) or not _unit_name(value):
        raise _config_unproved(path, "herdr_unit is not a plain systemd unit name")
    return True, value


def load_registry_config(registry: Path) -> RegistryConfig:
    """The registry facts this guard uses (#3051), proved or refused.

    Only those facts: ``restore.json`` schema, ``early_units``, ``units``
    and ``herdr_unit``; ``watch.json`` schema and ``herdr_unit``, with
    that key in both files refused as the watch loader does. A typo
    elsewhere, a stray ``bridges`` key, a unit list in ``watch.json`` and
    a future key neither grant ownership nor block an emergency kill.
    Timers, scheduled services and scopes stay foreign.
    """
    restore_path, watch_path = registry / "restore.json", registry / "watch.json"
    owned: set[str] = set()
    restore_herdr: tuple[bool, str | None] = (False, None)
    document = _read_config(restore_path)
    if document is not None:
        _config_schema(document, restore_path, "agentctl-restore/v1")
        for key in ("early_units", "units"):
            owned.update(_config_units(document, restore_path, key))
        restore_herdr = _config_herdr_unit(document, restore_path)
    watch_herdr: tuple[bool, str | None] = (False, None)
    document = _read_config(watch_path)
    if document is not None:
        _config_schema(document, watch_path, "agentctl-watch/v1")
        watch_herdr = _config_herdr_unit(document, watch_path)
    if restore_herdr[0] and watch_herdr[0]:
        raise _config_unproved(
            watch_path,
            f"herdr_unit is set in both {watch_path} and {restore_path}; "
            "keep it in one file")
    return RegistryConfig(
        owned_units=frozenset(owned),
        herdr_unit=restore_herdr[1] if restore_herdr[0] else watch_herdr[1])


def _program_base(argv: tuple[str, ...]) -> str:
    return argv[0].rsplit("/", 1)[-1] if argv else ""


def _is_user_manager(process: ProcessInfo) -> bool:
    """Exact program and first argument, or its ``init.scope`` cgroup.

    A search for its words is not the manager, and a renamed manager is
    still in ``user@UID.service/init.scope``, for any uid. The cgroup
    alone never proves a unit's main process, and is not used for one.
    """
    if (_program_base(process.argv) == "systemd" and len(process.argv) > 1
            and process.argv[1] == "--user"):
        return True
    # Only a newline ends a cgroup line, in both editions.
    for line in process.cgroup.split("\n"):
        path = line.split(":", 2)[2] if line.count(":") >= 2 else line
        parts = [part for part in path.split("/") if part]
        for first, second in zip(parts, parts[1:], strict=False):
            if (second == "init.scope" and first.startswith("user@")
                    and first.endswith(".service")
                    and first[5:-8].isascii() and first[5:-8].isdigit()):
                return True
    return False


def _is_herdr_server(process: ProcessInfo) -> bool:
    return (_program_base(process.argv) == "herdr" and len(process.argv) > 1
            and process.argv[1] == "server")


def _effective_cwd(cwd: bytes) -> bytes | None:
    """The directory a kernel cwd names, under the #2342 deleted rule.

    Adopted here deliberately for ownership: one exact `` (deleted)``
    suffix is stripped only when ``lstat`` proves the suffixed path not
    found, so a real sibling literally named that way is still itself.
    Every other error is unproved, never the literal path: a parent
    recreated as a file would otherwise hide a nested marker.
    """
    suffix = b" (deleted)"
    if not cwd.endswith(suffix) or len(cwd) <= len(suffix):
        return cwd
    try:
        os.lstat(cwd)
    except FileNotFoundError:
        return cwd[:-len(suffix)]
    except OSError:
        return None
    return cwd


def _marker_starts(parts: list[bytes]) -> list[int]:
    return [
        index for index, part in enumerate(parts)
        if part == b".agentctl"
        or (part == b"worktrees" and index + 1 < len(parts)
            and parts[index + 1] == b"slots")]


def _directory_of(raw: bytes, team_root: Path) -> str:
    """``owned``, ``other``, ``outside`` or ``unproved``, as exact bytes.

    A marker under the root is this team's only when it starts at the
    root; a deeper one is a nested team. A marker above the root is the
    ground this team stands on. An unmarked nested team and a mount
    namespace's path strings stay residuals.
    """
    root = os.fsencode(team_root)
    cwd = _effective_cwd(raw)
    if cwd is None:
        return "unproved"
    parts = [part for part in cwd.split(b"/") if part]
    if cwd == root or cwd.startswith(root + b"/"):
        root_parts = len([part for part in root.split(b"/") if part])
        return "other" if any(start > root_parts for start in _marker_starts(parts)) else "owned"
    return "other" if _marker_starts(parts) else "outside"


def evaluate(
    process: ProcessInfo | None,
    *,
    pid: int,
    expect_cmdline: str,
    expect_start: int,
    units: tuple[UnitInfo, ...],
    context: OwnedContext,
) -> ProcessInfo:
    """Check one snapshot against every refusal; return it when it may be killed."""
    if process is None:
        raise KillRefused("no-such-process", f"no readable process with pid {pid}")
    if pid <= 1 or not _pid_in_range(pid) or pid == context.self_pid:
        raise KillRefused("protected-pid", f"pid {pid} is never a kill-pid target")
    if process.leader != pid:
        raise _thread_refused(pid, process.leader)
    if process.state in ("Z", "X", "x"):
        raise _dead_refused(pid, process.state)
    if expect_cmdline not in process.cmdline:
        # #2290: pid and comm only; neither command line is echoed.
        named = f"pid {pid} ({process.comm})" if process.comm else f"pid {pid}"
        raise KillRefused(
            "cmdline-mismatch",
            f"{named} does not contain the expected command-line text")
    if process.starttime != expect_start:
        raise KillRefused(
            "starttime-mismatch",
            f"pid {pid} started at tick {process.starttime}, not {expect_start}; "
            "the PID was probably reused")
    if _is_user_manager(process):
        raise KillRefused(
            "user-manager",
            f"pid {pid} is the systemd --user manager; signalling it stops every user unit")
    # A hand-started renamed Herdr outside a configured unit stays a named
    # residual; the configured unit catches one however it is also listed.
    herdr_main = context.herdr_unit is not None and any(
        unit.main_pid == pid and unit.name == context.herdr_unit for unit in units)
    if _is_herdr_server(process) or herdr_main:
        raise KillRefused(
            "herdr-server",
            f"pid {pid} is the Herdr server; signalling it drops every agent's terminal")
    # Only a main process is protected this way: a child in a foreign
    # service cgroup is judged by its directory.
    for unit in units:
        if unit.main_pid == pid and unit.name not in context.owned_units:
            raise KillRefused(
                "foreign-unit-main-pid",
                f"pid {pid} is the main process of unit {unit.name}, "
                "which this team does not own")
    if any(unit.main_pid == pid for unit in units):
        return process  # a unit this team names is its own wherever it works
    if process.cwd_unreadable:
        raise KillRefused(
            "process-unproved",
            f"pid {pid} working directory cannot be read, so its team cannot be proved")
    if process.cwd is not None:
        where = _directory_of(
            process.cwd_bytes if process.cwd_bytes is not None
            else os.fsencode(process.cwd), context.team_root)
        if where == "owned":
            return process
        if where == "unproved":
            raise KillRefused(
                "process-unproved",
                f"pid {pid} working directory cannot be proved, "
                "so its team cannot be proved")
        if where == "other":
            raise KillRefused(
                "other-team",
                f"pid {pid} works in {process.cwd}, which belongs to another "
                "team's registry or slots")
    raise KillRefused(
        "not-owned",
        f"pid {pid} works in {process.cwd!r}, outside this team's root "
        f"{context.team_root}; kill-pid only signals processes the caller's "
        "team can prove it owns")


def _prove_registry(registry: Path) -> tuple[Path, Path]:
    """One canonical existing directory and its root; ``/`` never a root.

    That one path serves root, configuration and log. A home directory
    root may be what the operator means and stands, and no private
    registry is required.
    """
    def unproved(cause: object) -> KillRefused:
        return KillRefused(
            "registry-unproved",
            f"the registry {registry} cannot be proved: {cause}; not signalling")

    try:
        canonical = registry.resolve(strict=True)
    except (OSError, RuntimeError) as error:
        raise unproved(error) from None
    if not canonical.is_dir():
        raise unproved("not an existing directory")
    if canonical == Path("/") or canonical.parent == Path("/"):
        raise unproved("its team root would be /")
    return canonical, canonical.parent


@dataclass
class _PreparedLog:
    descriptor: int
    directory: int
    path: Path
    torn: bool

    def close(self) -> None:
        os.close(self.descriptor)
        os.close(self.directory)


def _prepare_log(registry: Path) -> _PreparedLog:
    """Open, prove and lock the log before the signal (#3051).

    Read-and-append with no follow and no block, a regular file with its
    one link, created ``0600`` and an existing file tightened through
    the descriptor, under an exclusive lock. The directory is opened
    too, so its sync is proved possible first. A torn last line is ended
    by the prepared line itself, so a late refusal writes nothing.
    """
    path = registry / _LOG_NAME

    def unproved(cause: object) -> KillRefused:
        return KillRefused(
            "log-unproved",
            f"the kill log {path} cannot be proved before the signal: "
            f"{cause}; not signalling")

    try:
        directory = os.open(registry, os.O_RDONLY | os.O_CLOEXEC | os.O_DIRECTORY)
    except OSError as error:
        raise unproved(error) from None
    try:
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW
            | os.O_NONBLOCK | os.O_CLOEXEC,
            0o600)
    except OSError as error:
        os.close(directory)
        raise unproved(error) from None
    try:
        def proved() -> os.stat_result:
            info = os.fstat(descriptor)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise unproved("not a regular file with its one link")
            return info

        proved()
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        info = proved()
        os.fchmod(descriptor, 0o600)
        torn = bool(info.st_size) and os.pread(descriptor, 1, info.st_size - 1) != b"\n"
    except KillRefused:
        os.close(descriptor)
        os.close(directory)
        raise
    except OSError as error:
        os.close(descriptor)
        os.close(directory)
        raise unproved(error) from None
    return _PreparedLog(descriptor, directory, path, torn)


def _write_all(descriptor: int, raw: bytes,
               write: Callable[[int, bytes], int] = os.write) -> None:
    """One prepared line, in full however short each write is."""
    while raw:
        count = write(descriptor, raw)
        if count <= 0:
            raise OSError(errno.EIO, "a log write made no progress")
        raw = raw[count:]


def guarded_kill(
    *,
    pid: int,
    expect_cmdline: str,
    expect_start: int,
    signal_name: str,
    registry: Path,
    proc: ProcView,
    unit_view: UnitView,
    killer: Killer,
    self_pid: int | None = None,
    now: float | None = None,
) -> KillReport:
    """Guard, signal and log one PID, or raise :class:`KillRefused`.

    A failure after the signal keeps reason ``log-failed`` and says the
    signal was sent; every earlier refusal sent nothing.
    """
    if signal_name not in SIGNALS:
        raise KillRefused(
            "bad-signal", f"unknown signal {signal_name!r}; use one of {sorted(SIGNALS)}")
    if not expect_cmdline:
        raise KillRefused("bad-expectation", "--expect-cmdline must not be empty")
    own = os.getpid() if self_pid is None else self_pid
    if pid <= 1 or not _pid_in_range(pid) or pid == own:
        raise KillRefused("protected-pid", f"pid {pid} is never a kill-pid target")
    registry, team_root = _prove_registry(registry)
    proc.host_pid_namespace()
    config = load_registry_config(registry)
    context = OwnedContext(
        team_root=team_root, owned_units=config.owned_units,
        self_pid=own, herdr_unit=config.herdr_unit)
    # The process, then the unit list, then the process again, and the
    # second snapshot judged. A role can still move after the list.
    if proc.process(pid) is None:
        raise KillRefused("no-such-process", f"no readable process with pid {pid}")
    units = unit_view.units()
    checked = evaluate(
        proc.process(pid), pid=pid, expect_cmdline=expect_cmdline,
        expect_start=expect_start, units=units, context=context)
    log = _prepare_log(registry)
    try:
        digest = _cmdline_sha256(checked.argv)
        # v2 (#2290), fields standing (#3051): raw bytes are for the
        # recheck only, never the log.
        record = {
            "schema": "agentctl-kill-pid/v2",
            "time": time.time() if now is None else now,
            "pid": pid,
            "signal": signal_name,
            "comm": checked.comm,
            "cmdline_sha256": digest,
            "starttime": checked.starttime,
            "cwd": checked.cwd,
            "actor": os.environ.get("AGENTCTL_AGENT") or "unknown",
        }
        prepared = (("\n" if log.torn else "")
                    + json.dumps(record, sort_keys=True) + "\n").encode("utf-8")
        killer.send(pid, SIGNALS[signal_name], proc, checked)
        try:
            _write_all(log.descriptor, prepared)
            os.fsync(log.descriptor)
            os.fsync(log.directory)
        except OSError as error:
            raise KillRefused(
                "log-failed",
                f"the signal was sent to pid {pid}, but the kill log {log.path} "
                f"could not be written or synced: {error}") from None
        return KillReport(
            pid=pid, signal_name=signal_name, comm=checked.comm,
            cmdline_sha256=digest, starttime=checked.starttime,
            cwd=checked.cwd, log_path=log.path)
    finally:
        log.close()


def run_kill_pid(
    *,
    pid: int,
    expect_cmdline: str,
    expect_start: int,
    signal_name: str,
    registry: Path,
) -> KillReport:
    """The CLI entry: real /proc, real systemctl, real (pidfd) signal."""
    return guarded_kill(
        pid=pid, expect_cmdline=expect_cmdline, expect_start=expect_start,
        signal_name=signal_name, registry=registry,
        proc=RealProcView(), unit_view=RealUnitView(), killer=RealKiller(),
    )
