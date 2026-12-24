"""A stand-in for the ``herdr`` command line, for the herdr-run end-to-end differential.

The differential installs a copy of this file as ``<account home>/.local/bin/fake_herdr.py``,
and beside it, as ``<account home>/.local/bin/herdr`` -- one of the fixed places both editions
look for Herdr -- a ``/bin/sh`` launcher (``LAUNCHER`` in ``cross/herdr_differential.py``). It
makes that directory the account home with the preloaded shim beside this file, so both editions
talk to the fake exactly as they talk to a real Herdr: through the production client, by absolute
path, with ``PATH`` removed. Nothing here is ever started from a real account home, and it never
starts a server.

The launcher reads what the call was handed before any interpreter can change it -- its ignored
signals (a Python interpreter ignores SIGPIPE and SIGXFSZ for itself as it starts, and a launcher in
front of one may ignore more) and its environment, entry by entry, as the kernel holds it -- and
passes both on in ``HERDR_E2E_HANDED_SIGNALS`` (the ``SigIgn`` mask) and
``HERDR_E2E_HANDED_ENVIRON`` (the raw entries, NUL-separated, in hexadecimal).

State lives in ``<account home>/herdr-state/``:

* ``state.json``: workspaces, tabs, and panes, each pane with the PID and start time of a
  ``sleep`` process that stands in for its shell, so ``/proc`` evidence (start ticks, liveness)
  is real;
* ``calls.jsonl``: one JSON object per call: ``argv``, the arguments; ``environ``, the entries it
  was handed, in order, exactly (bytes that are not UTF-8 as surrogate escapes); and
  ``ignored_signals``, the signals it was handed ignored;
* ``behaviour.json``, read on every call, which a case writes to make this Herdr misbehave:

  ``fail``       {"<two words>": "message"}: exit 3 with ``message`` on stderr
  ``raw``        {"<two words>": "text"}: exit 0 writing ``text`` instead of the real reply
  ``busy``       true, or a list of pane IDs, whose foreground is not their shell
  ``fg_name``    the foreground process name ``process-info`` reports (default ``bash``)
  ``pane_text``  what ``pane read`` prints (default ``user@host:~$ `` and a newline)
  ``pane_path``  ``PATH`` for commands ``pane run`` executes (default ``/usr/bin:/bin``)

``<two words>`` is the subcommand and its verb, ``workspace list`` or ``pane run``; ``status``
stands alone. Every process this fake starts is recorded in ``state.json`` under ``processes``, as
``[pid, start ticks]``, so the harness can end it when the case is over -- and only it: a PID whose
start time no longer matches has been given to another process, which nothing here touches.

A fake only proves what it refuses, so this one judges the whole call before it acts. The line has
to be one the production clients send -- the same commands, options and positionals, in any option
order and either ``--name value`` or ``--name=value`` -- because a call with a dropped argument, a
missing ``--cwd`` or an option nobody knows is an edition bug the differential exists to catch, not
one to answer around. ``fail`` and ``raw`` still win over the session itself, since a server that
is failing doesn't judge whether a pane exists, but they don't win over a malformed line. Without
them, the session answers as a session: a workspace, tab or pane that isn't there can't be listed,
created in, renamed, closed, read or run in, which is what ``pane get`` and the in-memory fake in
``py/tests/herdr_fake.py`` already said. ``pane list --workspace`` for a workspace that isn't there
stays an empty listing, as it is there too. The behaviour file, the state this fake wrote and what
the launcher handed it are judged the same way, because a typo'd behaviour key otherwise leaves a
case thinking it made a pane busy when it didn't. A line or file it can't judge exits 2 without
acting, a missing workspace, tab or pane exits 1, and a configured failure keeps exit 3.

Only a call that changes the session writes it back, and it establishes the save channel -- the
temporary file beside ``state.json``, never a symlink's destination -- after the session has
judged the call and before anything starts or stops. A disk that can't keep the state therefore
refuses the call in the ordinary deterministic cases instead of leaking a process nothing recorded,
while a read-only, refused, failing or lying call doesn't conjure or rewrite a state file at all.
That isn't transactionality: a write can still fail part-way through, in which case the processes
that call started are ended, and a shell a close already killed can't be unkilled.
"""

from __future__ import annotations

import fcntl
import json
import os
import re
import shutil
import stat
import subprocess
import sys
from collections.abc import Callable
from typing import NamedTuple

