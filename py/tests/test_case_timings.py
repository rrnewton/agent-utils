"""One normalized per-case timing schema across every validation runner.

Gate-level profile rows say how long a whole gate took. They cannot say which
case inside it was slow, and each runner that does know its cases (pytest,
libtest, Playwright, node:test, the cross differential, the package and
example harnesses) reports them in a different shape. ``scripts/case_timings.py``
is the single schema those shapes are normalized into, plus the verifier that
proves a run's cases match its collected inventory exactly — without counting
a nested alternate-environment rerun of the same case twice.

These tests pin the schema and every adapter with small fixtures, then prove
two live emissions (the pytest shard runner and a real libtest binary) so the
fixtures cannot drift from what the runners actually print.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))

import case_timings  # noqa: E402


def _case(
    case_id: str, outcome: str = "pass", duration: float = 0.5
) -> case_timings.CaseRecord:
    return case_timings.CaseRecord(
        runner="pytest",
        gate="python.dagrun.shard-0",
        case_id=case_id,
        outcome=outcome,
        duration_s=duration,
    )


def test_write_and_verify_exact_inventory(tmp_path: Path) -> None:
    inventory = ["tests/test_a.py::test_one", "tests/test_a.py::test_two"]
    path = case_timings.write_records(
        tmp_path,
        runner="pytest",
        gate="python.dagrun.shard-0",
        inventory=inventory,
        cases=[_case(inventory[0]), _case(inventory[1], duration=1.25)],
    )
    record = json.loads(path.read_text(encoding="utf-8"))
    assert record["schema"] == case_timings.SCHEMA
    assert record["runner"] == "pytest"
    assert record["gate"] == "python.dagrun.shard-0"

    report = case_timings.verify_directory(tmp_path)
    assert report.problems == []
    assert report.primary_count == 2
    assert report.nested_count == 0
    lines = case_timings.render_report(report, slowest=1)
    assert any("2 primary case(s)" in line for line in lines)
    assert any("test_two" in line for line in lines)
    assert not any("test_one" in line and "slowest" in line for line in lines)


@pytest.mark.parametrize(
    ("inventory", "cases", "fragment"),
    [
        (["a", "b"], [_case("a")], "missing"),
        (["a"], [_case("a"), _case("surprise")], "not in its inventory"),
        (["a"], [_case("a"), _case("a")], "duplicate"),
        (["a", "a"], [_case("a")], "duplicate inventory"),
    ],
)
def test_verify_rejects_inventory_mismatch(
    tmp_path: Path,
    inventory: list[str],
    cases: list[case_timings.CaseRecord],
    fragment: str,
) -> None:
    path = tmp_path / "pytest-gate-1.json"
    path.write_text(
        json.dumps(
            {
                "schema": case_timings.SCHEMA,
                "runner": "pytest",
                "gate": "python.dagrun.shard-0",
                "nested": False,
                "inventory": inventory,
                "cases": [
                    {
                        "case_id": case.case_id,
                        "outcome": case.outcome,
                        "duration_s": case.duration_s,
                    }
                    for case in cases
                ],
            }
        ),
        encoding="utf-8",
    )
    report = case_timings.verify_directory(tmp_path)
    assert any(fragment in problem for problem in report.problems), report.problems


def test_nested_and_alternate_env_runs_are_not_double_counted(tmp_path: Path) -> None:
    case_timings.write_records(
        tmp_path,
        runner="pytest",
        gate="python.dagrun.shard-0",
        inventory=["tests/test_a.py::test_one"],
        cases=[_case("tests/test_a.py::test_one")],
    )
    # The same case rerun by a nested alternate-environment leg (for example a
    # namespaced retry of a host-visible case) is evidence, not a second case.
    case_timings.write_records(
        tmp_path,
        runner="pytest",
        gate="python.dagrun.shard-0",
        inventory=["tests/test_a.py::test_one"],
        cases=[_case("tests/test_a.py::test_one", duration=2.0)],
        nested=True,
    )
    report = case_timings.verify_directory(tmp_path)
    assert report.problems == []
    assert report.primary_count == 1
    assert report.nested_count == 1


def test_malformed_and_oversize_records_are_problems_not_crashes(tmp_path: Path) -> None:
    (tmp_path / "broken.json").write_text("{not json", encoding="utf-8")
    (tmp_path / "huge.json").write_bytes(b"x" * (case_timings.MAX_FILE_BYTES + 1))
    report = case_timings.verify_directory(tmp_path)
    assert any("broken.json" in problem for problem in report.problems)
    assert any("huge.json" in problem for problem in report.problems)


JUNIT = """<?xml version="1.0"?>
<testsuites>
  <testsuite name="pytest" tests="4">
    <testcase classname="tests.test_a" name="test_one" time="0.25">
      <properties><property name="nodeid" value="tests/test_a.py::test_one"/></properties>
    </testcase>
    <testcase classname="tests.test_a" name="test_two" time="1.5">
      <failure message="boom">trace</failure>
    </testcase>
    <testcase classname="tests.test_a" name="test_three" time="0.0">
      <skipped message="no"/>
    </testcase>
    <testcase classname="tests.test_a" name="test_four" time="0.1">
      <error message="setup"/>
    </testcase>
  </testsuite>
