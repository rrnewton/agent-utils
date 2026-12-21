#!/usr/bin/env python3
"""PID 1 for one namespaced dagrun step: reap adoptees around the command.

Standalone and standard-library only, invoked by file path with the real
interpreter resolved *before* entering the namespace: an interpreter
launcher that forks would otherwise occupy PID 1 itself, and importing the
dagrun package here would make PID 1 depend on the step's environment.

The command is the primary child, never PID 1 itself (the kernel drops
unhandled signals for PID 1, and a shell there would neither reap adopted
orphans nor die on cue). During the command, ``waitpid`` collects only dead
children; live adopted processes remain untouched. Primary exit starts
bounded namespace cleanup (``SIGTERM``, one second, ``SIGKILL``).
Cancellation (``SIGINT``/``SIGTERM``/``SIGHUP`` delivered to PID 1, which
is how dagrun's process-group teardown reaches it) broadcasts that signal
and escalates to ``SIGKILL`` only after the caller's cancellation grace,
which the caller sizes strictly past its own teardown grace so the outer
``SIGKILL`` -- and its reporting -- normally wins. If cancellation started
the shutdown, that grace governs even if the primary then exits; if primary
exit started it, the one-second grace governs. The command's exit code is
preserved; a signal death is 128 + signal, as with a shell; cancellation
cannot turn into success if the command catches it.

The step environment arrives over ``--env-fd`` (NUL-separated
``key=value`` bytes, a trailing empty entry marking a complete stream),
never in this process's own environment, which starts empty apart from
shell bookkeeping and the trusted cgroup prefix's exports. It is installed
only for the primary child, with the one ``--prefix-env`` name the prefix
exported carried over it; a truncated stream refuses rather than running
with half an environment.
"""

from __future__ import annotations

import math
import os
import signal
import sys
import time
from types import FrameType
from typing import Protocol, cast


def _valid_job_id(value: bytes, *, uid: bool) -> bool:
    return (0 < len(value) <= 10 and value.isdigit()
            and int(value) < 4294967295 and not (uid and int(value) == 0))


class _BusMasking(Protocol):
    def apply_mask(self, runtime: str) -> None: ...

POLL_SECONDS = 0.01
TERM_GRACE_SECONDS = 1.0
KILL_GRACE_SECONDS = 1.0
REAP_BATCH_SIZE = 128
CANCELLATION_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
_USAGE = (
    "usage: pid_namespace_init.py --cancellation-grace-seconds SECONDS "
    "--env-fd FD --prefix-env NAME -- COMMAND [ARG ...]"
)


def _reap(primary: int, status: int | None) -> tuple[int | None, bool]:
    """Own every wait status, including the primary's; report live children."""
    for _ in range(REAP_BATCH_SIZE):
        try:
            pid, raw_status = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return status, False
        except InterruptedError:
            continue
        if pid == 0:
            return status, True
        if pid == primary and status is None:
            status = raw_status
    # A busy producer must not prevent the caller from handling cancellation or
    # checking cleanup deadlines. The next batch discovers whether any remain.
    return status, True


def _signal_namespace(signum: int) -> None:
    # Linux confines this to the caller's PID namespace and excludes PID 1.
    # Keep the guard here too: this operation must never reach host processes.
    if os.getpid() != 1:
        raise RuntimeError("namespace-wide signal requires namespace PID 1")
    try:
        os.kill(-1, signum)
    except ProcessLookupError:
        pass


def _exit_code(status: int | None, cancellation: int | None) -> int:
    if status is None:
        return 128 + cancellation if cancellation is not None else 1
    code = os.waitstatus_to_exitcode(status)
    if code < 0:
        return 128 - code
    if code == 0 and cancellation is not None:
        return 128 + cancellation
    return code


