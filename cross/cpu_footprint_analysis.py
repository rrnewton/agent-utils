#!/usr/bin/env python3
"""Analyze timestamped CPU-footprint JSONL emitted by :mod:`cpu_footprint_guest`.

CPU identity and CPU capacity are deliberately separate in this module.  An unpinned two-worker
run may use CPUs A/B in one bucket and C/D in the next; the four-CPU union is useful provenance,
but it is not four-way simultaneous execution.  Concurrency limits are evaluated from half-open
step/worker lifetimes (a zero-length lifetime is live at its instant), while cgroup ``cpu.max`` is
evaluated as a long-window bandwidth limit with an explicit CFS-period boundary allowance.

Failed evidence fails.  A step or worker error, ``ok: false``, workers that were declared and
never observed, a sample for a worker that never started, and a bandwidth series that couldn't
be checked all reach the verdict, because the cross differential imports these functions and
judges ``ok`` alone: anything this module quietly drops is a green gate nobody measured.  Strict
record shapes are judged where a file is read, since the guest writes exactly one shape per
event, while in-memory callers keep the looser records their fixtures have always carried.
"""

from __future__ import annotations

from bisect import bisect_left, insort
from collections import defaultdict
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import select
import signal
import stat
import sys


Event = dict[str, object]

#: The guest emits each record with one ``write(2)`` of at most 16 KiB,
#: newline included (``cpu_footprint_guest._MAX_RECORD_BYTES``).  That
#: guarantee is the line bound here: a longer line wasn't written by the
#: guest, and reading it whole would let a swapped-in file size this
#: checker's memory.  The whole-log bound is generous beside a real
#: differential log (kilobytes of samples) and stops a log from doing
#: the same thing one record at a time.
MAX_RECORD_BYTES = 16 * 1024
MAX_LOG_BYTES = 64 * 1024 * 1024
_MAX_NS = 2**63 - 1
_MAX_PID = 2**31 - 1
_KNOWN_EVENTS = frozenset(
    {
        "barrier_ready",
        "barrier_release",
        "cgroup_config",
        "cgroup_cpu_stat",
        "cgroup_unavailable",
        "step_end",
        "step_error",
        "step_start",
        "worker_end",
        "worker_error",
        "worker_sample",
        "worker_start",
    }
)


@dataclass(frozen=True, order=True)
class WorkerIdentity:
    step: str
    worker: int
    pid: int

    def label(self) -> str:
        return f"{self.step}/w{self.worker}/p{self.pid}"


@dataclass(frozen=True)
class Interval:
    label: str
    start_ns: int
    end_ns: int

    def overlaps(self, start_ns: int, end_ns: int) -> bool:
        if self.end_ns <= self.start_ns:
            # A zero-length lifetime is the instant it names, here and
            # in _max_overlap.  Plain half-open arithmetic would put
            # that instant in a bucket while counting it as nobody
            # live, which is how a step passed --max-steps 0.
            return start_ns <= self.start_ns < end_ns
        return self.start_ns < end_ns and start_ns < self.end_ns

    def contains(self, timestamp_ns: int) -> bool:
        """Whether this lifetime is live at one instant.

        Half-open, with the zero-length instant as the one exception,
        exactly as the buckets and the overlap count have it.  A closed
        test here invented an ambiguous worker where a clean same-name
        rerun started at the instant its predecessor ended.
        """

        if self.end_ns <= self.start_ns:
            return timestamp_ns == self.start_ns
        return self.start_ns <= timestamp_ns < self.end_ns


@dataclass(frozen=True)
class BucketStats:
    start_ns: int
    end_ns: int
    live_steps: tuple[str, ...]
    live_workers: tuple[str, ...]
    sampled_cpus: tuple[int, ...]
    process_cpu_ns: int

    def to_object(self) -> dict[str, object]:
        return {
            "start_ns": self.start_ns,
            "end_ns": self.end_ns,
            "live_steps": list(self.live_steps),
            "live_workers": list(self.live_workers),
            "sampled_cpus": list(self.sampled_cpus),
            "process_cpu_ns": self.process_cpu_ns,
        }


@dataclass(frozen=True)
class FootprintStats:
    step_intervals: tuple[Interval, ...]
    worker_intervals: tuple[Interval, ...]
    max_live_steps: int
    max_live_workers: int
    sampled_cpu_union: tuple[int, ...]
    buckets: tuple[BucketStats, ...]
    issues: tuple[str, ...]

    def to_object(self) -> dict[str, object]:
        return {
            "step_intervals": [
                {"label": i.label, "start_ns": i.start_ns, "end_ns": i.end_ns}
                for i in self.step_intervals
            ],
            "worker_intervals": [
                {"label": i.label, "start_ns": i.start_ns, "end_ns": i.end_ns}
                for i in self.worker_intervals
            ],
            "max_live_steps": self.max_live_steps,
            "max_live_workers": self.max_live_workers,
            "sampled_cpu_union": list(self.sampled_cpu_union),
            "buckets": [bucket.to_object() for bucket in self.buckets],
            "issues": list(self.issues),
        }


@dataclass(frozen=True)
class LimitVerdict:
    ok: bool
    violations: tuple[str, ...]

    def to_object(self) -> dict[str, object]:
        return {"ok": self.ok, "violations": list(self.violations)}


@dataclass(frozen=True)
class BandwidthViolation:
    cgroup_path: str
    sampler_pid: int
    start_ns: int
    end_ns: int
    usage_delta_usec: int
    allowed_usec: int

    def to_object(self) -> dict[str, object]:
        return {
            "cgroup_path": self.cgroup_path,
            "sampler_pid": self.sampler_pid,
            "start_ns": self.start_ns,
            "end_ns": self.end_ns,
            "usage_delta_usec": self.usage_delta_usec,
            "allowed_usec": self.allowed_usec,
        }


@dataclass(frozen=True)
class BandwidthCheck:
    checkable: bool
    ok: bool
    checked_windows: int
    quota_cores: tuple[float, ...]
    max_observed_cores: float | None
    #: The worst window of each kind per series, not every violating
    #: pair: sixty hot samples make 1,275 pairs saying one thing.
    #: ``violating_windows`` carries that exact count instead.
    violations: tuple[BandwidthViolation, ...]
    reasons: tuple[str, ...]
    violating_windows: int = 0

    def to_object(self) -> dict[str, object]:
        return {
            "checkable": self.checkable,
            "ok": self.ok,
            "checked_windows": self.checked_windows,
            "quota_cores": list(self.quota_cores),
            "max_observed_cores": self.max_observed_cores,
            "violations": [violation.to_object() for violation in self.violations],
            "reasons": list(self.reasons),
            "violating_windows": self.violating_windows,
        }


def _as_str(record: Mapping[str, object], key: str) -> str | None:
    value = record.get(key)
    return value if isinstance(value, str) else None


def _as_int(record: Mapping[str, object], key: str) -> int | None:
    value = record.get(key)
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _unique(items: Iterable[str]) -> tuple[str, ...]:
    return tuple(dict.fromkeys(items))


# --- the file boundary ---------------------------------------------------
#
# The guest writes one shape per event, so a log is judged exactly where
# it's read.  Schema strictness lives only here on purpose: synthetic
# in-memory events in the tests and the differential carry no schema,
# and moving it into analyze() would break callers that never had a
# file.  The spellings a live log carries stay accepted and pinned by
# fixtures -- barrier records, ``cpu: -1`` when the CPU probe fails,
# and null cgroup fields where the kernel file wasn't there.

