#!/usr/bin/env python3
"""A disposable live drill for headless Muse (#3091 headless-muse-honesty).

It starts one throwaway Muse lane in a registry of its own, echoes,
interrupts a genuinely busy turn that has another input queued behind
it, checks the receipts and doctor, and stops the lane. The registry and
working directory are fresh under --root, the command
line pins Herdr to a dead binary so no viewer tab can appear in
anyone's terminal (tmux included), and the wrapper is
detached rather than a systemd unit. The lane does share the owner's
Muse home, settings and MCP servers, because an isolated home would
have no credentials to echo with, and it runs under Muse's approval
bypass in its throwaway directory -- which is why its prompts stay a
fixed echo and a fixed sleep, and why cleanup below must prove the
lane stopped before it removes anything.

Run it gate-free, with a built binary and a model known live on
the host. The harness default is not enough: a live run found the
default model dead while an explicit current model echoed at once,
so --model is required rather than guessed here:

    python3 scripts/headless-muse-drill.py --agentctl PATH --root DIR --model MODEL
    python3 scripts/headless-muse-drill.py --json --agentctl PATH \\
        --root DIR --model MODEL --clean

The root must not exist yet, so the drill never adopts a directory
somebody else made and --clean can't remove one either. Inherited
terminal, box and agentctl routing variables don't reach the lane,
the children get no stdin, and only a crash or a kill can leave a
lane behind. A successful run
prints one headless-muse-drill/v1 JSON document either way, because
that evidence is what somebody pastes into the issue; --json only adds
the matching error document for a failure. There's no adv and no -C,
because one throwaway lane under a root the caller names doesn't need
a tier or a project.

Exit 0 means every check held, the lane stopped, and the root went
away when --clean asked for that. Exit 1 means the live drill, the
stop or the cleanup didn't hold, with the root kept whenever a lane
might still be running in it. A bad command line or setup and output
that can't be written are exit 2, the help included, an interrupt is
130 and a SIGTERM is 143, each after the same stop attempt an
ordinary failure gets.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import os
import re
import selectors
import shutil
import signal
import stat
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn, TextIO, TypeAlias

PROG = "headless-muse-drill"
#: One agentctl command, and one wait for a state the wrapper reports.
#: The start gets longer, because it also launches the harness.
COMMAND_TIMEOUT = 180.0
START_TIMEOUT = 300.0
WAIT_TIMEOUT = 180.0
#: A pending cancel: the tombstone stands and the wrapper's next scan,
#: at most a second away, files the note cancelled, so this is generous.
CANCEL_TIMEOUT = 30.0
POLL_SECONDS = 1.0
#: A refusal is bounded, so one chatty command can't size the report.
_MAX_REFUSAL = 2000
#: Evidence a command returns. A status or doctor document is a few
#: kilobytes; anything past this is not the shape this drill judges.
_MAX_OUTPUT = 4 * 1024 * 1024
#: A receipt line and a warning or two; nothing the drill judges
#: writes more to stderr, and capture stops the command past either
#: cap rather than holding it all first.
_MAX_STDERR = 64 * 1024
#: The producers nest a handful of levels. Python's parser takes far
#: more depth than the recursive walk after it, so depth is judged
#: before the parse rather than tracebacking after cleanup.
_MAX_DEPTH = 100
#: What a queue-only send's ``blocked`` says when the wake worked and
#: the input simply hasn't started (subagents/headless.rs queue_result).
_NOT_STARTED = ("the headless agent has not started every input yet; it is "
                "between tool calls or running a long one (see agentctl tail)")
_TOKEN = re.compile(r"sha256:[0-9a-f]{12}")
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
#: Routing the caller's shell may carry, dropped as a class. A pane,
#: a tmux session, a box identity or an agentctl override inherited
#: here could point a detached wrapper at somebody else's terminal
#: or slot -- AGENTCTL_TERM_BACKEND=tmux with TMUX_PANE set opens a
#: console tab in the caller's tmux, and the wrapper keeps ensuring
#: it -- so no name from these families survives, whatever a later
#: producer adds to one. The few this drill sets itself go back in
#: afterwards, under its own root.
_DROPPED_PREFIXES = ("AGENTCTL_", "AGENTCLOUD_", "HERDR_", "SUBAGENTS_",
                     "TMUX", "WRKSLOTS_")

JsonValue: TypeAlias = (
    "str | int | float | bool | None | list[JsonValue] | dict[str, JsonValue]")


class _SetupError(ValueError):
    """The line names a root, binary or model this drill can't use."""


class _DrillError(RuntimeError):
    """A live check didn't hold, in words a caller can act on."""


class _CommandTimeout(_DrillError):
    """One command didn't answer within the time it was given."""


class _ReceiptMoving(_DrillError):
    """The queue item moved between the receipt producer's two reads.

    Only the cancel poll may reread one of these, and only under the
    deadline it already holds. A JSON document that stands still and
    doesn't cohere isn't one, however it got that way.
    """


class _Terminated(KeyboardInterrupt):
    """A SIGTERM, which cleans up as an interrupt does and exits 143."""


def _signal_code(exc: BaseException) -> int:
    return 143 if isinstance(exc, _Terminated) else 130


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling.

    Arguments that aren't UTF-8 arrive surrogateescaped, which no strict
    JSON caller can read back. Literal text that already spells one of
    this helper's escapes gets its backslash escaped in turn, so a raw
    byte and the six characters naming it never publish as one word.
    """
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if 0xD800 <= ord(char) <= 0xDFFF:
            shown.append(f"\\u{ord(char):04x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _quoted(text: str) -> str:
    """``text`` in quotes for a refusal, its raw bytes still raw."""
    quoted: list[str] = []
    for char in text:
        if char in "\\'":
            quoted.append("\\" + char)
        elif char in "\n\r\t":
            quoted.append({"\n": "\\n", "\r": "\\r",
                           "\t": "\\t"}[char])
        elif char.isprintable() or 0xD800 <= ord(char) <= 0xDFFF:
            quoted.append(char)
        elif ord(char) < 0x100:
            quoted.append(f"\\x{ord(char):02x}")
        elif ord(char) < 0x10000:
            quoted.append(f"\\u{ord(char):04x}")
        else:
            quoted.append(f"\\U{ord(char):08x}")
    return "'" + "".join(quoted) + "'"


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it."""
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _os_error(exc: OSError) -> str:
    if exc.errno is not None and exc.strerror:
        return f"[Errno {exc.errno}] {exc.strerror}"
    return exc.strerror or str(exc)


def _stderr(text: str) -> None:
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"{PROG}: cannot write {what} to stdout: {_os_error(failure)}\n")
    return False


def _shown_value(value: JsonValue) -> JsonValue:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, list):
        return [_shown_value(item) for item in value]
    if isinstance(value, dict):
        return {_shown(key): _shown_value(item) for key, item in value.items()}
    return value


def _emit(document: dict[str, JsonValue], what: str, *,
          already_shown: bool = False) -> bool:
    shown: JsonValue = document if already_shown else _shown_value(document)
    return _stdout(json.dumps(shown, indent=2, sort_keys=True,
                              allow_nan=False) + "\n", what)


def _bounded(text: str, limit: int = 500) -> str:
    """Both ends of a long text, because either can be the part that matters.

    A command's refusal opens with what failed and a failure record
    ends with the root that stays, so cutting from one end alone
    loses exactly one of those.
    """
    if len(text) <= limit:
        return text
    head = (limit - 3) // 2
    return text[:head] + "..." + text[-(limit - 3 - head):]


def _refusal_text(message: str) -> str:
    return _bounded(_shown(message), _MAX_REFUSAL)


def _error_document(message: str, exit_code: int) -> bool:
    """The error document for a message ``_refusal_text`` already showed."""
    return _emit(
        {"schema": "headless-muse-drill-error/v1", "message": message,
         "exit_code": exit_code},
        "the error document", already_shown=True)


