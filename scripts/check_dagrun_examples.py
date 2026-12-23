#!/usr/bin/env python3
"""Validate every shipped DAG example under one selected implementation.

Two examples state a fixed resource contract that a smaller runner cannot
honestly satisfy. Example 05 fixes its guest width at eight jobs; example 08
models a clean-build worker under a 16 GiB hard memory cap. On a runner below
either contract this harness does not skip the example, shrink its contract,
or report capacity it does not have. It runs the example and requires the
engine's documented pre-spawn refusal instead: a refusal that names the
contract and the runner's real budget, with evidence the guest never started.
The low-memory path for example 08 therefore *proves an expected pre-spawn
refusal*; it does not execute the example. At or above the contract both
examples execute at full strength, unchanged.

    python3 scripts/check_dagrun_examples.py --engine python
    python3 scripts/check_dagrun_examples.py --engine rust --json

The text keeps the shape the gate log has always had -- a heading per
example, the engine's own output live and where the engine put it, the
validated count at the end -- because the gate starts this check and its
step log is the contract. ``--json`` prints one
``dagrun-examples-check/v1`` document instead, with every result beside
the cases that didn't run, and the engine speaks on stderr there so its
output can't reach the document's stream, except for an expected
refusal, which this harness has to capture to judge and therefore
reports as its result rather than live. A failure before there's a
verdict answers one ``dagrun-examples-check-error/v1`` document carrying
the same words stderr got. Exit 1 is the check failing however it
failed, with the engine's own code or signal named rather than passed
through, since exit 2 belongs to a bad command line and the engine's
refusals are exit 2 too. An interrupt is 130, and the cases already
attempted are timed either way.
"""

from __future__ import annotations

import argparse
import csv
import fcntl
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn, TextIO


REPO_ROOT = Path(__file__).resolve().parent.parent
# Loaded by path in graph-contract tests; see check_python_packages.
sys.path.insert(0, str(Path(__file__).resolve().parent))

import case_timings  # noqa: E402
VALIDATION_JOBS_ENV = "AGENT_UTILS_VALIDATION_JOBS"
DEFAULT_VALIDATION_JOBS = 8
FIXED_WIDTH_EXAMPLE = "05-inner-jobs.json"
FIXED_WIDTH_JOBS = 8
#: Example 08's documented contract: a clean-build worker under a 16 GiB hard
#: cap. The same value is the example step's ``hard_mem_max_bytes`` and the
#: outer validation gate's delegated envelope; the graph-contract tests pin
#: all three together so the small-runner path cannot quietly shrink any one.
FIXED_MEMORY_EXAMPLE = "08-dagrun-clean-build-sweep.yaml"
FIXED_MEMORY_BYTES = 17179869184

# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
#: A usage refusal is bounded, so one very long word can't size the
#: report. A check's own failure isn't: it carries the engine's output,
#: which is the diagnostic the gate log exists for.
_MAX_USAGE = 2000
#: Plain decimal, the way the kernel and the gate write a count. Python's
#: int() would also take signs, underscores and surrounding spaces, and
#: isdecimal() takes digits from scripts neither writer uses.
_PLAIN_DECIMAL = re.compile(r"[0-9]+\Z")
#: The files directly inside ``examples/`` that aren't examples. The
#: loader reads anything that isn't YAML as JSON, so a regular file
#: outside this list and the example spellings is an example the gate
#: would never run, whatever its name looks like; naming a future data
#: file here is the deliberate act that keeps it from slipping past.
_NON_EXAMPLES = frozenset({"README.md", "dagrun-scaling-workload.py"})
#: The one sentence both engines write after the width refusal's
#: detail (``py/dagrun/scheduler.py`` and ``rs/dagrun/src/scheduler.rs``
#: format the same text). Any other tail isn't their line.
_WIDTH_TAIL = (
    "; this machine must declare one -- set cmdtype to a known value, set "
    "$DAGRUN_JOBS_ENV to the guest's worker-count ENV VAR (e.g. "
    "CARGO_BUILD_JOBS), or set the step's jobs_flag to its worker-count "
    "OPTION -- or reduce preferred_inner_jobs, or raise --max-cpus"
)
#: A budget answer by its producer opening, before its numbers are
#: judged. Exactly one of these may stand on stderr and none on
#: stdout, because a valid line beside a contradictory one is two
#: answers about what the engine did, and the first one the matcher
#: happens to reach isn't evidence. Counting with a pattern that
#: required the source whole missed a second answer however a real
#: line can stop being whole: the effective line cut inside ``bytes``,
#: the CPA line cut at ``--max-mem``, the modeled ceiling at the space
#: before its arrow, or a whole refusal naming its budget ``8GiB``,
#: ``+8589934592`` or with underscores. The opening has none of that
#: detail in it, so every truncation from the opening on and every
#: spelling after it counts, the modeled ceiling and the CPA refusal
#: included, since either one beside a refusal is the same second
#: answer. Width takes the same rule, which is what makes
#: ``--max-cpus seven`` a second answer rather than chatter.
#:
#: The lines a real run prints on its way to the refusal are the
#: exceptions, and they're enumerable because both engines write the
#: same ones. Only four share a memory opening: the two ceilings
#: tighter than the request and the two outer-scope lines naming
#: which ceiling won. Those four are judged whole below, numbers
#: included, so a warning cut short or one whose numbers couldn't
#: come from one run counts as an answer instead of vouching for
#: itself. The inherited default, an unparseable request, the
#: modeled-floor note and the cgroup warnings open differently and
#: were never answers. A bare ``REFUSED — ...``, a leading space and
#: the scheduler's starve line stay outside as well, because neither
#: engine opens an answer that way.
_MEMORY_ANSWER_OPENINGS = (
    "dagrun: --max-mem",
    "dagrun: effective --max-mem",
    "dagrun: run: CPA",
)
_WIDTH_ANSWER_OPENING = "dagrun: run: --max-cpus"
#: The two ceilings tighter than the request, in ``_select_max_mem_bytes``
#: and ``_clamp_max_mem_to_outer_scope`` and their Rust mirrors. Each
#: names the request, the tighter ceiling, and then that ceiling again.
_MEMORY_CEILING_WARNINGS = (
    re.compile(
        r"dagrun: --max-mem ([0-9]+) bytes exceeds inherited delegated "
        r"memory ceiling ([0-9]+) bytes; using ([0-9]+) bytes\Z"
    ),
    re.compile(
        r"dagrun: --max-mem ([0-9]+) bytes exceeds the verified outer "
        r"scope MemoryMax ([0-9]+) bytes; planning and memory packing "
        r"use ([0-9]+) bytes\Z"
    ),
)
#: Which ceiling won, said before a boxed run re-execs. The outer cap
#: is the smallest of availability, the environment and the request,
#: so it either is the request or sits below it.
_MEMORY_OUTER_CEILING = re.compile(
    r"dagrun: --max-mem is the outer scope ceiling: "
    r"MemoryMax=([0-9]+) bytes\.\Z"
)
_MEMORY_DID_NOT_BIND = re.compile(
    r"dagrun: --max-mem ([0-9]+) bytes did not bind; the "
    r"derived/environment boundary is smaller: "
    r"MemoryMax=([0-9]+) bytes\.\Z"
)
_MEMORY_REFUSAL = re.compile(
    r"dagrun: (?:--max-mem ([0-9]+)|effective --max-mem ([0-9]+) bytes): "
    r"REFUSED — minimum runnable footprint ([0-9]+) bytes "
    r"cannot fit safely within budget ([0-9]+) bytes\Z"
)


