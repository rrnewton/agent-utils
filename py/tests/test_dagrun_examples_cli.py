"""The examples harness as a command line (#3414 dagrun-examples-cli).

The gate runs this script for both engines, so its text is a step log
before it's anything else: a heading per example, the engine's own
output where the engine put it, and the validated count at the end.
These cases pin that shape beside the JSON document, and they pin the
judgements the harness makes on its own -- which files are shipped
examples, what budget the runner honestly has, and whether a refusal
is the documented pre-spawn one -- because a green gate that quietly
skipped a `.yml` example or accepted a refusal somebody printed from
a guest isn't evidence about the examples at all.

No case runs a shipped example. A fake engine answers through the
same `subprocess.run` boundary the real one uses, honouring `text=`
the way the real call does, so bad bytes fail here exactly where
they'd fail in the gate. The real Python engine's two refusals were
probed while this slice was written, and their exact lines are the
fixtures below; `examples.run.python` and `examples.run.rust` are
the live proof, and they're the farm's.
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path
from types import FrameType, ModuleType, SimpleNamespace
import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
SCRIPT = SCRIPTS / "check_dagrun_examples.py"
sys.path.insert(0, str(SCRIPTS))

import case_timings  # noqa: E402

WIDTH_REFUSAL = (
    b"dagrun: run: --max-cpus 4 cannot lower guest parallelism for step(s) "
    b"that offer no width channel: build.app (preferred_inner_jobs=8); this "
    b"machine must declare one -- set cmdtype to a known value, set "
    b"$DAGRUN_JOBS_ENV to the guest's worker-count ENV VAR (e.g. "
    b"CARGO_BUILD_JOBS), or set the step's jobs_flag to its worker-count "
    b"OPTION -- or reduce preferred_inner_jobs, or raise --max-cpus\n"
)
MEMORY_REFUSAL = (
    "dagrun: warning: cgroup boxing not established\n"
    "dagrun: --max-mem 1073741824: REFUSED — minimum runnable footprint "
    "17179869184 bytes cannot fit safely within budget 1073741824 bytes\n"
).encode()


def _checker() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "_dagrun_examples_cli_under_test", SCRIPT
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _completed(
    argv: list[str],
    returncode: int,
    kwargs: dict[str, object],
    stdout: bytes = b"",
    stderr: bytes = b"",
) -> subprocess.CompletedProcess[bytes] | subprocess.CompletedProcess[str]:
    """One fake engine answer, decoded strictly if the caller asked for text.

    Text mode also translates newlines the way the real call does,
    because a fake that kept the carriage returns a real text capture
    eats would let an inexact replay pass here.
    """
    if not kwargs.get("capture_output"):
        return subprocess.CompletedProcess(argv, returncode)
    if kwargs.get("text"):
        def text(data: bytes) -> str:
            decoded = data.decode(
                errors=str(kwargs.get("errors") or "strict"))
            return decoded.replace("\r\n", "\n").replace("\r", "\n")

        return subprocess.CompletedProcess(
            argv, returncode, text(stdout), text(stderr))
    return subprocess.CompletedProcess(argv, returncode, stdout, stderr)


class Harness:
    """A throwaway tree of examples and a fake engine that records its calls."""

    def __init__(
        self,
        checker: ModuleType,
        root: Path,
        monkeypatch: pytest.MonkeyPatch,
        *,
        jobs: int = 8,
        memory: int | None = 1 << 35,
    ) -> None:
        self.checker = checker
        self.root = root
        self.monkeypatch = monkeypatch
        self.calls: list[tuple[list[str], dict[str, object]]] = []
        self.answers: dict[str, tuple[int, bytes, bytes] | BaseException] = {}
        self.profile_error: Exception | None = None
        (root / "examples").mkdir(parents=True, exist_ok=True)
        monkeypatch.setattr(checker, "REPO_ROOT", root)
        monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: jobs)
        monkeypatch.setattr(checker, "_effective_memory_budget_bytes", lambda: memory)
        monkeypatch.setattr(
            checker, "_engine", lambda _name: (["fake-dagrun"], {"PATH": "/usr/bin"})
        )
        monkeypatch.setattr(checker.subprocess, "run", self._run)
        monkeypatch.setattr(checker, "_profile_smoke", self._smoke)
        monkeypatch.delenv("AGENT_UTILS_VALIDATION_JOBS", raising=False)
        monkeypatch.delenv(case_timings.TIMING_DIR_ENV, raising=False)

    def example(self, name: str) -> Path:
        path = self.root / "examples" / name
        path.write_text("{}", encoding="utf-8")
        return path

    def _run(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[bytes] | subprocess.CompletedProcess[str]:
        self.calls.append((list(argv), dict(kwargs)))
        name = Path(argv[argv.index("--dag") + 1]).name
        answer = self.answers.get(name, (0, b"", b""))
        if isinstance(answer, BaseException):
            raise answer
        returncode, stdout, stderr = answer
        return _completed(argv, returncode, kwargs, stdout, stderr)

    def _smoke(self, *_args: object, **_kwargs: object) -> None:
        if self.profile_error is not None:
            raise self.profile_error


@pytest.fixture()
def checker() -> ModuleType:
    return _checker()


def _harness(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    jobs: int = 8,
    memory: int | None = 1 << 35,
) -> Harness:
    return Harness(checker, tmp_path, monkeypatch, jobs=jobs, memory=memory)


def _line_number(text: str, *, after: bool = False) -> int:
    """One script line by its exact text, or the next line code runs on.

    Naming the line rather than its number keeps an interrupt case
    aimed at the bookkeeping it means when the script around it moves,
    and the assertion says so loudly if that line ever goes away.
    """
    lines = SCRIPT.read_text(encoding="utf-8").splitlines()
    matches = [index for index, line in enumerate(lines, 1)
               if line.strip() == text]
    assert len(matches) == 1, (text, matches)
    number = matches[0]
    if after:
        number += 1
        while not lines[number - 1].strip() \
                or lines[number - 1].strip().startswith("#"):
            number += 1
    return number


@contextmanager
def _interrupt_on_line(number: int, *, nth: int = 1) -> Iterator[None]:
    """One ``KeyboardInterrupt`` as the script reaches ``number``.

    A signal doesn't ask which call boundary it may land on, so the
    cases that care about a particular line put it there directly
    instead of hoping a monkeypatched call sits close enough. A loop
    line can be aimed at a later pass, which is how a second signal
    finds the finish path's ``try:`` while it's going round again.
    """
    fired: list[int] = []
    seen: list[int] = []

    def trace(
        frame: FrameType, event: str, _arg: object
    ) -> Callable[[FrameType, str, object], object] | None:
        if frame.f_code.co_filename != str(SCRIPT):
            return None
        if event == "line" and frame.f_lineno == number and not fired:
            seen.append(1)
            if len(seen) < nth:
                return trace
            fired.append(1)
            sys.settrace(None)
            raise KeyboardInterrupt
        return trace

    sys.settrace(trace)  # type: ignore[arg-type]
    try:
        yield
    finally:
        sys.settrace(None)
    assert fired, f"line {number} wasn't reached {nth} time(s)"


def _line_in_finish(text: str) -> int:
    """One finish-path line by its exact text, inside ``finish``.

    The stages share their spellings with the rest of the script --
    every ``try:`` looks alike -- so the search starts at the nested
    definition and stops at the next one.
    """
    lines = SCRIPT.read_text(encoding="utf-8").splitlines()
    start = _line_number("def finish(exit_code: int, *, report: bool = True) -> int:")
    end = _line_number("def interrupted() -> int:")
    matches = [index for index in range(start, end)
               if lines[index - 1].strip() == text]
    assert len(matches) == 1, (text, matches)
    return matches[0]


def test_the_inventory_is_every_shipped_example_the_loader_reads(
    checker: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    for name in (
        "01-a.json",
        "02-b.YAML",
        "03-c.yml",
        "04-d.JSON",
        ".05-hidden.json",
        "06-e.yaml",
    ):
        harness.example(name)
    (tmp_path / "examples" / "README.md").write_text("docs", encoding="utf-8")
    (tmp_path / "examples" / "dagrun-scaling-workload.py").write_text("pass", encoding="utf-8")
    nested = tmp_path / "examples" / "fragments"
    nested.mkdir()
    (nested / "07-fragment.yaml").write_text("{}", encoding="utf-8")
    (tmp_path / "examples" / "08-link.json").symlink_to(
        tmp_path / "examples" / "01-a.json"
    )

    # JSON first and YAML after it, the order the gate has always used,
    # with the spellings the loader accepts no longer missing from it.
    assert [path.name for path in checker._examples()] == [
        ".05-hidden.json",
        "01-a.json",
        "04-d.JSON",
        "08-link.json",
        "02-b.YAML",
        "03-c.yml",
        "06-e.yaml",
    ]


@pytest.mark.parametrize("kind", ["directory", "fifo", "broken-link"])
def test_an_example_that_isnt_a_regular_file_fails_by_name(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    kind: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    bad = tmp_path / "examples" / "02-bad.yaml"
    if kind == "directory":
        bad.mkdir()
    elif kind == "fifo":
        os.mkfifo(bad)
    else:
        bad.symlink_to(tmp_path / "examples" / "missing.yaml")

    assert checker.main(["--engine", "python", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert document["exit_code"] == 1
    assert "02-bad.yaml" in document["message"]
    assert document["message"] in captured.err
    assert harness.calls == []


def test_no_examples_is_a_named_failure_rather_than_a_traceback(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    _harness(checker, tmp_path, monkeypatch)
    assert checker.main(["--engine", "rust", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert "no " in document["message"] and "examples" in document["message"]
    assert document["message"] in captured.err


def test_the_memory_budget_reads_the_runner_it_is_actually_on(
    checker: ModuleType, tmp_path: Path
) -> None:
    root = tmp_path / "cgroup"
    # Deeper than the old 64-level walk, with the tight cap above it and
    # a finite zero below the root: both are properties of this runner.
    parts = [f"level{index}" for index in range(80)]
    deep = root.joinpath(*parts)
    deep.mkdir(parents=True)
    (root / "memory.max").write_text("max\n", encoding="utf-8")
    (root / parts[0] / "memory.max").write_text("1073741824\n", encoding="utf-8")
    proc = tmp_path / "proc-cgroup"
    proc.write_text("0::/" + "/".join(parts) + "\n", encoding="utf-8")
    cap = checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc)
    assert cap == 1073741824
    (deep / "memory.max").write_text("0\n", encoding="utf-8")
    cap = checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc)
    assert cap == 0
    assert checker._memory_budget_bytes(cgroup_cap=cap, mem_total=1 << 35) == 0
    assert checker._expected_memory_refusal(checker.FIXED_MEMORY_EXAMPLE, 0)

    # A path that leaves the hierarchy, two v2 lines, and a cap the
    # kernel wouldn't write are unreadable signals, not budgets.
    for text in ("0::/../../etc\n", "0::/a\n0::/b\n", "0::/a/./b\n"):
        proc.write_text(text, encoding="utf-8")
        assert (
            checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc)
            is None
        ), text
    proc.write_text("0::/\n", encoding="utf-8")
    for raw in ("1_000\n", "+1000\n", "-1000\n", "1000 bytes\n", ""):
        (root / "memory.max").write_text(raw, encoding="utf-8")
        assert (
            checker._ancestor_memory_cap_bytes(cgroup_root=root, proc_cgroup=proc)
            is None
        ), raw


def test_mem_total_needs_the_kernels_own_line(
    checker: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    meminfo = tmp_path / "meminfo"
    real_path = Path

    def fake_path(raw: str) -> Path:
        return meminfo if raw == "/proc/meminfo" else real_path(raw)

    monkeypatch.setattr(checker, "Path", fake_path)
    meminfo.write_text("MemTotal:       16384000 kB\nMemFree: 1 kB\n", encoding="utf-8")
    assert checker._mem_total_bytes() == 16384000 * 1024
    for text in (
        "MemTotal: 16384000 MB\n",
        "MemTotal: -5 kB\n",
        "MemTotal: 0 kB\n",
        "MemTotal: 16_384_000 kB\n",
        "MemTotal: 16384000 kB\nMemTotal: 1 kB\n",
        "MemFree: 1 kB\n",
    ):
        meminfo.write_text(text, encoding="utf-8")
        assert checker._mem_total_bytes() is None, text


def test_a_huge_jobs_budget_clamps_instead_of_crashing(checker: ModuleType) -> None:
    assert (
        checker._validation_jobs(
            {"AGENT_UTILS_VALIDATION_JOBS": "9" * 5000}, effective_jobs=64
        )
        == 8
    )
    assert (
        checker._validation_jobs(
            {"AGENT_UTILS_VALIDATION_JOBS": "0004"}, effective_jobs=64
        )
        == 4
    )
    for raw in ("0", "000", "+4", " 4", "4.0", ""):
        with pytest.raises(ValueError):
            checker._validation_jobs(
                {"AGENT_UTILS_VALIDATION_JOBS": raw}, effective_jobs=64
            )


def test_the_text_keeps_the_shape_the_gate_log_has_always_had(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example("02-b.yaml")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")

    assert checker.main(["--engine", "python"]) == 0
    captured = capfd.readouterr()
    assert captured.out == (
        "examples[python]: examples/01-a.json\n"
        "examples[python]: examples/02-b.yaml\n"
        "examples[python]: 2 validated\n"
    )
    assert captured.err == ""
    # The engine inherits both streams, so its output stays live and in
    # order in the step log rather than arriving captured at the end.
    assert all(not call[1].get("capture_output") for call in harness.calls)
    assert all(call[1].get("stdout") is None for call in harness.calls)
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"]
    )
    assert report.problems == []
    assert {case.case_id for case in report.primary_cases} == {
        "examples/01-a.json",
        "examples/02-b.yaml",
        "profile-smoke",
    }


def test_json_carries_every_result_and_the_engine_speaks_on_stderr(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch, jobs=4, memory=1073741824)
    harness.example("01-a.json")
    harness.example(checker.FIXED_WIDTH_EXAMPLE)
    harness.example(checker.FIXED_MEMORY_EXAMPLE)
    harness.answers[checker.FIXED_WIDTH_EXAMPLE] = (2, b"", WIDTH_REFUSAL)
    harness.answers[checker.FIXED_MEMORY_EXAMPLE] = (2, b"", MEMORY_REFUSAL)
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.rust")

    assert checker.main(["--engine", "rust", "--json"]) == 0
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert captured.out.count("\n") == 1
    assert document["schema"] == "dagrun-examples-check/v1"
    assert document["ok"] is True and document["exit_code"] == 0
    assert document["engine"] == "rust"
    assert document["validation_jobs"] == 4
    assert document["memory_budget_bytes"] == 1073741824
    assert document["timing_error"] is None
    assert document["not_run"] == []
    assert [(r["case"], r["status"]) for r in document["results"]] == [
        ("examples/01-a.json", "pass"),
        (f"examples/{checker.FIXED_WIDTH_EXAMPLE}", "expected_refusal"),
        (f"examples/{checker.FIXED_MEMORY_EXAMPLE}", "expected_refusal"),
        ("profile-smoke", "pass"),
    ]
    assert document["inventory"] == [r["case"] for r in document["results"]]
    assert all(r["elapsed_s"] >= 0 for r in document["results"])
    # An ordinary example's stdout can't reach the document's stream.
    ordinary = harness.calls[0][1]
    assert ordinary.get("stdout") == 2
    assert "examples[rust]: examples/01-a.json" in captured.err
    assert "correctly refused at 4 CPU(s)" in captured.err
    assert "correctly refused at 1073741824 byte(s)" in captured.err
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.rust"]
    )
    assert report.problems == []
    assert {case.case_id: case.outcome for case in report.primary_cases} == {
        "examples/01-a.json": "pass",
        f"examples/{checker.FIXED_WIDTH_EXAMPLE}": "skip",
        f"examples/{checker.FIXED_MEMORY_EXAMPLE}": "skip",
        "profile-smoke": "pass",
    }
    # The memory example was offered the runner's real budget, whole.
    memory_call = harness.calls[2][0]
    assert memory_call[memory_call.index("--max-mem") + 1] == "1073741824"


@pytest.mark.parametrize(
    "stdout,stderr",
    [
        # The refusal words on stdout, where a guest could print them.
        (MEMORY_REFUSAL, b""),
        # An earlier, smaller budget line in front of a refusal that
        # names a budget larger than this runner's.
        (
            b"",
            b"note: budget 10 bytes\n"
            + MEMORY_REFUSAL.replace(b"1073741824", b"8589934592"),
        ),
        # The right words, but not as the engine's own refusal line.
        (b"", b"REFUSED minimum runnable footprint 17179869184 bytes budget 10 bytes\n"),
        # A refusal after the step started.
        (b"[build.dagrun] START\n", MEMORY_REFUSAL),
        # A footprint shrunk to fit.
        (b"", MEMORY_REFUSAL.replace(b"17179869184", b"1073741824")),
    ],
)
def test_a_memory_refusal_is_the_engines_line_and_nothing_looser(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    stdout: bytes,
    stderr: bytes,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch, memory=1073741824)
    harness.example(checker.FIXED_MEMORY_EXAMPLE)
    harness.answers[checker.FIXED_MEMORY_EXAMPLE] = (2, stdout, stderr)

    assert checker.main(["--engine", "python", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["results"][0]["status"] == "fail"
    assert document["results"][0]["engine_exit_code"] == 2
    assert document["not_run"] == ["profile-smoke"]
    assert "expected" in captured.err


@pytest.mark.parametrize(
    "stdout,stderr",
    [
        (WIDTH_REFUSAL, b""),
        (b"", WIDTH_REFUSAL.replace(b"--max-cpus 4", b"--max-cpus 7")),
        (b"[build] make -j8 build\n", WIDTH_REFUSAL),
        (b"", b"cannot lower guest parallelism build.app (preferred_inner_jobs=8)\n"),
    ],
)
def test_a_width_refusal_is_the_engines_line_at_this_budget(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    stdout: bytes,
    stderr: bytes,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch, jobs=4)
    harness.example(checker.FIXED_WIDTH_EXAMPLE)
    harness.answers[checker.FIXED_WIDTH_EXAMPLE] = (2, stdout, stderr)

    assert checker.main(["--engine", "python", "--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["results"][0]["status"] == "fail"


def test_bad_engine_bytes_replay_exactly_instead_of_crashing_the_check(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfdbinary: pytest.CaptureFixture[bytes],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch, jobs=4)
    harness.example(checker.FIXED_WIDTH_EXAMPLE)
    harness.answers[checker.FIXED_WIDTH_EXAMPLE] = (
        2,
        b"guest\r\nmid\rlast\xff\xfe\r\n",
        b"eng\r\nerr\x80\r",
    )
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")

    assert checker.main(["--engine", "python"]) == 1
    captured = capfdbinary.readouterr()
    # Carriage returns included: a text capture's universal newlines
    # had eaten them before anything here could replay the bytes.
    assert b"guest\r\nmid\rlast\xff\xfe\r\n" in captured.out
    assert b"eng\r\nerr\x80\r" in captured.err
    assert b"expected documented fixed-width refusal" in captured.err
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"]
    )
    assert report.problems == []
    assert [case.outcome for case in report.primary_cases] == ["fail"]


@pytest.mark.parametrize(
    "returncode,note",
    [(3, "exited 3"), (2, "exited 2"), (-9, "signal 9"), (75, "exited 75")],
)
def test_an_engine_failure_is_exit_one_with_its_own_code_named(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    returncode: int,
    note: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example("02-b.json")
    harness.answers["01-a.json"] = (returncode, b"", b"")

    # Exit 2 belongs to a bad command line here, so the engine's own 2
    # can't pass through and impersonate one.
    assert checker.main(["--engine", "python", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    result = document["results"][0]
    assert result["status"] == "fail"
    assert result["engine_exit_code"] == (None if returncode < 0 else returncode)
    assert result["signal"] == (-returncode if returncode < 0 else None)
    assert note in result["message"] and note in captured.err
    assert document["not_run"] == ["examples/02-b.json", "profile-smoke"]
    assert len(harness.calls) == 1


def test_an_engine_that_cant_start_is_a_timed_failure(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.answers["01-a.json"] = FileNotFoundError(2, "No such file", "fake-dagrun")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.rust")

    assert checker.main(["--engine", "rust", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["results"][0]["status"] == "fail"
    assert document["results"][0]["engine_exit_code"] is None
    assert "cannot start" in document["results"][0]["message"]
    assert "cannot start" in captured.err
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.rust"]
    )
    assert [case.outcome for case in report.primary_cases] == ["fail"]


def _smoke_engine(
    checker: ModuleType,
    monkeypatch: pytest.MonkeyPatch,
    *,
    returncode: int = 0,
    stdout: bytes = b"per-step profile:\nprofile.smoke 1\n",
    stderr: bytes = b"",
    csv_text: str | None = "step,wall_s\nprofile.smoke,0.1\n",
    store_is_directory: bool = False,
) -> list[dict[str, object]]:
    calls: list[dict[str, object]] = []

    def fake_run(argv: list[str], **kwargs: object) -> object:
        calls.append(dict(kwargs))
        root = Path(str(kwargs["cwd"]))
        if csv_text is not None or store_is_directory:
            store = root / ".dagrun" / "profiles"
            store.mkdir(parents=True, exist_ok=True)
            if store_is_directory:
                (store / "step_profiles_1.csv").mkdir()
            else:
                assert csv_text is not None
                (store / "step_profiles_1.csv").write_text(csv_text, encoding="utf-8")
        return _completed(argv, returncode, kwargs, stdout, stderr)

    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    return calls


def test_the_profile_smoke_judges_the_store_the_engine_wrote(
    checker: ModuleType, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = _smoke_engine(checker, monkeypatch)
    checker._profile_smoke(["fake-dagrun"], {"DAGRUN_PROFILE_DIR": "/elsewhere"}, validation_jobs=4)
    environment = calls[0]["env"]
    assert isinstance(environment, dict)
    assert "DAGRUN_PROFILE_DIR" not in environment

    for kwargs in (
        # A second `step` column shadows the one the producer wrote.
        {"csv_text": "step,step\nwrong,profile.smoke\n"},
        {"csv_text": "step,wall_s\nprofile.smoke,0.1,extra\n"},
        {"csv_text": "step,wall_s\nprofile.smoke\n"},
        {"csv_text": ""},
        {"csv_text": "name,wall_s\nprofile.smoke,0.1\n"},
        {"store_is_directory": True, "csv_text": None},
        {"csv_text": None},
        {"stdout": b"no table here\n"},
    ):
        _smoke_engine(checker, monkeypatch, **kwargs)
        with pytest.raises(RuntimeError):
            checker._profile_smoke(["fake-dagrun"], {}, validation_jobs=4)


def test_the_profile_smoke_names_bad_bytes_and_a_missing_engine(
    checker: ModuleType, monkeypatch: pytest.MonkeyPatch
) -> None:
    _smoke_engine(
        checker, monkeypatch, returncode=3, stdout=b"said \xff\n", stderr=b"and \x80\n"
    )
    with pytest.raises(RuntimeError) as caught:
        checker._profile_smoke(["fake-dagrun"], {}, validation_jobs=4)
    assert "exit 3" in str(caught.value)

    def missing(argv: list[str], **_kwargs: object) -> object:
        raise FileNotFoundError(2, "No such file", argv[0])

    monkeypatch.setattr(checker.subprocess, "run", missing)
    with pytest.raises(RuntimeError, match="cannot start"):
        checker._profile_smoke(["fake-dagrun"], {}, validation_jobs=4)


def test_a_profile_failure_and_a_timing_failure_both_reach_the_document(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.profile_error = RuntimeError("default profile store has 0 step CSVs")
    assert checker.main(["--engine", "python", "--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    assert document["results"][-1]["case"] == "profile-smoke"
    assert document["results"][-1]["status"] == "fail"
    assert "0 step CSVs" in document["results"][-1]["message"]

    # The check passed, but the evidence a caller asked for didn't land,
    # so the run isn't a success and the results still say what ran.
    harness.profile_error = None
    blocked = tmp_path / "blocked"
    blocked.write_text("not a directory", encoding="utf-8")
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(blocked / "timings"))
    assert checker.main(["--engine", "python", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["ok"] is False and document["exit_code"] == 1
    assert document["timing_error"]
    assert document["timing_error"] in captured.err
    assert [r["status"] for r in document["results"]] == ["pass", "pass"]


def test_an_interrupt_is_130_with_the_attempted_cases_timed(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example("02-b.json")
    harness.answers["02-b.json"] = KeyboardInterrupt()
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")

    assert checker.main(["--engine", "python", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["exit_code"] == 130 and document["ok"] is False
    assert [r["status"] for r in document["results"]] == ["pass", "interrupted"]
    assert document["not_run"] == ["profile-smoke"]
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"]
    )
    assert report.problems == []
    assert {case.case_id: case.outcome for case in report.primary_cases} == {
        "examples/01-a.json": "pass",
        "examples/02-b.json": "fail",
    }


@pytest.mark.parametrize(
    "argv",
    [
        [],
        ["--engine", "python", "--engine", "rust"],
        ["--engine", "python", "--engine", "python"],
        ["--engine", "go"],
        ["--engine", "python", "extra"],
        ["--engine", "python", "--unknown"],
        ["--engine"],
    ],
)
def test_a_bad_line_does_no_work_and_answers_the_error_document(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    argv: list[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    with pytest.raises(SystemExit) as caught:
        checker.main([*argv, "--json"])
    assert caught.value.code == 2
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert document["exit_code"] == 2
    assert document["message"] in captured.err
    assert harness.calls == []


def test_the_jobs_environment_is_judged_before_anything_runs(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "four")
    with pytest.raises(SystemExit) as caught:
        checker.main(["--engine", "python", "--json"])
    assert caught.value.code == 2
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert "AGENT_UTILS_VALIDATION_JOBS" in document["message"]
    assert document["message"] in captured.err
    assert harness.calls == []


def test_an_abbreviation_the_parser_finished_still_runs(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    assert checker.main(["--eng", "python", "--jso"]) == 0
    assert json.loads(capfd.readouterr().out)["ok"] is True
    # Only the exact flag earns a document for a line the parser refuses.
    with pytest.raises(SystemExit):
        checker.main(["--engine", "python", "--json=1"])
    assert capfd.readouterr().out == ""


def test_the_help_describes_the_line_and_a_closed_stdout_isnt_a_success(
    checker: ModuleType, capfd: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit) as caught:
        checker.main(["--help"])
    assert caught.value.code == 0
    help_text = capfd.readouterr().out
    for words in (
        "--engine",
        "python",
        "rust",
        "--json",
        "dagrun-examples-check/v1",
        "AGENT_UTILS_VALIDATION_JOBS",
        "AGENT_UTILS_CASE_TIMING_DIR",
        "Exit 1",
        "130",
        "Examples:",
        "check_dagrun_examples.py --engine python",
        "check_dagrun_examples.py --engine rust --json",
    ):
        assert words in help_text, words

    done = subprocess.run(
        ["/bin/sh", "-c", 'exec 1>&-; exec "$0" "$1" --help',
         sys.executable, str(SCRIPT)],
        capture_output=True, text=True, timeout=30,
        env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
    assert done.returncode == 2
    assert "cannot write the help" in done.stderr


def test_a_raw_byte_in_a_name_stays_readable_and_distinct(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    raw = os.fsdecode(b"01-\xff.json")
    literal = "02-\\udcff.json"
    harness.example(raw)
    harness.example(literal)
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")

    assert checker.main(["--engine", "python", "--json"]) == 0
    document = json.loads(capfd.readouterr().out)
    cases = [r["case"] for r in document["results"]]
    assert "examples/01-\\udcff.json" in cases
    assert "examples/02-\\u005cudcff.json" in cases
    assert len(set(cases)) == len(cases)
    # Two records of one run name its cases one way. The timing record
    # used to carry the lone surrogate the document had already shown.
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"])
    assert report.problems == []
    assert sorted(case.case_id for case in report.primary_cases) == sorted(cases)


def test_the_engine_command_keeps_the_gate_channels_it_needs(
    checker: ModuleType, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("AGENT_UTILS_VALIDATION_JOBS", "4")
    monkeypatch.setenv("DAGRUN_DELEGATED_CGROUP", "/delegated")
    monkeypatch.setenv("PYTHONPATH", "/caller")
    command, environment = checker._engine("python")
    assert command == [sys.executable, "-m", "dagrun"]
    # The jobs channel is this harness's own control, while the
    # delegated cgroup is how the outer gate boxes the nested run.
    assert "AGENT_UTILS_VALIDATION_JOBS" not in environment
    assert environment["DAGRUN_DELEGATED_CGROUP"] == "/delegated"
    assert environment["PYTHONPATH"].split(os.pathsep)[0].endswith("/py")
    assert environment["PYTHONPATH"].split(os.pathsep)[1] == "/caller"
    command, _ = checker._engine("rust")
    assert command[0].endswith("/rs/bin/dagrun")


def _memory_line(source: str, named: object, footprint: object = 17179869184) -> str:
    return (
        f"dagrun: {source}: REFUSED — minimum runnable footprint "
        f"{footprint} bytes cannot fit safely within budget {named} bytes"
    )


def test_a_long_run_of_zeros_is_a_number_rather_than_a_crash(
    checker: ModuleType, tmp_path: Path
) -> None:
    # Both readers bounded the stripped length and then converted the
    # original, so the one spelling the length check couldn't see was
    # the one Python's digit limit refused.
    assert checker._is_documented_memory_refusal(
        2, _memory_line("--max-mem 0", "0" * 5000) + "\n", budget=0)
    assert checker._is_documented_memory_refusal(
        2, _memory_line("--max-mem 1", "0" * 5000 + "1") + "\n", budget=1)
    root = tmp_path / "cgroup"
    root.mkdir()
    proc = tmp_path / "proc"
    proc.write_text("0::/\n", encoding="utf-8")
    for raw, expected in (
        ("0" * 5000 + "\n", 0),
        ("0" * 5000 + "1\n", 1),
        ("\u00a01000\u00a0\n", None),
        (" 1000 \n", None),
        ("1000\r\n", None),
        ("max\n", None),
    ):
        (root / "memory.max").write_text(raw, encoding="utf-8")
        assert checker._ancestor_memory_cap_bytes(
            cgroup_root=root, proc_cgroup=proc) == expected, raw[:20]
    # A cgroup path that doesn't exist isn't a slice without the
    # controller, so it doesn't earn the root's cap.
    (root / "memory.max").write_text("1000\n", encoding="utf-8")
    proc.write_text("0::/no/such/slice\n", encoding="utf-8")
    assert checker._ancestor_memory_cap_bytes(
        cgroup_root=root, proc_cgroup=proc) is None


def test_the_refusal_line_is_the_producers_line_whole(checker: ModuleType) -> None:
    budget = 1073741824
    valid = _memory_line(f"--max-mem {budget}", budget)
    # The graph contract's fakes keep working: a plain source at the
    # passed budget may name a tighter ceiling, truncated or not, and
    # an effective source names the budget the engine planned with.
    assert checker._is_documented_memory_refusal(
        2, _memory_line(f"--max-mem {budget}", 1 << 29), budget=budget)
    assert checker._is_documented_memory_refusal(
        2, _memory_line("effective --max-mem 10 bytes", 10) + "\n",
        budget=budget)
    for stderr in (
        _memory_line("--max-mem 8589934592", 10) + "\n",
        _memory_line("effective --max-mem 8589934592 bytes", 10) + "\n",
        _memory_line("--max-mem " + "9" * 5000, 10) + "\n",
        _memory_line(f"--max-mem {budget}", budget, 4294967296) + "\n",
        valid + "\n" + valid + "\n",
        valid + "\n" + _memory_line("--max-mem 8589934592", 8589934592) + "\n",
        _memory_line("--max-mem 8589934592", 8589934592) + "\n" + valid + "\n",
        "warning\x0b" + valid + "\x0bmore",
        "warning\u2028" + valid,
        valid + " \n",
        valid + "\r\n",
    ):
        assert not checker._is_documented_memory_refusal(
            2, stderr, budget=budget), stderr[:80]
    # A refusal-shaped line on stdout is a second answer, not chatter.
    assert not checker._is_documented_memory_refusal(
        2, valid + "\n", budget=budget, stdout=valid + "\n")
    assert checker._is_documented_memory_refusal(
        2, "dagrun: warning: cgroup boxing not established\n" + valid + "\n",
        budget=budget, stdout="ordinary chatter\n")

    opening = (
        "dagrun: run: --max-cpus 4 cannot lower guest parallelism for "
        "step(s) that offer no width channel: build.app "
        "(preferred_inner_jobs=8)"
    )
    real = WIDTH_REFUSAL.decode()
    assert checker._is_documented_width_refusal(2, "", real, validation_jobs=4)
    assert checker._is_documented_width_refusal(
        2, "", opening, validation_jobs=4)
    for stderr in (
        opening + "; ran anyway\n",
        opening + ";x\n",
        opening + ", z.step (preferred_inner_jobs=9); this machine\n",
        real + real,
        real.replace("--max-cpus 4", "--max-cpus 7") + real,
        real + real.replace("--max-cpus 4", "--max-cpus 7"),
        "w\x0b" + real,
        "w\u2028" + real,
        opening + " \n",
    ):
        assert not checker._is_documented_width_refusal(
            2, "", stderr, validation_jobs=4), stderr[:80]
    assert not checker._is_documented_width_refusal(
        2, real, real, validation_jobs=4)


@pytest.mark.parametrize(
    "name",
    ["09-new.txt", "10-noext", "11-c.json.txt", "12-d.dag", "13-e.JSON ",
     "workload.py", "README.txt"],
)
def test_an_example_outside_three_extensions_fails_by_name(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    name: str,
) -> None:
    # Anything that isn't YAML loads as JSON, so each of these would
    # ship documented and unrun while the gate stayed green.
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example(name)
    assert checker.main(["--engine", "python", "--json"]) == 1
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert name in document["message"]
    assert harness.calls == []


def test_an_interrupt_outside_the_engine_call_still_times_the_attempted(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example("02-b.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    real_stdout = checker._stdout

    def heading(text: str, what: str) -> bool:
        if "02-b" in text:
            raise KeyboardInterrupt
        return bool(real_stdout(text, what))

    monkeypatch.setattr(checker, "_stdout", heading)
    # A heading blocked on a full pipe takes the signal just as well
    # as the engine call does, and it used to leave no record at all.
    assert checker.main(["--engine", "python"]) == 130
    capfd.readouterr()
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"])
    assert report.problems == []
    assert {case.case_id: case.outcome for case in report.primary_cases} == {
        "examples/01-a.json": "pass",
        "examples/02-b.json": "fail",
    }


def test_an_interrupt_in_the_budgets_answers_the_error_document(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")

    def memory() -> int:
        raise KeyboardInterrupt

    monkeypatch.setattr(checker, "_effective_memory_budget_bytes", memory)
    assert checker.main(["--engine", "python", "--json"]) == 130
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert document["exit_code"] == 130
    assert harness.calls == []


@pytest.mark.parametrize("shape", ["once", "always", "after-the-rename"])
def test_an_interrupt_in_the_timing_emit_keeps_the_document_honest(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    shape: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    real_write = case_timings.write_records
    calls: list[int] = []

    def write(directory: Path, **kwargs: object) -> object:
        calls.append(1)
        if shape == "always" or (shape == "once" and len(calls) == 1):
            raise KeyboardInterrupt
        landed = real_write(directory, **kwargs)  # type: ignore[arg-type]
        if shape == "after-the-rename" and len(calls) == 1:
            raise KeyboardInterrupt
        return landed

    monkeypatch.setattr(case_timings, "write_records", write)
    assert checker.main(["--engine", "python", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["exit_code"] == 130
    assert [r["status"] for r in document["results"]] == ["pass", "pass"]
    records = list(timing_dir.glob("*.json")) if timing_dir.exists() else []
    if shape == "always":
        # The retry couldn't land it either, so the document names
        # that rather than leaving as a traceback with no verdict.
        assert "interrupted" in document["timing_error"]
        assert records == []
    else:
        # One record either way. An interrupt after the writer's
        # rename mustn't make the retry write a second run.
        assert document["timing_error"] is None
        assert len(records) == 1


def test_an_interrupt_writing_a_document_isnt_answered_with_a_second(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    real_stdout = checker._stdout

    def writing(text: str, what: str) -> bool:
        if what == "the check document":
            raise KeyboardInterrupt
        return bool(real_stdout(text, what))

    monkeypatch.setattr(checker, "_stdout", writing)
    assert checker.main(["--engine", "python", "--json"]) == 130
    assert capfd.readouterr().out == ""
    assert len(list(timing_dir.glob("*.json"))) == 1
    # The help takes the same path rather than escaping as a traceback.
    monkeypatch.setattr(
        checker, "_stdout",
        lambda text, what: (_ for _ in ()).throw(KeyboardInterrupt()))
    assert checker.main(["--help"]) == 130


def test_a_closed_stdout_spends_no_examples_in_either_shape(
    tmp_path: Path,
) -> None:
    # A real child, since a closed descriptor is the point. JSON mode
    # sends progress to stderr, so it used to run every example and
    # the profile smoke before it discovered nobody could read the
    # verdict, which on the real tree is the clean-build sweep spent
    # for nothing.
    root = tmp_path / "tree"
    (root / "examples").mkdir(parents=True)
    (root / "examples" / "01-a.json").write_text("{}", encoding="utf-8")
    log = tmp_path / "work.log"
    child = tmp_path / "child.py"
    child.write_text(
        "import importlib.util, os, sys\n"
        "from pathlib import Path\n"
        f"sys.path.insert(0, {str(SCRIPTS)!r})\n"
        f"spec = importlib.util.spec_from_file_location('c', {str(SCRIPT)!r})\n"
        "c = importlib.util.module_from_spec(spec); sys.modules['c'] = c\n"
        "spec.loader.exec_module(c)\n"
        f"c.REPO_ROOT = Path({str(root)!r})\n"
        "c._effective_validation_jobs = lambda: 8\n"
        "c._effective_memory_budget_bytes = lambda: 1 << 35\n"
        "import subprocess\n"
        "def run(argv, **kwargs):\n"
        f"    open({str(log)!r}, 'a').write('engine\\n')\n"
        "    return subprocess.CompletedProcess(argv, 0)\n"
        "c.subprocess.run = run\n"
        "c._engine = lambda _n: (['fake'], {})\n"
        f"c._profile_smoke = lambda *a, **k: open({str(log)!r}, 'a').write('smoke\\n')\n"
        "os.close(1)\n"
        "rc = c.main(['--engine', 'python', *sys.argv[1:]])\n"
        "sys.stderr.write(f'CHILD-RC={rc}\\n')\n",
        encoding="utf-8",
    )
    for argv in (["--json"], []):
        done = subprocess.run(
            [sys.executable, str(child), *argv], capture_output=True,
            text=True, timeout=30,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
        assert "CHILD-RC=2" in done.stderr, done.stderr
        assert "cannot write" in done.stderr
        assert not log.exists()


@pytest.mark.parametrize(
    "returncode,code,signalled", [(3, 3, None), (-9, None, 9)])
def test_the_profile_row_carries_the_engines_ending_as_data(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    returncode: int,
    code: int | None,
    signalled: int | None,
) -> None:
    real_smoke = checker._profile_smoke
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    monkeypatch.setattr(checker, "_profile_smoke", real_smoke)
    harness.answers["profile-smoke.json"] = (returncode, b"out\n", b"err\n")
    assert checker.main(["--engine", "python", "--json"]) == 1
    document = json.loads(capfd.readouterr().out)
    row = document["results"][-1]
    assert row["case"] == "profile-smoke" and row["status"] == "fail"
    assert row["engine_exit_code"] == code
    assert row["signal"] == signalled


def test_the_help_says_a_refusal_isnt_live(
    checker: ModuleType, capfd: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit):
        checker.main(["--help"])
    help_text = " ".join(capfd.readouterr().out.split())
    # The checker has to capture a refusal to judge it, so promising
    # the engine speaks live without the exception wasn't true.
    assert "refusal is the exception" in help_text
    assert "reported as its result rather than speaking live" in help_text


def test_a_cap_without_the_kernels_newline_isnt_a_signal(
    checker: ModuleType, tmp_path: Path
) -> None:
    # Below a capped root, where ``max`` has something to hide behind:
    # the comment always said the kernel's spelling whole, newline
    # included, and the code accepted the file without it.
    root = tmp_path / "cgroup"
    (root / "slice").mkdir(parents=True)
    (root / "memory.max").write_text("1000\n", encoding="utf-8")
    proc = tmp_path / "proc"
    proc.write_text("0::/slice\n", encoding="utf-8")
    for raw, expected in (
        ("max\n", 1000),
        ("500\n", 500),
        ("max", None),
        ("500", None),
        ("0" * 5000, None),
    ):
        (root / "slice" / "memory.max").write_text(raw, encoding="utf-8")
        assert checker._ancestor_memory_cap_bytes(
            cgroup_root=root, proc_cgroup=proc) == expected, raw[:20]


def test_refusal_cardinality_counts_a_line_that_isnt_whole(
    checker: ModuleType,
) -> None:
    budget = 1073741824
    valid = _memory_line(f"--max-mem {budget}", budget)
    other = _memory_line("--max-mem 8589934592", 8589934592)
    # Each of these is a second answer about the budget, and none of
    # them is the producers' line whole, which is exactly why counting
    # with the exact pattern let them stand beside a valid refusal.
    for second in (
        other + "; ran anyway",
        other + " ",
        other + "\r",
        "dagrun: --max-mem 8589934592: REFUSED",
        "dagrun: --max-mem 8589934592:",
        "dagrun: --max-mem 8589934592",
        _memory_line("effective --max-mem 8589934592 bytes", 8589934592)
        + "; ran anyway",
        "dagrun: effective --max-mem 8589934592 bytes: REFUSED — minimum",
        "dagrun: effective --max-mem 8589934592 bytes",
        # The other ways an engine answers the budget question, which
        # a real run prints instead of the refusal and never beside it.
        f"dagrun: --max-mem {budget} -> modeled static ceiling 3 active "
        f"steps (worst-case 17179869184 bytes fits budget {budget} bytes)",
        "dagrun: run: CPA allocation is infeasible under --max-mem "
        f"{budget}; the minimum runnable footprint exceeds the memory budget",
    ):
        assert not checker._is_documented_memory_refusal(
            2, valid + "\n" + second + "\n", budget=budget), second
        assert not checker._is_documented_memory_refusal(
            2, second + "\n" + valid + "\n", budget=budget), second
        assert not checker._is_documented_memory_refusal(
            2, valid + "\n", budget=budget, stdout=second + "\n"), second
    # The warnings a real run prints on its way to the refusal aren't
    # refusals, though. A delegated ceiling tighter than the request
    # says so first, and the refusal that follows names that ceiling,
    # so a shape that counted any line opening with the budget would
    # fail the small runner this check exists for.
    tighter = 1 << 29
    warning = (
        f"dagrun: --max-mem {budget} bytes exceeds the verified outer "
        f"scope MemoryMax {tighter} bytes; planning and memory packing "
        f"use {tighter} bytes\n"
        f"dagrun: --max-mem {budget} bytes exceeds inherited delegated "
        f"memory ceiling {tighter} bytes; using {tighter} bytes\n"
    )
    assert checker._is_documented_memory_refusal(
        2,
        warning
        + _memory_line(f"effective --max-mem {tighter} bytes", tighter)
        + "\n",
        budget=budget)

    real = WIDTH_REFUSAL.decode()
    prefix = (
        "dagrun: run: --max-cpus 7 cannot lower guest parallelism for "
        "step(s) that offer no width channel"
    )
    for second in (
        prefix,
        prefix + ":",
        prefix + ":build.app (preferred_inner_jobs=8)",
        prefix + "; ran anyway",
    ):
        assert not checker._is_documented_width_refusal(
            2, "", real + second + "\n", validation_jobs=4), second
        assert not checker._is_documented_width_refusal(
            2, second + "\n", real, validation_jobs=4), second


@pytest.mark.parametrize(
    "named,case",
    [
        ("current = str(path.relative_to(REPO_ROOT))", "examples/01-a.json"),
        ('current = "profile-smoke"', "profile-smoke"),
    ],
)
def test_the_current_cases_clock_starts_before_the_case_is_named(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    named: str,
    case: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    # A clock that only the fake engine moves, so the durations say
    # exactly which start each case was timed from. Naming a case a
    # line before its clock started timed the first one at the host's
    # uptime and let the profile smoke inherit the previous case.
    now = [5000.0]
    monkeypatch.setattr(
        checker, "time", SimpleNamespace(monotonic=lambda: now[0]))
    real_run = harness._run

    def run(argv: list[str], **kwargs: object) -> object:
        answered = real_run(argv, **kwargs)
        now[0] += 100.0
        return answered

    monkeypatch.setattr(checker.subprocess, "run", run)
    with _interrupt_on_line(_line_number(named, after=True)):
        assert checker.main(["--engine", "python", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["results"][-1]["case"] == case
    assert document["results"][-1]["status"] == "interrupted"
    assert document["results"][-1]["elapsed_s"] == 0
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"])
    assert report.problems == []
    timed = {item.case_id: item.duration_s for item in report.primary_cases}
    assert timed[case] == 0


@pytest.mark.parametrize(
    "line",
    [
        "words = list(sys.argv[1:]) if argv is None else list(argv)",
        "as_json = _json_in_argv(words)",
        'gate = "top-level"',
        "started_at = 0.0",
        "def setup_failure(message: str, exit_code: int = 1) -> int:",
        "def finish(exit_code: int, *, report: bool = True) -> int:",
        "def interrupted() -> int:",
    ],
)
def test_an_interrupt_in_the_prologue_answers_130(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    line: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    # Nothing has run on these lines, and the help still promises 130
    # wherever the interrupt arrived, so it can't escape as a
    # traceback just because the nested guard hadn't opened yet.
    with _interrupt_on_line(_line_number(line)):
        assert checker.main(["--engine", "python", "--json"]) == 130
    captured = capfd.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "dagrun-examples-check-error/v1"
    assert document["exit_code"] == 130
    assert "interrupted" in document["message"]
    assert document["message"] in captured.err
    assert harness.calls == []


def test_an_interrupt_in_the_text_prologue_stays_text(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    with _interrupt_on_line(_line_number("as_json = _json_in_argv(words)")):
        assert checker.main(["--engine", "python"]) == 130
    captured = capfd.readouterr()
    assert captured.out == ""
    assert "interrupted" in captured.err
    assert harness.calls == []


def _foreign_record(timing_dir: Path) -> Path:
    """An earlier run's record under the shared writer's exact name."""
    timing_dir.mkdir(parents=True, exist_ok=True)
    foreign = timing_dir / (
        f"examples-examples.run.python-{os.getpid()}-1.json")
    foreign.write_text(
        json.dumps(
            {"schema": "agent-utils-case-timing/v1", "runner": "examples",
             "gate": "examples.run.python", "nested": False,
             "inventory": ["OLD"],
             "cases": [{"case_id": "OLD", "outcome": "pass",
                         "duration_s": 9.9}]}) + "\n",
        encoding="utf-8")
    return foreign


def _record_cases(timing_dir: Path) -> list[list[str]]:
    return sorted(
        [case["case_id"] for case in json.loads(path.read_text())["cases"]]
        for path in timing_dir.glob("*.json"))


@pytest.mark.parametrize(
    "shape",
    ["directory", "before-write", "after-write", "after-final-rename",
     "always"],
)
def test_another_runs_timing_record_cant_fool_the_retry(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    shape: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    # The writer names a record for the runner, the process and a
    # counter, so a retained directory can already hold the exact
    # name this run would take, through pid reuse alone. Judging the
    # retry by names let that record stand in for this run's cases in
    # one direction and made the retry write a duplicate in the other.
    monkeypatch.setattr(case_timings, "_write_counter", 0)
    foreign = _foreign_record(timing_dir)
    foreign_bytes = foreign.read_bytes()
    calls: list[int] = []
    if shape == "directory":
        real_directory = case_timings.requested_directory

        def directory() -> object:
            calls.append(1)
            if len(calls) == 1:
                raise KeyboardInterrupt
            return real_directory()

        monkeypatch.setattr(case_timings, "requested_directory", directory)
    elif shape == "after-final-rename":
        real_replace = os.replace

        def replace(source: object, target: object) -> None:
            real_replace(source, target)  # type: ignore[arg-type]
            if Path(str(target)).parent == timing_dir and not calls:
                calls.append(1)
                raise KeyboardInterrupt

        monkeypatch.setattr(checker.os, "replace", replace)
    else:
        real_write = case_timings.write_records

        def write(directory_path: Path, **kwargs: object) -> object:
            calls.append(1)
            if shape == "always" or (shape == "before-write"
                                     and len(calls) == 1):
                raise KeyboardInterrupt
            landed = real_write(directory_path, **kwargs)  # type: ignore[arg-type]
            if shape == "after-write" and len(calls) == 1:
                raise KeyboardInterrupt
            return landed

        monkeypatch.setattr(case_timings, "write_records", write)

    assert checker.main(["--engine", "python", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert [row["status"] for row in document["results"]] == ["pass", "pass"]
    assert foreign.read_bytes() == foreign_bytes
    assert [path for path in timing_dir.iterdir() if path.is_dir()] == []
    if shape == "always":
        # The old run's cases don't satisfy this run, and the document
        # says the evidence didn't land rather than borrowing them.
        assert "interrupted" in document["timing_error"]
        assert _record_cases(timing_dir) == [["OLD"]]
    else:
        assert document["timing_error"] is None
        assert _record_cases(timing_dir) == [
            ["OLD"], ["examples/01-a.json", "profile-smoke"]]


def test_a_second_main_in_one_process_times_its_own_cases(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    first = harness.example("01-a.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    assert checker.main(["--engine", "python", "--json"]) == 0
    capfd.readouterr()

    # No pid reuse needed here. A signal as the second run looked for
    # its timing directory let the first invocation's record, still
    # sitting there under this process's name, answer for cases it
    # never ran, and the verifier called that directory clean.
    first.unlink()
    harness.example("02-b.json")
    real_directory = case_timings.requested_directory
    calls: list[int] = []

    def directory() -> object:
        calls.append(1)
        if len(calls) == 1:
            raise KeyboardInterrupt
        return real_directory()

    monkeypatch.setattr(case_timings, "requested_directory", directory)
    assert checker.main(["--engine", "python", "--json"]) == 130
    document = json.loads(capfd.readouterr().out)
    assert document["timing_error"] is None
    assert [row["case"] for row in document["results"]] == [
        "examples/02-b.json", "profile-smoke"]
    assert _record_cases(timing_dir) == [
        ["examples/01-a.json", "profile-smoke"],
        ["examples/02-b.json", "profile-smoke"],
    ]


def test_a_second_budget_answer_counts_by_its_opening(
    checker: ModuleType,
) -> None:
    budget = 1073741824
    tighter = 1 << 29
    valid = _memory_line(f"--max-mem {budget}", budget)

    def accepted(second: str, *, stdout: bool = False) -> bool:
        if stdout:
            return bool(checker._is_documented_memory_refusal(
                2, valid + "\n", budget=budget, stdout=second + "\n"))
        return bool(checker._is_documented_memory_refusal(
            2, valid + "\n" + second + "\n", budget=budget))

    # Every truncation from the producer opening on, for each way an
    # engine answers the budget question. A counting shape that
    # required the source whole let the effective line go uncounted
    # through ``byt``, the CPA line through ``--max-mem`` and the
    # modeled ceiling at the space before its arrow, so the sweep
    # prices the boundary rather than sampling a few cuts near it.
    for opening, line in (
        ("dagrun: --max-mem",
         _memory_line("--max-mem 8589934592", 8589934592)),
        ("dagrun: effective --max-mem",
         _memory_line("effective --max-mem 8589934592 bytes", 8589934592)),
        ("dagrun: --max-mem",
         f"dagrun: --max-mem {budget} -> modeled static ceiling 3 active "
         f"steps (worst-case 17179869184 bytes fits budget {budget} bytes)"),
        ("dagrun: run: CPA",
         "dagrun: run: CPA allocation is infeasible under --max-mem "
         f"{budget}; the minimum runnable footprint exceeds the memory "
         "budget"),
    ):
        for cut in range(len(opening), len(line) + 1):
            assert not accepted(line[:cut]), (cut, line[:cut])
    # A whole contradictory refusal in another spelling is the same
    # second answer, on either stream, and so is a warning that isn't
    # whole or whose numbers couldn't come from one run.
    for second in (
        _memory_line("--max-mem 8589934592 bytes", 8589934592),
        _memory_line("--max-mem 8GiB", 8589934592),
        _memory_line("--max-mem +8589934592", 8589934592),
        _memory_line("--max-mem 8_589_934_592", 8589934592),
        _memory_line("--max-mem=8589934592", 8589934592),
        "dagrun: --max-mem 8589934592 ",
        "dagrun: --max-mem 8589934592\r",
        f"dagrun: --max-mem {budget} bytes exceeds inherited delegated",
        f"dagrun: --max-mem {budget} bytes exceeds inherited delegated "
        f"memory ceiling {tighter} bytes; using 8589934592 bytes",
        f"dagrun: --max-mem {tighter} bytes exceeds inherited delegated "
        f"memory ceiling {budget} bytes; using {budget} bytes",
        f"dagrun: --max-mem {budget} bytes exceeds the verified outer "
        f"scope MemoryMax {tighter} bytes; planning and memory packing "
        "use 8589934592 bytes",
        "dagrun: --max-mem is the outer scope ceiling: MemoryMax=0 bytes.",
        f"dagrun: --max-mem {tighter} bytes did not bind; the "
        f"derived/environment boundary is smaller: MemoryMax={budget} bytes.",
    ):
        assert not accepted(second), second
        assert not accepted(second, stdout=True), second

    # The known warnings pass beside a valid refusal, each of them.
    # Four share a memory opening and are judged whole; the rest open
    # differently. Counting any of these would fail the small runner
    # this check exists for, since a real run prints them on its way
    # to the refusal that follows.
    for warning in (
        f"dagrun: --max-mem {budget} bytes exceeds inherited delegated "
        f"memory ceiling {tighter} bytes; using {tighter} bytes",
        f"dagrun: --max-mem {budget} bytes exceeds the verified outer "
        f"scope MemoryMax {tighter} bytes; planning and memory packing "
        f"use {tighter} bytes",
        "dagrun: --max-mem is the outer scope ceiling: "
        f"MemoryMax={budget} bytes.",
        f"dagrun: --max-mem {budget} bytes did not bind; the "
        "derived/environment boundary is smaller: "
        f"MemoryMax={tighter} bytes.",
        f"dagrun: inherited delegated memory ceiling {tighter} bytes is "
        "the effective default --max-mem budget",
        "dagrun: could not parse --max-mem 'x'; ignoring that request "
        "but retaining inherited delegated memory ceiling "
        f"{tighter} bytes",
        "dagrun: could not parse --max-mem 'x'; falling back to "
        "--max-steps 4",
        "dagrun: note: no runnable step has a positive hard/RSS/default "
        "memory cap, so the modeled footprint is only the effective "
        f"mem_cap_floor_bytes floor (0 bytes) and --max-mem {budget} did "
        "not throttle (modeled static ceiling 4 = CPU count; final "
        "--max-steps 4)",
        "dagrun: warning: cgroup boxing not established",
        "dagrun: WARNING: no outer run budget is set (--run-timeout), so "
        "nothing bounds the run as a whole; only per-step wall timeouts "
        "apply.",
    ):
        assert checker._is_documented_memory_refusal(
            2, warning + "\n" + valid + "\n", budget=budget), warning
        if warning.startswith("dagrun: --max-mem"):
            # Stderr's exception, not stdout's: both engines print
            # these on stderr, so the same line on the other stream
            # counts by its opening.
            assert not accepted(warning, stdout=True), warning

    # Width takes the same rule, with no exceptions to make: nothing
    # else opens that way, and the CPU warnings name their own flags.
    real = WIDTH_REFUSAL.decode()
    other = real.strip().replace("--max-cpus 4", "--max-cpus 7")
    opening = "dagrun: run: --max-cpus"
    for cut in range(len(opening), len(other) + 1):
        assert not checker._is_documented_width_refusal(
            2, "", real + other[:cut] + "\n", validation_jobs=4), cut
    for second in (
        "dagrun: run: --max-cpus seven cannot lower guest parallelism "
        "for step(s) that offer no width channel: build.app",
        "dagrun: run: --max-cpus=7 cannot lower guest parallelism",
        opening,
    ):
        assert not checker._is_documented_width_refusal(
            2, "", real + second + "\n", validation_jobs=4), second
        assert not checker._is_documented_width_refusal(
            2, second + "\n", real, validation_jobs=4), second
    for warning in (
        "dagrun: --cores 2 is tighter than --max-cpus 4; using total "
        "CPU limit 2",
        "dagrun: requested/default --max-cpus 8 exceeds inherited "
        "delegated CPU ceiling 4; using total CPU limit 4",
    ):
        assert checker._is_documented_width_refusal(
            2, "", warning + "\n" + real, validation_jobs=4), warning


@pytest.mark.parametrize("shape", ["foreign", "partial", "two"])
def test_a_staged_name_is_never_the_timing_record(
    checker: ModuleType, tmp_path: Path, shape: str
) -> None:
    # Whatever sits in staging, the emit writes this run's record
    # fresh. Reading the staged name as evidence landed a foreign
    # record the verifier then called clean, landed partial JSON
    # without an error, and let the sorted first of two staged files
    # win -- none of them this run's cases.
    timing_dir = tmp_path / "timings"
    run = checker._TimingRun(
        timing_dir, "tok", "examples.run.python", False,
        [case_timings.CaseRecord(
            "examples", "examples.run.python", "examples/01-a.json",
            "pass", 0.5)],
        ["examples/01-a.json"])
    run.staging.mkdir(parents=True)

    def old(case: str) -> str:
        return json.dumps(
            {"schema": "agent-utils-case-timing/v1", "runner": "examples",
             "gate": "examples.run.python", "nested": False,
             "inventory": [case],
             "cases": [{"case_id": case, "outcome": "pass",
                        "duration_s": 9.9}]}) + "\n"

    if shape == "foreign":
        (run.staging / "examples-examples.run.python-1-1.json").write_text(
            old("OLD"), encoding="utf-8")
    elif shape == "partial":
        (run.staging / "x.json").write_text("{partial", encoding="utf-8")
    else:
        (run.staging / "a.json").write_text(old("AAA"), encoding="utf-8")
        (run.staging / "z.json").write_text(old("ZZZ"), encoding="utf-8")
    assert checker._emit_timings(run) is None
    record = json.loads(run.target.read_text(encoding="utf-8"))
    assert record["inventory"] == ["examples/01-a.json"]
    assert record["cases"] == [
        {"case_id": "examples/01-a.json", "outcome": "pass",
         "duration_s": 0.5}]
    assert case_timings.verify_directory(timing_dir).problems == []
    assert not run.staging.exists()


@pytest.mark.parametrize(
    "shape", ["rename", "rename-and-try", "first-heading", "write-stage"])
def test_an_output_gone_finish_times_the_named_case_at_130(
    checker: ModuleType,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture[str],
    shape: str,
) -> None:
    harness = _harness(checker, tmp_path, monkeypatch)
    harness.example("01-a.json")
    harness.example("02-b.json")
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    gone = "01-a" if shape == "first-heading" else "02-b"
    real_stdout = checker._stdout

    def heading(text: str, what: str) -> bool:
        if gone in text:
            return False
        return bool(real_stdout(text, what))

    monkeypatch.setattr(checker, "_stdout", heading)
    if shape in ("rename", "rename-and-try"):
        real_replace = os.replace
        calls: list[int] = []

        def replace(source: object, target: object) -> None:
            if Path(str(target)).parent == timing_dir and not calls:
                calls.append(1)
                raise KeyboardInterrupt
            real_replace(source, target)  # type: ignore[arg-type]

        monkeypatch.setattr(checker.os, "replace", replace)
    # An output-gone finish starts with only the recorded cases, so a
    # signal inside it has to add the named one before anything else.
    # ``rename-and-try`` is the review's run: a signal at the final
    # rename leaves that pass's record staged, then a signal on the
    # loop's ``try:`` sends the run through the outer guard, which
    # mustn't land the staged cases behind a note naming the new one.
    # The first heading hadn't even fetched a timing directory yet,
    # and the write stage takes its signal after the record landed.
    if shape == "rename-and-try":
        with _interrupt_on_line(_line_in_finish("try:"), nth=2):
            assert checker.main(["--engine", "python"]) == 130
    elif shape == "first-heading":
        with _interrupt_on_line(_line_in_finish('if stage == "timing":')):
            assert checker.main(["--engine", "python"]) == 130
    elif shape == "write-stage":
        with _interrupt_on_line(_line_in_finish("if text is None:")):
            assert checker.main(["--engine", "python"]) == 130
    else:
        assert checker.main(["--engine", "python"]) == 130
    captured = capfd.readouterr()
    assert f"examples/{gone}.json interrupted" in captured.err
    expected = (["examples/01-a.json"] if shape == "first-heading"
                else ["examples/01-a.json", "examples/02-b.json"])
    assert _record_cases(timing_dir) == [expected]
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"])
    assert report.problems == []
    assert {case.case_id: case.outcome for case in report.primary_cases} == {
        case: ("pass" if case.endswith("01-a.json")
               and shape != "first-heading" else "fail")
        for case in expected}
    assert [path for path in timing_dir.iterdir() if path.is_dir()] == []


def test_an_unwritable_or_full_stdout_keeps_the_interrupts_exit(
    tmp_path: Path,
) -> None:
    # Real children, since the descriptor is the point. Access mode 3
    # isn't read-only, so it used to spend the whole JSON run before
    # the document failed with EBADF; a full stdout used to rename an
    # interrupt to 2 in JSON mode alone, wherever the signal arrived.
    # Ordinary failures to that stream stay at 2, which the controls
    # beside them pin.
    child = tmp_path / "child.py"
    child.write_text(
        "import importlib.util, os, sys\n"
        "from pathlib import Path\n"
        "mode, root = sys.argv[1], Path(sys.argv[2])\n"
        f"sys.path.insert(0, {str(SCRIPTS)!r})\n"
        f"spec = importlib.util.spec_from_file_location('c', {str(SCRIPT)!r})\n"
        "c = importlib.util.module_from_spec(spec); sys.modules['c'] = c\n"
        "spec.loader.exec_module(c)\n"
        "c.REPO_ROOT = root\n"
        "def jobs():\n"
        "    if mode == 'full-setup': raise RuntimeError('no budget')\n"
        "    return 8\n"
        "def memory():\n"
        "    if mode == 'full-budget-int': raise KeyboardInterrupt\n"
        "    return 1 << 35\n"
        "c._effective_validation_jobs = jobs\n"
        "c._effective_memory_budget_bytes = memory\n"
        "import subprocess\n"
        "def run(argv, **kwargs):\n"
        "    name = Path(argv[argv.index('--dag') + 1]).name\n"
        "    open(root / 'work.log', 'a').write('engine ' + name + '\\n')\n"
        "    if mode == 'full-engine-int' and name == '02-b.json':\n"
        "        raise KeyboardInterrupt\n"
        "    return subprocess.CompletedProcess(argv, 0)\n"
        "c.subprocess.run = run\n"
        "c._engine = lambda _n: (['fake'], {})\n"
        "c._profile_smoke = lambda *a, **k: "
        "open(root / 'work.log', 'a').write('smoke\\n')\n"
        "os.environ['AGENT_UTILS_CASE_TIMING_DIR'] = str(root / 'td')\n"
        "os.environ['DAGRUN_OUTER_RUN'] = 'examples.run.python'\n"
        "os.environ.pop('AGENT_UTILS_VALIDATION_JOBS', None)\n"
        "if mode == 'mode3':\n"
        "    fd = os.open(str(root / 'out.txt'), 3 | os.O_CREAT, 0o644)\n"
        "else:\n"
        "    fd = os.open('/dev/full', os.O_WRONLY)\n"
        "os.dup2(fd, 1); os.close(fd)\n"
        "rc = c.main(['--engine', 'python', *sys.argv[3:]])\n"
        "sys.stderr.write(f'CHILD-RC={rc}\\n')\n",
        encoding="utf-8",
    )
    for mode, argv, expected, worked in (
        ("mode3", ["--json"], 2, False),
        ("mode3", [], 2, False),
        ("full-budget-int", ["--json"], 130, False),
        ("full-engine-int", ["--json"], 130, True),
        ("full-normal", ["--json"], 2, True),
        ("full-setup", ["--json"], 2, False),
    ):
        root = tmp_path / (mode + ("-json" if argv else "-text"))
        (root / "examples").mkdir(parents=True)
        for name in ("01-a.json", "02-b.json"):
            (root / "examples" / name).write_text("{}", encoding="utf-8")
        done = subprocess.run(
            [sys.executable, str(child), mode, str(root), *argv],
            capture_output=True, text=True, timeout=30,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"})
        assert f"CHILD-RC={expected}" in done.stderr, (mode, done.stderr)
        assert (root / "work.log").exists() is worked, (mode, done.stderr)
        if mode == "mode3":
            assert "cannot write" in done.stderr
        if expected == 130:
            assert "interrupted" in done.stderr
        if mode == "full-engine-int":
            # The record landed even though its document couldn't, and
            # it holds the interrupted case beside the one that passed.
            assert _record_cases(root / "td") == [
                ["examples/01-a.json", "examples/02-b.json"]]
