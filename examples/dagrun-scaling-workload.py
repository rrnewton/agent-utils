#!/usr/bin/env python3
"""Deterministic CPU/memory workload shapes for dagrun scaling sweeps.

This is intentionally dependency-free.  Every mode accepts ``--jobs`` so the DAG can use the
ordinary generic jobs-flag channel today and a typed command adapter later without changing the
benchmark itself.
"""

from __future__ import annotations

import json
import multiprocessing
import os
import re
import sys
from collections.abc import Sequence
from dataclasses import dataclass
from multiprocessing.context import BaseContext
from types import ModuleType

try:
    import fcntl as _fcntl_module
except ImportError:  # the workload still runs where fork doesn't exist either
    _fcntl_module = None  # type: ignore[assignment]
fcntl: ModuleType | None = _fcntl_module

KINDS = ("parallel", "four-core", "sequential")
DEFAULT_WORK = 30_000_000
DEFAULT_MEMORY_PER_WORKER_MIB = 1
# Worker processes, not a width dagrun delivers: a sweep's widths come
# from the CPU topology it detected, and this bound sits well past any
# topology while keeping a mistyped width from building an argument
# list and a pool nobody asked the host for.
MAX_JOBS = 4096
_VALUE_OPTIONS = ("--kind", "--jobs", "--work", "--memory-per-worker-mib")


