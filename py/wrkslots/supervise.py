"""Supervised children for the steps of a unit-proof teardown that can block (#2392 seat B6).

The owner's requirement is prompt and DETERMINISTIC completion: the command
returns within its bound whatever the kernel does. A read of cgroupfs or
procfs, a mount-table read, ``umount`` or ``btrfs subvolume delete`` can
block in the kernel (a task in uninterruptible sleep, a mount operation
holding the namespace lock), and a blocked call cannot be interrupted from
the same process. So while a :func:`scope` is active, each such step runs in
a CHILD process and the parent only waits on that child's pipes with
``poll()`` against a monotonic deadline:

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
  namespace's lock.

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
import select
import signal
import subprocess
import sys
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from pathlib import Path

#: Wait after SIGKILL for the child to be reaped before it is abandoned.
GRACE_SECONDS = 2.0
#: Wait after SIGTERM before SIGKILL (sudo relays SIGTERM to its command).
TERM_SECONDS = 0.5
#: Output kept per stream; the rest is drained and dropped (never blocks the child).
OUTPUT_LIMIT = 64 * 1024 * 1024
#: Bound on one supervised mount-table read.
MOUNTINFO_SECONDS = 10.0
#: Bound on one check of whether abandoned helpers still run.
CHECK_SECONDS = 10.0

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


class SupervisedTimeout(Exception):
    """A supervised step did not finish within its deadline.

    Deliberately not an OSError: no caller's ``except OSError`` may read a
    timed-out step as "unreadable" and carry on; it propagates to the
    teardown's own handler, which names it.
    """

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


class Tainted(Exception):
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
) -> tuple[int, bytes, bytes, Identity | None]:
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
    process = subprocess.Popen(
        [sys.executable, "-I", "-c", _BOOT, _PACKAGE_PARENT, mode, op, *extra],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
        close_fds=True,
    )
    assert process.stdin is not None and process.stdout is not None and process.stderr is not None
    try:
        # Payloads are small (well under a pipe buffer): this write never blocks.
        process.stdin.write(stdin)
    except BrokenPipeError:
        pass
    finally:
        with contextlib.suppress(OSError):
            process.stdin.close()
    buffers = {process.stdout.fileno(): bytearray(), process.stderr.fileno(): bytearray()}
    open_fds = set(buffers)
    poller = select.poll()
    for fd in open_fds:
        poller.register(fd, select.POLLIN | select.POLLHUP | select.POLLERR)
    while open_fds:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        for fd, _event in poller.poll(max(1, int(remaining * 1000))):
            try:
                chunk = os.read(fd, 1 << 16)
            except OSError:
                chunk = b""
            if not chunk:
                poller.unregister(fd)
                open_fds.discard(fd)
                continue
            buffer = buffers[fd]
            if len(buffer) < OUTPUT_LIMIT:
                buffer.extend(chunk[: OUTPUT_LIMIT - len(buffer)])
    returncode: int | None = None
    while returncode is None and time.monotonic() < deadline:
        returncode = process.poll()
        if returncode is None:
            time.sleep(0.01)
    stdout = bytes(buffers[process.stdout.fileno()])
    stderr = bytes(buffers[process.stderr.fileno()])
    identity, _rest = _read_identity(stdout)
    if returncode is not None and not open_fds:
        with contextlib.suppress(OSError):
            process.stdout.close()
            process.stderr.close()
        identity, stdout = _read_identity(stdout)
        return returncode, stdout, stderr, identity
    # The deadline passed: terminate, kill, and wait only a fixed grace.
    for sig, wait in ((signal.SIGTERM, TERM_SECONDS), (signal.SIGKILL, GRACE_SECONDS)):
        with contextlib.suppress(OSError):
            os.killpg(process.pid, sig)
        settle = time.monotonic() + wait
        while time.monotonic() < settle and process.poll() is None:
            time.sleep(0.01)
        if process.poll() is not None and sig == signal.SIGTERM and not always_abandon:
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


def run_command(
    argv: Sequence[str], *, op: str, timeout: float, result: str
) -> subprocess.CompletedProcess[str]:
    """Run ``argv`` (typically ``sudo -n ...``) as a supervised exec child."""

    returncode, stdout, stderr, _identity = _spawn(
        "exec", op, ["--", *argv], b"", timeout=timeout, result=result, always_abandon=True
    )
    return subprocess.CompletedProcess(
        list(argv), returncode,
        stdout.decode("utf-8", "surrogateescape"), stderr.decode("utf-8", "surrogateescape"),
    )


def call(op: str, payload: Mapping[str, object], *, timeout: float, result: str) -> object:
    """Run the supervised function ``op`` on ``payload``; its JSON result, or ChildError."""

    if IN_PROCESS.get():
        return _decode_result(op, _run_op(op, dict(payload)))
    returncode, stdout, stderr, _identity = _spawn(
        "call", op, [], json.dumps(payload).encode("utf-8"),
        timeout=timeout, result=result, always_abandon=False,
    )
    if returncode != 0:
        raise ChildError(
            "crash", None,
            f"{op} helper exited {returncode}: {stderr.decode('utf-8', 'replace')[-2000:]}",
        )
    return _decode_result(op, stdout)


def _decode_result(op: str, raw: bytes) -> object:
    if op == "mountinfo":
        return raw.decode("utf-8", "surrogateescape")
    value = json.loads(raw)
    if "error" in value:
        error = value["error"]
        raise ChildError(str(error["kind"]), error.get("result"), str(error["message"]))
    return value["ok"]


def read_self_mountinfo(limit: int) -> str:
    """This process's mount table; through a supervised child while a scope is active."""

    if not active():
        with open("/proc/self/mountinfo", "rb") as handle:
            data = handle.read(limit + 1)
        if len(data) > limit:
            raise OSError(errno.EFBIG, f"/proc/self/mountinfo exceeds {limit} bytes")
        return data.decode("utf-8", "surrogateescape")
    current = _STEP.get()
    text = call(
        "mountinfo", {"limit": limit}, timeout=MOUNTINFO_SECONDS,
        result=current.result if current is not None else "unmount-timeout",
    )
    assert isinstance(text, str)
    return text


