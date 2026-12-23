#!/usr/bin/env python3
"""Render deterministic, dependency-free charts from dagrun profiling data.

``speedup`` reads a dagrun ``scaling_model_*.json`` document. ``timeline``
reads a dagrun interval-profile CSV. Its fixed columns are validated before
any rows are selected; sweep metadata may follow the fixed prefix, though a
later column can't repeat an earlier name and shadow it.

The SVGs are intentionally plain, static XML: they remain reviewable in a
diff, render without JavaScript, and require no plotting package. Optional CSV
outputs contain the exact points sent to the renderer.

Both outputs land together or not at all, as far as two renames allow. The
input is judged and the chart rendered in memory first, each output is staged
complete in its own directory beside a hard link to what it replaces, and
only then do the renames happen; a failure between them puts the first one
back, and a rollback that fails says the outputs are partial and names the
backup it left. One file can't hold two roles, however it's spelled, a
symlink or FIFO isn't an output, and missing output directories aren't
created. The text form stays silent on success, because that's the shape its
callers read, while ``--json`` prints one ``dagrun-profile-chart/v1``
document naming the outputs and the points behind them. There's no ``adv``
and no ``-C``: two charts over files the caller names don't need a tier or a
project.

    python3 scripts/dagrun_profile_chart.py speedup \
        --model .dagrun/profiles/scaling_model_MACHINE_CONTAINER.json \
        --step build.app --output build-speedup.svg --csv-out build-speedup.csv
    python3 scripts/dagrun_profile_chart.py --json timeline \
        --trace .dagrun/profiles/traces/RUN_ID.csv \
        --step build.app --output build-timeline.svg

Exit 0 means the outputs the line named are the chart it asked for. Exit 1
means the input, the data or an output couldn't be judged or written, with
the outputs as they were unless the refusal says otherwise -- a partial
pair, or a chart that landed beside a staging file that couldn't be
removed. A bad command line, one file in two roles and output that can't
be written are exit 2, the help included, and an interrupt is 130, saying
what the outputs look like wherever it arrived.
"""

from __future__ import annotations

import argparse
import csv
import html
import io
import json
import math
import os
import re
import secrets
import stat
import sys
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn, TextIO, TypeAlias


