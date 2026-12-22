#!/usr/bin/env python3
"""One normalized per-case timing schema for every validation runner.

Dagrun's profile rows time whole gates. The cases inside a gate are known
only to its runner, and each runner reports them differently: pytest by
nodeid, libtest by test name, Playwright by spec, node:test by TAP line, the
cross-language differential by check label, and the package and example
harnesses by the project or example they are checking. This module is the
single record those shapes are normalized into, so one report can rank cases
across runners and prove a run's cases match its collected inventory exactly.

The schema (``agent-utils-case-timing/v1``) is one JSON object per runner
invocation::

    {"schema": "agent-utils-case-timing/v1", "runner": "pytest",
     "gate": "python.dagrun.shard-0", "nested": false,
     "inventory": ["tests/test_a.py::test_one"],
     "cases": [{"case_id": "tests/test_a.py::test_one",
                "outcome": "pass", "duration_s": 0.25}]}

``gate`` is the owning validation step (``DAGRUN_OUTER_RUN`` inside the
graph). ``outcome`` is one of ``pass``, ``fail``, ``skip``, ``error``.
``duration_s`` is elapsed case time in seconds, or ``null`` when the runner
cannot attribute time to a case; a record never invents a duration.

Who emits, and how:

* **pytest** (component shards, lifecycle shards, separate suites) — native:
  ``scripts/run_pytest_shard.py`` and ``scripts/run_component_tests.py``
  collect nodeids, outcomes, and summed stage durations when
  ``AGENT_UTILS_CASE_TIMING_DIR`` names a directory.
* **cross-language differential** — native: ``cross/differential.py`` times
  each ``Report`` check between successive verdicts and emits at its verdict.
* **examples** — native: ``scripts/check_dagrun_examples.py`` times each
  example (an expected fixed-resource refusal is a ``skip``: it did not run).
* **packages** — native: ``scripts/check_python_packages.py`` and
  ``scripts/check_rust_packages.py`` time each checked project or crate.
* **JavaScript/browser** — Playwright's JSON reporter drops
  ``playwright-<gate>.json`` into the same directory (see
  ``validation/timeline.dag.yaml``) and the loader below normalizes it;
  node:test TAP output normalizes through ``ingest-node-tap``.
* **Rust/libtest and application (vibe-talk) cargo suites** — libtest's
  stable output carries no per-case durations, so their gates run through
  ``run-cargo`` below: it builds with ``cargo test --no-run``, executes each
  test binary's JSON event stream (timestamped on arrival, so durations are
  real per-case intervals) and inventories each binary with ``--list``.
  Doctests run as their own cases when the command names no target, or
  names ``--doc`` itself; another target selector such as ``--all-targets``
  or ``--lib`` skips them, since Cargo won't mix the two. ``--stamp-package``
  also stamps that package's donor and test binaries between the build and
  the first ``--list``, for a
  suite whose binaries must name the commit they were built from.
  ``ingest-libtest-json`` remains for ad-hoc streams.

A record whose cases were produced by a nested alternate-environment rerun
carries ``"nested": true``. The verifier checks every record's cases against
its own inventory exactly, then counts each ``(runner, gate, case_id)`` once
across primary records; nested records are reported, never double-counted.

Bounds: a record file over ``MAX_FILE_BYTES`` and a directory over
``MAX_FILES`` files are problems, not work items, and the rendered report
prints per-runner totals plus at most ``slowest`` case lines, so report size
and verification cost stay bounded however many cases a run produces.

Examples::

    python3 scripts/case_timings.py --self-test
    python3 scripts/case_timings.py report --dir DIR
    python3 scripts/case_timings.py ingest-junit results.xml --runner pytest --gate g --out DIR
    some-test-binary -Z unstable-options --format json | \\
        python3 scripts/case_timings.py ingest-libtest-json --gate rust.dagrun.test --out DIR
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ElementTree
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path

# Loaded by path as often as it's run as a script, so its own directory
# isn't promised on the path; the stamping machinery lives beside it.
if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.append(str(Path(__file__).resolve().parent))

import build_stamped  # noqa: E402

SCHEMA = "agent-utils-case-timing/v1"
TIMING_DIR_ENV = "AGENT_UTILS_CASE_TIMING_DIR"
TIMING_NESTED_ENV = "AGENT_UTILS_CASE_TIMING_NESTED"
GATE_ENV = "DAGRUN_OUTER_RUN"
OUTCOMES = frozenset({"pass", "fail", "skip", "error"})

#: Bounds that keep one verification pass cheap and its report small.
MAX_FILE_BYTES = 16 << 20
MAX_FILES = 4096
MAX_CASES_PER_FILE = 200_000

_write_counter = 0


@dataclass(frozen=True)
class CaseRecord:
    """One case in the normalized schema."""

    runner: str
    gate: str
    case_id: str
    outcome: str
    duration_s: float | None


@dataclass(frozen=True)
class TimingReport:
    """The verified aggregate over one directory of timing records."""

    problems: list[str] = field(default_factory=list)
    primary_cases: tuple[CaseRecord, ...] = ()
    nested_count: int = 0
    files: int = 0
    #: Expected gates that left no primary record. Unlike a mismatched
    #: record (a problem), a missing one means coverage could not be
    #: confirmed — the PARTIAL shape cross coverage already uses.
    missing_gates: tuple[str, ...] = ()

    @property
    def primary_count(self) -> int:
        return len(self.primary_cases)


def requested_directory() -> Path | None:
    """The directory emission was asked for, or None when it was not."""

    raw = os.environ.get(TIMING_DIR_ENV)
    return Path(raw) if raw else None


def current_gate() -> str:
    """The owning validation gate for this process, or ``top-level``."""

    return os.environ.get(GATE_ENV) or "top-level"


def is_nested() -> bool:
    """Whether this process is a nested alternate-environment rerun."""

    return os.environ.get(TIMING_NESTED_ENV) == "1"


def _safe_name(value: str) -> str:
    return re.sub(r"[^A-Za-z0-9_.-]+", "-", value).strip("-") or "run"


def write_records(
    directory: Path,
    *,
    runner: str,
    gate: str,
    inventory: Sequence[str],
    cases: Sequence[CaseRecord],
    nested: bool = False,
) -> Path:
    """Write one runner invocation's record atomically into ``directory``."""

    global _write_counter
    _write_counter += 1
    directory.mkdir(parents=True, exist_ok=True)
    record: dict[str, object] = {
        "schema": SCHEMA,
        "runner": runner,
        "gate": gate,
        "nested": nested,
        "inventory": list(inventory),
        "cases": [
            {
                "case_id": case.case_id,
                "outcome": case.outcome,
                "duration_s": case.duration_s,
            }
            for case in cases
        ],
    }
    target = directory / f"{_safe_name(runner)}-{_safe_name(gate)}-{os.getpid()}-{_write_counter}.json"
    fd, temporary = tempfile.mkstemp(prefix=".case-timing-", suffix=".tmp", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(record, handle, sort_keys=True)
            handle.write("\n")
        os.replace(temporary, target)
    except BaseException:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise
    return target


def emit_if_requested(
    *,
    runner: str,
    inventory: Sequence[str],
    cases: Sequence[CaseRecord],
    gate: str | None = None,
    nested: bool | None = None,
) -> Path | None:
    """Emit one record when ``TIMING_DIR_ENV`` asked for it; fail hard if it cannot.

    A caller that summarises these records would otherwise report a complete
    inventory for a runner whose evidence never landed, so a write that was
    asked for and fails raises instead of being swallowed.
    """

    directory = requested_directory()
    if directory is None:
        return None
    try:
        return write_records(
            directory,
            runner=runner,
            gate=gate if gate is not None else current_gate(),
            inventory=inventory,
            cases=cases,
            nested=is_nested() if nested is None else nested,
        )
    except OSError as exc:
        raise SystemExit(
            f"case-timings[{runner}]: cannot write the timing record "
            f"{TIMING_DIR_ENV}={directory} asked for: {exc}"
        ) from exc


# ---------------------------------------------------------------- adapters


def _duration(value: object) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value) if value >= 0 else None
    if isinstance(value, str):
        try:
            parsed = float(value)
        except ValueError:
            return None
        return parsed if parsed >= 0 else None
    return None


