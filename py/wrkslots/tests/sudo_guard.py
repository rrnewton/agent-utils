"""The test-session sudo guard (#2685 wrkslots-tests-reach-real-sudo).

The test conftests start it at import, before collection, so every subprocess
and the Rust ``wrkslotsd`` binary inherit it:

* ``WRKSLOTS_TEST_NO_SUDO=1`` marks the run. Every wrkslots sudo site then
  refuses before it runs anything (``wrkslots.privexec``), unless
  ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opts in.
* ``WRKSLOTS_TEST_SUDO_CANARY_LOG`` names this session's canary file. Every
  refusal is recorded there, and the session FAILS when it holds an entry
  written during the session, naming each one.
* With ``no_new_privs`` (py/wrkslots/tests), ``PR_SET_NO_NEW_PRIVS`` is set on
  the pytest process as a kernel backstop that no environment scrub undoes:
  setuid programs (sudo, fusermount3, newuidmap) gain no privilege in it or
  any child. A test that needs a setuid helper skips by name
  (``require_setuid_helper``). ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` leaves it off.

INTERIM (owner decision pending; liaison 1425 on #2685): inside an admitted
gate run the guard stays OFF, so gates run exactly as they did before #2685
until the owner chooses between no sudo in gates and a visible
``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opt-in in the gate's host steps. The run is
trusted only as gate.py trusts it: ``GATE_ADMISSION_RUN_ID`` names a run whose
``runs/<id>.json`` exists in the admission directory. The variable alone also
leaks into unrelated children of a running gate, and a leaked one leaves the
guard ON. Plain local test runs are guarded at once.

Every session prints one line naming the guard's state, in its terminal summary
(which ``-q`` keeps).
"""

from __future__ import annotations

import ctypes
import dataclasses
import os
import tempfile
from collections.abc import Mapping, MutableMapping
from pathlib import Path

import pytest

from wrkslots import privexec

GATE_RUN_ENV = "GATE_ADMISSION_RUN_ID"
GATE_DIR_ENV = "GATE_ADMISSION_DIR"
#: gate.py's admission directories (its state_dir): the old host-temp one while it is a
#: real directory, else the state one.
_GATE_LEGACY_DIR = Path("/tmp/dev-agent-utils-gate-admission")
_GATE_DEFAULT_DIR = Path("~/.local/state/agent-utils/gate-admission")
_PR_SET_NO_NEW_PRIVS = 38


def admitted_gate_run(environ: Mapping[str, str] | None = None) -> str | None:
    """The admitted gate run this process belongs to, trusted only as gate.py trusts it.

    ``GATE_ADMISSION_RUN_ID`` must name a run whose ``runs/<id>.json`` exists in the
    admission directory (``GATE_ADMISSION_DIR``, else the directories gate.py uses).
    """

    env = os.environ if environ is None else environ
    run = env.get(GATE_RUN_ENV, "").strip()
    if not run or "/" in run or run.startswith("."):
        return None
    configured = env.get(GATE_DIR_ENV)
    if configured:
        root = Path(configured)
    elif _GATE_LEGACY_DIR.is_dir() and not _GATE_LEGACY_DIR.is_symlink():
        root = _GATE_LEGACY_DIR
    else:
        root = _GATE_DEFAULT_DIR.expanduser()
    return run if (root / "runs" / f"{run}.json").is_file() else None