#: The options that take a value, for the scan below. Abbreviations
#: count, as the parser finishes them.
_VALUE_OPTIONS = ("--agentctl", "--model", "--root")


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``. A
    ``--json`` standing where a value belongs (``--model --json``)
    isn't the flag either: the parser read that line as a missing
    value, so it earns no error document. A line the parser finished
    keeps an abbreviation instead, because main passes what argparse
    actually parsed for the setup it judges itself.
    """
    words = iter(argv)
    for word in words:
        if word == "--":
            return False
        if word == "--json":
            return True
        name = word.split("=", 1)[0]
        if "=" not in word and len(name) > 2 and any(
                option.startswith(name) for option in _VALUE_OPTIONS):
            next(words, None)
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        try:
            written = _stdout(self.format_help(), "the help")
        except KeyboardInterrupt as exc:
            try:
                _stderr(f"{PROG}: interrupted while writing the help, so "
                        "no lane started\n")
            except KeyboardInterrupt:
                pass
            raise SystemExit(_signal_code(exc)) from None
        if not written:
            raise SystemExit(2)

    def error(self, message: str, as_json: bool | None = None) -> NoReturn:
        message = _refusal_text(message)
        interrupted = 0
        if _json_in_argv(self.words) if as_json is None else as_json:
            try:
                _error_document(message, 2)
            except KeyboardInterrupt as exc:
                interrupted = _signal_code(exc)
        try:
            _stderr(self.format_usage())
            _stderr(f"{self.prog}: error: {message}\n")
            if interrupted:
                _stderr(f"{PROG}: interrupted while writing the error "
                        "document, so no lane started\n")
        except KeyboardInterrupt as exc:
            raise SystemExit(_signal_code(exc)) from None
        raise SystemExit(interrupted or 2)


class _Once(argparse.Action):
    """An option somebody may name once, value or flag alike."""

    def __call__(
        self,
        parser: argparse.ArgumentParser,
        namespace: argparse.Namespace,
        values: object,
        option_string: str | None = None,
    ) -> None:
        if getattr(namespace, self.dest, None) is not None:
            parser.error(f"{self.option_strings[0]} may be named once; "
                         "a line that contradicts itself does no work")
        setattr(namespace, self.dest, True if self.nargs == 0 else values)


@dataclass
class _Outcome:
    """What this run will report, settled before anything is written.

    Keeping it is what lets a signal in the reporting itself re-report
    the same failure and cleanup state, rather than finishing again
    and deciding afresh -- the rerun used to stop a second time, drop
    the failure that caused the stop, and could clean the root behind
    a report that never mentioned it.
    """

    message: str | None
    exit_code: int
    evidence: dict[str, JsonValue] | None = None
    #: How cleanup ended, in words, for a success nobody got to read.
    state: str = ""


@dataclass
class _Run:
    """What cleanup and reporting need, shared with the work itself."""

    as_json: bool
    document_started: bool = False
    drill: _Drill | None = None
    failure: str | None = None
    outcome: _Outcome | None = None
    signal_code: int = 130

    @property
    def signal_word(self) -> str:
        return "terminated (SIGTERM)" if self.signal_code == 143 else "interrupted"


def _report(run: _Run, message: str, exit_code: int) -> int:
    full = _refusal_text(f"{PROG}: {message}")
    _stderr(f"{full}\n")
    if run.as_json and not run.document_started:
        run.document_started = True
        if not _error_document(full, exit_code):
            return 2
    return exit_code




def _object(pairs: list[tuple[str, JsonValue]]) -> dict[str, JsonValue]:
    result: dict[str, JsonValue] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"a repeated key {_quoted(key)}")
        result[key] = value
    return result


def _finite_float(word: str) -> float:
    value = float(word)
    if value != value or value in (float("inf"), float("-inf")):
        # 1e999 is an ordinary float literal Python reads as infinity,
        # so parse_constant never sees it. Left alone it survived the
        # whole drill and tracebacked in the emit, after --clean.
        raise ValueError(f"the non-finite number {word}")
    return value


def _depth(raw: bytes) -> int:
    """Nesting in a JSON text, brackets inside strings not counted."""
    deepest = depth = 0
    in_string = escaped = False
    for byte in raw:
        if in_string:
            if escaped:
                escaped = False
            elif byte == 0x5C:  # backslash
                escaped = True
            elif byte == 0x22:  # quote
                in_string = False
        elif byte == 0x22:
            in_string = True
        elif byte in (0x5B, 0x7B):  # [ {
            depth += 1
            deepest = max(deepest, depth)
        elif byte in (0x5D, 0x7D):  # ] }
            depth -= 1
    return deepest


def _parse_json(raw: bytes, what: str) -> dict[str, JsonValue]:
    """One JSON object, judged whole rather than salvaged.

    A repeated key, a non-finite constant or float, an integer past
    the converter's limit, nesting past what the walk after the parse
    can hold, or a document that isn't an object used to stand in for
    evidence here, because the old helper folded every parse failure
    into a stdout/stderr dictionary and the checks then read missing
    fields as false.
    """
    if len(raw) > _MAX_OUTPUT:
        raise _DrillError(f"{what} printed {len(raw)} bytes, past the "
                          f"{_MAX_OUTPUT} this drill judges")
    if _depth(raw) > _MAX_DEPTH:
        raise _DrillError(f"{what} printed JSON nested past the "
                          f"{_MAX_DEPTH} levels this drill judges")
    try:
        value: object = json.loads(
            raw.decode("utf-8"), object_pairs_hook=_object,
            parse_constant=_refuse_constant, parse_float=_finite_float)
    except (UnicodeDecodeError, ValueError, RecursionError) as exc:
        raise _DrillError(
            f"{what} didn't print one JSON object ({exc}): "
            f"{_bounded(raw.decode('utf-8', 'replace'))!r}") from exc
    if not isinstance(value, dict):
        raise _DrillError(f"{what} printed {type(value).__name__} JSON "
                          "rather than an object")
    return value


def _refuse_constant(word: str) -> NoReturn:
    raise ValueError(f"the non-finite constant {word}")


def _int(value: JsonValue, *, positive: bool = False) -> bool:
    return (isinstance(value, int) and not isinstance(value, bool)
            and (value > 0 if positive else value >= 0))


def _number(value: JsonValue) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _same_json(value: JsonValue, wanted: JsonValue) -> bool:
    """Whether two JSON values agree in type first, then in value.

    Python calls ``False == 0``, ``1 == True`` and ``0.0 == 0``,
    nested dictionaries included, so a plain comparison undid the
    care ``_int`` takes to refuse a boolean: most fixed fields never
    reach it, and a drill whose queue counts were booleans greened
    and cleaned its root. Counts stay typed rather than pinned, and
    a boolean isn't a count.
    """
    if type(value) is not type(wanted):
        return False
    if isinstance(value, dict) and isinstance(wanted, dict):
        return (value.keys() == wanted.keys()
                and all(_same_json(value[key], wanted[key]) for key in value))
    if isinstance(value, list) and isinstance(wanted, list):
        return (len(value) == len(wanted)
                and all(_same_json(item, other)
                        for item, other in zip(value, wanted, strict=True)))
    return value == wanted


def _mismatches(body: dict[str, JsonValue],
                expected: dict[str, JsonValue]) -> list[str]:
    """Every expected field a body doesn't carry, named with its value."""
    return [f"{key}={body.get(key, 'missing')!r}"
            for key, wanted in expected.items()
            if key not in body or not _same_json(body[key], wanted)]


def _present(body: dict[str, JsonValue], keys: tuple[str, ...]) -> list[str]:
    """Optional fields whose presence is itself the contradiction."""
    return [f"{key}={_bounded(str(body[key]), 120)!r}" for key in keys if key in body]