PROG = "dagrun-profile-chart"
SVG_WIDTH = 1000
SVG_HEIGHT = 620
#: Widths and thread counts are counts of things a host runs, and the
#: producers write them as ordinary integers. A value past this isn't a
#: wider machine; it's corruption the renderer used to meet as an
#: OverflowError, or worse, as ``inf`` coordinates in a chart it called
#: a success.
_MAX_WIDTH = 2**31 - 1
#: Byte counts and sample indices keep the signed 64-bit range their
#: counters have.
_MAX_COUNT = 2**63 - 1
#: Seconds, cores and speedups. 1e15 seconds is thirty million years, so
#: the bound only refuses magnitudes whose ceilings and ratios wouldn't
#: stay finite; a derived ratio is judged finite in its own right.
_MAX_MEASUREMENT = 1e15
#: A refusal is bounded, so one very long word can't size the report.
_MAX_REFUSAL = 2000
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")
#: The plain decimal the producers write (``:.3f``, ``:.6f``, ``:.4f``),
#: with an exponent allowed for older or hand-written files. Python's
#: wider spellings -- underscores, another script's digits, spaces,
#: ``inf`` -- are corruption here rather than numbers.
_DECIMAL = re.compile(
    r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?")
_UNSIGNED = re.compile(r"[0-9]+")

JsonValue: TypeAlias = (
    "str | int | float | bool | None | list[JsonValue] | dict[str, JsonValue]")


class _Interrupted(RuntimeError):
    """An interrupt that knows what the outputs look like now."""


class ChartDataError(ValueError):
    """Input cannot identify one well-formed chart series."""


@dataclass(frozen=True)
class SpeedupPoint:
    inner_jobs: int
    speedup: float
    cpu_s: float | None
    peak_bytes: int | None


@dataclass(frozen=True)
class SpeedupSeries:
    step: str
    baseline_inner_jobs: int
    recommended_inner_jobs: int
    regression_inner_jobs: int | None
    points: tuple[SpeedupPoint, ...]


@dataclass(frozen=True)
class TimelinePoint:
    sample_index: int
    sample_kind: str
    elapsed_s: float
    interval_s: float
    effective_cores: float
    inner_jobs: int
    thread_count: int | None


@dataclass(frozen=True)
class TimelineSeries:
    step: str
    inner_jobs: int
    points: tuple[TimelinePoint, ...]


# The prefix this chart needs, deliberately not the whole current trace schema: memory
# columns and sweep provenance follow it, and a trace written before them must still load.
TIMELINE_COLUMNS = (
    "timestamp",
    "machine_id",
    "container_class",
    "git_sha",
    "outer_jobs",
    "profile_base_sha",
    "enforcement_kind",
    "runner_name",
    "run_id",
    "step",
    "inner_jobs",
    "sample_index",
    "sample_kind",
    "elapsed_s",
    "interval_s",
    "cpu_usage_s",
    "user_s",
    "sys_s",
    "effective_cores",
    "user_cores",
    "system_cores",
    "throttled_s",
    "interval_throttled_s",
    "thread_count",
)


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
    """``text`` in quotes for a refusal, its raw bytes still raw.

    Every path, step and value a refusal names goes through here, so an
    escape sequence in a file name doesn't reach the terminal as one.
    """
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
    """Best effort: a stderr that can't be written doesn't move an exit
    the chart already earned, in either direction. An interrupt still
    propagates, for the caller reporting the exit to turn into 130."""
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
    return _stdout(json.dumps(shown, sort_keys=True, allow_nan=False) + "\n", what)


def _refusal_text(message: str) -> str:
    shown = _shown(message)
    return shown if len(shown) <= _MAX_REFUSAL else shown[:_MAX_REFUSAL - 3] + "..."


def _error_document(message: str, exit_code: int) -> bool:
    """The error document for a message ``_refusal_text`` already showed.

    One pass, not two: showing it again would treat the first pass's
    escapes as literal text naming an escape, so stderr and the
    document would carry different words for the same raw byte.
    """
    return _emit(
        {"schema": "dagrun-profile-chart-error/v1", "message": message,
         "exit_code": exit_code},
        "the error document", already_shown=True)


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape. A line the
    parser finished keeps an abbreviation instead: main passes what
    argparse actually parsed for the contradictions it judges itself.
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
        try:
            written = _stdout(self.format_help(), "the help")
        except KeyboardInterrupt:
            try:
                _stderr(f"{PROG}: interrupted while writing the help, so "
                        "nothing was written\n")
            except KeyboardInterrupt:
                pass
            raise SystemExit(130) from None
        if not written:
            raise SystemExit(2)

    def error(self, message: str, as_json: bool | None = None) -> NoReturn:
        message = _refusal_text(message)
        interrupted = False
        if _json_in_argv(self.words) if as_json is None else as_json:
            try:
                _error_document(message, 2)
            except KeyboardInterrupt:
                # No second document after a partial one; stderr below
                # still carries the refusal itself.
                interrupted = True
        try:
            _stderr(self.format_usage())
            _stderr(f"{self.prog}: error: {message}\n")
            if interrupted:
                _stderr(f"{PROG}: interrupted while writing the error "
                        "document, so nothing was written\n")
        except KeyboardInterrupt:
            raise SystemExit(130) from None
        raise SystemExit(130 if interrupted else 2)


class _Once(argparse.Action):
    """A scalar option somebody may name once.

    Argparse would otherwise let the last ``--step`` or ``--output`` win
    in silence, which is how a chart of one step lands in the file
    somebody named for another.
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


def _read_input(path: Path) -> str:
    """One regular file's text, judged on the descriptor that was opened.

    The open doesn't block and the shape is read from the descriptor, so
    a FIFO can't hang the run the way a plain read did, and a path that
    changed between a caller's stat and this open is judged as what it
    is now. Inputs may be symlinks; only the outputs refuse them.
    """
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as exc:
        raise OSError(f"cannot read {_quoted(str(path))}: {_os_error(exc)}") from exc
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise OSError(f"{_quoted(str(path))} is not a regular file")
        chunks: list[bytes] = []
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            chunks.append(chunk)
    except OSError as exc:
        if "regular file" in str(exc):
            raise
        raise OSError(f"cannot read {_quoted(str(path))}: {_os_error(exc)}") from exc
    finally:
        os.close(fd)
    try:
        return b"".join(chunks).decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ChartDataError(f"{_quoted(str(path))} is not UTF-8: {exc}") from exc


def _chartable_text(value: str, where: str) -> str:
    """Text the SVG and the CSV can carry as itself.

    Ordinary Unicode is fine. Controls and the characters XML 1.0
    refuses aren't: a step carrying one used to produce an SVG no XML
    parser would open, at exit 0, or a UnicodeEncodeError for a lone
    surrogate. Only the selected series is judged this way, so a
    neighbour's name can't refuse a chart that doesn't draw it.
    """
    for char in value:
        code = ord(char)
        if code < 0x20 or 0x7F <= code <= 0x9F or 0xD800 <= code <= 0xDFFF \
                or code in (0xFFFE, 0xFFFF):
            raise ChartDataError(
                f"{where} carries a character a chart can't carry "
                f"(U+{code:04X} in {_quoted(value)})")
    return value


def _as_object(value: object, where: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise ChartDataError(f"{where} must be an object")
    return {str(key): item for key, item in value.items()}


def _required_string(data: Mapping[str, object], key: str, where: str) -> str:
    value = data.get(key)
    if not isinstance(value, str) or not value:
        raise ChartDataError(f"{where}.{key} must be a non-empty string")
    return value


def _required_int(data: Mapping[str, object], key: str, where: str, *,
                  minimum: int, maximum: int = _MAX_WIDTH) -> int:
    value = data.get(key)
    if isinstance(value, bool) or not isinstance(value, int) \
            or not minimum <= value <= maximum:
        raise ChartDataError(
            f"{where}.{key} must be an integer between {minimum} and {maximum}")
    return value


def _optional_int(data: Mapping[str, object], key: str, where: str, *,
                  minimum: int, maximum: int = _MAX_WIDTH) -> int | None:
    value = data.get(key)
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int) \
            or not minimum <= value <= maximum:
        raise ChartDataError(
            f"{where}.{key} must be null or an integer between "
            f"{minimum} and {maximum}")
    return value


def _finite_number(value: object, where: str, *, minimum: float) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float, str)):
        raise ChartDataError(f"{where} must be a finite number >= {minimum:g}")
    if isinstance(value, str):
        if _DECIMAL.fullmatch(value) is None:
            raise ChartDataError(
                f"{where} is not a plain decimal number ({_quoted(value)})")
        result = float(value)
    elif isinstance(value, int):
        # Judged before the conversion: float(10**400) is an
        # OverflowError, not a number this chart can refuse by name.
        if not -_MAX_MEASUREMENT <= value <= _MAX_MEASUREMENT:
            raise ChartDataError(
                f"{where} must be a finite number between {minimum:g} "
                f"and {_MAX_MEASUREMENT:g}")
        result = float(value)
    else:
        result = value
    if not math.isfinite(result) or not minimum <= result <= _MAX_MEASUREMENT:
        raise ChartDataError(
            f"{where} must be a finite number between {minimum:g} "
            f"and {_MAX_MEASUREMENT:g}")
    return 0.0 if result == 0.0 else result


def _optional_number(
    data: Mapping[str, object], key: str, where: str, *, minimum: float
) -> float | None:
    value = data.get(key)
    if value is None:
        return None
    return _finite_number(value, f"{where}.{key}", minimum=minimum)


def _optional_nonnegative_int(
    data: Mapping[str, object], key: str, where: str
) -> int | None:
    value = data.get(key)
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, int) \
            or not 0 <= value <= _MAX_COUNT:
        raise ChartDataError(
            f"{where}.{key} must be null or an integer between 0 and {_MAX_COUNT}")
    return value


def _reject_json_constant(token: str) -> object:
    raise ChartDataError(f"model contains non-finite JSON constant {_quoted(token)}")


def load_speedup_series(path: Path, step: str) -> SpeedupSeries:
    """Load exactly one step's speedup curve from a scaling-model document."""
    shown = _quoted(str(path))

    def no_duplicates(pairs: list[tuple[str, object]]) -> dict[str, object]:
        # A repeated key used to stand last in silence, so a model
        # could name one step and chart another.
        seen: dict[str, object] = {}
        for key, item in pairs:
            if key in seen:
                raise ChartDataError(f"{shown}: duplicate JSON key {_quoted(key)}")
            seen[key] = item
        return seen

    try:
        raw: object = json.loads(
            _read_input(path), parse_constant=_reject_json_constant,
            object_pairs_hook=no_duplicates,
        )
    except ChartDataError:
        # A duplicate key and a non-finite constant keep their own
        # words; both are ValueErrors underneath.
        raise
    except json.JSONDecodeError as exc:
        raise ChartDataError(f"{shown}: invalid JSON: {exc}") from exc
    except ValueError as exc:
        # The loader's own limits, an integer past the conversion
        # limit in a selected entry or an ignored field alike. That
        # arrived as a traceback with no error document, which is the
        # shape this command line exists to remove.
        raise ChartDataError(f"{shown}: invalid JSON: {exc}") from exc
    except RecursionError as exc:
        raise ChartDataError(
            f"{shown}: JSON is nested too deeply to judge") from exc
    document = _as_object(raw, shown)
    steps_raw = document.get("steps")
    if not isinstance(steps_raw, list):
        raise ChartDataError(f"{shown}: top-level 'steps' must be a list")

    entries: list[tuple[int, dict[str, object]]] = []
    known_steps: list[str] = []
    for index, item in enumerate(steps_raw):
        entry = _as_object(item, f"{shown}: steps[{index}]")
        tag = _required_string(entry, "step", f"{shown}: steps[{index}]")
        known_steps.append(tag)
        if tag == step:
            entries.append((index, entry))
    if not entries:
        known = ", ".join(_quoted(tag) for tag in sorted(set(known_steps))) or "(none)"
        raise ChartDataError(f"{shown}: no model for step {_quoted(step)}; available steps: {known}")
    if len(entries) != 1:
        raise ChartDataError(
            f"{shown}: found {len(entries)} model entries for step {_quoted(step)}; selection is ambiguous"
        )

    _chartable_text(step, f"{shown}: step")
    index, entry = entries[0]
    where = f"{shown}: steps[{index}]"
    baseline = _required_int(entry, "baseline_inner_jobs", where, minimum=1)
    recommended = _required_int(entry, "recommended_inner_jobs", where, minimum=1)
    regression = _optional_int(entry, "regression_inner_jobs", where, minimum=1)
    levels_raw = entry.get("levels")
    if not isinstance(levels_raw, list) or not levels_raw:
        raise ChartDataError(f"{where}.levels must be a non-empty list")

    points: list[SpeedupPoint] = []
    seen_widths: set[int] = set()
    for level_index, item in enumerate(levels_raw):
        level_where = f"{where}.levels[{level_index}]"
        level = _as_object(item, level_where)
        width = _required_int(level, "inner_jobs", level_where, minimum=1)
        if width in seen_widths:
            raise ChartDataError(f"{where}.levels has duplicate inner_jobs={width}")
        seen_widths.add(width)
        points.append(
            SpeedupPoint(
                inner_jobs=width,
                speedup=_finite_number(level.get("speedup"), f"{level_where}.speedup", minimum=0.0),
                cpu_s=_optional_number(level, "cpu_s", level_where, minimum=0.0),
                peak_bytes=_optional_nonnegative_int(level, "peak_bytes", level_where),
            )
        )
    points.sort(key=lambda point: point.inner_jobs)
    if baseline not in seen_widths:
        raise ChartDataError(f"{where}.baseline_inner_jobs={baseline} has no level")
    if recommended not in seen_widths:
        raise ChartDataError(f"{where}.recommended_inner_jobs={recommended} has no level")
    if regression is not None and regression not in seen_widths:
        raise ChartDataError(f"{where}.regression_inner_jobs={regression} has no level")
    return SpeedupSeries(step, baseline, recommended, regression, tuple(points))


def _csv_cell(row: Mapping[str, str | None], key: str, row_number: int) -> str:
    """One text cell, trimmed: a step or a run name with a stray space
    around it is still that name."""
    value = row.get(key)
    if value is None or not value.strip():
        raise ChartDataError(f"trace row {row_number}: {key} is missing")
    return value.strip()


def _csv_number_cell(
    row: Mapping[str, str | None], key: str, row_number: int
) -> str:
    """One numeric cell exactly as written.

    Numbers aren't trimmed the way text is. The producers write plain
    decimals and unsigned integers, so ``" 1.0 "`` is corruption the
    same way an underscore is, rather than a number with decoration.
    Only an exactly empty cell is missing.
    """
    value = row.get(key)
    if value is None or value == "":
        raise ChartDataError(f"trace row {row_number}: {key} is missing")
    return value


def _csv_float(
    row: Mapping[str, str | None], key: str, row_number: int, *, minimum: float
) -> float:
    value = _csv_number_cell(row, key, row_number)
    if _DECIMAL.fullmatch(value) is None:
        raise ChartDataError(
            f"trace row {row_number}: {key} is not a plain decimal number "
            f"({_quoted(value)})")
    parsed = float(value)
    if not math.isfinite(parsed) or not minimum <= parsed <= _MAX_MEASUREMENT:
        raise ChartDataError(
            f"trace row {row_number}: {key} must be a finite number "
            f"between {minimum:g} and {_MAX_MEASUREMENT:g}"
        )
    return 0.0 if parsed == 0.0 else parsed


def _csv_int(row: Mapping[str, str | None], key: str, row_number: int, *,
             minimum: int, maximum: int = _MAX_WIDTH) -> int:
    value = _csv_number_cell(row, key, row_number)
    if _UNSIGNED.fullmatch(value) is None:
        raise ChartDataError(
            f"trace row {row_number}: {key} is not a plain unsigned integer "
            f"({_quoted(value)})")
    digits = value.lstrip("0") or "0"
    if len(digits) > len(str(maximum)) or not minimum <= int(digits) <= maximum:
        raise ChartDataError(
            f"trace row {row_number}: {key} must be between {minimum} and {maximum}")
    return int(digits)


def _csv_optional_int(
    row: Mapping[str, str | None], key: str, row_number: int, *, minimum: int
) -> int | None:
    value = row.get(key)
    if value is None or value == "":
        return None
    return _csv_int(row, key, row_number, minimum=minimum)


def load_timeline_series(path: Path, step: str) -> TimelineSeries:
    """Load the plottable interval rows from one unambiguous step run."""
    shown = _quoted(str(path))
    reader = csv.reader(io.StringIO(_read_input(path), newline=""))
    try:
        records = [(reader.line_num, row) for row in reader if row]
    except csv.Error as exc:
        raise ChartDataError(f"{shown}: invalid CSV: {exc}") from exc
    if not records:
        raise ChartDataError(f"{shown}: trace has no header")
    fieldnames = tuple(records[0][1])

    actual_prefix = fieldnames[: len(TIMELINE_COLUMNS)]
    if actual_prefix != TIMELINE_COLUMNS:
        expected = ",".join(TIMELINE_COLUMNS)
        actual = ",".join(_quoted(name) for name in fieldnames) or "(none)"
        raise ChartDataError(
            f"{shown}: unexpected trace columns; expected fixed prefix "
            f"{expected}; got {actual}"
        )
    # Memory columns and a sweep tail may follow the prefix, but no name
    # may repeat. DictReader let a suffix column called "step" shadow
    # the fixed one, so the chart selected rows by a column nobody
    # validated and reported the real step as missing.
    repeated = sorted({name for name in fieldnames if fieldnames.count(name) > 1})
    if repeated:
        raise ChartDataError(
            f"{shown}: trace columns repeat "
            f"{', '.join(_quoted(name) for name in repeated)}; a later column "
            "can't shadow an earlier one")
    if any(not name for name in fieldnames):
        raise ChartDataError(f"{shown}: trace columns carry an empty name")

    selected: list[tuple[int, Mapping[str, str | None]]] = []
    known_steps: set[str] = set()
    for row_number, cells in records[1:]:
        if len(cells) != len(fieldnames):
            raise ChartDataError(
                f"trace row {row_number}: {len(cells)} cells for "
                f"{len(fieldnames)} columns")
        row: dict[str, str | None] = dict(zip(fieldnames, cells))
        raw_tag = row.get("step")
        if raw_tag is None or not raw_tag.strip():
            raise ChartDataError(f"trace row {row_number}: step is missing")
        tag = raw_tag.strip()
        known_steps.add(tag)
        if tag == step:
            selected.append((row_number, row))
    if not selected:
        known = ", ".join(_quoted(tag) for tag in sorted(known_steps)) or "(none)"
        raise ChartDataError(
            f"{shown}: no trace rows for step {_quoted(step)}; "
            f"available steps: {known}")
    _chartable_text(step, f"{shown}: step")

    run_ids = {_csv_cell(row, "run_id", row_number) for row_number, row in selected}
    if len(run_ids) != 1:
        rendered = ", ".join(_quoted(run_id) for run_id in sorted(run_ids))
        raise ChartDataError(
            f"{shown}: step {_quoted(step)} has multiple run_id values ({rendered}); selection is ambiguous"
        )

    points: list[TimelinePoint] = []
    widths: set[int] = set()
    for row_number, selected_row in selected:
        width = _csv_int(selected_row, "inner_jobs", row_number, minimum=1)
        widths.add(width)
        interval_cell = selected_row.get("interval_s")
        effective_cell = selected_row.get("effective_cores")
        if interval_cell in (None, "") or effective_cell in (None, ""):
            continue
        sample_kind = _chartable_text(
            _csv_cell(selected_row, "sample_kind", row_number),
            f"trace row {row_number}: sample_kind")
        interval_s = _csv_float(selected_row, "interval_s", row_number, minimum=0.0)
        if interval_s <= 0.0:
            raise ChartDataError(f"trace row {row_number}: interval_s must be > 0")
        points.append(
            TimelinePoint(
                sample_index=_csv_int(selected_row, "sample_index", row_number,
                                      minimum=0, maximum=_MAX_COUNT),
                sample_kind=sample_kind,
                elapsed_s=_csv_float(selected_row, "elapsed_s", row_number, minimum=0.0),
                interval_s=interval_s,
                effective_cores=_csv_float(
                    selected_row, "effective_cores", row_number, minimum=0.0
                ),
                inner_jobs=width,
                thread_count=_csv_optional_int(
                    selected_row, "thread_count", row_number, minimum=0
                ),
            )
        )
    if len(widths) != 1:
        rendered = ", ".join(str(width) for width in sorted(widths))
        raise ChartDataError(
            f"{shown}: step {_quoted(step)} has multiple inner_jobs values ({rendered}); selection is ambiguous"
        )
    if not points:
        raise ChartDataError(
            f"{shown}: step {_quoted(step)} has no rows with numeric interval_s and effective_cores"
        )

    for previous, current in zip(points, points[1:]):
        if current.elapsed_s <= previous.elapsed_s:
            raise ChartDataError(
                f"{shown}: elapsed_s must increase strictly within step {_quoted(step)}"
            )
        if current.sample_index <= previous.sample_index:
            raise ChartDataError(
                f"{shown}: sample_index must increase strictly within step {_quoted(step)}"
            )
    return TimelineSeries(step=step, inner_jobs=next(iter(widths)), points=tuple(points))


def _escape(text: object) -> str:
    return html.escape(str(text), quote=True)


def _number_text(value: float) -> str:
    """A float in the shortest spelling that reads back as itself.

    ``.12g`` made the CSV disagree with the JSON beside it on
    producer-shaped input alone -- CPU work of 8.001 and 10.123 gives
    a growth the compact form can't hold -- and it made the CSV less
    than the exact series the SVG was drawn from. ``repr`` is what
    the JSON writer uses too, so the points can't drift between the
    documents.
    """
    return repr(value)


def _axis_text(value: float) -> str:
    if abs(value) >= 100.0:
        return f"{value:.0f}"
    if abs(value) >= 10.0:
        return f"{value:.1f}".rstrip("0").rstrip(".")
    return f"{value:.2f}".rstrip("0").rstrip(".")


def _ratio(numerator: float | int, denominator: float | int, where: str) -> float:
    """One derived number, finite or refused by name.

    The inputs are bounded, but a ratio of two bounded measurements
    doesn't have to be: CPU work of 1e-308 seconds at the baseline made
    the growth beside it ``inf``, which the SVG and the CSV both
    published as a chart.
    """
    try:
        result = numerator / denominator
    except OverflowError as exc:
        raise ChartDataError(f"{where} is too large to chart") from exc
    if not math.isfinite(result):
        raise ChartDataError(f"{where} is too large to chart")
    return result


def _cpu_growth(point: SpeedupPoint, baseline_cpu: float | None) -> float | None:
    if point.cpu_s is None or baseline_cpu is None or baseline_cpu <= 0.0:
        return None
    return _ratio(point.cpu_s, baseline_cpu,
                  f"CPU growth at inner_jobs={point.inner_jobs}")


def _nice_ceiling(value: float) -> float:
    if not math.isfinite(value):
        raise ChartDataError("a chart ceiling is too large to chart")
    if value <= 0.0:
        return 1.0
    magnitude = 10.0 ** math.floor(math.log10(value))
    normalized = value / magnitude
    for candidate in (1.0, 2.0, 5.0, 10.0):
        if normalized <= candidate:
            return candidate * magnitude
    return 10.0 * magnitude


def _polyline(points: Sequence[tuple[float, float]]) -> str:
    return " ".join(f"{x:.2f},{y:.2f}" for x, y in points)


def _step_path(points: Sequence[tuple[float, float]]) -> str:
    if not points:
        return ""
    commands = [f"M {points[0][0]:.2f} {points[0][1]:.2f}"]
    for x_value, y_value in points[1:]:
        commands.append(f"H {x_value:.2f} V {y_value:.2f}")
    return " ".join(commands)


def _interval_path(segments: Sequence[tuple[float, float, float]]) -> str:
    """Draw each measured interval over the time window that produced its rate."""
    commands: list[str] = []
    previous_end: float | None = None
    for start, end, y_value in segments:
        if previous_end is None or not math.isclose(start, previous_end, abs_tol=0.01):
            commands.append(f"M {start:.2f} {y_value:.2f}")
        else:
            commands.append(f"V {y_value:.2f}")
        commands.append(f"H {end:.2f}")
        previous_end = end
    return " ".join(commands)


def _base_svg(title: str, description: str, body: Sequence[str]) -> str:
    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        (
            f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SVG_WIDTH} {SVG_HEIGHT}" '
            'role="img" aria-labelledby="chart-title chart-desc">'
        ),
        f'  <title id="chart-title">{_escape(title)}</title>',
        f'  <desc id="chart-desc">{_escape(description)}</desc>',
        "  <style>",
        "    text { font-family: ui-sans-serif, system-ui, sans-serif; fill: #172033; }",
        "    .title { font-size: 22px; font-weight: 700; }",
        "    .subtitle { font-size: 12px; fill: #526077; }",
        "    .axis { stroke: #667085; stroke-width: 1; }",
        "    .grid { stroke: #d7dde8; stroke-width: 1; }",
        "    .tick { font-size: 11px; fill: #526077; }",
        "    .legend { font-size: 12px; }",
        "    .context { font-size: 11px; }",
        "  </style>",
        *body,
        "</svg>",
        "",
    ]
    return "\n".join(lines)