_BASE_FIELDS = frozenset(
    {"schema", "event", "step", "monotonic_ns", "process_cpu_ns", "pid", "tid", "cpu"}
)
_EVENT_FIELDS: dict[str, frozenset[str]] = {
    "barrier_ready": frozenset({"barrier", "participants"}),
    "barrier_release": frozenset({"barrier", "release_ns"}),
    "cgroup_config": frozenset(
        {"cgroup_path", "cpu_max", "cpu_max_burst", "cpuset_cpus_effective"}
    ),
    "cgroup_cpu_stat": frozenset(
        {
            "cgroup_path",
            "read_start_ns",
            "read_end_ns",
            "usage_usec",
            "nr_periods",
            "nr_throttled",
            "throttled_usec",
        }
    ),
    "cgroup_unavailable": frozenset({"requested_parent_levels", "reason"}),
    "step_end": frozenset({"workers", "ok", "worker_statuses"}),
    "step_error": frozenset({"error"}),
    "step_start": frozenset({"workers"}),
    "worker_end": frozenset({"worker"}),
    "worker_error": frozenset({"worker", "error"}),
    "worker_sample": frozenset({"worker", "state"}),
    "worker_start": frozenset({"worker"}),
}


class _RecordError(ValueError):
    """One record wasn't written the way schema 1 writes it."""


def _field_int(
    record: Event, name: str, low: int, high: int, *, nullable: bool = False
) -> int | None:
    value = record.get(name)
    if value is None and nullable:
        return None
    if not _is_int(value) or not isinstance(value, int) or not low <= value <= high:
        raise _RecordError(f"{name} must be an integer from {low} to {high}")
    return value


def _field_str(record: Event, name: str, *, nullable: bool = False, nonempty: bool = True) -> None:
    value = record.get(name)
    if value is None and nullable:
        return
    if not isinstance(value, str) or (nonempty and not value):
        raise _RecordError(f"{name} must be a {'non-empty ' if nonempty else ''}string")
    if any(0xD800 <= ord(char) <= 0xDFFF or char == "\x00" for char in value):
        raise _RecordError(f"{name} carries a lone surrogate or a NUL")


def _validate_record(record: Event) -> None:
    kind = record.get("event")
    if not isinstance(kind, str) or kind not in _EVENT_FIELDS:
        raise _RecordError(f"unknown event {kind!r}")
    expected = _BASE_FIELDS | _EVENT_FIELDS[kind]
    if set(record) != expected:
        missing = sorted(expected - set(record))
        extra = sorted(set(record) - expected)
        detail = []
        if missing:
            detail.append(f"missing {', '.join(missing)}")
        if extra:
            detail.append(f"unexpected {', '.join(extra)}")
        raise _RecordError(f"{kind} record has {'; '.join(detail)}")
    if record.get("schema") != 1 or not _is_int(record.get("schema")):
        raise _RecordError("schema must be 1")
    _field_str(record, "step")
    _field_int(record, "monotonic_ns", 0, _MAX_NS)
    _field_int(record, "process_cpu_ns", 0, _MAX_NS)
    _field_int(record, "pid", 1, _MAX_PID)
    _field_int(record, "tid", 1, _MAX_PID)
    # -1 is the guest saying neither CPU probe was available.
    _field_int(record, "cpu", -1, 65_535)
    if "worker" in record:
        _field_int(record, "worker", 0, _MAX_PID)
    if kind in ("step_start", "step_end"):
        _field_int(record, "workers", 1, _MAX_PID)
    if kind == "step_end":
        if not isinstance(record.get("ok"), bool):
            raise _RecordError("ok must be a boolean")
        statuses = record.get("worker_statuses")
        if not isinstance(statuses, dict):
            raise _RecordError("worker_statuses must be an object")
        for pid, code in statuses.items():
            if (
                not isinstance(pid, str)
                # Ten digits is all _MAX_PID needs, and the bound sits
                # in the pattern so a five-thousand-digit key refuses
                # by path and line instead of tripping Python's
                # integer-string limit with neither name in it.
                or re.fullmatch(r"[1-9][0-9]{0,9}", pid) is None
                or int(pid) > _MAX_PID
                or not _is_int(code)
                or not isinstance(code, int)
                or not -64 <= code <= 255
            ):
                raise _RecordError("worker_statuses must map a pid to an exit code")
    elif kind in ("step_error", "worker_error"):
        _field_str(record, "error")
    elif kind == "worker_sample":
        _field_int(record, "state", 0, 2**32 - 1)
    elif kind == "barrier_ready":
        _field_str(record, "barrier")
        _field_int(record, "participants", 1, _MAX_PID)
    elif kind == "barrier_release":
        _field_str(record, "barrier")
        _field_int(record, "release_ns", 0, _MAX_NS)
    elif kind == "cgroup_unavailable":
        _field_int(record, "requested_parent_levels", 0, _MAX_PID)
        _field_str(record, "reason")
    elif kind == "cgroup_config":
        _field_str(record, "cgroup_path")
        # Null is the guest saying the kernel file wasn't there; the
        # bandwidth check, not the loader, judges what that means.
        for name in ("cpu_max", "cpu_max_burst", "cpuset_cpus_effective"):
            _field_str(record, name, nullable=True, nonempty=False)
    elif kind == "cgroup_cpu_stat":
        _field_str(record, "cgroup_path")
        start = _field_int(record, "read_start_ns", 0, _MAX_NS)
        end = _field_int(record, "read_end_ns", 0, _MAX_NS)
        _field_int(record, "usage_usec", 0, _MAX_NS)
        for name in ("nr_periods", "nr_throttled", "throttled_usec"):
            _field_int(record, name, 0, _MAX_NS, nullable=True)
        if start is None or end is None or end < start:
            raise _RecordError("read_end_ns precedes read_start_ns")
        if record.get("monotonic_ns") != end:
            raise _RecordError("monotonic_ns isn't the cpu.stat read's end")


def _no_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    record: dict[str, object] = {}
    for key, value in pairs:
        if key in record:
            raise _RecordError(f"duplicate key {key!r}")
        record[key] = value
    return record


def _parse_record(text: str) -> Event:
    # A depth scan before the parser, because json's own recursion is
    # the wrong place to learn that a record nestles 8,000 deep.  Real
    # records are flat beside worker_statuses, so four is generous.
    depth = 0
    in_string = False
    escaped = False
    for char in text:
        if in_string:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                in_string = False
        elif char == '"':
            in_string = True
        elif char in "[{":
            depth += 1
            if depth > 4:
                raise _RecordError("record nests more than four levels deep")
        elif char in "]}":
            depth -= 1

    def refuse_constant(name: str) -> object:
        raise _RecordError(f"{name} isn't a JSON number a record may carry")

    def refuse_float(raw: str) -> object:
        raise _RecordError(f"{raw!r} isn't an integer, and no record field is a float")

    def bounded_int(raw: str) -> int:
        if len(raw.lstrip("-")) > 19:
            raise _RecordError("an integer carries more than nineteen digits")
        return int(raw)

    try:
        value: object = json.loads(
            text,
            object_pairs_hook=_no_duplicate_keys,
            parse_constant=refuse_constant,
            parse_float=refuse_float,
            parse_int=bounded_int,
        )
    except json.JSONDecodeError as exc:
        raise _RecordError(f"invalid JSON: {exc}") from exc
    if not isinstance(value, dict):
        raise _RecordError("record must be a JSON object")
    record: Event = {str(key): item for key, item in value.items()}
    _validate_record(record)
    return record


def _read_log(path: Path, descriptor: int) -> list[Event]:
    events: list[Event] = []
    buffer = bytearray()
    total = 0
    line_number = 0

    def judge(raw: bytes) -> None:
        nonlocal line_number
        line_number += 1
        if len(raw) > MAX_RECORD_BYTES:
            raise ValueError(
                f"{path}:{line_number}: a line exceeds the guest's "
                f"{MAX_RECORD_BYTES}-byte record bound"
            )
        line = raw[:-1] if raw.endswith(b"\n") else raw
        if raw.endswith(b"\n") and line.endswith(b"\r"):
            line = line[:-1]
        if not line.strip():
            return
        try:
            text = line.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise ValueError(f"{path}:{line_number}: not valid UTF-8: {exc}") from exc
        try:
            events.append(_parse_record(text))
        except _RecordError as exc:
            raise ValueError(f"{path}:{line_number}: {exc}") from exc

    while True:
        try:
            chunk = os.read(descriptor, 64 * 1024)
        except OSError as exc:
            raise OSError(exc.errno, f"{path}: {exc.strerror or exc}") from exc
        if not chunk:
            break
        total += len(chunk)
        if total > MAX_LOG_BYTES:
            raise ValueError(f"{path}: log exceeds {MAX_LOG_BYTES} bytes")
        buffer.extend(chunk)
        while (split := buffer.find(b"\n")) >= 0:
            judge(bytes(buffer[: split + 1]))
            del buffer[: split + 1]
        if len(buffer) > MAX_RECORD_BYTES:
            judge(bytes(buffer))  # names the bound without reading the rest
    if buffer:
        judge(bytes(buffer))
    if not events:
        raise ValueError(f"{path}: the log carries no records")
    return events


