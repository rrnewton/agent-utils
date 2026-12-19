"""Supervised children for the steps of a unit-proof teardown that can block (#2392 seat B6).

The owner's requirement is prompt and DETERMINISTIC completion: the command
returns within its bound whatever the kernel does. A read of cgroupfs or
procfs, a mount-table read, ``umount`` or ``btrfs subvolume delete`` can
block in the kernel (a task in uninterruptible sleep, a mount operation
holding the namespace lock), and a blocked call cannot be interrupted from
the same process. So while a :func:`scope` is active, each such step runs in
a CHILD process. Creating the child (fork/exec) is the one synchronous step;
every wait after it -- feeding the child its input, reading its output,
waiting for its exit -- goes through ``poll()`` against a monotonic deadline:

- the child's first output line is its own pid, start time (clock ticks
  since boot) and boot id, so the parent never reads ``/proc`` about it;
- at the deadline the parent sends SIGTERM to the child's process group
  (``sudo`` relays it to its command), then SIGKILL, then waits a fixed
  grace with ``waitpid(WNOHANG)`` only; a child still not reaped (it is in
  uninterruptible sleep and cannot act on SIGKILL until its call returns)
  is ABANDONED: its pipes are closed, nothing more is read about it, and it
  is reported by pid and start time. It is reaped by init or the user's
  subreaper after this command exits;
- a privileged command (``exec`` children: ``sudo -n umount``, ``btrfs``)
  that times out is always treated as abandoned, even when ``sudo`` itself
  was reaped, because the root command can outlive it;
- after an abandonment the scope is TAINTED: every later supervised call
  in it refuses at once (:class:`Tainted`) without spawning, so no further
  mount or mount-table call follows a helper that may hold the mount
  namespace's lock;
- results are framed ("len N") and bounded apart from the framing; a result
  over its bound or cut short is :class:`SupervisedIncomplete`, never a
  shorter result;
- a MUTATING helper (:data:`MUTATING_OPERATIONS`, the cgroup kill included)
  is recorded by the transaction's :data:`LAUNCH_RECORDER` before it is
  spawned (or not spawned: :class:`NotRecorded`), with a random launch token
  that its bootstrap also carries in its own argv. The bootstrap reports its
  identity and then WAITS: it execs its privileged command (or runs its
  function) only after the parent has journaled that identity (pid and start,
  which exec keeps) into the same entry and sent it the go byte (or its
  payload). If the parent dies first, the bootstrap reads EOF and exits
  without running anything (#2392 seat R1). So after any crash a helper is
  recorded, and every helper that could have run is bound to one durable
  identity; recovery checks that identity, the token and the worker's
  command line (:func:`helpers_alive`).

The bound is a bound on when the COMMAND returns, not on how long an
abandoned child lives. What the parent still does itself is named in the
user guide: control-directory file I/O and the preflight every remove runs.

Outside a scope nothing here changes behaviour: :func:`read_self_mountinfo`
reads directly and callers keep their own subprocess calls.
"""

from __future__ import annotations

import contextlib
import contextvars
import dataclasses
import errno
import json
import os
import secrets
import select
import signal
import stat
import subprocess
import sys
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from pathlib import Path
from typing import Protocol

#: Wait after SIGKILL for the child to be reaped before it is abandoned.
GRACE_SECONDS = 2.0
#: Wait after SIGTERM before SIGKILL (sudo relays SIGTERM to its command).
TERM_SECONDS = 0.5
#: Payload bound per result (the framing header is accounted separately). A
#: result over it, or a short frame, is SupervisedIncomplete: never truncated.
OUTPUT_LIMIT = 64 * 1024 * 1024
#: Room for the identity line and the "len N" frame header.
_FRAME_ALLOWANCE = 1024
#: stderr kept for messages only (never evidence).
_STDERR_LIMIT = 64 * 1024
#: Bound on one supervised mount-table read.
MOUNTINFO_SECONDS = 10.0
#: Bound on one check of whether abandoned helpers still run.
CHECK_SECONDS = 10.0

#: Every operation name a supervised helper can carry: the ONE vocabulary the
#: finish journal's x.removal_policy.abandoned validator also uses (#2392 N2).
#: Privileged exec helpers (worktreesimage._supervised_operation) ...
EXEC_OPERATIONS = frozenset({"unmount", "mount", "delete", "qgroup", "helper"})
#: ... and supervised functions (call ops; "sleep", "stall" and "bytes" exist
#: for the supervisor's own tests).
CALL_OPERATIONS = frozenset(
    {"kill", "mountinfo", "alive", "du", "inventory", "sleep", "stall", "bytes"}
)
OPERATIONS = EXEC_OPERATIONS | CALL_OPERATIONS
#: Helpers that can change state, the cgroup kill included (#2392 seat R2).
#: Each is recorded durably BEFORE it is spawned (state "launched"), bound to
#: its bootstrap's identity before it may act, and dropped only once it is
#: known to have ended; so a helper is either recorded or never ran.
MUTATING_OPERATIONS = frozenset({"unmount", "mount", "delete", "helper", "kill"})
#: Helpers that only read; one left running after its parent can change
#: nothing, so it only taints the scope. With MUTATING_OPERATIONS this is
#: an exact partition of OPERATIONS (a test checks it).
READ_ONLY_OPERATIONS = frozenset(
    {"qgroup", "mountinfo", "alive", "du", "inventory", "sleep", "stall", "bytes"}
)
#: The mount tables a supervised child may read: this process's own, and
#: pid 1's, which is the host namespace's (#3187).  Nothing else, so the
#: op can't become a general file read in a child.
MOUNTINFO_PATHS = ("/proc/self/mountinfo", "/proc/1/mountinfo")
#: How a bootstrap's argv carries its launch token (one element).
LAUNCH_PREFIX = "--launch="
#: The byte a mutating exec bootstrap waits for before it execs.
GO = b"g"

_PACKAGE_PARENT = str(Path(__file__).resolve().parent.parent)
_BOOT = (
    "import sys; sys.path.insert(0, sys.argv[1]); "
    "from wrkslots import supervise; supervise._child_main(sys.argv[2:])"
)


