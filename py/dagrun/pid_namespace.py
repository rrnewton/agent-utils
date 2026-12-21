"""Opt-in per-step PID namespaces: wrapper, preflight probe, and reporting.

With ``--pid-namespaces`` each step that did not declare a
``pid_namespace_opt_out_reason`` runs behind ``unshare --user
--map-current-user --pid --fork --mount-proc --kill-child --propagation
slave`` with :mod:`dagrun.pid_namespace_init` as namespace PID 1 and the
step command as its primary child. The confinement is signal *addressing*:
a step can no longer name -- let alone kill -- a host pid, and leftovers
die with PID 1. It is accident containment, not a security boundary; the
filesystem, network, IPC, and sockets stay shared (the mount namespace
exists only for the fresh ``/proc``, and slave propagation lets later host
mounts under shared mounts appear).

The wrapper is applied at the scheduler's base-command seam, before the
cgroup manager prefixes its self-move: the bash leader joins the step
cgroup under its host pid first, then ``exec``\\ s unshare, so the reported
step pid stays the wrapper (unshare parent) host pid -- the process-group
leader and tree root dagrun's teardown already addresses -- while pids
inside the step are small namespace pids.

Availability is proven once per run by running the exact wrapper, never
inferred from a version or a sysctl, and an explicit request that cannot
be honoured refuses the whole run: silently degrading to host processes
would run the graph without the confinement the operator asked for.

No ambient or step environment reaches a host-side process. The outer
shell (an absolute path resolved in preflight, running only the trusted
cgroup prefix's builtins and the ``exec``) and ``unshare`` start with an
*empty* environment, so no variable class needs enumerating: ``PATH``
shims, ``BASH_ENV``/``ENV``, ``SHELLOPTS``+``PS4``, exported
``BASH_FUNC_*`` functions, loader variables (``LD_*``/``DYLD_*``),
``IFS`` and friends, and ``PYTHON*`` are all absent by construction, not
by a denylist that a new name could slip past. The step's whole
environment travels instead over an inherited pipe -- never argv, so it
cannot land in the journal or ``/proc`` cmdlines -- and PID 1 installs it
only for the primary child, inside the namespace. The one name carried
back from the outer shell is the cgroup prefix's own build-jobs export,
named explicitly in the wrapper argv. The preflight probe is controlled
the same way in both editions: empty outer and piped environments, null
stdin, and the token accepted only as an exact output line.
"""

from __future__ import annotations

import fcntl
import os
import shlex
import shutil
import subprocess
import sys
import threading
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path

from dagrun.capabilities import Lane, is_enforced
from dagrun.model import Step
from dagrun.sizing import BUILD_JOBS_ENV
from dagrun.teardown import REAP_TERM_GRACE_S

__all__ = [
    "CANCELLATION_GRACE_S",
    "PidNamespaceUnavailable",
    "PidNamespaceWrapper",
    "StepEnvChannel",
    "encode_step_env",
    "pid_namespace_console_line",
    "pid_namespace_journal_fields",
    "pid_namespace_state",
    "preflight_pid_namespaces",
    "refusal_message",
]

#: How long PID 1 waits after broadcasting a cancellation signal before it
#: escalates to ``SIGKILL``. Derived, not restated: strictly past the outer
#: teardown's TERM grace (plus cushion), so dagrun's own process-group /
#: cgroup ``SIGKILL`` -- the one with reporting attached -- normally fires
#: first, and PID 1's escalation is only the backstop for a wrapper left
#: behind without its scheduler.
CANCELLATION_GRACE_S = REAP_TERM_GRACE_S + 2.0

#: Bound on the one preflight probe. A timeout is a no-result (availability
#: unknown), never a verdict that namespaces do not work.
PROBE_TIMEOUT_S = 10.0

_PROBE_TOKEN = "DAGRUN_PID_NAMESPACE_OK"
# Proves, from inside the exact wrapper, that the payload is PID 1's child
# (not PID 1), that /proc/1 exists, and that /proc is the namespace's own
# (its self pid is the payload's namespace pid, not a host pid).
_PROBE_PAYLOAD = (
    "read -r self _ < /proc/self/stat; "
    'if [ "$PPID" = 1 ] && [ "$$" != 1 ] && [ -d /proc/1 ] && [ "$self" = "$$" ]; '
    f"then echo {_PROBE_TOKEN}; "
    'else echo "pid namespace probe: ppid=$PPID pid=$$ proc_self=$self" >&2; exit 97; fi'
)

_NOT_STARTED = "no step was started and the run was not degraded to host processes"


class PidNamespaceUnavailable(Exception):
    """``--pid-namespaces`` was requested but the preflight could not prove it.

    ``detail`` is the one clause after ``unavailable:`` in the refusal;
    direct :class:`~dagrun.scheduler.Runner` callers see this exception,
    while ``run_dag_limited`` prints :func:`refusal_message` and returns a
    failed result.
    """

    def __init__(self, detail: str) -> None:
        super().__init__(detail)
        self.detail = detail