ACCOUNT_HOME = os.path.dirname(os.path.dirname(os.path.dirname(os.path.realpath(__file__))))
STATE_DIRECTORY = os.path.join(ACCOUNT_HOME, "herdr-state")
STATE = os.path.join(STATE_DIRECTORY, "state.json")
CALLS = os.path.join(STATE_DIRECTORY, "calls.jsonl")
BEHAVIOUR = os.path.join(STATE_DIRECTORY, "behaviour.json")
QUIET_PATH = "/usr/bin:/bin"
#: A busy pane's foreground process group is its shell's PID plus this.
FOREGROUND_OFFSET = 2_000_000_000
#: Every command the production clients send, as the behaviour file names it.
COMMANDS = (
    "status",
    "workspace list",
    "workspace create",
    "tab list",
    "tab create",
    "tab rename",
    "tab close",
    "pane list",
    "pane get",
    "pane process-info",
    "pane read",
    "pane run",
)
#: A document this fake wrote, or a case wrote for it, never comes near this.
MAX_DOCUMENT_BYTES = 4 * 1024 * 1024


def _no_duplicates(pairs: list[tuple[str, object]]) -> dict[str, object]:
    document: dict[str, object] = {}
    for key, value in pairs:
        if key in document:
            raise ValueError(f"duplicate key {key!r}")
        document[key] = value
    return document


def _load(path: str) -> dict[str, object]:
    """The JSON object in ``path``, or ``{}`` where there is no file yet.

    A present file that isn't that object refuses the call. Reading it as a default would let a
    case run against a session or a behaviour nobody wrote, and a pipe or a directory would hang
    or trace back where the client is waiting for an answer it can judge.
    """
    name = os.path.basename(path)
    try:
        info = os.lstat(path)
    except FileNotFoundError:
        return {}
    except OSError as error:
        raise ValueError(f"{name} can't be read: {error}") from error
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"{name} isn't a regular file")
    if info.st_size > MAX_DOCUMENT_BYTES:
        raise ValueError(f"{name} is larger than {MAX_DOCUMENT_BYTES} bytes")
    try:
        with open(path, "rb") as handle:
            payload = handle.read(MAX_DOCUMENT_BYTES + 1)
    except OSError as error:
        raise ValueError(f"{name} can't be read: {error}") from error
    if len(payload) > MAX_DOCUMENT_BYTES:
        raise ValueError(f"{name} is larger than {MAX_DOCUMENT_BYTES} bytes")
    try:
        loaded: object = json.loads(
            payload.decode("utf-8"),
            object_pairs_hook=_no_duplicates,
            parse_constant=_refuse_constant,
        )
    except RecursionError as error:
        # Fifty thousand nested arrays sit comfortably inside the size bound, and the parser
        # gives up on them with its own stack rather than a ValueError.
        raise ValueError(f"{name} is nested too deep to judge") from error
    except ValueError as error:
        raise ValueError(f"{name} isn't one JSON object: {error}") from error
    if not isinstance(loaded, dict) or not all(isinstance(key, str) for key in loaded):
        raise ValueError(f"{name} isn't one JSON object")
    return {str(key): value for key, value in loaded.items()}


def _refuse_constant(name: str) -> object:
    raise ValueError(f"{name} isn't JSON")


def _text(value: object, where: str, *, empty: bool = False) -> str:
    if not isinstance(value, str) or (not value and not empty):
        raise ValueError(f"{where} has to be {'a string' if empty else 'a nonempty string'}")
    return value


def _count(value: object, where: str, *, least: int = 0) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < least:
        raise ValueError(f"{where} has to be an integer of at least {least}")
    return value


def _entries(
    state: dict[str, object], key: str, fields: tuple[str, ...]
) -> list[dict[str, object]]:
    value = state.get(key, [])
    if not isinstance(value, list):
        raise ValueError(f"state.json {key} has to be a list")
    entries: list[dict[str, object]] = []
    for entry in value:
        if not isinstance(entry, dict) or set(entry) != set(fields):
            raise ValueError(f"state.json {key} entry has to hold exactly {', '.join(fields)}")
        entries.append({str(name): item for name, item in entry.items()})
    identifiers = [_text(entry["id"], f"state.json {key} id") for entry in entries]
    if len(set(identifiers)) != len(identifiers):
        raise ValueError(f"state.json {key} names one id twice")
    return entries


def _identifier(value: str, prefix: str, where: str) -> None:
    """An ID in the one form this fake mints it: ``prefix`` and a count starting at one."""
    if not re.fullmatch(rf"{re.escape(prefix)}[1-9][0-9]*", value):
        raise ValueError(f"state.json {where} {value!r} isn't an id this fake mints")