def render_speedup_svg(series: SpeedupSeries) -> str:
    """Render one speedup curve with a clipped ideal line and resource context."""
    left, right, top, bottom = 82.0, 950.0, 84.0, 400.0
    plot_width = right - left
    plot_height = bottom - top
    min_width = min(point.inner_jobs for point in series.points)
    max_width = max(point.inner_jobs for point in series.points)
    log_min = math.log2(min_width)
    log_span = math.log2(max_width) - log_min

    def x_position(width: int) -> float:
        if log_span == 0.0:
            return (left + right) / 2.0
        return left + (math.log2(width) - log_min) / log_span * plot_width

    observed_max = max(point.speedup for point in series.points)
    y_ceiling = _nice_ceiling(max(1.0, observed_max) * 1.12)

    def y_position(value: float) -> float:
        return bottom - min(max(value, 0.0), y_ceiling) / y_ceiling * plot_height

    ideal_raw = [_ratio(point.inner_jobs, series.baseline_inner_jobs,
                        "the ideal speedup") for point in series.points]
    ideal_clipped = [min(value, y_ceiling) for value in ideal_raw]
    ideal_was_clipped = any(raw > clipped for raw, clipped in zip(ideal_raw, ideal_clipped))
    observed_points = [(x_position(point.inner_jobs), y_position(point.speedup)) for point in series.points]
    ideal_points = [
        (x_position(point.inner_jobs), y_position(ideal))
        for point, ideal in zip(series.points, ideal_clipped)
    ]

    body = [
        f'  <text x="{left:.0f}" y="38" class="title">Parallel speedup: {_escape(series.step)}</text>',
        (
            f'  <text x="{left:.0f}" y="59" class="subtitle">'
            "Observed wall-time speedup; widths are spaced by log2(inner_jobs).</text>"
        ),
    ]
    for tick_index in range(6):
        value = y_ceiling * tick_index / 5.0
        y_value = y_position(value)
        body.extend(
            [
                f'  <line x1="{left:.2f}" y1="{y_value:.2f}" x2="{right:.2f}" y2="{y_value:.2f}" class="grid"/>',
                f'  <text x="{left - 10:.2f}" y="{y_value + 4:.2f}" text-anchor="end" class="tick">{_escape(_axis_text(value))}×</text>',
            ]
        )
    body.extend(
        [
            f'  <line x1="{left:.2f}" y1="{top:.2f}" x2="{left:.2f}" y2="{bottom:.2f}" class="axis"/>',
            f'  <line x1="{left:.2f}" y1="{bottom:.2f}" x2="{right:.2f}" y2="{bottom:.2f}" class="axis"/>',
        ]
    )
    for point in series.points:
        x_value = x_position(point.inner_jobs)
        body.extend(
            [
                f'  <line x1="{x_value:.2f}" y1="{bottom:.2f}" x2="{x_value:.2f}" y2="{bottom + 5:.2f}" class="axis"/>',
                f'  <text x="{x_value:.2f}" y="{bottom + 22:.2f}" text-anchor="middle" class="tick">{point.inner_jobs}</text>',
            ]
        )
    body.append(
        f'  <text x="{(left + right) / 2:.2f}" y="{bottom + 43:.2f}" text-anchor="middle" class="tick">inner_jobs (log2 spacing)</text>'
    )
    body.append(
        f'  <polyline data-series="ideal-speedup" data-clipped="{str(ideal_was_clipped).lower()}" points="{_polyline(ideal_points)}" fill="none" stroke="#98a2b3" stroke-width="2" stroke-dasharray="7 5"/>'
    )
    body.append(
        f'  <polyline data-series="observed-speedup" points="{_polyline(observed_points)}" fill="none" stroke="#1769aa" stroke-width="3"/>'
    )
    for point, (x_value, y_value) in zip(series.points, observed_points):
        body.append(
            f'  <circle data-width="{point.inner_jobs}" cx="{x_value:.2f}" cy="{y_value:.2f}" r="4.5" fill="#1769aa" stroke="#ffffff" stroke-width="1.5"/>'
        )

    recommended_x = x_position(series.recommended_inner_jobs)
    body.extend(
        [
            f'  <line data-marker="recommended" x1="{recommended_x:.2f}" y1="{top:.2f}" x2="{recommended_x:.2f}" y2="{bottom:.2f}" stroke="#16825d" stroke-width="2" stroke-dasharray="3 4"/>',
            f'  <text x="{recommended_x:.2f}" y="{top + 15:.2f}" text-anchor="middle" class="legend" fill="#116149">recommended: j{series.recommended_inner_jobs}</text>',
        ]
    )
    if series.regression_inner_jobs is not None:
        regression_x = x_position(series.regression_inner_jobs)
        body.extend(
            [
                f'  <line data-marker="regression" x1="{regression_x:.2f}" y1="{top:.2f}" x2="{regression_x:.2f}" y2="{bottom:.2f}" stroke="#c2413b" stroke-width="2" stroke-dasharray="3 4"/>',
                f'  <text x="{regression_x:.2f}" y="{top + 32:.2f}" text-anchor="middle" class="legend" fill="#9f302b">regression: j{series.regression_inner_jobs}</text>',
            ]
        )
    ideal_label = "Ideal linear (clipped at chart ceiling)" if ideal_was_clipped else "Ideal linear"
    body.extend(
        [
            f'  <line x1="{right - 260:.2f}" y1="55" x2="{right - 225:.2f}" y2="55" stroke="#98a2b3" stroke-width="2" stroke-dasharray="7 5"/>',
            f'  <text x="{right - 215:.2f}" y="59" class="legend">{ideal_label}</text>',
            f'  <line x1="{right - 260:.2f}" y1="35" x2="{right - 225:.2f}" y2="35" stroke="#1769aa" stroke-width="3"/>',
            f'  <text x="{right - 215:.2f}" y="39" class="legend">Observed speedup</text>',
        ]
    )

    by_width = {point.inner_jobs: point for point in series.points}
    context_widths = [series.baseline_inner_jobs, series.recommended_inner_jobs]
    if series.regression_inner_jobs is not None:
        context_widths.append(series.regression_inner_jobs)
    context_widths.append(max_width)
    unique_context = list(dict.fromkeys(context_widths))
    baseline_cpu = by_width[series.baseline_inner_jobs].cpu_s
    panel_y = 468.0
    body.extend(
        [
            f'  <rect data-context="cpu-memory" x="{left:.2f}" y="{panel_y:.2f}" width="{plot_width:.2f}" height="115" rx="5" fill="#f5f7fa" stroke="#d7dde8"/>',
            f'  <text x="{left + 14:.2f}" y="{panel_y + 22:.2f}" class="legend" font-weight="700">CPU-growth / memory context</text>',
        ]
    )
    column_width = (plot_width - 28.0) / len(unique_context)
    for index, width in enumerate(unique_context):
        point = by_width[width]
        x_value = left + 14.0 + index * column_width
        cpu_growth = _cpu_growth(point, baseline_cpu)
        cpu_text = "n/a" if cpu_growth is None else f"{cpu_growth:.2f}× base"
        memory_text = "n/a" if point.peak_bytes is None else f"{_ratio(point.peak_bytes, 1024.0 ** 2, 'peak memory'):.1f} MiB"
        labels: list[str] = []
        if width == series.baseline_inner_jobs:
            labels.append("baseline")
        if width == series.recommended_inner_jobs:
            labels.append("recommended")
        if width == series.regression_inner_jobs:
            labels.append("regression")
        if width == max_width:
            labels.append("widest")
        suffix = f" ({', '.join(labels)})" if labels else ""
        body.extend(
            [
                f'  <text x="{x_value:.2f}" y="{panel_y + 47:.2f}" class="context" font-weight="700">j{width}{_escape(suffix)}</text>',
                f'  <text x="{x_value:.2f}" y="{panel_y + 69:.2f}" class="context">CPU work: {_escape(cpu_text)}</text>',
                f'  <text x="{x_value:.2f}" y="{panel_y + 90:.2f}" class="context">Peak memory: {_escape(memory_text)}</text>',
            ]
        )

    description = (
        f"Observed parallel speedup for {series.step}. Recommended inner_jobs is "
        f"{series.recommended_inner_jobs}. "
        + (
            f"Regression begins at {series.regression_inner_jobs}. "
            if series.regression_inner_jobs is not None
            else "No regression point is recorded. "
        )
        + "A compact panel reports CPU work growth and peak memory."
    )
    return _base_svg(f"Parallel speedup: {series.step}", description, body)