def refusal_message(detail: str) -> str:
    """The whole-run refusal for one preflight ``detail``."""
    return (
        "[scheduler] ERROR: REFUSING to run before any node starts: "
        "--pid-namespaces was requested but pid namespaces are unavailable: "
        f"{detail}; {_NOT_STARTED}"
    )


@dataclass(frozen=True)
class PidNamespaceWrapper:
    """The resolved wrapper one run's preflight proved: absolute paths only.

    Resolved once, before any step, so a step's ``env`` (a rewritten
    ``PATH`` in particular) cannot redirect the mechanism mid-run.
    """

    unshare: str
    bash: str
    python: str
    init_path: str

    def argv(self, base_cmd: str, env_fd: int, masked: bool=False) -> list[str]:
        """The exact wrapper argv running ``base_cmd`` under the resolved bash.

        ``env_fd`` is the inherited pipe PID 1 reads the step environment
        from (see :class:`StepEnvChannel`); both shells are the same
        absolute, preflight-resolved ``bash``, so a step ``PATH`` shim
        named ``bash`` runs on neither side of the boundary.
        """
        return [
            self.unshare,
            "--user",
            "--map-root-user" if masked else "--map-current-user",
            "--pid",
            "--fork",
            "--mount-proc",
            "--kill-child",
            "--propagation",
            "slave",
            "--",
            self.python,
            # Isolated, on top of the empty outer environment: PID 1 must
            # not depend on a site or user customization either. The
            # step's PYTHON* values reach only the step, over the pipe.
            "-I",
            self.init_path,
            "--cancellation-grace-seconds",
            f"{CANCELLATION_GRACE_S:g}",
            "--env-fd",
            str(env_fd),
            # The one name the trusted cgroup prefix exports after the
            # outer shell starts empty; PID 1 carries it over the piped
            # step environment. A future prefix export must be named here.
            "--prefix-env",
            BUILD_JOBS_ENV,
            "--",
            self.bash,
            "-c",
            base_cmd,
        ]

    def wrap(self, base_cmd: str, env_fd: int, masked: bool=False) -> str:
        """``base_cmd`` as a shell command that ``exec``\\ s the wrapper.

        ``exec`` keeps the spawned pid the wrapper (unshare parent) host
        pid. Every argv element is shell-quoted, the command included, so
        no step text becomes wrapper syntax, and no environment value is
        in the text at all: it travels over ``env_fd``.
        """
        return "exec " + " ".join(
            shlex.quote(part) for part in self.argv(base_cmd, env_fd, masked)
        )


def encode_step_env(env: Mapping[str, str]) -> bytes:
    """One step environment as NUL-separated ``key=value`` bytes.

    A trailing empty entry marks a complete stream, so PID 1 can refuse a
    truncated one instead of running with half an environment. Names an
    ``exec`` could never carry (empty, ``=``, NUL) refuse here, before any
    process spawns, as ``Popen`` itself would have refused them.
    """
    entries = []
    for key, value in env.items():
        raw_key, raw_value = os.fsencode(key), os.fsencode(value)
        if not raw_key or b"=" in raw_key or b"\0" in raw_key or b"\0" in raw_value:
            raise ValueError(f"illegal environment variable name or value: {key!r}")
        entries.append(raw_key + b"=" + raw_value)
    return b"\0".join(entries) + b"\0\0" if entries else b"\0"


class StepEnvChannel:
    """The inherited pipe one step's environment crosses the boundary on.

    Created when the command is wrapped (the argv names its read fd),
    delivered after the spawn from a writer thread, because an environment
    can exceed the pipe buffer while PID 1 is still starting. Both ends are
    close-on-exec in this process; ``pass_fds`` inherits only the read end,
    and PID 1 closes it before spawning the step.
    """

    def __init__(self) -> None:
        read_fd, self._write_fd = os.pipe()
        if read_fd <= 2:  # a closed standard stream must not be reused
            moved = fcntl.fcntl(read_fd, fcntl.F_DUPFD_CLOEXEC, 3)
            os.close(read_fd)
            read_fd = moved
        self.read_fd: int | None = read_fd

    def deliver(self, payload: bytes) -> None:
        """Close the parent's read end and write ``payload`` off-thread."""
        if self.read_fd is not None:
            os.close(self.read_fd)
            self.read_fd = None
        write_fd, self._write_fd = self._write_fd, -1

        def write_all() -> None:
            try:
                view = memoryview(payload)
                while view:
                    view = view[os.write(write_fd, view) :]
            except BrokenPipeError:
                pass  # the wrapper died first; its own failure is reported
            except OSError as error:
                print(f"dagrun: step environment pipe failed: {error}", file=sys.stderr)
            finally:
                os.close(write_fd)

        threading.Thread(target=write_all, daemon=True).start()

    def close(self) -> None:
        """Drop both ends (a spawn that never happened)."""
        if self.read_fd is not None:
            os.close(self.read_fd)
            self.read_fd = None
        if self._write_fd >= 0:
            os.close(self._write_fd)
            self._write_fd = -1