def cases_from_junit(text: str, *, runner: str, gate: str) -> list[CaseRecord]:
    """Normalize JUnit XML (pytest's xunit2 shape and libtest's junit shape).

    Pytest's shard runner records the canonical nodeid as a testcase
    property; when present it wins over ``classname::name`` reconstruction.
    """

    root = ElementTree.fromstring(text)
    cases: list[CaseRecord] = []
    for element in root.iter("testcase"):
        case_id: str | None = None
        for prop in element.iter("property"):
            if prop.get("name") == "nodeid" and prop.get("value"):
                case_id = prop.get("value")
        if case_id is None:
            classname = element.get("classname") or ""
            name = element.get("name") or ""
            case_id = f"{classname}::{name}" if classname else name
        if element.find("failure") is not None:
            outcome = "fail"
        elif element.find("error") is not None:
            outcome = "error"
        elif element.find("skipped") is not None:
            outcome = "skip"
        else:
            outcome = "pass"
        cases.append(
            CaseRecord(runner, gate, case_id, outcome, _duration(element.get("time")))
        )
    return cases


def cases_from_libtest_events(
    events: Iterable[tuple[float, Mapping[str, object]]], *, gate: str
) -> list[CaseRecord]:
    """Normalize libtest JSON events paired with their arrival timestamps.

    Stable libtest output has no per-case duration; the JSON event stream
    (nightly ``-Z unstable-options --format json``) has start/finish events,
    so the ingest pipe timestamps arrival and a case's duration is its
    finish-minus-start interval. Ignored tests emit a start too.
    """

    started: dict[str, float] = {}
    cases: list[CaseRecord] = []
    for arrived, event in events:
        if event.get("type") != "test":
            continue
        name = event.get("name")
        if not isinstance(name, str):
            continue
        kind = event.get("event")
        if kind == "started":
            started[name] = arrived
            continue
        outcome = {"ok": "pass", "failed": "fail", "ignored": "skip"}.get(
            kind if isinstance(kind, str) else ""
        )
        if outcome is None:
            continue
        begin = started.pop(name, None)
        duration = arrived - begin if begin is not None and arrived >= begin else None
        cases.append(CaseRecord("libtest", gate, name, outcome, duration))
    return cases


def _playwright_specs(suite: Mapping[str, object]) -> Iterable[Mapping[str, object]]:
    specs = suite.get("specs")
    if isinstance(specs, list):
        for spec in specs:
            if isinstance(spec, dict):
                yield spec
    nested = suite.get("suites")
    if isinstance(nested, list):
        for child in nested:
            if isinstance(child, dict):
                yield from _playwright_specs(child)


def cases_from_playwright(payload: Mapping[str, object], *, gate: str) -> list[CaseRecord]:
    """Normalize Playwright's JSON reporter output (milliseconds to seconds)."""

    status_map = {
        "passed": "pass",
        "failed": "fail",
        "timedOut": "fail",
        "skipped": "skip",
        "interrupted": "error",
    }
    cases: list[CaseRecord] = []
    suites = payload.get("suites")
    if not isinstance(suites, list):
        return cases
    for suite in suites:
        if not isinstance(suite, dict):
            continue
        for spec in _playwright_specs(suite):
            title = spec.get("title")
            file_name = spec.get("file")
            line = spec.get("line")
            if not isinstance(title, str) or not isinstance(file_name, str):
                continue
            case_id = f"{file_name}:{line} {title}" if isinstance(line, int) else f"{file_name} {title}"
            outcome = "error"
            duration_ms = 0.0
            seen_result = False
            tests = spec.get("tests")
            if isinstance(tests, list):
                for test in tests:
                    if not isinstance(test, dict):
                        continue
                    results = test.get("results")
                    if not isinstance(results, list):
                        continue
                    for result in results:
                        if not isinstance(result, dict):
                            continue
                        seen_result = True
                        status = result.get("status")
                        if isinstance(status, str) and status in status_map:
                            outcome = status_map[status]
                        millis = _duration(result.get("duration"))
                        if millis is not None:
                            duration_ms += millis
            cases.append(
                CaseRecord(
                    "playwright",
                    gate,
                    case_id,
                    outcome if seen_result else "error",
                    duration_ms / 1000.0 if seen_result else None,
                )
            )
    return cases


_TAP_RESULT = re.compile(r"^(not )?ok \d+ - (.+)$")
_TAP_DURATION = re.compile(r"^\s+duration_ms:\s*([0-9.]+)\s*$")