def render_timeline_svg(series: TimelineSeries) -> str:
    """Render achieved cores and requested jobs with thread count on a secondary axis."""
    left, right, top, bottom = 82.0, 910.0, 88.0, 475.0
    plot_width = right - left
    plot_height = bottom - top
    max_elapsed = max(point.elapsed_s for point in series.points)
    if max_elapsed <= 0.0:
        raise ChartDataError(
            f"step {_quoted(series.step)}: elapsed_s never advances beyond zero")
    core_ceiling = _nice_ceiling(
        max(_ratio(series.inner_jobs, 1, "inner_jobs"),
            max(point.effective_cores for point in series.points)) * 1.08
    )
    observed_threads = [
        point.thread_count for point in series.points if point.thread_count is not None
    ]
    thread_ceiling = _nice_ceiling(
        max(1.0, _ratio(max(observed_threads), 1, "thread_count")) * 1.08
        if observed_threads else 1.0
    )

    def x_position(elapsed: float) -> float:
        return left + elapsed / max_elapsed * plot_width

    def core_y(value: float) -> float:
        return bottom - min(max(value, 0.0), core_ceiling) / core_ceiling * plot_height

    def thread_y(value: int) -> float:
        return bottom - min(max(float(value), 0.0), thread_ceiling) / thread_ceiling * plot_height

    core_segments = [
        (
            x_position(max(0.0, point.elapsed_s - point.interval_s)),
            x_position(point.elapsed_s),
            core_y(point.effective_cores),
        )
        for point in series.points
    ]
    threads = [
        (x_position(point.elapsed_s), thread_y(point.thread_count))
        for point in series.points
        if point.thread_count is not None
    ]
    requested_y = core_y(float(series.inner_jobs))
    body = [
        f'  <text x="{left:.0f}" y="38" class="title">Parallelism over time: {_escape(series.step)}</text>',
        f'  <text x="{left:.0f}" y="60" class="subtitle">Interval CPU use, requested inner_jobs, and observed process thread count.</text>',
    ]
    for tick_index in range(6):
        fraction = tick_index / 5.0
        y_value = bottom - fraction * plot_height
        cores_value = core_ceiling * fraction
        threads_value = thread_ceiling * fraction
        body.extend(
            [
                f'  <line x1="{left:.2f}" y1="{y_value:.2f}" x2="{right:.2f}" y2="{y_value:.2f}" class="grid"/>',
                f'  <text x="{left - 10:.2f}" y="{y_value + 4:.2f}" text-anchor="end" class="tick">{_escape(_axis_text(cores_value))}</text>',
                f'  <text x="{right + 10:.2f}" y="{y_value + 4:.2f}" class="tick">{_escape(_axis_text(threads_value))}</text>',
            ]
        )
    body.extend(
        [
            f'  <line x1="{left:.2f}" y1="{top:.2f}" x2="{left:.2f}" y2="{bottom:.2f}" class="axis"/>',
            f'  <line x1="{right:.2f}" y1="{top:.2f}" x2="{right:.2f}" y2="{bottom:.2f}" class="axis"/>',
            f'  <line x1="{left:.2f}" y1="{bottom:.2f}" x2="{right:.2f}" y2="{bottom:.2f}" class="axis"/>',
            f'  <text x="20" y="{(top + bottom) / 2:.2f}" text-anchor="middle" class="tick" transform="rotate(-90 20 {(top + bottom) / 2:.2f})">effective cores</text>',
            f'  <text x="982" y="{(top + bottom) / 2:.2f}" text-anchor="middle" class="tick" transform="rotate(90 982 {(top + bottom) / 2:.2f})">thread count</text>',
        ]
    )
    for tick_index in range(5):
        elapsed = max_elapsed * tick_index / 4.0
        x_value = x_position(elapsed)
        body.extend(
            [
                f'  <line x1="{x_value:.2f}" y1="{bottom:.2f}" x2="{x_value:.2f}" y2="{bottom + 5:.2f}" class="axis"/>',
                f'  <text x="{x_value:.2f}" y="{bottom + 22:.2f}" text-anchor="middle" class="tick">{_escape(_axis_text(elapsed))}</text>',
            ]
        )
    body.append(
        f'  <text x="{(left + right) / 2:.2f}" y="{bottom + 44:.2f}" text-anchor="middle" class="tick">elapsed seconds</text>'
    )
    body.extend(
        [
            f'  <line data-series="requested-inner-jobs" x1="{left:.2f}" y1="{requested_y:.2f}" x2="{right:.2f}" y2="{requested_y:.2f}" stroke="#8f5bd7" stroke-width="2" stroke-dasharray="8 5"/>',
            f'  <path data-series="effective-cores" d="{_interval_path(core_segments)}" fill="none" stroke="#1769aa" stroke-width="3"/>',
            f'  <path data-series="thread-count" d="{_step_path(threads)}" fill="none" stroke="#d97706" stroke-width="2.5"/>',
        ]
    )
    for point, (_start_x, x_value, y_value) in zip(series.points, core_segments):
        body.append(
            f'  <circle data-elapsed-s="{_escape(_number_text(point.elapsed_s))}" cx="{x_value:.2f}" cy="{y_value:.2f}" r="3.5" fill="#1769aa"/>'
        )
    legend_y = 557.0
    body.extend(
        [
            f'  <line x1="{left:.2f}" y1="{legend_y:.2f}" x2="{left + 35:.2f}" y2="{legend_y:.2f}" stroke="#1769aa" stroke-width="3"/>',
            f'  <text x="{left + 44:.2f}" y="{legend_y + 4:.2f}" class="legend">Interval effective cores</text>',
            f'  <line x1="{left + 255:.2f}" y1="{legend_y:.2f}" x2="{left + 290:.2f}" y2="{legend_y:.2f}" stroke="#8f5bd7" stroke-width="2" stroke-dasharray="8 5"/>',
            f'  <text x="{left + 299:.2f}" y="{legend_y + 4:.2f}" class="legend">Requested inner_jobs: {series.inner_jobs}</text>',
            f'  <line x1="{left + 535:.2f}" y1="{legend_y:.2f}" x2="{left + 570:.2f}" y2="{legend_y:.2f}" stroke="#d97706" stroke-width="2.5"/>',
            f'  <text x="{left + 579:.2f}" y="{legend_y + 4:.2f}" class="legend">Thread count (right axis)</text>',
        ]
    )
    description = (
        f"Parallelism trace for {series.step} at requested inner_jobs {series.inner_jobs}. "
        "The blue line is interval effective CPU cores, the dashed purple line is requested "
        "inner_jobs, and the orange line is thread count on the right axis."
    )
    return _base_svg(f"Parallelism over time: {series.step}", description, body)