def load_events(paths: Sequence[Path]) -> list[Event]:
    """Load guest logs as their original record dicts, failing closed.

    Every log must be a distinct regular file carrying at least one
    schema-1 record.  ``O_NONBLOCK`` keeps a FIFO from hanging the
    checker, the open inode itself must be regular, and the same file
    named twice -- a symlink to it included -- is a user error rather
    than duplicate-interval noise about evidence nobody ran twice.
    Missing and unreadable logs still raise ``OSError``; a log that
    isn't usable evidence raises ``ValueError`` naming its path.
    """

    if not paths:
        raise ValueError("no log files were given")
    opened: list[tuple[Path, int]] = []
    try:
        seen: dict[tuple[int, int], Path] = {}
        for path in paths:
            descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
            opened.append((path, descriptor))
            info = os.fstat(descriptor)
            if not stat.S_ISREG(info.st_mode):
                raise ValueError(f"{path}: a log must be a regular file")
            inode = (info.st_dev, info.st_ino)
            if inode in seen:
                raise ValueError(
                    f"{path}: the same log as {seen[inode]} is given twice"
                )
            seen[inode] = path
            if info.st_size > MAX_LOG_BYTES:
                raise ValueError(f"{path}: log exceeds {MAX_LOG_BYTES} bytes")
        events: list[Event] = []
        for path, descriptor in opened:
            events.extend(_read_log(path, descriptor))
        return events
    finally:
        for _path, descriptor in opened:
            os.close(descriptor)


# --- lifetimes and the footprint verdict ---------------------------------

_Key = tuple[str, int | None, int]


@dataclass(frozen=True)
class _Paired:
    key: _Key
    interval: Interval
    start: Event
    end: Event


@dataclass(frozen=True)
class _Pairing:
    paired: list[_Paired]
    issues: list[str]
    starts: dict[_Key, list[Event]]


def _label(key: _Key) -> str:
    step, worker, pid = key
    return f"{step}/p{pid}" if worker is None else f"{step}/w{worker}/p{pid}"


def _identity(record: Event, *, workers: bool) -> _Key | None:
    step = _as_str(record, "step")
    pid = _as_int(record, "pid")
    worker = _as_int(record, "worker") if workers else None
    if not step or pid is None or pid < 1 or (workers and (worker is None or worker < 0)):
        return None
    return (step, worker, pid)


def _completed_intervals(
    events: Sequence[Event], start_event: str, end_event: str, *, workers: bool
) -> _Pairing:
    """Pair each identity's starts with its earliest ends that can follow.

    Sorting every record by time and walking it once made file order
    decide equal timestamps: a log that happened to list ``step_end``
    before ``step_start`` at one instant invented two issues for a
    zero-length step, while preferring starts everywhere would break a
    pid reused at the instant its predecessor ended.  Pairing within
    an identity gets both right, because an end before a start simply
    can't be that start's end.
    """

    groups: dict[_Key, tuple[list[tuple[int, int, Event]], list[tuple[int, int, Event]]]] = {}
    issues: list[str] = []
    for index, record in enumerate(events):
        kind = _as_str(record, "event")
        if kind not in (start_event, end_event):
            continue
        timestamp = _as_int(record, "monotonic_ns")
        key = _identity(record, workers=workers)
        if timestamp is None or key is None:
            issues.append(f"malformed {kind} record")
            continue
        starts, ends = groups.setdefault(key, ([], []))
        (starts if kind == start_event else ends).append((timestamp, index, record))

    paired: list[_Paired] = []
    all_starts: dict[_Key, list[Event]] = {}
    ordered = sorted(
        groups, key=lambda item: (item[0], -1 if item[1] is None else item[1], item[2])
    )
    for key in ordered:
        starts, ends = groups[key]
        starts.sort(key=lambda item: (item[0], item[1]))
        ends.sort(key=lambda item: (item[0], item[1]))
        if starts:
            all_starts[key] = [record for _t, _i, record in starts]
        label = _label(key)
        leftover: list[tuple[int, int, Event]] = []
        cursor = 0
        mine: list[_Paired] = []
        for start_ns, _index, start in starts:
            while cursor < len(ends) and ends[cursor][0] < start_ns:
                leftover.append(ends[cursor])
                cursor += 1
            if cursor >= len(ends):
                issues.append(f"{start_event} without {end_event} for {label}")
                continue
            end_ns, _end_index, end = ends[cursor]
            cursor += 1
            if mine and (
                start_ns < mine[-1].interval.end_ns
                or start_ns == mine[-1].interval.start_ns
            ):
                issues.append(f"duplicate {start_event} for {label}")
            mine.append(_Paired(key, Interval(label, start_ns, end_ns), start, end))
        paired.extend(mine)
        if leftover or cursor < len(ends):
            issues.append(f"{end_event} without {start_event} for {label}")
    return _Pairing(paired, issues, all_starts)


def _failure_issues(events: Sequence[Event]) -> list[str]:
    """Errors the guest recorded, which used to certify as a pass.

    The barrier-failure shape is the lead case: ``step_start`` with
    eight workers, ``step_error``, then ``step_end`` with ``ok: false``
    and no worker ever observed exited 0 with ``ok: true``, because
    nothing here read any of the three.
    """

    issues: list[str] = []
    for record in events:
        kind = _as_str(record, "event")
        if kind in ("step_error", "worker_error"):
            key = _identity(record, workers=kind == "worker_error")
            if key is None:
                issues.append(f"malformed {kind} record")
                continue
            detail = _as_str(record, "error")
            issues.append(f"{kind} for {_label(key)}" + (f": {detail[:200]}" if detail else ""))
        elif kind == "step_end":
            key = _identity(record, workers=False)
            if key is None:
                continue  # the pairing already named the malformed record
            label = _label(key)
            if "ok" in record and not isinstance(record["ok"], bool):
                issues.append(f"malformed ok in step_end for {label}")
            elif record.get("ok") is False:
                issues.append(f"step {label} ended ok=false")
            if "worker_statuses" in record:
                statuses = record["worker_statuses"]
                if not isinstance(statuses, dict) or not all(
                    isinstance(pid, str) and _is_int(code) for pid, code in statuses.items()
                ):
                    issues.append(f"malformed worker_statuses in step_end for {label}")
                else:
                    bad = sorted(
                        (str(pid), code)
                        for pid, code in statuses.items()
                        if isinstance(code, int) and code != 0
                    )
                    if bad:
                        shown = ", ".join(f"{pid}={code}" for pid, code in bad[:10])
                        issues.append(f"step {label} worker statuses weren't clean: {shown}")
    return issues