def _judge_state(state: dict[str, object]) -> None:
    """Refuse state this fake couldn't have written, before a process starts on it.

    The relationships are the point, not the fields alone: every tab holds exactly the one pane
    it was created with, a live pane's shell agrees with the kept shell record and appears in
    ``processes`` with its own start ticks, and a closed pane's record still names a workspace
    here and a recorded process. Every workspace keeps at least that record, since its root pane
    was created with it and closing a tab doesn't erase the shell. Counters may still fall
    behind the session, because ``_fresh`` exists for exactly that case and a judge that refused
    it would make the defence unreachable.
    """
    known = {"workspaces", "tabs", "panes", "counters", "processes", "shells"}
    if set(state) - known:
        raise ValueError(f"state.json holds {sorted(set(state) - known)}, which nothing writes")
    workspaces = _entries(state, "workspaces", ("id", "label"))
    tabs = _entries(state, "tabs", ("id", "workspace", "label"))
    panes = _entries(state, "panes", ("id", "tab", "workspace", "shell", "shell_start"))
    for entry in workspaces + tabs:
        _text(entry["label"], "state.json label")
    workspace_ids = {str(entry["id"]) for entry in workspaces}
    for workspace in workspace_ids:
        _identifier(workspace, "w", "workspace")
    tab_ids = set()
    for entry in tabs:
        if _text(entry["workspace"], "state.json tab workspace") not in workspace_ids:
            raise ValueError(f"state.json tab {entry['id']!r} names no workspace here")
        _identifier(str(entry["id"]), f"{entry['workspace']}:t", "tab")
        tab_ids.add(str(entry["id"]))
    for entry in panes:
        if _text(entry["tab"], "state.json pane tab") not in tab_ids:
            raise ValueError(f"state.json pane {entry['id']!r} names no tab here")
        if _text(entry["workspace"], "state.json pane workspace") not in workspace_ids:
            raise ValueError(f"state.json pane {entry['id']!r} names no workspace here")
        owner = next(tab for tab in tabs if tab["id"] == entry["tab"])
        if entry["workspace"] != owner["workspace"]:
            raise ValueError(f"state.json pane {entry['id']!r} isn't in its tab's workspace")
        _identifier(str(entry["id"]), f"{entry['workspace']}:p", "pane")
        _count(entry["shell"], "state.json pane shell", least=1)
        if entry["shell_start"] is not None:
            _count(entry["shell_start"], "state.json pane shell_start")
    counters = state.get("counters", {})
    if not isinstance(counters, dict) or set(counters) - {"workspace", "tab", "pane"}:
        raise ValueError("state.json counters has to name only workspace, tab and pane")
    for kind, value in counters.items():
        _count(value, f"state.json counters {kind}")
    processes = state.get("processes", [])
    if not isinstance(processes, list):
        raise ValueError("state.json processes has to be a list")
    for process in processes:
        if not isinstance(process, list) or len(process) != 2:
            raise ValueError("state.json processes entry has to be [pid, start ticks]")
        _count(process[0], "state.json processes pid", least=1)
        if process[1] is not None:
            _count(process[1], "state.json processes start ticks")
    shells = state.get("shells", {})
    if not isinstance(shells, dict):
        raise ValueError("state.json shells has to be an object")
    for pane, pid in shells.items():
        _text(pane, "state.json shells pane")
        _count(pid, "state.json shells pid", least=1)
    if (processes or shells) and not workspaces:
        raise ValueError("state.json records processes for a session with no workspace")
    for entry in tabs:
        held = [pane for pane in panes if pane["tab"] == entry["id"]]
        if len(held) != 1:
            raise ValueError(
                f"state.json tab {entry['id']!r} holds {len(held)} panes, not the one it was "
                "created with"
            )
    recorded = {(int(str(process[0])), process[1]) for process in processes}
    recorded_pids = {pid for pid, _ in recorded}
    for pane, pid in shells.items():
        shell_owner = str(pane).partition(":")[0]
        if shell_owner not in workspace_ids:
            raise ValueError(f"state.json shells pane {pane!r} names no workspace here")
        _identifier(str(pane), f"{shell_owner}:p", "shells pane")
        if pid not in recorded_pids:
            raise ValueError(f"state.json shells pane {pane!r} has no recorded process")
    for workspace in workspace_ids:
        if not any(str(pane).startswith(f"{workspace}:") for pane in shells):
            raise ValueError(f"state.json workspace {workspace!r} keeps no shell record")
    for entry in panes:
        if shells.get(str(entry["id"])) != entry["shell"]:
            raise ValueError(f"state.json pane {entry['id']!r} doesn't agree with its shell record")
        if (int(str(entry["shell"])), entry["shell_start"]) not in recorded:
            raise ValueError(f"state.json pane {entry['id']!r} has no recorded shell process")