</testsuites>
"""


def test_junit_parser_prefers_nodeid_and_normalizes_outcomes() -> None:
    cases = case_timings.cases_from_junit(JUNIT, runner="pytest", gate="g")
    by_id = {case.case_id: case for case in cases}
    assert by_id["tests/test_a.py::test_one"].outcome == "pass"
    assert by_id["tests/test_a.py::test_one"].duration_s == 0.25
    assert by_id["tests.test_a::test_two"].outcome == "fail"
    assert by_id["tests.test_a::test_three"].outcome == "skip"
    assert by_id["tests.test_a::test_four"].outcome == "error"
    assert all(case.gate == "g" and case.runner == "pytest" for case in cases)


def test_libtest_json_events_get_arrival_durations() -> None:
    events: list[tuple[float, dict[str, object]]] = [
        (10.0, {"type": "suite", "event": "started", "test_count": 3}),
        (10.0, {"type": "test", "event": "started", "name": "alpha"}),
        (10.5, {"type": "test", "name": "alpha", "event": "ok"}),
        (10.5, {"type": "test", "event": "started", "name": "beta"}),
        (12.0, {"type": "test", "name": "beta", "event": "failed"}),
        (12.0, {"type": "test", "name": "gamma", "event": "ignored"}),
        (12.0, {"type": "suite", "event": "failed", "exec_time": 2.0}),
    ]
    cases = case_timings.cases_from_libtest_events(events, gate="rust.dagrun.test")
    by_id = {case.case_id: case for case in cases}
    assert by_id["alpha"].outcome == "pass"
    assert by_id["alpha"].duration_s == pytest.approx(0.5)
    assert by_id["beta"].outcome == "fail"
    assert by_id["beta"].duration_s == pytest.approx(1.5)
    assert by_id["gamma"].outcome == "skip"
    assert all(case.runner == "libtest" for case in cases)


def test_playwright_json_parser() -> None:
    payload = {
        "suites": [
            {
                "title": "timeline-interactions.spec.js",
                "file": "timeline-interactions.spec.js",
                "specs": [
                    {
                        "title": "pans",
                        "file": "timeline-interactions.spec.js",
                        "line": 12,
                        "tests": [
                            {
                                "results": [
                                    {"status": "passed", "duration": 321}
                                ]
                            }
                        ],
                    },
                    {
                        "title": "zooms",
                        "file": "timeline-interactions.spec.js",
                        "line": 40,
                        "tests": [
                            {"results": [{"status": "skipped", "duration": 0}]}
                        ],
                    },
                ],
                "suites": [],
            }
        ]
    }
    cases = case_timings.cases_from_playwright(payload, gate="timeline.browser.functional")
    by_id = {case.case_id: case for case in cases}
    assert by_id["timeline-interactions.spec.js:12 pans"].outcome == "pass"
    assert by_id["timeline-interactions.spec.js:12 pans"].duration_s == pytest.approx(0.321)
    assert by_id["timeline-interactions.spec.js:40 zooms"].outcome == "skip"
    assert all(case.runner == "playwright" for case in cases)


NODE_TAP = """TAP version 13
# Subtest: records every metric
ok 1 - records every metric
  ---
  duration_ms: 12.5
  ...
# Subtest: rejects a missing metric
not ok 2 - rejects a missing metric
  ---
  duration_ms: 3.25
  ...
ok 3 - later # SKIP no browser
  ---
  duration_ms: 0.5
  ...