@dataclasses.dataclass(frozen=True)
class Identity:
    """A child's own report of who it is (first output line)."""

    pid: int
    start: int  # clock ticks since boot; 0 when the child never reported
    boot_id: str


@dataclasses.dataclass(frozen=True)
class AbandonedHelper:
    """One abandoned child, as x.removal_policy.abandoned records it."""

    op: str
    pid: int
    start: int
    boot_id: str
    at: str
    result: str  # the named result of the step it belonged to

    def record(self) -> dict[str, object]:
        """The x.removal_policy.abandoned entry for this helper."""

        return {"op": self.op, "pid": self.pid, "start": self.start,
                "boot_id": self.boot_id, "at": self.at}

    def describe(self) -> str:
        """``op:pid``, as result lines name it (``abandoned=op:pid``)."""

        return f"{self.op}:{self.pid}"


class SupervisedFailure(Exception):
    """Base of every supervisor outcome that is not the step's own result.

    Deliberately not an OSError: no caller's ``except OSError`` may read a
    timed-out or incomplete step as "unreadable" and carry on; it propagates
    to the teardown's own handler, which names it.
    """


class SupervisedTimeout(SupervisedFailure):
    """A supervised step did not finish within its deadline."""

    def __init__(self, op: str, seconds: float, result: str, detail: str) -> None:
        super().__init__(detail)
        self.op = op
        self.seconds = seconds
        self.result = result
        self.detail = detail

    def __str__(self) -> str:
        return self.detail


class Abandoned(SupervisedTimeout):
    """The child of a timed-out step could not be reaped (or may outlive its reaped wrapper)."""

    def __init__(self, helper: AbandonedHelper, seconds: float, detail: str) -> None:
        super().__init__(helper.op, seconds, helper.result, detail)
        self.helper = helper


class SupervisedIncomplete(SupervisedFailure):
    """A helper's result arrived incomplete (over its bound, or a short frame): its
    evidence is refused, never read as a shorter result (#2392 seat N4)."""

    def __init__(self, op: str, result: str, detail: str) -> None:
        super().__init__(detail)
        self.op = op
        self.result = result
        self.detail = detail

    def __str__(self) -> str:
        return self.detail


class Tainted(SupervisedFailure):
    """A supervised call after an abandonment in the same scope: refused, nothing spawned."""

    def __init__(self, op: str, first: AbandonedHelper) -> None:
        detail = (
            f"{op} was not attempted: helper {first.describe()} of this command was "
            "abandoned, so no further mount or mount-table call follows it"
        )
        super().__init__(detail)
        self.op = op
        self.first = first
        self.detail = detail

    def __str__(self) -> str:
        return self.detail


class ChildError(Exception):
    """A supervised call's function raised in the child; carries its type, result and text."""

    def __init__(self, kind: str, result: str | None, message: str) -> None:
        super().__init__(message)
        self.kind = kind
        self.result = result
        self.message = message


@dataclasses.dataclass
class _Scope:
    boot_id: str
    abandoned: list[AbandonedHelper] = dataclasses.field(default_factory=list)


@dataclasses.dataclass(frozen=True)
class _Step:
    result: str
    deadline: float


_SCOPE: contextvars.ContextVar[_Scope | None] = contextvars.ContextVar(
    "wrkslots_supervise_scope", default=None
)
_STEP: contextvars.ContextVar[_Step | None] = contextvars.ContextVar(
    "wrkslots_supervise_step", default=None
)
#: Test seam: run ``call`` functions in-process (fakes installed by tests apply).
#: Never set by production code.
IN_PROCESS: contextvars.ContextVar[bool] = contextvars.ContextVar(
    "wrkslots_supervise_in_process", default=False
)
class LaunchRecorder(Protocol):
    """Where a mutating helper is recorded before it runs (the finish journal)."""

    def launched(self, entry: dict[str, object]) -> None:
        """Record ``entry`` (state "launched", with its token) durably; raising refuses the spawn."""

    def bound(self, entry: dict[str, object], pid: int, start: int) -> None:
        """Record ``entry`` as "bound" with the bootstrap's pid and start durably, BEFORE
        it may act; raising kills the bootstrap, which never acts (#2392 seat R1)."""

    def finished(self, entry: dict[str, object]) -> None:
        """The helper ended (or provably never acted): drop its entry (a failure keeps it)."""

    def abandoned(self, entry: dict[str, object], pid: int, start: int) -> None:
        """The helper timed out: mark its entry abandoned with the wrapper's identity."""


#: The recorder of the current unit-proof transaction (set while its journal exists).
LAUNCH_RECORDER: contextvars.ContextVar[LaunchRecorder | None] = contextvars.ContextVar(
    "wrkslots_supervise_launch_recorder", default=None
)


#: Test seam: called with "identity" (the bootstrap's identity is read, nothing
#: journaled yet) or "bound" (its identity is journaled, the go not yet sent)
#: and that identity, so a test can kill the parent at exactly those points.
#: Never set by production code.
_CRASH_SEAM: Callable[[str, Identity], None] | None = None


def _seam(point: str, identity: Identity) -> None:
    if _CRASH_SEAM is not None:
        _CRASH_SEAM(point, identity)


class _NotBound(Exception):
    """The bootstrap's identity could not be journaled; it was killed before it acted."""

    def __init__(self, cause: str, reaped: bool) -> None:
        super().__init__(cause)
        self.cause = cause
        self.reaped = reaped


class NotRecorded(SupervisedFailure):
    """A mutating helper could not be recorded before it was spawned, so it was not
    spawned (#2392 seat N2: recorded, or never ran)."""

    def __init__(self, op: str, result: str, detail: str) -> None:
        super().__init__(detail)
        self.op = op
        self.result = result
        self.detail = detail

    def __str__(self) -> str:
        return self.detail


#: Children this process abandoned; kept referenced so nothing tries to reap them.
_ABANDONED_PROCESSES: list[subprocess.Popen[bytes]] = []


def _boot_id() -> str:
    try:
        return Path("/proc/sys/kernel/random/boot_id").read_text(encoding="ascii").strip()
    except OSError:
        return ""