def cases_from_node_tap(text: str, *, gate: str) -> list[CaseRecord]:
    """Normalize node:test TAP output, including its ``duration_ms`` blocks."""

    cases: list[CaseRecord] = []
    for line in text.splitlines():
        result = _TAP_RESULT.match(line)
        if result is not None:
            name = result.group(2).strip()
            if " # SKIP" in name:
                name = name.split(" # SKIP", 1)[0].strip()
                outcome = "skip"
            elif result.group(1):
                outcome = "fail"
            else:
                outcome = "pass"
            cases.append(CaseRecord("node-test", gate, name, outcome, None))
            continue
        duration = _TAP_DURATION.match(line)
        if duration is not None and cases:
            last = cases[-1]
            cases[-1] = CaseRecord(
                last.runner, last.gate, last.case_id, last.outcome, float(duration.group(1)) / 1000.0
            )
    return cases


# ---------------------------------------------------------------- verifier


@dataclass(frozen=True)
class _RunFile:
    source: str
    runner: str
    gate: str
    nested: bool
    inventory: tuple[str, ...]
    cases: tuple[CaseRecord, ...]


def _load_run_file(path: Path, problems: list[str]) -> _RunFile | None:
    """Read one record file, appending a problem instead of raising."""

    source = path.name
    try:
        size = path.stat().st_size
    except OSError as exc:
        problems.append(f"{source}: cannot stat timing record: {exc}")
        return None
    if size > MAX_FILE_BYTES:
        problems.append(f"{source}: timing record is {size} bytes, over the {MAX_FILE_BYTES} bound")
        return None
    try:
        value: object = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        problems.append(f"{source}: unreadable timing record: {exc}")
        return None
    if source.startswith("playwright-") and isinstance(value, dict) and "suites" in value:
        gate = source[len("playwright-") : -len(".json")]
        playwright_cases = cases_from_playwright(value, gate=gate)
        return _RunFile(
            source,
            "playwright",
            gate,
            False,
            tuple(case.case_id for case in playwright_cases),
            tuple(playwright_cases),
        )
    if not isinstance(value, dict):
        problems.append(f"{source}: timing record is not an object: {value!r}")
        return None
    if value.get("schema") != SCHEMA:
        problems.append(f"{source}: timing record schema is {value.get('schema')!r}, expected {SCHEMA!r}")
        return None
    runner = value.get("runner")
    gate_value = value.get("gate")
    nested = value.get("nested", False)
    inventory_raw = value.get("inventory")
    cases_raw = value.get("cases")
    if (
        not isinstance(runner, str)
        or not isinstance(gate_value, str)
        or not isinstance(nested, bool)
        or not isinstance(inventory_raw, list)
        or not all(isinstance(item, str) for item in inventory_raw)
        or not isinstance(cases_raw, list)
    ):
        problems.append(f"{source}: malformed timing record header: {value!r}")
        return None
    if len(cases_raw) > MAX_CASES_PER_FILE:
        problems.append(
            f"{source}: {len(cases_raw)} cases, over the {MAX_CASES_PER_FILE} per-file bound"
        )
        return None
    cases: list[CaseRecord] = []
    for item in cases_raw:
        if not isinstance(item, dict):
            problems.append(f"{source}: malformed case entry: {item!r}")
            return None
        case_id = item.get("case_id")
        outcome = item.get("outcome")
        duration = _duration(item.get("duration_s"))
        if not isinstance(case_id, str) or not isinstance(outcome, str) or outcome not in OUTCOMES:
            problems.append(f"{source}: malformed case entry: {item!r}")
            return None
        if item.get("duration_s") is not None and duration is None:
            problems.append(f"{source}: case {case_id} has an invalid duration: {item!r}")
            return None
        cases.append(CaseRecord(runner, gate_value, case_id, outcome, duration))
    inventory = tuple(item for item in inventory_raw if isinstance(item, str))
    return _RunFile(source, runner, gate_value, nested, inventory, tuple(cases))


def _load_tap_file(path: Path, problems: list[str]) -> _RunFile | None:
    """Normalize one ``node-<gate>.tap`` file, checked against its TAP plan."""

    source = path.name
    try:
        size = path.stat().st_size
        text = path.read_text(encoding="utf-8") if size <= MAX_FILE_BYTES else ""
    except (OSError, UnicodeError) as exc:
        problems.append(f"{source}: unreadable TAP record: {exc}")
        return None
    if size > MAX_FILE_BYTES:
        problems.append(f"{source}: TAP record is {size} bytes, over the {MAX_FILE_BYTES} bound")
        return None
    gate = source[len("node-") : -len(".tap")]
    cases = cases_from_node_tap(text, gate=gate)
    plan: int | None = None
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("1.."):
            try:
                plan = int(stripped[3:].split()[0])
            except (ValueError, IndexError):
                plan = None
    if plan is not None and plan != len(cases):
        problems.append(
            f"{source}: TAP plan is {plan} case(s) but {len(cases)} result(s) were reported"
        )
    return _RunFile(
        source, "node-test", gate, False, tuple(case.case_id for case in cases), tuple(cases)
    )


def primary_cases(directory: Path, problems: list[str]) -> list[CaseRecord]:
    """Primary cases from every record shape, through the one loader.

    Playwright and node TAP records normalize here beside the native
    schema, so a receipt doesn't need a second parser that could drift
    from the verifier. Nested records stay out, on the verifier's terms.
    Symlinks aren't followed."""
    if not directory.is_dir():
        return []
    cases: list[CaseRecord] = []
    paths = [p for p in sorted(directory.glob("*.json")) if not p.is_symlink()]
    taps = [p for p in sorted(directory.glob("node-*.tap")) if not p.is_symlink()]
    # Truncation is a problem, never a smaller inventory that looks complete.
    if len(paths) > MAX_FILES:
        problems.append(f"{len(paths)} timing record files, over the {MAX_FILES} bound")
    if len(taps) > MAX_FILES:
        problems.append(f"{len(taps)} TAP record files, over the {MAX_FILES} bound")
    for path in paths[:MAX_FILES]:
        run = _load_run_file(path, problems)
        if run is not None and not run.nested:
            cases.extend(run.cases)
    for path in taps[:MAX_FILES]:
        run = _load_tap_file(path, problems)
        if run is not None:
            if len(run.cases) > MAX_CASES_PER_FILE:
                problems.append(
                    f"{path.name}: {len(run.cases)} cases, over the "
                    f"{MAX_CASES_PER_FILE} per-file bound")
                continue
            cases.extend(run.cases)
    return cases