class _OutputGone(Exception):
    """Stdout can't be written, so there's no caller left to report to."""


#: Whether this run has attempted a stdout write. An interrupt in the
#: help or in a parser error's document mustn't earn a second document
#: from the whole-run guard, and nothing else knows the write began.
_STDOUT_ATTEMPTED = False


class _ProfileFailure(RuntimeError):
    """The profile smoke failed, with the engine's ending as data.

    The message named the code all along; the document's row didn't,
    so a caller reading fields saw nulls where every example row
    carries what actually happened.
    """

    def __init__(
        self, message: str, *, engine_exit_code: int | None,
        engine_signal: int | None,
    ) -> None:
        super().__init__(message)
        self.engine_exit_code = engine_exit_code
        self.engine_signal = engine_signal


def _decimal(raw: str) -> int | None:
    """A plain decimal count, however many zeros it leads with.

    The digits that carry the value are what ``int()`` gets, because
    bounding the stripped length and then converting the original is
    how five thousand zeros reached Python's digit limit and crashed
    a reader that had just judged them a reasonable number.
    """

    if not _PLAIN_DECIMAL.match(raw):
        return None
    digits = raw.lstrip("0")
    if len(digits) > 18:
        return None
    return int(digits) if digits else 0


def _captured(value: bytes | str | None) -> bytes:
    """Captured engine output as the bytes the engine wrote.

    The engine runs captured as bytes, since text mode's universal
    newlines had already eaten the carriage returns before anything
    here could replay them. A library fake may still answer with
    text, and that text goes back through the same decoding.
    """

    if value is None:
        return b""
    if isinstance(value, str):
        return value.encode("utf-8", "surrogateescape")
    return value


def _stdout_unavailable() -> OSError | None:
    """Why nothing can reach stdout, when that's knowable up front.

    A closed or unwritable descriptor 1 is knowable before any work,
    while a full disk or a broken pipe isn't, so the run asks first
    and keeps its ordinary write failures for the rest. JSON mode was
    where this mattered: progress goes to stderr there, so a closed
    stdout used to spend the clean-build sweep before it discovered
    nobody could read the verdict. The question is whether the mode
    is one of the two writable ones, rather than whether it's
    read-only: an ``O_PATH`` descriptor reads back as read-only, but
    access mode 3 doesn't, and it spent the whole JSON run before the
    document failed with ``EBADF``.
    """

    try:
        flags = fcntl.fcntl(1, fcntl.F_GETFL)
    except OSError as exc:
        return exc
    if flags & os.O_ACCMODE not in (os.O_WRONLY, os.O_RDWR):
        return OSError(9, "Bad file descriptor")
    return None


@dataclass(frozen=True)
class _Outcome:
    """One case's verdict, in the shape the document publishes."""

    case: str
    status: str  # pass, expected_refusal, fail, interrupted
    elapsed_s: float
    engine_exit_code: int | None = None
    signal: int | None = None
    message: str | None = None


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling.

    Arguments and paths that aren't UTF-8 arrive surrogateescaped, which
    no strict JSON caller can read back. Literal text that already
    spells one of this helper's escapes gets its backslash escaped in
    turn, so a raw byte and the six characters naming it never publish
    as one word.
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


def _write_bytes(fd: int, data: bytes) -> OSError | None:
    """All of ``data`` to a descriptor, or the failure that stopped it."""
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a word that isn't UTF-8 in the
    literal spelling _shown puts in the document.
    """
    return _write_bytes(fd, text.encode("utf-8", "backslashreplace"))


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an exit
    the check already earned, in either direction.

    The stream first, since library callers capture it there, and the
    descriptor behind a stream that's closed or missing.
    """
    stream = sys.stderr
    if stream is not None:
        try:
            stream.write(text)
            stream.flush()
            return
        except (OSError, ValueError):
            pass
    _write(2, text)


def _stderr_bytes(data: bytes) -> None:
    """The engine's own bytes on stderr, exactly as it wrote them."""
    stream = sys.stderr
    if stream is not None:
        try:
            stream.flush()
        except (OSError, ValueError):
            pass
    _write_bytes(2, data)


def _failure_detail(failure: OSError) -> str:
    return (f"[Errno {failure.errno}] {failure.strerror}"
            if failure.errno is not None and failure.strerror
            else failure.strerror or str(failure))


def _stdout(text: str, what: str) -> bool:
    global _STDOUT_ATTEMPTED
    _STDOUT_ATTEMPTED = True
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr("check_dagrun_examples: cannot write "
            f"{what} to stdout: {_failure_detail(failure)}\n")
    return False