@dataclasses.dataclass
class SudoGuard:
    active: bool
    canary: Path | None = None
    owns_canary: bool = False
    start_offset: int = 0
    no_new_privs: bool = False
    gate_run: str | None = None
    opted_in: bool = False
    leaked_gate_run: str | None = None
    removed_inherited_marker: bool = False

    @classmethod
    def start(
        cls,
        *,
        no_new_privs: bool,
        environ: MutableMapping[str, str] | None = None,
    ) -> SudoGuard:
        env = os.environ if environ is None else environ
        gate_run = admitted_gate_run(env)
        if gate_run is not None:
            # INTERIM (see the module docstring): the run is exactly as before #2685, so a
            # marker or canary inherited from the shell that started the gate is removed, or
            # every sudo site would refuse while the header said OFF.
            inherited = env.pop(privexec.NO_SUDO_ENV, None) is not None
            env.pop(privexec.CANARY_ENV, None)
            return cls(active=False, gate_run=gate_run, removed_inherited_marker=inherited)
        leaked = env.get(GATE_RUN_ENV, "").strip() or None
        env[privexec.NO_SUDO_ENV] = "1"
        existing = env.get(privexec.CANARY_ENV)
        if existing:
            # A session started by another one shares its file, and reads only
            # what was written after it started.
            canary, owns = Path(existing), False
        else:
            descriptor, name = tempfile.mkstemp(prefix="wrkslots-sudo-canary-", suffix=".jsonl")
            os.close(descriptor)
            canary, owns = Path(name), True
            env[privexec.CANARY_ENV] = name
        try:
            offset = canary.stat().st_size
        except FileNotFoundError:
            offset = 0
        opted_in = env.get(privexec.ALLOW_ENV) == "1"
        applied = False
        if no_new_privs and not opted_in:
            set_no_new_privs()
            applied = True
        return cls(True, canary, owns, offset, applied, None, opted_in, leaked)

    def header(self) -> str:
        """One session-header line naming the guard's state."""

        if not self.active:
            removed = (
                f"; an inherited {privexec.NO_SUDO_ENV}=1 was removed"
                if self.removed_inherited_marker
                else ""
            )
            return (
                f"sudo guard (#2685): OFF for the gate interim (admitted gate run "
                f"{self.gate_run}); gates run as before until the owner decides{removed}"
            )
        if self.opted_in:
            state = (
                f"OFF by opt-in: {privexec.ALLOW_ENV}=1 lets every wrkslots sudo site run "
                "(the marker is set; no-new-privs is not)"
            )
        else:
            backstop = "no-new-privs set" if self.no_new_privs else "no-new-privs not set here"
            state = f"ON: every wrkslots sudo site refuses; {backstop}; canary {self.canary}"
        if self.leaked_gate_run is not None:
            state += (
                f"; {GATE_RUN_ENV}={self.leaked_gate_run} names no admitted gate run, so it "
                "is treated as leaked"
            )
        return f"sudo guard (#2685): {state}"

    def entries(self) -> list[str]:
        """The canary lines written since this session started."""

        if self.canary is None:
            return []
        try:
            with self.canary.open("rb") as stream:
                stream.seek(self.start_offset)
                text = stream.read().decode("utf-8", "replace")
        except FileNotFoundError:
            return []
        return [line for line in text.splitlines() if line.strip()]

    def cleanup(self) -> None:
        if self.owns_canary and self.canary is not None:
            self.canary.unlink(missing_ok=True)


def set_no_new_privs() -> None:
    """Set PR_SET_NO_NEW_PRIVS on this process (irrevocable; children inherit it)."""

    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(_PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl(PR_SET_NO_NEW_PRIVS) failed: {os.strerror(error)}")


def no_new_privs_active(status: Path = Path("/proc/self/status")) -> bool:
    for line in status.read_text(encoding="ascii", errors="replace").splitlines():
        if line.startswith("NoNewPrivs:"):
            return line.split()[1:] == ["1"]
    return False


def require_setuid_helper(*names: str) -> None:
    """Skip, by name, a test that needs a setuid helper while the backstop is on."""

    if no_new_privs_active():
        pytest.skip(
            f"needs setuid helper {', '.join(names)}; NNP backstop (#2685) is on in this "
            f"session; it is off inside a gate and with {privexec.ALLOW_ENV}=1"
        )


def summary_lines(entries: list[str]) -> list[str]:
    return [
        "a test reached a wrkslots sudo site; each was refused before it ran (#2685):",
        *(f"  {entry}" for entry in entries),
    ]
