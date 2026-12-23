#!/usr/bin/env python3
"""Smoke-probe catalogued Muse models with one tiny sum (#3100).

Catalogue presence is not servability. This spends one tiny model turn
per model, so it is an operator command, never a watcher pass. Listing
the catalogue spends no turn of its own, and the whole line is judged
before anything spends: an empty, duplicate or over-long catalogue and
a timeout that isn't a positive finite number all refuse first, since
a duplicate would otherwise buy the same turn twice.

The bare array of rows is the shape callers already read, so it doesn't
move. ``--json`` names that answer ``model-smoke/v1``, and it's the
spelling that also answers a refusal, with one ``model-smoke-error/v1``
document carrying the same words stderr got. Child output is read as
bytes and drained whole, because a byte that isn't UTF-8 shouldn't
lose a turn somebody already paid for and a huge answer shouldn't sit
in memory to have its words counted; only the opening of each stream
is kept for the detail. A timeout ends the child's whole process
group, so a grandchild holding a pipe can't hold the probe, and the
words that arrived are counted whole even where an escapee still
holds one. An interrupt and a SIGTERM while a child may exist end
the group for the same reason, the spawn and the cleanup included,
and the child gets the environment that was counted.
"""
from __future__ import annotations

import argparse
import codecs
import dataclasses
import json
import math
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from types import TracebackType
from typing import NoReturn, TextIO

PROMPT = "Reply with only the sum: 17 + 25"
LIST_TIMEOUT_SECONDS = 30.0
MAX_CATALOGUE_MODELS = 1000
MAX_CATALOGUE_BYTES = 1024 * 1024
# Linux caps one argument at 32 pages including its NUL, and a host
# with 4 KiB pages is the narrowest common case. Holding that number
# everywhere means a catalogue is judged the same way on every host,
# and a name past it refuses before anything spends rather than
# coming back as an E2BIG row after an earlier model bought its turn.
MAX_MODEL_NAME_BYTES = 131_071
MAX_REFUSAL = 500
_DETAIL = 200
_RETAINED = 4096
# One wait or join, never the deadline itself: the runner loops back
# to its deadline, so a short poll keeps a huge timeout from
# overflowing a wait without shortening the timeout it was given.
# The poll is also how a recorded signal and a catalogue overflow
# get noticed, since neither one raises out of the wait itself, and
# both drains together get one grace at the end.
_POLL_SECONDS = 0.05
_DRAIN_GRACE_SECONDS = 1.0
# What an exec carries beyond the strings and pointers a caller can
# count. The kernel copies the filename it resolved twice where the
# binary is a script -- once as the script argument the shebang
# produces, once as AT_EXECFN -- and a PATH-resolved binary spells
# none of that in argv, so the filename is counted from the PATH
# candidates rather than from command[0]. A filename past PATH_MAX
# can't exec at all, which caps that term, and the flat part covers
# the interpreter, its optional argument, the shebang recursions
# behind it and the kernel's own alignment, each shebang line being
# at most a few hundred bytes.
_MAX_FILENAME_BYTES = 4096
_EXEC_ALLOWANCE_BYTES = 4096


class _Refusal(Exception):
    """A refusal after the parser finished: one message, exit 2."""


class _Terminated(Exception):
    """SIGTERM while a child may exist, so its group can end first."""


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Only arguments and child output reach here, and a byte that isn't
    UTF-8 arrives surrogateescaped, which no strict JSON caller can
    read back. Literal text that already spells one of this helper's
    escapes gets its backslash escaped in turn, so a raw byte and the
    six characters naming it never publish as one model. Showing isn't
    idempotent, so a string is shown once, at the edge that publishes it.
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
    """``text`` in quotes for a reason, its raw bytes still raw, so the
    showing at the publishing edge remains the only one."""
    quoted: list[str] = []
    for char in text:
        if char in "\\'":
            quoted.append("\\" + char)
        elif char in "\n\r\t":
            quoted.append({"\n": "\\n", "\r": "\\r", "\t": "\\t"}[char])
        elif char.isprintable() or 0xD800 <= ord(char) <= 0xDFFF:
            quoted.append(char)
        elif ord(char) < 0x100:
            quoted.append(f"\\x{ord(char):02x}")
        elif ord(char) < 0x10000:
            quoted.append(f"\\u{ord(char):04x}")
        else:
            quoted.append(f"\\U{ord(char):08x}")
    return "'" + "".join(quoted) + "'"


