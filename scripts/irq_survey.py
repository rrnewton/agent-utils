#!/usr/bin/env python3
"""Re-derive the interrupt numbers the core allocator's ranking rule rests on.

``cgroup.pick_least_busy_free_cores`` ranks the cores this process may
run on by measured device-interrupt rate.  Its docstring quotes figures
from one host; this tool regenerates them anywhere, so the rule can be
checked rather than believed.  Run it before trusting those figures on
a new machine, and run it under the affinity the allocator will have:
``placement`` and ``drift`` rank only the allowed set the allocator
starts from, while ``distribution`` still describes the whole host
beside that set.  The survey carries no held set and no interrupt
budget, since those belong to a particular reservation, and a window
the allocator would degrade on -- an allowed core it can't measure --
refuses here instead of borrowing the fallback.

Three questions, kept separate because conflating them is how a
placement change gets credited with an improvement that is really
sampling noise:

``distribution``
    Is there a signal at all?  Reports device rows and
    architectural/IPI rows separately.  The allocator counts only
    device rows, and this is why: on the reference host the
    architectural rows spanned 49-4846/s across CPUs (a 3.6x spread,
    zero CPUs above 4x median) while device rows spanned 0.0-1100.6/s
    with 45.6% of CPUs at exactly zero.

``placement``
    Does IRQ awareness change the selection, and in the right
    direction?  Compares the shipped ranking against the previous
    idle-only ranking on IDENTICAL snapshots, so burstiness cannot
    contaminate the comparison.  The report also names the floor: a
    selection can include hot cores honestly when fewer than k allowed
    cores are cool, and that isn't the ranking failing.

``drift``
    How much does an independent window disagree?  This bounds what
    the signal can promise.  On the reference host the IRQ-aware
    selection still admitted 0.30 hot cores per k=16 draw on average,
    versus 1.30 for idle-only ranking and 1.74 for a uniform draw --
    better, but not a guarantee, because device interrupts are bursty.

A window whose population moved isn't a measurement.  Counters are
judged one by one rather than in totals, because a driver reloading a
low-count IRQ resets one row while busy rows gain thousands in the
same window, and the per-CPU total rises either way.  If a CPU or an
interrupt row appears or leaves between the two snapshots, a row
changes identity, any single counter moves backwards, or ``/proc/stat``
can't describe an allowed core at the same width, the survey says so
and exits 1 rather than reading the missing core as exactly zero --
the quietest core on the machine, and the one a ranking would hand
out first.  ``--json`` prints one ``irq-survey/v1`` document with
the windows behind the aggregates; the text says the same thing in a
few lines.  Nothing here writes anything but its report.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import stat as stat_module
import statistics
import sys
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn, TextIO, TypeAlias

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "py"))

from dagrun.cgroup import parse_device_irq_counts  # noqa: E402

PROG = "irq-survey"
_PROC_INTERRUPTS = Path("/proc/interrupts")
_PROC_STAT = Path("/proc/stat")
#: Host totals in /proc/interrupts, not per-CPU rows.  Their width can
#: happen to fit a small header, which is why they're named here rather
#: than told apart by counting fields.
_HOST_TOTALS = frozenset({"ERR", "MIS"})
_MAX_KERNEL_INT = 2**64 - 1
#: A refusal is bounded, so one very long word can't size the report.
_MAX_REFUSAL = 2000
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
_CPU_HEADER = re.compile(r"^CPU([0-9]+)$")
_CPU_ROW = re.compile(r"^cpu([0-9]+)$")

JsonValue: TypeAlias = (
    "str | int | float | bool | None | list[JsonValue] | dict[str, JsonValue]")



class _SurveyFailure(RuntimeError):
    """The host didn't offer a window the survey may report."""


@dataclass(frozen=True)
class _InterruptRow:
    """One row as the parser read it, counts by CPU rather than by place.

    The trailing fields are the row's identity beside its name: an IRQ
    number freed and reallocated, or a shared IRQ gaining an action,
    changes them while the name and a rising count look ordinary.
    """

    name: str
    numeric: bool
    counts: dict[int, int]
    trailing: tuple[str, ...]


@dataclass(frozen=True)
class _Interrupts:
    cpus: tuple[int, ...]
    device: dict[int, int]
    architectural: dict[int, int]
    rows: dict[str, _InterruptRow]
    host_totals: dict[str, int]

    @property
    def device_rows(self) -> frozenset[str]:
        return frozenset(
            key for key, row in self.rows.items() if row.numeric)

    @property
    def architectural_rows(self) -> frozenset[str]:
        return frozenset(
            key for key, row in self.rows.items() if not row.numeric)