1..3
"""


def test_node_tap_parser() -> None:
    cases = case_timings.cases_from_node_tap(NODE_TAP, gate="timeline.browser.benchmark-instrument")
    by_id = {case.case_id: case for case in cases}
    assert by_id["records every metric"].outcome == "pass"
    assert by_id["records every metric"].duration_s == pytest.approx(0.0125)
    assert by_id["rejects a missing metric"].outcome == "fail"
    assert by_id["later"].outcome == "skip"
    assert all(case.runner == "node-test" for case in cases)


def test_report_rendering_is_bounded(tmp_path: Path) -> None:
    inventory = [f"tests/test_a.py::test_{index}" for index in range(50)]
    case_timings.write_records(
        tmp_path,
        runner="pytest",
        gate="g",
        inventory=inventory,
        cases=[_case(case_id, duration=float(index)) for index, case_id in enumerate(inventory)],
    )
    report = case_timings.verify_directory(tmp_path)
    lines = case_timings.render_report(report, slowest=5)
    slowest_lines = [line for line in lines if "test_" in line]
    assert len(slowest_lines) == 5
    assert any("test_49" in line for line in slowest_lines)
    assert not any("test_0 " in line or line.rstrip().endswith("test_0") for line in slowest_lines)


def test_case_timings_self_test() -> None:
    completed = subprocess.run(
        [sys.executable, str(SCRIPTS / "case_timings.py"), "--self-test"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert completed.returncode == 0, completed.stderr
    assert "PASSED" in completed.stdout


def test_pytest_shard_runner_emits_case_timings(tmp_path: Path) -> None:
    test_file = tmp_path / "test_timed.py"
    test_file.write_text(
        "import pytest\n\n\ndef test_fast():\n    assert True\n\n\n"
        "@pytest.mark.skip(reason='fixture')\ndef test_skipped():\n    pass\n",
        encoding="utf-8",
    )
    timing_dir = tmp_path / "timings"
    environment = os.environ.copy()
    environment[case_timings.TIMING_DIR_ENV] = str(timing_dir)
    environment["DAGRUN_OUTER_RUN"] = "python.fixture.shard-0"
    completed = subprocess.run(
        [
            sys.executable,
            str(SCRIPTS / "run_pytest_shard.py"),
            "--shard",
            "0/1",
            "--",
            "-q",
            str(test_file),
        ],
        cwd=tmp_path,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    report = case_timings.verify_directory(timing_dir)
    assert report.problems == []
    assert report.primary_count == 2
    outcomes = {case.case_id: case.outcome for case in report.primary_cases}
    assert outcomes == {
        "test_timed.py::test_fast": "pass",
        "test_timed.py::test_skipped": "skip",
    }
    assert all(case.gate == "python.fixture.shard-0" for case in report.primary_cases)
    assert all(case.duration_s is not None and case.duration_s >= 0 for case in report.primary_cases)


def _differential() -> ModuleType:
    cross = str(REPO_ROOT / "cross")
    if cross not in sys.path:
        sys.path.insert(0, cross)
    spec = importlib.util.spec_from_file_location(
        "_cross_differential_case_timings", REPO_ROOT / "cross" / "differential.py"
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def test_cross_report_emits_case_timings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    differential = _differential()
    timing_dir = tmp_path / "timings"
    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "cross.fixture.differential")
    monkeypatch.delenv("AGENT_UTILS_CROSS_COVERAGE_DIR", raising=False)

    report = differential.Report()
    report.ok("help-text")
    report.bad("json-bytes", "diverged")
    report.skip("boxed-leg", "boxing", "no box in this fixture")
    differential.record_coverage("fixture", "FAILED", report, frozenset())

    verified = case_timings.verify_directory(timing_dir)
    assert verified.problems == []
    outcomes = {case.case_id: case.outcome for case in verified.primary_cases}
    assert outcomes == {
        "fixture/help-text": "pass",
        "fixture/json-bytes": "fail",
        "fixture/boxed-leg": "skip",
    }
    assert all(case.runner == "cross" for case in verified.primary_cases)
    assert all(case.duration_s is not None and case.duration_s >= 0 for case in verified.primary_cases)


def test_validate_summary_reports_timing_problems(tmp_path: Path) -> None:
    spec = importlib.util.spec_from_file_location(
        "_validate_case_timings", SCRIPTS / "validate.py"
    )
    assert spec is not None and spec.loader is not None
    validate = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = validate
    spec.loader.exec_module(validate)

    case_timings.write_records(
        tmp_path,
        runner="pytest",
        gate="g",
        inventory=["a"],
        cases=[_case("a")],
    )
    lines, problems, missing = validate.case_timing_report(tmp_path)
    assert problems == [] and missing == []
    assert any("case timings" in line for line in lines)

    (tmp_path / "broken.json").write_text("[]", encoding="utf-8")
    _lines, problems, _missing = validate.case_timing_report(tmp_path)
    assert problems


@pytest.mark.skipif(shutil.which("rustc") is None, reason="rustc is required")
def test_libtest_ingest_against_a_real_test_binary(tmp_path: Path) -> None:
    source = tmp_path / "timed.rs"
    source.write_text(
        "#[test] fn alpha() {}\n#[test] #[ignore] fn beta() {}\n",
        encoding="utf-8",
    )
    binary = tmp_path / "timed"
    subprocess.run(
        ["rustc", "--test", str(source), "-o", str(binary)],
        check=True,
        capture_output=True,
        text=True,
    )
    environment = os.environ.copy()
    environment["RUSTC_BOOTSTRAP"] = "1"
    raw = subprocess.run(
        [str(binary), "-Z", "unstable-options", "--format", "json"],
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )
    assert raw.returncode == 0, raw.stderr
    timing_dir = tmp_path / "timings"
    ingested = subprocess.run(
        [
            sys.executable,
            str(SCRIPTS / "case_timings.py"),
            "ingest-libtest-json",
            "--gate",
            "rust.fixture.test",
            "--out",
            str(timing_dir),
        ],
        input=raw.stdout,
        capture_output=True,
        text=True,
        check=False,
    )
    assert ingested.returncode == 0, ingested.stderr
    report = case_timings.verify_directory(timing_dir)
    assert report.problems == []
    outcomes = {case.case_id: case.outcome for case in report.primary_cases}
    assert outcomes == {"alpha": "pass", "beta": "skip"}


def test_expected_gate_without_a_record_is_a_problem(tmp_path: Path) -> None:
    case_timings.write_records(
        tmp_path, runner="pytest", gate="present", inventory=["a"], cases=[_case("a")]
    )
    report = case_timings.verify_directory(
        tmp_path, expected_gates=["present", "absent"]
    )
    assert report.problems == []
    assert report.missing_gates == ("absent",)
    assert case_timings.verify_directory(tmp_path, expected_gates=["present"]).problems == []
    # An empty directory proves nothing about an expected gate.
    empty = tmp_path / "empty"
    empty.mkdir()
    assert case_timings.verify_directory(empty, expected_gates=["g"]).missing_gates == ("g",)


def test_node_tap_file_is_loaded_and_plan_checked(tmp_path: Path) -> None:
    (tmp_path / "node-timeline.browser.benchmark.tap").write_text(
        NODE_TAP, encoding="utf-8"
    )
    report = case_timings.verify_directory(
        tmp_path, expected_gates=["timeline.browser.benchmark"]
    )
    assert report.problems == []
    assert report.primary_count == 3
    assert all(case.runner == "node-test" for case in report.primary_cases)

    (tmp_path / "node-timeline.browser.benchmark.tap").write_text(
        NODE_TAP.replace("1..3", "1..4"), encoding="utf-8"
    )
    report = case_timings.verify_directory(tmp_path)
    assert any("TAP plan is 4" in problem for problem in report.problems)


def test_leftover_test_binaries_finds_a_running_artifact(tmp_path: Path) -> None:
    # #923: the end-of-suite check names a test binary that is still
    # running, and goes quiet once it is gone.
    # Keep the basename: hosted coreutils is a multicall binary that
    # refuses an unknown program name.
    sleeper = tmp_path / "sleep"
    shutil.copy("/bin/sleep", sleeper)
    process = subprocess.Popen([sleeper, "60"])
    try:
        artifacts = [("agentctl", "fake", str(sleeper))]
        assert case_timings._leftover_test_binaries(artifacts)
    finally:
        process.kill()
        process.wait()
    assert case_timings._leftover_test_binaries(artifacts) == []


@pytest.mark.skipif(shutil.which("cargo") is None, reason="cargo is required")
def test_run_cargo_against_a_real_crate(tmp_path: Path) -> None:
    crate = tmp_path / "probe"
    (crate / "src").mkdir(parents=True)
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n',
        encoding="utf-8",
    )
    (crate / "src" / "lib.rs").write_text(
        "/// ```\n/// assert_eq!(probe::add(1, 2), 3);\n/// ```\n"
        "/// ```compile_fail\n/// let broken: i32 = \"no\";\n/// ```\n"
        "/// ```no_run\n/// probe::add(1, 2);\n/// ```\n"
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n"
        "#[cfg(test)]\nmod tests {\n"
        "    #[test] fn alpha() { assert_eq!(super::add(1, 1), 2); "
        "eprintln!(\"SKIP alpha legs: no delegated scope here\"); "
        "println!(\"MEASURED alpha: 2\"); println!(\"ordinary noise\"); }\n"
        "    #[test] #[ignore] fn beta() {}\n}\n",
        encoding="utf-8",
    )
    timing_dir = tmp_path / "timings"
    environment = os.environ.copy()
    environment[case_timings.TIMING_DIR_ENV] = str(timing_dir)
    completed = subprocess.run(
        [
            sys.executable,
            str(SCRIPTS / "case_timings.py"),
            "run-cargo",
            "--gate",
            "rust.probe.test",
            "--",
            "cargo",
            "test",
            "--offline",
            "--manifest-path",
            str(crate / "Cargo.toml"),
        ],
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    # A passing test's SKIP/MEASURED lines reach the gate log by name;
    # its ordinary captured output does not.
    assert (
        "SKIP alpha legs: no delegated scope here [probe/probe::tests::alpha]"
        in completed.stdout
    )
    assert "MEASURED alpha: 2 [probe/probe::tests::alpha]" in completed.stdout
    assert "ordinary noise" not in completed.stdout
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["rust.probe.test"]
    )
    assert report.problems == []
    outcomes = {case.case_id: case.outcome for case in report.primary_cases}
    assert outcomes["probe/probe::tests::alpha"] == "pass"
    assert outcomes["probe/probe::tests::beta"] == "skip"
    doctests = [case_id for case_id in outcomes if case_id.startswith("doc::")]
    assert len(doctests) == 3
    assert all(outcomes[case_id] == "pass" for case_id in doctests)
    timed = next(case for case in report.primary_cases if case.case_id.endswith("tests::alpha"))
    assert timed.duration_s is not None and timed.duration_s >= 0


def test_doctest_phase_follows_the_target_selector() -> None:
    # Cargo refuses --doc beside another selector, and --all-targets
    # doesn't include doctests, so the MSRV lane's command has to skip
    # the phase by decision rather than by reading a refusal as empty.
    base = ["--locked", "-p", "merge-queue", "--manifest-path", "rs/Cargo.toml"]
    assert case_timings._doctest_cargo_args(base) == [*base, "--doc"]
    assert case_timings._doctest_cargo_args([*base, "--doc"]) == [*base, "--doc"]
    for selector in (["--lib"], ["--bins"], ["--examples"], ["--tests"],
                     ["--benches"], ["--all-targets"], ["--bin", "x"], ["--bin=x"],
                     ["--example", "x"], ["--test", "x"], ["--test=x"],
                     ["--bench", "x"], ["--all-targets", "--doc"]):
        assert case_timings._doctest_cargo_args([*base, *selector]) is None, selector
    # A test-name filter or a feature that merely resembles a selector
    # isn't one, and neither is a package with a selector's name.
    for args in (["--features", "lib"], ["--features=tests"], ["-p", "tests"],
                 ["--no-fail-fast"], ["alpha"]):
        assert case_timings._doctest_cargo_args(args) == [*args, "--doc"], args


@pytest.mark.skipif(shutil.which("cargo") is None, reason="cargo is required")
def test_run_cargo_all_targets_runs_every_harness_and_no_doctest(
        tmp_path: Path) -> None:
    """The MSRV shape against real Cargo: --all-targets, doctests excluded.

    The doctest here fails if it runs, so a runner that helpfully added
    it back would go red rather than quietly widening the lane, and the
    bench and example harnesses each carry a case only --all-targets
    reaches.
    """
    crate = tmp_path / "probe"
    (crate / "src").mkdir(parents=True)
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n',
        encoding="utf-8",
    )
    (crate / "src" / "lib.rs").write_text(
        "/// ```\n/// assert!(false);\n/// ```\n"
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n"
        "#[cfg(test)]\nmod tests { #[test] fn alpha() {} }\n",
        encoding="utf-8",
    )
    for directory, name in (("benches", "bench_case"), ("examples", "example_case"),
                            ("tests", "integration_case")):
        (crate / directory).mkdir()
        body = f"#[test] fn {name}() {{}}\n"
        if directory != "tests":
            body += "fn main() {}\n"
        (crate / directory / "case.rs").write_text(body, encoding="utf-8")
    timing_dir = tmp_path / "timings"
    environment = os.environ.copy()
    environment[case_timings.TIMING_DIR_ENV] = str(timing_dir)
    completed = subprocess.run(
        [sys.executable, str(SCRIPTS / "case_timings.py"), "run-cargo",
         "--gate", "rust.probe.test", "--", "cargo", "test", "--offline",
         "--no-fail-fast", "--manifest-path", str(crate / "Cargo.toml"),
         "--all-targets"],
        env=environment, capture_output=True, text=True, check=False,
    )
    assert completed.returncode == 0, completed.stdout + completed.stderr
    assert "can't mix --doc" not in completed.stdout + completed.stderr
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["rust.probe.test"])
    assert report.problems == []
    outcomes = {case.case_id: case.outcome for case in report.primary_cases}
    assert not [case_id for case_id in outcomes if case_id.startswith("doc::")]
    for name in ("alpha", "bench_case", "example_case", "integration_case"):
        assert [case_id for case_id, outcome in outcomes.items()
                if case_id.endswith(name) and outcome == "pass"], (name, outcomes)


def test_run_cargo_kill_keeps_completed_binaries_visible(tmp_path: Path) -> None:
    # #1051: when the gate CPU-kills run-cargo mid-suite, the output must
    # already name every completed test/binary and the one in flight, or the
    # kill reads as "0 test(s) completed" however far the suite got. A fake
    # cargo + fake libtest binaries make the kill deterministic: binary one
    # completes, binary two starts a test and sleeps; the wrapper is killed
    # by process group, as dagrun kills it.
    import signal
    import threading

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()

    def fake_binary(name: str, body: str) -> Path:
        path = bin_dir / name
        path.write_text("#!/bin/sh\n" + body, encoding="utf-8")
        path.chmod(0o755)
        return path

    one = fake_binary(
        "fake-one",
        'if [ "$1" = "--list" ]; then echo "alpha: test"; exit 0; fi\n'
        'echo \'{"type":"test","event":"started","name":"alpha"}\'\n'
        'echo \'{"type":"test","event":"ok","name":"alpha"}\'\n',
    )
    two = fake_binary(
        "fake-two",
        'if [ "$1" = "--list" ]; then echo "gamma: test"; exit 0; fi\n'
        'echo \'{"type":"test","event":"started","name":"gamma"}\'\n'
        "exec sleep 120\n",
    )
    artifact = (
        '{{"executable": "{exe}", "profile": {{"test": true}}, '
        '"target": {{"name": "{name}"}}, "package_id": "fake 0.1.0"}}\n'
    )
    cargo = fake_binary(
        "cargo",
        'for arg in "$@"; do if [ "$arg" = "--doc" ]; then exit 0; fi; done\n'
        + "".join(
            f"printf '%s\\n' '{artifact.format(exe=exe, name=name)}'\n"
            for exe, name in ((one, "one"), (two, "two"))
        ),
    )
    process = subprocess.Popen(
        [
            sys.executable,
            str(SCRIPTS / "case_timings.py"),
            "run-cargo",
            "--gate",
            "rust.probe.test",
            "--",
            str(cargo),
            "test",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        start_new_session=True,
    )
    lines: list[str] = []

    def collect() -> None:
        assert process.stdout is not None
        for line in process.stdout:
            lines.append(line)

    reader = threading.Thread(target=collect, daemon=True)
    reader.start()
    import time

    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and not (
        any(line.startswith("##TEST-END fake/one::alpha") for line in lines)
        and any(line.startswith("##TEST-START fake/two::gamma") for line in lines)
    ):
        time.sleep(0.05)
    seen_before_kill = list(lines)
    os.killpg(process.pid, signal.SIGTERM)
    process.wait(timeout=20)
    reader.join(timeout=20)
    # Binary one's attestation was on the wire BEFORE the kill, and binary
    # two's in-flight test is named: a CPU kill can no longer read as zero
    # test events.
    assert any(
        line.startswith("##TEST-END fake/one::alpha ok") for line in seen_before_kill
    ), seen_before_kill
    assert any(
        line.startswith("##TEST-START fake/two::gamma") for line in seen_before_kill
    ), seen_before_kill


def test_examples_harness_emits_a_verifiable_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    spec = importlib.util.spec_from_file_location(
        "_dagrun_examples_timing", SCRIPTS / "check_dagrun_examples.py"
    )
    assert spec is not None and spec.loader is not None
    checker = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = checker
    spec.loader.exec_module(checker)

    example = tmp_path / "01-linear-chain.json"
    example.write_text("{}", encoding="utf-8")
    timing_dir = tmp_path / "timings"

    def fake_run(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(argv, 0)

    monkeypatch.setenv(case_timings.TIMING_DIR_ENV, str(timing_dir))
    monkeypatch.setenv("DAGRUN_OUTER_RUN", "examples.run.python")
    monkeypatch.setattr(checker, "_effective_validation_jobs", lambda: 4)
    monkeypatch.setattr(checker, "_effective_memory_budget_bytes", lambda: 1 << 35)
    monkeypatch.setattr(checker, "REPO_ROOT", tmp_path)
    monkeypatch.setattr(checker, "_examples", lambda: [example])
    monkeypatch.setattr(checker, "_engine", lambda _name: (["fake-dagrun"], {}))
    monkeypatch.setattr(checker.subprocess, "run", fake_run)
    monkeypatch.setattr(checker, "_profile_smoke", lambda *args, **kwargs: None)

    assert checker.main(["--engine", "python"]) == 0
    report = case_timings.verify_directory(
        timing_dir, expected_gates=["examples.run.python"]
    )
    assert report.problems == []
    assert {case.case_id for case in report.primary_cases} == {
        "01-linear-chain.json",
        "profile-smoke",
    }


def test_run_cargo_tags_a_target_dir_parent_it_creates(tmp_path: Path) -> None:
    """A nested target dir's new parent gets a CACHEDIR.TAG, so `cargo clean` accepts it later."""
    created = tmp_path / "fresh" / "rs" / "target"
    case_timings._tag_created_target_parent(
        ["--release", "--target-dir", str(created / "validation-tests"), "-p", "x"]
    )
    assert (created / "CACHEDIR.TAG").read_text().startswith(
        "Signature: 8a477f597d28d172789f06886806bc55\n"
    )
    assert not (created / "validation-tests").exists()

    joined = tmp_path / "joined" / "target"
    case_timings._tag_created_target_parent([f"--target-dir={joined / 'validation-tests'}"])
    assert (joined / "CACHEDIR.TAG").is_file()

    existing = tmp_path / "existing"
    existing.mkdir()
    case_timings._tag_created_target_parent(["--target-dir", str(existing / "validation-tests")])
    assert list(existing.iterdir()) == []