def _on_path(name: str) -> str | None:
    """``name`` from ``PATH``, the platform default only when it is unset.

    The same default ``shutil.which`` would use (``confstr(CS_PATH)``,
    then ``os.defpath``), but only absolute entries are searched: an empty
    entry is the current directory and a relative one (``.``, ``bin``)
    resolves against it, and a wrapper binary must never be whatever a
    checkout happens to hold. ``shutil.which`` itself requires ``X_OK``.
    A ``PATH`` set empty finds nothing.
    """
    raw = os.environ.get("PATH")
    if raw is None:
        try:
            raw = os.confstr("CS_PATH") or os.defpath
        except (AttributeError, OSError, ValueError):
            raw = os.defpath
    entries = [e for e in raw.split(os.pathsep) if os.path.isabs(e)]
    if not entries:
        return None
    return shutil.which(name, path=os.pathsep.join(entries))


def _unshare_on_path() -> str | None:
    return _on_path("unshare")


def _resolved_wrapper(unshare: str | None) -> PidNamespaceWrapper:
    if unshare is None:
        found = _unshare_on_path()
        if found is None:
            raise PidNamespaceUnavailable("unshare was not found on PATH")
        unshare = found
    bash = _on_path("bash")
    if bash is None:
        raise PidNamespaceUnavailable("bash was not found on PATH")
    python = os.path.realpath(sys.executable) if sys.executable else ""
    if not python:
        raise PidNamespaceUnavailable("unshare probe could not start: no python interpreter")
    return PidNamespaceWrapper(
        unshare=os.path.abspath(unshare),
        bash=os.path.abspath(bash),
        python=python,
        init_path=str(Path(__file__).resolve().with_name("pid_namespace_init.py")),
    )


def preflight_pid_namespaces(
    lane: Lane,
    *,
    unshare: str | None = None,
    timeout_s: float = PROBE_TIMEOUT_S,
) -> PidNamespaceWrapper:
    """Prove the exact wrapper works on this host, or raise with the detail.

    Runs once per run, only when the flag is on, before any step. The probe
    payload must show PID 1 as its parent and its own ``/proc``; an
    ``unshare`` that exits 0 without that token has proven nothing.
    ``unshare`` and ``timeout_s`` are internal test seams (no CLI or
    environment surface).
    """
    if not is_enforced("pid_namespace", lane):
        raise PidNamespaceUnavailable(
            f"the pid_namespace capability is not enforced on the {lane.value} lane"
        )
    wrapper = _resolved_wrapper(unshare)
    # Controlled identically in both editions: empty outer and piped
    # environments (ambient BASH_ENV can neither fail nor spoof the probe;
    # the payload needs only bash builtins), null stdin, exact token line.
    channel = StepEnvChannel()
    assert channel.read_fd is not None
    try:
        proc = subprocess.Popen(
            wrapper.argv(_PROBE_PAYLOAD, channel.read_fd),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env={},
            pass_fds=(channel.read_fd,),
        )
        channel.deliver(encode_step_env({}))
        stdout, stderr = proc.communicate(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
        raise PidNamespaceUnavailable(
            f"unshare probe timed out after {timeout_s:g}s "
            "(no result; availability unknown)"
        ) from None
    except OSError as error:
        channel.close()
        raise PidNamespaceUnavailable(f"unshare probe could not start: {error}") from None
    if proc.returncode != 0:
        raise PidNamespaceUnavailable(
            f"unshare probe exited {proc.returncode}: "
            f"{stderr.strip() or '<no stderr>'}"
        )
    if _PROBE_TOKEN not in stdout.splitlines():
        raise PidNamespaceUnavailable(
            "unshare probe did not prove namespace PID 1 with its own /proc "
            f"(stdout: {stdout.strip() or '<empty>'}; "
            f"stderr: {stderr.strip() or '<empty>'})"
        )
    return wrapper


def pid_namespace_state(step: Step, *, enabled: bool) -> str:
    """One step's journal state: ``namespace``, ``host-opt-out``, ``host-default``."""
    if not enabled:
        return "host-default"
    return "host-opt-out" if step.pid_namespace_opt_out_reason is not None else "namespace"


def pid_namespace_journal_fields(
    step: Step, *, enabled: bool
) -> list[tuple[str, str]]:
    """The ``step_start`` fields, the reason carried only on an opt-out."""
    state = pid_namespace_state(step, enabled=enabled)
    fields = [("pid_namespace", state)]
    if state == "host-opt-out":
        reason = step.pid_namespace_opt_out_reason
        assert reason is not None
        fields.append(("pid_namespace_opt_out_reason", reason))
    return fields


def pid_namespace_console_line(steps: Sequence[Step]) -> str:
    """The one run-start line: namespaced count and every opt-out, in cfg order."""
    opt_outs = [
        f"{step.tag} ({step.pid_namespace_opt_out_reason})"
        for step in steps
        if step.pid_namespace_opt_out_reason is not None
    ]
    namespaced = len(steps) - len(opt_outs)
    return (
        f"[scheduler] pid namespaces: {namespaced} step(s) namespaced; "
        f"opt-outs: {', '.join(opt_outs) if opt_outs else 'none'}"
    )