def active() -> bool:
    """Whether a supervise scope is active in this context."""

    return _SCOPE.get() is not None


def abandoned() -> list[AbandonedHelper]:
    """The helpers abandoned in the current scope, oldest first."""

    scope = _SCOPE.get()
    return list(scope.abandoned) if scope is not None else []


@contextlib.contextmanager
def scope() -> Iterator[None]:
    """Supervise every blocking step for the duration (nested scopes share the outer one)."""

    if _SCOPE.get() is not None:
        yield
        return
    token = _SCOPE.set(_Scope(_boot_id()))
    try:
        yield
    finally:
        _SCOPE.reset(token)


@contextlib.contextmanager
def step(result: str, seconds: float) -> Iterator[None]:
    """A step deadline shared by every child it spawns; ``result`` names its timeout."""

    outer = _STEP.get()
    deadline = time.monotonic() + seconds
    if outer is not None:
        deadline = min(deadline, outer.deadline)
    token = _STEP.set(_Step(result, deadline))
    try:
        yield
    finally:
        _STEP.reset(token)


def _utc_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _read_identity(raw: bytes) -> tuple[Identity | None, bytes]:
    line, newline, rest = raw.partition(b"\n")
    if not newline:
        return None, raw
    try:
        value = json.loads(line)
        identity = Identity(int(value["pid"]), int(value["start"]), str(value["boot_id"]))
    except (ValueError, KeyError, TypeError):
        return None, raw
    return identity, rest


def _spawn(
    mode: str,
    op: str,
    extra: Sequence[str],
    stdin: bytes,
    *,
    timeout: float,
    result: str,
    always_abandon: bool,
    token: str | None = None,
    bind: Callable[[Identity], None] | None = None,
) -> tuple[int, bytes, bytes, Identity | None]:
    """Run one supervised child; with ``bind``, ``stdin`` (the go byte or the
    payload) is withheld until the child's identity has been passed to ``bind``
    and ``bind`` returned (#2392 seat R1)."""

    scope_state = _SCOPE.get()
    if scope_state is None:
        raise RuntimeError("internal: supervised spawn outside a supervise scope")
    if scope_state.abandoned:
        raise Tainted(op, scope_state.abandoned[0])
    current = _STEP.get()
    started = time.monotonic()
    deadline = started + timeout
    if current is not None:
        deadline = min(deadline, current.deadline)
        result = current.result
    command = [sys.executable, "-I", "-c", _BOOT, _PACKAGE_PARENT, mode, op]
    if token is not None:
        command.append(f"{LAUNCH_PREFIX}{token}")
    # Process creation (fork/exec of the interpreter) is the one synchronous
    # step; every wait after it goes through poll() against the deadline
    # (#2392 seat N3), including feeding the child its payload.
    process = subprocess.Popen(
        [*command, *extra],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
        close_fds=True,
    )
    assert process.stdin is not None and process.stdout is not None and process.stderr is not None
    stdin_fd = process.stdin.fileno()
    os.set_blocking(stdin_fd, False)
    gate_open = bind is None
    pending = memoryview(stdin if gate_open else b"")
    out_fd, err_fd = process.stdout.fileno(), process.stderr.fileno()
    buffers = {out_fd: bytearray(), err_fd: bytearray()}
    limits = {out_fd: OUTPUT_LIMIT + _FRAME_ALLOWANCE, err_fd: _STDERR_LIMIT}
    overflow = {out_fd: False, err_fd: False}
    open_fds = set(buffers)
    poller = select.poll()
    for fd in open_fds:
        poller.register(fd, select.POLLIN | select.POLLHUP | select.POLLERR)
    stdin_open = True
    unbound: str | None = None

    def close_stdin() -> None:
        nonlocal stdin_open, pending
        if stdin_open:
            with contextlib.suppress(KeyError, ValueError):
                poller.unregister(stdin_fd)
            with contextlib.suppress(OSError):
                process.stdin.close()  # type: ignore[union-attr]
            stdin_open = False
            pending = memoryview(b"")

    def open_gate() -> None:
        # The child's identity is journaled: only now may it act.
        nonlocal gate_open, pending
        gate_open = True
        pending = memoryview(stdin)
        if pending:
            poller.register(stdin_fd, select.POLLOUT | select.POLLHUP | select.POLLERR)
        else:
            close_stdin()

    if gate_open:
        if pending:
            poller.register(stdin_fd, select.POLLOUT | select.POLLHUP | select.POLLERR)
        else:
            close_stdin()
    try:
        while open_fds and unbound is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            for fd, event in poller.poll(max(1, int(remaining * 1000))):
                if fd == stdin_fd:
                    if event & (select.POLLERR | select.POLLHUP):
                        close_stdin()
                        continue
                    try:
                        written = os.write(stdin_fd, pending[: 1 << 16])
                    except BlockingIOError:
                        continue
                    except OSError:
                        close_stdin()
                        continue
                    pending = pending[written:]
                    if not pending:
                        close_stdin()
                    continue
                try:
                    chunk = os.read(fd, 1 << 16)
                except OSError:
                    chunk = b""
                if not chunk:
                    poller.unregister(fd)
                    open_fds.discard(fd)
                    continue
                buffer = buffers[fd]
                room = limits[fd] - len(buffer)
                if len(chunk) > room:
                    overflow[fd] = True  # drained, never stored past the bound
                buffer.extend(chunk[: max(0, room)])
                if not gate_open and fd == out_fd and b"\n" in buffer:
                    assert bind is not None
                    seen, _rest = _read_identity(bytes(buffer))
                    if seen is None:
                        unbound = "its first output line is not an identity"
                        break
                    _seam("identity", seen)
                    try:
                        bind(seen)
                    except Exception as exc:  # noqa: BLE001 -- any failure: it never acts
                        unbound = f"its identity could not be recorded ({exc})"
                        break
                    _seam("bound", seen)
                    open_gate()
        if unbound is None:
            returncode: int | None = None
            while returncode is None and time.monotonic() < deadline:
                returncode = process.poll()
                if returncode is None:
                    time.sleep(0.01)
    finally:
        close_stdin()
    stdout = bytes(buffers[out_fd])
    stderr = bytes(buffers[err_fd])
    identity, _rest = _read_identity(stdout)
    if unbound is not None:
        # Never sent its go (or payload) and its stdin is closed: it can only
        # exit. Kill it anyway and wait the fixed grace.
        with contextlib.suppress(OSError):
            os.killpg(process.pid, signal.SIGKILL)
        settle = time.monotonic() + GRACE_SECONDS
        while time.monotonic() < settle and process.poll() is None:
            time.sleep(0.01)
        reaped = process.poll() is not None
        with contextlib.suppress(OSError):
            process.stdout.close()
            process.stderr.close()
        if not reaped:
            _ABANDONED_PROCESSES.append(process)
        raise _NotBound(unbound, reaped)
    if returncode is not None and not open_fds:
        with contextlib.suppress(OSError):
            process.stdout.close()
            process.stderr.close()
        identity, stdout = _read_identity(stdout)
        if overflow[out_fd]:
            raise SupervisedIncomplete(
                op, result,
                f"{op}: its helper's output exceeded the {OUTPUT_LIMIT}-byte bound; the "
                "evidence is incomplete and was not used",
            )
        if mode == "call":
            stdout = _unframe(op, result, stdout)
        return returncode, stdout, stderr, identity
    # A child whose gate never opened never acted: a reaped one is a plain
    # timeout even where a privileged command would be abandoned.
    always_abandon = always_abandon and gate_open
    # The deadline passed: terminate, kill, and wait only a fixed grace.
    for sig, wait in ((signal.SIGTERM, TERM_SECONDS), (signal.SIGKILL, GRACE_SECONDS)):
        with contextlib.suppress(OSError):
            os.killpg(process.pid, sig)
        settle = time.monotonic() + wait
        while time.monotonic() < settle and process.poll() is None:
            time.sleep(0.01)
        if process.poll() is not None:
            # Reaped: its pid, and so the group id, may be reused from now on,
            # so no later signal goes to it (#2392 cold review SHOULD6). An
            # always-abandon helper is still tracked as abandoned below: what
            # it started may outlive it.
            break
    reaped = process.poll() is not None
    with contextlib.suppress(OSError):
        process.stdout.close()
        process.stderr.close()
    seconds = round(time.monotonic() - started, 3)
    bound = round(deadline - started, 3)
    if reaped and not always_abandon:
        raise SupervisedTimeout(
            op, seconds, result,
            f"{op} did not finish within {bound:g}s; its helper (pid {process.pid}) was "
            "killed and reaped",
        )
    who = identity or Identity(process.pid, 0, scope_state.boot_id)
    helper = AbandonedHelper(op, who.pid, who.start, who.boot_id or scope_state.boot_id,
                             _utc_now(), result)
    scope_state.abandoned.append(helper)
    if not reaped:
        _ABANDONED_PROCESSES.append(process)
    state = (
        "was not reaped after SIGKILL (uninterruptible) and is abandoned"
        if not reaped
        else "was killed, but the privileged command it ran may still be running, so it "
        "is tracked as abandoned"
    )
    raise Abandoned(
        helper, seconds,
        f"{op} did not finish within {bound:g}s; its helper (pid {who.pid}, start "
        f"{who.start}) {state}",
    )