@dataclass(frozen=True)
class _Sample:
    elapsed_seconds: float
    allowed: tuple[int, ...]
    device: dict[int, float]
    architectural: dict[int, float]
    idle: dict[int, float]
    device_rows: int
    architectural_rows: int


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling.

    Arguments that aren't UTF-8 arrive surrogateescaped, which no
    strict JSON caller can read back.  Literal text that already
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


def _quoted(text: str) -> str:
    """``text`` in quotes for a reason, its raw bytes still raw."""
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


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0.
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
    """Best effort: a stderr that can't be written doesn't move an exit
    the survey already earned, in either direction."""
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


def _emit(
    document: dict[str, JsonValue], what: str, *, already_shown: bool = False,
) -> bool:
    shown: JsonValue = document if already_shown else _shown_value(document)
    return _stdout(
        json.dumps(shown, sort_keys=True, allow_nan=False) + "\n", what)


def _refusal_text(message: str) -> str:
    shown = _shown(message)
    return shown if len(shown) <= _MAX_REFUSAL else shown[:_MAX_REFUSAL - 3] + "..."


def _error_document(message: str, exit_code: int) -> bool:
    """The error document for a message ``_refusal_text`` already showed.

    One pass, not two.  Showing it again on the way in treated the
    first pass's escapes as literal text naming an escape, so stderr
    got ``'\\udcff'`` and the document got ``'\\\\u005cudcff'`` for
    the same word.  The other fields are fixed strings and an integer,
    and a success document still takes its own pass in ``_emit``.
    """
    return _emit(
        {"schema": "irq-survey-error/v1", "message": message,
         "exit_code": exit_code},
        "the error document", already_shown=True)


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape.  A line the
    parser finished keeps an abbreviation instead.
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
        if _json_in_argv(self.words):
            _error_document(message, 2)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def _kernel_int(text: str) -> int | None:
    """An unsigned 64-bit kernel integer, or None for anything else.

    The kernel writes plain decimal, so a sign, an underscore or
    another script's digits are corruption rather than a counter.
    """
    if not text.isascii() or not text.isdigit():
        return None
    digits = text.lstrip("0") or "0"
    if len(digits) > 20:
        return None
    value = int(digits)
    return value if value <= _MAX_KERNEL_INT else None


def _cpu_id(digits: str, source: str) -> int:
    if len(digits.lstrip("0") or "0") > 10:
        raise _SurveyFailure(f"{source} names an implausible CPU {digits!r}")
    return int(digits)