def _git(root: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(root), *args], check=True, capture_output=True, text=True,
        env={**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"},
    ).stdout.strip()


def _stamped_cargo(
    tmp_path: Path, name: str = "repo", *, donors: int = 1,
    doctest_list_fails: bool = False, binary_list_fails: bool = False,
) -> tuple[Path, Path, dict[str, Path], Path]:
    """A checkout and a fake Cargo reporting a donor beside its tests.

    The binary's unit test shares the donor's target name and manifest,
    as Cargo really reports it, and a dependency's test rides along in
    the same stream. Each test binary records what stamps it saw, so a
    stamp that landed after the first ``--list`` can't pass for one that
    landed before it. Cargo's own calls land beside the fake binary, so
    a test can prove which phases the runner actually asked for.
    """
    repo = tmp_path / name
    files = {
        "rs/Cargo.toml": "[workspace]\n",
        "rs/Cargo.lock": "# lock\n",
        "rs/build-stamp/inputs.tsv": (
            "tool\ttool\trs/tool rs/dep rs/build-stamp rs/Cargo.toml rs/Cargo.lock\n"
        ),
        "rs/tool/Cargo.toml": "[package]\nname = 'tool'\n",
        "rs/tool/src/lib.rs": "pub fn tool() {}\n",
        "rs/dep/Cargo.toml": "[package]\nname = 'dep'\n",
        "rs/dep/src/lib.rs": "pub fn dep() {}\n",
        ".gitignore": "rs/target/\n",
    }
    for relative, text in files.items():
        (repo / relative).parent.mkdir(parents=True, exist_ok=True)
        (repo / relative).write_text(text, encoding="utf-8")
    _git(repo, "init", "-q")
    _git(repo, "config", "user.email", "test@example.invalid")
    _git(repo, "config", "user.name", "test")
    _git(repo, "add", "-A")
    _git(repo, "commit", "-q", "-m", "initial")
    release = repo / "rs/target/validation-tests/release"
    paths = {
        "donor": release / "tool",
        "unit": release / "deps/tool-0123456789abcdef",
        "cli": release / "deps/cli_donor-0123456789abcdef",
        "dep": release / "deps/dep-0123456789abcdef",
    }
    log = repo / "runs.log"
    stamps = " ".join(
        f'"{paths[key]}.provenance"' for key in ("donor", "unit", "cli")
    )
    for key, path in paths.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        if key == "donor":
            path.write_text("#!/bin/sh\necho donor\n", encoding="utf-8")
        else:
            path.write_text(
                "#!/bin/sh\n"
                f'for stamp in {stamps}; do [ -f "$stamp" ] || echo "missing $stamp" >> "{log}"; done\n'
                f'echo "ran {key} $1" >> "{log}"\n'
                'if [ "$1" = "--list" ]; then echo "alpha: test"; '
                + ('echo "error: listing exploded" >&2; exit 101; ' if binary_list_fails
                   else 'exit 0; ')
                + 'fi\n'
                'echo \'{"type":"test","event":"started","name":"alpha"}\'\n'
                'echo \'{"type":"test","event":"ok","name":"alpha"}\'\n',
                encoding="utf-8",
            )
        path.chmod(0o755)
    tool_manifest = str(repo / "rs/tool/Cargo.toml")
    reported: list[dict[str, object]] = []

    def artifact(
        package: str, target: str, kind: list[str], manifest: str, test: bool, key: str
    ) -> dict[str, object]:
        return {
            "reason": "compiler-artifact",
            "package_id": f"{package} 0.1.0",
            "manifest_path": manifest,
            "target": {"name": target, "kind": kind},
            "profile": {"test": test},
            "executable": str(paths[key]),
        }

    reported.append(artifact("dep", "dep", ["lib"], str(repo / "rs/dep/Cargo.toml"), True, "dep"))
    reported.append(artifact("tool", "tool", ["bin"], tool_manifest, True, "unit"))
    reported.extend(
        artifact("tool", "tool", ["bin"], tool_manifest, False, "donor")
        for _ in range(donors)
    )
    reported.append(artifact("tool", "cli_donor", ["test"], tool_manifest, True, "cli"))
    cargo = tmp_path / f"{name}-bin/cargo"
    cargo.parent.mkdir(parents=True)
    doc_failure = (
        'if [ "$listed" = 1 ]; then echo "partial: test"; '
        'echo "error: rustdoc exploded" >&2; exit 101; fi\n'
        if doctest_list_fails else ""
    )
    cargo.write_text(
        "#!/bin/sh\n"
        f'echo "$@" >> "{cargo.parent / "calls.log"}"\n'
        'doc=0; listed=0\n'
        'for arg in "$@"; do [ "$arg" = "--doc" ] && doc=1; '
        '[ "$arg" = "--list" ] && listed=1; done\n'
        f'if [ "$doc" = 1 ]; then\n{doc_failure}exit 0; fi\n'
        + "".join(
            f"printf '%s\\n' '{json.dumps(item)}'\n" for item in reported
        ),
        encoding="utf-8",
    )
    cargo.chmod(0o755)
    return repo, cargo, paths, log