def _unframe(op: str, result: str, raw: bytes) -> bytes:
    """The exact payload of a framed call result ("len N\\n" + N bytes), or
    SupervisedIncomplete (#2392 seat N4): a short, long or missing frame is
    never read as a complete result."""

    header, newline, payload = raw.partition(b"\n")
    if not newline or not header.startswith(b"len "):
        raise SupervisedIncomplete(op, result, f"{op}: its helper's result has no frame")
    try:
        length = int(header[4:])
    except ValueError:
        raise SupervisedIncomplete(op, result, f"{op}: its helper's frame is malformed") from None
    if length > OUTPUT_LIMIT:
        raise SupervisedIncomplete(
            op, result,
            f"{op}: its helper's result of {length} bytes exceeds the {OUTPUT_LIMIT}-byte bound",
        )
    if len(payload) != length:
        raise SupervisedIncomplete(
            op, result,
            f"{op}: its helper's result is {len(payload)} of {length} bytes; the evidence is "
            "incomplete and was not used",
        )
    return payload


def _launch_entry(op: str, argv: Sequence[str], result: str) -> dict[str, object] | None:
    """Record a MUTATING helper before it is spawned (#2392 seats N2/R2); None for a
    read-only one or outside a scope. Refuses (NotRecorded) when it cannot be recorded."""

    scope_state = _SCOPE.get()
    if scope_state is None or op not in MUTATING_OPERATIONS:
        return None
    current = _STEP.get()
    if current is not None:
        result = current.result
    if scope_state.abandoned:
        raise Tainted(op, scope_state.abandoned[0])
    entry: dict[str, object] = {
        "op": op, "argv": list(argv), "boot_id": scope_state.boot_id, "at": _utc_now(),
        "state": "launched", "token": secrets.token_hex(16),
    }
    recorder = LAUNCH_RECORDER.get()
    if recorder is None:
        raise NotRecorded(op, result, f"{op} was not started: no journal is open to record it in")
    try:
        recorder.launched(entry)
    except Exception as exc:  # noqa: BLE001 -- any failure: never spawned
        raise NotRecorded(
            op, result, f"{op} was not started: its launch could not be recorded ({exc})"
        ) from exc
    return entry