def _judge_behaviour(behaviour: dict[str, object]) -> None:
    """Refuse a behaviour a case didn't mean, a typo'd key above all."""
    known = {"fail", "raw", "busy", "fg_name", "pane_text", "pane_path"}
    if set(behaviour) - known:
        raise ValueError(
            f"behaviour.json holds {sorted(set(behaviour) - known)}; it takes "
            f"{', '.join(sorted(known))}"
        )
    named: dict[str, dict[str, object]] = {}
    for key in ("fail", "raw"):
        value = behaviour.get(key, {})
        if not isinstance(value, dict):
            raise ValueError(f"behaviour.json {key} has to be an object")
        for words, text in value.items():
            if words not in COMMANDS:
                raise ValueError(f"behaviour.json {key} names {words!r}, which isn't a command")
            _text(text, f"behaviour.json {key} {words!r}", empty=True)
        named[key] = {str(words): text for words, text in value.items()}
    both = sorted(set(named["fail"]) & set(named["raw"]))
    if both:
        raise ValueError(f"behaviour.json both fails and answers {both}; pick one")
    busy = behaviour.get("busy", False)
    if not isinstance(busy, bool):
        if not isinstance(busy, list):
            raise ValueError("behaviour.json busy has to be a boolean or a list of pane IDs")
        panes = [_text(pane, "behaviour.json busy pane") for pane in busy]
        if len(set(panes)) != len(panes):
            raise ValueError("behaviour.json busy names one pane twice")
    if "fg_name" in behaviour:
        _text(behaviour["fg_name"], "behaviour.json fg_name")
    if "pane_text" in behaviour:
        _text(behaviour["pane_text"], "behaviour.json pane_text", empty=True)
    if "pane_path" in behaviour:
        _text(behaviour["pane_path"], "behaviour.json pane_path")


def _open_own(path: str, flags: int) -> int:
    """Open one of this fake's own files, refusing anything that isn't a regular file.

    ``O_NOFOLLOW`` alone doesn't say that. A FIFO at the temporary path or the call log blocks a
    writer until a reader arrives -- a read-only ``status`` included -- while a reader already
    attached lets the rename succeed and replaces ``state.json`` with the FIFO itself, and a
    FIFO at the lock is quietly accepted because ``O_RDWR`` doesn't block on one. So the open is
    nonblocking and the descriptor itself is judged, which is also what catches a path swapped
    after the first look. That look comes first only so the answer doesn't depend on whether
    somebody happens to be reading: without it, a FIFO with no reader would refuse as a missing
    device rather than as what it is.
    """
    name = os.path.basename(path)
    try:
        present: os.stat_result | None = os.lstat(path)
    except FileNotFoundError:
        present = None
    if present is not None and not stat.S_ISREG(present.st_mode):
        raise OSError(f"{name} isn't a regular file")
    descriptor = os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise OSError(f"{name} isn't a regular file")
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


class _SaveUnavailable(Exception):
    """The state can't be kept, found before the call it would have recorded acts."""


class _PendingSave:
    """The temporary file one mutating call will replace ``state.json`` with.

    ``establish`` runs after the session judges the call and before anything starts or stops, so
    a temporary path that's a directory, a symlink, a FIFO or otherwise unwritable refuses the call
    rather than leaking a process nothing recorded. A leftover regular temporary file from a
    crashed call is truncated, since the lock makes it this call's to reuse, while a symlink is
    never followed and never removed here: the fake didn't put it there.
    """

    def __init__(self) -> None:
        self.temporary = STATE + ".tmp"
        self.descriptor: int | None = None
        self.identity: tuple[int, int] | None = None

    def establish(self) -> None:
        if self.descriptor is not None:
            return
        try:
            self.descriptor = _open_own(
                self.temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC
            )
            info = os.fstat(self.descriptor)
        except OSError as error:
            self.discard()
            raise _SaveUnavailable(str(error)) from error
        self.identity = (info.st_dev, info.st_ino)

    def commit(self, state: dict[str, object]) -> None:
        assert self.descriptor is not None
        descriptor, self.descriptor = self.descriptor, None
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            json.dump(state, handle, indent=1, sort_keys=True)
        os.replace(self.temporary, STATE)
        self.identity = None

    def discard(self) -> None:
        """Close and remove only the temporary file this call opened, while it's still that file."""
        if self.descriptor is not None:
            os.close(self.descriptor)
            self.descriptor = None
        if self.identity is None:
            return
        try:
            info = os.lstat(self.temporary)
        except OSError:
            return
        if (info.st_dev, info.st_ino) == self.identity:
            try:
                os.unlink(self.temporary)
            except OSError:
                pass
        self.identity = None