# An escape the cut fell inside: the spellings _shown and _quoted
# produce, or a backslash that may have been opening one.
_CUT_ESCAPE = re.compile(
    r"\\(?:x[0-9a-f]{0,1}|u[0-9a-f]{0,3}|U[0-9a-f]{0,7})?$")


def _bounded(text: str, limit: int) -> str:
    """``text`` at most ``limit`` long, with no escape cut in half."""
    if len(text) <= limit:
        return text
    return _CUT_ESCAPE.sub("", text[:limit])


@dataclasses.dataclass
class _Capture:
    """One child stream, drained whole and kept only at its opening.

    Words and the ``42`` word are judged as the text passes, so the
    counts stay exact however much a model says, while a token with no
    whitespace in it can't grow the retained state either.
    """

    retained_limit: int
    total_bytes: int = 0
    words: int = 0
    has_sum: bool = False
    _decoder: codecs.IncrementalDecoder = dataclasses.field(
        default_factory=lambda: codecs.getincrementaldecoder("utf-8")(
            "surrogateescape"))
    _kept: list[str] = dataclasses.field(default_factory=list)
    _kept_chars: int = 0
    _started: bool = False
    _token: str = ""
    _token_chars: int = 0
    _closed: bool = False
    _lock: threading.Lock = dataclasses.field(
        default_factory=threading.Lock)

    @property
    def text(self) -> str:
        with self._lock:
            return "".join(self._kept)

    def feed(self, data: bytes) -> bool:
        with self._lock:
            if self._closed:
                return False
            self.total_bytes += len(data)
            self._feed_text(self._decoder.decode(data))
            return True

    def finish(self) -> None:
        """Close the stream, counting a final unterminated word.

        The runner calls this even where a process that escaped the
        group still holds the pipe, because the count shouldn't depend
        on who happens to hold it. Closing is what makes that safe: a
        drain that wakes up later with more bytes drops them instead of
        moving a count somebody is already reading.
        """
        with self._lock:
            if self._closed:
                return
            self._closed = True
            self._feed_text(self._decoder.decode(b"", final=True))
            self._end_token()

    def _end_token(self) -> None:
        if self._token_chars:
            self.words += 1
            self.has_sum = self.has_sum or (
                self._token_chars == 2 and self._token == "42")
        self._token, self._token_chars = "", 0

    def _feed_text(self, text: str) -> None:
        for char in text:
            if char.isspace():
                self._end_token()
            else:
                self._started = True
                self._token_chars += 1
                if self._token_chars <= 2:
                    self._token += char
            # The opening, from the first word on: a detail behind a
            # hundred thousand spaces is still the answer's opening.
            if self._started and self._kept_chars < self.retained_limit:
                self._kept.append(char)
                self._kept_chars += 1


@dataclasses.dataclass
class _Done:
    code: int | None  # None: the timeout ended it
    stdout: _Capture
    stderr: _Capture