def _parse_interrupts(text: str) -> _Interrupts:
    """One /proc/interrupts snapshot, judged whole or not at all.

    The device totals still come from the allocator's own parser, and
    the numeric rows read here have to sum to them, so the two can't
    drift apart quietly.  What's added here is the judgement a fallback
    parser rightly skips: a bad count, a duplicated CPU or row, or a row
    too short to describe the header fails by name instead of shrinking
    the measurement.  Every row keeps its counts by CPU and the fields
    trailing them, and ERR and MIS keep their totals, because a window
    can only be judged counter by counter from what the parser kept.
    """
    lines = [line for line in text.splitlines() if line.strip()]
    if not lines:
        raise _SurveyFailure("/proc/interrupts is empty")
    cpus: list[int] = []
    for word in lines[0].split():
        match = _CPU_HEADER.match(word)
        if match is None:
            raise _SurveyFailure(
                f"/proc/interrupts header names {_quoted(word)}, not a CPU")
        cpu = _cpu_id(match.group(1), "/proc/interrupts")
        if cpu in cpus:
            raise _SurveyFailure(f"/proc/interrupts header names CPU{cpu} twice")
        cpus.append(cpu)
    if not cpus:
        raise _SurveyFailure("/proc/interrupts header names no CPUs")
    rows: dict[str, _InterruptRow] = {}
    host_totals: dict[str, int] = {}
    for line in lines[1:]:
        colon = line.find(":")
        if colon <= 0:
            raise _SurveyFailure(
                f"/proc/interrupts carries a row with no name: {_quoted(line[:80])}")
        name = line[:colon].strip()
        fields = line[colon + 1:].split()
        if not name or any(char.isspace() for char in name):
            raise _SurveyFailure(
                f"/proc/interrupts carries a row named {_quoted(name)}")
        if not name.isascii():
            # The kernel writes ASCII names, and the allocator's
            # isdigit() accepts another script's digits where this
            # parser wouldn't, so one such row landed in both totals.
            # The Rust allocator is ASCII-only here too.
            raise _SurveyFailure(
                f"/proc/interrupts carries a row named {_quoted(name)}, "
                "which isn't ASCII")
        if name in _HOST_TOTALS:
            if name in host_totals:
                raise _SurveyFailure(
                    f"/proc/interrupts names row {_quoted(name)} twice")
            total = _kernel_int(fields[0]) if len(fields) == 1 else None
            if total is None:
                raise _SurveyFailure(
                    f"/proc/interrupts {_quoted(name)} total isn't one "
                    "kernel counter")
            host_totals[name] = total
            continue
        numeric = name.isdigit()
        identity = (name.lstrip("0") or "0") if numeric else name
        if identity in rows:
            raise _SurveyFailure(
                f"/proc/interrupts names row {_quoted(name)} twice")
        if len(fields) < len(cpus):
            raise _SurveyFailure(
                f"/proc/interrupts row {_quoted(name)} holds {len(fields)} "
                f"fields for {len(cpus)} CPUs")
        counts: dict[int, int] = {}
        for cpu, field in zip(cpus, fields[:len(cpus)], strict=True):
            count = _kernel_int(field)
            if count is None:
                raise _SurveyFailure(
                    f"/proc/interrupts row {_quoted(name)} carries a count "
                    "that isn't a kernel counter")
            counts[cpu] = count
        rows[identity] = _InterruptRow(
            name=name, numeric=numeric, counts=counts,
            trailing=tuple(fields[len(cpus):]))
    if not any(row.numeric for row in rows.values()):
        raise _SurveyFailure("/proc/interrupts names no device interrupt rows")
    device = parse_device_irq_counts(text)
    if set(device) != set(cpus):
        raise _SurveyFailure(
            "/proc/interrupts doesn't give the allocator a count for every CPU")
    # The cross-check, rather than two classifications staying in step
    # by hand: what the allocator summed as device rows has to be
    # exactly the numeric rows kept here, CPU by CPU.
    numeric_sum = dict.fromkeys(cpus, 0)
    architectural = dict.fromkeys(cpus, 0)
    for row in rows.values():
        target = numeric_sum if row.numeric else architectural
        for cpu, count in row.counts.items():
            target[cpu] += count
    if device != numeric_sum:
        raise _SurveyFailure(
            "/proc/interrupts device totals don't match the numeric rows "
            "the survey read")
    return _Interrupts(
        cpus=tuple(cpus), device=device,
        architectural=architectural
        if any(not row.numeric for row in rows.values()) else {},
        rows=rows, host_totals=host_totals)


def _parse_stat(text: str) -> dict[int, tuple[int, ...]]:
    """The full jiffy counter tuple per CPU, from /proc/stat.

    Five fields or more, for the kernels that write fewer than ten, but
    one width for every row in a snapshot.  Collapsing a row to its sums
    here is what let one field reset behind a rising neighbour, so the
    window judgement gets the fields themselves.
    """
    rows: dict[int, tuple[int, ...]] = {}
    width: int | None = None
    for line in text.splitlines():
        fields = line.split()
        if not fields:
            continue
        match = _CPU_ROW.match(fields[0])
        if match is None:
            continue
        cpu = _cpu_id(match.group(1), "/proc/stat")
        if cpu in rows:
            raise _SurveyFailure(f"/proc/stat names cpu{cpu} twice")
        counters: list[int] = []
        for field in fields[1:]:
            value = _kernel_int(field)
            if value is None:
                raise _SurveyFailure(
                    f"/proc/stat row cpu{cpu} isn't the kernel's "
                    "jiffy counters")
            counters.append(value)
        if len(counters) < 5 or (width is not None and len(counters) != width):
            raise _SurveyFailure(
                f"/proc/stat row cpu{cpu} isn't the kernel's jiffy counters")
        width = len(counters)
        rows[cpu] = tuple(counters)
    return rows


def _named(cpus: list[int]) -> str:
    shown = ", ".join(f"cpu{cpu}" for cpu in cpus[:8])
    return shown + (f" and {len(cpus) - 8} more" if len(cpus) > 8 else "")


