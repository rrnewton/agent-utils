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
gate run the guard stays OFF, so the production sudo sites a gate's host
steps reach still run until the owner chooses between no sudo in gates and a visible
``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opt-in in the gate's host steps. The run is
trusted only as gate.py trusts it: ``GATE_ADMISSION_RUN_ID`` names a run whose
``runs/<id>.json`` exists in the admission directory. The variable alone also
leaks into unrelated children of a running gate, and a leaked one leaves the
guard ON. Plain local test runs are guarded at once.

Every session prints one line naming the guard's state, in its terminal summary
(which ``-q`` keeps).

Slice 2 adds the validation-exclusion fixture's branch decision
(``validation_exclusion_mapped_root``). Euid alone never proves a mapped
namespace, because a root-created namespace can map host uid 0 too, so the
fixture reads ``/proc/self/uid_map`` strictly and believes namespace root
only when euid is 0 inside and no row maps host uid 0. The sudo branch an
ordinary identity-namespace user would take runs only with the opt-in;
without it the case skips by name outside a gate and fails inside an
admitted one, on the #2465 pattern.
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
            # INTERIM (see the module docstring): the guard stays off in a gate, so a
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
                f"{self.gate_run}); production sudo sites still run in host steps, and the "
                f"exclusion fixture still needs a proven mapping{removed}"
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


# ---- slice 2: the validation-exclusion fixture picks a proven branch -----------------------

_UID_MAP = Path("/proc/self/uid_map")
#: The kernel's identity map. This is the same single row the product's
#: ``_has_identity_user_namespace`` accepts, and it's the only map in which
#: the sudo branch's root-owned executable check can pass at all.
_IDENTITY_UID_MAP = ((0, 0, (1 << 32) - 1),)


class UidMapRefusal(AssertionError):
    """A uid_map that won't parse, or that proves neither fixture branch (#2685)."""


def parse_uid_map(path: Path = _UID_MAP) -> tuple[tuple[int, int, int], ...]:
    """``path`` as (inside, host, length) rows, refusing anything the kernel wouldn't write.

    The parser stays stricter than the kernel's usual output on purpose,
    because the fixture acts on what it reads: it treats this process as
    namespace root and runs root commands directly. A row it can't judge
    exactly therefore refuses rather than degrading into a guess. That
    covers an unreadable or non-ASCII file, a blank line, a row without
    three plain decimal fields, a range that leaves the 32-bit uid space,
    and rows that overlap on either side. An empty file parses as no rows,
    since a namespace whose map nobody wrote yet really looks like that;
    the branch decision refuses it, because no row covers the euid.
    """

    try:
        text = path.read_text(encoding="ascii")
    except (OSError, UnicodeError) as exc:
        raise UidMapRefusal(f"#2685: cannot read the user-namespace uid_map {path}: {exc}") from exc
    rows: list[tuple[int, int, int]] = []
    for number, line in enumerate(text.splitlines(), start=1):
        fields = line.split()
        if len(fields) != 3 or any(
            not field or any(not "0" <= char <= "9" for char in field) for field in fields
        ):
            raise UidMapRefusal(
                f"#2685: the user-namespace uid_map {path} is malformed at line {number}: "
                "a row is three plain decimal fields, and nothing ran"
            )
        try:
            inside, host, length = (int(field) for field in fields)
        except ValueError as exc:  # a field past Python's digit limit
            raise UidMapRefusal(
                f"#2685: the user-namespace uid_map {path} is malformed at line {number}: {exc}"
            ) from exc
        if length <= 0 or inside + length > 1 << 32 or host + length > 1 << 32:
            raise UidMapRefusal(
                f"#2685: the user-namespace uid_map {path} is out of range at line {number}: "
                f"{inside} {host} {length} leaves the uid space, and nothing ran"
            )
        rows.append((inside, host, length))
    for side, index in (("inside", 0), ("host", 1)):
        ordered = sorted(rows, key=lambda row: row[index])
        for earlier, later in zip(ordered, ordered[1:]):
            if earlier[index] + earlier[2] > later[index]:
                raise UidMapRefusal(
                    f"#2685: the user-namespace uid_map {path} overlaps on the {side} side: "
                    f"{earlier} and {later}, and nothing ran"
                )
    return tuple(rows)