def _speedup_rows(series: SpeedupSeries) -> list[dict[str, JsonValue]]:
    """The exact points, once, for the CSV and the JSON document alike."""
    observed_max = max(point.speedup for point in series.points)
    y_ceiling = _nice_ceiling(max(1.0, observed_max) * 1.12)
    baseline = [point for point in series.points
                if point.inner_jobs == series.baseline_inner_jobs]
    if len(baseline) != 1:
        raise ChartDataError(
            f"baseline_inner_jobs={series.baseline_inner_jobs} has no level")
    baseline_cpu = baseline[0].cpu_s
    return [
        {
            "inner_jobs": point.inner_jobs,
            "speedup": point.speedup,
            "ideal_speedup": min(
                _ratio(point.inner_jobs, series.baseline_inner_jobs,
                       "the ideal speedup"), y_ceiling),
            "cpu_s": point.cpu_s,
            "cpu_growth": _cpu_growth(point, baseline_cpu),
            "peak_bytes": point.peak_bytes,
            "recommended": point.inner_jobs == series.recommended_inner_jobs,
            "regression": point.inner_jobs == series.regression_inner_jobs,
        }
        for point in series.points
    ]


def _timeline_rows(series: TimelineSeries) -> list[dict[str, JsonValue]]:
    return [
        {
            "inner_jobs": point.inner_jobs,
            "sample_index": point.sample_index,
            "sample_kind": point.sample_kind,
            "elapsed_s": point.elapsed_s,
            "interval_s": point.interval_s,
            "effective_cores": point.effective_cores,
            "thread_count": point.thread_count,
        }
        for point in series.points
    ]


def _csv_text(step: str, columns: tuple[str, ...],
              rows: list[dict[str, JsonValue]]) -> str:
    handle = io.StringIO(newline="")
    writer = csv.writer(handle, lineterminator="\n")
    writer.writerow(("step", *columns))
    for row in rows:
        cells: list[object] = [step]
        for column in columns:
            value = row[column]
            if value is None:
                cells.append("")
            elif isinstance(value, bool):
                cells.append(str(value).lower())
            elif isinstance(value, float):
                cells.append(_number_text(value))
            else:
                cells.append(value)
        writer.writerow(cells)
    return handle.getvalue()


_SPEEDUP_COLUMNS = ("inner_jobs", "speedup", "ideal_speedup", "cpu_s",
                    "cpu_growth", "peak_bytes", "recommended", "regression")
_TIMELINE_CSV_COLUMNS = ("inner_jobs", "sample_index", "sample_kind",
                         "elapsed_s", "interval_s", "effective_cores",
                         "thread_count")


@dataclass
class _Output:
    label: str
    path: Path
    data: bytes
    temporary: Path | None = None
    backup: Path | None = None
    identity: tuple[int, int] | None = None
    staged_identity: tuple[int, int] | None = None
    mode: int | None = None