def _parse(argv: list[str]) -> tuple[float, int, bytes, list[str]] | None:
    """The grace, env fd, prefix name, and command, or ``None`` on usage error.

    The grace has no default here: it is derived from the outer teardown
    grace by the caller, and a copied default would be a second place for
    that relationship to drift.
    """
    if (
        len(argv) < 8
        or argv[0] != "--cancellation-grace-seconds"
        or argv[2] != "--env-fd"
        or argv[4] != "--prefix-env"
        or argv[6] != "--"
    ):
        return None
    try:
        grace, env_fd = float(argv[1]), int(argv[3])
    except ValueError:
        return None
    if not math.isfinite(grace) or grace < 0 or env_fd <= 2 or not argv[5]:
        return None
    return grace, env_fd, os.fsencode(argv[5]), argv[7:]


def _read_step_env(env_fd: int, prefix_name: bytes) -> dict[bytes, bytes] | None:
    """The piped step environment, or ``None`` for a truncated/malformed one."""
    chunks = []
    try:
        while chunk := os.read(env_fd, 65536):
            chunks.append(chunk)
    except OSError:
        return None
    finally:
        os.close(env_fd)
    entries = b"".join(chunks).split(b"\0")
    # A complete stream ends with the empty terminator entry (and the split
    # of its final NUL): exactly two trailing empties, no empty elsewhere.
    if len(entries) < 2 or entries[-2:] != [b"", b""]:
        return None
    env: dict[bytes, bytes] = {}
    for entry in entries[:-2]:
        key, separator, value = entry.partition(b"=")
        if not key or not separator:
            return None
        env[key] = value
    if prefix_name in os.environb:
        env[prefix_name] = os.environb[prefix_name]
    return env