def _recorded_spawn(
    entry: dict[str, object] | None,
    mode: str,
    op: str,
    extra: Sequence[str],
    stdin: bytes,
    *,
    timeout: float,
    result: str,
    always_abandon: bool,
) -> tuple[int, bytes, bytes, Identity | None]:
    """``_spawn`` for a recorded helper: bound before it may act, then finished or
    abandoned in its journal entry (#2392 seats N2/R1/R2)."""

    if entry is None:
        return _spawn(mode, op, extra, stdin, timeout=timeout, result=result,
                      always_abandon=always_abandon)
    recorder = LAUNCH_RECORDER.get()
    assert recorder is not None

    def bind(identity: Identity) -> None:
        recorder.bound(entry, identity.pid, identity.start)
        entry.update(state="bound", pid=identity.pid, start=identity.start)

    try:
        outcome = _spawn(
            mode, op, extra, stdin, timeout=timeout, result=result,
            always_abandon=always_abandon, token=str(entry["token"]), bind=bind,
        )
    except _NotBound as exc:
        if exc.reaped:
            with contextlib.suppress(Exception):  # failing, the unbound entry stays
                recorder.finished(entry)
        raise NotRecorded(
            op, result,
            f"{op} was not started: {exc.cause}; its bootstrap was killed before it could "
            "act" + ("" if exc.reaped else " (not yet reaped; it can only exit)"),
        ) from exc
    except Abandoned as exc:
        with contextlib.suppress(Exception):  # failing, the entry stays (stricter)
            recorder.abandoned(entry, exc.helper.pid, exc.helper.start)
        raise
    except (SupervisedTimeout, SupervisedIncomplete):
        # Reaped: it has ended (or never acted).
        with contextlib.suppress(Exception):  # failing, the entry stays: stricter
            recorder.finished(entry)
        raise
    with contextlib.suppress(Exception):  # failing, the entry stays: stricter
        recorder.finished(entry)
    return outcome


def run_command(
    argv: Sequence[str], *, op: str, timeout: float, result: str
) -> subprocess.CompletedProcess[str]:
    """Run ``argv`` (typically ``sudo -n ...``) as a supervised exec child.

    A MUTATING helper is first recorded by the current LAUNCH_RECORDER (state
    "launched": op, the privileged argv without sudo, boot id, time, launch
    token); if that record cannot be written, or there is no recorder, it is
    NOT spawned (NotRecorded). Its bootstrap execs only after its pid and start
    are journaled in that entry and the go byte is sent; it is dropped when the
    helper ends and marked abandoned when it times out.
    """

    scope_state = _SCOPE.get()
    if scope_state is not None and scope_state.abandoned:
        raise Tainted(op, scope_state.abandoned[0])
    # #2685: the exec point's own check (the building site asked as well).
    from wrkslots import privexec

    if privexec.runs_sudo(argv):
        privexec.check(argv, "supervise.run_command")
    privileged = list(argv[2:]) if list(argv[:2]) == ["sudo", "-n"] else list(argv)
    entry = _launch_entry(op, privileged, result)
    returncode, stdout, stderr, _identity = _recorded_spawn(
        entry, "exec", op, ["--", *argv], GO if entry is not None else b"",
        timeout=timeout, result=result, always_abandon=True,
    )
    return subprocess.CompletedProcess(
        list(argv), returncode,
        stdout.decode("utf-8", "surrogateescape"), stderr.decode("utf-8", "surrogateescape"),
    )


def call(op: str, payload: Mapping[str, object], *, timeout: float, result: str) -> object:
    """Run the supervised function ``op`` on ``payload``; its JSON result, or ChildError.

    A MUTATING op (the cgroup kill) is recorded first, exactly as
    :func:`run_command` records a privileged command; its payload is what lets
    it act, so it is sent only after the bootstrap's identity is journaled.
    """

    entry = _launch_entry(op, [], result)
    if IN_PROCESS.get():
        value = _decode_result(op, _run_op(op, dict(payload)))
        if entry is not None:
            recorder = LAUNCH_RECORDER.get()
            with contextlib.suppress(Exception):
                recorder.finished(entry)  # type: ignore[union-attr]
        return value
    returncode, stdout, stderr, _identity = _recorded_spawn(
        entry, "call", op, [], json.dumps(payload).encode("utf-8"),
        timeout=timeout, result=result, always_abandon=False,
    )
    if returncode != 0:
        raise ChildError(
            "crash", None,
            f"{op} helper exited {returncode}: {stderr.decode('utf-8', 'replace')[-2000:]}",
        )
    return _decode_result(op, stdout)


def _decode_result(op: str, raw: bytes) -> object:
    if op == "mountinfo" and raw[:1] == b"\0":
        # The child's own OSError, not a crash (#3187): an unreadable
        # host table is evidence the caller refuses on, exactly like
        # a direct read failing, and a mount table never holds a NUL.
        raise OSError(raw[1:].decode("utf-8", "surrogateescape"))
    if op in ("mountinfo", "bytes"):
        return raw.decode("utf-8", "surrogateescape")
    value = json.loads(raw)
    if "error" in value:
        error = value["error"]
        raise ChildError(str(error["kind"]), error.get("result"), str(error["message"]))
    return value["ok"]


def read_mountinfo(
    path: str, limit: int, *, timeout: float | None = None
) -> str:
    """One mount table; through a supervised child while a scope is active.

    ``path`` is this process's own table or pid 1's (#3187), because
    bind truth lives in the host namespace and a caller in a peer
    namespace can't judge a host ``umount`` from its own table.  An
    unreadable table raises ``OSError`` either way round, while a
    timeout, an abandoned child or a tainted scope still arrives as
    the supervised failure it is.
    """

    if path not in MOUNTINFO_PATHS:
        raise ValueError(f"not a mount table a supervised child may read: {path}")
    if not active():
        with open(path, "rb") as handle:
            data = handle.read(limit + 1)
        if len(data) > limit:
            raise OSError(errno.EFBIG, f"{path} exceeds {limit} bytes")
        return data.decode("utf-8", "surrogateescape")
    current = _STEP.get()
    result = current.result if current is not None else "unmount-timeout"
    # A caller's tighter budget (#3187) clips the supervised read too.
    bound = MOUNTINFO_SECONDS if timeout is None else min(MOUNTINFO_SECONDS, timeout)
    text = call(
        "mountinfo", {"limit": limit, "path": path}, timeout=bound, result=result
    )
    assert isinstance(text, str)
    if len(text.encode("utf-8", "surrogateescape")) > limit:
        raise SupervisedIncomplete(
            "mountinfo", result,
            f"{path} exceeds its {limit}-byte bound; the mount table is "
            "incomplete evidence and was not used",
        )
    return text