def _burn(arguments: tuple[int, int, int]) -> int:
    iterations, seed, memory_bytes = arguments
    # Touch every page so the requested memory contributes to the measured cgroup high-water mark.
    memory = bytearray(memory_bytes)
    for offset in range(0, len(memory), 4096):
        memory[offset] = (offset // 4096 + seed) & 0xFF
    value = (seed + 1) & 0xFFFFFFFFFFFFFFFF
    for index in range(iterations):
        value ^= (index + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
        value = (value * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
        value ^= value >> 31
    return value ^ sum(memory[::4096])


def _split(total: int, workers: int) -> list[int]:
    quotient, remainder = divmod(total, workers)
    return [quotient + (1 if index < remainder else 0) for index in range(workers)]


def _run_workers(workers: int, total_work: int, memory_per_worker: int) -> int:
    arguments = [
        (iterations, index, memory_per_worker)
        for index, iterations in enumerate(_split(total_work, workers))
    ]
    if workers == 1:
        return _burn(arguments[0])
    # Fork avoids importing this module once per worker and keeps the fixture useful at large
    # widths.  Linux is dagrun's boxed execution platform; fall back to the default context where
    # fork is unavailable so the example remains runnable elsewhere.
    context: BaseContext
    try:
        context = multiprocessing.get_context("fork")
    except ValueError:
        context = multiprocessing.get_context()
    with context.Pool(processes=workers) as pool:
        return sum(pool.map(_burn, arguments)) & 0xFFFFFFFFFFFFFFFF


def _validate(kind: str, jobs: int, work: int, memory_per_worker_mib: int) -> None:
    if kind not in KINDS:
        raise ValueError(f"unknown workload kind {kind!r}")
    for name, value in (
        ("--jobs", jobs),
        ("--work", work),
        ("--memory-per-worker-mib", memory_per_worker_mib),
    ):
        if type(value) is not int:
            raise ValueError(f"{name} must be a plain integer")
    if jobs < 1:
        raise ValueError("--jobs must be positive")
    if jobs > MAX_JOBS:
        raise ValueError(f"--jobs may be at most {MAX_JOBS}")
    if work < 0:
        raise ValueError("--work may not be negative")
    if memory_per_worker_mib < 0:
        raise ValueError("--memory-per-worker-mib may not be negative")


def _execute(kind: str, jobs: int, work: int, memory_per_worker_mib: int) -> tuple[int, int]:
    """The active worker count and checksum, once the shape is judged.

    Nothing clamps here. Negative work used to split as no work at all
    while the report went on naming the negative value, so a bad
    ``DAGRUN_SYNTH_WORK`` recorded an instant pass in a sweep, and
    negative memory quietly became none.
    """
    _validate(kind, jobs, work, memory_per_worker_mib)
    memory_bytes = memory_per_worker_mib * 1024 * 1024
    if kind == "parallel":
        active_workers = jobs
        checksum = _run_workers(active_workers, work, memory_bytes)
    elif kind == "four-core":
        active_workers = min(jobs, 4)
        checksum = _run_workers(active_workers, work, memory_bytes)
    else:
        # The useful work is serial. Wider requests add competing useless work, making CPU work
        # and memory rise without shortening the critical serial section.
        active_workers = 1
        checksum = _run_workers(1, work, memory_bytes)
        if jobs > 1:
            checksum ^= _run_workers(jobs - 1, work * (jobs - 1) // jobs, memory_bytes)
    return active_workers, checksum


def run(kind: str, jobs: int, work: int, memory_per_worker_mib: int) -> int:
    active_workers, checksum = _execute(kind, jobs, work, memory_per_worker_mib)
    print(
        f"kind={kind} requested_jobs={jobs} active_workers={active_workers} "
        f"work={work} checksum={checksum:016x} pid={os.getpid()}"
    )
    return 0


_HELP = """usage: dagrun-scaling-workload.py --kind KIND --jobs N [--work N]
                                  [--memory-per-worker-mib N] [--json]
       dagrun-scaling-workload.py --help

Run one deterministic workload shape for a dagrun scaling sweep and
print what it did. Example 07 runs all three kinds through dagrun's
generic jobs-flag channel, appending --jobs itself, while --work
comes from $DAGRUN_SYNTH_WORK there.

  --kind KIND   parallel divides the work over every requested
                worker, four-core over at most four of them, and
                sequential runs the useful work serially and then
                adds competing work a wider request can't use
  --jobs N      the requested width, from 1 to 4096
  --work N      the total iterations, none or more (default 30000000)
  --memory-per-worker-mib N
                memory each worker touches page by page, so the
                request reaches the measured high-water mark
                (default 1; 0 touches none)
  --json        answer with one dagrun-scaling-workload/v1 document
                instead of the text line

Numbers are plain decimal digits, with leading zeros fine, and
nothing clamps: negative work or memory refuses rather than running
none of it and reporting what was asked for, because a sweep would
record that instant pass as a measurement. The text line is
kind= requested_jobs= active_workers= work= checksum= pid=, exactly
as it has always been, and the checksum depends only on the shape,
never on the host or the timing. --json carries the same facts with
the memory request beside them, and a refusal or a failure answers
with one error document when an exact --json stands as a flag.

Exit codes: 0 when the workload ran, 1 when the host couldn't run
it (memory the workers couldn't have, or a pool that wouldn't
start), 2 for a command line this workload doesn't take or an
answer it couldn't write, and 130 for an interrupt.

Examples:
  python3 examples/dagrun-scaling-workload.py --kind parallel --jobs 4
  python3 examples/dagrun-scaling-workload.py --kind sequential --jobs 8 --work 1000000 --json
"""


class _UsageError(ValueError):
    pass


@dataclass(frozen=True)
class _Options:
    kind: str
    jobs: int
    work: int
    memory_per_worker_mib: int
    as_json: bool


def _shown(word: str) -> str:
    text = repr(word)
    return text if len(text) <= 120 else text[:117] + "..."


def _wants_json(words: Sequence[str]) -> bool:
    """Whether an exact --json stands as a flag, not as somebody's value."""
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--json":
            return True
        name = word.partition("=")[0]
        index += 2 if name in _VALUE_OPTIONS and "=" not in word else 1
    return False


def _decimal(name: str, raw: str) -> int:
    if re.fullmatch(r"-[0-9]+", raw):
        raise _UsageError(
            f"{name} must be positive" if name == "--jobs" else f"{name} may not be negative"
        )
    if re.fullmatch(r"[0-9]+", raw) is None:
        raise _UsageError(f"{name} must be plain decimal digits, not {_shown(raw)}")
    try:
        # Leading zeros aren't digits of the value, so a long run of
        # them is still the small number it spells.
        return int(raw.lstrip("0") or "0")
    except ValueError as error:
        raise _UsageError(f"{name} has too many digits") from error


def _parse(words: Sequence[str]) -> _Options:
    """The whole line, judged before any worker starts."""
    values: dict[str, str] = {}
    as_json = False
    index = 0
    while index < len(words):
        word = words[index]
        if word in ("-h", "--help"):
            raise _UsageError("help takes no other arguments")
        if word == "--json":
            if as_json:
                raise _UsageError("--json was given more than once")
            as_json = True
            index += 1
            continue
        name, separator, value = word.partition("=")
        if name == "--json":
            raise _UsageError("--json takes no value")
        if name not in _VALUE_OPTIONS:
            raise _UsageError(f"this workload doesn't take {_shown(word)}")
        if name in values:
            raise _UsageError(f"{name} was given more than once")
        if separator:
            index += 1
        elif index + 1 < len(words):
            value = words[index + 1]
            index += 2
        else:
            raise _UsageError(f"{name} needs a value")
        values[name] = value
    missing = [name for name in ("--kind", "--jobs") if name not in values]
    if missing:
        raise _UsageError(f"the workload needs {' and '.join(missing)}")
    kind = values["--kind"]
    if kind not in KINDS:
        raise _UsageError(
            f"--kind must be one of {', '.join(KINDS)}, not {_shown(kind)}"
        )
    options = _Options(
        kind=kind,
        jobs=_decimal("--jobs", values["--jobs"]),
        work=_decimal("--work", values.get("--work", str(DEFAULT_WORK))),
        memory_per_worker_mib=_decimal(
            "--memory-per-worker-mib",
            values.get("--memory-per-worker-mib", str(DEFAULT_MEMORY_PER_WORKER_MIB)),
        ),
        as_json=as_json,
    )
    try:
        _validate(options.kind, options.jobs, options.work, options.memory_per_worker_mib)
    except ValueError as error:
        raise _UsageError(str(error)) from error
    return options


def _stderr(text: str) -> None:
    try:
        sys.stderr.write(text)
        sys.stderr.flush()
    except (OSError, ValueError):
        pass  # stderr is the only place left to report it, and it's gone too


def _stdout(text: str, what: str) -> bool:
    """The answer, checked: output that can't be written doesn't keep its exit."""
    try:
        sys.stdout.write(text)
        sys.stdout.flush()
    except (OSError, ValueError) as error:
        _stderr(f"dagrun-scaling-workload: cannot write {what} to stdout: {error}\n")
        return False
    return True


def _stdout_problem() -> OSError | None:
    """Why stdout couldn't take the answer, asked before the work runs.

    A benchmark shouldn't spend its whole run for a line nobody can
    read. The question is whether the descriptor's access mode is
    one of the two writable ones, since an O_PATH descriptor reads
    back as read-only while access mode 3 doesn't.
    """
    if fcntl is None:
        return None  # no descriptor flags to ask; the write itself will answer
    try:
        flags = fcntl.fcntl(1, fcntl.F_GETFL)
    except OSError as error:
        return error
    if flags & os.O_ACCMODE not in (os.O_WRONLY, os.O_RDWR):
        return OSError(9, "Bad file descriptor")
    return None


def _fail(message: str, code: int, as_json: bool) -> int:
    if as_json:
        document = {
            "schema": "dagrun-scaling-workload-error/v1",
            "message": message,
            "exit_code": code,
        }
        if not _stdout(json.dumps(document, sort_keys=True) + "\n", "the error document"):
            _stderr(f"dagrun-scaling-workload: {message}\n")
            return 2
    _stderr(f"dagrun-scaling-workload: {message}\n")
    return code


def _main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:] if argv is None else argv)
    if words in (["-h"], ["--help"]):
        return 0 if _stdout(_HELP, "the help") else 2
    try:
        options = _parse(words)
    except _UsageError as error:
        code = _fail(str(error), 2, _wants_json(words))
        _stderr("usage: dagrun-scaling-workload.py --kind KIND --jobs N [--work N] "
                "[--memory-per-worker-mib N] [--json] | --help\n")
        return code
    problem = _stdout_problem()
    if problem is not None:
        _stderr(f"dagrun-scaling-workload: cannot write the answer to stdout: {problem}\n")
        return 2
    try:
        active_workers, checksum = _execute(
            options.kind, options.jobs, options.work, options.memory_per_worker_mib
        )
    except (MemoryError, OSError, OverflowError, RuntimeError) as error:
        # Memory the workers couldn't have, or a pool that wouldn't
        # start. The sweep needs a failed step it can name, not a
        # traceback whose last line happens to be the reason.
        return _fail(f"the workload couldn't run: {error}", 1, options.as_json)
    if options.as_json:
        document = {
            "schema": "dagrun-scaling-workload/v1",
            "kind": options.kind,
            "requested_jobs": options.jobs,
            "active_workers": active_workers,
            "work": options.work,
            "memory_per_worker_mib": options.memory_per_worker_mib,
            "checksum": f"{checksum:016x}",
            "pid": os.getpid(),
        }
        return 0 if _stdout(json.dumps(document, sort_keys=True) + "\n",
                             "the workload result") else 2
    line = (
        f"kind={options.kind} requested_jobs={options.jobs} "
        f"active_workers={active_workers} work={options.work} "
        f"checksum={checksum:016x} pid={os.getpid()}\n"
    )
    return 0 if _stdout(line, "the workload result") else 2


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:] if argv is None else argv)
    try:
        return _main(words)
    except KeyboardInterrupt:
        # 130 wherever it arrived, the prologue included, and even when
        # the document itself can't be written.
        _fail("the workload was interrupted", 130, _wants_json(words))
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