def validation_exclusion_mapped_root(
    case: str,
    *,
    uid_map_path: Path = _UID_MAP,
    euid: int | None = None,
    environ: Mapping[str, str] | None = None,
) -> bool:
    """Whether ``case``'s fixture runs as proven namespace root, or through sudo.

    True means the mapping proves it: euid 0 inside, a row covering inside
    uid 0, and no row mapping host uid 0 anywhere. The last clause is the
    load-bearing one. A namespace that maps host root to some other inside
    uid still gives its root the capabilities to assume that uid, so it's
    not a safe place to run root commands directly, however ordinary its
    euid looks.

    False means the sudo branch, which only an ordinary user in the
    identity namespace can take, and only with ``WRKSLOTS_ALLOW_ROOT_TESTS=1``.
    Without the opt-in this doesn't return at all: it skips ``case`` by name
    outside a gate, and it fails inside an admitted gate run, where the
    namespace shards are where this fixture belongs and a skip would lose
    the case quietly. Gate membership is ``admitted_gate_run``, so a leaked
    run id skips with the leak named instead of failing a local run.

    Everything else refuses. Host root, a map carrying host uid 0, a
    nonidentity namespace without root inside, and an euid no row covers
    prove neither branch, and the opt-in doesn't rescue them, because the
    product's root command trusts executables only in the identity
    namespace. Parse errors refuse in every environment.
    """

    env = os.environ if environ is None else environ
    effective = os.geteuid() if euid is None else euid
    rows = parse_uid_map(uid_map_path)
    covering = [row for row in rows if row[0] <= effective < row[0] + row[2]]
    if effective < 0 or not covering:
        raise UidMapRefusal(
            f"#2685: {case}: euid {effective} is covered by no row of {uid_map_path} "
            f"{rows}, so the validation exclusion fixture can prove neither branch; "
            "nothing ran"
        )
    if effective == 0 and all(not host <= 0 < host + length for _in, host, length in rows):
        return True
    if rows == _IDENTITY_UID_MAP and effective != 0:
        if env.get(privexec.ALLOW_ENV) == "1":
            return False
        problem = (
            "the validation exclusion fixture would run real sudo for an ordinary "
            f"identity-namespace user (euid {effective}), and {privexec.ALLOW_ENV}=1 "
            "is the only opt-in for that branch"
        )
        gate_run = admitted_gate_run(env)
        if gate_run is not None:
            pytest.fail(
                f"#2685: {case}: inside an admitted gate run ({gate_run}) this case "
                f"must run in a namespace shard, never skip: {problem}",
                pytrace=False,
            )
        leaked = env.get(GATE_RUN_ENV, "").strip()
        note = (
            f"; {GATE_RUN_ENV}={leaked} names no admitted gate run, so it is leaked"
            if leaked
            else ""
        )
        pytest.skip(
            f"#2685: {case}: {problem}; coverage lost in this run, and the "
            f"namespace shards keep it{note}"
        )
    raise UidMapRefusal(
        f"#2685: {case}: {uid_map_path} {rows} with euid {effective} proves neither "
        "mapped namespace root (euid 0 inside, no row mapping host uid 0) nor an "
        "ordinary user in the initial identity namespace; nothing ran, and "
        f"{privexec.ALLOW_ENV}=1 doesn't change that"
    )


def summary_lines(entries: list[str]) -> list[str]:
    return [
        "a test reached a wrkslots sudo site; each was refused before it ran (#2685):",
        *(f"  {entry}" for entry in entries),
    ]