def read_self_mountinfo(limit: int, *, timeout: float | None = None) -> str:
    """This process's mount table; through a supervised child while a scope is active."""

    return read_mountinfo("/proc/self/mountinfo", limit, timeout=timeout)


def helpers_alive(helpers: Sequence[Mapping[str, object]]) -> list[str]:
    """For each recorded helper: "alive", "gone" or "indeterminate" (#2392 seats N1/R1).

    Gone only on positive evidence: a known different boot, or (same boot) no live
    process with the bound pid and start, none carrying the entry's launch token
    and none whose command line is the recorded privileged argv (with or without
    its sudo wrapper), in one complete pass over procfs. An unknown boot id, or
    any process whose command line is unreadable or empty without proof that it
    exited or is a kernel thread, is indeterminate.
    """

    value = call("alive", {"items": list(helpers)}, timeout=CHECK_SECONDS, result="alive")
    assert isinstance(value, list)
    return [str(item) for item in value]


# ------------------------------------------------------------------ child side


def _own_identity() -> dict[str, object]:
    stat_text = Path("/proc/self/stat").read_text(encoding="ascii", errors="replace")
    fields = stat_text.rsplit(")", 1)[1].split()
    return {"pid": os.getpid(), "start": int(fields[19]), "boot_id": _boot_id()}


def _op_kill(payload: dict[str, object]) -> object:
    from wrkslots import unitproof

    unified = payload.get("unified")
    kill = unitproof.kill_and_wait_empty(
        Path(str(payload["cgroup_dir"])),
        unified=unified if isinstance(unified, bool) else None,
    )
    return {"state": kill.state, "seconds": kill.seconds}


#: Test seam: the procfs root the "alive" check reads. Production: /proc.
_PROC_ROOT = "/proc"
#: /proc/PID/stat flags bits that make an empty command line harmless: a kernel
#: thread (its cmdline is always empty) and a task already in exit (it can run
#: nothing more; its mm, and with it the cmdline, is released before it is a zombie).
_PF_KTHREAD = 0x00200000
_PF_EXITING = 0x00000004
#: Bound on one process's command line; a longer one is unknown evidence.
_CMDLINE_LIMIT = 1 << 20
#: How long, and how often, a process whose command line read empty is read again
#: (an exec swaps in its new mm before it sets the new arguments, so an exec in
#: progress reads empty for a moment). Still empty at the end, it is unknown.
_EMPTY_REREAD_SECONDS = 2.0
_EMPTY_REREAD_INTERVAL = 0.05


def _empty_cmdline_harmless(pid: str) -> bool | None:
    """For a process whose command line read EMPTY: True when its stat positively
    shows it exited (Z/X), is exiting or is a kernel thread, None when it is gone,
    False when none is established (#2392 seat R1: empty is not proof of exit)."""

    try:
        text = Path(f"{_PROC_ROOT}/{pid}/stat").read_text(encoding="ascii", errors="replace")
    except (FileNotFoundError, ProcessLookupError):
        return None
    except OSError:
        return False
    try:
        fields = text.rsplit(")", 1)[1].split()
        state, flags = fields[0], int(fields[6])
    except (IndexError, ValueError):
        return False
    return state in ("Z", "X") or bool(flags & (_PF_KTHREAD | _PF_EXITING))


def _read_cmdline(pid: str) -> bytes | None:
    """``pid``'s raw command line; None when the process is gone. OSError when it
    cannot be read, ValueError when it is over the bound."""

    try:
        with open(f"{_PROC_ROOT}/{pid}/cmdline", "rb") as handle:
            raw = handle.read(_CMDLINE_LIMIT + 1)
    except (FileNotFoundError, ProcessLookupError):
        return None
    if len(raw) > _CMDLINE_LIMIT:
        raise ValueError(f"command line over {_CMDLINE_LIMIT} bytes")
    return raw


def _proc_command_lines() -> tuple[set[tuple[str, ...]], set[str], list[str]]:
    """One pass over procfs: every live process's argv, the launch tokens those argv
    carry, and the processes whose argv is UNKNOWN (unreadable, over the bound, or
    empty -- still empty after the bounded re-reads -- without proof that it exited,
    is exiting or is a kernel thread)."""

    seen: set[tuple[str, ...]] = set()
    launches: set[str] = set()
    unknown: list[str] = []
    empty: list[str] = []

    def take(raw: bytes) -> None:
        argv = tuple(part.decode("utf-8", "surrogateescape") for part in raw.rstrip(b"\0").split(b"\0"))
        seen.add(argv)
        launches.update(part[len(LAUNCH_PREFIX):] for part in argv if part.startswith(LAUNCH_PREFIX))

    for entry in os.scandir(_PROC_ROOT):
        if not entry.name.isdigit():
            continue
        try:
            raw = _read_cmdline(entry.name)
        except OSError as exc:
            unknown.append(f"{entry.name}: command line unreadable ({exc.strerror or exc})")
            continue
        except ValueError as exc:
            unknown.append(f"{entry.name}: {exc}")
            continue
        if raw is None:
            continue
        if raw:
            take(raw)
        elif _empty_cmdline_harmless(entry.name) is False:
            empty.append(entry.name)
    deadline = time.monotonic() + _EMPTY_REREAD_SECONDS
    while empty:
        pending: list[str] = []
        for pid in empty:
            try:
                raw = _read_cmdline(pid)
            except (OSError, ValueError):
                raw = b""
            if raw is None:
                continue
            if raw:
                take(raw)
            elif _empty_cmdline_harmless(pid) is False:
                pending.append(pid)
        empty = pending
        if not empty or time.monotonic() >= deadline:
            break
        time.sleep(_EMPTY_REREAD_INTERVAL)
    unknown.extend(
        f"{pid}: empty command line, not exited, not exiting, not a kernel thread" for pid in empty
    )
    return seen, launches, unknown