class _Signals:
    """An interrupt or SIGTERM, recorded while a child may exist.

    Recording rather than raising is the whole point. A handler that
    raises can land inside the cleanup itself -- in the kill, in the
    wait after it, or on the way into the ``except`` that was going to
    run them -- and a handler installed only once the child is up
    leaves the spawn and the drain setup outside any cleanup at all.
    A recorded signal can't interrupt anything: the syscall it cut
    across retries, so ``Popen`` finishes and hands back a handle,
    and the runner acts on the record at points where it knows
    whether there's a child to end. Blocking signals around the
    spawn was the wrong tool in any case, since the child would
    inherit that mask, while a caught signal resets to its default
    across exec.

    A signal the caller chose to ignore stays ignored, and between
    children the old handlers go back, because there's nothing to
    end there and an operator's kill shouldn't need this script's
    permission. Only the first signal is kept.
    """

    def __init__(self) -> None:
        self.pending: int | None = None
        self._previous: dict[signal.Signals, object] = {}

    def _record(self, signum: int, _frame: object) -> None:
        if self.pending is None:
            self.pending = signum

    def raise_pending(self) -> None:
        if self.pending is None:
            return
        if self.pending == signal.SIGINT:
            raise KeyboardInterrupt
        raise _Terminated

    @staticmethod
    def _mask() -> set[int] | None:
        # Installing and restoring come in pairs, and a signal
        # between the two halves of either pair would meet one old
        # handler and one new. Blocking is only for those moments,
        # never across a spawn, and the caller's own mask goes back
        # exactly as it was.
        if not hasattr(signal, "pthread_sigmask"):
            return None
        return {int(signum) for signum in signal.pthread_sigmask(
            signal.SIG_BLOCK, {signal.SIGINT, signal.SIGTERM})}

    @staticmethod
    def _unmask(old: set[int] | None) -> None:
        if old is not None:
            signal.pthread_sigmask(signal.SIG_SETMASK, old)

    def _restore(self) -> None:
        if not self._previous:
            return
        old = self._mask()
        try:
            for signum, previous in self._previous.items():
                signal.signal(signum, previous)  # type: ignore[arg-type]
        finally:
            self._previous.clear()
            self._unmask(old)

    def __enter__(self) -> _Signals:
        if threading.current_thread() is not threading.main_thread():
            return self
        old = self._mask()
        try:
            for signum in (signal.SIGINT, signal.SIGTERM):
                previous = signal.getsignal(signum)
                if previous == signal.SIG_IGN:
                    continue
                self._previous[signum] = (
                    signal.SIG_DFL if previous is None else previous)
                signal.signal(signum, self._record)
        except BaseException:
            self._unmask(old)
            self._restore()
            raise
        self._unmask(old)
        return self

    def __exit__(self, _kind: type[BaseException] | None,
                 _exc: BaseException | None,
                 _trace: TracebackType | None) -> None:
        self._restore()


def _end_group(child: subprocess.Popen[bytes]) -> None:
    try:
        if hasattr(os, "killpg"):
            os.killpg(child.pid, signal.SIGKILL)
        else:
            child.kill()
    except (ProcessLookupError, PermissionError, OSError):
        child.kill()