@dataclass
class _Drill:
    """One throwaway lane, and the cleanup its root is owed."""

    agentctl: Path
    root: Path
    model: str
    clean: bool
    lane: str = field(default_factory=lambda: f"drill-3091-{os.getpid()}")
    started: bool = False
    stopped: bool = False
    root_identity: tuple[int, int] | None = None
    #: The lane's session and recipient marker, once evidence names
    #: them, so later evidence has to name the same lane rather than
    #: merely a plausible one.
    session: str | None = None
    token: str | None = None
    #: Each cleanup result carries the first signal's exit code
    #: beside it, 0 for none. A boolean there made a SIGTERM in the
    #: stop or the removal indistinguishable from an interrupt.
    _stop_result: tuple[dict[str, JsonValue] | None, str | None, int] | None = None
    _clean_result: tuple[str | None, bool, int] | None = None

    @property
    def registry(self) -> Path:
        return self.root / "registry"

    @property
    def cwd(self) -> Path:
        return self.root / "cwd"

    def environment(self) -> dict[str, str]:
        env = {key: value for key, value in os.environ.items()
               if not key.startswith(_DROPPED_PREFIXES)}
        # Herdr, named here as well as on the command line, because
        # the detached wrapper doesn't inherit the flags: left to
        # itself it would take the backend from the caller's shell,
        # and a tmux backend with an inherited pane is a console tab
        # in somebody's terminal. The socket is one that can't exist.
        env["AGENTCTL_TERM_BACKEND"] = "herdr"
        env["HERDR_SOCKET_PATH"] = str(self.root / "no-herdr.sock")
        env["AGENTCTL_HOME"] = str(self.root / "agentctl-home")
        env["AGENTCTL_REGISTRY"] = str(self.registry)
        # A start ensures the tab-only timer unless this says no, and
        # dropping every AGENTCTL_ name dropped validation's off-switch
        # too. The dead Herdr binary keeps anything from installing,
        # but the start would still ask the real user manager about
        # runners, which a throwaway registry has no business doing.
        env["AGENTCTL_TABS_DEFAULT_TIMER"] = "0"
        return env

    def create_root(self) -> None:
        """The fresh root itself, private, with its identity recorded."""
        try:
            os.mkdir(self.root, 0o700)
            info = os.stat(self.root)
            self.root_identity = (info.st_dev, info.st_ino)
            # mkdir's mode meets the umask, and the registry below
            # holds a lane's record and socket either way.
            os.chmod(self.root, 0o700)
            for name in ("registry", "cwd", "agentctl-home"):
                os.mkdir(self.root / name, 0o700)
                os.chmod(self.root / name, 0o700)
        except OSError as exc:
            where = (f"; the root {_quoted(str(self.root))} stays"
                     if self.root_identity is not None else "")
            raise _SetupError(
                f"cannot create the drill root {_quoted(str(self.root))}: "
                f"{_os_error(exc)}{where}") from exc

    def command(self, *words: str, expect: int | tuple[int, ...] = 0,
                timeout: float | None = None) -> tuple[int, bytes, str]:
        """One agentctl command, captured under a cap and judged by its exit.

        The backend and both terminal binaries are pinned on the line,
        because ``--herdr-bin`` defaults to ``herdr`` and the client
        never reads HERDR_BIN -- pointing that variable at a dead
        binary saved nothing, and an inherited tmux routing still
        opened the viewer. Both streams are read as the command runs
        and the command stops past either cap, so a chatty command
        can't size this drill's memory within its timeout, and the
        child gets no stdin to read.
        """
        what = " ".join(words[:2])
        timeout = COMMAND_TIMEOUT if timeout is None else timeout
        expects = (expect,) if isinstance(expect, int) else expect
        try:
            child = subprocess.Popen(
                [str(self.agentctl), "--registry", str(self.registry),
                 "--term-backend", "herdr", "--herdr-bin", "/bin/false",
                 "--tmux-bin", "/bin/false", *words],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, env=self.environment(), cwd=self.cwd)
        except OSError as exc:
            raise _DrillError(
                f"{what} couldn't run {_quoted(str(self.agentctl))}: "
                f"{_os_error(exc)}") from exc
        caps = {"stdout": _MAX_OUTPUT, "stderr": _MAX_STDERR}
        held: dict[str, bytes] = {"stdout": b"", "stderr": b""}
        deadline = time.monotonic() + timeout
        failure: str | _CommandTimeout | None = None
        with selectors.DefaultSelector() as selector:
            for name, stream in (("stdout", child.stdout),
                                 ("stderr", child.stderr)):
                assert stream is not None
                os.set_blocking(stream.fileno(), False)
                selector.register(stream, selectors.EVENT_READ, name)
            try:
                while selector.get_map() and failure is None:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        failure = _CommandTimeout(f"{what} didn't answer within {timeout:g} s")
                        break
                    for key, _ in selector.select(remaining):
                        name = str(key.data)
                        try:
                            chunk = os.read(key.fd, 64 * 1024)
                        except BlockingIOError:
                            continue
                        if not chunk:
                            selector.unregister(key.fileobj)
                            continue
                        held[name] += chunk
                        if len(held[name]) > caps[name]:
                            failure = (f"{what} printed past the {caps[name]} "
                                       f"bytes of {name} this drill judges, "
                                       "so it wasn't left to finish")
                            break
                if failure is None:
                    try:
                        child.wait(timeout=max(0.0, deadline - time.monotonic()))
                    except subprocess.TimeoutExpired:
                        failure = _CommandTimeout(f"{what} didn't answer within {timeout:g} s")
            except KeyboardInterrupt:
                child.kill()
                child.wait()
                raise
        if failure is not None:
            if child.poll() is None:
                child.kill()
            child.wait()
            raise failure if isinstance(failure, _CommandTimeout) \
                else _DrillError(failure)
        if child.returncode == -signal.SIGINT:
            # A terminal sends the signal to the command as well as
            # to this drill, and the command can report it first.
            raise KeyboardInterrupt
        if child.returncode == -signal.SIGTERM:
            raise _Terminated
        stderr = held["stderr"].decode("utf-8", "replace")
        if child.returncode not in expects:
            detail = _bounded(stderr.strip() or held["stdout"].decode(
                "utf-8", "replace").strip())
            wanted = " or ".join(str(code) for code in expects)
            raise _DrillError(
                f"{what} exited {child.returncode}, wanted {wanted}"
                + (f": {detail}" if detail else ""))
        return child.returncode, held["stdout"], stderr

    def json_command(self, *words: str, expect: int | tuple[int, ...] = 0,
                     timeout: float | None = None) -> dict[str, JsonValue]:
        _, stdout, _ = self.command(*words, expect=expect, timeout=timeout)
        return _parse_json(stdout, " ".join(words[:2]))

    def _wrapper(self, wrapper: JsonValue, where: str) -> dict[str, JsonValue]:
        """The wrapper's own answer, with every field the drill reads typed.

        Only starting, idle and busy are states a healthy poll can
        show. A dictionary missing ``busy`` isn't idle -- the old
        drill read it that way, which let an echo pass before its
        turn had even started -- and neither is a held wrapper, one
        with approvals waiting, one serving another session, or one
        whose harness isn't running.
        """
        if not isinstance(wrapper, dict):
            raise _DrillError(f"{where} carries wrapper {wrapper!r} rather "
                              "than the wrapper's answer")
        state = wrapper.get("status")
        if state not in ("starting", "idle", "busy"):
            raise _DrillError(
                f"{where} has the wrapper {state!r}, which no healthy "
                "drill lane is while it runs: "
                f"{_bounded(json.dumps(wrapper, default=str))}")
        problems = _mismatches(wrapper, {
            "ok": True, "busy": state == "busy", "session": self.session,
            "session_pending": False, "held": False, "approvals_pending": 0,
            "relaunch_pending": False, "stopping": None,
            "current": None, "unsettled_turn": None,
            "writer_sweep": "own-session"})
        if "running_turn" not in wrapper:
            problems.append("running_turn='missing'")
        if state != "busy" and wrapper.get("running_turn", "missing") is not None:
            problems.append(f"running_turn={wrapper.get('running_turn')!r}")
        if state == "busy" and wrapper.get("running_turn") is not None and not (
                isinstance(wrapper.get("running_turn"), str)
                and wrapper.get("running_turn")):
            problems.append(f"running_turn={wrapper.get('running_turn')!r}")
        if not _int(wrapper.get("wrapper_pid"), positive=True):
            problems.append(f"wrapper_pid={wrapper.get('wrapper_pid')!r}")
        harness = wrapper.get("harness_pid", "missing")
        if not _int(harness, positive=True) and not (
                state == "starting" and harness is None):
            problems.append(f"harness_pid={harness!r}")
        for key in ("turn", "generation", "last_seq"):
            if not _int(wrapper.get(key)):
                problems.append(f"{key}={wrapper.get(key)!r}")
        if not isinstance(wrapper.get("session_unpersisted"), bool):
            problems.append(
                f"session_unpersisted={wrapper.get('session_unpersisted')!r}")
        if problems:
            raise _DrillError(
                f"{where} isn't this lane's wrapper as the drill left it "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(wrapper, default=str))}")
        return wrapper

    def status(self, body: dict[str, JsonValue], where: str = "status",
               *, start: bool = False) -> dict[str, JsonValue]:
        """One status row, judged whole, returning the wrapper's answer.

        The row around the wrapper is evidence too. A row naming a
        stopped lane in another directory under another model, with
        work pending and failed in its queue and a harness that had
        already exited, used to pass on the strength of an idle
        wrapper inside it. Every poll is judged, not only the one a
        wait ends on, and a null wrapper refuses at once: the start
        waited for the control socket, so nothing here is still
        starting without one, and dead, stopped, unreachable and
        taken over all want a person rather than a deadline.
        """
        directory = self.registry / "agents" / self.lane
        problems = _mismatches(body, {
            "name": self.lane, "adapter": "harness-wrapper",
            "mode": "headless", "harness": "muse", "lifecycle": "running",
            "backend": "none", "paused": False, "cwd": str(self.cwd),
            "model": self.model, "declared_model": self.model,
            "declared_effort": "low", "pane_id": None, "tab_id": None,
            "workspace_id": None, "queue": str(directory / "queue"),
            "event_log": str(directory / "events"),
            "last_harness_exit": None,
            "queue_state": {"pending": 0, "inflight": 0, "failed": 0,
                            "oldest_pending_age_seconds": None}})
        problems += _present(body, ("session_pending", "stop_requested",
                                    "stop_requested_error", "takeover",
                                    "viewer_tab_id", "viewer_kind",
                                    "slot_owner_owed", "blank_working"))
        if body.get("wrapper") is not None:
            problems += _present(body, ("probe_error",))
        session = body.get("session")
        if not (isinstance(session, str) and session):
            problems.append(f"session={session!r}")
        elif self.session is None and not problems:
            self.session = session
        elif self.session is not None and session != self.session:
            problems.append(f"session={session!r}")
        outcome = body.get("last_turn_end_outcome", "missing")
        if outcome not in (None, "completed", "interrupted", "error"):
            problems.append(f"last_turn_end_outcome={outcome!r}")
        elif outcome is None:
            problems += _mismatches(body, {"last_turn_end_at": None,
                                           "idle_seconds": None,
                                           "idle_source": "unknown"})
        else:
            if not _number(body.get("last_turn_end_at")):
                problems.append(f"last_turn_end_at={body.get('last_turn_end_at')!r}")
            problems += _mismatches(body, {"idle_source": "headless-events"})
            idle = body.get("idle_seconds", "missing")
            if body.get("agent_status") == "idle":
                if not _number(idle):
                    problems.append(f"idle_seconds={idle!r}")
            elif idle is not None:
                problems.append(f"idle_seconds={idle!r}")
        if problems:
            raise _DrillError(
                f"{where} isn't this drill's lane as the drill left it "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(body, default=str))}")
        if body.get("wrapper", "missing") is None:
            raise _DrillError(
                f"the lane is {body.get('agent_status')!r} with no wrapper "
                "answering, and the start had already waited for its "
                f"control socket: {_bounded(str(body.get('probe_error', '')))}")
        wrapper = self._wrapper(body.get("wrapper"), where)
        wanted = {"starting": "starting", "idle": "idle",
                   "busy": "working"}[str(wrapper["status"])]
        if body.get("agent_status") != wanted:
            raise _DrillError(
                f"{where} calls the lane {body.get('agent_status')!r} "
                f"beside a {wrapper['status']!r} wrapper")
        if start:
            # A start returns the lane's whole status row, so an empty
            # object isn't a lane that launched.
            problems = _mismatches(body, {
                "brief_message_id": None,
                "wrapper_launched_pid": wrapper["wrapper_pid"],
                "next": f"agentctl console {self.lane}"})
            if problems:
                raise _DrillError(
                    "start didn't launch this drill's lane without a brief "
                    f"({', '.join(problems)})")
        return wrapper

    def wait(self, what: str,
             ready: Callable[[dict[str, JsonValue]], bool]) -> dict[str, JsonValue]:
        """Status until ``ready`` holds for the wrapper's own answer.

        The deadline is monotonic and each status gets only what's
        left of it, so a command that hangs can't stretch the wait
        to twice what the caller was promised.
        """
        deadline = time.monotonic() + WAIT_TIMEOUT
        last: dict[str, JsonValue] = {}
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            last = self.json_command(
                "status", self.lane,
                timeout=min(COMMAND_TIMEOUT, remaining))
            if ready(self.status(last)):
                return last
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            time.sleep(min(POLL_SECONDS, remaining))
        raise _DrillError(
            f"timed out waiting for {what} within {WAIT_TIMEOUT:g} s; "
            f"last status: {_bounded(json.dumps(last, default=str))}")

    @staticmethod
    def idle(wrapper: dict[str, JsonValue]) -> bool:
        """No turn running, written or unsettled, in the wrapper's words."""
        return (wrapper.get("status") == "idle"
                and wrapper.get("busy") is False
                and wrapper.get("running_turn") is None
                and wrapper.get("current") is None
                and wrapper.get("unsettled_turn") is None
                and wrapper.get("stopping") is None)

    def outcome(self, body: dict[str, JsonValue], wanted: str | None,
                what: str) -> None:
        """How the last turn ended, which idle alone doesn't say.

        A headless send earns ``delivered`` from processed/ alone,
        which the wrapper files when the input starts. A turn that
        then fails -- quota, auth, a dead model -- clears busy and
        sets the wrapper idle, and doctor at the end can't rescue it
        either, because the slow turn's start clears the echo's
        error. Status carries the event log's own outcome, so the
        echo has to be completed and the slow turn interrupted.
        """
        if body.get("last_turn_end_outcome") != wanted:
            raise _DrillError(
                f"{what} ended {body.get('last_turn_end_outcome')!r} "
                f"rather than {wanted!r}, whatever its receipt says")

    def doctor(self, when: str, outcome: str | None) -> dict[str, JsonValue]:
        """Doctor whole, at either exit, naming its findings first.

        The producer exits 1 with findings and 0 only when clean, so
        judging only exit 0 meant a dirty report refused before
        anything read it, keeping the last few hundred characters of
        a report whose findings sit well before its headless detail.
        ``clean`` isn't taken on trust either: in a registry this
        drill made, every other finding list is empty and the one
        row is this lane's idle headless detail.
        """
        code, stdout, _ = self.command("doctor", expect=(0, 1))
        report = _parse_json(stdout, "doctor")
        problems: list[str] = []
        clean = report.get("clean")
        if clean is not (code == 0):
            problems.append(f"clean={clean!r} at exit {code}")
        records = report.get("records")
        rows = records if isinstance(records, list) else []
        row = rows[0] if len(rows) == 1 and isinstance(rows[0], dict) else {}
        if len(rows) != 1 or not row:
            problems.append(f"records={_bounded(str(records), 200)}")
        problems += _mismatches(row, {
            "name": self.lane, "adapter": "harness-wrapper",
            "pane_id": None, "findings": []})
        problems += _present(row, ("detail", "orphaned_harness", "repaired"))
        detail = row.get("headless")
        detail = detail if isinstance(detail, dict) else {}
        if not detail:
            problems.append(f"headless={row.get('headless')!r}")
        problems += _mismatches(detail, {
            "session": self.session, "session_pending": False,
            "harness": "muse", "lifecycle": "running", "paused": False,
            "viewer": None, "viewer_state": None,
            "queue_state": {"pending": 0, "inflight": 0, "failed": 0},
            "last_outcome": outcome, "last_error": None,
            "last_harness_exit": None})
        problems += _present(detail, ("evidence_errors", "probe_error",
                                      "stop_requested", "stop_requested_error",
                                      "takeover"))
        if not _int(detail.get("turn")):
            problems.append(f"turn={detail.get('turn')!r}")
        wrapper: dict[str, JsonValue] = {}
        if detail:
            try:
                wrapper = self._wrapper(detail.get("wrapper"), "doctor")
            except _DrillError as exc:
                problems.append(str(exc))
        if wrapper and not self.idle(wrapper):
            problems.append(f"wrapper status={wrapper.get('status')!r}")
        for key in ("registry", "native_session_duplicates",
                    "shared_terminals", "workspace", "journals"):
            if report.get(key, "missing") != []:
                problems.append(f"{key}={_bounded(str(report.get(key)), 200)}")
        if problems:
            raise _DrillError(
                f"doctor isn't clean {when} for this lane alone "
                f"(exit {code}): {'; '.join(problems)}")
        return report

    def send(self, message_id: str, text: str, outcome: str,
             *flags: str) -> dict[str, JsonValue]:
        """One send, with its arrays and recipient agreeing with its outcome.

        The producer always names the resolved recipient, so a missing
        ``agent`` only kept a fake working, and an outcome beside
        arrays saying the opposite -- the message quarantined, a
        blocked queue, another lane's recipient -- isn't a delivery.
        A queue-only send's ``blocked`` is the one reason a healthy
        wake leaves, since the input simply hasn't started.
        """
        sent = self.json_command("send", self.lane, *flags,
                                 "--message-id", message_id, text)
        delivered = outcome == "delivered"
        problems = _mismatches(sent, {
            "message_id": message_id, "outcome": outcome, "agent": self.lane,
            "delivered": [message_id] if delivered else [],
            "pending": [] if delivered else [message_id],
            "quarantined": [], "superseded": [],
            "blocked": None if delivered else _NOT_STARTED})
        problems += _present(sent, ("cancelled", "unknown", "pane"))
        if delivered:
            problems += _present(sent, ("receipt",))
        else:
            problems += _mismatches(
                sent, {"receipt": f"agentctl receipt {self.lane} {message_id}"})
        recipient = sent.get("recipient")
        recipient = recipient if isinstance(recipient, dict) else {}
        problems += _mismatches(recipient, {"agent": self.lane, "pane": None})
        token = recipient.get("token")
        if not (isinstance(token, str) and _TOKEN.fullmatch(token)):
            problems.append(f"recipient token={token!r}")
        elif self.token is None and not problems:
            self.token = token
        elif self.token is not None and token != self.token:
            problems.append(f"recipient token={token!r}")
        if problems:
            raise _DrillError(
                f"send {message_id} didn't answer {outcome} for this lane "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(sent, default=str))}")
        return sent

    #: The receipt states the producer writes, each with its exit and
    #: its resend words (subagents.rs receipt). ``held`` isn't here on
    #: purpose: this drill queues no delivery order and stands under
    #: no rename or revive journal, so a held note is evidence the
    #: lane isn't the clean one the drill started.
    _RECEIPTS = {
        "delivered": (0, "no: it was delivered"),
        "pending": (75, "no: it is still queued"),
        "inflight": (75, "no: it is in flight with the wrapper"),
        "failed": (76, "decide by reading the agent's transcript: "
                       "its journal records no pane"),
        "cancelled": (65, "only if still wanted: it was set aside untyped"),
        "unknown": (1, "unknown: this agent holds no prompt with this id"),
    }

    def _receipt(self, message_id: str, timeout: float | None = None,
                 *, moving_ok: bool = False) -> dict[str, JsonValue]:
        # The producer takes no lock and reads the queue twice -- the
        # phase first, then the copies -- so a wrapper scan filing the
        # tombstone between those reads can leave it no document at
        # all, seeing an id twice or opening a path that's gone. That
        # isn't evidence about the lane, and the cancel poll rereads
        # it; a document that does stand, malformed or incoherent,
        # still refuses where it stands.
        try:
            code, stdout, stderr = self.command(
                "receipt", self.lane, message_id,
                expect=tuple(sorted({c for c, _ in self._RECEIPTS.values()})),
                timeout=timeout)
        except _CommandTimeout:
            raise
        except _DrillError as exc:
            if moving_ok:
                raise _ReceiptMoving(str(exc)) from exc
            raise
        if moving_ok and not stdout.strip():
            raise _ReceiptMoving(_bounded(stderr.strip())
                                 or f"receipt {self.lane} exited {code} "
                                    "with no document")
        body = _parse_json(stdout, f"receipt {self.lane}")
        state = body.get("state")
        known = self._RECEIPTS.get(state) if isinstance(state, str) else None
        problems = _mismatches(body, {
            "message_id": message_id, "agent": self.lane,
            "recipient_agent": self.lane, "recipient_token": self.token})
        if state in ("pending", "inflight"):
            # In transit, the receipt is the queue reader's own
            # document rather than the settled phases' slim one, so
            # the fields stand with the values this drill can actually
            # produce: no pane and nothing archived, no deadline,
            # because the wrapper honours not_after alone and the drill
            # sets none, and the queue copy itself under this registry.
            # A pending item also names why it waits, which is nothing
            # yet for a note queued behind a busy turn; an in-flight
            # one carries no reason, since there's no delivery order
            # or journal here to name.
            problems += _mismatches(body, {"pane": None, "deadline": None})
            problems += _present(body, ("archived", "pane_source"))
            record = body.get("record")
            if not (isinstance(record, str)
                    and Path(record).is_relative_to(self.registry)
                    and Path(record).name == f"{message_id}.json"):
                problems.append(f"record={record!r}")
            sender = body.get("sender")
            if not (isinstance(sender, str) and sender):
                problems.append(f"sender={sender!r}")
            if not _number(body.get("queued_at")):
                problems.append(f"queued_at={body.get('queued_at')!r}")
            if state == "pending":
                for key in ("reason", "blocked_reason"):
                    if key not in body or not (body[key] is None
                                               or isinstance(body[key], str)):
                        problems.append(f"{key}={body.get(key, 'missing')!r}")
                if "blocked_passes" not in body or not (
                        body["blocked_passes"] is None
                        or _int(body["blocked_passes"])):
                    problems.append(
                        f"blocked_passes={body.get('blocked_passes', 'missing')!r}")
            else:
                problems += _present(
                    body, ("reason", "blocked_reason", "blocked_passes"))
        elif state == "cancelled" and "record" in body:
            # The queue reader's cancelled document, which the producer
            # leaves as written when the scan filed the tombstone
            # between its two reads. Judge it as this lane's moving
            # copy first, since an incoherent one shouldn't be retried
            # past, and then let the poll read the settled slim
            # document the next read prints.
            problems += _mismatches(body, {
                "pane": None, "reason": "cancelled",
                "detail": "drill receipt check"})
            problems += _present(body, (
                "archived", "pane_source", "queued_at", "deadline",
                "blocked_reason", "blocked_passes"))
            record = body.get("record")
            if not (isinstance(record, str)
                    and Path(record).is_relative_to(self.registry)
                    and Path(record).name == f"{message_id}.json"):
                problems.append(f"record={record!r}")
            sender = body.get("sender")
            if not (isinstance(sender, str) and sender):
                problems.append(f"sender={sender!r}")
            if not problems and moving_ok and known is not None \
                    and known[0] == code and body.get("resend") == known[1]:
                raise _ReceiptMoving(
                    f"the queue reader's cancelled document for {message_id}, "
                    "filed between the producer's two reads")
            problems.append("queue-reader cancelled document")
        else:
            # Settled phases keep the slim document, because the queue
            # reader's would claim a pane and a typing proof a wrapper
            # never recorded.
            problems += _present(body, (
                "archived", "pane", "pane_source", "reason", "detail",
                "record", "sender", "queued_at", "deadline",
                "blocked_reason", "blocked_passes"))
        if known is None or known[0] != code or body.get("resend") != known[1]:
            problems.append(f"state={state!r} at exit {code} "
                            f"resend={body.get('resend')!r}")
        if problems:
            raise _DrillError(
                f"the receipt for {message_id} isn't this lane's "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(body, default=str))}")
        return body

    def receipt(self, message_id: str, state: str) -> dict[str, JsonValue]:
        body = self._receipt(message_id)
        if body.get("state") != state:
            raise _DrillError(
                f"the receipt for {message_id} isn't {state} for this "
                f"lane: {_bounded(json.dumps(body, default=str))}")
        return body

    def cancelled(self, message_id: str) -> dict[str, JsonValue]:
        """The cancelled receipt, waited for under a monotonic deadline.

        A cancel answers ``pending`` whenever the delivery lock is
        held, tombstone already written, and the wrapper's next scan
        files the note cancelled. Refusing that answer on the spot
        failed a correct lane on lock timing, which is exactly the
        hot-machine race a drill shouldn't depend on. The receipt
        itself takes no lock and reads the queue twice, so the same
        scan can also land between those reads and leave a
        queue-reader cancelled document or no document at all; the
        poll rereads either under this deadline, while a held or
        otherwise incoherent document still refuses on the spot.
        """
        deadline = time.monotonic() + CANCEL_TIMEOUT
        moving: _ReceiptMoving | None = None
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                last = f" (last read: {moving})" if moving is not None else ""
                raise _DrillError(
                    f"the receipt for {message_id} wasn't cancelled within "
                    f"{CANCEL_TIMEOUT:g} s of its tombstone{last}")
            try:
                body = self._receipt(
                    message_id, timeout=min(COMMAND_TIMEOUT, remaining),
                    moving_ok=True)
            except _CommandTimeout as exc:
                # The last short read can time out on a hot machine,
                # and that shouldn't hide the producer error the poll
                # kept meeting before it.
                last = f"; last read before it: {moving}" if moving else ""
                raise _DrillError(
                    f"the receipt for {message_id} wasn't cancelled within "
                    f"{CANCEL_TIMEOUT:g} s of its tombstone ({exc}{last})") from exc
            except _ReceiptMoving as exc:
                # The scan filed the note between the producer's two
                # unlocked reads. Its next read sees the settled
                # phase, so wait on the same cadence rather than
                # failing a correct lane on that window; a binary
                # that stays broken still gets named at the deadline.
                moving = exc
                remaining = deadline - time.monotonic()
                if remaining > 0:
                    time.sleep(min(POLL_SECONDS, remaining))
                continue
            if body.get("state") == "cancelled":
                return body
            if body.get("state") not in ("pending", "inflight"):
                raise _DrillError(
                    f"the receipt for {message_id} isn't cancelled for this "
                    f"lane: {_bounded(json.dumps(body, default=str))}")
            remaining = deadline - time.monotonic()
            if remaining > 0:
                time.sleep(min(POLL_SECONDS, remaining))

    def work(self) -> dict[str, JsonValue]:
        evidence: dict[str, JsonValue] = {
            "schema": "headless-muse-drill/v1",
            "lane": self.lane, "root": str(self.root), "model": self.model,
        }
        # A throwaway lane declares its own launch, never an owner
        # profile: start refuses an undeclared effort (#1216), and
        # the drill's `sleep 45` needs Muse's permission bypass,
        # --approval-mode=never, which serve reads as allowAll and
        # which leaves the sandbox on, unlike --yolo. serve_launch
        # already adds --trust-workspace and
        # --disable-request-user-input, so nothing else is needed.
        # Set before start runs: a start that registered the lane and
        # then failed must not leave an approval-bypassing wrapper
        # behind for cleanup to walk past.
        self.started = True
        start = self.json_command(
            "start", self.lane, "--mode", "headless", "--harness", "muse",
            "--cwd", str(self.cwd), "--detached", "--effort", "low",
            "--harness-arg=--approval-mode=never", "--model", self.model,
            timeout=START_TIMEOUT)
        self.status(start, "start", start=True)
        self.outcome(start, None, "the fresh lane's last turn")
        evidence["start"] = start
        fresh = self.wait("an idle wrapper", self.idle)
        self.outcome(fresh, None, "the fresh lane's last turn")
        evidence["status_fresh"] = fresh
        evidence["doctor_fresh"] = self.doctor("fresh", None)

        # Echo. Delivered means the input started and idle means the
        # turn ended, so only the outcome between them says it echoed
        # rather than failed on quota or auth.
        evidence["echo_send"] = self.send(
            "drill-echo-1", "Reply with exactly: drill echo ok", "delivered")
        echoed = self.wait("the echo turn", self.idle)
        self.outcome(echoed, "completed", "the echo turn")
        evidence["status_after_echo"] = echoed
        evidence["echo_receipt"] = self.receipt("drill-echo-1", "delivered")

        # A busy turn with another input queued behind it is the case
        # the old interrupt got wrong: it named the queued input. The
        # lane was idle above and only the sleep has been sent since,
        # so the named running turn is the sleep's, and its wrapper
        # carries no written or unsettled input beside that turn.
        evidence["slow_send"] = self.send(
            "drill-slow-1",
            "Run the shell command `sleep 45`, then reply: drill slow done",
            "delivered")
        status = self.wait(
            "a named running turn",
            lambda wrapper: wrapper.get("status") == "busy"
            and isinstance(wrapper.get("running_turn"), str))
        self.outcome(status, "completed", "the turn before the sleep")
        running = self.status(status)["running_turn"]
        assert isinstance(running, str)
        evidence["status_busy"] = status
        evidence["queued_send"] = self.send(
            "drill-note-1", "A note queued behind the slow turn.",
            "pending", "--queue-only")
        cancel = self.json_command("cancel", self.lane, "drill-note-1",
                                   "--reason", "drill receipt check")
        problems = _mismatches(cancel, {
            "name": self.lane, "message_id": "drill-note-1",
            "reason": "drill receipt check"})
        if cancel.get("outcome") not in ("set_aside", "already_cancelled",
                                         "pending"):
            problems.append(f"outcome={cancel.get('outcome')!r}")
        if problems:
            raise _DrillError(
                "cancel didn't set the queued note aside "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(cancel, default=str))}")
        evidence["cancel"] = cancel
        evidence["cancelled_receipt"] = {
            "exit": 65, "body": self.cancelled("drill-note-1")}

        body = self.json_command("interrupt", self.lane)
        answer = body.get("answer")
        answer = answer if isinstance(answer, dict) else {}
        problems = _mismatches(body, {"name": self.lane, "op": "interrupt"})
        problems += _mismatches(answer, {"ok": True, "turn_id": running,
                                         "follow": None})
        request = answer.get("request_id")
        if not (isinstance(request, str)
                and request.startswith("agentctl-interrupt-")):
            problems.append(f"request_id={request!r}")
        if "response" not in answer:
            problems.append("response='missing'")
        if problems:
            raise _DrillError(
                f"the interrupt didn't name the running turn {running!r} "
                f"({', '.join(problems)}): "
                f"{_bounded(json.dumps(body, default=str))}")
        evidence["interrupt"] = body
        after = self.wait("idle after the interrupt", self.idle)
        self.outcome(after, "interrupted", "the slow turn")
        evidence["status_after_interrupt"] = after
        # No turn running now: a refusal, and no 30 s hold. The
        # wrapper refusal reaches the CLI as a delivery error, exit
        # 75, not 1 (proved by a live run), as one exact line on
        # stderr with stdout empty. Substrings over either stream
        # accepted a warning quoting the wanted refusal beside a
        # real "wrapper is unreachable" line that supplied the class.
        _, stdout, stderr = self.command("interrupt", self.lane, expect=75)
        refusal = (f"agentctl: {self.lane}: the wrapper refused interrupt: "
                   "no turn is running; nothing was interrupted and the "
                   "queue was not held [class=no_running_turn]\n")
        if stdout or stderr != refusal:
            raise _DrillError(
                "the idle interrupt refused for another reason: "
                f"{_bounded(stderr.strip() or stdout.decode('utf-8', 'replace').strip())}")
        evidence["idle_interrupt"] = {"exit": 75,
                                      "error": refusal.strip()}

        _, tail, _ = self.command("tail", self.lane, "--last", "40")
        text = tail.decode("utf-8", "replace")
        if not text.strip():
            raise _DrillError("tail printed no events for a lane that ran")
        evidence["tail"] = _bounded(text, 8000)
        evidence["doctor_after"] = self.doctor("after the interrupt",
                                               "interrupted")
        return evidence

    def _stopped(self, body: dict[str, JsonValue]) -> str | None:
        """Why a stop body doesn't prove this lane stopped, if it doesn't.

        Exit 0 with ``{}`` cleaned the root before this, and so did a
        stop naming another lane with nothing asked and nothing
        recorded. The archive is the producer's own destination,
        ``archive/<lane>-<token>`` under this registry.
        """
        problems = _mismatches(body, {
            "name": self.lane, "pane_closed": False, "tab_closed": False,
            "note": ("if a systemd unit ran the wrapper, disable it so it "
                     "does not start a wrapper for a missing record: "
                     f"systemctl --user disable agentctl-headless-{self.lane}.service")})
        problems += _present(body, ("native_session_warning", "slot_kept",
                                    "slot_removed"))
        archive = body.get("archive")
        prefix = str(self.registry / "archive" / f"{self.lane}-")
        if not (isinstance(archive, str) and archive.startswith(prefix)
                and len(archive) > len(prefix)
                and "/" not in archive[len(prefix):]):
            problems.append(f"archive={archive!r}")
        asked, recorded = (body.get("wrapper_asked_to_stop"),
                           body.get("stop_recorded"))
        if not (isinstance(asked, bool) and isinstance(recorded, bool)
                and asked is not recorded):
            problems.append(f"wrapper_asked_to_stop={asked!r} "
                            f"stop_recorded={recorded!r}")
        session = body.get("session")
        if self.session is not None and session != self.session:
            problems.append(f"session={session!r}")
        if self.session is None and not (isinstance(session, str) and session):
            problems.append(f"session={session!r}")
        return (f"stop didn't prove this lane stopped ({', '.join(problems)}): "
                f"{_bounded(json.dumps(body, default=str))}"
                if problems else None)

    def stop(self) -> tuple[dict[str, JsonValue] | None, str | None, int]:
        """Stop the lane, once more after a signal in the attempt.

        A signal while a command runs kills the stop command rather
        than the wrapper, so walking away there would leave exactly
        the approval-bypassing lane cleanup exists to end. The second
        attempt is the last: a further signal is named in the report
        and the root stays. The result is kept, so a signal later in
        the reporting never stops a second time or cleans on a stop
        the first report hadn't proved.
        """
        if self._stop_result is not None:
            return self._stop_result
        if not self.started:
            self._stop_result = (None, None, 0)
            return self._stop_result
        interrupted = 0
        result: tuple[dict[str, JsonValue] | None, str | None, int] = (
            None, "the stop was cut short twice", 130)
        for _ in range(2):
            try:
                body = self.json_command("stop", self.lane)
            except KeyboardInterrupt as exc:
                # The first signal names the ending; a second one
                # only spends the retry.
                interrupted = interrupted or _signal_code(exc)
                result = (None, "the stop was cut short twice", interrupted)
                continue
            except _DrillError as exc:
                result = (None, str(exc), interrupted)
                break
            error = self._stopped(body)
            if error is not None:
                result = (None, error, interrupted)
                break
            self.stopped = True
            result = (body, None, interrupted)
            break
        self._stop_result = result
        return result

    def remove_root(self) -> str | None:
        """Remove only the directory this drill created, and prove it went."""
        try:
            info = os.lstat(self.root)
        except OSError as exc:
            return f"the root couldn't be judged before removal: {_os_error(exc)}"
        if not stat.S_ISDIR(info.st_mode) \
                or (info.st_dev, info.st_ino) != self.root_identity:
            return ("the root isn't the directory this drill created any "
                    "more, so nothing was removed")
        try:
            shutil.rmtree(self.root)
        except OSError as exc:
            return f"the root couldn't be removed: {_os_error(exc)}"
        if os.path.lexists(self.root):
            return "the root still stands after removal"
        return None

    def clean_once(self) -> tuple[str | None, bool, int]:
        """The removal and its outcome, kept so reporting never redecides it."""
        if self._clean_result is not None:
            return self._clean_result
        interrupted = 0
        problem: str | None = None
        if self.clean and self.root_identity is not None:
            try:
                error = self.remove_root()
            except KeyboardInterrupt as exc:
                interrupted = _signal_code(exc)
                error = None
                if os.path.lexists(self.root):
                    problem = ("the removal didn't finish and the root "
                               f"{_quoted(str(self.root))} may remain")
            if error:
                problem = f"{error}; the root {_quoted(str(self.root))} stays"
        cleaned = (self.clean and self.root_identity is not None
                   and not os.path.lexists(self.root))
        self._clean_result = (problem, cleaned, interrupted)
        return self._clean_result