def _jsonable(value: object) -> object:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, dict):
        return {key: _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value


def _document_text(document: dict[str, object], *, shown: bool = False) -> str:
    # ``shown`` is for a message the caller already bounded after putting
    # it through _shown; showing it twice would escape its own escapes.
    ready = document if shown else _jsonable(document)
    return json.dumps(ready, sort_keys=True, allow_nan=False) + "\n"


def _emit(document: dict[str, object], what: str, *, shown: bool = False) -> bool:
    return _stdout(_document_text(document, shown=shown), what)


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape. A line the
    parser finished keeps an abbreviation instead: main passes what
    argparse actually parsed for the errors it judges itself.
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

    def error(self, message: str, as_json: bool | None = None) -> NoReturn:
        shown = _shown(message)
        if len(shown) > _MAX_USAGE:
            shown = shown[:_MAX_USAGE - 3]
            # A bound that lands inside a \udcXX escape would publish
            # half of one, in a spelling nothing here produced.
            partial = re.search(r"\\u[0-9a-f]{0,3}\Z", shown)
            if partial is not None:
                shown = shown[:partial.start()]
            shown += "..."
        if _json_in_argv(self.words) if as_json is None else as_json:
            _emit({"schema": "dagrun-examples-check-error/v1", "message": shown,
                   "exit_code": 2}, "the error document", shown=True)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {shown}\n")
        raise SystemExit(2)


class _Once(argparse.Action):
    """A scalar option somebody may name once.

    Argparse would otherwise let the last ``--engine`` win in silence,
    which is how a gate step ends up validating one implementation
    twice while its name promises the other.
    """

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
        setattr(namespace, self.dest, values)


def _effective_validation_jobs() -> int:
    """Return this process's effective whole-core affinity/quota budget."""

    python_root = str(REPO_ROOT / "py")
    inserted = python_root not in sys.path
    if inserted:
        sys.path.insert(0, python_root)
    try:
        from dagrun.profile_enrich import container_core_budget

        return container_core_budget()
    finally:
        if inserted:
            sys.path.remove(python_root)


def _validation_jobs(
    environment: dict[str, str] | None = None, *, effective_jobs: int | None = None
) -> int:
    """Read the nested CPU budget delivered through the outer DAG's jobs_env channel."""

    environ = os.environ if environment is None else environment
    effective = _effective_validation_jobs() if effective_jobs is None else effective_jobs
    if effective < 1:
        raise ValueError(f"effective CPU budget must be positive, got {effective}")
    raw = environ.get(VALIDATION_JOBS_ENV)
    if raw is None:
        return min(effective, DEFAULT_VALIDATION_JOBS)
    if not _PLAIN_DECIMAL.match(raw) or not raw.strip("0"):
        raise ValueError(
            f"{VALIDATION_JOBS_ENV} must be a positive integer, got {raw!r}"
        )
    # A budget wider than any runner clamps like a merely large one.
    # Converting it whole wouldn't: int() refuses a few thousand digits,
    # so a nonsense budget arrived as a crash instead of a clamp.
    digits = raw.lstrip("0")
    jobs = int(digits) if len(digits) <= 9 else DEFAULT_VALIDATION_JOBS
    return min(jobs, effective, DEFAULT_VALIDATION_JOBS)


def _memory_budget_bytes(*, cgroup_cap: int | None, mem_total: int | None) -> int | None:
    """The honest memory budget: the smaller of the signals that could be read.

    ``MemAvailable`` is deliberately not a signal here. It moves with whatever
    else the host is doing, so a busy large runner would flap between executing
    example 08 and expecting its refusal. Total memory and a finite cgroup cap
    are properties of the runner, which is what the contract is stated against.
    """

    # A finite cap of zero is a budget, not a missing signal: dropping
    # it ran example 08 on a runner with no memory at all and called the
    # engine's refusal a failure. A host total of zero isn't a host.
    signals = [value for value in (cgroup_cap,) if value is not None and value >= 0]
    if mem_total is not None and mem_total > 0:
        signals.append(mem_total)
    return min(signals) if signals else None


def _mem_total_bytes() -> int | None:
    try:
        lines = [
            line
            for line in Path("/proc/meminfo").read_bytes().decode("utf-8").split("\n")
            if line.startswith("MemTotal:")
        ]
    except (OSError, UnicodeError):
        return None
    if len(lines) != 1:
        return None
    matched = re.fullmatch(r"MemTotal:[ \t]+([0-9]+) kB", lines[0])
    value = _decimal(matched.group(1)) if matched is not None else None
    return value * 1024 if value else None


def _ancestor_memory_cap_bytes(
    *,
    cgroup_root: Path = Path("/sys/fs/cgroup"),
    proc_cgroup: Path = Path("/proc/self/cgroup"),
) -> int | None:
    """The tightest finite ``memory.max`` from this process's cgroup to the root.

    This mirrors the engine's own delegated-ceiling scan (it walks ancestors
    for the tightest cap): reading only the hierarchy root's ``memory.max``
    misses a cap on an intermediate slice, so harness and engine could
    classify the same runner oppositely.
    """

    try:
        text = proc_cgroup.read_bytes().decode("utf-8")
    except (OSError, UnicodeError):
        return None
    paths = []
    for line in text.split("\n"):
        parts = line.split(":", 2)
        if len(parts) == 3 and parts[0] == "0" and parts[1] == "":
            paths.append(parts[2])
    # One v2 line, naming an absolute path inside the hierarchy. Two
    # lines left the last one standing, and a ``..`` walked the scan
    # out of the hierarchy and read somebody else's memory.max.
    if len(paths) != 1 or not paths[0].startswith("/"):
        return None
    parts = [part for part in paths[0].split("/") if part]
    if any(part in (".", "..") or "\x00" in part for part in parts):
        return None
    current = cgroup_root.joinpath(*parts)
    tightest: int | None = None
    # Every ancestor, however deep the hierarchy is: the old walk gave
    # up after 64 levels and reported the tightest cap below them as if
    # the slices above had been read.
    while True:
        # The slice itself has to be there. A missing ``memory.max``
        # inside a real slice means the controller isn't enabled, but
        # the same absence below a path that doesn't exist used to
        # return the root's cap for a cgroup this process isn't in.
        try:
            if not stat.S_ISDIR(current.stat().st_mode):
                return None
        except OSError:
            return None
        try:
            raw = (current / "memory.max").read_bytes().decode("utf-8")
        except FileNotFoundError:
            raw = None  # the controller isn't enabled on this slice
        except (OSError, UnicodeError, ValueError):
            return None
        if raw is not None:
            # The kernel's own spelling, whole: ``max`` or a plain
            # decimal, with the newline it ends the file with and
            # nothing around it. ``strip()`` used to take a cap
            # wrapped in non-breaking spaces, which is a file somebody
            # else wrote rather than a signal, and so is a file with
            # no newline at the end of it.
            if not raw.endswith("\n"):
                return None
            spelling = raw[:-1]
            if spelling != "max":
                value = _decimal(spelling)
                if value is None:
                    return None
                if tightest is None or value < tightest:
                    tightest = value
        if current == cgroup_root:
            return tightest
        current = current.parent


def _effective_memory_budget_bytes() -> int | None:
    """This process's ancestor cgroup cap and host total, by the honest minimum."""

    return _memory_budget_bytes(
        cgroup_cap=_ancestor_memory_cap_bytes(), mem_total=_mem_total_bytes()
    )


def _expected_memory_refusal(example_name: str, budget: int | None) -> bool:
    """Whether this runner is provably below example 08's fixed memory contract.

    An unreadable budget is not a small budget: with no signal the example
    runs, because a refusal the harness cannot predict cannot be required.
    """

    return (
        example_name == FIXED_MEMORY_EXAMPLE
        and budget is not None
        and budget < FIXED_MEMORY_BYTES
    )


def _known_memory_warning(line: str) -> bool:
    """One of the four lines that share a memory opening without answering it.

    Whole, with the numbers judged the way the producers derive them.
    A ceiling warning whose ``using`` number isn't the ceiling it just
    named, or whose ceiling isn't tighter than the request, isn't a
    line one run could write, so it counts as the second answer it is
    rather than passing on its outline.
    """

    for pattern in _MEMORY_CEILING_WARNINGS:
        matched = pattern.match(line)
        if matched is not None:
            requested, ceiling, using = (
                _decimal(group) for group in matched.groups())
            return (requested is not None and ceiling is not None
                    and requested > ceiling == using)
    matched = _MEMORY_OUTER_CEILING.match(line)
    if matched is not None:
        value = _decimal(matched.group(1))
        return value is not None and value > 0
    matched = _MEMORY_DID_NOT_BIND.match(line)
    if matched is not None:
        requested, outer = (_decimal(group) for group in matched.groups())
        return requested is not None and outer is not None and outer < requested
    return False


def _is_memory_answer(line: str, *, warnings: bool = True) -> bool:
    # The exceptions are stderr's alone, because that's where both
    # engines print them. A warning-shaped line on stdout came from
    # somewhere else, so its opening counts like any other answer.
    return (line.startswith(_MEMORY_ANSWER_OPENINGS)
            and not (warnings and _known_memory_warning(line)))


def _is_width_answer(line: str) -> bool:
    # Nothing else either engine prints opens this way. The CPU
    # warnings name ``--cores`` or ``requested/default --max-cpus``,
    # so the width opening needs no exceptions at all.
    return line.startswith(_WIDTH_ANSWER_OPENING)


def _is_documented_memory_refusal(
    returncode: int, stderr: str, *, budget: int, stdout: str = ""
) -> bool:
    """Whether output is example 08's pre-spawn hard-cap refusal at ``budget``.

    The footprint in the message must be the example's full 16 GiB hard cap:
    a smaller number would mean admission had been weakened to fit. The
    budget the engine names may be smaller than the harness's ``--max-mem``
    when an inherited delegated ceiling is tighter still, but never larger.
    The engine's step-start marker must be absent, so a failure after spawn
    cannot masquerade as the documented refusal.

    The line itself is the evidence, on the stream both engines put it
    on, and everything the producers fix gets judged. Both engines
    write the source and the named budget from the numbers one run
    actually had (``_select_max_steps`` and
    ``select_max_steps_with_budget``), so a plain ``--max-mem`` source
    is the budget this harness passed and an ``effective`` source is
    the named budget itself; a source naming eight gibibytes beside a
    named ten isn't a line either engine could write. Exactly one
    budget answer may stand on stderr and none on stdout, and the
    split is on newlines alone, because ``splitlines()`` also breaks
    on a vertical tab or U+2028 that the engine never prints. Counting
    reads the producer opening and excepts the known warnings whole,
    because a shape that required the source whole let a line cut
    inside it, or naming its budget in another spelling, stand beside
    a valid refusal; the one line that survives then has to be the
    producers' line whole.
    """

    if returncode != 2 or "[build.dagrun]" in stdout + stderr:
        return False
    if any(_is_memory_answer(line, warnings=False)
           for line in stdout.split("\n")):
        return False
    answers = [line for line in stderr.split("\n")
               if _is_memory_answer(line)]
    if len(answers) != 1:
        return False
    matched = _MEMORY_REFUSAL.match(answers[0])
    if matched is None:
        return False
    footprint = _decimal(matched.group(3))
    named = _decimal(matched.group(4))
    if footprint != FIXED_MEMORY_BYTES or named is None:
        return False
    # The named budget is the judgement: below the hard cap, so the
    # step couldn't have been admitted, and no larger than this
    # runner's. A tighter inherited ceiling names a smaller one.
    if named >= FIXED_MEMORY_BYTES or named > budget:
        return False
    if matched.group(1) is not None:
        return _decimal(matched.group(1)) == budget
    return _decimal(matched.group(2)) == named


def _is_documented_width_refusal(
    returncode: int, stdout: str, stderr: str, *, validation_jobs: int
) -> bool:
    """Whether output is example 05's pre-spawn fixed-width refusal.

    The same judgement as the memory refusal, for the same reason: the
    engine's own line on stderr, at the budget this harness passed,
    with the guest's own marker absent from both streams. Each engine
    writes one fixed sentence after the detail, so that sentence is
    the only tail the line may carry -- ``; ran anyway`` used to count
    -- beside the truncated line the graph contract's fakes have
    always written. Exactly one width answer, counted by its opening
    so a line cut anywhere after it or naming its budget in words
    still counts, may stand on stderr and none on stdout, split on
    newlines alone.
    """

    if returncode != 2 or "[build] make -j8 build" in stdout + stderr:
        return False
    if any(_is_width_answer(line) for line in stdout.split("\n")):
        return False
    answers = [line for line in stderr.split("\n")
               if _is_width_answer(line)]
    if len(answers) != 1:
        return False
    opening = (
        f"dagrun: run: --max-cpus {validation_jobs} cannot lower guest "
        "parallelism for step(s) that offer no width channel: "
        f"build.app (preferred_inner_jobs={FIXED_WIDTH_JOBS})"
    )
    return answers[0] in (opening, opening + _WIDTH_TAIL)


def _examples() -> list[Path]:
    """Every shipped example the loader reads, JSON first as always.

    The loader takes ``.yaml`` and ``.yml`` as YAML in any case and
    everything else as JSON, so a ``.yml`` or an uppercase example was
    shipped, documented, and never validated. Directories below
    ``examples/`` hold fragments rather than examples, so only the
    files directly inside it count. A name that matches and isn't a
    regular file fails by name instead of reaching the engine, where a
    FIFO would hang the gate and a directory would read as one
    example's failure rather than the tree being wrong. A symlink to a
    regular file is an example like any other. Everything else
    directly inside the directory is judged too, because the loader's
    rule is wider than three extensions: ``09-new.txt``, a name with
    no extension and ``13-e.JSON `` all load as JSON, so a file that's
    neither an example spelling nor a named non-example fails by name
    rather than shipping documented and unrun.
    """

    root = REPO_ROOT / "examples"
    try:
        entries = list(root.iterdir())
    except OSError as exc:
        raise RuntimeError(
            f"cannot read examples/: {exc.strerror or exc}"
        ) from exc
    json_names: list[Path] = []
    yaml_names: list[Path] = []
    for path in sorted(entries, key=lambda entry: entry.name):
        lowered = path.name.lower()
        if lowered.endswith(".json"):
            json_names.append(path)
        elif lowered.endswith((".yaml", ".yml")):
            yaml_names.append(path)
        elif path.name in _NON_EXAMPLES:
            continue
        else:
            try:
                info = path.stat()
            except OSError as exc:
                raise RuntimeError(
                    f"examples/{path.name} cannot be judged: "
                    f"{exc.strerror or exc}"
                ) from exc
            if stat.S_ISDIR(info.st_mode):
                continue  # fragments, as below
            raise RuntimeError(
                f"examples/{path.name} is neither an example spelling "
                "(.json, .yaml or .yml, in any case) nor a named "
                "non-example, and the loader would read it as JSON, so "
                "the gate can't leave it unrun in silence"
            )
    paths = sorted(json_names, key=lambda path: path.name)
    paths.extend(sorted(yaml_names, key=lambda path: path.name))
    for path in paths:
        try:
            info = path.stat()
        except OSError as exc:
            raise RuntimeError(
                f"examples/{path.name} cannot be judged: {exc.strerror or exc}"
            ) from exc
        if not stat.S_ISREG(info.st_mode):
            raise RuntimeError(
                f"examples/{path.name} is not a regular file, so it isn't "
                "an example either engine can run"
            )
    if not paths:
        raise RuntimeError(
            "no examples/*.json, examples/*.yaml or examples/*.yml files "
            "were found"
        )
    return paths


def _engine(name: str) -> tuple[list[str], dict[str, str]]:
    environment = os.environ.copy()
    # This is a harness control, not input to the nested dagrun or its example guests.
    environment.pop(VALIDATION_JOBS_ENV, None)
    if name == "python":
        python_path = str(REPO_ROOT / "py")
        inherited = environment.get("PYTHONPATH")
        environment["PYTHONPATH"] = (
            os.pathsep.join((python_path, inherited)) if inherited else python_path
        )
        return [sys.executable, "-m", "dagrun"], environment
    return [str(REPO_ROOT / "rs/bin/dagrun")], environment


def _ended(returncode: int) -> tuple[int | None, int | None, str]:
    """An engine's ending as a code or a signal, never a negative code."""

    if returncode < 0:
        return None, -returncode, f"the engine was killed by signal {-returncode}"
    return returncode, None, f"the engine exited {returncode}"


def _profile_smoke(
    command: list[str], environment: dict[str, str], *, validation_jobs: int
) -> int:
    """Exercise the real profile table and default store for one engine.

    Every way this can fail is a RuntimeError naming it, because the
    caller times it as one case. Bad bytes in the engine's output, a
    store that isn't readable, and an engine that can't start all used
    to escape as tracebacks, which left the attempted examples untimed.
    """

    try:
        with tempfile.TemporaryDirectory(prefix="dagrun-example-profile-") as raw:
            return _profile_smoke_in(Path(raw), command, environment,
                                     validation_jobs=validation_jobs)
    except OSError as exc:
        raise RuntimeError(
            f"profile smoke couldn't use its temporary directory: "
            f"{exc.strerror or exc}"
        ) from exc


def _profile_smoke_in(
    root: Path,
    command: list[str],
    environment: dict[str, str],
    *,
    validation_jobs: int,
) -> int:
    dag = root / "profile-smoke.json"
    try:
        dag.write_text(
            json.dumps(
                {
                    "mem_cap_factor": 1.0,
                    "mem_cap_floor_bytes": 0,
                    "steps": [
                        {
                            "group": "profile",
                            "job": "smoke",
                            "cmd": "true",
                            "hint": {"rss_baseline_bytes": 1048576},
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
    except OSError as exc:
        raise RuntimeError(
            f"profile smoke couldn't write its graph: {exc.strerror or exc}"
        ) from exc
    profile_environment = environment.copy()
    profile_environment.pop("DAGRUN_PROFILE_DIR", None)
    try:
        completed = subprocess.run(
            [
                *command,
                "run",
                "--dag",
                str(dag),
                "--max-cpus",
                str(validation_jobs),
                "--allow-cgroup-failure",
                "--profile",
                "--no-profile-feedback",
            ],
            cwd=root,
            env=profile_environment,
            capture_output=True,
            check=False,
        )
    except OSError as exc:
        raise RuntimeError(
            f"profile smoke cannot start the engine: {exc.strerror or exc}"
        ) from exc
    # A decoding that can't fail, over the bytes the engine wrote:
    # what it printed is the diagnostic, so a byte that isn't UTF-8
    # mustn't replace it and neither may a newline translation.
    stdout = _captured(completed.stdout).decode("utf-8", "surrogateescape")
    stderr = _captured(completed.stderr).decode("utf-8", "surrogateescape")
    code, signalled, ended = _ended(completed.returncode)
    if completed.returncode != 0:
        raise _ProfileFailure(
            f"profile smoke failed with exit {completed.returncode} "
            f"({ended}):\n{stdout}\n{stderr}"
            if completed.returncode > 0
            else f"profile smoke failed because {ended}:\n{stdout}\n{stderr}",
            engine_exit_code=code, engine_signal=signalled,
        )

    def store_failure(message: str) -> _ProfileFailure:
        # The engine exited 0 and its store didn't hold up, so the
        # row says both rather than leaving the code null.
        return _ProfileFailure(message, engine_exit_code=0,
                               engine_signal=None)
    if "per-step profile:" not in stdout or "profile.smoke" not in stdout:
        raise store_failure("--profile output omitted its table or real step row")
    try:
        stores = sorted((root / ".dagrun" / "profiles").glob("step_profiles_*.csv"))
    except OSError as exc:
        raise store_failure(
            f"default profile store cannot be read: {exc.strerror or exc}"
        ) from exc
    if len(stores) != 1:
        raise store_failure(f"default profile store has {len(stores)} step CSVs, expected one")
    try:
        with stores[0].open(newline="", encoding="utf-8") as handle:
            reader = csv.DictReader(handle)
            fields = reader.fieldnames
            rows = list(reader)
    except (OSError, UnicodeError, csv.Error) as exc:
        raise store_failure(
            f"default profile store cannot be judged: {exc}"
        ) from exc
    # DictReader lets a repeated column shadow the earlier one and parks
    # extra cells under None, so the row below could name the right step
    # through a column the producer never wrote.
    if (
        not fields
        or len(set(fields)) != len(fields)
        or not all(fields)
        or "step" not in fields
        or any(None in row or None in row.values() for row in rows)
    ):
        raise store_failure(
            "default profile store isn't one row of the columns it names"
        )
    if len(rows) != 1 or rows[0].get("step") != "profile.smoke":
        raise store_failure("default profile store omitted the successful profile.smoke row")
    return 0

@dataclass(frozen=True)
class _TimingRun:
    """One run's timing record, under a token chosen before the emit.

    The shared writer names a record for the runner, the gate, the
    process and a counter, and none of that identifies this run. A
    retained directory can already hold that exact name through pid
    reuse, and a second ``main()`` in one process finds the first
    invocation's record still sitting there. Judging a retry by the
    names on disk therefore broke in both directions: a signal while
    the before-snapshot was being taken let an old record stand in for
    cases that never reached disk, with the verifier calling the
    directory clean, and a signal after the rename overwrote the old
    record and made the retry write a duplicate. A token doesn't have
    either problem. The shared writer still writes the record, into a
    staging directory this run owns, and the rename lands it on the
    one name the token gives it. Each emit writes it fresh from the
    cases this run holds now, because a finish pass can go round again
    with more outcomes than an earlier pass had, and a staged name is
    never evidence about what the record should say.
    """

    directory: Path
    token: str
    gate: str
    nested: bool
    cases: list[case_timings.CaseRecord]
    inventory: list[str]

    @property
    def target(self) -> Path:
        return self.directory / f"examples-{self.token}.json"

    @property
    def staging(self) -> Path:
        return self.directory / f".examples-{self.token}.staging"


def _discard_staging(run: _TimingRun) -> None:
    """The staging directory, gone whether the record landed or not."""
    try:
        staged = list(run.staging.iterdir())
    except OSError:
        staged = []
    for path in staged:
        try:
            path.unlink()
        except OSError:
            pass
    try:
        run.staging.rmdir()
    except OSError:
        pass


def _emit_timings(run: _TimingRun) -> str | None:
    """The timing record a caller asked for, or why it didn't land.

    Landing it is safe to repeat, which is what the retry needs, and
    every repeat writes the record fresh. Whatever sits in staging is
    never read: reusing it by name landed a foreign or partial file
    without an error, and worse, it landed the previous finish pass's
    cases when a signal sent that pass round again with the
    interrupted case appended, so stderr named a case the record
    didn't hold. The writer returns the path it just wrote -- its
    counter moves, and a staged file on that name is replaced rather
    than read -- the rename puts that record on the token's name
    whatever was there, cleanup discards the leftovers, and no other
    run's name is ever touched. A lost record still fails the run,
    with the results reaching the caller beside the reason.
    """

    try:
        run.staging.mkdir(parents=True, exist_ok=True)
        record = case_timings.write_records(
            run.staging, runner="examples", gate=run.gate,
            inventory=run.inventory, cases=run.cases, nested=run.nested)
        os.replace(record, run.target)
    except OSError as exc:
        _discard_staging(run)
        return f"the timing record couldn't be written: {exc.strerror or exc}"
    _discard_staging(run)
    return None


def _timing_landed(run: _TimingRun) -> bool:
    """Whether this run's own record is on the token's name.

    The name says whose it should be and the contents confirm it, so
    a record that isn't this run's can't satisfy it however it got
    there. This is only what the finish path asks once its retry has
    taken a signal too, when emitting again isn't on offer.
    """

    try:
        value: object = json.loads(run.target.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError):
        return False
    return isinstance(value, dict) and (
        value.get("schema") == case_timings.SCHEMA
        and value.get("runner") == "examples"
        and value.get("gate") == run.gate
        and value.get("nested") is run.nested
        and value.get("inventory") == run.inventory
        and value.get("cases") == [
            {"case_id": case.case_id, "outcome": case.outcome,
             "duration_s": case.duration_s}
            for case in run.cases
        ]
    )


def _setup_failure(
    message: str, exit_code: int, *, as_json: bool, engine: str
) -> int:
    # Stages, because an interrupt here may arrive while the document
    # is being built, while it's being written, or in the note after
    # it. A write that began never earns a second one. An interrupt
    # also keeps its exit when the document can't be written: the help
    # promises 130 wherever it arrives, the stderr note still lands,
    # and a full stdout used to rename it to 2 in JSON mode alone.
    # Ordinary failures to that stream stay at 2, since output that
    # can't be written owns that case.
    stage = "build"
    attempts = 0
    shown = ""
    text: str | None = None
    landed = True
    while True:
        try:
            if stage == "build":
                attempts += 1
                shown = _shown(message)
                text = (
                    _document_text(
                        {"schema": "dagrun-examples-check-error/v1",
                         "message": shown, "exit_code": exit_code},
                        shown=True)
                    if as_json else None
                )
                stage = "write"
            elif stage == "write":
                landed = text is None or _stdout(text, "the error document")
                stage = "note"
            else:
                _stderr(f"examples[{engine}]: {shown}\n" if engine
                        else f"examples: {shown}\n")
                return exit_code if landed or exit_code == 130 else 2
        except KeyboardInterrupt:
            exit_code = 130
            if stage != "build" or attempts >= 2:
                return 130


def _interrupted_before_run(argv: list[str] | None) -> int:
    """130 for a signal in the prologue, where nothing has run yet.

    The shape still comes from the line the caller gave, so a JSON
    caller gets the error document and a text caller gets the note.
    Only the exact ``--json`` counts here, though, because the parser
    hasn't finished: a prologue signal under ``--jso`` answers in
    text where a signal in the budgets, with the line parsed, gets
    the document. No output of this run's has been attempted,
    whatever an earlier invocation in the same process left standing.
    """

    global _STDOUT_ATTEMPTED
    _STDOUT_ATTEMPTED = False
    words = list(argv) if argv is not None else list(sys.argv[1:])
    return _setup_failure(
        "interrupted, so there's no verdict", 130,
        as_json=_json_in_argv(words), engine="")


def main(argv: list[str] | None = None) -> int:
    """The whole run under a guard, its own prologue included.

    ``_run`` holds what a run knows, and it registers its own
    interrupt answer in ``guard`` once there's state for that answer
    to read. Before that there's state to build and three nested
    functions to define, and a signal on any of those lines used to
    escape as a traceback, so this guard covers them: nothing has run
    there, and the answer is the same 130 a signal in the budgets
    gets. After it, the registered answer is what runs, which matters
    beyond the prologue because a ``try:`` line isn't inside its own
    guard -- a signal on the profile smoke's, or the engine call's,
    leaves ``_run`` altogether, and only this guard can still time
    the cases that were attempted. Module import stays outside any
    guard ``main`` can offer, and the guard has two edges outside its
    own exception table: its opening line, where nothing has run,
    and the return after ``_run`` finishes, where the work is done
    and reported. A signal landing exactly on either escapes, as a
    second signal during the reporting itself can. Those are
    residuals worth stating rather than reasons to leave the
    prologue out.
    """

    try:
        guard: list[Callable[[], int]] = []
        return _run(argv, guard)
    except KeyboardInterrupt:
        registered: list[Callable[[], int]] = locals().get("guard") or []
        if registered:
            return registered[0]()
        return _interrupted_before_run(argv)


def _run(argv: list[str] | None, guard: list[Callable[[], int]]) -> int:
    global _STDOUT_ATTEMPTED
    _STDOUT_ATTEMPTED = False
    words = list(sys.argv[1:]) if argv is None else list(argv)
    # One guard around the whole run, holding what it knows in these
    # names. The signal can land on any line -- a heading blocked on a
    # full pipe, the memory-budget read, the timing emit, the
    # bookkeeping between one case and the next -- so the attempted
    # cases are one list the timing record and the document both read.
    # A case's clock starts before the case is named, and it's named
    # before its heading rather than after its engine call returns, so
    # a signal between those lines times the near-zero it was instead
    # of the host's uptime or the previous case's start.
    as_json = _json_in_argv(words)
    engine = ""
    validation_jobs = 0
    memory_budget: int | None = None
    examples: list[Path] = []
    inventory: list[str] = []
    gate = "top-level"
    outcomes: list[_Outcome] = []
    current: str | None = None
    started_at = 0.0
    # The timing token and the report's own state belong to the run
    # rather than to one finish call, because a signal can send the
    # finish path round again through the outer guard. The second
    # pass writes a fresh record for the cases it holds then, lands
    # it on the same name, and doesn't write a report the first one
    # already attempted.
    timing_token = uuid.uuid4().hex
    report_allowed = True
    report_attempted = False

    def setup_failure(message: str, exit_code: int = 1) -> int:
        return _setup_failure(
            message, exit_code, as_json=as_json, engine=engine)

    def active_case() -> str | None:
        # A case that's already in the outcomes isn't the current one
        # any more, however a signal found the name standing there, so
        # the note doesn't blame a case that passed.
        return current if current is not None and all(
            outcome.case != current for outcome in outcomes) else None

    def record_interrupted() -> str | None:
        active = active_case()
        if active is not None:
            outcomes.append(_Outcome(
                active, "interrupted", time.monotonic() - started_at,
                message="interrupted, so there's no verdict"))
        return active

    def note_interrupted(active: str | None) -> None:
        try:
            _stderr(f"examples[{engine}]: "
                    f"{_shown(active) + ' ' if active else ''}"
                    "interrupted, so there's no verdict\n")
        except KeyboardInterrupt:
            pass

    def finish(exit_code: int, *, report: bool = True) -> int:
        """Time what was attempted, then report it, wherever a signal lands.

        Each stage knows how to answer its own interrupt, and the
        handler accounts for the active case first. An output-gone
        finish starts with only the recorded cases, because the
        heading that couldn't be written never ran its example, so a
        signal inside that finish used to leave the named case untimed
        at 130; now the handler appends it the way ``interrupted()``
        does and goes round again from the timing stage, which is safe
        once at most because the case is recorded from then on, and a
        first heading fetches the timing directory it hadn't needed
        yet. The timing record's token is chosen before the emit
        begins, so there's no snapshot for a signal to land in and
        nothing to judge by name: the emit itself gets one retry,
        writing the record fresh on the same name, and only a signal
        in the retry too leaves the finish path asking whether this
        run's own record is there. A record that still can't land is
        named as a ``timing_error`` in a 130 document rather than
        disappearing. Building the report retries once at 130. A write
        that was attempted doesn't retry at all, because it may
        already have landed, in part or whole, and the record isn't
        rewritten behind a document like that either. An interrupt
        keeps 130 when the document can't be written, where an
        ordinary failure to a full stdout stays at 2.
        """

        nonlocal report_allowed, report_attempted
        report_allowed = report_allowed and report
        directory = case_timings.requested_directory() if outcomes else None

        def timing_run() -> _TimingRun | None:
            # A failed run inventories only what was attempted (see
            # packages), and the record names a case the way the
            # document does, raw byte in a name included. Rebuilt
            # rather than held, because an interrupt in the finish
            # path can add the active case to what was attempted.
            return _TimingRun(
                directory, timing_token, gate, case_timings.is_nested(),
                [case_timings.CaseRecord(
                    "examples", gate, _shown(outcome.case),
                    {"pass": "pass", "expected_refusal": "skip"}.get(
                        outcome.status, "fail"),
                    outcome.elapsed_s)
                 for outcome in outcomes],
                [_shown(outcome.case) for outcome in outcomes],
            ) if directory is not None and outcomes else None

        timing = timing_run()
        stage = "timing"
        attempts = 0
        timing_error: str | None = None
        text: str | None = None
        what = "the check document"
        while True:
            try:
                if stage == "timing":
                    attempts += 1
                    if timing is not None:
                        timing_error = _emit_timings(timing)
                    stage = "note"
                elif stage == "note":
                    attempts = 0
                    if timing_error is not None:
                        if exit_code == 0:
                            exit_code = 1
                        _stderr(f"examples[{engine}]: "
                                f"{_shown(timing_error)}\n")
                    stage = "build"
                elif stage == "build":
                    attempts += 1
                    if not report_allowed or report_attempted:
                        text = None
                    elif as_json:
                        what = "the check document"
                        text = _document_text({
                            "schema": "dagrun-examples-check/v1",
                            "ok": exit_code == 0,
                            "exit_code": exit_code,
                            "engine": engine,
                            "validation_jobs": validation_jobs,
                            "memory_budget_bytes": memory_budget,
                            "inventory": inventory,
                            "results": [
                                {"case": outcome.case,
                                 "status": outcome.status,
                                 "elapsed_s": round(outcome.elapsed_s, 3),
                                 "engine_exit_code": outcome.engine_exit_code,
                                 "signal": outcome.signal,
                                 "message": outcome.message}
                                for outcome in outcomes
                            ],
                            "not_run": inventory[len(outcomes):],
                            "timing_error": timing_error,
                        })
                    elif exit_code == 0:
                        what = "the check report"
                        text = f"examples[{engine}]: {len(examples)} validated\n"
                    stage = "write"
                else:
                    if text is None:
                        return exit_code
                    report_attempted = True
                    if _stdout(text, what):
                        return exit_code
                    if as_json:
                        _stderr("check_dagrun_examples: the check itself "
                                "finished; only its document didn't land\n")
                    return 130 if exit_code == 130 else 2
            except KeyboardInterrupt:
                exit_code = 130
                if stage == "write" and report_attempted:
                    return 130
                active = record_interrupted()
                if active is not None:
                    note_interrupted(active)
                    if directory is None:
                        directory = case_timings.requested_directory()
                    timing = timing_run()
                    stage = "timing"
                    attempts = 0
                    timing_error = None
                    text = None
                elif stage == "write":
                    return 130
                elif stage == "timing":
                    if attempts >= 2:
                        landed = timing is None or _timing_landed(timing)
                        if timing is not None:
                            _discard_staging(timing)
                        timing_error = None if landed else timing_error or (
                            "the timing record couldn't be "
                            "written: interrupted")
                        stage = "note"
                elif stage == "note":
                    stage = "build"
                elif attempts >= 2:
                    return 130

    def interrupted() -> int:
        if active_case() is not None or outcomes:
            note_interrupted(record_interrupted())
            return finish(130)
        if _STDOUT_ATTEMPTED:
            # The help or a parser error's document was already being
            # written, so this run doesn't add a second one.
            return 130
        return setup_failure("interrupted, so there's no verdict", 130)

    guard.append(interrupted)
    try:
        parser = _Parser(
            prog="check_dagrun_examples.py",
            description=(
                "Run every shipped DAG example under one dagrun\n"
                "implementation, then exercise its real profile table and\n"
                "default store. Two examples state a fixed resource\n"
                "contract -- example 05 fixes its guest width at eight jobs\n"
                "and example 08 models a clean build under a 16 GiB hard\n"
                "memory cap -- so a runner below either one doesn't skip it\n"
                "or shrink it: the example runs, and the engine's documented\n"
                "pre-spawn refusal is required instead. The run stops at the\n"
                "first case that doesn't pass."
            ),
            epilog=(
                "The text keeps the shape the gate log reads, with the\n"
                "engine's output live where the engine put it. --json prints\n"
                "one dagrun-examples-check/v1 document -- the budgets, the\n"
                "inventory, every result and the cases that didn't run --\n"
                "and sends the engine's output to stderr. An expected\n"
                "refusal is the exception to that liveness in either shape:\n"
                "the harness captures it because it has to judge it, so a\n"
                "refusal it accepts is reported as its result rather than\n"
                "speaking live, and one it doesn't accept replays exactly\n"
                "as the engine wrote it. A failure before there's a verdict\n"
                "answers one dagrun-examples-check-error/v1 document carrying\n"
                "the same words stderr got. Exit 0 means every example and\n"
                "the profile smoke passed, expected refusals included; Exit 1\n"
                "means the check failed, with the engine's own code or signal\n"
                "named rather than passed through; exit 2 is a bad command\n"
                "line or output that can't be written, the help included, and\n"
                "a stdout that isn't writable is exit 2 before anything\n"
                "runs. An interrupt exits 130 wherever it arrived, even\n"
                "when its document can't be written, with the cases\n"
                "already attempted timed.\n\n"
                "Environment: AGENT_UTILS_VALIDATION_JOBS is the nested CPU\n"
                "budget the outer gate delivers (default: this process's\n"
                "affinity and quota, at most 8), and\n"
                "AGENT_UTILS_CASE_TIMING_DIR asks for one per-case timing\n"
                "record, which a failed run still writes for the cases it\n"
                "attempted. There's no adv and no -C, because one check over\n"
                "the tree this script lives in needs neither.\n\n"
                "Examples:\n"
                "  check_dagrun_examples.py --engine python\n"
                "  check_dagrun_examples.py --engine rust --json\n"
            ),
            formatter_class=argparse.RawDescriptionHelpFormatter,
        )
        parser.words = words
        parser.add_argument(
            "--engine", required=True, action=_Once, choices=("python", "rust"),
            help="the implementation to validate: python runs py/ through "
                 "this interpreter, rust runs rs/bin/dagrun",
        )
        parser.add_argument(
            "--json", action="store_true",
            help="print one dagrun-examples-check/v1 document, with the "
                 "engine's ordinary output on stderr and an expected "
                 "refusal captured so it can be judged, and answer a "
                 "failure before there's a verdict with one "
                 "dagrun-examples-check-error/v1 document",
        )
        arguments = parser.parse_args(words)
        as_json = bool(arguments.json)
        engine = str(arguments.engine)
        unavailable = _stdout_unavailable()
        if unavailable is not None:
            _stderr("check_dagrun_examples: cannot write "
                    f"{'the check document' if as_json else 'the check report'} "
                    f"to stdout: {_failure_detail(unavailable)}\n")
            return 2
        try:
            effective = _effective_validation_jobs()
        except Exception as exc:  # the runner's budget couldn't be judged
            return setup_failure(f"the runner's CPU budget cannot be judged: {exc}")
        if effective < 1:
            return setup_failure(
                f"effective CPU budget must be positive, got {effective}")
        try:
            validation_jobs = _validation_jobs(effective_jobs=effective)
        except ValueError as error:
            parser.error(str(error), as_json=as_json)
        command, environment = _engine(engine)
        if not command or not command[0]:
            return setup_failure("the engine command is empty, so nothing can run")
        memory_budget = _effective_memory_budget_bytes()
        try:
            examples = _examples()
        except RuntimeError as exc:
            return setup_failure(str(exc))
        gate = case_timings.current_gate()
        inventory = [str(path.relative_to(REPO_ROOT)) for path in examples]
        inventory.append("profile-smoke")

        def progress(text: str) -> None:
            if as_json:
                _stderr(text)
            elif not _stdout(text, "the check report"):
                raise _OutputGone

        for path in examples:
            started_at = time.monotonic()
            current = str(path.relative_to(REPO_ROOT))
            relative = current
            progress(f"examples[{engine}]: {_shown(relative)}\n")
            expected_width_refusal = (
                path.name == FIXED_WIDTH_EXAMPLE
                and validation_jobs < FIXED_WIDTH_JOBS
            )
            expected_memory_refusal = _expected_memory_refusal(
                path.name, memory_budget)
            expected_refusal = expected_width_refusal or expected_memory_refusal
            argv_engine = [
                *command,
                "run",
                "--dag",
                str(path),
                "--allow-cgroup-failure",
                "--no-profile",
                "--max-cpus",
                str(validation_jobs),
                *(
                    ["--max-mem", str(memory_budget)]
                    if expected_memory_refusal and memory_budget is not None
                    else []
                ),
            ]
            try:
                if expected_refusal:
                    # Bytes, not text: text mode's universal newlines
                    # would eat the carriage returns before the replay
                    # or the refusal judgement ever saw them.
                    completed = subprocess.run(
                        argv_engine, cwd=REPO_ROOT, env=environment,
                        capture_output=True, check=False)
                elif as_json:
                    try:
                        os.fstat(2)
                        engine_stdout: int = 2
                    except OSError:
                        engine_stdout = subprocess.DEVNULL
                    completed = subprocess.run(
                        argv_engine, cwd=REPO_ROOT, env=environment,
                        stdout=engine_stdout, capture_output=False,
                        check=False)
                else:
                    completed = subprocess.run(
                        argv_engine, cwd=REPO_ROOT, env=environment,
                        capture_output=False, check=False)
            except OSError as exc:
                message = f"cannot start the engine: {exc.strerror or exc}"
                outcomes.append(_Outcome(
                    relative, "fail", time.monotonic() - started_at,
                    message=message))
                _stderr(f"examples[{engine}]: {_shown(relative)} {message}\n")
                return finish(1)
            elapsed = time.monotonic() - started_at
            code, signalled, ended = _ended(completed.returncode)
            if expected_refusal:
                stdout_bytes = _captured(completed.stdout)
                stderr_bytes = _captured(completed.stderr)
                stdout = stdout_bytes.decode("utf-8", "surrogateescape")
                stderr = stderr_bytes.decode("utf-8", "surrogateescape")
                if expected_width_refusal and _is_documented_width_refusal(
                        completed.returncode, stdout, stderr,
                        validation_jobs=validation_jobs):
                    message = (f"correctly refused at {validation_jobs} CPU(s) "
                               f"(fixed width {FIXED_WIDTH_JOBS})")
                elif (expected_memory_refusal and memory_budget is not None
                      and _is_documented_memory_refusal(
                          completed.returncode, stderr,
                          budget=memory_budget, stdout=stdout)):
                    message = (f"correctly refused at {memory_budget} byte(s) "
                               f"(fixed memory {FIXED_MEMORY_BYTES})")
                else:
                    message = ""
                if message:
                    outcomes.append(_Outcome(
                        relative, "expected_refusal", elapsed,
                        engine_exit_code=code, signal=signalled,
                        message=message))
                    progress(f"examples[{engine}]: {_shown(relative)} {message}\n")
                    continue
                expected = (
                    f"documented fixed-width refusal at {validation_jobs} CPU(s)"
                    if expected_width_refusal
                    else f"documented fixed-memory refusal at {memory_budget} byte(s)"
                )
                message = f"expected {expected}, and {ended}"
                outcomes.append(_Outcome(
                    relative, "fail", elapsed, engine_exit_code=code,
                    signal=signalled, message=message))
                if as_json:
                    _stderr_bytes(stdout_bytes)
                elif stdout_bytes and _write_bytes(1, stdout_bytes) is not None:
                    _stderr("check_dagrun_examples: cannot write the "
                            "engine's output to stdout\n")
                    raise _OutputGone
                _stderr_bytes(stderr_bytes)
                _stderr(f"examples[{engine}]: {message}\n")
                return finish(1)
            if completed.returncode != 0:
                outcomes.append(_Outcome(
                    relative, "fail", elapsed, engine_exit_code=code,
                    signal=signalled, message=ended))
                _stderr(f"examples[{engine}]: {_shown(relative)} failed "
                        f"because {ended}\n")
                return finish(1)
            outcomes.append(_Outcome(relative, "pass", elapsed,
                                     engine_exit_code=0))
        started_at = time.monotonic()
        current = "profile-smoke"
        try:
            smoke_code = _profile_smoke(command, environment,
                                        validation_jobs=validation_jobs)
        except RuntimeError as exc:
            outcomes.append(_Outcome(
                "profile-smoke", "fail", time.monotonic() - started_at,
                engine_exit_code=(exc.engine_exit_code
                                  if isinstance(exc, _ProfileFailure) else None),
                signal=(exc.engine_signal
                        if isinstance(exc, _ProfileFailure) else None),
                message=str(exc)))
            _stderr(f"examples[{engine}]: {_shown(str(exc))}\n")
            return finish(1)
        outcomes.append(_Outcome(
            "profile-smoke", "pass", time.monotonic() - started_at,
            engine_exit_code=smoke_code if isinstance(smoke_code, int) else None))
        return finish(0)
    except _OutputGone:
        # The caller isn't there. The cases already recorded still get
        # their timing record, and nothing else is spent finding out again.
        return finish(2, report=False)
    except KeyboardInterrupt:
        return interrupted()


if __name__ == "__main__":
    raise SystemExit(main())