def run_init(argv: list[str]) -> int:
    """Run as namespace PID 1 for one step and return its exit status."""
    # Not ``main``: this is a by-path exec target for the wrapper, not a
    # package entry point (see test_cli_surface.py).
    if os.getpid() != 1:
        print("pid_namespace_init: refused: must run as namespace PID 1", file=sys.stderr)
        return 2
    parsed = _parse(argv)
    if parsed is None:
        print(_USAGE, file=sys.stderr)
        return 2
    cancellation_grace, env_fd, prefix_name, command = parsed
    pending: list[int] = []

    def record_signal(signum: int, _frame: FrameType | None) -> None:
        if signum not in pending:
            pending.append(signum)

    for signum in CANCELLATION_SIGNALS:
        signal.signal(signum, record_signal)
    # Handlers first: a cancellation during the pipe read is recorded,
    # never dropped by PID 1's unhandled-signal rule.
    step_env = _read_step_env(env_fd, prefix_name)
    if step_env is None:
        print("pid_namespace_init: step environment pipe was incomplete", file=sys.stderr)
        return 1
    # Neither a fork-to-exec handler window nor PEP 475's restarted blocking
    # wait may discard cancellation. The loop below uses nonblocking waits.
    runtime = step_env.get(b"DAGRUN_BUS_MASK_RUNTIME")
    job_ids: tuple[str, str] | None = None
    if runtime is not None:
        import importlib.util

        uid = step_env.get(b"DAGRUN_BUS_JOB_UID", b"")
        gid = step_env.get(b"DAGRUN_BUS_JOB_GID", b"")
        if not _valid_job_id(uid, uid=True) or not _valid_job_id(gid, uid=False):
            print("bus-masking-identity", file=sys.stderr)
            return 1
        job_ids = (uid.decode(), gid.decode())
        try:
            spec = importlib.util.spec_from_file_location(
                "bus_masking", os.path.join(os.path.dirname(__file__), "bus_masking.py")
            )
            if spec is None or spec.loader is None:
                print("bus-masking-loader: no spec", file=sys.stderr)
                return 1
            loaded = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(loaded)
            mod = cast(_BusMasking, loaded)
        except Exception as error:
            print(f"bus-masking-loader: {type(error).__name__}", file=sys.stderr)
            return 1
        try:
            try:
                decoded = runtime.decode()
            except UnicodeDecodeError:
                raise OSError(1, "bus-masking-path") from None
            mod.apply_mask(decoded)
        except OSError as error:
            # The mask's own name, so an operator can tell a dummy from
            # an ordinary host shape from a broken deployment.
            print(error.strerror or "bus-masking-refused", file=sys.stderr)
            return 1
        except Exception as error:
            print(f"bus-masking-loader: {type(error).__name__}", file=sys.stderr)
            return 1
    old_mask = signal.pthread_sigmask(signal.SIG_BLOCK, CANCELLATION_SIGNALS)
    try:
        primary = os.fork()
    except OSError as error:
        signal.pthread_sigmask(signal.SIG_SETMASK, old_mask)
        print(f"pid_namespace_init: cannot fork command: {error}", file=sys.stderr)
        return 1
    if primary == 0:
        for signum in CANCELLATION_SIGNALS:
            signal.signal(signum, signal.SIG_DFL)
        signal.pthread_sigmask(signal.SIG_SETMASK, old_mask)
        try:
            if job_ids is not None:
                os.execve(
                    "/usr/bin/unshare",
                    ["unshare", "--user", f"--map-user={job_ids[0]}",
                     f"--map-group={job_ids[1]}", "--", *command],
                    step_env,
                )
            os.execve(command[0], command, step_env)
        except OSError as error:
            print(
                f"pid_namespace_init: cannot execute {command[0]}: {error}",
                file=sys.stderr,
            )
            os._exit(127 if isinstance(error, FileNotFoundError) else 126)
    signal.pthread_sigmask(signal.SIG_SETMASK, old_mask)

    status: int | None = None
    cancellation: int | None = None
    shutdown_started: float | None = None
    # Whoever started the shutdown sets the grace: cancellation's longer,
    # caller-sized grace is not shortened by the primary then exiting, and
    # a primary-exit cleanup is not lengthened by a late cancellation.
    shutdown_grace = TERM_GRACE_SECONDS
    killed = False
    while True:
        status, has_children = _reap(primary, status)
        # Process a bounded snapshot even when a sender continuously signals us.
        for _ in range(len(pending)):
            cancelled_by = pending.pop(0)
            if cancellation is None:
                cancellation = cancelled_by
                print(
                    f"pid_namespace_init: cancellation signal {cancelled_by}",
                    file=sys.stderr,
                )
            if shutdown_started is None:
                shutdown_started = time.monotonic()
                shutdown_grace = cancellation_grace
            _signal_namespace(cancelled_by)
        if not has_children:
            # This is the terminal boundary: no child remains to cancel. Do
            # not lose a handler delivery after the bounded signal batch, and
            # stop accepting new cancellation while choosing the final status.
            signal.pthread_sigmask(signal.SIG_BLOCK, CANCELLATION_SIGNALS)
            if cancellation is None and pending:
                cancellation = pending[0]
                print(
                    f"pid_namespace_init: cancellation signal {cancellation}",
                    file=sys.stderr,
                )
            if status is None:
                print("pid_namespace_init: primary wait status is missing", file=sys.stderr)
                return 1
            return _exit_code(status, cancellation)
        if status is not None and shutdown_started is None:
            shutdown_started = time.monotonic()
            _signal_namespace(signal.SIGTERM)
        if shutdown_started is not None:
            elapsed = time.monotonic() - shutdown_started
            if elapsed >= shutdown_grace and not killed:
                _signal_namespace(signal.SIGKILL)
                killed = True
            if elapsed >= shutdown_grace + KILL_GRACE_SECONDS:
                print(
                    "pid_namespace_init: descendants did not reap after SIGKILL",
                    file=sys.stderr,
                )
                return _exit_code(status, cancellation) or 1
        time.sleep(POLL_SECONDS)


if __name__ == "__main__":
    raise SystemExit(run_init(sys.argv[1:]))