def _setup(agentctl: str, root: str, model: str, clean: bool) -> _Drill:
    """The line's three choices, judged before anything is created."""
    if not model or model.startswith("-") \
            or any(not char.isprintable() or char.isspace() for char in model):
        raise _SetupError(f"--model {_quoted(model)} isn't a model name")
    if not agentctl:
        raise _SetupError("--agentctl names no binary")
    found = agentctl if "/" in agentctl else shutil.which(agentctl)
    if found is None:
        raise _SetupError(f"--agentctl {_quoted(agentctl)} isn't on PATH")
    binary = Path(found)
    if not binary.is_absolute():
        binary = Path.cwd() / binary
    try:
        info = os.stat(binary)
    except OSError as exc:
        raise _SetupError(f"--agentctl {_quoted(str(binary))} can't be "
                          f"judged: {_os_error(exc)}") from exc
    if not stat.S_ISREG(info.st_mode) or not os.access(binary, os.X_OK):
        raise _SetupError(f"--agentctl {_quoted(str(binary))} isn't an "
                          "executable regular file, so no root was created")
    if not root or root.rsplit("/", 1)[-1] in (".", ".."):
        raise _SetupError(f"--root {_quoted(root)} doesn't name a fresh "
                          "directory")
    named = Path(root)
    if not named.is_absolute():
        named = Path.cwd() / named
    # The parent may be a symlink, as /tmp often is; the root itself
    # may not exist in any shape, a dangling link included.
    parent = named.parent
    try:
        parent = parent.resolve(strict=True)
    except OSError as exc:
        raise _SetupError(f"the root's parent {_quoted(str(named.parent))} "
                          f"doesn't exist: {_os_error(exc)}") from exc
    if not parent.is_dir():
        raise _SetupError(f"the root's parent {_quoted(str(parent))} isn't "
                          "a directory")
    fresh = parent / named.name
    lane = f"drill-3091-{os.getpid()}"
    socket = fresh / "registry" / "agents" / lane / "control.sock"
    if len(os.fsencode(socket)) >= 108:
        # The producer refuses a control socket at 108 bytes or more,
        # so a deep scratch root should refuse as setup rather than
        # fail live with a record standing.
        raise _SetupError(
            f"the root {_quoted(str(fresh))} is too deep for the lane's "
            f"control socket ({len(os.fsencode(socket))} bytes, and a Unix "
            "socket path holds fewer than 108); name a shorter root")
    if os.path.lexists(fresh):
        raise _SetupError(
            f"the root {_quoted(str(fresh))} already exists; this drill "
            "only takes a root it creates itself, so --clean can't "
            "remove somebody else's directory")
    return _Drill(agentctl=binary, root=fresh, model=model, clean=clean,
                  lane=lane)