def _declared_issues(steps: _Pairing, workers: _Pairing) -> list[str]:
    """Reconcile declared counts and present statuses with who started.

    Absent counts stay tolerated, since in-memory fixtures don't carry
    them.  A declared count is a promise, though: a copy that lost
    whole worker intervals still leaves a clean-looking step, and only
    this comparison can say the width wasn't measured.  Workers are
    attributed by step name and a start the step's lifetime contains,
    half-open as everywhere else, so a name reused later doesn't
    inherit the first run's workers and a rerun starting at the
    handoff isn't ambiguous.  Present ``worker_statuses`` are the
    same kind of promise -- the guest names exactly the children it
    reaped -- so their pids must be the observed workers' pids, while
    absent statuses stay loose for the in-memory callers.
    """

    issues: list[str] = []
    declared: dict[int, int] = {}
    for paired in steps.paired:
        counts: list[int] = []
        for record in (paired.start, paired.end):
            if "workers" not in record:
                continue
            count = _as_int(record, "workers")
            if count is None or count < 1:
                issues.append(f"malformed workers count for {paired.interval.label}")
            else:
                counts.append(count)
        if len(set(counts)) > 1:
            issues.append(
                f"step {paired.interval.label} declares {counts[0]} workers at its "
                f"start and {counts[-1]} at its end"
            )
        elif counts:
            declared[id(paired)] = counts[0]

    by_name: dict[str, list[_Paired]] = defaultdict(list)
    for paired in steps.paired:
        by_name[paired.key[0]].append(paired)
    observed: dict[int, list[tuple[int, int]]] = defaultdict(list)
    for key, starts in workers.starts.items():
        for record in starts:
            timestamp = _as_int(record, "monotonic_ns") or 0
            candidates = [
                paired
                for paired in by_name.get(key[0], [])
                if paired.interval.contains(timestamp)
            ]
            if len(candidates) == 1 and key[1] is not None:
                observed[id(candidates[0])].append((key[1], key[2]))
            elif len(candidates) > 1 and any(id(p) in declared for p in candidates):
                issues.append(
                    f"worker_start for {_label(key)} falls in {len(candidates)} "
                    f"overlapping steps named {key[0]}, so its width can't be attributed"
                )

    def shown(pids: Sequence[str]) -> str:
        head = ", ".join(pids[:10])
        return head + (", ..." if len(pids) > 10 else "") if head else "none"

    for paired in steps.paired:
        mine = observed.get(id(paired), [])
        count = declared.get(id(paired))
        if count is not None:
            indices = [worker for worker, _pid in mine]
            if len(indices) != count:
                issues.append(
                    f"step {paired.interval.label} declared {count} workers, "
                    f"observed {len(indices)}"
                )
            elif set(indices) != set(range(count)):
                issues.append(
                    f"step {paired.interval.label} declared {count} workers, "
                    f"observed worker indices {sorted(indices)}"
                )
        statuses = paired.end.get("worker_statuses")
        if not isinstance(statuses, dict) or not all(
            isinstance(pid, str) and _is_int(code) for pid, code in statuses.items()
        ):
            continue  # absent stays loose; malformed was already named
        # Pids compare as spellings, so "0101" or a five-thousand-digit
        # key is a mismatch by name rather than a conversion to crash on.
        named = sorted(pid for pid in statuses if isinstance(pid, str))
        started = sorted({str(pid) for _worker, pid in mine}, key=int)
        if set(named) != set(started):
            issues.append(
                f"step {paired.interval.label} worker_statuses name pids "
                f"{shown(named)}, observed {shown(started)}"
            )
    return issues


def _samples_by_worker(
    events: Sequence[Event], workers: _Pairing
) -> tuple[dict[int, list[Event]], list[str]]:
    """Samples that belong to a completed lifetime, and names for the rest.

    A ghost sample used to join the CPU union and the process-CPU
    buckets, and one stamped a second before its worker started was
    clamped into bucket 0.  Neither measured anything, so neither
    reaches a bucket now.
    """

    samples: dict[int, list[Event]] = defaultdict(list)
    paired_records: dict[int, _Paired] = {}
    by_key: dict[_Key, list[_Paired]] = defaultdict(list)
    for paired in workers.paired:
        by_key[paired.key].append(paired)
        paired_records[id(paired.start)] = paired
        paired_records[id(paired.end)] = paired
    issues: list[str] = []
    ghost: set[_Key] = set()
    outside: set[_Key] = set()
    for record in events:
        kind = _as_str(record, "event")
        if kind in ("worker_start", "worker_end"):
            owner = paired_records.get(id(record))
            if owner is not None:
                samples[id(owner)].append(record)
            continue
        if kind != "worker_sample":
            continue
        key = _identity(record, workers=True)
        timestamp = _as_int(record, "monotonic_ns")
        if key is None or timestamp is None:
            issues.append("malformed worker_sample record")
            continue
        candidates = by_key.get(key, [])
        containing = [
            paired
            for paired in candidates
            if paired.interval.start_ns <= timestamp <= paired.interval.end_ns
        ]
        if containing:
            samples[id(containing[0])].append(record)
        elif candidates:
            outside.add(key)
        elif key not in workers.starts:
            ghost.add(key)
        # A worker that started and never ended already failed as an
        # incomplete lifetime; its samples don't need a second name.
    issues.extend(
        f"worker_sample for {_label(key)}, which never started" for key in sorted(ghost, key=_label)
    )
    issues.extend(
        f"worker_sample outside the lifetime of {_label(key)}"
        for key in sorted(outside, key=_label)
    )
    return samples, issues


def _max_overlap(intervals: Iterable[Interval]) -> int:
    deltas: dict[int, int] = defaultdict(int)
    instants: dict[int, int] = defaultdict(int)
    for interval in intervals:
        if interval.end_ns <= interval.start_ns:
            instants[interval.start_ns] += 1
        else:
            deltas[interval.start_ns] += 1
            deltas[interval.end_ns] -= 1
    # Half-open lifetimes: applying every delta at an instant leaves
    # the lifetimes covering it, since one ending there doesn't and
    # one starting there does.  Zero-length lifetimes at that instant
    # are live beside them.
    active = 0
    peak = 0
    for timestamp in sorted(set(deltas) | set(instants)):
        active += deltas.get(timestamp, 0)
        peak = max(peak, active + instants.get(timestamp, 0))
    return peak


