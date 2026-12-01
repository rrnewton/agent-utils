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

INTERIM (owner decision pending; liaison 1425 on #2685): inside a gate
(``GATE_ADMISSION_RUN_ID`` set) the guard stays OFF, so gates run exactly as
they did before #2685 until the owner chooses between no sudo in gates and a
visible ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opt-in in the gate's host steps. Plain
local test runs are guarded at once.
"""

from __future__ import annotations

import ctypes
import dataclasses
import os
import tempfile
from collections.abc import MutableMapping
from pathlib import Path

import pytest

from wrkslots import privexec

GATE_RUN_ENV = "GATE_ADMISSION_RUN_ID"
_PR_SET_NO_NEW_PRIVS = 38


@dataclasses.dataclass
class SudoGuard:
    active: bool
    canary: Path | None = None
    owns_canary: bool = False
    start_offset: int = 0
    no_new_privs: bool = False

    @classmethod
    def start(
        cls,
        *,
        no_new_privs: bool,
        environ: MutableMapping[str, str] | None = None,
    ) -> SudoGuard:
        env = os.environ if environ is None else environ
        if env.get(GATE_RUN_ENV, "").strip():
            return cls(active=False)  # INTERIM: see the module docstring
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
        applied = False
        if no_new_privs and env.get(privexec.ALLOW_ENV) != "1":
            set_no_new_privs()
            applied = True
        return cls(True, canary, owns, offset, applied)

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