def _end_started(state: dict[str, object], already: int) -> None:
    """End the process groups a failed call started, each only while its leader is still itself.

    Everything this fake starts gets a session of its own, so the recorded PID is also the group:
    ending the group takes a command's own children with it, where they haven't left the group.
    A leader that already exited proves nothing about the group, so that case stays a residual
    rather than a signal sent on a number.
    """
    processes = state.get("processes", [])
    assert isinstance(processes, list)
    for process in processes[already:]:
        pid, started = int(str(process[0])), process[1]
        if started is None or start_ticks(pid) != started:
            continue
        try:
            os.killpg(pid, 9)
        except OSError:
            _kill_if_same(pid, started)


def start_ticks(pid: int) -> int | None:
    """When ``pid`` started, in clock ticks since boot (field 22 of ``/proc/<pid>/stat``)."""
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8", errors="surrogateescape") as handle:
            fields = handle.read().rsplit(") ", 1)[-1].split()
    except OSError:
        return None
    try:
        return int(fields[19])
    except (IndexError, ValueError):
        return None


def _spawn(
    state: dict[str, object], argv: list[str], environment: dict[str, str]
) -> tuple[int, int | None]:
    """Start ``argv`` in a session of its own; record it, with its start time, in ``state``."""
    process = subprocess.Popen(
        argv,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
        close_fds=True,
        env=environment,
        cwd="/",
    )
    # Not yet reaped, whether it is still running or has already exited, so this is its own entry.
    started = start_ticks(process.pid)
    processes = state.setdefault("processes", [])
    assert isinstance(processes, list)
    processes.append([process.pid, started])
    return process.pid, started


def _kill_if_same(pid: int, started: object) -> None:
    """SIGKILL ``pid`` only while it is still the process that started at ``started``."""
    if started is not None and start_ticks(pid) == started:
        try:
            os.kill(pid, 9)
        except OSError:
            pass


def _shell_stand_in(state: dict[str, object]) -> tuple[int, int | None]:
    sleep = shutil.which("sleep", path=QUIET_PATH) or "/bin/sleep"
    return _spawn(state, [sleep, "86400"], {"PATH": QUIET_PATH})


def _next(state: dict[str, object], kind: str) -> int:
    counters = state.setdefault("counters", {})
    assert isinstance(counters, dict)
    counters[kind] = int(counters.get(kind, 0)) + 1
    return int(counters[kind])


class _Shape(NamedTuple):
    """One command's line: how many positionals, and which options and flags it takes."""

    positionals: int
    required: tuple[str, ...] = ()
    optional: tuple[str, ...] = ()
    required_flags: tuple[str, ...] = ()


#: The lines the Python and Rust clients send (``py/herdr_run/client.py``, the Rust
#: ``client.rs`` beside it). Option order and ``--name=value`` stay free, because a real
#: command line takes both and the differential already compares the argv itself.
_SHAPES = {
    "status": _Shape(0, required_flags=("--json",)),
    "workspace list": _Shape(0),
    "workspace create": _Shape(0, ("--label", "--cwd"), required_flags=("--no-focus",)),
    "tab list": _Shape(0, ("--workspace",)),
    "tab create": _Shape(0, ("--workspace", "--label", "--cwd"), required_flags=("--no-focus",)),
    "tab rename": _Shape(2),
    "tab close": _Shape(1),
    "pane list": _Shape(0, optional=("--workspace",)),
    "pane get": _Shape(1),
    "pane process-info": _Shape(0, ("--pane",)),
    "pane read": _Shape(1, ("--source",), ("--lines",)),
    "pane run": _Shape(2),
}


def _refused(words: str, why: str) -> Reply:
    shape = _SHAPES.get(words)
    if shape is None:
        return Reply(2, "", f"fake herdr: {why}; it takes {', '.join(COMMANDS)}\n")
    parts = [words]
    parts += ["ARG"] * shape.positionals
    parts += [f"{name} VALUE" for name in shape.required]
    parts += [f"[{name} VALUE]" for name in shape.optional]
    parts += list(shape.required_flags)
    return Reply(2, "", f"fake herdr: {why}\nusage: herdr {' '.join(parts)}\n")