def verify_directory(
    directory: Path, *, expected_gates: Sequence[str] = ()
) -> TimingReport:
    """Verify exact per-record inventory equality and build the primary aggregate.

    Every record must account for its own collected inventory exactly once.
    Across primary records a ``(runner, gate, case_id)`` may appear only
    once; nested records are inventory-checked too but their cases are
    counted separately and never enter the primary aggregate. Every gate in
    ``expected_gates`` must have left at least one primary record: an absent
    record is a runner whose evidence silently vanished, not a small report.
    """

    problems: list[str] = []
    paths = sorted(directory.glob("*.json")) if directory.is_dir() else []
    tap_paths = sorted(directory.glob("node-*.tap")) if directory.is_dir() else []
    if len(paths) > MAX_FILES:
        problems.append(f"{len(paths)} timing record files, over the {MAX_FILES} bound")
        paths = paths[:MAX_FILES]
    primary: dict[tuple[str, str, str], CaseRecord] = {}
    nested_count = 0
    loaded = 0
    primary_gates: set[str] = set()
    runs: list[_RunFile] = []
    for path in paths:
        loaded_run = _load_run_file(path, problems)
        if loaded_run is not None:
            runs.append(loaded_run)
    for path in tap_paths:
        loaded_tap = _load_tap_file(path, problems)
        if loaded_tap is not None:
            runs.append(loaded_tap)
    for run in runs:
        loaded += 1
        if len(set(run.inventory)) != len(run.inventory):
            problems.append(f"{run.source}: duplicate inventory entries in {run.gate}")
        seen: set[str] = set()
        for case in run.cases:
            if case.case_id in seen:
                problems.append(f"{run.source}: duplicate case {case.case_id} in {run.gate}")
            seen.add(case.case_id)
        inventory_set = set(run.inventory)
        for missing in sorted(inventory_set - seen):
            problems.append(f"{run.source}: missing case {missing} collected by {run.gate}")
        for extra in sorted(seen - inventory_set):
            problems.append(f"{run.source}: case {extra} is not in its inventory for {run.gate}")
        if run.nested:
            nested_count += len(run.cases)
            continue
        primary_gates.add(run.gate)
        for case in run.cases:
            key = (case.runner, case.gate, case.case_id)
            if key in primary:
                problems.append(
                    f"{run.source}: duplicate primary case {case.case_id} for "
                    f"{case.runner} gate {case.gate}"
                )
                continue
            primary[key] = case
    missing_gates = tuple(sorted(set(expected_gates) - primary_gates))
    ordered = tuple(sorted(primary.values(), key=lambda case: (case.runner, case.gate, case.case_id)))
    return TimingReport(problems, ordered, nested_count, loaded, missing_gates)


def render_report(report: TimingReport, *, slowest: int = 20) -> list[str]:
    """Bounded summary lines: totals per runner, then the slowest few cases."""

    lines = [
        f"case timings: {report.primary_count} primary case(s) in {report.files} record(s); "
        f"{report.nested_count} nested alternate-environment case(s) not double-counted"
    ]
    per_runner: dict[str, list[CaseRecord]] = {}
    for case in report.primary_cases:
        per_runner.setdefault(case.runner, []).append(case)
    for runner in sorted(per_runner):
        cases = per_runner[runner]
        total = sum(case.duration_s or 0.0 for case in cases)
        counts: dict[str, int] = {}
        for case in cases:
            counts[case.outcome] = counts.get(case.outcome, 0) + 1
        outcomes = ", ".join(
            f"{outcome} {counts[outcome]}"
            for outcome in ("pass", "fail", "skip", "error")
            if outcome in counts
        )
        lines.append(f"  {runner}: {len(cases)} case(s), {total:.3f}s summed [{outcomes}]")
    ranked = sorted(
        (case for case in report.primary_cases if case.duration_s is not None),
        key=lambda case: (-(case.duration_s or 0.0), case.runner, case.gate, case.case_id),
    )
    for case in ranked[: max(0, slowest)]:
        lines.append(
            f"  slowest {case.duration_s or 0.0:.3f}s {case.runner} {case.gate} {case.case_id}"
        )
    return lines


# ---------------------------------------------------------------- cargo runner


def _crate_name(package_id: object, fallback: str) -> str:
    if not isinstance(package_id, str):
        return fallback
    if "#" in package_id:
        fragment = package_id.rsplit("#", 1)[1]
        name = fragment.split("@", 1)[0] if "@" in fragment else fallback
        return name or fallback
    return package_id.split(" ", 1)[0] or fallback


def _stream_lines(process: subprocess.Popen[str]) -> Iterable[tuple[float, str]]:
    assert process.stdout is not None
    for line in process.stdout:
        yield time.monotonic(), line.rstrip("\n")


CACHEDIR_TAG = (
    "Signature: 8a477f597d28d172789f06886806bc55\n"
    "# This file is a cache directory tag created by agent-utils scripts/case_timings.py.\n"
    "# For information about cache directory tags see https://bford.info/cachedir/\n"
)


def _tag_created_target_parent(cargo_args: Sequence[str]) -> None:
    """Create a nested ``--target-dir``'s missing parent as a tagged cache directory.

    Cargo writes ``CACHEDIR.TAG`` only into the target directory it creates. Given
    ``--target-dir rs/target/validation-tests`` before ``rs/target`` exists, it creates
    ``rs/target`` untagged, and the tracked launchers' later ``cargo clean --target-dir rs/target``
    refuses it. A parent created here holds nothing but the target directory, so it is a cache.
    """

    target_dir: str | None = None
    for index, arg in enumerate(cargo_args):
        if arg == "--target-dir" and index + 1 < len(cargo_args):
            target_dir = cargo_args[index + 1]
        elif arg.startswith("--target-dir="):
            target_dir = arg.split("=", 1)[1]
    if not target_dir:
        return
    parent = Path(target_dir).parent
    if os.path.lexists(parent):
        return
    parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", dir=parent, prefix=".CACHEDIR.TAG.", delete=False, encoding="utf-8"
    ) as handle:
        handle.write(CACHEDIR_TAG)
    os.replace(handle.name, parent / "CACHEDIR.TAG")