def _judge_destination(output: _Output) -> None:
    """What stands where one output goes, before anything is staged."""
    parent = output.path.parent
    try:
        found_parent = os.stat(parent)
    except OSError as exc:
        raise OSError(
            f"{output.label} directory {_quoted(str(parent))} can't be used: "
            f"{_os_error(exc)}; directories aren't created, and nothing "
            "was written") from exc
    if not stat.S_ISDIR(found_parent.st_mode):
        raise OSError(
            f"{output.label} directory {_quoted(str(parent))} is not a "
            "directory; nothing was written")
    try:
        found = os.lstat(output.path)
    except FileNotFoundError:
        return
    except OSError as exc:
        raise OSError(
            f"cannot judge {output.label} {_quoted(str(output.path))}: "
            f"{_os_error(exc)}; nothing was written") from exc
    if stat.S_ISLNK(found.st_mode):
        raise OSError(
            f"{output.label} {_quoted(str(output.path))} is a symlink, so "
            "the chart won't write through it or replace it; nothing "
            "was written")
    if not stat.S_ISREG(found.st_mode):
        raise OSError(
            f"{output.label} {_quoted(str(output.path))} is not a regular "
            "file; nothing was written")
    output.identity = (found.st_dev, found.st_ino)
    # The permission bits alone. Carrying the special bits would make
    # a setuid output into a setuid SVG, where a plain in-place write
    # clears that bit itself.
    output.mode = stat.S_IMODE(found.st_mode) & 0o777


def _scratch_path(parent: Path, suffix: str) -> Path:
    # Short on purpose: a name built from the destination's own could
    # pass NAME_MAX where the destination itself only just fits.
    return parent / f".dagrun-chart-{os.getpid()}-{secrets.token_hex(8)}{suffix}"


def _stage(output: _Output) -> None:
    """One output complete in its own directory, still not published.

    The directory is what makes the rename atomic and what proves the
    write can happen at all. A new file takes the umask's mode the way
    a plain write would, and a file that's already there keeps its own
    permission bits. The scratch name is recorded before the syscall
    that creates it, because an interrupt can arrive just after the
    open lands, and a name nobody recorded is a file nobody removes.
    """
    for _attempt in range(100):
        output.temporary = _scratch_path(output.path.parent, ".tmp")
        try:
            fd = os.open(output.temporary,
                         os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o666)
        except FileExistsError:
            output.temporary = None
            continue
        except OSError:
            output.temporary = None
            raise
        break
    else:  # pragma: no cover - a hundred random names all taken
        raise OSError("cannot find a staging name that isn't taken")
    try:
        found = os.fstat(fd)
        output.staged_identity = (found.st_dev, found.st_ino)
        data = output.data
        while data:
            written = os.write(fd, data)
            if written <= 0:
                raise OSError("the write made no progress")
            data = data[written:]
        if output.mode is not None:
            os.fchmod(fd, output.mode)
        os.fsync(fd)
    finally:
        os.close(fd)


def _take_backup(output: _Output) -> None:
    """A hard link to what one output replaces, recorded first.

    An interrupt just after ``os.link`` returns used to leave the
    backup unnamed, since the path was only stored once the call came
    back cleanly. A name somebody else already took isn't ours to
    remove, so that attempt starts over with another name.
    """
    for _attempt in range(100):
        output.backup = _scratch_path(output.path.parent, ".bak")
        try:
            os.link(output.path, output.backup)
        except FileExistsError:
            output.backup = None
            continue
        except OSError:
            output.backup = None
            raise
        return
    raise OSError("cannot find a backup name that isn't taken")  # pragma: no cover


def _recheck(output: _Output) -> None:
    """The destination is still what the preflight judged."""
    try:
        found = os.lstat(output.path)
    except FileNotFoundError:
        if output.identity is None:
            return
        raise OSError(
            f"{output.label} {_quoted(str(output.path))} left while the "
            "chart was being staged")
    if output.identity is None or not stat.S_ISREG(found.st_mode) \
            or (found.st_dev, found.st_ino) != output.identity:
        raise OSError(
            f"{output.label} {_quoted(str(output.path))} changed while "
            "the chart was being staged")


def _discard(path: Path | None) -> None:
    if path is not None:
        path.unlink(missing_ok=True)


def _present(path: Path) -> tuple[bool, bool]:
    """Whether a name is still there, and whether asking was interrupted.

    One retry, because a signal that lands inside the question doesn't
    make the answer unknowable. A name that can't be judged at all
    counts as present, so the report names it rather than claiming a
    clean directory it didn't see.
    """
    interrupted = False
    for _attempt in range(2):
        try:
            os.lstat(path)
        except FileNotFoundError:
            return False, interrupted
        except KeyboardInterrupt:
            interrupted = True
            continue
        except OSError:
            return True, interrupted
        return True, interrupted
    return True, interrupted


def _tidy(outputs: list[_Output],
          kept: set[Path] | None = None) -> tuple[list[str], bool]:
    """Remove every staging file and backup that isn't being kept.

    Cleanup is where an interrupt used to escape with the wrong story:
    a signal in the final backup loop reached a handler that said
    nothing was written, over a chart that had already landed. So each
    removal answers for itself here, an interrupt or a refusal on one
    file doesn't stop the rest, and whatever is still there comes back
    named for the caller to report beside the real state.
    """
    problems: list[str] = []
    interrupted = False
    for output in outputs:
        for kind, path in (("staging file", output.temporary),
                           ("backup", output.backup)):
            if path is None or (kept is not None and path in kept):
                continue
            reason: str | None = None
            try:
                _discard(path)
            except KeyboardInterrupt:
                interrupted = True
                reason = "an interrupt arrived while it was being removed"
            except OSError as exc:
                reason = _os_error(exc)
            if reason is None:
                continue
            # The unlink may have landed before the signal did.
            present, hit = _present(path)
            interrupted = interrupted or hit
            if present:
                problems.append(
                    f"{output.label}'s {kind} {_quoted(str(path))} is "
                    f"still there ({reason})")
    return problems, interrupted


def _destination(output: _Output) -> tuple[str, bool]:
    """What one destination holds now, judged by inode.

    ``original``, ``new``, ``absent``, ``other`` or ``unknown``, beside
    whether asking was interrupted. This is what lets the report stay
    true wherever a signal arrived: a rename interrupted before its
    syscall leaves the destination and its backup as two links to one
    inode, renaming one onto the other is a POSIX no-op, and the old
    code called that a successful rollback while the ``.bak`` stayed
    behind unnamed.
    """
    interrupted = False
    found: os.stat_result | None = None
    for _attempt in range(2):
        try:
            found = os.lstat(output.path)
        except FileNotFoundError:
            return "absent", interrupted
        except KeyboardInterrupt:
            interrupted = True
            continue
        except OSError:
            return "unknown", interrupted
        break
    if found is None:
        return "unknown", interrupted
    if not stat.S_ISREG(found.st_mode):
        return "other", interrupted
    identity = (found.st_dev, found.st_ino)
    if output.identity is not None and identity == output.identity:
        return "original", interrupted
    if output.staged_identity is not None \
            and identity == output.staged_identity:
        return "new", interrupted
    return "other", interrupted


def _as_it_was(output: _Output, state: str) -> bool:
    return state == "original" \
        or (state == "absent" and output.identity is None)


def _restore(
    attempted: list[_Output],
) -> tuple[list[str], set[Path], bool, bool]:
    """Put back the outputs a failure caught, as far as they moved.

    Returns the partial-state problems, the backups that have to stay
    because they hold old contents a destination doesn't, whether an
    interrupt arrived, and whether anything had actually moved. An
    interrupt during a rollback rename is a failed rollback like any
    other, not an escape past the machinery that names a partial pair:
    it used to reach a handler that answered "nothing was written"
    with the new SVG landed, the old CSV beside it and every scratch
    file still on disk. The destination is judged again afterwards,
    so a signal that arrived after the syscall still reads as the
    restore it was.
    """
    problems: list[str] = []
    kept: set[Path] = set()
    interrupted = False
    moved = False
    held = {"new": "holds the new chart", "absent": "is missing",
            "other": "holds something else now",
            "unknown": "couldn't be judged"}
    for output in reversed(attempted):
        state, hit = _destination(output)
        interrupted = interrupted or hit
        if _as_it_was(output, state):
            continue
        moved = True
        failure: str | None = None
        if state in ("new", "absent"):
            try:
                if output.backup is not None:
                    os.replace(output.backup, output.path)
                    output.backup = None
                else:
                    output.path.unlink(missing_ok=True)
            except KeyboardInterrupt:
                interrupted = True
                failure = "an interrupt arrived while it was being restored"
            except OSError as exc:
                failure = _os_error(exc)
            if failure is None:
                continue
            state, hit = _destination(output)
            interrupted = interrupted or hit
            if _as_it_was(output, state):
                continue
        else:
            # Something else stands there, or the destination can't
            # be judged. Renaming a backup over it would clobber a
            # file this run never judged.
            failure = "this run didn't put it there" if state == "other" \
                else "its state couldn't be read"
        where = ""
        if output.backup is not None:
            present, hit = _present(output.backup)
            interrupted = interrupted or hit
            if present:
                kept.add(output.backup)
                where = (f", and its old contents are at "
                         f"{_quoted(str(output.backup))}")
        problems.append(
            f"{output.label} {_quoted(str(output.path))} "
            f"{held[state]} ({failure}){where}")
    return problems, kept, interrupted, moved


def _named(outputs: list[_Output]) -> str:
    return " and ".join(
        f"{output.label} {_quoted(str(output.path))}" for output in outputs)