def _parse(args: list[str]) -> tuple[str, list[str], dict[str, str]]:
    """Judge the whole line, or raise the refusal as a ``Reply``.

    A command with no options takes its positionals verbatim, so a label or a shell line that
    starts with dashes still arrives as itself.
    """
    words = "status" if args[:1] == ["status"] else " ".join(args[:2])
    shape = _SHAPES.get(words)
    if shape is None:
        raise _refused(words, f"unknown command {args!r}")
    rest = args[1:] if words == "status" else args[2:]
    takes_options = bool(shape.required or shape.optional or shape.required_flags)
    positionals: list[str] = []
    options: dict[str, str] = {}
    seen_flags: set[str] = set()
    index = 0
    while index < len(rest):
        token = rest[index]
        index += 1
        if not takes_options or not token.startswith("--"):
            positionals.append(token)
            continue
        name, joined, value = token.partition("=")
        if name in shape.required_flags:
            if joined:
                raise _refused(words, f"{name} takes no value")
            if name in seen_flags:
                raise _refused(words, f"{name} appears twice")
            seen_flags.add(name)
            continue
        if name not in shape.required and name not in shape.optional:
            raise _refused(words, f"{words} doesn't take {name}")
        if name in options:
            raise _refused(words, f"{name} appears twice")
        if not joined:
            if index >= len(rest):
                raise _refused(words, f"{name} needs a value")
            value = rest[index]
            index += 1
        options[name] = value
    if len(positionals) != shape.positionals:
        raise _refused(
            words, f"{words} takes {shape.positionals} argument(s), not {len(positionals)}"
        )
    for name in shape.required:
        if name not in options:
            raise _refused(words, f"{words} needs {name}")
    for name in shape.required_flags:
        if name not in seen_flags:
            raise _refused(words, f"{words} needs {name}")
    if any(not value for value in positionals) or any(not value for value in options.values()):
        raise _refused(words, f"{words} doesn't take an empty argument")
    lines = options.get("--lines")
    if lines is not None and not re.fullmatch(r"(?=.{1,9}$)0*[1-9][0-9]*", lines):
        raise _refused(words, "--lines has to be a positive decimal number of at most 9 digits")
    return words, positionals, options


class Reply(Exception):
    def __init__(self, status: int, stdout: str = "", stderr: str = "") -> None:
        super().__init__(status)
        self.status = status
        self.stdout = stdout
        self.stderr = stderr


def _result(document: object) -> Reply:
    return Reply(0, json.dumps({"result": document}) + "\n")




def _fresh(state: dict[str, object], kind: str, prefix: str, taken: set[str]) -> str:
    """The next ID of ``kind`` that nothing here already carries.

    The counters are this fake's own, but an ID is never worth reusing: the harness keeps a
    closed pane's shell under its ID, so a counter that fell behind the session would hand a
    new pane an old pane's name and overwrite that record.
    """
    while True:
        candidate = f"{prefix}{_next(state, kind)}"
        if candidate not in taken:
            return candidate


def _new_pane(state: dict[str, object], workspace: str, tab: str) -> str:
    panes = state.setdefault("panes", [])
    shells = state.setdefault("shells", {})
    assert isinstance(panes, list) and isinstance(shells, dict)
    taken = {str(entry["id"]) for entry in panes} | {str(pane) for pane in shells}
    pane = _fresh(state, "pane", f"{workspace}:p", taken)
    shell, shell_start = _shell_stand_in(state)
    panes.append(
        {"id": pane, "tab": tab, "workspace": workspace, "shell": shell, "shell_start": shell_start}
    )
    # Kept after the pane closes, so the harness can still name the PID wherever it appears.
    shells[pane] = shell
    return pane