def _wrapper_state(pid: int, start: int) -> str:
    try:
        text = Path(f"{_PROC_ROOT}/{pid}/stat").read_text(encoding="ascii", errors="replace")
    except (FileNotFoundError, ProcessLookupError):
        return "gone"
    except OSError:
        return "indeterminate"
    try:
        fields = text.rsplit(")", 1)[1].split()
        state, process_start = fields[0], int(fields[19])
    except (IndexError, ValueError):
        return "indeterminate"
    if state in ("Z", "X"):
        return "gone"  # exited, waiting to be reaped: can do nothing
    return "alive" if start == 0 or process_start == start else "gone"


def _op_alive(payload: dict[str, object]) -> object:
    """Each recorded helper: alive, gone or indeterminate (#2392 seats N1/R1).

    Alive when, on the same boot, (a) its bound pid is live with the recorded
    start, (b) a process carries its launch token (a bootstrap, before or
    without exec), or (c) a process's argv is its privileged argv, with or
    without "sudo -n". Otherwise indeterminate when any process's argv is
    unknown in this pass; otherwise gone.
    """

    current = _boot_id()
    states: list[str] = []
    scan: tuple[set[tuple[str, ...]], set[str], list[str]] | None = None
    for item in payload.get("items", []) or []:  # type: ignore[attr-defined]
        assert isinstance(item, Mapping)
        boot = str(item.get("boot_id", ""))
        if not boot or not current:
            states.append("indeterminate")  # an unknown boot never proves death
            continue
        if boot != current:
            states.append("gone")  # another boot: certainly gone
            continue
        if "pid" in item:
            wrapper = _wrapper_state(int(item["pid"]), int(item.get("start", 0)))
            if wrapper != "gone":
                states.append(wrapper)
                continue
        argv = [str(part) for part in item.get("argv", []) or []]
        token = str(item.get("token") or "")
        if not argv and not token:
            states.append("indeterminate")
            continue
        if scan is None:
            scan = _proc_command_lines()
        seen, launches, unknown = scan
        forms = {tuple(argv), ("sudo", "-n", *argv)} if argv else set()
        if (token and token in launches) or seen & forms:
            states.append("alive")
        elif unknown:
            states.append("indeterminate")
        else:
            states.append("gone")
    return states


def tree_bytes(path: Path, seconds: float) -> int | None:
    """Allocated bytes of a directory tree without following links; None past ``seconds``."""

    deadline = time.monotonic() + seconds
    total = 0
    stack = [path]
    while stack:
        if time.monotonic() > deadline:
            return None
        current = stack.pop()
        try:
            with os.scandir(current) as listing:
                for entry in listing:
                    metadata = entry.stat(follow_symlinks=False)
                    total += metadata.st_blocks * 512
                    if entry.is_dir(follow_symlinks=False):
                        stack.append(Path(entry.path))
        except FileNotFoundError:
            continue
    return total


def _read_small_regular(path: Path, limit: int) -> bytes:
    """A regular file's bytes without following a symlink; OSError otherwise."""

    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise OSError(errno.EINVAL, f"{path} is not a regular file")
        data = os.read(descriptor, limit + 1)
    finally:
        os.close(descriptor)
    if len(data) > limit:
        raise OSError(errno.EFBIG, f"{path} exceeds {limit} bytes")
    return data


def admin_inventory(
    common: Path, wanted: Sequence[str], *, max_entries: int, max_depth: int, seconds: float
) -> dict[str, object]:
    """The private submodule repositories kept in a removed checkout's pending
    registration (#2392 seats N6/R3), read-only and BOUNDED: the admin entry under
    ``common``/worktrees whose gitdir names one of ``wanted``, then every module
    repository (a directory holding HEAD and objects) under its modules/, nested ones
    included. Never follows a symlink. Returns ``{"complete", "modules": [[name, git
    dir]...], "reasons"}``; any error, symlink, bound or the deadline makes it
    incomplete, with the reason named -- never a shorter list read as complete."""

    deadline = time.monotonic() + seconds
    reasons: list[str] = []
    modules: list[list[str]] = []
    visited = 0

    def listing(directory: Path) -> list[os.DirEntry[str]] | None:
        nonlocal visited
        try:
            with os.scandir(directory) as entries:
                found = []
                for entry in entries:
                    visited += 1
                    if visited > max_entries:
                        reasons.append(f"over {max_entries} entries (at {directory})")
                        return None
                    found.append(entry)
        except OSError as exc:
            reasons.append(f"{directory}: {exc.strerror or exc}")
            return None
        return sorted(found, key=lambda item: item.name)

    def is_directory(entry: os.DirEntry[str]) -> bool:
        if entry.is_symlink():
            reasons.append(f"symlink at {entry.path}: not traversed")
            return False
        try:
            return entry.is_dir(follow_symlinks=False)
        except OSError as exc:
            reasons.append(f"{entry.path}: {exc.strerror or exc}")
            return False

    worktrees = common / "worktrees"
    try:
        top = os.lstat(worktrees)
    except FileNotFoundError:
        return {"complete": True, "modules": [], "reasons": []}  # no registrations at all
    except OSError as exc:
        return {"complete": False, "modules": [], "reasons": [f"{worktrees}: {exc.strerror or exc}"]}
    if stat.S_ISLNK(top.st_mode) or not stat.S_ISDIR(top.st_mode):
        return {"complete": False, "modules": [], "reasons": [f"{worktrees} is not a plain directory"]}
    admin: Path | None = None
    for entry in listing(worktrees) or []:
        if time.monotonic() > deadline:
            reasons.append(f"deadline of {seconds:g}s reached")
            break
        if not is_directory(entry):
            continue
        try:
            text = _read_small_regular(Path(entry.path) / "gitdir", 64 * 1024)
        except FileNotFoundError:
            continue
        except OSError as exc:
            reasons.append(f"{entry.path}/gitdir: {exc.strerror or exc}")
            continue
        if text.decode("utf-8", "surrogateescape").strip() in wanted:
            admin = Path(entry.path)
            break
    if admin is None:
        return {"complete": not reasons, "modules": [], "reasons": reasons}
    stack: list[tuple[Path, str, int]] = [(admin / "modules", "", 0)]
    try:
        root = os.lstat(admin / "modules")
    except FileNotFoundError:
        stack = []
    except OSError as exc:
        reasons.append(f"{admin / 'modules'}: {exc.strerror or exc}")
        stack = []
    else:
        if stat.S_ISLNK(root.st_mode):
            reasons.append(f"symlink at {admin / 'modules'}: not traversed")
            stack = []
        elif not stat.S_ISDIR(root.st_mode):
            stack = []
    while stack:
        if time.monotonic() > deadline:
            reasons.append(f"deadline of {seconds:g}s reached")
            break
        directory, prefix, depth = stack.pop()
        if depth > max_depth:
            reasons.append(f"deeper than {max_depth} levels (at {directory})")
            continue
        children = listing(directory)
        if children is None:
            continue
        for child in reversed(children):
            if not is_directory(child):
                continue
            path = Path(child.path)
            try:
                head = os.lstat(path / "HEAD")
                objects = os.lstat(path / "objects")
                repository = stat.S_ISREG(head.st_mode) and stat.S_ISDIR(objects.st_mode)
            except FileNotFoundError:
                repository = False
            except OSError as exc:
                reasons.append(f"{path}: {exc.strerror or exc}")
                continue
            if repository:
                name = f"{prefix}{child.name}"
                modules.append([name, str(path)])
                try:
                    nested = os.lstat(path / "modules")
                except FileNotFoundError:
                    continue
                except OSError as exc:
                    reasons.append(f"{path / 'modules'}: {exc.strerror or exc}")
                    continue
                if stat.S_ISLNK(nested.st_mode):
                    reasons.append(f"symlink at {path / 'modules'}: not traversed")
                elif stat.S_ISDIR(nested.st_mode):
                    stack.append((path / "modules", f"{name}/", depth + 1))
            else:
                stack.append((path, f"{prefix}{child.name}/", depth + 1))  # a path segment
    modules.sort()
    return {"complete": not reasons, "modules": modules, "reasons": reasons}