def _leftover_test_binaries(artifacts: Sequence[tuple[str, str, str]]) -> list[str]:
    """Test binaries from this run that are still running (#923).

    A test binary that outlives its suite -- orphaned to init when the
    suite was killed, or hung with its signals blocked -- pins the
    slot it was started in. Zombies have no readable exe, so only live
    processes match.
    """

    executables = {os.path.realpath(executable) for _, _, executable in artifacts}
    if not executables:
        return []
    leftovers: list[str] = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        try:
            exe = os.readlink(entry / "exe")
        except OSError:
            continue
        if exe.endswith(" (deleted)"):
            exe = exe[: -len(" (deleted)")]
        if os.path.realpath(exe) in executables:
            leftovers.append(f"{exe} (pid {entry.name})")
    return sorted(leftovers)


def _parse_event_line(line: str) -> object:
    """One libtest JSON event from a streamed line, or None.

    A test that writes terminal output (the console TUI tests) can
    interleave escape bytes onto an event line; recover the JSON object
    embedded in it instead of dropping the case from the timing record.
    """
    stripped = line.strip()
    if not stripped.startswith("{"):
        embedded = stripped.find("{")
        if embedded < 0:
            return None
        stripped = stripped[embedded:]
    try:
        parsed, _end = json.JSONDecoder().raw_decode(stripped)
    except json.JSONDecodeError:
        return None
    return parsed


def _surfaced_test_lines(stdout: str) -> list[str]:
    """The SKIP/MEASURED lines of one passing test, bounded.

    A test that could not run its real work here (no delegated cgroup,
    no FUSE, no podman) returns ok and says so with a SKIP line, and a
    measured proof prints its numbers the same way. Libtest captures
    both, so without surfacing them a gate records a pass with no
    trace that the coverage vanished or what was measured. Only those
    anchored prefixes surface; ordinary passing output stays captured.
    """

    lines = [
        line.strip()[:500]
        for line in stdout.splitlines()
        if line.strip().startswith(("SKIP ", "SKIP:", "MEASURED ", "MEASURED:"))
    ]
    return lines[:20]


@dataclass(frozen=True)
class _CargoExecutable:
    """One executable Cargo reported, in the terms that tell a donor from a test.

    A package's binary and the unit test built from that same binary share
    a target name and a manifest, so neither field separates them on its
    own. ``profile.test`` does: Cargo sets it only for the harness builds,
    and the real binary it built for ``CARGO_BIN_EXE_*`` isn't one.
    """

    manifest_path: str
    name: str
    kind: tuple[str, ...]
    test: bool
    executable: str


def _stamp_cargo_executables(
    root: Path,
    package: str,
    before: tuple[str, bool, str],
    reported: Sequence[_CargoExecutable],
) -> int:
    """Stamp ``package``'s donor binaries and its test binaries; how many.

    Donors are the non-test ``bin`` targets the shared input table names
    for the package, each of which Cargo must have reported exactly once.
    Anything else means the suite would run against a donor this build
    didn't produce, or can't pick out of two candidates, so it refuses
    before a single test runs. The test binaries are the harness builds
    sharing a donor's manifest, which keeps a dependency's tests out of
    a stamp that describes this package's inputs.
    """
    table = build_stamped.read_inputs(root)
    if package not in table:
        raise build_stamped.Refusal(
            f"no input table entry for {package}; "
            f"known packages: {', '.join(sorted(table))}"
        )
    wanted = table[package][0]
    donors = [
        item for item in reported
        if not item.test and item.kind == ("bin",) and item.name in wanted
        and item.manifest_path
    ]
    for name in wanted:
        found = [item for item in donors if item.name == name]
        if len(found) != 1:
            raise build_stamped.Refusal(
                f"Cargo reported {len(found)} non-test {name} binaries for {package}, "
                "so there's no one donor this build can stamp"
            )
    manifests = {item.manifest_path for item in donors}
    chosen = [*donors, *(item for item in reported
                          if item.test and item.manifest_path in manifests)]
    # One stamp per path, in Cargo's own order, however often a path was
    # reported; the count printed for the gate log is files stamped.
    paths = list(dict.fromkeys(Path(item.executable) for item in chosen))
    build_stamped.stamp_after_build(root, package, paths, before)
    return len(paths)


def _doctest_cargo_args(cargo_args: Sequence[str]) -> list[str] | None:
    """The Cargo arguments for the doctest phase, or ``None`` to skip it.

    Cargo won't mix ``--doc`` with another target selector, and the
    selectors don't want doctests anyway: ``--all-targets`` means the
    library, binaries, tests, benches and examples, while ``--lib`` is
    a step saying it wants the library's own tests and nothing else.
    Appending ``--doc`` to either used to end at Cargo's refusal, whose
    empty listing this runner then read as a crate with no doctests, so
    the right cases ran for a reason nobody had written down. A command
    that names no target keeps Cargo's default, which does include
    doctests, and one that already says ``--doc`` isn't given it twice.
    """
    flags = {"--lib", "--bins", "--examples", "--tests", "--benches", "--all-targets"}
    valued = ("--bin", "--example", "--test", "--bench")
    if any(arg in flags or arg in valued or arg.startswith(tuple(f"{v}=" for v in valued))
           for arg in cargo_args):
        return None
    if "--doc" in cargo_args:
        return list(cargo_args)
    return [*cargo_args, "--doc"]