@pytest.mark.parametrize("selector", [[], ["--all-targets"]])
def test_run_cargo_stamps_the_donor_and_its_tests_before_any_of_them_runs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
    selector: list[str],
) -> None:
    monkeypatch.delenv(case_timings.TIMING_DIR_ENV, raising=False)
    repo, cargo, paths, log = _stamped_cargo(tmp_path)
    head = _git(repo, "rev-parse", "HEAD")
    status = case_timings._run_cargo(
        [str(cargo), "test", *selector], gate="rust.tool.test",
        stamp_package="tool", stamp_root=repo,
    )
    assert status == 0
    # Real HEAD, hash-bound, on the donor and on both of the package's
    # test binaries. A donor refuses to start without one (#3199), and
    # no environment variable or test revision stands in for it.
    for key in ("donor", "unit", "cli"):
        stamp = paths[key].with_name(paths[key].name + ".provenance")
        fields = dict(line.split("=", 1) for line in stamp.read_text().splitlines())
        assert fields["git_head"] == head and fields["dirty"] == "0", key
        assert fields["binary_sha256"] == hashlib.sha256(
            paths[key].read_bytes()
        ).hexdigest(), key
    # The dependency's test describes other inputs, so it isn't stamped
    # with this package's, even though the suite ran it.
    assert not paths["dep"].with_name(paths["dep"].name + ".provenance").exists()
    runs = log.read_text()
    assert "missing" not in runs  # every stamp was there at the first --list
    assert "ran dep --list" in runs and "ran cli --list" in runs
    assert f"stamped 3 tool binar(ies) at commit {head}" in capsys.readouterr().out
    # The MSRV lane's exact composition, stamping and --all-targets
    # together: one Cargo call, and no doctest phase to refuse it.
    calls = (cargo.parent / "calls.log").read_text().splitlines()
    assert calls == (["test --all-targets --no-run --message-format json"] if selector
                     else ["test --no-run --message-format json",
                           "test --doc -- --list"])