def analyze(events: Sequence[Event], *, bucket_ns: int = 50_000_000) -> FootprintStats:
    """Compute exact lifetime overlap and descriptive per-time-bucket CPU statistics.

    Issues carry everything that wasn't clean evidence -- recorded
    errors, missing or extra declared workers, ghost and
    out-of-lifetime samples, counters that ran backwards -- and
    :func:`check_limits` turns any of them into a failing verdict.
    Records that a file would have refused can still arrive from
    in-memory callers, so unknown events and malformed identities are
    named here rather than dropped.
    """

    if not _is_int(bucket_ns) or bucket_ns <= 0:
        raise ValueError("bucket_ns must be positive")
    usable: list[Event] = []
    issues: list[str] = []
    for record in events:
        kind = _as_str(record, "event")
        timestamp = _as_int(record, "monotonic_ns")
        if kind is None or kind not in _KNOWN_EVENTS:
            issues.append(f"unknown event {kind!r}")
        elif timestamp is None or timestamp < 0:
            issues.append(f"malformed {kind} record")
        else:
            usable.append(record)

    steps = _completed_intervals(usable, "step_start", "step_end", workers=False)
    workers = _completed_intervals(usable, "worker_start", "worker_end", workers=True)
    samples, sample_issues = _samples_by_worker(usable, workers)
    issues += (
        steps.issues
        + workers.issues
        + _failure_issues(usable)
        + _declared_issues(steps, workers)
        + sample_issues
    )
    if not steps.paired:
        issues.append("no completed step intervals")
    step_intervals = [paired.interval for paired in steps.paired]
    worker_intervals = [paired.interval for paired in workers.paired]
    all_intervals = [*step_intervals, *worker_intervals]
    if not all_intervals:
        return FootprintStats(
            tuple(), tuple(), 0, 0, tuple(), tuple(), _unique(issues)
        )

    first_ns = min(interval.start_ns for interval in all_intervals)
    origin_ns = (first_ns // bucket_ns) * bucket_ns
    # A zero-length lifetime needs the bucket holding its instant,
    # which a positive lifetime ending on that boundary doesn't.
    last_ns = max(
        interval.end_ns + 1 if interval.end_ns <= interval.start_ns else interval.end_ns
        for interval in all_intervals
    )
    bucket_count = max(1, (last_ns - origin_ns + bucket_ns - 1) // bucket_ns)
    if bucket_count > 1_000_000:
        raise ValueError(f"refusing {bucket_count} analysis buckets")

    live_steps: list[set[str]] = [set() for _ in range(bucket_count)]
    live_workers: list[set[str]] = [set() for _ in range(bucket_count)]
    sampled_cpus: list[set[int]] = [set() for _ in range(bucket_count)]
    process_cpu: list[int] = [0 for _ in range(bucket_count)]

    for interval, destinations in (
        *((interval, live_steps) for interval in step_intervals),
        *((interval, live_workers) for interval in worker_intervals),
    ):
        first = (interval.start_ns - origin_ns) // bucket_ns
        last = (max(interval.start_ns, interval.end_ns - 1) - origin_ns) // bucket_ns
        for index in range(first, min(last + 1, bucket_count)):
            bucket_start = origin_ns + index * bucket_ns
            if interval.overlaps(bucket_start, bucket_start + bucket_ns):
                destinations[index].add(interval.label)

    for paired in workers.paired:
        points: list[tuple[int, int]] = []
        for record in samples.get(id(paired), []):
            timestamp = _as_int(record, "monotonic_ns")
            if timestamp is None:
                continue
            if "cpu" in record:
                cpu = _as_int(record, "cpu")
                if cpu is None or cpu < -1:
                    issues.append(f"malformed cpu in a sample for {paired.interval.label}")
                elif cpu >= 0:
                    # The closing sample on the run's final boundary
                    # belongs to the last bucket; it isn't outside.
                    index = min((timestamp - origin_ns) // bucket_ns, bucket_count - 1)
                    sampled_cpus[index].add(cpu)
            if "process_cpu_ns" in record:
                cpu_time = _as_int(record, "process_cpu_ns")
                if cpu_time is None or cpu_time < 0:
                    issues.append(
                        f"malformed process_cpu_ns in a sample for {paired.interval.label}"
                    )
                else:
                    points.append((timestamp, cpu_time))
        # A process-CPU counter that runs backwards is named, and the
        # descriptive series holds its high-water mark rather than
        # counting the rebound as fresh work.
        points.sort(key=lambda item: item[0])
        collapsed: list[tuple[int, int]] = []
        high = 0
        previous: int | None = None
        for timestamp, cpu_time in points:
            if previous is not None and cpu_time < previous:
                issues.append(f"process_cpu_ns went backwards for {paired.interval.label}")
            previous = cpu_time
            high = max(high, cpu_time)
            if collapsed and collapsed[-1][0] == timestamp:
                collapsed[-1] = (timestamp, high)
            else:
                collapsed.append((timestamp, high))
        # Allocate cumulative deltas across crossed wall buckets.
        # Integer interpolation preserves each pair's exact total
        # while avoiding a false spike in the bucket holding the later
        # sample.  These are descriptive statistics; hard quota checks
        # use cpu.stat below.
        for (start_ns, start_cpu), (end_ns, end_cpu) in zip(collapsed, collapsed[1:]):
            wall_delta = end_ns - start_ns
            cpu_delta = end_cpu - start_cpu
            if wall_delta <= 0 or cpu_delta < 0:
                continue
            first = (start_ns - origin_ns) // bucket_ns
            last = (max(start_ns, end_ns - 1) - origin_ns) // bucket_ns
            for index in range(first, min(last + 1, bucket_count)):
                bucket_start = max(start_ns, origin_ns + index * bucket_ns)
                bucket_end = min(end_ns, origin_ns + (index + 1) * bucket_ns)
                if bucket_end <= bucket_start:
                    continue
                before = cpu_delta * (bucket_start - start_ns) // wall_delta
                after = cpu_delta * (bucket_end - start_ns) // wall_delta
                process_cpu[index] += after - before

    buckets = tuple(
        BucketStats(
            start_ns=origin_ns + index * bucket_ns,
            end_ns=origin_ns + (index + 1) * bucket_ns,
            live_steps=tuple(sorted(live_steps[index])),
            live_workers=tuple(sorted(live_workers[index])),
            sampled_cpus=tuple(sorted(sampled_cpus[index])),
            process_cpu_ns=process_cpu[index],
        )
        for index in range(bucket_count)
    )
    union = tuple(sorted({cpu for bucket in sampled_cpus for cpu in bucket}))
    return FootprintStats(
        step_intervals=tuple(sorted(step_intervals, key=lambda i: (i.start_ns, i.label))),
        worker_intervals=tuple(sorted(worker_intervals, key=lambda i: (i.start_ns, i.label))),
        max_live_steps=_max_overlap(step_intervals),
        max_live_workers=_max_overlap(worker_intervals),
        sampled_cpu_union=union,
        buckets=buckets,
        issues=_unique(issues),
    )


def check_limits(
    stats: FootprintStats, *, max_steps: int | None = None, max_workers: int | None = None
) -> LimitVerdict:
    """Apply optional lifetime limits.  CPU-ID migration is intentionally not a violation."""

    for name, limit in (("max_steps", max_steps), ("max_workers", max_workers)):
        if limit is not None and (not _is_int(limit) or limit < 0):
            raise ValueError(f"{name} must be >= 0")
    violations = list(stats.issues)
    if max_steps is not None and stats.max_live_steps > max_steps:
        violations.append(
            f"live steps peaked at {stats.max_live_steps}, limit is {max_steps}"
        )
    if max_workers is not None and stats.max_live_workers > max_workers:
        violations.append(
            f"live workers peaked at {stats.max_live_workers}, limit is {max_workers}"
        )
    return LimitVerdict(not violations, tuple(violations))


# --- cgroup bandwidth ----------------------------------------------------


def _parse_cpu_max(raw: str | None) -> tuple[int, int] | None:
    """Kernel spelling only: two plain decimals, one space, no sign.

    ``int()`` would also take ``+200_000``, unicode digits and a
    thousand digits, and a config the kernel never wrote isn't a
    quota this checker may judge against.
    """

    if raw is None:
        return None
    found = re.fullmatch(r"([1-9][0-9]{0,17}) ([1-9][0-9]{0,17})", raw)
    if found is None:
        return None
    return int(found.group(1)), int(found.group(2))


def _parse_burst(record: Event) -> int | None:
    """Burst in microseconds, 0 where the file was absent, None if malformed."""

    raw = record.get("cpu_max_burst")
    if raw is None:
        return 0
    if not isinstance(raw, str) or re.fullmatch(r"0|[1-9][0-9]{0,17}", raw) is None:
        return None
    return int(raw)


def _ceil_div(numerator: int, denominator: int) -> int:
    return (numerator + denominator - 1) // denominator


class _RemainderIndex:
    """Inserted samples by start remainder, each node sorted by value.

    A segment tree whose nodes keep sorted ``(value, sample)`` lists
    answers both questions a window asks over a remainder range: how
    many values sit below a threshold, and which one is smallest.
    Inserting into sorted lists moves pointers in C, so the whole scan
    stays near n log n where the pair scan was quadratic.
    """

    def __init__(self, size: int) -> None:
        self._size = 1
        while self._size < max(1, size):
            self._size *= 2
        self._tree: list[list[tuple[int, int]]] = [[] for _ in range(2 * self._size)]

    def insert(self, position: int, value: int, sample: int) -> None:
        node = position + self._size
        while node:
            insort(self._tree[node], (value, sample))
            node //= 2

    def _nodes(self, start: int, stop: int) -> list[list[tuple[int, int]]]:
        nodes: list[list[tuple[int, int]]] = []
        start += self._size
        stop += self._size
        while start < stop:
            if start % 2:
                nodes.append(self._tree[start])
                start += 1
            if stop % 2:
                stop -= 1
                nodes.append(self._tree[stop])
            start //= 2
            stop //= 2
        return nodes

    def count_below(self, start: int, stop: int, threshold: int) -> int:
        return sum(
            bisect_left(node, (threshold, -1)) for node in self._nodes(start, stop)
        )

    def minimum(self, start: int, stop: int) -> tuple[int, int] | None:
        best: tuple[int, int] | None = None
        for node in self._nodes(start, stop):
            if node and (best is None or node[0] < best):
                best = node[0]
        return best


class _Hull:
    """Lower hull of ``(read_start, usage)`` for the peak observed rate.

    The fastest window ending at a sample is the steepest slope from
    that sample to an earlier one, and the steepest slope to a set of
    points always touches their lower hull.  Samples arrive with
    rising starts and queries with rising ends, so both operations
    are cheap and the rate stays exact rather than sampled.
    """

    def __init__(self) -> None:
        self._points: list[tuple[int, int]] = []

    def add(self, x: int, y: int) -> None:
        points = self._points
        if points and points[-1][0] == x:
            if y >= points[-1][1]:
                return
            points.pop()
        while len(points) >= 2:
            (ox, oy), (ax, ay) = points[-2], points[-1]
            if (ax - ox) * (y - oy) - (ay - oy) * (x - ox) > 0:
                break
            points.pop()
        points.append((x, y))

    def best(self, x: int, y: int) -> tuple[int, int] | None:
        points = self._points
        if not points:
            return None
        low, high = 0, len(points) - 1
        while low < high:
            middle = (low + high) // 2
            (ax, ay), (bx, by) = points[middle], points[middle + 1]
            # Slopes to hull points rise and then fall, so one
            # comparison halves the search.  Denominators are
            # positive: an eligible read ended a whole minimum window
            # before this one began.
            if (y - ay) * (x - bx) < (y - by) * (x - ax):
                low = middle + 1
            else:
                high = middle
        return points[low]


def _check_series(
    path: str,
    pid: int,
    samples: list[tuple[int, int, int]],
    config: tuple[int, int, int],
    *,
    min_window_periods: int,
    scheduler_slack_usec: int,
) -> tuple[int, int, tuple[BandwidthViolation, ...], float | None]:
    """Every qualifying pair's verdict, without visiting every pair.

    For a window from sample i to sample j the allowance turns on
    ``ceil((end_j - start_i) / period)``.  Writing starts and ends as
    whole periods plus remainders makes that ceiling a difference of
    whole periods, plus one exactly where the start's remainder
    precedes the end's.  The inequality therefore separates: each
    earlier sample carries ``usage - quota * periods(start)``, each
    later one asks how many of those values sit below a threshold on
    either side of its own remainder, and the excess over the
    allowance is that threshold minus the value.  Counts, the worst
    window and the peak rate all stay exact -- 2,400 samples judged
    2.65M windows quadratically before, and sixty hot samples printed
    1,275 violations saying one thing.
    """

    quota_usec, period_usec, burst_usec = config
    period_ns = period_usec * 1000
    minimum_ns = min_window_periods * period_ns
    allowance = burst_usec + scheduler_slack_usec
    remainders = sorted({start % period_ns for start, _end, _usage in samples})
    index = _RemainderIndex(len(remainders))
    hull = _Hull()
    usages: list[int] = []
    heaviest: tuple[int, int] | None = None  # (usage, sample)
    eligible = 0
    checked = 0
    violating = 0
    worst_quota: tuple[int, BandwidthViolation] | None = None
    worst_backwards: BandwidthViolation | None = None
    max_observed: float | None = None

    for cursor, (start_j, end_j, usage_j) in enumerate(samples):
        while eligible < cursor and samples[eligible][1] <= start_j - minimum_ns:
            start_i, _end_i, usage_i = samples[eligible]
            periods, remainder = divmod(start_i, period_ns)
            index.insert(
                bisect_left(remainders, remainder), usage_i - quota_usec * periods, eligible
            )
            hull.add(start_i, usage_i)
            insort(usages, usage_i)
            if heaviest is None or usage_i > heaviest[0]:
                heaviest = (usage_i, eligible)
            eligible += 1
        if not eligible:
            continue
        checked += eligible

        backwards = eligible - bisect_left(usages, usage_j + 1)
        violating += backwards
        if backwards and heaviest is not None:
            delta = usage_j - heaviest[0]
            if worst_backwards is None or delta < worst_backwards.usage_delta_usec:
                worst_backwards = BandwidthViolation(
                    path, pid, samples[heaviest[1]][0], end_j, delta, 0
                )

        periods_j, remainder_j = divmod(end_j, period_ns)
        threshold = usage_j - quota_usec * periods_j - quota_usec - allowance
        split = bisect_left(remainders, remainder_j)
        violating += index.count_below(0, split, threshold - quota_usec) + index.count_below(
            split, len(remainders), threshold
        )
        for low, high, adjust in ((0, split, quota_usec), (split, len(remainders), 0)):
            best = index.minimum(low, high)
            if best is None:
                continue
            excess = threshold - (best[0] + adjust)
            if excess <= 0 or (worst_quota is not None and excess <= worst_quota[0]):
                continue
            start_i, _end_i, usage_i = samples[best[1]]
            periods_touched = _ceil_div(end_j - start_i, period_ns) + 1
            worst_quota = (
                excess,
                BandwidthViolation(
                    path,
                    pid,
                    start_i,
                    end_j,
                    usage_j - usage_i,
                    quota_usec * periods_touched + allowance,
                ),
            )

        point = hull.best(end_j, usage_j)
        if point is not None and usage_j >= point[1]:
            observed = (usage_j - point[1]) * 1000.0 / (end_j - point[0])
            max_observed = observed if max_observed is None else max(max_observed, observed)

    found = tuple(
        violation
        for violation in (
            worst_quota[1] if worst_quota is not None else None,
            worst_backwards,
        )
        if violation is not None
    )
    return checked, violating, found, max_observed


def check_cgroup_bandwidth(
    events: Sequence[Event],
    *,
    min_window_periods: int = 10,
    scheduler_slack_usec: int = 50_000,
) -> BandwidthCheck:
    """Check bounded ``cpu.stat`` windows against the recorded ``cpu.max``.

    A quota of Q microseconds per period P may legally spend Q near the end of one period and
    another Q immediately after replenishment.  An arbitrary wall interval therefore intersects
    up to ``ceil(window/P) + 1`` quota periods.  ``scheduler_slack_usec`` covers the small amount
    of per-CPU CFS runtime that may remain cached after global quota distribution; callers can set
    it to zero for synthetic traces and choose a host-appropriate explicit allowance for live data.

    Any reason means not ok, and checkability is judged per series
    rather than only over the whole check.  The differential judges
    ``ok`` and never looks at the reasons, so a passing series beside
    one whose cgroup couldn't be resolved, whose ``cpu.max`` was
    unbounded, or which had no config at all used to reach the gate
    as a pass; a series too short to yield one qualifying window, a
    singleton sampler on a shared path, and a bounded config with no
    usable samples did exactly the same while anything else checked.
    Every ``(path, pid)`` series that yields no qualifying window now
    carries its own named reason, a bounded config path with no
    usable samples carries one too, and ``checkable`` says the
    evidence as a whole could be checked -- at least one window and
    no reasons -- while ``checked_windows`` still says how much of
    it was.  A measured violation stays checkable, because being
    judged and being inside the quota are different answers.

    A path carrying two quotas is unusable rather than last-one-wins,
    since appending an eight-core config after a violation shouldn't
    turn it green, and malformed config or stat records are named
    instead of dropped.  A cgroup path has one ``cpu.max`` whoever
    read it, so configs belong to the path rather than the sampler,
    and usage that runs backwards stays a violation.
    """

    if not _is_int(min_window_periods) or min_window_periods < 1:
        raise ValueError("min_window_periods must be >= 1")
    if not _is_int(scheduler_slack_usec) or scheduler_slack_usec < 0:
        raise ValueError("scheduler_slack_usec must be >= 0")

    reasons: list[str] = []
    configs: dict[str, set[tuple[int, int, int]]] = defaultdict(set)
    unusable: set[str] = set()
    for record in events:
        kind = _as_str(record, "event")
        if kind == "cgroup_unavailable":
            reasons.append(_as_str(record, "reason") or "cgroup sampling unavailable")
            continue
        if kind != "cgroup_config":
            continue
        path = _as_str(record, "cgroup_path")
        pid = _as_int(record, "pid")
        if not path or pid is None or pid < 1:
            reasons.append("malformed cgroup_config record")
            continue
        parsed = _parse_cpu_max(_as_str(record, "cpu_max"))
        if parsed is None:
            reasons.append(f"{path}: cpu.max is absent, malformed, or unbounded")
            unusable.add(path)
            continue
        burst = _parse_burst(record)
        if burst is None:
            reasons.append(f"{path}: cpu.max.burst is malformed")
            unusable.add(path)
            continue
        configs[path].add((*parsed, burst))
    usable: dict[str, tuple[int, int, int]] = {}
    for path in sorted(configs):
        found = configs[path]
        if len(found) > 1:
            shown = ", ".join(
                f"{quota} {period} burst {burst}" for quota, period, burst in sorted(found)
            )
            reasons.append(f"{path}: conflicting cpu.max config ({shown})")
            unusable.add(path)
        elif path not in unusable:
            usable[path] = next(iter(found))

    series: dict[tuple[str, int], list[tuple[int, int, int]]] = defaultdict(list)
    for record in events:
        if _as_str(record, "event") != "cgroup_cpu_stat":
            continue
        path = _as_str(record, "cgroup_path")
        pid = _as_int(record, "pid")
        read_start = _as_int(record, "read_start_ns")
        read_end = _as_int(record, "read_end_ns")
        usage = _as_int(record, "usage_usec")
        if (
            not path
            or pid is None
            or pid < 1
            or read_start is None
            or read_end is None
            or usage is None
            or not 0 <= read_start <= read_end <= _MAX_NS
            or not 0 <= usage <= _MAX_NS
            or ("monotonic_ns" in record and record["monotonic_ns"] != read_end)
        ):
            reasons.append(
                f"{path}: malformed cgroup_cpu_stat record"
                if path
                else "malformed cgroup_cpu_stat record"
            )
            continue
        series[(path, pid)].append((read_start, read_end, usage))

    checked = 0
    violating = 0
    violations: list[BandwidthViolation] = []
    # Every bounded quota that was presented, sampled or not: a
    # config-only path is a reason below, and hiding its quota would
    # say less about exactly the evidence that couldn't be checked.
    quotas = {quota / period for quota, period, _burst in usable.values()}
    max_observed: float | None = None
    for key, samples in sorted(series.items()):
        path, pid = key
        config = usable.get(path)
        if config is None:
            reasons.append(f"{path}/pid {pid}: no bounded cpu.max config for cpu.stat series")
            continue
        samples.sort()
        if any(later[0] < earlier[1] for earlier, later in zip(samples, samples[1:])):
            reasons.append(f"{path}/pid {pid}: cpu.stat reads overlap, so they can't be ordered")
            continue
        windows, bad, worst, observed = _check_series(
            path,
            pid,
            samples,
            config,
            min_window_periods=min_window_periods,
            scheduler_slack_usec=scheduler_slack_usec,
        )
        checked += windows
        violating += bad
        violations.extend(worst)
        if windows == 0:
            # This series alone, whatever its neighbours managed: a
            # singleton, a span one nanosecond short of the minimum,
            # and a hot half-second are all windows nobody judged.
            reasons.append(
                f"{path}/pid {pid}: no cpu.stat sample pair spans "
                f"{min_window_periods} complete quota periods"
            )
        if observed is not None:
            max_observed = observed if max_observed is None else max(max_observed, observed)

    sampled = {path for path, _pid in series}
    for path in sorted(usable):
        if path not in sampled:
            reasons.append(f"{path}: bounded cpu.max config has no usable cpu.stat samples")
    if not series and not usable:
        reasons.append("no cgroup_cpu_stat samples")
    checkable = checked > 0 and not reasons
    return BandwidthCheck(
        checkable=checkable,
        ok=checkable and not violations,
        checked_windows=checked,
        quota_cores=tuple(sorted(quotas)),
        max_observed_cores=max_observed,
        violations=tuple(violations),
        reasons=_unique(reasons),
        violating_windows=violating,
    )


# --- the command line ----------------------------------------------------

HELP = """\
usage: cpu_footprint_analysis.py [--bucket-ms MILLISECONDS]
                                 [--max-steps N] [--max-workers N]
                                 [--check-bandwidth]
                                 [--min-window-periods N]
                                 [--scheduler-slack-usec MICROSECONDS]
                                 [--json] LOG [LOG ...]

Judge timestamped CPU-footprint JSONL that the guest wrote, and print
one JSON document. Concurrency comes from half-open step and worker
lifetimes, so CPU migration is provenance rather than a violation: the
same two workers may use CPUs A/B in one bucket and C/D in the next.
Cgroup cpu.max is a long-window bandwidth limit with an explicit
CFS-period boundary allowance.

Failed evidence fails. A recorded step or worker error, ok: false,
workers that were declared and never observed, worker statuses
naming pids that never worked, a sample for a worker that never
started, and a bandwidth series that couldn't be checked all reach
the verdict, because anything dropped quietly would be a pass
nobody measured.

logs:
  LOG                   A guest JSONL file; give at least one, and
                        name each file once (a symlink to a log you've
                        already given is that log). Logs must be
                        regular files of at most 64 MiB whose records
                        fit the guest's 16 KiB record bound, and every
                        record must carry schema 1 with exactly the
                        fields its event defines. Use -- before a log
                        whose name starts with a dash.

options:
  Every number carries at most 18 digits, leading zeros included.

  --bucket-ms MILLISECONDS
      Descriptive bucket width as a plain decimal from 0.000001 to
      86400000 (default 50), which must convert exactly to
      nanoseconds. More than 1000000 buckets refuses, since the
      document would say less than the log it came from.
  --max-steps N
      Fail where more than N steps were live at once. N is a plain
      decimal from 0 to 1000000, and 0 means no step may be live.
  --max-workers N
      The same limit for workers, from 0 to 1000000.
  --check-bandwidth
      Also judge every cgroup_cpu_stat series against the cpu.max
      recorded for its cgroup. Checkability is judged for every series
      on its own: one too short to span the minimum window, a
      singleton sampler, and a bounded config with no usable samples
      each carry a named reason, however cleanly a neighbouring
      series checked. The document gains checked_windows,
      violating_windows, the worst window of each kind per series,
      and reasons; any reason at all means the bandwidth isn't
      checkable and isn't ok, while a measured violation stays
      checkable.
  --min-window-periods N
      Only windows spanning N complete quota periods count (plain
      decimal from 1 to 10000, default 10).
  --scheduler-slack-usec MICROSECONDS
      Per-CPU CFS runtime that may stay cached after quota
      distribution (plain decimal from 0 to 10000000, default 50000).
      Both bandwidth options are judged whether or not
      --check-bandwidth runs, so a bad value can't wait quietly in a
      script until somebody adds the flag.
  --json
      The document, named explicitly. JSON is also the default and
      the only shape, because the callers that already judge this
      checker read its JSON without a flag.
  -h, --help
      This help. The whole line is judged first, so help can't hide a
      bad option beside it.

exit codes:
  0    the evidence was clean and inside every limit you asked for
  1    a measured violation, evidence that wasn't clean, or bandwidth
       that couldn't be checked -- deliberately one code, since none
       of them is a pass and the JSON says which one happened -- or an
       answer that couldn't be written (a broken pipe, a full disk)
  2    a command line or a log this checker couldn't read, with one
       JSON error document on stdout and the same words on stderr
  130  SIGINT, 143 SIGTERM, including while a document is blocked on
       a full stdout pipe; partial bytes may already be in the pipe

examples:
  python3 cross/cpu_footprint_analysis.py footprint.jsonl \\
      --max-steps 2 --max-workers 8
  python3 cross/cpu_footprint_analysis.py --check-bandwidth \\
      --scheduler-slack-usec 100000 boxed-py.jsonl boxed-rs.jsonl
"""

_VALUE_OPTIONS = (
    "--bucket-ms",
    "--max-steps",
    "--max-workers",
    "--min-window-periods",
    "--scheduler-slack-usec",
)
_FLAG_OPTIONS = ("--check-bandwidth", "--json", "--help", "-h")
_MAX_BUCKET_NS = 86_400_000 * 1_000_000


class _LineError(ValueError):
    """The command line couldn't be read as written."""


class _Interrupted(Exception):
    def __init__(self, signum: int) -> None:
        super().__init__(signum)
        self.signum = signum


class _Options:
    def __init__(self) -> None:
        self.logs: list[str] = []
        self.bucket_ns = 50_000_000
        self.max_steps: int | None = None
        self.max_workers: int | None = None
        self.check_bandwidth = False
        self.min_window_periods = 10
        self.scheduler_slack_usec = 50_000
        self.help = False


#: No number on this line needs anywhere near this many digits.  The
#: bound counts leading zeros and sits before every conversion,
#: because Python's integer-string limit otherwise turns five
#: thousand zeros into a traceback where the contract promises one
#: error document at exit 2.
_MAX_NUMBER_DIGITS = 18


def _plain_int(name: str, value: str, low: int, high: int) -> int:
    if re.fullmatch(r"[0-9]+", value) is None or len(value) > _MAX_NUMBER_DIGITS:
        raise _LineError(f"{name} needs a plain decimal from {low} to {high}, got {value!r}")
    number = int(value)
    if not low <= number <= high:
        raise _LineError(f"{name} needs a plain decimal from {low} to {high}, got {value!r}")
    return number


def _bucket_ns(value: str) -> int:
    found = re.fullmatch(r"([0-9]+)(?:\.([0-9]+))?", value)
    if found is None or len(found.group(1)) + len(found.group(2) or "") > _MAX_NUMBER_DIGITS:
        raise _LineError(
            f"--bucket-ms needs a plain decimal from 0.000001 to 86400000, got {value!r}"
        )
    fraction = found.group(2) or ""
    if any(digit != "0" for digit in fraction[6:]):
        raise _LineError(
            f"--bucket-ms {value!r} doesn't convert exactly to nanoseconds"
        )
    nanoseconds = int(found.group(1)) * 1_000_000 + int(fraction[:6].ljust(6, "0") or "0")
    if not 1 <= nanoseconds <= _MAX_BUCKET_NS:
        raise _LineError(
            f"--bucket-ms needs a plain decimal from 0.000001 to 86400000, got {value!r}"
        )
    return nanoseconds


def _parse(argv: list[str]) -> _Options:
    """The whole line, judged before any file opens.

    Only exact spellings count, because an abbreviation a later option
    makes ambiguous shouldn't change what a scheduled check does.  No
    scalar or flag repeats, the bandwidth options are judged beside
    everything else rather than where they're used, and a value is the
    next word whatever it looks like.  Opening files first was how a
    FIFO hung a line whose slack was already bad.
    """

    options = _Options()
    seen: set[str] = set()
    positional = False
    index = 0
    while index < len(argv):
        word = argv[index]
        if not positional and word == "--":
            positional = True
        elif not positional and word.startswith("-") and word != "-":
            name, equals, inline = word.partition("=")
            if name in _VALUE_OPTIONS:
                if name in seen:
                    raise _LineError(f"{name} is given twice")
                seen.add(name)
                if equals:
                    value = inline
                elif index + 1 < len(argv):
                    index += 1
                    value = argv[index]
                else:
                    raise _LineError(f"{name} needs a value")
                if name == "--bucket-ms":
                    options.bucket_ns = _bucket_ns(value)
                elif name == "--max-steps":
                    options.max_steps = _plain_int(name, value, 0, 1_000_000)
                elif name == "--max-workers":
                    options.max_workers = _plain_int(name, value, 0, 1_000_000)
                elif name == "--min-window-periods":
                    options.min_window_periods = _plain_int(name, value, 1, 10_000)
                else:
                    options.scheduler_slack_usec = _plain_int(name, value, 0, 10_000_000)
            elif word in _FLAG_OPTIONS:
                canonical = "--help" if word in ("--help", "-h") else word
                if canonical in seen:
                    raise _LineError(f"{canonical} is given twice")
                seen.add(canonical)
                if canonical == "--help":
                    options.help = True
                elif canonical == "--check-bandwidth":
                    options.check_bandwidth = True
            elif name in _FLAG_OPTIONS:
                raise _LineError(f"{name} takes no value")
            else:
                raise _LineError(f"unknown argument {word!r}; --help names the whole line")
        elif not word:
            raise _LineError("a log path is empty")
        else:
            options.logs.append(word)
        index += 1
    if not options.logs and not options.help:
        raise _LineError("at least one guest JSONL log is required")
    return options


def _shown(text: str) -> str:
    """``text`` with each lone surrogate in literal ``\\udcXX`` spelling.

    Names from the operating system arrive surrogateescaped when they
    aren't UTF-8, and a strict JSON caller can't read that back.
    """

    return "".join(
        f"\\u{ord(char):04x}" if 0xD800 <= ord(char) <= 0xDFFF else char for char in text
    )


def _write(descriptor: int, data: bytes) -> OSError | None:
    while data:
        try:
            written = os.write(descriptor, data)
        except OSError as error:
            return error
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _note(message: str) -> None:
    """Best effort stderr that can't block an ending already decided."""

    data = (_shown(message) + "\n").encode("utf-8", "backslashreplace")
    try:
        _, writable, _ = select.select([], [2], [], 0)
    except (OSError, ValueError):
        return
    if writable:
        _write(2, data[:4096])


def _emit(text: str, what: str) -> bool:
    failure = _write(1, text.encode("utf-8", "backslashreplace"))
    if failure is None:
        return True
    _note(f"cpu_footprint_analysis: cannot write {what} to stdout: {failure}")
    return False


def _json_document(value: object) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False) + "\n"


def _refuse(message: str) -> int:
    message = _shown(message)[:1000]
    written = _emit(
        _json_document(
            {"schema": "cpu-footprint-error/v1", "errors": [message], "exit_code": 2}
        ),
        "the error document",
    )
    _note(f"cpu_footprint_analysis: {message}")
    # An answer that couldn't be written is exit 1, the code a broken
    # pipe always left here, rather than a refusal nobody received.
    return 2 if written else 1


def _main(argv: list[str]) -> int:
    try:
        options = _parse(argv)
    except _LineError as error:
        return _refuse(str(error))
    if options.help:
        return 0 if _emit(HELP, "the help") else 1
    try:
        events = load_events([Path(raw) for raw in options.logs])
        stats = analyze(events, bucket_ns=options.bucket_ns)
        verdict = check_limits(
            stats, max_steps=options.max_steps, max_workers=options.max_workers
        )
        bandwidth = (
            check_cgroup_bandwidth(
                events,
                min_window_periods=options.min_window_periods,
                scheduler_slack_usec=options.scheduler_slack_usec,
            )
            if options.check_bandwidth
            else None
        )
    except (OSError, ValueError) as error:
        return _refuse(str(error))
    output: dict[str, object] = {
        "footprint": stats.to_object(),
        "limits": verdict.to_object(),
    }
    if bandwidth is not None:
        output["bandwidth"] = bandwidth.to_object()
    if not _emit(_json_document(output), "the report"):
        return 1
    return 0 if verdict.ok and (bandwidth is None or bandwidth.ok) else 1


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)

    def interrupted(signum: int, _frame: object) -> None:
        raise _Interrupted(signum)

    previous_term = signal.getsignal(signal.SIGTERM)
    previous_int = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        # The refusal document sits inside this try as well as the
        # report, so a signal blocked on any final document earns the
        # same ending rather than a traceback from an except handler.
        return _main(words)
    except _Interrupted as stop:
        _note(f"cpu_footprint_analysis: interrupted by signal {stop.signum}; no report stands")
        return 128 + stop.signum
    finally:
        signal.signal(signal.SIGTERM, previous_term)
        signal.signal(signal.SIGINT, previous_int)


if __name__ == "__main__":
    raise SystemExit(main())