def _run(command: list[str], timeout: float, retained: int,
         max_bytes: int | None = None) -> _Done:
    """One child, its streams drained, ended whole at ``timeout``.

    ``max_bytes`` ends a child whose stream passes it, which only the
    catalogue asks for: a model answer is drained however long it is,
    while a listing nobody can use shouldn't keep arriving. A raise
    from the spawn itself (no such binary, an argument too long) is
    the caller's to name, unless a signal arrived beside it.
    """
    captures = (_Capture(retained), _Capture(retained))
    overflow = threading.Event()

    def drain(stream: object, capture: _Capture) -> None:
        descriptor = stream.fileno()  # type: ignore[attr-defined]
        try:
            while True:
                data = os.read(descriptor, 65536)
                if not data or not capture.feed(data):
                    return
                if max_bytes is not None and capture.total_bytes > max_bytes:
                    overflow.set()
                    return
        except OSError:
            return
        finally:
            capture.finish()

    # One cleanup covers the spawn, the drain setup, the loop, the
    # kill and the grace, whenever there's a child at all. The child
    # sits in a session of its own, so a signal landing in any of
    # those windows would otherwise leave a paid turn running with
    # nobody left to read it, and so would a drain that wouldn't
    # start. Signals are recorded across all of it rather than
    # raised (see _Signals), which is what keeps the cleanup itself
    # from being cut across.
    child: subprocess.Popen[bytes] | None = None
    done: _Done | None = None
    signals = _Signals()
    with signals:
        try:
            signals.raise_pending()  # before the spawn, so it spends nothing
            # The environment that was counted, rather than the one
            # this process inherited: os.environ collapses duplicate
            # keys and drops entries with no "=", while an inherited
            # exec carries both, so leaving env= unset would let a
            # hundred kilobytes ride along uncounted and PATH lookup
            # read a different mapping from the one that was judged.
            child = subprocess.Popen(
                command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                stderr=subprocess.PIPE, bufsize=0, env=os.environ,
                start_new_session=hasattr(os, "killpg"))
            signals.raise_pending()  # during the spawn: there's a handle now
            threads = [threading.Thread(target=drain, args=(stream, capture),
                                        daemon=True)
                       for stream, capture in zip((child.stdout, child.stderr),
                                                  captures, strict=True)
                       if stream is not None]
            for thread in threads:
                thread.start()
            deadline = time.monotonic() + timeout
            timed_out = False
            # One loop for every shape, and the deadline is the only
            # thing that ends it early besides a signal, an overflow
            # and a child whose pipes have closed. A polled wait or
            # join comes back here rather than deciding anything,
            # which is what keeps a pipe holder from shortening a
            # long timeout and an overflow beside one from waiting
            # out the clock.
            while True:
                signals.raise_pending()
                if overflow.is_set():
                    break
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    timed_out = child.poll() is None or any(
                        thread.is_alive() for thread in threads)
                    break
                step = min(remaining, _POLL_SECONDS)
                if child.poll() is None:
                    try:
                        child.wait(timeout=step)
                    except subprocess.TimeoutExpired:
                        pass
                else:
                    alive = [thread for thread in threads if thread.is_alive()]
                    if not alive:
                        break
                    # The child is gone and something still holds a
                    # pipe. That something gets the rest of the
                    # timeout, not forever and not one polled join.
                    alive[0].join(timeout=step)
            if timed_out or overflow.is_set() or child.poll() is None:
                _end_group(child)
            code = child.wait()
            # A process that escaped the group can hold a pipe past
            # every bound here; the threads are daemons, so it can't
            # hold us. Both drains share the one grace, since they
            # were running in parallel all along, and whatever
            # arrived is then closed and counted whole. The grace is
            # still inside the recording, so a signal here answers
            # with its document rather than killing the script where
            # it stands.
            grace = time.monotonic() + _DRAIN_GRACE_SECONDS
            for thread in threads:
                thread.join(timeout=max(0.0, grace - time.monotonic()))
            for capture in captures:
                capture.finish()
            done = _Done(None if timed_out else code, captures[0], captures[1])
        except BaseException as exc:
            if child is not None:
                _end_group(child)
                child.wait()
            # An operator's kill beside a spawn that couldn't start,
            # or beside a drain that wouldn't, is still a kill:
            # answering a row for it would go on to buy the next
            # model's turn. The signal wins, with the other failure
            # chained behind it.
            if signals.pending is not None and not isinstance(
                    exc, (KeyboardInterrupt, _Terminated)):
                signals.raise_pending()
            raise
    # Checked after the old handlers go back, so a signal in the kill,
    # the grace or the restoration window isn't the one that gets
    # lost; anything later than this meets the caller's handlers,
    # which is what between children means.
    signals.raise_pending()
    assert done is not None
    return done

def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a word that isn't UTF-8 in the
    literal spelling _shown puts in the document.
    """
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
    """Best effort: a stderr that can't be written doesn't move an
    exit the product already earned, in either direction."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"model-smoke: cannot write {what} to stdout: "
            f"{_os_error(failure)}\n")
    return False


def _refusal_text(message: str) -> str:
    """A refusal as both streams carry it: shown once, then bounded, so
    a very long word or a child's own words can't size it."""
    shown = _shown(message)
    return (shown if len(shown) <= MAX_REFUSAL
            else _bounded(shown, MAX_REFUSAL - 3) + "...")