@pytest.mark.parametrize("donors", [0, 2])
def test_run_cargo_without_one_donor_refuses_before_running_anything(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], donors: int,
) -> None:
    monkeypatch.delenv(case_timings.TIMING_DIR_ENV, raising=False)
    repo, cargo, paths, log = _stamped_cargo(tmp_path, donors=donors)
    status = case_timings._run_cargo(
        [str(cargo), "test"], gate="rust.tool.test",
        stamp_package="tool", stamp_root=repo,
    )
    assert status == 1
    assert f"Cargo reported {donors} non-test tool binaries" in capsys.readouterr().err
    assert not log.exists()  # the refusal came before the first --list
    assert not any(
        path.with_name(path.name + ".provenance").exists() for path in paths.values()
    )


@pytest.mark.parametrize("args", [[], ["--doc"]])
def test_a_failed_doctest_listing_is_not_a_crate_with_no_doctests(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str], args: list[str],
) -> None:
    """The listing is the doctests' only gate, so its failure is red.

    A command naming no target is what every validation Rust step
    runs, and a ``--doc``-only command can build with no artifacts at
    all. Either way a rustdoc that exploded used to leave the runner
    at 0, with no trace of the error.
    """
    monkeypatch.delenv(case_timings.TIMING_DIR_ENV, raising=False)
    _repo, cargo, _paths, _log = _stamped_cargo(tmp_path, doctest_list_fails=True)
    status = case_timings._run_cargo(
        [str(cargo), "test", *args], gate="rust.tool.test")
    captured = capsys.readouterr()
    assert status == 1
    assert "rustdoc exploded" in captured.err
    assert "doctest --list exited 101" in captured.err
    assert "partial: test" in captured.out  # shown, not read as an inventory
    # The phase never ran on the partial listing.
    calls = (cargo.parent / "calls.log").read_text().splitlines()
    assert [call for call in calls if "--doc" in call and "--list" not in call
            and "--no-run" not in call] == []


def test_a_failed_binary_listing_still_runs_the_suite_but_stays_red(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.delenv(case_timings.TIMING_DIR_ENV, raising=False)
    _repo, cargo, _paths, log = _stamped_cargo(tmp_path, binary_list_fails=True)
    status = case_timings._run_cargo([str(cargo), "test"], gate="rust.tool.test")
    captured = capsys.readouterr()
    assert status == 1  # every run passed; the listings didn't
    assert "listing exploded" in captured.err
    assert "--list exited 101" in captured.err
    assert "3 passed" in captured.out  # --no-fail-fast: the suite still ran
    assert "ran cli" in log.read_text()