def handle(
    args: list[str],
    state: dict[str, object],
    behaviour: dict[str, object],
    before_mutation: Callable[[], None],
) -> Reply:
    """Answer one call, establishing the save channel before a mutating call acts.

    ``before_mutation`` runs only once the session has accepted the call -- the line parsed, no
    configured failure or raw reply, and whatever has to exist exists -- and before the first
    process starts or stops. A call that never reaches it writes no state.
    """
    words, positionals, options = _parse(args)
    workspaces = state.setdefault("workspaces", [])
    tabs = state.setdefault("tabs", [])
    panes = state.setdefault("panes", [])
    assert isinstance(workspaces, list) and isinstance(tabs, list) and isinstance(panes, list)
    failures = behaviour.get("fail", {})
    raw = behaviour.get("raw", {})
    assert isinstance(failures, dict) and isinstance(raw, dict)
    # A failing or lying server doesn't judge the session, so these win over existence. They
    # don't win over the line itself, which _parse has already judged.
    if words in failures:
        return Reply(3, "", f"{failures[words]}\n")
    if words in raw:
        return Reply(0, str(raw[words]))

    def workspace_here(wanted: str) -> Reply | None:
        if any(entry["id"] == wanted for entry in workspaces):
            return None
        return Reply(1, "", f"no such workspace: {wanted}\n")

    def pane_here(wanted: str) -> dict[str, object] | Reply:
        found = next((entry for entry in panes if entry["id"] == wanted), None)
        return found if found is not None else Reply(1, "", f"no such pane: {wanted}\n")

    if words == "status":
        return Reply(0, json.dumps({"server": {"running": True}}) + "\n")
    if words == "workspace list":
        return _result(
            {"workspaces": [{"workspace_id": w["id"], "label": w["label"]} for w in workspaces]}
        )
    if words == "workspace create":
        before_mutation()
        workspace = _fresh(state, "workspace", "w", {str(w["id"]) for w in workspaces})
        tab = _fresh(state, "tab", f"{workspace}:t", {str(t["id"]) for t in tabs})
        workspaces.append({"id": workspace, "label": options["--label"]})
        tabs.append({"id": tab, "workspace": workspace, "label": "1"})
        pane = _new_pane(state, workspace, tab)
        return _result(
            {
                "workspace": {"workspace_id": workspace},
                "tab": {"tab_id": tab},
                "root_pane": {"pane_id": pane},
            }
        )
    if words == "tab list":
        listed = options["--workspace"]
        if (missing := workspace_here(listed)) is not None:
            return missing
        return _result(
            {
                "tabs": [
                    {"tab_id": t["id"], "label": t["label"]}
                    for t in tabs
                    if t["workspace"] == listed
                ]
            }
        )
    if words == "tab create":
        owner = options["--workspace"]
        if (missing := workspace_here(owner)) is not None:
            return missing
        before_mutation()
        created = _fresh(state, "tab", f"{owner}:t", {str(t["id"]) for t in tabs})
        tabs.append({"id": created, "workspace": owner, "label": options["--label"]})
        _new_pane(state, owner, created)
        return _result({"tab": {"tab_id": created}})
    if words == "tab rename":
        found_tab = next((t for t in tabs if t["id"] == positionals[0]), None)
        if found_tab is None:
            return Reply(1, "", f"no such tab: {positionals[0]}\n")
        before_mutation()
        found_tab["label"] = positionals[1]
        return _result({})
    if words == "tab close":
        if not any(entry["id"] == positionals[0] for entry in tabs):
            return Reply(1, "", f"no such tab: {positionals[0]}\n")
        before_mutation()
        for entry in panes:
            if entry["tab"] == positionals[0]:
                _kill_if_same(int(str(entry["shell"])), entry.get("shell_start"))
        state["tabs"] = [entry for entry in tabs if entry["id"] != positionals[0]]
        state["panes"] = [entry for entry in panes if entry["tab"] != positionals[0]]
        return Reply(0)
    if words == "pane list":
        # An unknown workspace lists no panes, as the in-memory fake has it too.
        listed_panes = options.get("--workspace")
        return _result(
            {
                "panes": [
                    {"pane_id": p["id"], "tab_id": p["tab"], "workspace_id": p["workspace"]}
                    for p in panes
                    if listed_panes is None or p["workspace"] == listed_panes
                ]
            }
        )
    if words == "pane get":
        found_pane = pane_here(positionals[0])
        if isinstance(found_pane, Reply):
            return found_pane
        return _result({"pane": {"pane_id": positionals[0]}})
    if words == "pane process-info":
        wanted = options["--pane"]
        found = pane_here(wanted)
        if isinstance(found, Reply):
            return found
        shell = int(str(found["shell"]))
        busy = behaviour.get("busy", False)
        name = str(behaviour.get("fg_name", "bash"))
        if busy is True or (isinstance(busy, list) and wanted in busy):
            # Far from any real PID, so it can never be mistaken for another pane's shell.
            foreground = shell + FOREGROUND_OFFSET
            processes = [{"pid": foreground, "name": "vim", "cmdline": "vim notes.txt"}]
        else:
            foreground = shell
            processes = [{"pid": shell, "name": name, "cmdline": name}]
        return _result(
            {
                "process_info": {
                    "pane_id": wanted,
                    "shell_pid": shell,
                    "foreground_process_group_id": foreground,
                    "foreground_processes": processes,
                }
            }
        )
    if words == "pane read":
        found_read = pane_here(positionals[0])
        if isinstance(found_read, Reply):
            return found_read
        return Reply(0, str(behaviour.get("pane_text", "user@host:~$ \n")))
    # The only command left is pane run, and the command runs only in a pane that's there.
    found_run = pane_here(positionals[0])
    if isinstance(found_run, Reply):
        return found_run
    before_mutation()
    environment = {
        "PATH": str(behaviour.get("pane_path", QUIET_PATH)),
        "HOME": ACCOUNT_HOME,
        "LANG": "C.UTF-8",
        "TZ": "UTC",
    }
    _spawn(state, ["/bin/bash", "-c", positionals[1]], environment)
    return Reply(0)