def _error(shown: str, exit_code: int = 2) -> bool:
    document = {"schema": "model-smoke-error/v1", "message": shown,
                "exit_code": exit_code}
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool, exit_code: int = 2) -> int:
    text = _refusal_text(message)
    landed = _error(text, exit_code) if as_json else True
    _stderr(f"model-smoke: {text}\n")
    # Output that can't be written is 2 whatever the verdict was, and
    # a signal is no exception: its document carries 130 or 143, but a
    # document nobody got hasn't earned either one.
    return exit_code if landed else 2


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--binary=--json`` stays a binary and a model named ``--json``
    stays a model.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        message = _refusal_text(message)
        # Argparse sets its namespace as it walks the line, and it only
        # refuses unknown words at the end while a bad value goes where
        # it stands, so the namespace mid-parse would let an abbreviation
        # earn a document depending on where the bad word sat. The argv
        # scan is the whole answer here, because nothing calls this once
        # the parse has finished: a finished line keeps the flag it
        # parsed, abbreviation included, through args.json in _fail.
        if _json_in_argv(self.words):
            _error(message)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def _float_arg(value: str) -> float:
    try:
        return float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"invalid float value: {_quoted(value)}") from None


def _detail(done: _Done) -> str:
    """The answer's opening, or a failure's own words where it gave any.

    A model that failed usually says why on stderr and nothing at all
    on stdout, which is exactly the detail this used to throw away.
    Nothing is sliced here, because the callers bound what they
    publish after showing it and a pre-slice at the bound would hand
    _bounded a string of exactly that length, half an escape and all,
    for it to return untouched. What the capture retained is the
    bound on this, and the published bound is the caller's.
    """
    out, err = done.stdout.text.strip(), done.stderr.text.strip()
    return err if done.code not in (0, None) and err else out


def _checked(models: list[str], where: str) -> list[str]:
    seen: set[str] = set()
    for model in models:
        if not model.strip():
            raise _Refusal(f"{where} names an empty model")
        if "\0" in model:
            raise _Refusal(f"{where} names a model with a NUL in it, "
                           "which no command line can carry")
        # Encoded, since the limit is on bytes and a raw byte that
        # arrived surrogateescaped is still one of them. The catalogue
        # is the only door for a name this long, and judging it here is
        # what keeps an earlier model from buying its turn first.
        if len(os.fsencode(model)) > MAX_MODEL_NAME_BYTES:
            raise _Refusal(f"{where} names a model past "
                           f"{MAX_MODEL_NAME_BYTES} bytes, which no command "
                           "line can carry")
        if model in seen:
            raise _Refusal(f"{where} names {_quoted(model)} twice; "
                           "one turn per model is the whole point")
        seen.add(model)
    return models