def _rates(
    allowed: tuple[int, ...], before_irq: str, after_irq: str,
    before_stat: str | None, after_stat: str | None, elapsed: float,
) -> _Sample:
    """One window's rates, or a refusal naming what moved inside it."""
    if not math.isfinite(elapsed) or elapsed <= 0:
        raise _SurveyFailure("the sampling window didn't advance")
    before = _parse_interrupts(before_irq)
    after = _parse_interrupts(after_irq)
    if set(before.cpus) != set(after.cpus):
        raise _SurveyFailure(
            "the CPU set in /proc/interrupts changed during the window "
            f"({len(before.cpus)} CPUs, then {len(after.cpus)}); run it again")
    if set(before.rows) != set(after.rows) or any(
            (row.name, row.trailing)
            != (after.rows[key].name, after.rows[key].trailing)
            for key, row in before.rows.items()):
        raise _SurveyFailure(
            "the interrupt rows in /proc/interrupts changed during the "
            "window; run it again")
    if set(before.host_totals) != set(after.host_totals):
        raise _SurveyFailure(
            "the host totals in /proc/interrupts changed during the "
            "window; run it again")
    # Every counter on its own, because a total can't see a reset
    # another row covered.  A shared IRQ gaining an action already
    # refused above, on its trailing fields, which is the same rerun.
    for key, row in before.rows.items():
        for cpu in sorted(row.counts):
            if after.rows[key].counts[cpu] < row.counts[cpu]:
                raise _SurveyFailure(
                    f"the interrupt counter for row {_quoted(row.name)} "
                    f"on cpu{cpu} went backwards during the window; "
                    "run it again")
    for name, total in before.host_totals.items():
        if after.host_totals[name] < total:
            raise _SurveyFailure(
                f"the /proc/interrupts {_quoted(name)} total went "
                "backwards during the window; run it again")
    missing = sorted(set(allowed) - set(before.cpus))
    if missing:
        raise _SurveyFailure(
            f"/proc/interrupts doesn't describe allowed {_named(missing)}")

    def rates(
        first: dict[int, int], second: dict[int, int], what: str,
    ) -> dict[int, float]:
        # The rates still come from the totals, the device ones the
        # allocator's own, and this stays as a belt beside the per-row
        # judgement rather than as the judgement itself.
        reset = sorted(cpu for cpu in first if second[cpu] < first[cpu])
        if reset:
            raise _SurveyFailure(
                f"the {what} counter for {_named(reset)} went backwards "
                "during the window; run it again")
        return {cpu: (second[cpu] - first[cpu]) / elapsed
                for cpu in sorted(first)}

    idle: dict[int, float] = {}
    if before_stat is not None and after_stat is not None:
        first_stat = _parse_stat(before_stat)
        second_stat = _parse_stat(after_stat)
        absent = sorted(
            cpu for cpu in allowed
            if cpu not in first_stat or cpu not in second_stat)
        if absent:
            raise _SurveyFailure(
                f"/proc/stat doesn't describe allowed {_named(absent)} "
                "at both ends of the window; run it again")
        for cpu in allowed:
            first = first_stat[cpu]
            second = second_stat[cpu]
            # Field by field at one width, for the cores being ranked.
            # The sums can't see user resetting behind a rising system,
            # and a row growing five fields to ten would price jiffies
            # the first snapshot never held.
            idle_delta = (second[3] + second[4]) - (first[3] + first[4])
            total_delta = sum(second) - sum(first)
            if len(first) != len(second) or any(
                    later < earlier
                    for earlier, later in zip(first, second, strict=False)) \
                    or idle_delta < 0 or total_delta < 0 \
                    or idle_delta > total_delta:
                raise _SurveyFailure(
                    f"/proc/stat counters for cpu{cpu} didn't advance "
                    "consistently during the window; run it again")
            # The allocator's own convention for a window shorter than
            # a jiffy tick, kept so the comparison stays its ranking.
            idle[cpu] = idle_delta / total_delta if total_delta else 1.0
    return _Sample(
        elapsed_seconds=elapsed, allowed=allowed,
        device=rates(before.device, after.device, "device interrupt"),
        architectural=rates(
            before.architectural, after.architectural,
            "architectural interrupt"),
        idle=idle, device_rows=len(before.device_rows),
        architectural_rows=len(before.architectural_rows))