def _deliver(run: _Run) -> int:
    """Report the settled outcome; nothing is decided here."""
    outcome = run.outcome
    assert outcome is not None
    if outcome.evidence is not None:
        run.document_started = True
        return 0 if _emit(outcome.evidence, "the drill evidence") else 2
    assert outcome.message is not None
    return _report(run, outcome.message, outcome.exit_code)


def _finish(run: _Run, drill: _Drill, evidence: dict[str, JsonValue],
            failure: str | None, interrupted: bool) -> int:
    """Stop, then clean, then settle the outcome, and only then report.

    The old drill printed its evidence before it stopped the lane, so
    a full stdout or a signal in the print could leave the report and
    the wrapper disagreeing. Cleanup errors join the failure that
    caused them rather than replacing it, and the outcome stands in
    the run before a byte is written, so a signal in the reporting
    re-reports the same words instead of finishing again.
    """
    if run.outcome is not None:
        return _deliver(run)
    stop_body, stop_error, stop_interrupted = drill.stop()
    if stop_interrupted and not interrupted:
        # Cleanup met the first signal, so its code names the
        # ending; one the work already took keeps its own.
        run.signal_code = stop_interrupted
    interrupted = interrupted or bool(stop_interrupted)
    problems = [failure] if failure else []
    cleaned = False
    if stop_error:
        problems.append(
            f"the drill lane {drill.lane} did not stop ({stop_error}); "
            f"its root {_quoted(str(drill.root))} stays for inspection, "
            "because it holds the record and socket of a lane that may "
            "still be running under the approval bypass")
    elif drill.root_identity is None and os.path.lexists(drill.root):
        # A signal between the mkdir and the identity: the root may
        # be this drill's, but nothing proved it, so it stays named.
        problems.append(
            f"the root {_quoted(str(drill.root))} stands, but this drill "
            "recorded no identity for it, so nothing was removed")
    else:
        problem, cleaned, clean_interrupted = drill.clean_once()
        if clean_interrupted and not interrupted:
            run.signal_code = clean_interrupted
        interrupted = interrupted or bool(clean_interrupted)
        if problem:
            problems.append(problem)
    root_state = ("went away" if cleaned
                  else f"{_quoted(str(drill.root))} stays")
    state = (f"the lane stopped and the root {root_state}" if drill.started
             else f"no lane started and the root {root_state}")
    if interrupted:
        detail = "; ".join(problems) or state
        run.outcome = _Outcome(f"{run.signal_word}; {detail}",
                               run.signal_code, state=state)
    elif problems:
        run.outcome = _Outcome("; ".join(problems), 1, state=state)
    else:
        evidence["stop"] = stop_body
        evidence["cleaned"] = cleaned
        run.outcome = _Outcome(None, 0, evidence=evidence, state=state)
    return _deliver(run)