def _catalogue(binary: str) -> list[str]:
    try:
        done = _run([binary, "exec", "--list-models"], LIST_TIMEOUT_SECONDS,
                    MAX_CATALOGUE_BYTES, MAX_CATALOGUE_BYTES)
    except (OSError, ValueError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        raise _Refusal(f"cannot list models with {binary}: {reason}") from exc
    # Bytes before the clock: an overflow the drains only finished
    # reading during their grace is still an overflow, and blaming a
    # timeout for it would be a false message about a true refusal.
    if max(done.stdout.total_bytes, done.stderr.total_bytes) > MAX_CATALOGUE_BYTES:
        raise _Refusal("cannot list models: the listing passed "
                       f"{MAX_CATALOGUE_BYTES} bytes, which no catalogue is")
    if done.code is None:
        raise _Refusal("cannot list models: the listing timed out after "
                       f"{LIST_TIMEOUT_SECONDS:g} seconds")
    if done.code != 0:
        words = _detail(done)
        raise _Refusal(f"cannot list models (exit {done.code})"
                       + (f": {words}" if words else ""))
    models = [line.strip() for line in done.stdout.text.splitlines()
              if line.strip()]
    if not models:
        raise _Refusal("the catalogue is empty, so there's no model to "
                       "smoke; name the models explicitly if you know them")
    if len(models) > MAX_CATALOGUE_MODELS:
        raise _Refusal(f"the catalogue names {len(models)} models, past the "
                       f"{MAX_CATALOGUE_MODELS} this will buy turns for at "
                       "once; name the models to smoke explicitly")
    return _checked(models, "the catalogue")


def _probe_command(binary: str, model: str) -> list[str]:
    return [binary, "exec", "--model", model,
            "--reasoning-effort", "low", "--no-session-log", PROMPT]


def _arg_max() -> int | None:
    try:
        limit = os.sysconf("SC_ARG_MAX")
    except (AttributeError, ValueError, OSError):
        return None
    return limit if limit > 0 else None


def _filename_bytes(binary: str) -> int:
    """The longest filename the spawn could resolve ``binary`` to.

    This mirrors what Popen tries rather than guessing at it: a
    binary with a directory in it is tried as spelled, and any other
    is joined onto every entry of the counted environment's PATH,
    the empty entries and the default path included. Which candidate
    execs depends on what happens to be executable there, so the
    longest is the one counted; a non-executable or missing earlier
    entry can't make the allowance too small, and a candidate past
    PATH_MAX can't exec at all.
    """
    encoded = os.fsencode(binary)
    if os.path.dirname(encoded):
        candidates = [encoded]
    else:
        candidates = [os.path.join(os.fsencode(directory), encoded)
                      for directory in os.get_exec_path(os.environ)]
    return min(max(len(candidate) for candidate in candidates),
               _MAX_FILENAME_BYTES)


def _spawn_bytes(command: list[str]) -> int:
    """What one exec would carry: both string lists and their pointers.

    A script binary also brings the resolved filename twice and its
    interpreter behind it, which no caller can spell exactly, so an
    allowance for that rides along rather than a pretended exact
    number. argv[0] is counted in the strings as well, and a shebang
    drops it, so a binary named by a long path is refused a little
    earlier than a kernel would refuse it. That is the trade: a
    narrow band of absurd environments, against not gambling on
    exact kernel accounting with an earlier model's turn.
    """
    environ = os.environ
    strings = (sum(len(os.fsencode(word)) + 1 for word in command)
               + sum(len(os.fsencode(key)) + len(os.fsencode(value)) + 2
                     for key, value in environ.items()))
    pointers = (len(command) + len(environ) + 2) * 8
    return (strings + pointers + 2 * _filename_bytes(command[0])
            + _EXEC_ALLOWANCE_BYTES)


def _checked_spawns(binary: str, models: list[str]) -> None:
    """Refuse a probe no exec could start, before any of them spends.

    The per-argument check in _checked isn't the whole of it: an
    environment tuned near the host's total limit lets a short model
    buy its turn and a long one come back E2BIG, which is the same
    spent-first shape with a different cause. The listing isn't
    checked this way, and doesn't need to be, since it can only
    refuse: nothing has spent yet where it runs.
    """
    limit = _arg_max()
    if limit is None:
        return
    for model in models:
        if _spawn_bytes(_probe_command(binary, model)) > limit:
            raise _Refusal(
                "the command line and the environment together come "
                f"too close to {limit} bytes for one model, so its "
                "probe might not start; shorten the environment first")


def _probe(binary: str, model: str, timeout: float) -> dict[str, object]:
    started = time.monotonic()
    try:
        done = _run(_probe_command(binary, model), timeout, _RETAINED)
    except (OSError, ValueError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        code, words, ok = -1, 0, False
        detail = _bounded(_shown(f"{reason}: {binary}"), _DETAIL)
    else:
        words = done.stdout.words
        if done.code is None:
            code, ok = -1, False
            detail = f"timed out after {timeout:g} seconds"
        else:
            code, detail = done.code, _bounded(_shown(_detail(done)), _DETAIL)
            ok = code == 0 and done.stdout.has_sum
    return {"model": _shown(model), "ok": ok,
            "seconds": round(time.monotonic() - started, 2),
            "words_in": len(PROMPT.split()), "words_out": words,
            "exit": code, "detail": detail}


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="model_smoke.py",
        description="Smoke-probe Muse models with one tiny sum (#3100).\n"
                    "Catalogue presence is not servability, so this spends\n"
                    "one tiny model turn per model; it's an operator\n"
                    "command, never a watcher pass. Listing the catalogue\n"
                    "spends no turn, and the whole line is judged before\n"
                    "anything spends. A catalogue past 1000 models or\n"
                    "1048576 bytes refuses too, as does an empty one, and\n"
                    "so does a model name past 131071 bytes, which no\n"
                    "command line can carry, and a command line that\n"
                    "together with the environment comes too close to\n"
                    "the host's total exec limit.",
        epilog="The bare array of rows is the shape callers already read\n"
               "and it doesn't move; --json names the answer\n"
               "model-smoke/v1 and answers a refusal with one\n"
               "model-smoke-error/v1 document carrying the same words\n"
               "stderr got. A row says whether 42 stood as a word in\n"
               "the answer, how long the turn took, the words in and\n"
               "out, the child's exit (-1 when it couldn't start or\n"
               "the timeout ended it) and the opening of the answer,\n"
               "or of the failure's own words. Words that arrived are\n"
               "counted whole, a final one with no newline included,\n"
               "even where a process that escaped the group still\n"
               "holds a pipe. Exit 0 means at least\n"
               "one model answered, exit 1 means none did (the rows\n"
               "still land whole), and exit 2 is a line or a catalogue\n"
               "this won't spend on, or output that can't be written.\n"
               "An interrupt ends the child's group and exits 130, and\n"
               "SIGTERM while a child may exist does the same at 143,\n"
               "the spawn and the cleanup included;\n"
               "a document that can't be written is 2 either way.\n\n"
               "Examples:\n"
               "  model_smoke.py --json MODEL    one tiny turn, named\n"
               "  model_smoke.py                 the whole catalogue, "
               "a turn each\n",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    parser.add_argument("--binary", default=None,
                        help="the Muse binary (default $AGENTCTL_MUSE_BIN "
                             "or muse); it must not be empty, and a "
                             "leading ~ expands to a home directory")
    parser.add_argument("--timeout", type=_float_arg, default=120.0,
                        help="seconds one model gets, a positive finite "
                             "number (default 120); the timeout ends the "
                             "child's whole process group")
    parser.add_argument("--json", action="store_true",
                        help="name the answer model-smoke/v1, and answer a "
                             "refusal with one model-smoke-error/v1 "
                             "document carrying the same words stderr got")
    parser.add_argument("models", nargs="*", metavar="MODEL",
                        help="models to probe, one tiny turn each; a model "
                             "named twice or an empty one refuses before "
                             "anything spends (default: the live catalogue)")
    args = parser.parse_args(words)
    try:
        if args.binary == "":
            raise _Refusal("--binary must not be empty")
        if not math.isfinite(args.timeout) or args.timeout <= 0:
            raise _Refusal("--timeout must be a positive finite number")
        # Only an explicit empty refuses. An empty environment variable
        # reads as unset, because timers export blanks they never meant.
        chosen = args.binary or os.environ.get("AGENTCTL_MUSE_BIN") or "muse"
        source = "--binary" if args.binary else "$AGENTCTL_MUSE_BIN"
        try:
            binary = str(Path(chosen).expanduser())
        except RuntimeError as exc:
            raise _Refusal(f"{source} {_quoted(chosen)} cannot be "
                           f"expanded: {exc}") from exc
        models = (_checked(list(args.models), "the command line")
                  if args.models else _catalogue(binary))
        _checked_spawns(binary, models)
        rows = [_probe(binary, model, args.timeout) for model in models]
    except _Refusal as exc:
        return _fail(str(exc), args.json)
    except KeyboardInterrupt:
        return _fail("interrupted, so there's no verdict; no child was "
                     "left running, and a turn may already have been spent",
                     args.json, 130)
    except _Terminated:
        return _fail("terminated, so there's no verdict; no child was "
                     "left running, and a turn may already have been spent",
                     args.json, 143)
    working = any(row["ok"] for row in rows)
    if args.json:
        document = {"schema": "model-smoke/v1", "ok": working, "models": rows}
        text = json.dumps(document, sort_keys=True, allow_nan=False) + "\n"
    else:
        text = json.dumps(rows, indent=1, allow_nan=False) + "\n"
    if not _stdout(text, "the rows"):
        return 2
    return 0 if working else 1


if __name__ == "__main__":
    raise SystemExit(main())