def _read_proc(path: Path) -> str:
    """One kernel file's text, read without blocking on it."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as exc:
        raise _SurveyFailure(f"cannot read {path}: {_os_error(exc)}") from exc
    try:
        if not stat_module.S_ISREG(os.fstat(descriptor).st_mode):
            raise _SurveyFailure(f"{path} is not a regular file")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 1 << 20):
            chunks.append(chunk)
    except OSError as exc:
        raise _SurveyFailure(f"cannot read {path}: {_os_error(exc)}") from exc
    finally:
        os.close(descriptor)
    try:
        return b"".join(chunks).decode("utf-8")
    except UnicodeDecodeError as exc:
        raise _SurveyFailure(f"{path} isn't UTF-8 text") from exc


def _allowed_cpus() -> tuple[int, ...]:
    try:
        allowed = sorted(os.sched_getaffinity(0))
    except (AttributeError, OSError) as exc:
        raise _SurveyFailure(
            "this host doesn't name the CPUs the allocator may pick") from exc
    if not allowed:
        raise _SurveyFailure("this process may not run on any CPU")
    return tuple(allowed)


def _wait_until(deadline: float) -> None:
    """Sleep to ``deadline`` in pieces Python will sleep.

    A finite window isn't necessarily a sleepable one: 1e308 seconds
    raises OverflowError in one go, which would be a refusal arriving
    as a crash after the first snapshot.
    """
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(remaining, 3600.0))


def _sample(window: float, *, need_idle: bool) -> _Sample:
    """One window, snapshotted in the allocator's own order.

    The allocator reads /proc/stat before /proc/interrupts at both
    ends and lets one sleep serve both signals, so doing the same here
    is what makes the comparison its ranking rather than a lookalike.
    The rates divide by the elapsed time measured across the sleep,
    and the report names that beside the window somebody asked for.
    """
    allowed = _allowed_cpus()
    before_stat = _read_proc(_PROC_STAT) if need_idle else None
    before_irq = _read_proc(_PROC_INTERRUPTS)
    started = time.monotonic()
    _wait_until(started + window)
    after_stat = _read_proc(_PROC_STAT) if need_idle else None
    after_irq = _read_proc(_PROC_INTERRUPTS)
    return _rates(
        allowed, before_irq, after_irq, before_stat, after_stat,
        time.monotonic() - started)


@dataclass(frozen=True)
class _Summary:
    n: int
    minimum: float
    median: float
    p90: float
    p99: float
    maximum: float
    zero: int
    above_4x_median: int | None

    def document(self) -> dict[str, JsonValue]:
        return {
            "n": self.n, "min": self.minimum, "median": self.median,
            "p90": self.p90, "p99": self.p99, "max": self.maximum,
            "zero": self.zero, "above_4x_median": self.above_4x_median}


def _summary(values: list[float]) -> _Summary:
    ordered = sorted(values)

    def pct(fraction: float) -> float:
        # Nearest rank, so the 90th percentile of ten values is the
        # ninth rather than the maximum wearing another name.
        return ordered[max(0, math.ceil(fraction * len(ordered)) - 1)]

    median = statistics.median(ordered)
    return _Summary(
        n=len(ordered), minimum=ordered[0], median=median,
        p90=pct(0.90), p99=pct(0.99), maximum=ordered[-1],
        zero=sum(1 for value in ordered if value == 0),
        # A median of zero has no 4x line.  Answering zero there read
        # as "nothing stands out" on exactly the hosts where most CPUs
        # are quiet and a few carry everything.
        above_4x_median=(
            sum(1 for value in ordered if value > 4 * median)
            if median > 0 else None))


def _summary_text(label: str, rates: dict[int, float]) -> str:
    if not rates:
        return f"{label}: no architectural rows"
    summary = _summary(list(rates.values()))
    above = summary.above_4x_median
    return (
        f"{label}: n={summary.n} min={summary.minimum:.1f} "
        f"median={summary.median:.1f} p90={summary.p90:.1f} "
        f"p99={summary.p99:.1f} max={summary.maximum:.1f} "
        f"zero={summary.zero} >4x-median="
        f"{'n/a' if above is None else above}")


def _rank_aware(
    cores: list[int], dev: dict[int, float], idle: dict[int, float],
) -> list[int]:
    """The allocator's ranking: rate, then idle, then the id.

    A core with no interrupt rate stands last, the way the allocator
    puts it.  The survey's own windows refuse a missing rate before
    they get here, so this keeps the ranking honest rather than
    papering over a window that shouldn't have been reported.
    """
    return sorted(
        cores, key=lambda c: (c not in dev, dev.get(c, 0.0), -idle[c], c))


def _rank_idle_only(cores: list[int], idle: dict[int, float]) -> list[int]:
    return sorted(cores, key=lambda c: (-idle[c], c))


def _seconds(value: float) -> str:
    return f"{value:g}s"


def _k_text(requested: int, effective: int) -> str:
    return (f"k={effective}" if effective == requested
            else f"k={effective} (requested {requested})")


def _same_allowed(samples: list[_Sample]) -> tuple[int, ...]:
    allowed = samples[0].allowed
    if any(sample.allowed != allowed for sample in samples[1:]):
        raise _SurveyFailure(
            "the allowed CPU set changed between windows, so the "
            "aggregate would mix two populations; run it again")
    return allowed


def _ints(values: list[int]) -> list[JsonValue]:
    return list(values)


def _distribution(window: float) -> tuple[dict[str, JsonValue], str]:
    sample = _sample(window, need_idle=False)
    hottest = sorted(
        sample.device.items(), key=lambda item: (-item[1], item[0]))[:8]
    document: dict[str, JsonValue] = {
        "schema": "irq-survey/v1", "command": "distribution",
        "host": os.uname().nodename, "window_seconds": window,
        "elapsed_seconds": sample.elapsed_seconds,
        "cpu_count": len(sample.device),
        "allowed_cpus": _ints(list(sample.allowed)),
        "device": {
            "rows": sample.device_rows,
            "summary": _summary(list(sample.device.values())).document(),
            "rates_per_second": {
                str(cpu): rate for cpu, rate in sample.device.items()},
        },
        "architectural": {
            "rows": sample.architectural_rows,
            "summary": (_summary(list(sample.architectural.values())).document()
                        if sample.architectural else None),
            "rates_per_second": {
                str(cpu): rate
                for cpu, rate in sample.architectural.items()},
        },
        "hottest": [
            {"cpu": cpu, "device_irq_per_second": rate}
            for cpu, rate in hottest],
    }
    text = "\n".join([
        f"{PROG}: host={os.uname().nodename} cpus={len(sample.device)} "
        f"allowed={len(sample.allowed)} window={_seconds(window)} "
        f"elapsed={_seconds(sample.elapsed_seconds)}",
        _summary_text("device IRQ /s     ", sample.device),
        _summary_text("architectural /s  ", sample.architectural),
        "hottest: " + ", ".join(
            f"cpu{cpu}={rate:.1f}/s" for cpu, rate in hottest),
        "The allocator counts device rows only; architectural rows track "
        "how busy the CPU already is, which /proc/stat sampling already "
        "measures.  Placement and drift rank the allowed set alone.",
    ]) + "\n"
    return document, text


def _placement(
    window: float, trials: int, hot_at: float,
) -> tuple[dict[str, JsonValue], str]:
    samples = [_sample(window, need_idle=True) for _ in range(trials)]
    allowed = _same_allowed(samples)
    cores = list(allowed)
    requested_ks = [1, 4, 16, 32]
    windows: list[JsonValue] = []
    rows: dict[int, dict[str, int]] = {
        k: {"differs": 0, "aware": 0, "idle": 0, "unavoidable": 0}
        for k in requested_ks}
    for sample in samples:
        hot = sorted(cpu for cpu in cores if sample.device[cpu] > hot_at)
        aware_order = _rank_aware(cores, sample.device, sample.idle)
        idle_order = _rank_idle_only(cores, sample.idle)
        selections: dict[str, JsonValue] = {}
        for requested in requested_ks:
            effective = min(requested, len(cores))
            aware = aware_order[:effective]
            idle_only = idle_order[:effective]
            rows[requested]["differs"] += set(aware) != set(idle_only)
            rows[requested]["aware"] += len(set(aware) & set(hot))
            rows[requested]["idle"] += len(set(idle_only) & set(hot))
            rows[requested]["unavoidable"] += max(
                0, effective - (len(cores) - len(hot)))
            selections[str(requested)] = {
                "irq_aware": _ints(aware), "idle_only": _ints(idle_only)}
        windows.append({
            "elapsed_seconds": sample.elapsed_seconds, "hot_cpus": _ints(hot),
            "selections": selections})
    results: list[JsonValue] = []
    lines = [
        f"{PROG}: same-window comparison, allowed={len(cores)} "
        f"trials={trials} window={_seconds(window)} hot>{hot_at:g}/s"]
    for requested in requested_ks:
        effective = min(requested, len(cores))
        row = rows[requested]
        results.append({
            "requested_k": requested, "effective_k": effective,
            "selection_differs": row["differs"], "trials": trials,
            "hot_selected": {
                "irq_aware": row["aware"], "idle_only": row["idle"]},
            "hot_unavoidable": row["unavoidable"]})
        lines.append(
            f"  {_k_text(requested, effective):<18} selection differs "
            f"{row['differs']}/{trials} | hot selected: "
            f"IRQ-aware={row['aware']} idle-only={row['idle']} "
            f"unavoidable={row['unavoidable']}")
    lines.append(
        "A zero difference at every k would mean the change is "
        "invisible on these windows.  A hot IRQ-aware selection isn't "
        "by itself a defect: unavoidable counts the hot cores no "
        "ranking of this allowed set could have left out.")
    document: dict[str, JsonValue] = {
        "schema": "irq-survey/v1", "command": "placement",
        "host": os.uname().nodename, "window_seconds": window,
        "trials": trials, "hot_threshold_per_second": hot_at,
        "allowed_cpus": _ints(cores), "results": results, "windows": windows,
    }
    return document, "\n".join(lines) + "\n"


def _drift(
    window: float, trials: int, hot_at: float, requested_k: int,
) -> tuple[dict[str, JsonValue], str]:
    pairs = [(_sample(window, need_idle=True), _sample(window, need_idle=True))
             for _ in range(trials)]
    allowed = _same_allowed([sample for pair in pairs for sample in pair])
    cores = list(allowed)
    effective = min(requested_k, len(cores))
    aware_leaks: list[int] = []
    idle_leaks: list[int] = []
    hot_per_trial: list[list[int]] = []
    windows: list[JsonValue] = []
    for first, second in pairs:
        # Only the cores the first window could pick from count as hot
        # in the second, or the uniform expectation prices a draw from
        # a population nobody was offered.
        hot = sorted(cpu for cpu in cores if second.device[cpu] > hot_at)
        aware = _rank_aware(cores, first.device, first.idle)[:effective]
        idle_only = _rank_idle_only(cores, first.idle)[:effective]
        aware_leaks.append(len(set(aware) & set(hot)))
        idle_leaks.append(len(set(idle_only) & set(hot)))
        hot_per_trial.append(hot)
        windows.append({
            "elapsed_seconds": [
                first.elapsed_seconds, second.elapsed_seconds],
            "hot_cpus": _ints(hot),
            "selections": {"irq_aware": _ints(aware), "idle_only": _ints(idle_only)},
            "leaked_hot_cores": {
                "irq_aware": aware_leaks[-1], "idle_only": idle_leaks[-1]}})
    expected = statistics.fmean(
        effective * len(hot) / len(cores) for hot in hot_per_trial)
    document: dict[str, JsonValue] = {
        "schema": "irq-survey/v1", "command": "drift",
        "host": os.uname().nodename, "window_seconds": window,
        "trials": trials, "hot_threshold_per_second": hot_at,
        "requested_k": requested_k, "effective_k": effective,
        "allowed_cpus": _ints(cores),
        "leaked_hot_cores": {
            "irq_aware": {
                "per_trial": _ints(aware_leaks),
                "mean": statistics.fmean(aware_leaks),
                "max": max(aware_leaks)},
            "idle_only": {
                "per_trial": _ints(idle_leaks),
                "mean": statistics.fmean(idle_leaks),
                "max": max(idle_leaks)}},
        "hot_cpus_per_trial": [_ints(hot) for hot in hot_per_trial],
        "uniform_draw_expectation": expected, "windows": windows,
    }
    text = "\n".join([
        f"{PROG}: cross-window drift, {_k_text(requested_k, effective)} "
        f"allowed={len(cores)} trials={trials} window={_seconds(window)} "
        f"hot>{hot_at:g}/s",
        f"  IRQ-aware leaked hot cores: "
        f"mean={statistics.fmean(aware_leaks):.2f} max={max(aware_leaks)}",
        f"  idle-only leaked hot cores: "
        f"mean={statistics.fmean(idle_leaks):.2f} max={max(idle_leaks)}",
        f"  uniform-draw expectation:   {expected:.2f}",
        "A nonzero IRQ-aware mean is burstiness, not a defect: it bounds "
        "what a single sample can promise about the next interval.",
    ]) + "\n"
    return document, text


def _window_arg(value: str) -> float:
    try:
        window = float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"--window takes a number of seconds, got {_quoted(value)}") from None
    if not math.isfinite(window) or window <= 0:
        raise argparse.ArgumentTypeError(
            f"--window must be a positive finite number of seconds, "
            f"got {_quoted(value)}")
    return window


def _hot_arg(value: str) -> float:
    try:
        hot = float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"--hot takes interrupts per second, got {_quoted(value)}") from None
    if not math.isfinite(hot) or hot < 0:
        raise argparse.ArgumentTypeError(
            f"--hot must be a finite rate of zero or more, got {_quoted(value)}")
    return hot


def _positive_int(flag: str) -> Callable[[str], int]:
    def judge(value: str) -> int:
        try:
            number = int(value)
        except ValueError:
            raise argparse.ArgumentTypeError(
                f"{flag} takes a whole number, got {_quoted(value)}") from None
        if number < 1:
            raise argparse.ArgumentTypeError(
                f"{flag} must be at least 1, got {_quoted(value)}")
        return number

    return judge


_EXITS = (
    "Exit 0 means the windows held still and the report was written.  "
    "Exit 1 means this host didn't offer a window the survey may report "
    "-- a CPU or a row moved, a single counter went backwards, or "
    "/proc couldn't describe an "
    "allowed core -- and no aggregate is printed.  A bad command line "
    "and an unwritable stdout are exit 2, and an interrupt is 130.  "
    "With --json, a failure answers one irq-survey-error/v1 document "
    "carrying the same words stderr got; only the exact flag before -- "
    "earns that document for a line the parser refuses itself.")


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog=PROG,
        description="Re-derive the per-CPU interrupt numbers the core "
                    "allocator's ranking rests on, from /proc/interrupts "
                    "and /proc/stat.  It only measures, and it writes "
                    "nothing but its report.  Run it under the affinity "
                    "the allocator will have: placement and drift rank "
                    "only the CPUs this process may run on, the set the "
                    "allocator starts from before held cores and any "
                    "interrupt budget, while distribution describes "
                    "the whole host beside that allowed set.",
        epilog=_EXITS + "\n\nExamples:\n"
               "  python3 scripts/irq_survey.py distribution\n"
               "  python3 scripts/irq_survey.py placement --trials 10\n"
               "  python3 scripts/irq_survey.py --json drift --k 16\n",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    parser.add_argument(
        "--json", action="store_true",
        help="print one irq-survey/v1 document with the windows behind "
             "the aggregates, instead of the text report")
    sub = parser.add_subparsers(
        dest="command", required=True, parser_class=_Parser)

    def common(
        child: argparse.ArgumentParser, window: float, examples: str,
    ) -> None:
        child.words = words  # type: ignore[attr-defined]
        child.epilog = _EXITS + "\n\nExamples:\n" + examples
        child.add_argument(
            "--window", type=_window_arg, default=window, metavar="SECONDS",
            help=f"seconds to sample each window, a positive finite "
                 f"number (default {window:g}); rates divide by the "
                 f"elapsed time actually measured")
        child.add_argument(
            "--json", action="store_true", default=argparse.SUPPRESS,
            help="print one irq-survey/v1 document instead of the text")

    dist = sub.add_parser(
        "distribution", help="is there an interrupt signal on this host?",
        description="Device and architectural interrupt rates for every "
                    "CPU the host names, beside the allowed set the "
                    "allocator may pick from.  A median of zero has no "
                    "4x line, and the report says n/a rather than zero.",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    common(dist, 5.0,
           "  python3 scripts/irq_survey.py distribution\n"
           "  python3 scripts/irq_survey.py distribution --window 1 --json\n")

    place = sub.add_parser(
        "placement", help="does IRQ awareness change the selection?",
        description="The shipped ranking against idle-only ranking on "
                    "identical snapshots of the allowed set alone, for "
                    "k of 1, 4, 16 and 32 clamped to that set the way "
                    "the allocator clamps.  Unavoidable counts the hot "
                    "cores no ranking could have left out.",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    common(place, 0.3,
           "  python3 scripts/irq_survey.py placement\n"
           "  python3 scripts/irq_survey.py placement --trials 20 --hot 50\n")
    place.add_argument(
        "--trials", type=_positive_int("--trials"), default=10,
        help="independent windows to compare, at least 1 (default 10)")
    place.add_argument(
        "--hot", type=_hot_arg, default=10.0, metavar="RATE",
        help="device interrupts per second above which an allowed core "
             "counts as hot (default 10)")

    drift = sub.add_parser(
        "drift", help="how much does an independent window disagree?",
        description="Pick from the allowed set on one window, then count "
                    "how many of those cores are hot in the next.  Only "
                    "the cores the first window could pick from count "
                    "in the uniform-draw expectation.",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    common(drift, 0.3,
           "  python3 scripts/irq_survey.py drift\n"
           "  python3 scripts/irq_survey.py drift --k 4 --trials 20 --json\n")
    drift.add_argument(
        "--trials", type=_positive_int("--trials"), default=10,
        help="pairs of windows to compare, at least 1 (default 10)")
    drift.add_argument(
        "--hot", type=_hot_arg, default=10.0, metavar="RATE",
        help="device interrupts per second above which an allowed core "
             "counts as hot (default 10)")
    drift.add_argument(
        "--k", type=_positive_int("--k"), default=16,
        help="cores to pick, at least 1 and clamped to the allowed set "
             "the way the allocator clamps (default 16)")

    args = parser.parse_args(words)
    as_json = bool(args.json)

    def failed(message: str, exit_code: int) -> int:
        full = _refusal_text(f"{PROG}: {message}")
        _stderr(f"{full}\n")
        if as_json and not _error_document(full, exit_code):
            return 2
        return exit_code

    try:
        if args.command == "distribution":
            document, text = _distribution(float(args.window))
        elif args.command == "placement":
            document, text = _placement(
                float(args.window), int(args.trials), float(args.hot))
        else:
            document, text = _drift(
                float(args.window), int(args.trials), float(args.hot),
                int(args.k))
    except KeyboardInterrupt:
        return failed("interrupted, so there's no measurement", 130)
    except _SurveyFailure as exc:
        return failed(str(exc), 1)
    if as_json:
        return 0 if _emit(document, "the survey document") else 2
    return 0 if _stdout(text, "the survey report") else 2


if __name__ == "__main__":
    raise SystemExit(main())