def _beside_scratch(message: str, scratch: list[str]) -> str:
    return message + ("; " + "; ".join(scratch) if scratch else "")


def _judged_outputs(outputs: list[_Output]) -> str:
    """What the outputs and their scratch look like now, judged afresh.

    This is the report an interrupt gets when it escapes the handling
    that was trying to tidy up after an earlier failure, or when it
    arrives outside that handling altogether. It consults no record
    of how far the work got, because such a record is exactly what a
    signal between a syscall and the bookkeeping after it leaves
    stale: the old code cleared ``renaming`` before it recorded a
    landed rename, and a boolean in ``main`` learned about a finished
    publish one line too late, so both windows answered "nothing was
    written" over a partial or a landed pair.

    The one inference here is safe by program order rather than by
    timing. Judging precedes staging and a staging name is recorded
    before its syscall, so once any output has a staging name or a
    staged identity the preflight identities are final and inodes
    can decide every destination, a stranger that arrived during
    staging included. Renames begin
    only after every output has staged, so an output without a
    staged identity also means this run published nothing itself.
    Whatever scratch is still present is named either way.
    """
    scratch: list[str] = []
    for output in outputs:
        for kind, path in (("staging file", output.temporary),
                           ("backup", output.backup)):
            if path is not None and _present(path)[0]:
                scratch.append(
                    f"{output.label}'s {kind} {_quoted(str(path))} is "
                    "still there")
    if not outputs or all(output.temporary is None
                          and output.staged_identity is None
                          for output in outputs):
        return _beside_scratch(
            "nothing was published, so the outputs are as they were",
            scratch)
    states = [_destination(output)[0] for output in outputs]
    if all(state == "new" for state in states):
        judged = f"the chart has landed at {_named(outputs)}"
    elif all(_as_it_was(output, state)
             for output, state in zip(outputs, states)):
        judged = ("nothing was published, so the outputs are as they "
                  "were" if any(output.staged_identity is None
                                 for output in outputs)
                  else "the outputs are as they were")
    else:
        held = {"new": "holds the new chart", "absent": "is missing",
                "other": "holds something else now",
                "unknown": "couldn't be judged"}
        judged = "the outputs are partial: " + "; ".join(
            f"{output.label} {_quoted(str(output.path))} "
            + ("is as it was" if _as_it_was(output, state)
               else held[state])
            for output, state in zip(outputs, states))
    return _beside_scratch(judged, scratch)


def _publish(outputs: list[_Output]) -> None:
    """Publish, judging the directory if an interrupt escapes the work.

    The inner handling restores and tidies where it can, and its
    report is the better one when it finishes. A signal in that
    handling's own bookkeeping -- the restore after a failed rename,
    the final cleanup after a landed chart, the lines between a
    syscall and the record of it -- reaches here instead, and here
    the destinations and scratch are judged as they stand.
    """
    try:
        _publish_once(outputs)
    except KeyboardInterrupt as exc:
        raise _Interrupted(
            f"interrupted; {_judged_outputs(outputs)}") from exc


def _publish_once(outputs: list[_Output]) -> None:
    """Land every output, or put back the ones that landed.

    Two renames can't be one atomic step, and this doesn't pretend
    otherwise. What it does promise is narrower and checkable: a bad
    input, a bad render and a directory that won't take the staging
    all refuse before anything moves, a failure between the renames
    restores what the first one replaced (a hard link taken beforehand,
    so the old inode, mode and contents come back together), and a
    rollback that itself fails names the partial state and the backup
    it left instead of reporting an ordinary failure. An interrupt
    keeps that promise wherever it lands, in the staging, the renames,
    the rollback or the cleanup after a chart that did land, because
    each of those steps judges the destinations by inode and names
    what it couldn't remove, while ``_publish`` judges them afresh
    if a signal escapes the handling itself. A writer racing this
    one on purpose isn't in the model; the rechecks catch a
    destination that moved while the chart was staging, nothing more.
    """
    for output in outputs:
        _judge_destination(output)
    try:
        for output in outputs:
            try:
                _stage(output)
                if output.identity is not None:
                    _recheck(output)
                    _take_backup(output)
            except OSError as exc:
                raise OSError(
                    f"cannot stage {output.label} "
                    f"{_quoted(str(output.path))}: {_os_error(exc)}; "
                    "nothing was written") from exc
    except BaseException as exc:
        scratch, hit = _tidy(outputs)
        if isinstance(exc, KeyboardInterrupt):
            raise _Interrupted(
                f"interrupted; {_judged_outputs(outputs)}") from exc
        if isinstance(exc, OSError) and (hit or scratch):
            message = str(exc)
            if hit:
                message += ("; an interrupt arrived while the staging "
                            "files were being removed")
            message = _beside_scratch(message, scratch)
            if hit:
                raise _Interrupted(message) from exc
            raise OSError(message) from exc
        raise
    current: _Output | None = None
    try:
        for output in outputs:
            current = output
            _recheck(output)
            assert output.temporary is not None
            os.replace(output.temporary, output.path)
            output.temporary = None
    except BaseException as exc:
        # Every output goes to the restore, which judges each
        # destination by inode rather than trusting a record of how
        # far the loop got. An untouched or refused destination is
        # already as it was, so including it costs nothing, and a
        # rename whose syscall landed just before a signal -- the
        # window a cleared flag and a later append used to lose, with
        # the tidy pass then deleting the backup the restore needed
        # -- is put back like any other.
        problems, kept, rollback_hit, moved = _restore(outputs)
        scratch, cleanup_hit = _tidy(outputs, kept)
        if not isinstance(exc, (KeyboardInterrupt, OSError)):
            raise
        named = (f"{current.label} {_quoted(str(current.path))}"
                 if current is not None else "an output")
        if isinstance(exc, KeyboardInterrupt):
            opening = f"interrupted while publishing {named}"
        else:
            opening = f"cannot publish {named}: {_os_error(exc)}"
            if rollback_hit or cleanup_hit:
                opening += ("; an interrupt arrived while the outputs "
                            "were being put back")
        if problems:
            message = f"{opening}; the outputs are partial: {'; '.join(problems)}"
        elif moved:
            message = (f"{opening}; the outputs already replaced were "
                       "restored, so they're as they were")
        else:
            message = f"{opening}; nothing was written"
        message = _beside_scratch(message, scratch)
        if isinstance(exc, KeyboardInterrupt) or rollback_hit or cleanup_hit:
            raise _Interrupted(message) from exc
        raise OSError(message) from exc
    scratch, hit = _tidy(outputs)
    if hit:
        raise _Interrupted(_beside_scratch(
            "interrupted while the backups were being removed; the "
            f"chart has landed at {_named(outputs)}", scratch))
    if scratch:
        raise OSError(_beside_scratch(
            f"the chart has landed at {_named(outputs)}", scratch))


def write_speedup_csv(path: Path, series: SpeedupSeries) -> None:
    """Write the exact speedup points, including the ideal values clipped for display."""
    _publish([_Output(
        "the CSV", path,
        _csv_text(series.step, _SPEEDUP_COLUMNS,
                  _speedup_rows(series)).encode("utf-8"))])


def write_timeline_csv(path: Path, series: TimelineSeries) -> None:
    """Write the exact timeline points sent to the renderer."""
    _publish([_Output(
        "the CSV", path,
        _csv_text(series.step, _TIMELINE_CSV_COLUMNS,
                  _timeline_rows(series)).encode("utf-8"))])


def _collision(roles: list[tuple[str, Path]]) -> str | None:
    """Whether one file holds two roles, however the line spells it.

    Resolved paths catch ``..``, a symlinked parent and a link to the
    input; inodes catch a hard link, whose resolved path is its own.
    The old chart needed none of this to destroy its input, since it
    loaded the model and then wrote the SVG over it at exit 0, and a
    ``--csv-out`` naming the SVG simply won.
    """
    judged: list[tuple[str, Path, Path, tuple[int, int] | None]] = []
    for label, path in roles:
        try:
            resolved = path.resolve(strict=False)
        except (OSError, RuntimeError) as exc:
            raise OSError(
                f"cannot judge {label} {_quoted(str(path))}: {exc}") from exc
        try:
            found = os.stat(path)
            identity = (found.st_dev, found.st_ino)
        except FileNotFoundError:
            identity = None
        except OSError as exc:
            raise OSError(
                f"cannot judge {label} {_quoted(str(path))}: "
                f"{_os_error(exc)}") from exc
        judged.append((label, path, resolved, identity))
    for index, (label, path, resolved, identity) in enumerate(judged):
        for other_label, _other, other_resolved, other_identity in judged[:index]:
            if resolved == other_resolved or (
                    identity is not None and identity == other_identity):
                return (
                    f"{other_label} and {label} name the same file "
                    f"{_quoted(str(path))}; one file can't hold two roles, "
                    "and a line that asks for it does no work")
    return None