def _run_cargo(
    argv: Sequence[str],
    *,
    gate: str | None,
    stamp_package: str | None = None,
    stamp_root: Path | None = None,
) -> int:
    """Run ``cargo test`` with per-case timings; see the module docstring.

    ``argv`` is the full cargo command after ``--``. Test-binary filters
    after a second ``--`` are forwarded to every binary (and to ``--list``,
    so the inventory is exactly what was selected to run).

    ``stamp_package`` stamps that package's donor and test binaries with
    this checkout's real commit once Cargo has built them and before any
    of them runs. It belongs here rather than in a step of its own
    because only this runner sees both moments: Cargo decides freshness
    first, then the snapshot it took before spawning Cargo proves the
    tree didn't move under the build. ``stamp_root`` is the checkout,
    named only by tests.
    """

    if not argv or Path(argv[0]).name != "cargo" or list(argv[1:2]) != ["test"]:
        print("case-timings run-cargo: expected `cargo test ...` after --", file=sys.stderr)
        return 2
    rest = list(argv[2:])
    if "--" in rest:
        split = rest.index("--")
        cargo_args, test_args = rest[:split], rest[split + 1 :]
    else:
        cargo_args, test_args = rest, []
    resolved_gate = gate if gate is not None else current_gate()
    root = Path(__file__).resolve().parent.parent if stamp_root is None else stamp_root
    before: tuple[str, bool, str] | None = None
    if stamp_package is not None:
        try:
            before = build_stamped.package_snapshot(root, stamp_package)
        except (build_stamped.Refusal, OSError) as error:
            print(f"case-timings run-cargo: {error}", file=sys.stderr)
            return 1
        if before is None:
            print(
                f"case-timings run-cargo: {root} has no HEAD, so {stamp_package}'s "
                "binaries have no commit to be stamped with",
                file=sys.stderr,
            )
            return 1
    _tag_created_target_parent(cargo_args)

    build = subprocess.Popen(
        [argv[0], "test", *cargo_args, "--no-run", "--message-format", "json"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    artifacts: list[tuple[str, str, str]] = []
    reported: list[_CargoExecutable] = []
    assert build.stdout is not None
    for line in build.stdout:
        try:
            message: object = json.loads(line)
        except json.JSONDecodeError:
            print(line, end="", file=sys.stderr)
            continue
        if not isinstance(message, dict):
            continue
        compiler = message.get("message")
        if isinstance(compiler, dict) and isinstance(compiler.get("rendered"), str):
            print(compiler["rendered"], end="", file=sys.stderr)
        executable = message.get("executable")
        profile = message.get("profile")
        target = message.get("target")
        if not (
            isinstance(executable, str)
            and isinstance(profile, dict)
            and isinstance(target, dict)
            and isinstance(target.get("name"), str)
        ):
            continue
        target_name = target["name"]
        assert isinstance(target_name, str)
        # Every executable, not just the harness builds below: the donor
        # a suite spawns through CARGO_BIN_EXE_* is in this stream too,
        # and stamping has to find it here rather than guess a path.
        # Cargo puts manifest_path on the artifact, not inside target.
        manifest = message.get("manifest_path")
        kind = target.get("kind")
        reported.append(
            _CargoExecutable(
                manifest_path=manifest if isinstance(manifest, str) else "",
                name=target_name,
                kind=tuple(item for item in kind if isinstance(item, str))
                if isinstance(kind, list)
                else (),
                test=profile.get("test") is True,
                executable=executable,
            )
        )
        if profile.get("test") is True:
            artifacts.append(
                (_crate_name(message.get("package_id"), target_name), target_name, executable)
            )
    build.wait()
    if build.returncode != 0:
        return build.returncode
    if stamp_package is not None:
        assert before is not None  # the snapshot above, or this returned already
        try:
            stamped = _stamp_cargo_executables(root, stamp_package, before, reported)
        except (build_stamped.Refusal, OSError) as error:
            print(f"case-timings run-cargo: {error}", file=sys.stderr)
            return 1
        dirty = " (dirty)" if before[1] else ""
        print(
            f"case-timings run-cargo: stamped {stamped} {stamp_package} "
            f"binar(ies) at commit {before[0]}{dirty}",
            flush=True,
        )

    cases: list[CaseRecord] = []
    inventory: list[str] = []
    failures: list[str] = []
    status = 0
    binary_env = dict(os.environ)
    binary_env["RUSTC_BOOTSTRAP"] = "1"
    for crate, target_name, executable in artifacts:
        prefix = f"{crate}/{target_name}::"
        listed = subprocess.run(
            [executable, "--list", "--test", *test_args],
            env=binary_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if listed.returncode != 0:
            # The run below still happens, so one binary that can't list
            # doesn't hide the rest, but a failed listing isn't an empty
            # inventory and it can't leave the suite green.
            print(listed.stdout, end="")
            print(listed.stderr, end="", file=sys.stderr)
            print(
                f"case-timings run-cargo: {executable} --list exited "
                f"{listed.returncode}",
                file=sys.stderr,
            )
            status = 1
        listed_names = [
            line[: -len(": test")]
            for line in listed.stdout.splitlines()
            if line.endswith(": test")
        ]
        inventory.extend(f"{prefix}{name}" for name in listed_names)
        process = subprocess.Popen(
            [
                executable,
                "-Z",
                "unstable-options",
                "--format",
                "json",
                "--test",
                # Captured passing output rides the JSON event, so
                # _surfaced_test_lines can show SKIP/MEASURED lines.
                *([] if "--show-output" in test_args else ["--show-output"]),
                *test_args,
            ],
            env=binary_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        events: list[tuple[float, Mapping[str, object]]] = []
        for arrived, line in _stream_lines(process):
            parsed: object = _parse_event_line(line)
            if isinstance(parsed, dict):
                events.append((arrived, parsed))
                # Attest progress as it happens (#1051): translate each
                # test event into the explicit boundary lines dagrun's
                # tracker recognizes, flushed at once, so a CPU/wall kill
                # still shows every completed test and the ones in flight
                # instead of "0 test(s) completed". The events themselves
                # stay the timing record's only input; these lines are
                # output-only and precede the final summary line.
                if parsed.get("type") == "test" and isinstance(parsed.get("name"), str):
                    boundary_name = f"{prefix}{parsed['name']}"
                    boundary_kind = parsed.get("event")
                    if boundary_kind == "started":
                        print(f"##TEST-START {boundary_name}", flush=True)
                    elif boundary_kind in ("ok", "failed", "ignored"):
                        print(f"##TEST-END {boundary_name} {boundary_kind}", flush=True)
                if parsed.get("event") == "failed" and isinstance(parsed.get("stdout"), str):
                    failures.append(f"{prefix}{parsed.get('name')}:\n{parsed['stdout']}")
                elif isinstance((captured := parsed.get("stdout")), str):
                    for surfaced in _surfaced_test_lines(captured):
                        print(f"{surfaced} [{prefix}{parsed.get('name')}]", flush=True)
                    # Passing output served its purpose; do not retain
                    # it in the timing events.
                    parsed.pop("stdout", None)
            elif line:
                print(line, flush=True)
        process.wait()
        if process.returncode != 0:
            status = 1
        if events:
            for case in cases_from_libtest_events(events, gate=resolved_gate):
                cases.append(
                    CaseRecord(
                        "libtest", resolved_gate, f"{prefix}{case.case_id}", case.outcome, case.duration_s
                    )
                )
        elif listed_names:
            # The binary rejected the JSON stream (older libtest): rerun it
            # plainly and keep identities and outcomes without durations.
            rerun = subprocess.run(
                [executable, "--test", *test_args],
                env=binary_env,
                capture_output=True,
                text=True,
                check=False,
            )
            print(rerun.stdout, end="")
            print(rerun.stderr, end="", file=sys.stderr)
            if rerun.returncode != 0:
                status = 1
            for line in rerun.stdout.splitlines():
                match = re.match(r"^test (.+) \.\.\. (ok|FAILED|ignored)$", line.strip())
                if match is None:
                    continue
                outcome = {"ok": "pass", "FAILED": "fail", "ignored": "skip"}[match.group(2)]
                cases.append(
                    CaseRecord("libtest", resolved_gate, f"{prefix}{match.group(1)}", outcome, None)
                )

    doc_args = _doctest_cargo_args(cargo_args)
    doctest_list = subprocess.run(
        [argv[0], "test", *(doc_args or []), "--", "--list", *test_args],
        capture_output=True,
        text=True,
        check=False,
    ) if doc_args is not None else None
    doc_names: list[str] = []
    if doctest_list is not None and doctest_list.returncode != 0:
        # A broken rustdoc, or any Cargo error specific to the doc
        # build, mustn't read as a crate with no doctests: this
        # listing is the only gate those cases have, so swallowing it
        # would turn their whole coverage green by absence. Partial
        # output isn't an inventory either, so the phase doesn't run.
        print(doctest_list.stdout, end="")
        print(doctest_list.stderr, end="", file=sys.stderr)
        print(
            f"case-timings run-cargo: doctest --list exited "
            f"{doctest_list.returncode}",
            file=sys.stderr,
        )
        status = 1
    elif doctest_list is not None:
        doc_names = [
            line[: -len(": test")]
            for line in doctest_list.stdout.splitlines()
            if line.endswith(": test")
        ]
    if doc_names and doc_args is not None:
        inventory.extend(f"doc::{name}" for name in doc_names)
        doctors = subprocess.run(
            [argv[0], "test", *doc_args, "--", *test_args],
            capture_output=True,
            text=True,
            check=False,
        )
        print(doctors.stdout, end="")
        print(doctors.stderr, end="", file=sys.stderr)
        if doctors.returncode != 0:
            status = 1
        for line in doctors.stdout.splitlines():
            match = re.match(r"^test (.+) \.\.\. (ok|FAILED|ignored)$", line.strip())
            if match is None:
                continue
            # The run report suffixes compile-only doctests ("- compile",
            # "- compile fail"); --list does not. Strip to the listed name.
            doc_name = re.sub(r" - compile( fail)?$", "", match.group(1))
            outcome = {"ok": "pass", "FAILED": "fail", "ignored": "skip"}[match.group(2)]
            cases.append(
                CaseRecord("libtest", resolved_gate, f"doc::{doc_name}", outcome, None)
            )
    for leftover in _leftover_test_binaries(artifacts):
        print(
            f"case-timings run-cargo: test binary still running after the suite: {leftover}",
            file=sys.stderr,
        )
        status = 1
    for failure in failures:
        print(failure, file=sys.stderr)
    passed = sum(1 for case in cases if case.outcome == "pass")
    failed = sum(1 for case in cases if case.outcome in {"fail", "error"})
    print(
        f"case-timings run-cargo: {len(cases)} case(s), {passed} passed, {failed} failed "
        f"across {len(artifacts)} test binar(ies)"
    )
    emit_if_requested(runner="libtest", inventory=inventory, cases=cases, gate=resolved_gate)
    return status


# ---------------------------------------------------------------- CLI


def family_weights(report: TimingReport) -> dict[str, float]:
    """Total recorded seconds per pytest family (node ID before ``[``)."""

    weights: dict[str, float] = {}
    for case in report.primary_cases:
        if case.runner != "pytest":
            continue
        family = case.case_id.split("[", 1)[0]
        weights[family] = weights.get(family, 0.0) + (case.duration_s or 0.0)
    return weights


def _weights(directory: Path, out: Path) -> int:
    """Write the shard weights ``scripts/run_pytest_shard.py`` balances by."""

    verified = verify_directory(directory)
    for problem in verified.problems:
        print(f"case timings: {problem}", file=sys.stderr)
    if verified.problems:
        return 1
    weights = family_weights(verified)
    if not weights:
        print("case-timings: no pytest cases in the timing records", file=sys.stderr)
        return 1
    recorded = sum(
        1 for case in verified.primary_cases if case.runner == "pytest"
    )
    payload = {
        "schema": "pytest-shard-weights/v1",
        "recorded_cases": recorded,
        "total_seconds": round(sum(weights.values()), 3),
        "families": {family: round(weights[family], 3) for family in sorted(weights)},
    }
    out.write_text(json.dumps(payload, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    print(
        f"case-timings: wrote {len(weights)} family weights "
        f"({recorded} cases, {payload['total_seconds']} s) to {out}"
    )
    return 0


def _ingest(cases: list[CaseRecord], *, runner: str, gate: str, out: Path) -> int:
    if not cases:
        print("case-timings: no cases found in the input", file=sys.stderr)
        return 1
    path = write_records(
        out,
        runner=runner,
        gate=gate,
        inventory=[case.case_id for case in cases],
        cases=cases,
    )
    print(f"case-timings: wrote {len(cases)} case(s) to {path}")
    return 0


def _self_test() -> int:
    """Offline controls: every adapter, the verifier's refusals, and the bounds."""

    junit = cases_from_junit(
        '<testsuites><testsuite><testcase classname="m" name="t" time="0.5"/>'
        '<testcase classname="m" name="u" time="0"><skipped/></testcase>'
        "</testsuite></testsuites>",
        runner="pytest",
        gate="g",
    )
    assert [(case.case_id, case.outcome) for case in junit] == [
        ("m::t", "pass"),
        ("m::u", "skip"),
    ]
    libtest = cases_from_libtest_events(
        [
            (0.0, {"type": "test", "event": "started", "name": "a"}),
            (0.25, {"type": "test", "event": "ok", "name": "a"}),
        ],
        gate="g",
    )
    assert libtest[0].duration_s == 0.25
    # Terminal output interleaved onto an event line must not drop the case.
    interleaved = _parse_event_line(
        '\x1b[Klead › { "type": "test", "name": "b", "event": "ok" } trailing'
    )
    assert isinstance(interleaved, dict) and interleaved.get("name") == "b"
    assert _parse_event_line("plain test output, no event") is None
    tap = cases_from_node_tap("ok 1 - x\n  duration_ms: 10\n", gate="g")
    assert tap[0].duration_s == 0.01

    with tempfile.TemporaryDirectory(prefix="case-timings-self-test-") as raw:
        directory = Path(raw)
        write_records(
            directory,
            runner="pytest",
            gate="g",
            inventory=["a"],
            cases=[CaseRecord("pytest", "g", "a", "pass", 0.1)],
        )
        assert verify_directory(directory).problems == []
        write_records(
            directory,
            runner="pytest",
            gate="g",
            inventory=["a"],
            cases=[CaseRecord("pytest", "g", "a", "pass", 0.2)],
            nested=True,
        )
        report = verify_directory(directory)
        assert report.problems == [] and report.primary_count == 1 and report.nested_count == 1
        assert family_weights(report) == {"a": 0.1}
        (directory / "bad.json").write_text(
            json.dumps(
                {
                    "schema": SCHEMA,
                    "runner": "pytest",
                    "gate": "h",
                    "nested": False,
                    "inventory": ["gone"],
                    "cases": [],
                }
            ),
            encoding="utf-8",
        )
        assert any("missing" in problem for problem in verify_directory(directory).problems)
    print("case_timings --self-test: PASSED")
    return 0


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="run the offline controls")
    sub = parser.add_subparsers(dest="command")
    report = sub.add_parser("report", help="verify a timing directory and print the bounded report", description="Verify every timing record in --dir against its collected inventory exactly (each --expected-gate must have left a primary record), then print the bounded report: per-runner totals and the --slowest slowest cases.")
    report.add_argument("--dir", type=Path, required=True)
    report.add_argument("--slowest", type=int, default=20)
    report.add_argument(
        "--expected-gate",
        action="append",
        default=[],
        help="gate that must have left a primary record (repeatable)",
    )
    weights = sub.add_parser(
        "weights", help="write pytest family shard weights from a timing directory",
        description="Total recorded seconds per pytest family from the timing records in --dir and write the shard weights run_pytest_shard.py balances by to --out.",
    )
    weights.add_argument("--dir", type=Path, required=True)
    weights.add_argument("--out", type=Path, required=True)
    cargo = sub.add_parser("run-cargo", help="run cargo test with per-case timings", description="Run the cargo test command after -- with per-case timings for gate --gate: build with cargo test --no-run, stamp --stamp-package's donor and test binaries with this checkout's commit when it's named, execute each test binary's JSON event stream timed on arrival, inventory with --list, and run doctests as their own cases.")
    cargo.add_argument("--gate", default=None, help="owning validation gate")
    cargo.add_argument("--stamp-package", metavar="PACKAGE", default=None, help="stamp this package's donor and test binaries between the build and the run")
    cargo.add_argument("cargo_argv", nargs=argparse.REMAINDER, help="cargo test ... after --")
    for name, help_text, description_text in (
        ("ingest-junit", "normalize a JUnit XML file",
         "Normalize the JUnit XML FILE into one case-timing record for --gate "
         "(runner --runner) written to --out, in the shared agent-utils-case-timing/v1 schema."),
        ("ingest-playwright", "normalize a Playwright JSON report file",
         "Normalize the Playwright JSON report FILE into one case-timing record "
         "for --gate written to --out, in the shared agent-utils-case-timing/v1 schema."),
        ("ingest-node-tap", "normalize node:test TAP output from a file",
         "Normalize node:test TAP output read from FILE into one case-timing "
         "record for --gate written to --out, in the shared agent-utils-case-timing/v1 schema."),
        ("ingest-libtest-json", "normalize libtest JSON events from stdin, timed on arrival",
         "Normalize libtest JSON events read from stdin, timed on arrival, into "
         "one case-timing record for --gate written to --out, in the shared "
         "agent-utils-case-timing/v1 schema."),
    ):
        ingest = sub.add_parser(name, help=help_text, description=description_text)
        if name != "ingest-libtest-json":
            ingest.add_argument("file", type=Path)
        ingest.add_argument("--runner", default=None, help="runner name (ingest-junit only)")
        ingest.add_argument("--gate", required=True, help="owning validation gate")
        ingest.add_argument("--out", type=Path, required=True, help="timing record directory")
    args = parser.parse_args(argv)
    if args.self_test:
        if args.command is not None:
            parser.error("--self-test does not take a subcommand")
        return _self_test()
    if args.command == "weights":
        return _weights(args.dir, args.out)
    if args.command == "run-cargo":
        cargo_argv = list(args.cargo_argv)
        if cargo_argv[:1] == ["--"]:
            cargo_argv = cargo_argv[1:]
        return _run_cargo(cargo_argv, gate=args.gate, stamp_package=args.stamp_package)
    if args.command == "report":
        verified = verify_directory(args.dir, expected_gates=args.expected_gate)
        for line in render_report(verified, slowest=args.slowest):
            print(line)
        for gate in verified.missing_gates:
            print(
                f"case timings: expected timing gate {gate} left no primary timing record",
                file=sys.stderr,
            )
        for problem in verified.problems:
            print(f"case timings: {problem}", file=sys.stderr)
        return 1 if verified.problems or verified.missing_gates else 0
    if args.command == "ingest-junit":
        runner = args.runner or "junit"
        return _ingest(
            cases_from_junit(args.file.read_text(encoding="utf-8"), runner=runner, gate=args.gate),
            runner=runner,
            gate=args.gate,
            out=args.out,
        )
    if args.command == "ingest-playwright":
        payload: object = json.loads(args.file.read_text(encoding="utf-8"))
        if not isinstance(payload, dict):
            print("case-timings: Playwright report is not a JSON object", file=sys.stderr)
            return 1
        return _ingest(
            cases_from_playwright(payload, gate=args.gate),
            runner="playwright",
            gate=args.gate,
            out=args.out,
        )
    if args.command == "ingest-node-tap":
        return _ingest(
            cases_from_node_tap(args.file.read_text(encoding="utf-8"), gate=args.gate),
            runner="node-test",
            gate=args.gate,
            out=args.out,
        )
    if args.command == "ingest-libtest-json":
        events: list[tuple[float, Mapping[str, object]]] = []
        for raw_line in sys.stdin:
            arrived = time.monotonic()
            line = raw_line.strip()
            if not line.startswith("{"):
                continue
            try:
                parsed: object = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(parsed, dict):
                events.append((arrived, parsed))
        return _ingest(
            cases_from_libtest_events(events, gate=args.gate),
            runner="libtest",
            gate=args.gate,
            out=args.out,
        )
    parser.error("a subcommand or --self-test is required")


if __name__ == "__main__":
    raise SystemExit(main())