def _stdout_problem() -> str | None:
    """Why stdout can't take the evidence, when that's knowable already.

    Success is a JSON document either way, so a closed or read-only
    stdout is a setup refusal rather than a live approval-bypassing
    lane spent for nothing. A full device still can't be known here,
    and that path already answers well after cleanup.
    """
    try:
        os.fstat(1)
        flags = fcntl.fcntl(1, fcntl.F_GETFL)
    except OSError as exc:
        return f"stdout isn't open for writing ({_os_error(exc)})"
    if flags & os.O_ACCMODE == os.O_RDONLY:
        return "stdout isn't open for writing"
    return None


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    run = _Run(as_json=_json_in_argv(words))

    def terminated(signum: int, frame: object) -> NoReturn:
        raise _Terminated

    try:
        previous = signal.signal(signal.SIGTERM, terminated)
    except (ValueError, OSError):
        previous = None
    try:
        try:
            return _main(words, run)
        except KeyboardInterrupt as exc:
            run.signal_code = _signal_code(exc)
            # A signal in the reporting, in setup, or where no drill
            # existed yet. A settled outcome is reported again in its
            # own words; a drill without one still gets its cleanup.
            try:
                if run.outcome is not None:
                    outcome = run.outcome
                    if outcome.evidence is not None:
                        message = (f"{run.signal_word} while reporting; "
                                   f"{outcome.state}")
                    elif outcome.exit_code in (130, 143):
                        # The first signal already named this ending,
                        # so the reporting one doesn't rename its
                        # words or its code.
                        return _deliver(run)
                    else:
                        message = f"{run.signal_word}; {outcome.message}"
                    run.outcome = _Outcome(message, run.signal_code,
                                           state=outcome.state)
                    return _deliver(run)
                if run.drill is not None:
                    return _finish(run, run.drill, {}, run.failure, True)
                return _report(run, f"{run.signal_word}; no lane is running "
                                    "for this drill", run.signal_code)
            except KeyboardInterrupt as again:
                return _signal_code(again)
    finally:
        if previous is not None:
            signal.signal(signal.SIGTERM, previous)