def _op_inventory(payload: dict[str, object]) -> object:
    from wrkslots import cli

    seconds = float(payload["seconds"])  # type: ignore[arg-type]
    try:
        common = cli._GitVcs().common_directory(Path(str(payload["repository"])))
    except Exception as exc:  # noqa: BLE001 -- named, never an empty inventory
        return {"complete": False, "modules": [],
                "reasons": [f"common directory of {payload['repository']}: {exc}"]}
    return admin_inventory(
        common, [str(item) for item in payload.get("wanted", []) or []],  # type: ignore[attr-defined]
        max_entries=int(payload["max_entries"]),  # type: ignore[call-overload]
        max_depth=int(payload["max_depth"]),  # type: ignore[call-overload]
        seconds=seconds,
    )


def _op_du(payload: dict[str, object]) -> object:
    return tree_bytes(Path(str(payload["path"])), float(payload.get("seconds", 10.0)))  # type: ignore[arg-type]


def _op_sleep(payload: dict[str, object]) -> object:
    """Test-only op: sleep (a step that does not finish)."""

    time.sleep(float(payload.get("seconds", 3600)))  # type: ignore[arg-type]
    return {"slept": True}


_OPS: dict[str, Callable[[dict[str, object]], object]] = {
    "kill": _op_kill,
    "alive": _op_alive,
    "du": _op_du,
    "inventory": _op_inventory,
    "sleep": _op_sleep,
}


def _run_op(op: str, payload: dict[str, object]) -> bytes:
    if op == "bytes":
        # Test-only op: a raw result of exactly ``count`` bytes, ending in a newline
        # (framing and completeness tests).
        count = int(payload.get("count", 0))  # type: ignore[call-overload]
        return b"x" * max(0, count - 1) + b"\n" if count > 0 else b""
    if op == "mountinfo":
        # Up to limit + 1 bytes: the parent refuses anything over the limit as
        # incomplete evidence (never a shorter table).  A table it can't
        # read comes back behind a NUL the table itself never holds, so
        # the parent raises the OSError a direct read would (#3187).
        limit = int(payload["limit"])  # type: ignore[call-overload]
        path = str(payload.get("path", "/proc/self/mountinfo"))
        if path not in MOUNTINFO_PATHS:
            return b"\0" + (
                f"not a mount table a supervised child may read: {path}".encode()
            )
        try:
            with open(path, "rb") as handle:
                return handle.read(limit + 1)
        except OSError as exc:
            return b"\0" + str(exc).encode("utf-8", "surrogateescape")
    try:
        value = _OPS[op](payload)
    except Exception as exc:  # noqa: BLE001 -- the parent re-raises it by kind
        return json.dumps(
            {"error": {"kind": type(exc).__name__, "result": getattr(exc, "result", None),
                       "message": str(exc)}}
        ).encode("utf-8")
    return json.dumps({"ok": value}).encode("utf-8")


def _child_main(argv: Sequence[str]) -> None:
    mode, op, *rest = argv
    launch = rest[0][len(LAUNCH_PREFIX):] if rest[:1] and rest[0].startswith(LAUNCH_PREFIX) else None
    if launch is not None:
        rest = rest[1:]
    out = sys.stdout.buffer
    out.write(json.dumps(_own_identity()).encode("ascii") + b"\n")
    out.flush()
    if mode == "exec":
        command = rest[1:] if rest[:1] == ["--"] else rest
        if launch is not None:
            # #2392 seat R1: exec only once the parent has journaled this
            # identity and sent the go byte; EOF (the parent is gone) or
            # anything else exits without exec.
            try:
                go = os.read(0, 1)
            except OSError:
                go = b""
            if go != GO:
                os._exit(3)
        os.execvp(command[0], command)
    if op == "stall":
        time.sleep(3600)  # test-only: never reads its payload (seat N3)
    raw = sys.stdin.buffer.read()
    if launch is not None and not raw:
        os._exit(3)  # a mutating call whose payload never came: it never acts
    payload = json.loads(raw or b"{}")
    data = _run_op(op, payload)
    out.write(b"len %d\n" % len(data) + data)
    out.flush()
    raise SystemExit(0)
