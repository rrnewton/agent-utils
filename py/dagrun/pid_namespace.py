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
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from pathlib import Path

from dagrun.capabilities import Lane, is_enforced
from dagrun.model import Step
from dagrun.teardown import REAP_TERM_GRACE_S

__all__ = [
    "CANCELLATION_GRACE_S",
    "PidNamespaceUnavailable",
    "PidNamespaceWrapper",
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
    python: str
    init_path: str

    def argv(self, base_cmd: str) -> list[str]:
        """The exact wrapper argv running ``base_cmd`` under ``bash -c``."""
        return [
            self.unshare,
            "--user",
            "--map-current-user",
            "--pid",
            "--fork",
            "--mount-proc",
            "--kill-child",
            "--propagation",
            "slave",
            "--",
            self.python,
            # Isolated: PID 1 must not depend on the step's Python
            # environment, which preflight (ambient only) never saw. A
            # step PYTHONHOME would break the interpreter outright and a
            # PYTHONPATH could customize it; -I ignores both here while
            # leaving them in the environment the step itself inherits.
            "-I",
            self.init_path,
            "--cancellation-grace-seconds",
            f"{CANCELLATION_GRACE_S:g}",
            "--",
            "bash",
            "-c",
            base_cmd,
        ]

    def wrap(self, base_cmd: str, *, bash_env: str | None = None) -> str:
        """``base_cmd`` as a shell command that ``exec``\\ s the wrapper.

        ``exec`` keeps the spawned pid the wrapper (unshare parent) host
        pid. Every argv element is shell-quoted, the command included, so
        no step text becomes wrapper syntax.

        ``bash_env`` is the ``BASH_ENV`` the caller held out of the outer
        bash's environment, reintroduced quoted immediately before the
        ``exec`` so only the inner bash sources it. Both shells are
        non-interactive ``bash -c``, and ``BASH_ENV`` is the one file such
        a bash sources at startup: ``ENV`` needs an interactive POSIX
        shell, ``ZDOTDIR`` is zsh's, and POSIX mode suppresses
        ``BASH_ENV`` itself. Quoting keeps a value holding expansions
        literal until the inner bash expands it, as bash would anyway.
        """
        command = "exec " + " ".join(shlex.quote(part) for part in self.argv(base_cmd))
        if bash_env is None:
            return command
        return f"export BASH_ENV={shlex.quote(bash_env)}\n{command}"


def _unshare_on_path() -> str | None:
    """``unshare`` from ``PATH``, the platform default only when it is unset.

    The same default ``shutil.which`` would use (``confstr(CS_PATH)``,
    then ``os.defpath``), but empty entries are skipped rather than read
    as the current directory: the wrapper binary must never be whatever
    a checkout happens to hold. A ``PATH`` set empty finds nothing.
    """
    raw = os.environ.get("PATH")
    if raw is None:
        try:
            raw = os.confstr("CS_PATH") or os.defpath
        except (AttributeError, OSError, ValueError):
            raw = os.defpath
    entries = [entry for entry in raw.split(os.pathsep) if entry]
    if not entries:
        return None
    return shutil.which("unshare", path=os.pathsep.join(entries))


def _resolved_wrapper(unshare: str | None) -> PidNamespaceWrapper:
    if unshare is None:
        found = _unshare_on_path()
        if found is None:
            raise PidNamespaceUnavailable("unshare was not found on PATH")
        unshare = found
    python = os.path.realpath(sys.executable) if sys.executable else ""
    if not python:
        raise PidNamespaceUnavailable("unshare probe could not start: no python interpreter")
    return PidNamespaceWrapper(
        unshare=os.path.abspath(unshare),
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
    try:
        probe = subprocess.run(
            wrapper.argv(_PROBE_PAYLOAD),
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=False,
        )
    except subprocess.TimeoutExpired:
        raise PidNamespaceUnavailable(
            f"unshare probe timed out after {timeout_s:g}s "
            "(no result; availability unknown)"
        ) from None
    except OSError as error:
        raise PidNamespaceUnavailable(f"unshare probe could not start: {error}") from None
    if probe.returncode != 0:
        raise PidNamespaceUnavailable(
            f"unshare probe exited {probe.returncode}: "
            f"{probe.stderr.strip() or '<no stderr>'}"
        )
    if _PROBE_TOKEN not in probe.stdout:
        raise PidNamespaceUnavailable(
            "unshare probe did not prove namespace PID 1 with its own /proc "
            f"(stdout: {probe.stdout.strip() or '<empty>'}; "
            f"stderr: {probe.stderr.strip() or '<empty>'})"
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