def _main(words: list[str], run: _Run) -> int:
    parser = _Parser(
        prog=PROG,
        description="Start one throwaway headless Muse lane in its own "
                    "registry, check its echo, receipts, busy-turn "
                    "interrupt and doctor, and stop it. The root must "
                    "not exist yet, the line pins the terminal backend to a dead "
                    "Herdr binary, and "
                    "the prompts stay a fixed echo and a fixed sleep "
                    "because the lane runs under the approval bypass.",
        epilog="Exit 0 means every check held, the lane stopped, and the "
               "root went away when --clean asked for that; the evidence "
               "is one headless-muse-drill/v1 JSON document either way. "
               "Exit 1 means the live drill, the stop or the cleanup "
               "didn't hold, with the root kept whenever a lane might "
               "still be running in it. A bad command line or setup and "
               "output that can't be written are exit 2, the help "
               "included; an interrupt is 130 and a SIGTERM is 143, each "
               "after the same stop attempt an ordinary failure gets, "
               "while a crash or a kill can still leave a lane behind. "
               "With --json a failure "
               "also answers one headless-muse-drill-error/v1 document "
               "carrying the same words stderr got; only the exact flag "
               "before -- earns it for a line the parser refuses itself."
               "\n\nExamples:\n"
               "  python3 scripts/headless-muse-drill.py --agentctl PATH "
               "--root DIR --model MODEL\n"
               "  python3 scripts/headless-muse-drill.py --json "
               "--agentctl PATH --root DIR --model MODEL --clean\n",
        formatter_class=lambda prog: argparse.RawDescriptionHelpFormatter(
            prog, max_help_position=40, width=100))
    parser.words = words
    parser.add_argument("--json", action=_Once, nargs=0, default=None,
                        help="answer a failure with one error document too; "
                             "success is JSON evidence either way")
    parser.add_argument("--agentctl", action=_Once, required=True,
                        help="the built agentctl binary")
    parser.add_argument("--root", action=_Once, required=True,
                        help="a directory that doesn't exist yet, for the "
                             "registry and the lane's working directory")
    parser.add_argument("--model", action=_Once, required=True,
                        help="a model known live on this host; the harness "
                             "default may be dead")
    parser.add_argument("--clean", action=_Once, nargs=0, default=None,
                        help="remove the root afterwards, once the lane "
                             "has proved it stopped")
    args = parser.parse_args(words)
    run.as_json = bool(args.json)
    problem = _stdout_problem()
    if problem is not None:
        # Nobody could read the evidence, so no lane is spent on it.
        run.document_started = True
        run.outcome = _Outcome(f"{problem}, so no lane started", 2)
        return _deliver(run)
    try:
        drill = _setup(args.agentctl, args.root, args.model, bool(args.clean))
        run.drill = drill
        drill.create_root()
    except _SetupError as exc:
        run.outcome = _Outcome(str(exc), 2)
        return _deliver(run)
    evidence: dict[str, JsonValue] = {}
    interrupted = False
    try:
        evidence = drill.work()
    except KeyboardInterrupt as exc:
        run.signal_code = _signal_code(exc)
        interrupted = True
    except _DrillError as exc:
        run.failure = str(exc)
    return _finish(run, drill, evidence, run.failure, interrupted)


if __name__ == "__main__":
    raise SystemExit(main())