def helpers_alive(helpers: Sequence[Mapping[str, object]]) -> list[bool]:
    """Whether each recorded abandoned helper still runs (same boot, same pid and start)."""

    value = call("alive", {"items": list(helpers)}, timeout=CHECK_SECONDS, result="check")
    assert isinstance(value, list)
    return [bool(item) for item in value]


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


def _op_scan(payload: dict[str, object]) -> object:
    from wrkslots import unitproof

    epoch = payload.get("slot_created_epoch")
    scan = unitproof.scan_namespaces_for_mount(
        str(payload["device"]),
        str(payload["root"]),
        accept=frozenset(str(item) for item in payload.get("accept", []) or []),  # type: ignore[attr-defined]
        slot_created_epoch=float(epoch) if isinstance(epoch, (int, float)) else None,
    )
    return dataclasses.asdict(scan)


def _op_alive(payload: dict[str, object]) -> object:
    current = _boot_id()
    alive: list[bool] = []
    for item in payload.get("items", []) or []:  # type: ignore[attr-defined]
        assert isinstance(item, Mapping)
        if str(item.get("boot_id", "")) != current:
            alive.append(False)  # another boot: certainly gone
            continue
        try:
            text = Path(f"/proc/{int(item['pid'])}/stat").read_text(
                encoding="ascii", errors="replace"
            )
        except FileNotFoundError:
            alive.append(False)
            continue
        except OSError:
            alive.append(True)  # unreadable: fail closed
            continue
        fields = text.rsplit(")", 1)[1].split()
        start = int(item.get("start", 0))
        if fields[0] == "Z":
            alive.append(False)  # exited, waiting to be reaped: can do nothing
        else:
            alive.append(start == 0 or int(fields[19]) == start)
    return alive


def _op_census(payload: dict[str, object]) -> object:
    from wrkslots import cli

    path = Path(str(payload["path"]))
    record = cli._record_from_obj(payload["record"], "census record")
    budget = cli._ReadOnlyCommandBudget.start(
        timeout_seconds=float(payload["timeout_seconds"]),  # type: ignore[arg-type]
        stdout_limit=cli._PROCESS_CENSUS_OUTPUT_BYTES_LIMIT,
        stderr_limit=64 * 1024,
        input_limit=cli._MOUNTINFO_CENSUS_BYTES_LIMIT,
    )
    census = cli._capture_process_path_census((path,), budget=budget)
    census.assert_slot_unused(
        path,
        cli._record_for_slot_use_check(
            record,
            validate_complete=bool(payload["validate_complete"]),
            allow_live_validate_owner=bool(payload["live_validate_owner"]),
            owner_consented=bool(payload["owner_consented"]),
        ),
        ignore_invoking_ancestry=bool(payload["ignore_invoking_ancestry"]),
    )
    return {"unused": True}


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


def _op_du(payload: dict[str, object]) -> object:
    return tree_bytes(Path(str(payload["path"])), float(payload.get("seconds", 10.0)))  # type: ignore[arg-type]


def _op_sleep(payload: dict[str, object]) -> object:
    """Test-only op: sleep (a step that does not finish)."""

    time.sleep(float(payload.get("seconds", 3600)))  # type: ignore[arg-type]
    return {"slept": True}


_OPS: dict[str, Callable[[dict[str, object]], object]] = {
    "kill": _op_kill,
    "scan": _op_scan,
    "alive": _op_alive,
    "census": _op_census,
    "du": _op_du,
    "sleep": _op_sleep,
}


def _run_op(op: str, payload: dict[str, object]) -> bytes:
    if op == "mountinfo":
        limit = int(payload["limit"])  # type: ignore[call-overload]
        with open("/proc/self/mountinfo", "rb") as handle:
            data = handle.read(limit + 1)
        if len(data) > limit:
            raise OSError(errno.EFBIG, f"/proc/self/mountinfo exceeds {limit} bytes")
        return data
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
    out = sys.stdout.buffer
    out.write(json.dumps(_own_identity()).encode("ascii") + b"\n")
    out.flush()
    if mode == "exec":
        command = rest[1:] if rest[:1] == ["--"] else rest
        os.execvp(command[0], command)
    payload = json.loads(sys.stdin.buffer.read() or b"{}")
    out.write(_run_op(op, payload))
    out.flush()
    raise SystemExit(0)