def _handed() -> dict[str, object]:
    """What the launcher read before this interpreter started: the environment and ignored signals.

    Taken out of this process's own environment, so nothing this fake starts sees them. Neither
    present means nothing was handed over, which is how a direct run arrives. One without the
    other, or either present but unreadable, is different, because the launcher exports both on
    every call: an empty signal mask is what its retries exist to avoid, and recording it -- or a
    missing half -- as empty would put a measurement nobody made into the comparison.
    """
    encoded = os.environ.pop("HERDR_E2E_HANDED_ENVIRON", None)
    mask_text = os.environ.pop("HERDR_E2E_HANDED_SIGNALS", None)
    if (encoded is None) != (mask_text is None):
        raise ValueError(
            "HERDR_E2E_HANDED_ENVIRON and HERDR_E2E_HANDED_SIGNALS arrive together or not at all"
        )
    entries: list[bytes] = []
    if encoded is not None:
        if not encoded or len(encoded) % 2 or not re.fullmatch(r"[0-9a-fA-F]+", encoded):
            raise ValueError("HERDR_E2E_HANDED_ENVIRON isn't the hexadecimal environment")
        raw = bytes.fromhex(encoded)
        if not raw.endswith(b"\0"):
            raise ValueError("HERDR_E2E_HANDED_ENVIRON doesn't end where the kernel ends it")
        entries = raw[:-1].split(b"\0")
        if any(b"=" not in entry or entry.startswith(b"=") for entry in entries):
            raise ValueError("HERDR_E2E_HANDED_ENVIRON holds an entry that names nothing")
    mask = 0
    if mask_text is not None:
        if not re.fullmatch(r"[0-9a-fA-F]{1,16}", mask_text.strip()):
            raise ValueError("HERDR_E2E_HANDED_SIGNALS isn't a signal mask")
        mask = int(mask_text.strip(), 16)
    return {
        "environ": [entry.decode("utf-8", errors="surrogateescape") for entry in entries],
        "ignored_signals": [number for number in range(1, 65) if mask & (1 << (number - 1))],
    }


def main() -> int:
    args = sys.argv[1:]
    try:
        handed = _handed()
    except ValueError as error:
        sys.stderr.write(f"fake herdr: {error}\n")
        return 2
    try:
        os.makedirs(STATE_DIRECTORY, exist_ok=True)
        # The lock, the call log and the save channel are this fake's own files, so each of them
        # has to be a regular file rather than whatever somebody left at its path.
        lock = _open_own(STATE + ".lock", os.O_CREAT | os.O_RDWR)
    except OSError as error:
        sys.stderr.write(f"fake herdr: the state directory can't be used: {error}\n")
        return 2
    fcntl.flock(lock, fcntl.LOCK_EX)
    try:
        # The call is evidence whatever the fake makes of it, so it's recorded first.
        calls = _open_own(CALLS, os.O_WRONLY | os.O_CREAT | os.O_APPEND)
        with os.fdopen(calls, "a", encoding="utf-8") as log:
            log.write(json.dumps({"argv": args, **handed}) + "\n")
        try:
            state = _load(STATE)
            behaviour = _load(BEHAVIOUR)
            _judge_state(state)
            _judge_behaviour(behaviour)
        except ValueError as error:
            reply = Reply(2, "", f"fake herdr: {error}\n")
        else:
            pending = _PendingSave()
            processes = state.get("processes", [])
            already = len(processes) if isinstance(processes, list) else 0
            try:
                try:
                    reply = handle(args, state, behaviour, pending.establish)
                except Reply as refusal:
                    reply = refusal
                except _SaveUnavailable as error:
                    reply = Reply(2, "", f"fake herdr: the state can't be kept: {error}\n")
                except OSError as error:
                    _end_started(state, already)
                    reply = Reply(2, "", f"fake herdr: a process couldn't start: {error}\n")
                else:
                    if pending.descriptor is not None:
                        # Only a call that changed the session established a channel, so a
                        # read-only, refused, failing or lying call writes no state at all.
                        try:
                            pending.commit(state)
                        except OSError as error:
                            _end_started(state, already)
                            reply = Reply(
                                2, "", f"fake herdr: the state can't be kept: {error}\n"
                            )
            finally:
                pending.discard()
    except OSError as error:
        reply = Reply(2, "", f"fake herdr: the state can't be kept: {error}\n")
    finally:
        fcntl.flock(lock, fcntl.LOCK_UN)
        os.close(lock)
    # A reply may hold bytes that are not UTF-8 (carried as surrogate escapes); write them as such.
    sys.stdout.buffer.write(reply.stdout.encode("utf-8", errors="surrogateescape"))
    sys.stderr.buffer.write(reply.stderr.encode("utf-8", errors="surrogateescape"))
    return reply.status


if __name__ == "__main__":
    raise SystemExit(main())