def _path_arg(raw: str, label: str) -> Path:
    """One file the line named, in the spelling the line used.

    ``Path`` folds ``chart.svg/`` and ``chart.svg/.`` back to
    ``chart.svg``, so a name that spells a directory used to write the
    file beside it instead of refusing. The raw words are judged here,
    the one place they still exist; a library caller hands over a
    ``Path`` that's already been folded, and the destination checks
    judge what it names.
    """
    if not raw:
        raise OSError(f"{label} names no file; nothing was written")
    if raw.rsplit("/", 1)[-1] in ("", ".", ".."):
        raise OSError(
            f"{label} {_quoted(raw)} names a directory rather than a "
            "file; nothing was written")
    return Path(raw)


_EXITS = (
    "Exit 0 means the outputs the line named are the chart it asked "
    "for, and without --json a success says nothing. Exit 1 means the "
    "input, the data or an output couldn't be judged or written, with "
    "the outputs as they were unless the refusal says otherwise -- a "
    "partial pair, or a chart that landed beside a file that couldn't "
    "be removed. A bad command line, one file in two roles and output "
    "that can't be written are exit 2, the help included, and an "
    "interrupt is 130, saying what the outputs look like wherever it "
    "arrived. "
    "With --json a failure answers one dagrun-profile-chart-error/v1 "
    "document carrying the same words stderr got; only the exact flag "
    "before -- earns that document for a line the parser refuses "
    "itself. Output directories aren't created.")


def _formatter(prog: str) -> argparse.RawDescriptionHelpFormatter:
    return argparse.RawDescriptionHelpFormatter(
        prog, max_help_position=40, width=100)


@dataclass
class _Run:
    """What the interrupt report needs, shared with the work itself.

    The outputs are the same objects the publish stages, so their
    identities and scratch names are whatever the work recorded
    before each syscall. ``document_started`` is set before a
    document write begins, which is what stops a partial document
    from getting a second one after it, and it's the only timing a
    flag is trusted with here: a signal on the line that sets it
    simply means no document started.
    """

    as_json: bool
    outputs: list[_Output] = field(default_factory=list)
    document_started: bool = False


def _report(run: _Run, message: str, exit_code: int) -> int:
    """A refusal on stderr and, for a --json caller, in one document.

    An interrupt anywhere in here propagates to ``main``, which
    judges the outputs afresh and reports that state instead, so a
    signal during the reporting of an ordinary failure can't leave
    a traceback or a stale claim.
    """
    full = _refusal_text(f"{PROG}: {message}")
    _stderr(f"{full}\n")
    if run.as_json and not run.document_started:
        run.document_started = True
        if not _error_document(full, exit_code):
            return 2
    return exit_code


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    # What the line asks for, until the parser has finished it and an
    # abbreviation can count too.
    run = _Run(as_json=_json_in_argv(words))
    try:
        return _main(words, run)
    except KeyboardInterrupt:
        # The durable half of the interrupt promise. No boolean here
        # claims to know whether the publish finished, because a
        # signal can arrive on the very line that would have set it;
        # the staged outputs are judged by inode instead, whatever
        # scratch is still present gets named, and a document that
        # already started doesn't get a second one. A further signal
        # during this reporting itself is the residual, and it still
        # answers 130 rather than a traceback.
        try:
            return _report(
                run, f"interrupted; {_judged_outputs(run.outputs)}", 130)
        except KeyboardInterrupt:
            return 130


def _main(words: list[str], run: _Run) -> int:
    parser = _Parser(
        prog=PROG,
        description="Render one dagrun step as a plain static SVG: its "
                    "fitted speedup curve from a scaling-model sidecar, "
                    "or its achieved parallelism over time from an "
                    "opt-in trace. Both outputs land together or not at "
                    "all, and missing output directories aren't "
                    "created.",
        epilog=_EXITS + "\n\nExamples:\n"
               "  python3 scripts/dagrun_profile_chart.py speedup "
               "--model .dagrun/profiles/scaling_model_MACHINE_CONTAINER.json "
               "--step build.app --output build-speedup.svg "
               "--csv-out build-speedup.csv\n"
               "  python3 scripts/dagrun_profile_chart.py --json timeline "
               "--trace .dagrun/profiles/traces/RUN_ID.csv "
               "--step build.app --output build-timeline.svg\n",
        formatter_class=_formatter)
    parser.words = words
    parser.add_argument(
        "--json", action="store_true",
        help="print one dagrun-profile-chart/v1 document naming the "
             "outputs and the points behind them")
    sub = parser.add_subparsers(
        dest="command", required=True, parser_class=_Parser)

    def common(child: argparse.ArgumentParser, examples: str) -> None:
        child.words = words  # type: ignore[attr-defined]
        child.epilog = _EXITS + "\n\nExamples:\n" + examples
        child.add_argument(
            "--step", action=_Once, required=True, metavar="TAG",
            help="the one step tag to chart, which the input has to "
                 "name unambiguously")
        child.add_argument(
            "--output", action=_Once, required=True,
            metavar="FILE.svg",
            help="where the SVG goes, replaced by rename; a symlink, "
                 "a FIFO and a missing directory refuse")
        child.add_argument(
            "--csv-out", action=_Once, metavar="FILE.csv",
            help="also write the exact points sent to the renderer, "
                 "published with the SVG or not at all")
        child.add_argument(
            "--json", action="store_true", default=argparse.SUPPRESS,
            help="print one dagrun-profile-chart/v1 document instead "
                 "of saying nothing")

    speedup = sub.add_parser(
        "speedup", help="chart one step from a scaling model",
        description="Load the one --step speedup curve from the dagrun "
                    "scaling-model document --model and render it as a "
                    "plain static SVG, with the clipped ideal line and "
                    "the CPU and memory context beside it.",
        formatter_class=_formatter)
    speedup.add_argument(
        "--model", action=_Once, required=True, metavar="FILE.json",
        help="a scaling_model_*.json sidecar from the profile store, "
             "read as one regular UTF-8 file")
    common(speedup,
           "  python3 scripts/dagrun_profile_chart.py speedup "
           "--model .dagrun/profiles/scaling_model_MACHINE_CONTAINER.json "
           "--step build.app --output build-speedup.svg "
           "--csv-out build-speedup.csv\n")
    timeline = sub.add_parser(
        "timeline", help="chart one step from a sampled CSV trace",
        description="Load the one --step interval rows from the sampled "
                    "dagrun profile CSV --trace, its fixed columns "
                    "validated first and no later column allowed to "
                    "shadow one, and render achieved cores and "
                    "requested jobs as a plain static SVG. Rows whose "
                    "counters reset name an interval without a core "
                    "rate, and those intervals stay uncharted rather "
                    "than reading as zero.",
        formatter_class=_formatter)
    timeline.add_argument(
        "--trace", action=_Once, required=True, metavar="FILE.csv",
        help="an opt-in interval trace CSV, read as one regular UTF-8 file")
    common(timeline,
           "  python3 scripts/dagrun_profile_chart.py --json timeline "
           "--trace .dagrun/profiles/traces/RUN_ID.csv "
           "--step build.app --output build-timeline.svg\n")

    args = parser.parse_args(words)
    run.as_json = bool(args.json)

    step = str(args.step)
    if not step:
        parser.error("--step must name a step; an empty step does no work",
                     as_json=run.as_json)
    input_label = "--model" if args.command == "speedup" else "--trace"
    try:
        source = _path_arg(
            str(args.model if args.command == "speedup" else args.trace),
            input_label)
        output = _path_arg(str(args.output), "--output")
        csv_out = (_path_arg(str(args.csv_out), "--csv-out")
                   if args.csv_out is not None else None)
        roles = [(input_label, source), ("--output", output)]
        if csv_out is not None:
            roles.append(("--csv-out", csv_out))
        collision = _collision(roles)
    except OSError as exc:
        return _report(run, str(exc), 1)
    if collision is not None:
        parser.error(collision, as_json=run.as_json)

    try:
        document: dict[str, JsonValue] = {
            "schema": "dagrun-profile-chart/v1",
            "command": str(args.command),
            "step": step,
            "input": str(source),
            "output": str(output),
            "csv_out": None if csv_out is None else str(csv_out),
        }
        if args.command == "speedup":
            series = load_speedup_series(source, step)
            rows = _speedup_rows(series)
            svg = render_speedup_svg(series)
            columns: tuple[str, ...] = _SPEEDUP_COLUMNS
            document.update({
                "baseline_inner_jobs": series.baseline_inner_jobs,
                "recommended_inner_jobs": series.recommended_inner_jobs,
                "regression_inner_jobs": series.regression_inner_jobs,
            })
        else:
            trace = load_timeline_series(source, step)
            rows = _timeline_rows(trace)
            svg = render_timeline_svg(trace)
            columns = _TIMELINE_CSV_COLUMNS
            document["inner_jobs"] = trace.inner_jobs
        document["points"] = list(rows)
        # Everything the chart claims is in memory before an output is
        # even judged, so bad data can't reach a file.
        run.outputs.append(
            _Output("the SVG output", output, svg.encode("utf-8")))
        if csv_out is not None:
            run.outputs.append(_Output(
                "the CSV output", csv_out,
                _csv_text(step, columns, rows).encode("utf-8")))
        _publish(run.outputs)
        if run.as_json:
            run.document_started = True
            if not _emit(document, "the chart document"):
                return 2
        return 0
    except _Interrupted as exc:
        return _report(run, str(exc), 130)
    except (ChartDataError, OSError) as exc:
        return _report(run, str(exc), 1)


if __name__ == "__main__":
    raise SystemExit(main())
