"""Gate admission: the counting cap, the exclusive class, FIFO, and reaping."""
from __future__ import annotations

import argparse
import datetime as dt
import fcntl
import gzip
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterable
from functools import cache
from pathlib import Path
from types import ModuleType

import pytest

GATE = Path(__file__).resolve().parents[2] / "scripts" / "gate.py"
PY = sys.executable


@pytest.fixture(autouse=True)
def _hermetic_gate_config(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """No host gate config may change a test result: every per-host file
    gate.py reads (interleave, slots, phase priority, blackout) points at
    a test-owned path that does not exist, and the interleave env hook is
    cleared. Tests that exercise a config set their own path or value
    after this fixture. The 2026-11-11 failure: the host's
    gate-interleave.toml held a temporary after_owners = 99, and the
    in-process interleave test read it and saw no interleave."""
    monkeypatch.setenv("GATE_INTERLEAVE_CONFIG", str(tmp_path / "hostless-gate-interleave.toml"))
    monkeypatch.setenv("GATE_SLOTS_CONFIG", str(tmp_path / "hostless-gate-slots.toml"))
    monkeypatch.setenv("GATE_SLOTS", "2")
    monkeypatch.setenv("GATE_PHASE_PRIORITY_CONFIG", str(tmp_path / "hostless-gate-phase-priority.toml"))
    monkeypatch.setenv("GATE_BLACKOUT_CONFIG", str(tmp_path / "hostless-gate.toml"))
    monkeypatch.setenv("GATE_DEFER_CONFIG", str(tmp_path / "hostless-gate-defer.toml"))
    # #3485: a host pool file would judge every test gate's cwd against a
    # real ledger; absent is the inert default each test starts from.
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "hostless-disk-pools.toml"))
    monkeypatch.setenv("MEMORY_FLOOR_CONFIG", str(tmp_path / "hostless-memory-floor.toml"))
    monkeypatch.setenv("GATE_RERUN_PROMOTE_CONFIG", str(tmp_path / "hostless-rerun-promote.toml"))
    monkeypatch.setenv("GATE_LOG_ROOT", str(tmp_path / "gate-logs"))
    monkeypatch.setenv("GATE_KNOWN_RED", str(tmp_path / "hostless-known-red.toml"))
    monkeypatch.delenv("GATE_RERUN_PROMOTE_MIN", raising=False)
    # #2062: a missing floor file means defaults, so tests fake a roomy
    # meminfo (200 GiB total, 190 available) rather than depend on the host.
    (tmp_path / "meminfo").write_text(
        "MemTotal:       209715200 kB\nMemAvailable:   199229440 kB\n")
    monkeypatch.setenv("MEMORY_FLOOR_MEMINFO", str(tmp_path / "meminfo"))
    monkeypatch.delenv("GATE_MEMORY_CLASS", raising=False)
    monkeypatch.delenv("GATE_MEMORY_NEED_GIB", raising=False)
    monkeypatch.delenv("GATE_MEMORY_MAX_GIB", raising=False)
    monkeypatch.setenv("GATE_DEFER_POLL_S", "0.05")
    monkeypatch.delenv("GATE_INTERLEAVE_AFTER", raising=False)
    monkeypatch.delenv("GATE_DEFER_UNIT_PATTERN", raising=False)
    monkeypatch.delenv("GATE_DEFER_MODE", raising=False)
    monkeypatch.delenv("GATE_DEFER_OBSERVE_LOG", raising=False)
    monkeypatch.delenv("GATE_DEFER_HOLDS_DIR", raising=False)
    monkeypatch.delenv("GATE_DEFER_QUIET_COMMAND", raising=False)
    monkeypatch.delenv("GATE_DEFER_NOW", raising=False)
    monkeypatch.setenv("GATE_DEFER_SHARED_HOLDS_DIR", str(tmp_path / "no-shared-holds"))
    monkeypatch.setenv("GATE_DEFER_HOLD_REPORT_STATE", str(tmp_path / "hold-reports.json"))
    monkeypatch.delenv("GATE_MEASUREMENT_OWNER", raising=False)
    # Tests run real gate.py subprocesses whose commands wait on files in
    # tmp_path; with CPU containment on, each admitted command becomes a
    # real systemd user scope, and a test that times out leaves its scope
    # (and its wait loop) running on the host. Tests never create real
    # scopes: the containment wrapper itself is covered in-process by
    # test_contained_command_wraps_in_a_quota_scope.
    monkeypatch.setenv("GATE_CPU_CONTAINMENT", "off")


@cache
def _modelled_env_keys() -> tuple[str, ...]:
    """The variables gate.py records by value in a spool entry.

    Reading gate.py's own list keeps a key it gains later out of every
    test environment here, instead of leaving a copy in this file to
    quietly fall behind."""
    raw = _gate_module()._SPOOL_MODELLED_ENV
    assert isinstance(raw, tuple)
    keys: list[str] = []
    for key in raw:
        assert isinstance(key, str)
        keys.append(key)
    return tuple(keys)


def _env(tmp_path: Path) -> dict[str, str]:
    # Modelled variables go too: the spool records them by value, and
    # several of them change how the gate itself runs, so a lane's own
    # setting would land in entries these tests read back. A test that
    # exercises one sets it after this call. Variables the spool knows
    # only by presence stay.
    excluded = ("GATE_PHASE_PRIORITY", "GATE_PRIORITY", "GATE_PRIORITY_REASON",
                "GATE_INTERLEAVE_AFTER", "GATE_INTERLEAVE_CONFIG",
                "GATE_DEFER_UNIT_PATTERN", "GATE_DEFER_MODE",
                "GATE_DEFER_OBSERVE_LOG", "GATE_DEFER_HOLDS_DIR",
                "GATE_DEFER_QUIET_COMMAND", "GATE_DEFER_NOW",
                "GATE_DEFER_SHARED_HOLDS_DIR", "GATE_MEASUREMENT_OWNER",
                "GATE_DEFER_HOLD_REPORT_STATE", *_modelled_env_keys())
    base = {key: value for key, value in os.environ.items() if key not in excluded}
    return {**base, "GATE_ADMISSION_DIR": str(tmp_path / "admission"),
            "GATE_LEDGER": str(tmp_path / "ledger.jsonl"), "GATE_PRUNE_TARGETS": "off",
            "GATE_SLOTS_CONFIG": str(tmp_path / "gate-slots.toml"),
            "GATE_INTERLEAVE_CONFIG": str(tmp_path / "gate-interleave.toml"),
            "GATE_PHASE_PRIORITY_CONFIG": str(tmp_path / "gate-phase-priority.toml"),
            "GATE_BLACKOUT_CONFIG": str(tmp_path / "gate.toml"),
            "GATE_DEFER_CONFIG": str(tmp_path / "gate-defer.toml"),
            "DISK_POOLS_CONFIG": str(tmp_path / "disk-pools.toml"),
            "MEMORY_FLOOR_CONFIG": str(tmp_path / "memory-floor.toml"),
            "GATE_RERUN_PROMOTE_CONFIG": str(tmp_path / "rerun-promote.toml"),
            "GATE_LOG_ROOT": str(tmp_path / "gate-logs"),
            "GATE_KNOWN_RED": str(tmp_path / "known-red.toml"),
            "MEMORY_FLOOR_MEMINFO": str(tmp_path / "meminfo"),
            "GATE_DEFER_SHARED_HOLDS_DIR": str(tmp_path / "no-shared-holds"),
            "GATE_DEFER_HOLD_REPORT_STATE": str(tmp_path / "hold-reports.json"),
            "GATE_DEFER_POLL_S": "0.05",
            # A lane may run the suite under GATE_SLOTS=1; the tests assume the default.
            "GATE_SLOTS": "2",
            # Admitted test commands never run in real systemd scopes (see
            # the fixture): a timed-out test would leak the scope.
            "GATE_CPU_CONTAINMENT": "off",
            # The real preflight runs validation steps; these tests give it a stand-in.
            "GATE_PREFLIGHT_COMMAND": "true"}


def _start(tmp_path: Path, *args: str) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [PY, str(GATE), *args], env=_env(tmp_path),
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)


def _wait_for_runs(tmp_path: Path, count: int) -> None:
    runs = tmp_path / "admission" / "runs"
    deadline = time.time() + 10
    while time.time() < deadline:
        if runs.exists() and len(list(runs.glob("*.json"))) >= count:
            return
        time.sleep(0.05)
    raise AssertionError("gate runners did not start")


def test_finished_runs_append_to_the_durable_ledger(tmp_path: Path) -> None:
    """#827: every finished run lands in the ledger outside /tmp, with its
    verdict and failed steps, and `stats` reports the first-run pass rate."""
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    ok = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "print('[a.step] ✓ PASS x'); print('validate: OK')"],
        env=env, capture_output=True, text=True)
    assert ok.returncode == 0, ok.stdout
    bad = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "print('[b.step] ✗ FAIL y'); print('validate: FAILED'); raise SystemExit(3)"],
        env=env, capture_output=True, text=True)
    assert bad.returncode == 3, bad.stdout
    rerun = subprocess.run(
        [PY, str(GATE), "--exclusive", "--", PY, "-c", "print('[b.step] ✓ PASS y'); print('validate: OK')"],
        env=env, capture_output=True, text=True)
    assert rerun.returncode == 0, rerun.stdout

    import json as _json
    rows = [_json.loads(line) for line in ledger.read_text().splitlines()]
    assert [row["verdict"] for row in rows] == ["pass", "fail", "pass"]
    assert rows[1]["failed_steps"] == ["b.step"] and rows[1]["kind"] == "gate"
    assert rows[2]["kind"] == "exclusive-rerun" and rows[2]["rerun_passed"] is True
    assert rows[0]["head_sha"] and rows[0]["finished_utc"].endswith("Z")
    assert all(row["queued_utc"].endswith("Z") for row in rows)
    assert all(row["queued_utc"] <= row["started_utc"] for row in rows)
    assert all(isinstance(row["wait_s"], float) and row["wait_s"] >= 0 for row in rows)

    stats = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True)
    assert stats.returncode == 0, stats.stdout
    assert "first-run pass rate 50.0%" in stats.stdout
    assert "failing step b.step: 1" in stats.stdout
    assert "1/1 exclusive rerun(s) passed" in stats.stdout
    assert "queue wait over 3 run(s): median" in stats.stdout


def test_incomplete_run_records_partial_with_incomplete_steps(tmp_path: Path) -> None:
    """#2207: a NO_RESULT (INCOMPLETE, exit 3) run records verdict "partial".

    The unmeasured step names land in their own ledger field, apart from
    failed steps, so rerunning exactly those steps is the obvious next move.
    """
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    incomplete = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "print('[g.fail] ◌ NO_RESULT   x (0s, NO_RESULT: killed)'); "
         "print('dagrun: PARTIAL - 0 passed, 0 failed, 1 no-result, 0 aborted'); "
         "print('validate: PARTIAL (incomplete: g.fail)'); raise SystemExit(3)"],
        env=env, capture_output=True, text=True)
    assert incomplete.returncode == 3, incomplete.stdout

    import json as _json
    rows = [_json.loads(line) for line in ledger.read_text().splitlines()]
    assert [row["verdict"] for row in rows] == ["partial"]
    assert rows[0]["exit_code"] == 3
    assert rows[0]["incomplete_steps"] == ["g.fail"]
    assert rows[0]["failed_steps"] == []


def test_ledger_rows_name_passed_steps_disjointly_and_old_rows_still_read(
        tmp_path: Path) -> None:
    """#2401: a row names the steps it ran green, disjoint from failed
    and NO_RESULT; a rerun lists exactly its green steps; stats still
    reads an older row with no passed_steps (unknown, never none)."""
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    ledger.write_text(json.dumps({
        "kind": "gate", "verdict": "pass", "started_utc": "2026-11-01T00:00:00Z",
        "finished_utc": "2026-11-01T00:01:00Z", "failed_steps": [],
    }) + "\n")
    run = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "print('[a.step] \u2713 PASS x'); print('[b.step] \u2717 FAIL y'); "
         "print('[c.step] \u25cc NO_RESULT z'); print('[b.step] \u2713 PASS y'); "
         "print('validate: FAILED'); raise SystemExit(1)"],
        env=env, capture_output=True, text=True, timeout=60)
    assert run.returncode == 1, run.stdout
    rerun = subprocess.run(
        [PY, str(GATE), "--rerun", "--", PY, "-c",
         "print('[b.step] \u2713 PASS y'); print('validate: OK')",
         "--selected", "b.step"],
        env=env, capture_output=True, text=True, timeout=60)
    assert rerun.returncode == 0, rerun.stdout
    rows = [json.loads(line) for line in ledger.read_text().splitlines()]
    assert "passed_steps" not in rows[0]
    assert rows[1]["passed_steps"] == ["a.step"]
    assert rows[1]["failed_steps"] == ["b.step"]
    assert rows[1]["incomplete_steps"] == ["c.step"]
    assert rows[2]["passed_steps"] == ["b.step"] and rows[2]["rerun"] is True
    stats = subprocess.run([PY, str(GATE), "stats"], env=env,
                           capture_output=True, text=True, timeout=60)
    assert stats.returncode == 0, stats.stdout + stats.stderr


def test_gate_children_do_not_inherit_the_host_readers_optin(tmp_path: Path) -> None:
    """#1170: gate children force the wrkslots readers opt-out.

    A parent may have opted the whole host into the readers soak by env and
    file; neither the preflight nor the admitted command may receive it.
    """

    preflight_env = tmp_path / "preflight.env"
    readers_file = tmp_path / "wrkslots-rust-readers"
    readers_file.write_text("enabled = true\n")
    env = {
        **_env(tmp_path),
        "WRKSLOTS_RUST_READERS": "1",
        "WRKSLOTS_RUST_READERS_FILE": str(readers_file),
        "GATE_PREFLIGHT_COMMAND": f"env > {preflight_env}",
    }
    child = (
        "import os; "
        "print('readers=' + os.environ.get('WRKSLOTS_RUST_READERS', '')); "
        "print('readers_file=' + os.environ.get('WRKSLOTS_RUST_READERS_FILE', '')); "
        "print('run_id=' + ('yes' if os.environ.get('GATE_ADMISSION_RUN_ID') else 'no'))"
    )
    result = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", child],
        env=env, capture_output=True, text=True, timeout=30,
    )
    expected_file = str(tmp_path / "admission" / "no-wrkslots-rust-readers")
    assert result.returncode == 0, result.stdout
    assert "readers=0" in result.stdout.splitlines()
    assert f"readers_file={expected_file}" in result.stdout.splitlines()
    assert "run_id=yes" in result.stdout.splitlines()
    preflight_lines = preflight_env.read_text().splitlines()
    assert "WRKSLOTS_RUST_READERS=0" in preflight_lines
    assert f"WRKSLOTS_RUST_READERS_FILE={expected_file}" in preflight_lines


#: #3445: interpreter switches the gate takes away from the launching shell,
#: because each one changes what a child computes, prints or exits with.
_PYTHON_SWITCHES_THE_GATE_OWNS = (
    "PYTHONASYNCIODEBUG", "PYTHON_BASIC_REPL", "PYTHONBREAKPOINT", "PYTHONCASEOK",
    "PYTHONCOERCECLOCALE", "PYTHON_COLORS", "PYTHON_CONTEXT_AWARE_WARNINGS",
    "PYTHON_CPU_COUNT", "PYTHONDEBUG", "PYTHONDEVMODE", "PYTHONFAULTHANDLER",
    "PYTHON_FROZEN_MODULES", "PYTHON_GIL", "PYTHONHASHSEED", "PYTHONHTTPSVERIFY",
    "PYTHONINSPECT", "PYTHONINTMAXSTRDIGITS", "PYTHONIOENCODING", "PYTHON_JIT",
    "PYTHONLAZYIMPORTSALL", "PYTHONLEGACYWINDOWSTDIO", "PYTHONLEGACYWINDOWSFSENCODING",
    "PYTHONMALLOC", "PYTHONMALLOCSTATS", "PYTHONNODEBUGRANGES", "PYTHONOPTIMIZE",
    "PYTHON_PERF_JIT_SUPPORT", "PYTHONPERFSUPPORT", "PYTHONPROFILEIMPORTTIME",
    "PYTHONSAFEPATH", "PYTHONSTARTUP", "PYTHON_THREAD_INHERIT_CONTEXT",
    "PYTHONTRACEMALLOC", "PYTHONUTF8", "PYTHONVERBOSE", "PYTHONWARNDEFAULTENCODING",
    "PYTHONWARNINGS",
    # Not in --help-env, and each one moves a child's results all the same.
    "PYTHONDUMPREFS", "PYTHONDUMPREFSFILE", "PYTHONEXECUTABLE",
    "_PYTHON_HOST_PLATFORM", "_PYTHON_SUBPROCESS_USE_POSIX_SPAWN",
    "_PYTHON_SYSCONFIGDATA_NAME", "_PYTHON_SYSCONFIGDATA_PATH",
)


@pytest.mark.parametrize(
    "spelling",
    [pytest.param(None, id="unset"), pytest.param("", id="empty"),
     pytest.param("0", id="zero"), "1", "yes", "2"],
)
def test_the_gate_owns_its_childrens_python_whatever_the_shell_left(
        monkeypatch: pytest.MonkeyPatch, spelling: str | None) -> None:
    """#3445: a recorded run's Python doesn't vary with its launching shell.

    Buffering becomes the gate's value in every spelling, the switches that
    change what an interpreter does don't travel at all, and where the
    toolchain and its packages live still does -- clearing PYTHONPATH
    generally would break a command that legitimately imports from it, and
    the steps that must not see one set their own.
    """
    gate = _gate_module()
    monkeypatch.setenv("AGENT_UTILS_PRIVATE_TMP", "0")
    monkeypatch.setenv("AGENTCTL_REGISTRY", "/caller/chosen")
    monkeypatch.setenv("GATE_PRIORITY", "owner")
    monkeypatch.setenv("GATE_PRIORITY_REASON", "the shell's, not the children's")
    monkeypatch.setenv("WRKSLOTS_RUST_READERS", "1")
    for name in _PYTHON_SWITCHES_THE_GATE_OWNS:
        monkeypatch.setenv(name, "the-shell-said-so")
    travelling = {
        "PYTHONPATH": "/caller/imports", "PYTHONHOME": "/caller/python",
        "PYTHONPLATLIBDIR": "lib64", "PYTHONUSERBASE": "/caller/user-base",
        "PYTHONNOUSERSITE": "1", "PYTHONDONTWRITEBYTECODE": "1",
        "PYTHONPYCACHEPREFIX": "/caller/pycache", "PYTHON_HISTORY": "/caller/history",
        "PYTHON_DISABLE_REMOTE_DEBUG": "1", "PYTHON": "/caller/python3",
        "VIRTUAL_ENV": "/caller/venv", "PYTHONTZPATH": "/caller/tz",
        "TZ": "America/New_York",
    }
    for name, value in travelling.items():
        monkeypatch.setenv(name, value)
    if spelling is None:
        monkeypatch.delenv("PYTHONUNBUFFERED", raising=False)
    else:
        monkeypatch.setenv("PYTHONUNBUFFERED", spelling)

    environment = gate._child_environment()

    assert environment["PYTHONUNBUFFERED"] == "1"
    assert [name for name in _PYTHON_SWITCHES_THE_GATE_OWNS if name in environment] == []
    assert {name: environment[name] for name in travelling} == travelling
    # Beside the values the gate already forced, not instead of them.
    assert environment["WRKSLOTS_RUST_READERS"] == "0"
    assert environment["AGENTCTL_REGISTRY"] == "/caller/chosen"
    assert "GATE_PRIORITY" not in environment
    assert "GATE_PRIORITY_REASON" not in environment
    # The gate's own overrides name the run and its CPU share. One of them
    # reaching for a Python switch doesn't reopen the shell's door either.
    reopened = gate._child_environment(
        PYTHONUNBUFFERED="0", PYTHONOPTIMIZE="2", PYTHONEXECUTABLE="/shell/python",
        WRKSLOTS_RUST_READERS="1", GATE_PRIORITY="owner",
        GATE_PRIORITY_REASON="an override's", GATE_ADMISSION_RUN_ID="run-1")
    assert reopened["PYTHONUNBUFFERED"] == "1"
    assert "PYTHONOPTIMIZE" not in reopened
    assert "PYTHONEXECUTABLE" not in reopened
    # Priority is the ticket's, and an override doesn't get to give it back.
    assert "GATE_PRIORITY" not in reopened
    assert "GATE_PRIORITY_REASON" not in reopened
    assert reopened["WRKSLOTS_RUST_READERS"] == "0"
    assert reopened["GATE_ADMISSION_RUN_ID"] == "run-1"


def test_gate_children_get_the_gates_python_in_the_preflight_and_the_command(
        tmp_path: Path) -> None:
    """#3445 through both doors, launched the way that found the defect.

    The launching environment has no PYTHONUNBUFFERED at all, which is the
    shape whose gate went red on three closed-pipe cases. A hash seed stands
    in for the owned switches here, since the rest would change gate.py's own
    run rather than only its children's, and PYTHONPATH shows that the
    location variables still travel.
    """
    preflight_env = tmp_path / "preflight.env"
    env = {key: value for key, value in _env(tmp_path).items()
           if key != "PYTHONUNBUFFERED"}
    env.update({"PYTHONHASHSEED": "12345", "PYTHONPATH": "/caller/imports",
                "GATE_PREFLIGHT_COMMAND": f"env > {preflight_env}"})
    child = (
        "import os, sys; "
        "print('unbuffered=' + os.environ.get('PYTHONUNBUFFERED', '<unset>')); "
        "print('write_through=' + str(getattr(sys.stdout, 'write_through', False))); "
        "print('hashseed=' + os.environ.get('PYTHONHASHSEED', '<unset>')); "
        "print('pythonpath=' + os.environ.get('PYTHONPATH', '<unset>'))"
    )
    result = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", child],
        env=env, capture_output=True, text=True, timeout=30,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    lines = result.stdout.splitlines()
    assert "unbuffered=1" in lines
    assert "write_through=True" in lines  # the interpreter really applied it
    assert "hashseed=<unset>" in lines
    assert "pythonpath=/caller/imports" in lines
    preflight_lines = preflight_env.read_text().splitlines()
    assert "PYTHONUNBUFFERED=1" in preflight_lines
    assert "PYTHONPATH=/caller/imports" in preflight_lines
    assert not [line for line in preflight_lines if line.startswith("PYTHONHASHSEED=")]


def test_shared_gates_run_up_to_the_cap_and_queue_the_rest(tmp_path: Path) -> None:
    sleepers = [_start(tmp_path, "--slots", "3", "--", PY, "-c", "import time; time.sleep(4)") for _ in range(3)]
    _wait_for_runs(tmp_path, 3)
    fourth = _start(tmp_path, "--", PY, "-c", "pass")
    out, _ = fourth.communicate(timeout=30)
    assert "queued at position 1" in out
    assert "admitted after" in out
    for proc in sleepers:
        proc.communicate(timeout=30)


def test_the_host_slots_file_caps_every_waiter_and_is_reread_while_queued(tmp_path: Path) -> None:
    """A host cap lowers a waiter's own --slots, and lifting it admits the
    queued waiter at once, without re-queueing, while the first still runs."""
    cap = tmp_path / "gate-slots.toml"
    cap.write_text("slots = 1\n")
    holder = _start(tmp_path, "--slots", "3", "--", PY, "-c", "import time; time.sleep(8)")
    _wait_for_runs(tmp_path, 1)
    second = _start(tmp_path, "--slots", "3", "--", PY, "-c", "pass")
    _wait_for_queue(tmp_path, 1)
    time.sleep(1.5)
    assert second.poll() is None  # held by the cap, not by its own --slots 3
    cap.unlink()
    out, _ = second.communicate(timeout=30)
    assert holder.poll() is None, "the second gate should start beside the first once the cap lifts"
    assert "queued at position 1" in out
    assert "admitted after" in out
    holder.communicate(timeout=30)


def test_a_malformed_host_slots_file_caps_at_one_and_says_why(tmp_path: Path) -> None:
    cap = tmp_path / "gate-slots.toml"
    for text in ("slots = 0\n", "slots = 'two'\n", "slots = 2\nextra = 1\n", "not toml = =\n"):
        cap.write_text(text)
        result = subprocess.run([PY, str(GATE), "status"], env={**_env(tmp_path), "GATE_SLOTS": "3"},
                                capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stdout
        assert "shared slots 1" in result.stdout, (text, result.stdout)
        assert "capping at 1" in result.stdout, (text, result.stdout)
    cap.write_text("slots = 2\n")
    result = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert f"shared slots 2 (host cap 2 from {cap})" in result.stdout
    cap.unlink()
    result = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert "shared slots 2 (no host cap;" in result.stdout


def _wait_for_queue(tmp_path: Path, count: int) -> None:
    """Wait for `count` queued tickets, each whole JSON (#1954): a ticket
    file only counts once its body parses.

    A ``--rerun`` reads the whole validation graph before it queues, and the gate
    gives that 120 s. On a cold runner it took over 20 s, so ten were too few (#700)."""
    queue = tmp_path / "admission" / "queue"
    deadline = time.time() + 130
    while time.time() < deadline:
        if queue.exists() and len(_raw_tickets(queue)[0]) >= count:
            return
        time.sleep(0.05)
    raise AssertionError("gate ticket did not queue")


def test_an_exclusive_run_waits_for_an_empty_box_and_blocks_new_gates(tmp_path: Path) -> None:
    holder = _start(tmp_path, "--slots", "3", "--", PY, "-c", "import time; time.sleep(4)")
    _wait_for_runs(tmp_path, 1)
    exclusive = _start(tmp_path, "--exclusive", "--", PY, "-c", "pass")
    # Start the shared gate only once the exclusive ticket is durably queued
    # ahead of it; starting both at once races their enqueue order.
    _wait_for_queue(tmp_path, 1)
    shared = _start(tmp_path, "--", PY, "-c", "pass")
    shared_out, _ = shared.communicate(timeout=30)
    exclusive_out, _ = exclusive.communicate(timeout=30)
    holder.communicate(timeout=30)
    # The shared gate queued behind the exclusive ticket ahead of it.
    assert "queued at position" in shared_out
    assert "class=exclusive" in exclusive_out


def test_a_nested_exclusive_gate_releases_its_parent_and_waits_for_other_gates(
    tmp_path: Path,
) -> None:
    order = tmp_path / "order.txt"
    holder = _start(
        tmp_path, "--", PY, "-c",
        f"import time; time.sleep(3); open({str(order)!r}, 'a').write('holder\\n')",
    )
    _wait_for_runs(tmp_path, 1)
    nested_script = (
        "import subprocess, sys\n"
        f"done = subprocess.run([sys.executable, {str(GATE)!r}, '--exclusive', '--', "
        f"sys.executable, '-c', \"open({str(order)!r}, 'a').write('nested\\\\n')\"])\n"
        "sys.exit(done.returncode)\n"
    )
    outer = _start(tmp_path, "--", PY, "-c", nested_script)
    outer_out, _ = outer.communicate(timeout=60)
    holder.communicate(timeout=30)
    assert outer.returncode == 0
    # The nested exclusive phase ran alone: after the unrelated holder gate
    # finished, never beside it, and without deadlocking on its own parent.
    assert order.read_text().splitlines() == ["holder", "nested"]
    assert "class=exclusive" in outer_out


def test_status_reports_finished_runs(tmp_path: Path) -> None:
    done = _start(tmp_path, "--", PY, "-c", "pass")
    done.communicate(timeout=30)
    status = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert "1 finished in 24h" in status.stdout


_BLACKOUT = """\
[[blackout]]
start = "00:15"
end = "04:00"
timezone = "America/New_York"
reason = "neighbour nightly job"
"""

_INSIDE = "2026-11-06T06:30:00+00:00"  # 01:30 EST, inside 00:15-04:00
_OUTSIDE = "2026-11-06T12:00:00+00:00"  # 07:00 EST, outside


def _blackout_env(tmp_path: Path, config_text: str | None, now: str) -> dict[str, str]:
    env = _env(tmp_path)
    env.pop("GATE_ADMISSION_RUN_ID", None)  # a fresh start, not a nested gate
    config = tmp_path / "gate.toml"
    if config_text is not None:
        config.write_text(config_text, encoding="utf-8")
    env["GATE_BLACKOUT_CONFIG"] = str(config)
    env["GATE_BLACKOUT_NOW"] = now
    return env


def _run_gate(tmp_path: Path, env: dict[str, str], *args: str) -> subprocess.CompletedProcess[str]:
    del tmp_path
    return subprocess.run(
        [PY, str(GATE), *args, "--", PY, "-c", "pass"],
        env=env, capture_output=True, text=True, timeout=30,
    )


def test_blackout_queues_a_start_inside_the_window_until_it_ends(tmp_path: Path) -> None:
    """A start requested inside a window waits it out in the queue rather than
    being refused, so the lane need not resubmit; nothing runs meanwhile."""
    marker = tmp_path / "ran"
    result = subprocess.run(
        [PY, str(GATE), "--wait-timeout", "2", "--", PY, "-c",
         f"open({str(marker)!r}, 'w').close()"],
        env=_blackout_env(tmp_path, _BLACKOUT, _INSIDE), capture_output=True, text=True, timeout=30,
    )
    assert result.returncode == 75, result.stdout  # gave up waiting: never admitted
    assert "waits out blackout 00:15-04:00 America/New_York" in result.stdout
    assert "starts resume 2026-11-06 04:00 EST" in result.stdout
    assert not marker.exists()


def test_no_wait_blackout_refuses_a_start_inside_the_window(tmp_path: Path) -> None:
    result = _run_gate(tmp_path, _blackout_env(tmp_path, _BLACKOUT, _INSIDE), "--no-wait-blackout")
    assert result.returncode == 78, result.stdout
    assert "00:15-04:00 America/New_York" in result.stdout
    assert "neighbour nightly job" in result.stdout
    assert "next allowed start 2026-11-06 04:00 EST" in result.stdout


def test_blackout_allows_a_start_outside_the_window(tmp_path: Path) -> None:
    result = _run_gate(tmp_path, _blackout_env(tmp_path, _BLACKOUT, _OUTSIDE))
    assert result.returncode == 0, result.stdout


def test_blackout_window_crossing_midnight(tmp_path: Path) -> None:
    config = _BLACKOUT.replace('start = "00:15"', 'start = "23:00"').replace(
        'end = "04:00"', 'end = "02:00"'
    )
    # 2026-11-06T04:30Z is 23:30 EST on Nov 5: inside a 23:00-02:00 window.
    result = _run_gate(tmp_path, _blackout_env(tmp_path, config, "2026-11-06T04:30:00+00:00"),
                       "--no-wait-blackout")
    assert result.returncode == 78, result.stdout
    assert "next allowed start 2026-11-06 02:00 EST" in result.stdout
    # 2026-11-06T08:00Z is 03:00 EST: outside it.
    result = _run_gate(tmp_path, _blackout_env(tmp_path, config, "2026-11-06T08:00:00+00:00"))
    assert result.returncode == 0, result.stdout


def test_ignore_blackout_starts_and_is_recorded_in_the_ledger(tmp_path: Path) -> None:
    env = _blackout_env(tmp_path, _BLACKOUT, _INSIDE)
    result = _run_gate(tmp_path, env, "--ignore-blackout")
    assert result.returncode == 0, result.stdout
    import json as _json

    rows = [_json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["blackout_ignored"] is True
    plain = _run_gate(tmp_path, _blackout_env(tmp_path, _BLACKOUT, _OUTSIDE))
    assert plain.returncode == 0, plain.stdout
    rows = [_json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["blackout_ignored"] is False


def test_no_blackout_config_means_no_blackout(tmp_path: Path) -> None:
    result = _run_gate(tmp_path, _blackout_env(tmp_path, None, _INSIDE))
    assert result.returncode == 0, result.stdout


def test_malformed_blackout_config_refuses_with_a_clear_error(tmp_path: Path) -> None:
    for text in (
        "this is not toml = =",
        '[[blackout]]\nstart = "25:00"\nend = "04:00"\ntimezone = "America/New_York"\n',
        '[[blackout]]\nstart = "00:15"\nend = "04:00"\ntimezone = "Nowhere/Special"\n',
        '[[blackout]]\nstart = "00:15"\nstart = "00:16"\nend = "04:00"\ntimezone = "America/New_York"\n',
    ):
        result = _run_gate(tmp_path, _blackout_env(tmp_path, text, _OUTSIDE))
        assert result.returncode == 2, (text, result.stdout)
        assert "gate blackout config" in result.stdout


def test_a_marked_phase_keeps_nested_blackout_behaviour(tmp_path: Path) -> None:
    """#1146 audit: the phase mark is not a rerun. A marked nested phase
    inside a blackout follows its parent admission's rule (it queues and
    waits the window out, even with --no-wait-blackout), while a top-level
    --rerun with --no-wait-blackout is refused. Its five selected steps go
    through the nested path, never the rerun step check."""
    env = _blackout_env(tmp_path, _BLACKOUT, _INSIDE)
    env["GATE_PHASE_PRIORITY"] = "1"
    runs = tmp_path / "admission" / "runs"
    runs.mkdir(parents=True)
    (runs / "parent-live.json").write_text(json.dumps(
        {"id": "parent-live", "pid": os.getpid(), "class": "shared", "queued_at": 0}))
    nested = subprocess.run(
        [PY, str(GATE), "--exclusive", "--no-wait-blackout", "--wait-timeout", "2",
         "--", PY, "-c", "pass", "--selected", "a.step,b.step,c.step,d.step,e.step"],
        env={**env, "GATE_ADMISSION_RUN_ID": "parent-live"},
        capture_output=True, text=True, timeout=30)
    assert nested.returncode == 75, nested.stdout  # waited out, not refused
    assert "waits out blackout" in nested.stdout
    rerun = subprocess.run(
        [PY, str(GATE), "--rerun", "--no-wait-blackout", "--", PY, "-c", "pass",
         "--selected", "a.step"],
        env=env, capture_output=True, text=True, timeout=30)
    assert rerun.returncode == 78, rerun.stdout


def test_blackout_help_documents_config_and_flag(tmp_path: Path) -> None:
    result = subprocess.run(
        [PY, str(GATE), "--help"], env=_env(tmp_path), capture_output=True, text=True, timeout=30
    )
    assert result.returncode == 0
    assert "~/.local/etc/agent-utils/gate.toml" in result.stdout
    assert "[[blackout]]" in result.stdout
    assert "--ignore-blackout" in result.stdout
    assert "--no-wait-blackout" in result.stdout
    assert "--rerun" in result.stdout


def _gate_scope_units() -> set[str]:
    """Live agent-utils-gate-*.scope user units, or empty where systemctl
    cannot list them (no user systemd on this host)."""
    try:
        done = subprocess.run(
            ["systemctl", "--user", "list-units", "agent-utils-gate-*.scope",
             "--all", "--no-legend"],
            capture_output=True, text=True, timeout=30)
    except OSError:
        return set()
    if done.returncode != 0:
        return set()
    return {line.split()[0] for line in done.stdout.splitlines() if line.split()}


def _own_gate_scopes(admission: Path, gate_pids: Iterable[int]) -> set[str]:
    """The scope names this test's own gates could have made (#2450).

    Every gate on the host names its scope ``agent-utils-gate-<run id>``, and
    its preflight's ``agent-utils-gate-preflight-<gate pid>``, so a real gate
    that starts while the test runs adds one too: a leak check must never diff
    the host's whole set. The test's run ids are in its private admission
    directory: a history row for each finished gate, a queue or runs ticket for
    any gate still waiting or running."""
    ids: set[str] = set()
    history = admission / "history.jsonl"
    if history.exists():
        for line in history.read_text(errors="replace").splitlines():
            try:
                row = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(row, dict) and row.get("id"):
                ids.add(str(row["id"]))
    for ticket in [*admission.glob("queue/*.json"), *admission.glob("runs/*.json")]:
        try:
            data = json.loads(ticket.read_text())
        except (OSError, json.JSONDecodeError):
            data = None
        ids.add(str(data["id"]) if isinstance(data, dict) and data.get("id") else ticket.stem)
    names = {f"agent-utils-gate-{run_id}.scope" for run_id in ids}
    names |= {f"agent-utils-gate-preflight-{pid}.scope" for pid in gate_pids}
    return names


def _leaked_own_scopes(
    admission: Path,
    gate_pids: Iterable[int],
    live: Callable[[], set[str]] = _gate_scope_units,
    settle_s: float = 120.0,
) -> list[str]:
    """This test's own gate scopes that are still live. Scope teardown can lag
    process exit, so wait (up to the generous ``settle_s``) for them to go."""
    pids = list(gate_pids)
    deadline = time.time() + settle_s
    while True:
        leaked = live() & _own_gate_scopes(admission, pids)
        if not leaked or time.time() >= deadline:
            return sorted(leaked)
        time.sleep(0.25)


def test_the_scope_leak_check_ignores_a_foreign_gate_scope(tmp_path: Path) -> None:
    """#2450 negative control: a real gate elsewhere on the host that starts
    mid-test adds an agent-utils-gate-* scope (and a preflight scope); neither
    is this test's leak."""
    admission = tmp_path / "admission"
    (admission / "runs").mkdir(parents=True)
    (admission / "history.jsonl").write_text(json.dumps({"id": "100-own"}) + "\n")
    (admission / "runs" / "300-own.json").write_text(json.dumps({"id": "300-own"}))
    foreign = {"agent-utils-gate-200-foreign.scope", "agent-utils-gate-preflight-999.scope"}
    appears: list[set[str]] = [set(), foreign]
    assert _leaked_own_scopes(admission, [4242], live=lambda: appears.pop(0), settle_s=0) == []
    assert _leaked_own_scopes(admission, [4242], live=lambda: appears.pop(0), settle_s=0) == []


def test_the_scope_leak_check_still_names_the_tests_own_scopes(tmp_path: Path) -> None:
    """#2450 control: a scope named for one of the test's own run ids (finished,
    waiting or running) or for one of its gates' preflights is still a leak,
    next to a foreign scope that is not."""
    admission = tmp_path / "admission"
    (admission / "queue").mkdir(parents=True)
    (admission / "runs").mkdir()
    (admission / "history.jsonl").write_text(json.dumps({"id": "100-own"}) + "\nnot json\n")
    (admission / "queue" / "300-waiting.json").write_text(json.dumps({"id": "300-waiting"}))
    (admission / "runs" / "400-running.json").write_text("{torn")
    live = {"agent-utils-gate-100-own.scope", "agent-utils-gate-300-waiting.scope",
            "agent-utils-gate-400-running.scope", "agent-utils-gate-preflight-4242.scope",
            "agent-utils-gate-200-foreign.scope"}
    assert _leaked_own_scopes(admission, [4242], live=lambda: live, settle_s=0) == [
        "agent-utils-gate-100-own.scope", "agent-utils-gate-300-waiting.scope",
        "agent-utils-gate-400-running.scope", "agent-utils-gate-preflight-4242.scope"]


def test_the_scope_leak_check_waits_for_a_lagging_teardown(tmp_path: Path) -> None:
    """#2450: the check waits on the condition (the test's own scope gone), not
    a wall-clock budget; a scope that goes after a few polls is no leak."""
    admission = tmp_path / "admission"
    admission.mkdir()
    (admission / "history.jsonl").write_text(json.dumps({"id": "100-own"}) + "\n")
    polls = [{"agent-utils-gate-100-own.scope"}] * 3 + [set()]
    assert _leaked_own_scopes(admission, [], live=lambda: polls.pop(0)) == []
    assert polls == []


def test_a_rerun_ticket_jumps_ordinary_queued_gates(tmp_path: Path) -> None:
    """A --rerun ticket sorts ahead of every ordinary queued ticket and is
    granted as soon as the running gate finishes."""
    order = tmp_path / "order.txt"

    def note(tag: str) -> str:
        return f"open({str(order)!r}, 'a').write({tag!r} + '\\n')"

    gate = tmp_path / "release"
    running = _start(tmp_path, "--exclusive", "--", PY, "-c",
                     f"import os, time\nwhile not os.path.exists({str(gate)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    queue = tmp_path / "admission" / "queue"

    def wait_queued(count: int) -> None:
        # Wait on the queue condition (ticket files appearing) with a
        # generous bound; a 10 s wall clock flaked under load with
        # "tickets did not queue" (agent-utils-1494).
        deadline = time.time() + 120
        while len(list(queue.glob("*.json"))) < count:
            assert time.time() < deadline, "tickets did not queue"
            time.sleep(0.05)

    ordinary = _start(tmp_path, "--", PY, "-c", note("ordinary"))
    wait_queued(1)
    rerun = _start(tmp_path, "--rerun", "--", PY, "-c", note("rerun"), "--selected", "a.step")
    wait_queued(2)
    gate.write_text("")
    for proc in (running, ordinary, rerun):
        out, _ = proc.communicate(timeout=30)
        assert proc.returncode == 0, out
    assert order.read_text().split() == ["rerun", "ordinary"]
    # No systemd scope this test's own gates made may survive it (they leaked
    # on 2026-11-10/11 when the test timed out under load). Only this test's
    # own scope names count: a real gate that starts on the host meanwhile is
    # not a leak (#2450).
    leaked = _leaked_own_scopes(tmp_path / "admission", [p.pid for p in (running, ordinary, rerun)])
    assert not leaked, f"test leaked gate scope(s): {leaked}"


def test_cpu_quota_comes_from_the_slots_file_with_a_default(tmp_path: Path) -> None:
    """#1254: cpu_quota_cpus in the gate-slots file sets the per-gate cap;
    no setting means the 48-CPU default; an env override wins."""
    gate = _gate_module()
    slots = tmp_path / "gate-slots.toml"
    slots.write_text("slots = 2\ncpu_quota_cpus = 12\n")
    assert gate.host_cpu_quota_cpus(slots) == 12
    assert gate.host_slot_cap(slots) == (2, None)
    slots.write_text("slots = 3\n")
    assert gate.host_cpu_quota_cpus(slots) == gate.DEFAULT_CPU_QUOTA_CPUS == 48
    old = os.environ.get("GATE_CPU_QUOTA_CPUS")
    os.environ["GATE_CPU_QUOTA_CPUS"] = "7"
    try:
        assert gate.host_cpu_quota_cpus() == 7
        # An explicit file stays authoritative inside a contained gate,
        # whose child environment sets $GATE_CPU_QUOTA_CPUS.
        slots.write_text("slots = 2\ncpu_quota_cpus = 12\n")
        assert gate.host_cpu_quota_cpus(slots) == 12
    finally:
        if old is None:
            del os.environ["GATE_CPU_QUOTA_CPUS"]
        else:
            os.environ["GATE_CPU_QUOTA_CPUS"] = old


def test_capped_environment_lowers_schedulers_but_keeps_a_smaller_caller_value(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1254: VALIDATE_MAX_CPUS (dagrun -j) and GOMAXPROCS (esbuild) are
    capped at the quota; a smaller caller value is honoured."""
    gate = _gate_module()
    monkeypatch.delenv("VALIDATE_MAX_CPUS", raising=False)
    monkeypatch.delenv("GOMAXPROCS", raising=False)
    capped = gate._capped_environment(48)
    assert capped["VALIDATE_MAX_CPUS"] == "48" and capped["GOMAXPROCS"] == "48"
    monkeypatch.setenv("VALIDATE_MAX_CPUS", "8")
    monkeypatch.setenv("GOMAXPROCS", "200")
    capped = gate._capped_environment(48)
    assert capped["VALIDATE_MAX_CPUS"] == "8" and capped["GOMAXPROCS"] == "48"


def test_contained_command_wraps_in_a_quota_scope(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1254: the admitted command runs in a systemd user scope with
    CPUQuota = quota x 100%; the opt-out runs it bare."""
    gate = _gate_module()
    monkeypatch.delenv("GATE_CPU_CONTAINMENT", raising=False)
    wrapped, contained = gate._contained_command(["echo", "hi"], "1234-abcd", 48)
    assert contained and "CPUQuota=4800%" in wrapped and wrapped[-2:] == ["echo", "hi"]
    assert any("agent-utils-gate-1234-abcd" in word for word in wrapped)
    monkeypatch.setenv("GATE_CPU_CONTAINMENT", "off")
    bare, contained = gate._contained_command(["echo", "hi"], "1234-abcd", 48)
    assert not contained and bare == ["echo", "hi"]
def test_timing_sensitive_steps_come_from_the_dag_declaration() -> None:
    """#1260: only a gate-exclusive-labelled (or unknown) step is sensitive."""
    gate = _gate_module()
    labels = {
        "python.tick-hub.test": {"validation-cross"},
        "cross.agentctl.differential-0": ["component-agentctl", gate.TIMING_SENSITIVE_LABEL],
    }
    labels = {k: set(v) for k, v in labels.items()}
    assert gate._timing_sensitive_steps(["python.tick-hub.test"], labels) == []
    assert gate._timing_sensitive_steps(
        ["python.tick-hub.test", "cross.agentctl.differential-0"], labels
    ) == ["cross.agentctl.differential-0"]
    assert gate._timing_sensitive_steps(["no.such.step"], labels) == ["no.such.step"]
    real = gate._dag_step_labels()
    # #1249 cross-differentials-robust: every differential dropped the
    # gate-exclusive label, so no real step is timing-sensitive now.
    assert gate.TIMING_SENSITIVE_LABEL not in real["cross.agentctl.differential-0"]
    assert gate._timing_sensitive_steps(["cross.agentctl.differential-0"], real) == []
    assert gate._timing_sensitive_steps(["python.dagrun.shard-0"], real) == []


def test_a_non_timing_rerun_runs_shared_and_still_records_a_rerun(tmp_path: Path) -> None:
    """#1260: a rerun of known non-timing steps is admitted shared, keeps
    the rerun ledger kind, and says which class it took."""
    env = _env(tmp_path)
    done = subprocess.run(
        [PY, str(GATE), "--rerun", "--", PY, "-c", "print('validate: OK')",
         "--selected", "python.dagrun.shard-0"],
        env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stdout
    assert "runs in the shared class" in done.stdout
    rows = [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["kind"] == "exclusive-rerun" and rows[-1]["rerun"] is True
def _fake_validate(tmp_path: Path) -> Path:
    fake = tmp_path / "validate.py"
    fake.write_text("print('validate: OK')\n")
    return fake


def _local_env(tmp_path: Path) -> dict[str, str]:
    return {**_env(tmp_path), "GATE_LOCAL_PREFLIGHT_DIR": str(tmp_path / "local-passes")}


def test_a_full_gate_without_a_local_pass_is_refused(tmp_path: Path) -> None:
    """#1262: a full gate with no fresh local pass for its tree never queues.
    #3142: its row names no tree either, even with a `--base` to resolve,
    because a missing marker measured nothing."""
    fake = _fake_validate(tmp_path)
    done = subprocess.run([PY, str(GATE), "--", PY, str(fake), "--base", "HEAD"],
                          env=_local_env(tmp_path), capture_output=True, text=True, timeout=60)
    assert done.returncode == 65, done.stdout
    assert "local preflight FAILED" in done.stdout
    rows = [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["kind"] == "preflight-refused"
    assert rows[-1]["local_preflight"] == "missing"
    assert rows[-1]["payload_started"] is False
    for field in ("head_sha", "tree_sha", "tree_at_start", "base_sha",
                  "base_ref_sha", "merge_base_sha"):
        assert rows[-1][field] is None, field


def test_a_full_gate_with_a_fresh_local_pass_or_the_escape_hatch_queues(tmp_path: Path) -> None:
    """#1262: a fresh same-tree record admits; --no-local-preflight admits
    and the ledger records its reason."""
    gate = _gate_module()
    fake = _fake_validate(tmp_path)
    env = _local_env(tmp_path)
    tree = gate._working_tree_hash(gate._repo_root())
    assert tree
    passes = tmp_path / "local-passes"
    passes.mkdir()
    (passes / f"{tree}.json").write_text(json.dumps(
        {"tree": tree, "finished_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())}))
    done = subprocess.run([PY, str(GATE), "--", PY, str(fake)],
                          env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stdout
    assert "local preflight passed" in done.stdout
    rows = [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["local_preflight"] == "passed"

    skipped = subprocess.run(
        [PY, str(GATE), "--no-local-preflight", "docs-only change", "--", PY, str(fake)],
        env={**env, "GATE_LOCAL_PREFLIGHT_DIR": str(tmp_path / "empty-passes")},
        capture_output=True, text=True, timeout=60)
    assert skipped.returncode == 0, skipped.stdout
    rows = [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["local_preflight"] == "skipped: --no-local-preflight docs-only change"


def test_a_stale_local_pass_does_not_satisfy_the_gate(tmp_path: Path) -> None:
    """#1262: a record older than the freshness window does not admit."""
    gate = _gate_module()
    fake = _fake_validate(tmp_path)
    tree = gate._working_tree_hash(gate._repo_root())
    passes = tmp_path / "local-passes"
    passes.mkdir()
    stale = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 48 * 3600))
    (passes / f"{tree}.json").write_text(json.dumps({"tree": tree, "finished_utc": stale}))
    done = subprocess.run([PY, str(GATE), "--", PY, str(fake)],
                          env=_local_env(tmp_path), capture_output=True, text=True, timeout=60)
    assert done.returncode == 65, done.stdout


def test_a_rerun_must_name_a_few_selected_steps(tmp_path: Path) -> None:
    none = subprocess.run([PY, str(GATE), "--rerun", "--", PY, "-c", "pass"],
                          env=_env(tmp_path), capture_output=True, text=True, timeout=30)
    assert none.returncode == 2 and "--selected" in none.stdout
    many = subprocess.run([PY, str(GATE), "--rerun", "--", PY, "-c", "pass",
                           "--selected", "a,b,c,d,e"],
                          env=_env(tmp_path), capture_output=True, text=True, timeout=30)
    assert many.returncode == 2 and "at most 4" in many.stdout


def _start_env(tmp_path: Path, env: dict[str, str], *args: str) -> subprocess.Popen[str]:
    del tmp_path
    return subprocess.Popen(
        [PY, str(GATE), *args], env=env,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)


def _phase_scenario(tmp_path: Path, env: dict[str, str]) -> tuple[list[str], dict[str, object]]:
    """A shared holder runs; an admitted shared gate starts its nested
    exclusive phase, which queues behind the holder; then an ordinary shared
    gate and a later rerun queue behind it. Returns the run order and the
    phase ticket."""
    order = tmp_path / "order.txt"
    release = tmp_path / "release"
    holder = _start_env(
        tmp_path, env, "--", PY, "-c",
        f"import os, time\nwhile not os.path.exists({str(release)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    nested_script = (
        "import subprocess, sys\n"
        f"done = subprocess.run([sys.executable, {str(GATE)!r}, '--exclusive', '--', "
        f"sys.executable, '-c', \"open({str(order)!r}, 'a').write('phase\\\\n')\", "
        "'--selected', 'cross.a,cross.b,cross.c,cross.d,cross.e'])\n"
        "sys.exit(done.returncode)\n"
    )
    outer = _start_env(tmp_path, env, "--", PY, "-c", nested_script)
    queue = tmp_path / "admission" / "queue"
    deadline = time.time() + 20
    ticket: dict[str, object] = {}
    while not ticket and time.time() < deadline:
        for path in queue.glob("*.json"):
            try:
                data = json.loads(path.read_text())
            except (OSError, ValueError):
                continue
            if data.get("class") == "exclusive":
                ticket = data
        time.sleep(0.05)
    assert ticket, "the nested phase did not queue"

    def note(tag: str) -> str:
        return f"open({str(order)!r}, 'a').write({tag!r} + '\\n')"

    ordinary = _start_env(tmp_path, env, "--", PY, "-c", note("ordinary"))
    _wait_for_queue(tmp_path, 2)
    rerun = _start_env(tmp_path, env, "--rerun", "--", PY, "-c", note("rerun"),
                       "--selected", "a.step")
    _wait_for_queue(tmp_path, 3)
    release.write_text("")
    for proc in (holder, outer, ordinary, rerun):
        out, _ = proc.communicate(timeout=60)
        assert proc.returncode == 0, out
    return order.read_text().split(), ticket


def test_a_marked_nested_phase_is_not_overtaken_by_a_later_rerun(tmp_path: Path) -> None:
    """#1146: with the phase mark on (env hook), a nested exclusive phase
    keeps the rerun tier it queued in: a later rerun cannot pass it, but
    still passes an ordinary shared gate. The phase's five `--selected`
    steps are not refused as an over-long rerun, its preflight record stays
    'nested gate', and the ledger keeps kind 'exclusive-rerun' while naming
    the phase and the switch source."""
    env = {**_env(tmp_path), "GATE_PHASE_PRIORITY": "1"}
    order, ticket = _phase_scenario(tmp_path, env)
    assert order == ["phase", "rerun", "ordinary"]
    assert ticket["rerun"] is True and ticket["nested_phase"] is True
    assert str(ticket["phase_priority"]).startswith("env")
    [row] = [row for row in _ledger_rows(tmp_path) if row.get("nested_phase") is True]
    assert row["kind"] == "exclusive-rerun" and row["rerun"] is False
    assert row["preflight"] == "skipped: nested gate"
    assert str(row["phase_priority"]).startswith("env")
    history = [json.loads(line) for line in
               (tmp_path / "admission" / "history.jsonl").read_text().splitlines()]
    [hrow] = [row for row in history if row.get("nested_phase") is True]
    assert hrow["rerun"] is False and str(hrow["phase_priority"]).startswith("env")


def test_a_nested_phase_is_unmarked_by_default(tmp_path: Path) -> None:
    """Switch off is today's behaviour: the later rerun jumps the phase."""
    order, ticket = _phase_scenario(tmp_path, _env(tmp_path))
    assert order == ["rerun", "phase", "ordinary"]
    assert ticket["rerun"] is False and ticket["nested_phase"] is True
    assert ticket["phase_priority"] is None


def test_a_marked_nested_phase_from_the_host_file(tmp_path: Path) -> None:
    (tmp_path / "gate-phase-priority.toml").write_text("phase_priority = true\n")
    order, ticket = _phase_scenario(tmp_path, _env(tmp_path))
    assert order == ["phase", "rerun", "ordinary"]
    assert str(ticket["phase_priority"]).startswith("host file")
    [row] = [row for row in _ledger_rows(tmp_path) if row.get("nested_phase") is True]
    assert str(row["phase_priority"]).startswith("host file")


def test_phase_priority_switch_sources(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    gate = _gate_module()
    config = tmp_path / "gate-phase-priority.toml"
    monkeypatch.setenv("GATE_PHASE_PRIORITY_CONFIG", str(config))
    monkeypatch.delenv("GATE_PHASE_PRIORITY", raising=False)
    enabled, source = gate.phase_priority()
    assert enabled is False and "default off" in source
    config.write_text("phase_priority = true\n")
    enabled, source = gate.phase_priority()
    assert enabled is True and source.startswith("host file")
    config.write_text("phase_priority = 'yes'\n")
    enabled, source = gate.phase_priority()
    assert enabled is False and "off" in source
    monkeypatch.setenv("GATE_PHASE_PRIORITY", "0")
    enabled, source = gate.phase_priority()
    assert enabled is False and source.startswith("env")
    config.write_text("phase_priority = true\n")
    monkeypatch.setenv("GATE_PHASE_PRIORITY", "1")
    enabled, source = gate.phase_priority()
    assert enabled is True and source.startswith("env")


def test_marked_tickets_keep_the_legacy_sort_for_old_clients(tmp_path: Path) -> None:
    """An old client reads only `rerun`, class and filename order: the new
    fields must not change the order it computes, and it makes no max-steps
    or blackout judgement of another lane's ticket."""
    gate = _gate_module()
    adm = gate.Admission(tmp_path / "admission", 2)
    queue = tmp_path / "admission" / "queue"
    rows = [
        ("050-shared", "shared", False, {}),
        ("100-phase", "exclusive", True,
         {"nested_phase": True, "phase_priority": "env GATE_PHASE_PRIORITY=1"}),
        ("150-ordinary", "exclusive", False, {}),
        ("200-rerun", "exclusive", True, {}),
    ]
    for run_id, cls, rerun, extra in rows:
        (queue / f"{run_id}.json").write_text(json.dumps(
            {"id": run_id, "pid": os.getpid(), "class": cls, "queued_at": 0,
             "command": [], "rerun": rerun, **extra}))
    assert [str(data["id"]) for _, data in adm.tickets()] == [
        "100-phase", "200-rerun", "050-shared", "150-ordinary"]


def test_the_phase_mark_requires_a_live_parent(tmp_path: Path) -> None:
    """A stale parent runs/ file left behind (dead pid) plus the leaked env
    var is not a nested phase: no mark, even with the switch on."""
    env = {**_env(tmp_path), "GATE_PHASE_PRIORITY": "1"}
    holder = _start_env(tmp_path, env, "--exclusive", "--", PY, "-c",
                        "import time; time.sleep(6)")
    _wait_for_runs(tmp_path, 1)
    runs = tmp_path / "admission" / "runs"
    (runs / "stale-parent.json").write_text(json.dumps(
        {"id": "stale-parent", "pid": 99999999, "class": "shared", "queued_at": 0}))
    stale = _start_env(tmp_path, {**env, "GATE_ADMISSION_RUN_ID": "stale-parent"},
                       "--exclusive", "--", PY, "-c", "pass")
    _wait_for_queue(tmp_path, 1)
    [ticket_path] = list((tmp_path / "admission" / "queue").glob("*.json"))
    ticket = json.loads(ticket_path.read_text())
    assert ticket["rerun"] is False and ticket["nested_phase"] is False
    assert ticket["phase_priority"] is None
    out, _ = stale.communicate(timeout=30)
    assert stale.returncode == 0, out
    holder.communicate(timeout=30)


def test_a_leaked_run_id_alone_gives_no_phase_mark(tmp_path: Path) -> None:
    """GATE_ADMISSION_RUN_ID leaked into an unrelated child, with no runs/
    file behind it at all, is not a nested phase: no mark, switch on."""
    env = {**_env(tmp_path), "GATE_PHASE_PRIORITY": "1"}
    holder = _start_env(tmp_path, env, "--exclusive", "--", PY, "-c",
                        "import time; time.sleep(6)")
    _wait_for_runs(tmp_path, 1)
    leaked = _start_env(tmp_path, {**env, "GATE_ADMISSION_RUN_ID": "no-such-run"},
                        "--exclusive", "--", PY, "-c", "pass")
    _wait_for_queue(tmp_path, 1)
    [ticket_path] = list((tmp_path / "admission" / "queue").glob("*.json"))
    ticket = json.loads(ticket_path.read_text())
    assert ticket["rerun"] is False and ticket["nested_phase"] is False
    out, _ = leaked.communicate(timeout=30)
    assert leaked.returncode == 0, out
    assert "rerun tier" not in out
    holder.communicate(timeout=30)


def test_a_malformed_switch_file_is_off_and_never_blocks(tmp_path: Path) -> None:
    """A malformed host file means off plus a warning; the phase still runs."""
    (tmp_path / "gate-phase-priority.toml").write_text("phase_priority = [\n")
    env = _env(tmp_path)
    runs = tmp_path / "admission" / "runs"
    runs.mkdir(parents=True)
    (runs / "parent-live.json").write_text(json.dumps(
        {"id": "parent-live", "pid": os.getpid(), "class": "shared", "queued_at": 0}))
    result = subprocess.run(
        [PY, str(GATE), "--exclusive", "--", PY, "-c", "pass"],
        env={**env, "GATE_ADMISSION_RUN_ID": "parent-live"},
        capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert "gate: warning: phase priority off" in result.stdout
    assert "is not TOML" in result.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["nested_phase"] is True and row["phase_priority"] is None
    explained = subprocess.run([PY, str(GATE), "queue", "--explain"], env=env,
                               capture_output=True, text=True, timeout=30)
    assert explained.returncode == 0 and "phase priority off" in explained.stdout
    assert "is not TOML" in explained.stdout


def _write_ticket(root: Path, folder: str, run_id: str, data: dict[str, object]) -> None:
    folder_path = root / folder
    folder_path.mkdir(parents=True, exist_ok=True)
    (folder_path / f"{run_id}.json").write_text(json.dumps(data))


def test_queue_explain_names_runs_and_tickets_ahead(tmp_path: Path) -> None:
    """#1146: a legacy (unmarked) phase ticket's starvation is visible: the
    running run it waits for and the later rerun queued ahead of it."""
    now = time.time()
    root = tmp_path / "admission"
    _write_ticket(root, "runs", "000-run", {
        "id": "000-run", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 600, "started_at": now - 540,
        "command": [PY, "scripts/validate.py", "--all"]})
    _write_ticket(root, "queue", "100-phase", {
        "id": "100-phase", "pid": os.getpid(), "class": "exclusive",
        "queued_at": now - 3600, "rerun": False,
        "command": [PY, "common/bin/dagrun", "run", "--max-steps", "1",
                    "--selected", "cross.a,cross.b"]})
    _write_ticket(root, "queue", "200-rerun", {
        "id": "200-rerun", "pid": os.getpid(), "class": "exclusive",
        "queued_at": now - 60, "rerun": True,
        "command": [PY, "-c", "pass", "--selected", "a.step"]})
    # A ticket from before the rerun field existed.
    _write_ticket(root, "queue", "300-shared", {
        "id": "300-shared", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 30, "command": [PY, "scripts/validate.py", "--all"]})
    plain = subprocess.run([PY, str(GATE), "queue"], env=_env(tmp_path),
                           capture_output=True, text=True, timeout=30)
    assert plain.returncode == 0, plain.stdout
    positions = [plain.stdout.index(run_id) for run_id in ("200-rerun", "100-phase", "300-shared")]
    assert positions == sorted(positions), plain.stdout
    explained = subprocess.run([PY, str(GATE), "queue", "--explain"], env=_env(tmp_path),
                               capture_output=True, text=True, timeout=30)
    assert explained.returncode == 0, explained.stdout
    assert "phase priority off" in explained.stdout
    assert "running 000-run" in explained.stdout
    assert "inferred gate-exclusive phase" in explained.stdout
    assert "blocked by running 000-run" in explained.stdout
    assert "blocked by ticket 200-rerun ahead (rerun tier)" in explained.stdout
    assert "starvation: 1 rerun ticket(s) queued after this ticket are ahead of it" in explained.stdout
    assert "blocked by ticket 100-phase ahead (FIFO)" in explained.stdout


def test_queue_explain_says_admissible_when_nothing_blocks(tmp_path: Path) -> None:
    root = tmp_path / "admission"
    _write_ticket(root, "queue", "100-shared", {
        "id": "100-shared", "pid": os.getpid(), "class": "shared",
        "queued_at": time.time(), "rerun": False, "command": [PY, "-c", "pass"]})
    explained = subprocess.run([PY, str(GATE), "queue", "--explain"], env=_env(tmp_path),
                               capture_output=True, text=True, timeout=30)
    assert explained.returncode == 0, explained.stdout
    assert "admissible now" in explained.stdout


def test_an_owner_priority_ticket_jumps_reruns_and_ordinary_gates(tmp_path: Path) -> None:
    """#1180: an owner-priority ticket queued last is admitted ahead of a
    rerun and an ordinary ticket alike, without preempting the running
    gate; the ticket, history and ledger all carry the reason."""
    order = tmp_path / "order.txt"

    def note(tag: str) -> str:
        return f"open({str(order)!r}, 'a').write({tag!r} + '\\n')"

    gate = tmp_path / "release"
    running = _start(tmp_path, "--exclusive", "--", PY, "-c",
                     f"import os, time\nwhile not os.path.exists({str(gate)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    ordinary = _start(tmp_path, "--", PY, "-c", note("ordinary"))
    _wait_for_queue(tmp_path, 1)
    rerun = _start(tmp_path, "--rerun", "--", PY, "-c", note("rerun"), "--selected", "a.step")
    _wait_for_queue(tmp_path, 2)
    env = {**_env(tmp_path), "GATE_PRIORITY": "owner",
           "GATE_PRIORITY_REASON": "#286 owner UI fast-track"}
    owner = _start_env(tmp_path, env, "--", PY, "-c", note("owner"))
    _wait_for_queue(tmp_path, 3)
    [ticket] = [json.loads(path.read_text())
                for path in (tmp_path / "admission" / "queue").glob("*.json")
                if json.loads(path.read_text()).get("priority") == "owner"]
    assert ticket["priority_reason"] == "#286 owner UI fast-track"
    assert ticket["rerun"] is False and ticket["class"] == "shared"
    gate.write_text("")
    for proc in (running, ordinary, rerun, owner):
        out, _ = proc.communicate(timeout=60)
        assert proc.returncode == 0, out
    assert order.read_text().split() == ["owner", "rerun", "ordinary"]
    [row] = [row for row in _ledger_rows(tmp_path) if row.get("priority") == "owner"]
    assert row["priority_reason"] == "#286 owner UI fast-track"
    history = [json.loads(line)
               for line in (tmp_path / "admission" / "history.jsonl").read_text().splitlines()]
    [hrow] = [row for row in history if row.get("priority") == "owner"]
    assert hrow["priority_reason"] == "#286 owner UI fast-track"


def test_owner_tickets_keep_arrival_order_and_a_normal_waiter_cannot_pass_them(
    tmp_path: Path,
) -> None:
    """FIFO within the owner tier: with one free slot the earlier owner
    ticket wins, and a normal shared waiter queued before both still
    waits behind them (no poll race past a queued owner ticket)."""
    order = tmp_path / "order.txt"

    def note(tag: str) -> str:
        return f"open({str(order)!r}, 'a').write({tag!r} + '\\n')"

    gate = tmp_path / "release"
    running = _start(tmp_path, "--exclusive", "--", PY, "-c",
                     f"import os, time\nwhile not os.path.exists({str(gate)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    ordinary = _start(tmp_path, "--slots", "1", "--", PY, "-c", note("ordinary"))
    _wait_for_queue(tmp_path, 1)
    first = _start(tmp_path, "--slots", "1", "--priority", "owner",
                   "--priority-reason", "#286 first", "--",
                   PY, "-c", note("owner1") + "; import time; time.sleep(2)")
    _wait_for_queue(tmp_path, 2)
    second = _start(tmp_path, "--slots", "1", "--priority", "owner",
                    "--priority-reason", "#286 second", "--", PY, "-c", note("owner2"))
    _wait_for_queue(tmp_path, 3)
    gate.write_text("")
    for proc in (running, ordinary, first, second):
        out, _ = proc.communicate(timeout=60)
        assert proc.returncode == 0, out
    assert order.read_text().split() == ["owner1", "owner2", "ordinary"]


def test_shared_tickets_are_granted_in_queue_order_when_slots_free(tmp_path: Path) -> None:
    """#1180 anomaly regression: two shared waiters behind a barrier must
    be granted in queue order, not in 1s-poll race order (2026-11-09
    8:54 PM ET: a shared ticket queued hours later won the race)."""
    order = tmp_path / "order.txt"

    def note(tag: str) -> str:
        return f"open({str(order)!r}, 'a').write({tag!r} + '\\n')"

    gate = tmp_path / "release"
    running = _start(tmp_path, "--exclusive", "--", PY, "-c",
                     f"import os, time\nwhile not os.path.exists({str(gate)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    first = _start(tmp_path, "--slots", "1", "--",
                   PY, "-c", note("first") + "; import time; time.sleep(2)")
    _wait_for_queue(tmp_path, 1)
    second = _start(tmp_path, "--slots", "1", "--", PY, "-c", note("second"))
    _wait_for_queue(tmp_path, 2)
    gate.write_text("")
    for proc in (running, first, second):
        out, _ = proc.communicate(timeout=60)
        assert proc.returncode == 0, out
    assert order.read_text().split() == ["first", "second"]


def test_owner_priority_requires_a_reason_and_a_known_value(tmp_path: Path) -> None:
    no_reason = subprocess.run([PY, str(GATE), "--priority", "owner", "--", PY, "-c", "pass"],
                               env=_env(tmp_path), capture_output=True, text=True, timeout=30)
    assert no_reason.returncode == 2 and "reason" in no_reason.stdout
    bad_env = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass"],
                             env={**_env(tmp_path), "GATE_PRIORITY": "urgent"},
                             capture_output=True, text=True, timeout=30)
    assert bad_env.returncode == 2 and "GATE_PRIORITY" in bad_env.stdout
    child = ("import os; print('priority=' + os.environ.get('GATE_PRIORITY', '<unset>')); "
             "print('reason=' + os.environ.get('GATE_PRIORITY_REASON', '<unset>'))")
    stripped = subprocess.run(
        [PY, str(GATE), "--priority", "owner", "--priority-reason", "#286", "--",
         PY, "-c", child],
        env={**_env(tmp_path), "GATE_PRIORITY": "owner", "GATE_PRIORITY_REASON": "#286"},
        capture_output=True, text=True, timeout=30)
    assert stripped.returncode == 0, stripped.stdout
    assert "priority=<unset>" in stripped.stdout.splitlines()
    assert "reason=<unset>" in stripped.stdout.splitlines()
    help_text = subprocess.run([PY, str(GATE), "--help"], env=_env(tmp_path),
                               capture_output=True, text=True, timeout=30)
    assert "--priority" in help_text.stdout and "GATE_PRIORITY" in help_text.stdout


def test_legacy_clients_see_an_owner_ticket_as_an_ordinary_one(tmp_path: Path) -> None:
    """Mixed versions: a ticket written before the priority fields (and an
    owner ticket read by such a client) changes nothing for the legacy
    sort (`rerun`, then filename), while the new sort puts owner first."""
    gate = _gate_module()
    adm = gate.Admission(tmp_path / "admission", 2)
    queue = tmp_path / "admission" / "queue"
    rows = [
        ("050-ordinary", "shared", False, {}),
        ("100-owner", "shared", False,
         {"priority": "owner", "priority_reason": "#286"}),
        ("150-legacy", "shared", None, {}),  # no rerun field at all
        ("200-rerun", "exclusive", True, {}),
    ]
    for run_id, cls, rerun, extra in rows:
        data: dict[str, object] = {"id": run_id, "pid": os.getpid(), "class": cls,
                                   "queued_at": 0, "command": [], **extra}
        if rerun is not None:
            data["rerun"] = rerun
        (queue / f"{run_id}.json").write_text(json.dumps(data))
    tickets = adm.tickets()
    assert [str(data["id"]) for _, data in tickets] == [
        "100-owner", "200-rerun", "050-ordinary", "150-legacy"]
    # The deployed legacy algorithm on the same files: filename order,
    # stable by the rerun field alone.
    legacy = sorted(tickets, key=lambda item: item[0].name)
    legacy.sort(key=lambda item: 0 if item[1].get("rerun") else 1)
    assert [str(data["id"]) for _, data in legacy] == [
        "200-rerun", "050-ordinary", "100-owner", "150-legacy"]


DISABLED_PHASE_COMMAND = [
    "dagrun", "run", "--max-steps", "1", "--selected",
    "cross.agentctl.differential-0,cross.herdr-run.differential",
]


def _phase_ticket(root: Path, run_id: str, command: list[str], **extra: object) -> None:
    _write_ticket(root, "queue", run_id, {
        "id": run_id, "pid": os.getpid(), "class": "exclusive",
        "queued_at": 0, "command": command, "rerun": True,
        "nested_phase": True, "phase_priority": "env GATE_PHASE_PRIORITY=1",
        **extra})


def test_stale_disabled_cross_phases_are_reaped_not_run(tmp_path: Path) -> None:
    """Owner reply 346 / #1249: a queued, unstarted exclusive phase over
    only the five disabled cross differentials is dropped by reaping, so
    it never runs and never stands ahead of an owner ticket. A phase over
    other steps, an explicit --rerun, and a marked --cross-differentials
    opt-in phase all survive."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    _phase_ticket(root, "100-stale", DISABLED_PHASE_COMMAND)
    _phase_ticket(root, "200-other", ["dagrun", "--selected", "cross.tick-hub.differential"])
    _phase_ticket(root, "300-optin", DISABLED_PHASE_COMMAND,
                  cross_differentials_opt_in=True)
    _write_ticket(root, "queue", "400-rerun", {
        "id": "400-rerun", "pid": os.getpid(), "class": "exclusive",
        "queued_at": 0, "command": DISABLED_PHASE_COMMAND, "rerun": True,
        "nested_phase": False})
    adm._reap()
    remaining = sorted(path.name for path in (root / "queue").glob("*.json"))
    assert remaining == ["200-other.json", "300-optin.json", "400-rerun.json"]
    history = [json.loads(line) for line in (root / "history.jsonl").read_text().splitlines()]
    assert any(row.get("kind") == "stale-disabled-phase" and row.get("id") == "100-stale"
               for row in history)


def test_an_owner_ticket_outranks_an_unstarted_marked_phase(tmp_path: Path) -> None:
    """Owner tier (owner reply 344) beats a phase-priority-marked exclusive
    phase that has not started, even when the phase queued first."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    _phase_ticket(root, "100-phase", ["dagrun", "--selected", "cross.tick-hub.differential"])
    _write_ticket(root, "queue", "200-owner", {
        "id": "200-owner", "pid": os.getpid(), "class": "shared",
        "queued_at": 0, "command": [], "rerun": False,
        "priority": "owner", "priority_reason": "owner reply 344"})
    tickets = adm.tickets()
    assert [str(data["id"]) for _, data in tickets] == ["200-owner", "100-phase"]
    assert adm.grant_blockers("200-owner", "shared", tickets, []) == []
    blockers = adm.grant_blockers("100-phase", "exclusive", tickets, [])
    assert [str(data["id"]) for _, data, _ in blockers] == ["200-owner"]


def test_a_fresh_disabled_phase_is_not_queued_without_opt_in(tmp_path: Path) -> None:
    """A nested gate over only disabled differentials, without the
    --cross-differentials marker validate.py sets, exits 0 without
    queueing or running its command."""
    runs = tmp_path / "admission" / "runs"
    runs.mkdir(parents=True)
    (runs / "parent-live.json").write_text(json.dumps(
        {"id": "parent-live", "pid": os.getpid(), "class": "shared", "queued_at": 0}))
    marker = tmp_path / "ran.txt"
    result = subprocess.run(
        [PY, str(GATE), "--exclusive", "--", PY, "-c",
         f"open({str(marker)!r}, 'w').write('ran')",
         "--selected", "cross.agentctl.differential-1"],
        env={**_env(tmp_path), "GATE_ADMISSION_RUN_ID": "parent-live"},
        capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert "disabled" in result.stdout
    assert not marker.exists()
    assert not list((tmp_path / "admission" / "queue").glob("*.json"))


def test_concurrent_admission_mixed_versions_never_exceeds_the_cap(tmp_path: Path) -> None:
    """Mixed versions: one Admission ordering by the new tiers and one by
    the legacy rerun-only sort grant against the same state dir; the flock
    around check-and-write means runs/ never passes the cap, and exactly
    the cap's worth of grants succeed."""
    gate = _gate_module()
    root = tmp_path / "admission"
    # One Admission per thread below: real waiters are separate
    # processes, each with its own lock fd; threads sharing one fd would
    # share its flock. This first one just creates the state dirs.
    gate.Admission(root, 2)

    def legacy_tickets() -> list[tuple[Path, dict[str, object]]]:
        out = []
        for path in sorted((root / "queue").glob("*.json")):
            data = gate.Admission._read(path)
            if data is not None:
                out.append((path, data))
        out.sort(key=lambda item: 0 if item[1].get("rerun") else 1)
        return out

    def legacy_blockers_for(client: object):  # type: ignore[no-untyped-def]
        def legacy_blockers(run_id: str, cls: str,
                            tickets: list[tuple[Path, dict[str, object]]],
                            runs: list[dict[str, object]]) -> list[tuple[str, dict[str, object], str]]:
            # The deployed pre-#1180 rules, verbatim in effect: shared
            # waiters ignore shared tickets ahead and know no priority.
            ids = [str(data["id"]) for _, data in tickets]
            if run_id not in ids:
                return []
            ahead = tickets[: ids.index(run_id)]
            if cls == "exclusive":
                return ([("ticket", data, "ahead") for _, data in ahead]
                        + [("run", run, "running") for run in runs])
            blockers: list[tuple[str, dict[str, object], str]] = [
                ("ticket", data, "ahead") for _, data in ahead if data.get("class") == "exclusive"]
            blockers += [("run", run, "running") for run in runs if run.get("class") == "exclusive"]
            if not blockers and len(runs) >= client.effective_slots():  # type: ignore[attr-defined]
                blockers += [("run", run, "slots-full") for run in runs]
            return blockers

        return legacy_blockers

    def old_client() -> object:
        client = gate.Admission(root, 2)
        client.tickets = legacy_tickets
        client.grant_blockers = legacy_blockers_for(client)
        return client
    for index in range(6):
        extra: dict[str, object] = (
            {"priority": "owner", "priority_reason": "#286"} if index == 5 else {})
        _write_ticket(root, "queue", f"{index:03d}-t{index}", {
            "id": f"{index:03d}-t{index}", "pid": os.getpid(), "class": "shared",
            "queued_at": index, "command": [], "rerun": False, **extra})
    import threading
    granted: list[str] = []
    lock = threading.Lock()

    def attempt(client: object, run_id: str) -> None:
        if client.try_grant(run_id, "shared"):  # type: ignore[attr-defined]
            with lock:
                granted.append(run_id)

    clients = [gate.Admission(root, 2) if i % 2 == 0 else old_client() for i in range(6)]
    threads = [threading.Thread(target=attempt, args=(client, f"{i:03d}-t{i}"))
               for i, client in enumerate(clients)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
    assert len(granted) == 2
    assert len(list((root / "runs").glob("*.json"))) == 2


def test_status_and_queue_name_the_owner_priority_and_reason(tmp_path: Path) -> None:
    now = time.time()
    root = tmp_path / "admission"
    _write_ticket(root, "queue", "100-ordinary", {
        "id": "100-ordinary", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 600, "rerun": False, "command": [PY, "-c", "pass"]})
    _write_ticket(root, "queue", "200-owner", {
        "id": "200-owner", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 60, "rerun": False,
        "priority": "owner", "priority_reason": "#286 owner UI fast-track",
        "command": [PY, "-c", "pass"]})
    status = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert status.returncode == 0, status.stdout
    assert "owner" in status.stdout and "#286 owner UI fast-track" in status.stdout
    explained = subprocess.run([PY, str(GATE), "queue", "--explain"], env=_env(tmp_path),
                               capture_output=True, text=True, timeout=30)
    assert explained.returncode == 0, explained.stdout
    assert explained.stdout.index("200-owner") < explained.stdout.index("100-ordinary")
    assert "owner priority (#286 owner UI fast-track)" in explained.stdout
    assert "blocked by ticket 200-owner ahead (owner tier)" in explained.stdout


FAILING_PREFLIGHT = (
    "echo '[x.check] ✗ FAIL   content check'; "
    "echo '[x.check] E  CheckError: public docstring model.py:1 is not standalone'; "
    "echo '[y.check] ✓ PASS   other check'; exit 1"
)


def _ledger_rows(tmp_path: Path) -> list[dict[str, object]]:
    return [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]


def test_a_failing_preflight_refuses_to_queue_and_shows_the_failure(tmp_path: Path) -> None:
    """A deterministic content failure is reported before the run takes a
    ticket: the command never runs, nothing is queued, and the ledger records
    the refusal apart from gates."""
    ran = tmp_path / "ran"
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": FAILING_PREFLIGHT}
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", f"open({str(ran)!r}, 'w')"],
                          env=env, capture_output=True, text=True, timeout=30)
    assert done.returncode == 65, done.stdout
    assert "preflight FAILED" in done.stdout and "not queued" in done.stdout
    assert "[x.check] E  CheckError: public docstring model.py:1" in done.stdout
    assert "[y.check]" not in done.stdout, "only the failing steps' lines are shown"
    assert not ran.exists()
    assert not list((tmp_path / "admission" / "queue").glob("*.json"))
    assert not list((tmp_path / "admission" / "runs").glob("*.json"))
    [row] = _ledger_rows(tmp_path)
    assert row["kind"] == "preflight-refused" and row["preflight"] == "failed"
    assert row["failed_steps"] == ["x.check"] and row["exit_code"] == 65
    stats = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True)
    assert "0 first-run gate(s)" in stats.stdout, stats.stdout
    assert "preflight refused 1 run(s) before they queued" in stats.stdout


def test_a_passing_preflight_prints_one_line_and_is_recorded(tmp_path: Path) -> None:
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "print('validate: OK')"],
                          env=_env(tmp_path), capture_output=True, text=True, timeout=30)
    assert done.returncode == 0, done.stdout
    [line] = [line for line in done.stdout.splitlines() if line.startswith("gate: preflight")]
    assert line.startswith("gate: preflight passed in "), done.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["kind"] == "gate" and row["preflight"] == "passed"


def test_skip_preflight_queues_anyway_and_is_recorded(tmp_path: Path) -> None:
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": FAILING_PREFLIGHT}
    done = subprocess.run([PY, str(GATE), "--skip-preflight", "--", PY, "-c", "pass"],
                          env=env, capture_output=True, text=True, timeout=30)
    assert done.returncode == 0, done.stdout
    assert "gate: preflight" not in done.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["preflight"] == "skipped: --skip-preflight"
    stats = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True)
    assert "1 run(s) passed --skip-preflight" in stats.stdout, stats.stdout


def test_a_rerun_and_a_nested_gate_skip_the_preflight(tmp_path: Path) -> None:
    """Both run on a tree that already passed the preflight."""
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": FAILING_PREFLIGHT}
    rerun = subprocess.run([PY, str(GATE), "--rerun", "--", PY, "-c", "pass", "--selected", "a.step"],
                           env=env, capture_output=True, text=True, timeout=30)
    assert rerun.returncode == 0, rerun.stdout
    nested_script = (
        "import subprocess, sys\n"
        f"done = subprocess.run([sys.executable, {str(GATE)!r}, '--exclusive', '--', "
        "sys.executable, '-c', 'pass'])\n"
        "sys.exit(done.returncode)\n"
    )
    outer = subprocess.run([PY, str(GATE), "--skip-preflight", "--", PY, "-c", nested_script],
                           env=env, capture_output=True, text=True, timeout=60)
    assert outer.returncode == 0, outer.stdout
    rows = _ledger_rows(tmp_path)
    assert [row["preflight"] for row in rows] == [
        "skipped: rerun", "skipped: nested gate", "skipped: --skip-preflight"]


def test_the_preflight_runs_named_validation_steps() -> None:
    """The default preflight runs real steps of the validation graph, so it can
    never drift from what the gate itself checks."""
    gate = _gate_module()
    env = {key: value for key, value in os.environ.items()
           if key not in ("GATE_PREFLIGHT_COMMAND", *_modelled_env_keys())}
    with pytest.MonkeyPatch.context() as patch:
        patch.delenv("GATE_PREFLIGHT_COMMAND", raising=False)
        command = gate.preflight_command()
    assert command[command.index("--selected") + 1] == ",".join(gate.PREFLIGHT_STEPS)
    root = GATE.parents[1]
    # --all: check against the whole graph, not this checkout's diff-selected plan.
    listed = subprocess.run([PY, str(root / "scripts" / "validate.py"), "--all", "--list"], cwd=root, env=env,
                            capture_output=True, text=True, timeout=120)
    assert listed.returncode == 0, listed.stdout + listed.stderr
    steps = {line.split()[1] for line in listed.stdout.splitlines() if line.strip().startswith("STEP ")}
    assert set(gate.PREFLIGHT_STEPS) <= steps, sorted(set(gate.PREFLIGHT_STEPS) - steps)
    # #2308: the conditional steps are real graph steps too, with fix hints.
    conditional = set(gate.preflight_touched_steps(None))
    assert conditional == {gate.PREFLIGHT_ISSUE_STEP, *gate.PREFLIGHT_FMT_STEPS.values()}
    assert conditional <= steps, sorted(conditional - steps)
    assert conditional <= set(gate.PREFLIGHT_FIX_HINTS)


def test_preflight_touched_steps_follow_the_changed_paths() -> None:
    """#2308: the issue reader for `.minibeads/`, each workspace's rustfmt
    check for its Rust sources and manifests, both for a root rustfmt config,
    nothing extra for anything else."""
    gate = _gate_module()
    issue, rs_fmt, vt_fmt = (gate.PREFLIGHT_ISSUE_STEP, gate.PREFLIGHT_FMT_STEPS["rs"],
                             gate.PREFLIGHT_FMT_STEPS["vibe-talk"])
    touched = gate.preflight_touched_steps
    assert touched([]) == []
    assert touched(["README.md", "scripts/gate.py", "vibe-talk/web/voice.js", "rs/README.md"]) == []
    assert touched([".minibeads/issues/agent-utils-1.md"]) == [issue]
    assert touched(["rs/agentctl/src/main.rs"]) == [rs_fmt]
    assert touched(["rs/agentctl/Cargo.toml"]) == [rs_fmt]
    assert touched(["vibe-talk/src/server.rs"]) == [vt_fmt]
    assert touched(["rustfmt.toml"]) == [rs_fmt, vt_fmt]
    assert touched(["rs/x.rs", ".minibeads/issues/a.md", "vibe-talk/build.rs"]) == [issue, rs_fmt, vt_fmt]
    # Unknown change: everything, never nothing.
    assert touched(None) == [issue, rs_fmt, vt_fmt]


def _git(root: Path, *argv: str) -> str:
    done = subprocess.run(["git", "-C", str(root), "-c", "commit.gpgsign=false", *argv],
                          capture_output=True, text=True,
                          env={**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
                               "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"})
    assert done.returncode == 0, done.stderr
    return done.stdout


def test_preflight_selection_reads_committed_uncommitted_and_untracked_work(tmp_path: Path) -> None:
    """#2308: the touched set is the one `validate.py --base` selects from:
    commits since the merge base, uncommitted edits and untracked files; the
    command's --base wins; no merge base means every conditional step, said."""
    gate = _gate_module()
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _write(root / "README.md", "x\n")
    _write(root / "rs" / "a.rs", "fn a() {}\n")
    _write(root / "vibe-talk" / "src" / "b.rs", "fn b() {}\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "base")
    _git(root, "branch", "upstream")
    base = gate._command_base(["python3", "scripts/validate.py", "--base", "upstream", "--keep-going"])

    steps, note = gate.preflight_selection(base, root=root)
    assert steps == list(gate.PREFLIGHT_STEPS) and note is None

    _write(root / "README.md", "y\n")
    _git(root, "commit", "-qam", "docs")
    assert gate.preflight_selection(base, root=root) == (list(gate.PREFLIGHT_STEPS), None)

    _write(root / "rs" / "a.rs", "fn a()   {}\n")
    _git(root, "commit", "-qam", "committed rust change")
    steps, _ = gate.preflight_selection(base, root=root)
    assert steps == [*gate.PREFLIGHT_STEPS, gate.PREFLIGHT_FMT_STEPS["rs"]]

    _write(root / "vibe-talk" / "src" / "b.rs", "fn b()   {}\n")  # uncommitted
    _write(root / ".minibeads" / "issues" / "agent-utils-9.md", "# Bogus\n")  # untracked
    steps, note = gate.preflight_selection(base, root=root)
    assert steps == [*gate.PREFLIGHT_STEPS, gate.PREFLIGHT_ISSUE_STEP,
                     gate.PREFLIGHT_FMT_STEPS["rs"], gate.PREFLIGHT_FMT_STEPS["vibe-talk"]]
    assert note is None

    # Against HEAD itself only the uncommitted and untracked work counts.
    steps, _ = gate.preflight_selection("HEAD", root=root)
    assert steps == [*gate.PREFLIGHT_STEPS, gate.PREFLIGHT_ISSUE_STEP, gate.PREFLIGHT_FMT_STEPS["vibe-talk"]]

    # No --base: the default base, which this repository does not have.
    steps, note = gate.preflight_selection(None, root=root)
    assert steps == [*gate.PREFLIGHT_STEPS, *gate.preflight_touched_steps(None)]
    assert note is not None and gate.PREFLIGHT_DEFAULT_BASE in note and "unknown" in note


def test_the_command_base_is_parsed_in_both_spellings() -> None:
    """One parse, the way validate.py's argparse reads it: `--base REF` and
    `--base=REF`, the last one winning, and a base with no value refused
    rather than read as the default by one reader and dropped by another."""
    gate = _gate_module()
    assert gate._command_base(["validate.py", "--all"]) is None
    assert gate._command_base(["validate.py", "--base", "origin/main"]) == "origin/main"
    assert gate._command_base(["validate.py", "--base=origin/main"]) == "origin/main"
    assert gate._command_base(["--base", "old", "--base=new"]) == "new"
    assert gate._command_base(["--base=old", "--base", "new"]) == "new"
    assert gate._command_base(["--base", "HEAD~2"]) == "HEAD~2"
    for command in (["--base"], ["--base="], ["--base", ""], ["--base", "--all"]):
        with pytest.raises(ValueError, match="--base"):
            gate._command_base(command)


def test_a_commit_or_range_records_its_own_base(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3242: a gated range used to record origin/main, because only
    --base counted as explicit. The refresh beside the tree has to keep
    the change's base too, and an unresolvable change keeps its name."""
    gate = _gate_module()
    root = tmp_path / "repo"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _git(root, "commit", "-q", "--allow-empty", "-m", "root")
    c0 = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "branch", "feature")
    _git(root, "commit", "-q", "--allow-empty", "-m", "main move")
    c1 = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "checkout", "-q", "feature")
    _git(root, "commit", "-q", "--allow-empty", "-m", "feature one")
    c2 = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "commit", "-q", "--allow-empty", "-m", "feature two")
    c3 = _git(root, "rev-parse", "HEAD").strip()
    script = str(gate._repo_root() / "scripts" / "validate.py")
    monkeypatch.chdir(root)
    for args, want in (
            (["commit", c3], c2), (["commit", c0], c0),
            (["range", f"{c1}..{c3}"], c1), (["range", f"{c1}...{c3}"], c0)):
        command = [PY, script, *args, "--keep-going"]
        facts = gate._validate_facts(command, None)
        assert facts["effective_base"] == want, (args, facts)
        assert facts["effective_base_ref_sha"] == want
        refreshed = gate._measure_effective_base(facts, root, None, c3, command)
        assert refreshed["effective_base"] == want
        assert refreshed["effective_base_ref_sha"] == want
    for args in (["commit", "no-such-ref"], ["range", "main..no-such-ref"],
                 ["range", "main"], ["range", "a..b..c"]):
        facts = gate._validate_facts([PY, script, *args], None)
        assert facts["effective_base"] == " ".join(args), facts
        assert facts["effective_base_ref_sha"] is None
    # An explicit --base and the plain default keep their old meanings.
    assert gate._effective_base([PY, script, "--base", "main"], "main", root) == ("main", c1)
    assert gate._change_base([PY, script, "adv", "commit", c3], root) is None


def test_a_json_plan_runs_straight_through_the_gate(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    """#3242: --json is a plan. It needs no local pass, queue or evidence
    directory, and gate chatter mustn't land in its JSON."""
    gate = _gate_module()
    script = str(gate._repo_root() / "scripts" / "validate.py")
    command = [PY, script, "commit", "HEAD", "--json"]
    assert not gate._is_full_gate(command)
    assert gate._validate_facts(command, None) == {}
    assert gate._evidence_dir_for(command, "r1") == (command, None, {})
    calls: list[list[str]] = []

    def fake_run(cmd: list[str], **_kw: object) -> subprocess.CompletedProcess[str]:
        calls.append(list(cmd))
        print(json.dumps({"mode": "commit"}))
        return subprocess.CompletedProcess(cmd, 0)

    monkeypatch.setattr(gate.subprocess, "run", fake_run)
    assert gate.run_admitted(argparse.Namespace(), command) == 0
    assert calls == [command]
    assert json.loads(capsys.readouterr().out) == {"mode": "commit"}
    # A fake validate.py of the same name is an ordinary gated command.
    fake = tmp_path / "validate.py"
    fake.write_text("", encoding="utf-8")
    assert not gate._is_json_plan([PY, str(fake), "--json"])
    # The drop-in spelling reaches validate.py in the same order.
    seen: list[list[str]] = []
    def capture(_args: object, cmd: list[str]) -> int:
        seen.append(list(cmd))
        return 0

    monkeypatch.setattr(gate, "run_admitted", capture)
    assert gate.main(["commit", "HEAD", "--json"]) == 0
    assert seen[0][1] == script and seen[0][2:] == ["commit", "HEAD", "--json"]


def test_the_preflight_judges_the_commands_base_not_the_ambient_one(tmp_path: Path) -> None:
    """#86 scrub-client-names, #2308: the name checkers in the preflight read
    $VALIDATE_BASE, which validate.py sets for its own children but nobody
    set for the preflight, so a stale or poisoned ambient value judged a
    different commit range than the gate the lane asked for. The command's
    base reaches the preflight and the ledger alike; no base clears it."""
    root, env = _gated_repo(tmp_path)
    _git(root, "branch", "upstream")
    _git(root, "commit", "-q", "--allow-empty", "-m", "lane work")
    seen = tmp_path / "preflight-base"
    env = {**env, "VALIDATE_BASE": "poisoned-ambient-base",
           "GATE_PREFLIGHT_COMMAND": f'printf %s "${{VALIDATE_BASE-unset}}" > {seen}'}
    done = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", "print('validate: OK')", "--base=upstream"],
        cwd=root, env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stdout
    assert seen.read_text() == "upstream"
    [row] = _ledger_rows(tmp_path)
    assert row["base"] == "upstream"
    assert row["base_ref_sha"] == _git(root, "rev-parse", "upstream").strip()
    assert row["merge_base_sha"] == row["base_ref_sha"]

    # No base in the command: the checkers choose their own candidate, so
    # the ambient value must not leak in and pose as the lane's choice.
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "print('validate: OK')"],
                          cwd=root, env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stdout
    assert seen.read_text() == "unset"
    assert _ledger_rows(tmp_path)[-1]["base"] is None

    # A base with no value refuses before the preflight, never queues.
    seen.write_text("sentinel")
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass", "--base="],
                          cwd=root, env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 2 and "--base" in done.stdout, done.stdout
    assert seen.read_text() == "sentinel"


def test_a_preflight_refusal_on_issue_parse_or_rustfmt_names_the_fix(tmp_path: Path) -> None:
    """#2308: a failing issue reader or rustfmt step refuses the run before
    it queues, like any preflight step, and the refusal says what to run."""
    issue_fail = (
        "echo '[repository.hygiene.issue-parse] ✗ FAIL   refuse an issue file'; "
        "echo '[repository.hygiene.issue-parse] E  .minibeads/issues/agent-utils-9.md: unknown section'; "
        "echo '[repository.format.rust] ✗ FAIL   rustfmt checks the workspace'; "
        "echo '[repository.format.rust] E  Diff in rs/a.rs at line 1'; "
        "echo '[repository.hygiene.client-names] ✓ PASS   names'; exit 1"
    )
    ran = tmp_path / "ran"
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": issue_fail}
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", f"open({str(ran)!r}, 'w')"],
                          env=env, capture_output=True, text=True, timeout=30)
    assert done.returncode == 65, done.stdout
    assert "not queued" in done.stdout
    assert ".minibeads/issues/agent-utils-9.md: unknown section" in done.stdout
    assert "Diff in rs/a.rs at line 1" in done.stdout
    assert "gate: preflight: repository.hygiene.issue-parse: an issue file the pinned mb cannot parse" in done.stdout
    assert "python3 scripts/check_issue_parse.py" in done.stdout
    assert "gate: preflight: repository.format.rust: rustfmt drift in rs/" in done.stdout
    assert "vibe-talk.check.fmt" not in done.stdout, "a step that did not fail gets no hint"
    assert not ran.exists()
    assert not list((tmp_path / "admission" / "runs").glob("*.json"))
    [row] = _ledger_rows(tmp_path)
    assert row["kind"] == "preflight-refused"
    assert row["failed_steps"] == ["repository.format.rust", "repository.hygiene.issue-parse"]


def _gated_repo(tmp_path: Path) -> tuple[Path, dict[str, str]]:
    """A one-commit checkout to run gates in, and their environment (#2311)."""
    root = tmp_path / "gated"
    root.mkdir()
    _git(root, "init", "-q", "-b", "main")
    _write(root / "a.txt", "a\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "base")
    env = {**_env(tmp_path), "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"}
    return root, env


def _gate_in(root: Path, env: dict[str, str], script: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([PY, str(GATE), "--", PY, "-c", script], cwd=root, env=env,
                          capture_output=True, text=True, timeout=60)


def test_a_head_moved_mid_run_records_the_run_invalid(tmp_path: Path) -> None:
    """#2311: a commit made while the command runs leaves a row that names
    the head the run started on, says invalid, and records both heads; the
    command's exit 0 becomes MIDRUN_CHANGE_EXIT and the last line says so."""
    root, env = _gated_repo(tmp_path)
    start = _git(root, "rev-parse", "HEAD").strip()
    done = _gate_in(root, env, (
        "import subprocess\n"
        "subprocess.run(['git', '-c', 'commit.gpgsign=false', 'commit', '-q', '--allow-empty',"
        " '-m', 'mid-run'], check=True)\n"
        "print('[a.step] ✓ PASS x'); print('validate: OK')\n"))
    end = _git(root, "rev-parse", "HEAD").strip()
    assert start != end
    assert done.returncode == 66, done.stdout
    last = done.stdout.strip().splitlines()[-1]
    assert last.startswith("gate: INVALID: HEAD moved"), done.stdout
    assert start[:12] in last and end[:12] in last
    [row] = _ledger_rows(tmp_path)
    assert row["verdict"] == "invalid" and row["exit_code"] == 66
    assert row["head_sha"] == start == row["head_sha_at_start"]
    assert row["head_sha_at_end"] == end == row["head_at_finish"]
    assert "HEAD moved" in str(row["invalid_reason"])


def test_an_edit_mid_run_records_the_run_invalid_and_keeps_a_failing_exit(tmp_path: Path) -> None:
    """#2311: an uncommitted edit or a new untracked file changes the tree the
    run tested; a command that failed keeps its own exit status."""
    root, env = _gated_repo(tmp_path)
    head = _git(root, "rev-parse", "HEAD").strip()
    edit = _gate_in(root, env, "open('a.txt', 'w').write('edited\\n'); print('validate: OK')")
    assert edit.returncode == 66, edit.stdout
    added = _gate_in(root, env, (
        "open('new.txt', 'w').write('new\\n')\n"
        "print('[b.step] ✗ FAIL y'); print('validate: FAILED'); raise SystemExit(3)\n"))
    assert added.returncode == 3, added.stdout
    assert "gate: INVALID: working tree changed" in added.stdout.strip().splitlines()[-1]
    rows = _ledger_rows(tmp_path)
    assert [row["verdict"] for row in rows] == ["invalid", "invalid"]
    for row in rows:
        assert row["head_sha"] == head == row["head_sha_at_start"] == row["head_sha_at_end"]
        assert row["tree_at_start"] and row["tree_at_end"]
        assert row["tree_at_start"] != row["tree_at_end"]
        assert "working tree changed" in str(row["invalid_reason"])
    assert rows[1]["failed_steps"] == ["b.step"] and rows[1]["exit_code"] == 3
    stats = subprocess.run([PY, str(GATE), "stats"], cwd=root, env=env, capture_output=True, text=True)
    assert "2 run(s) invalid" in stats.stdout, stats.stdout
    assert "0 first-run gate(s)" in stats.stdout, stats.stdout


def test_an_unchanged_run_records_its_start_head_and_tree(tmp_path: Path) -> None:
    """#2311: an honest run keeps its verdict and records what it tested;
    output the command leaves in ignored paths changes nothing."""
    root, env = _gated_repo(tmp_path)
    _write(root / ".gitignore", "target/\n")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "ignore target")
    head = _git(root, "rev-parse", "HEAD").strip()
    done = _gate_in(root, env, (
        "import os; os.makedirs('target', exist_ok=True); open('target/out', 'w').write('x')\n"
        "print('[a.step] ✓ PASS x'); print('validate: OK')\n"))
    assert done.returncode == 0, done.stdout
    assert "INVALID" not in done.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["verdict"] == "pass" and row["invalid_reason"] is None
    assert row["head_sha"] == head == row["head_sha_at_start"] == row["head_sha_at_end"]
    assert row["tree_at_start"] == row["tree_at_end"] == _git(root, "rev-parse", "HEAD^{tree}").strip()


def test_midrun_change_treats_an_unreadable_side_as_unknown() -> None:
    gate = _gate_module()
    assert gate.midrun_change(("a" * 40, "t1"), ("a" * 40, "t1")) is None
    assert gate.midrun_change((None, None), ("b" * 40, "t2")) is None
    assert gate.midrun_change(("a" * 40, None), ("a" * 40, "t2")) is None
    both = gate.midrun_change(("a" * 40, "t1" * 6), ("b" * 40, "t2" * 6))
    assert both is not None and "HEAD moved" in both and "working tree changed" in both


def _gate_in_process(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, root: Path,
        preflight: str) -> tuple[ModuleType, argparse.Namespace]:
    """gate.py in-process with `_repo_root` at `root` and a hermetic
    environment, because the preflight measures gate.py's own checkout
    rather than the caller's cwd and a subprocess couldn't be pointed at
    the test repository. Returns the module and ready-made arguments."""
    gate = _gate_module()
    for name, value in _env(tmp_path).items():
        monkeypatch.setenv(name, value)
    # `_env` only names what to set, so the modelled variables it
    # leaves out need deleting here or the lane's own values stand.
    for name in ("GATE_ADMISSION_RUN_ID", "GATE_PRIORITY", "GATE_PRIORITY_REASON",
                 "GATE_PHASE_PRIORITY", "GATE_HOLD_NOW", *_modelled_env_keys()):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("GATE_PREFLIGHT_COMMAND", preflight)
    monkeypatch.setattr(gate, "_repo_root", lambda: root)
    monkeypatch.setattr(gate, "_sweep_host_temp_roots", lambda: None)
    return gate, argparse.Namespace(cls="shared", slots=2, slice=None, wait_timeout=0,
                                    ledger=None, no_prune=True)


def test_a_content_preflight_refusal_names_the_tree_it_measured(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3142: the refusal carries an admitted run's identity — head, dirty
    tree, the base ref and the merge base separately, plus a run id of its
    own — and says the gated command never started. A tree that moves
    during a second preflight records invalid instead of naming one tree."""
    root, _ = _gated_repo(tmp_path)
    base = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "checkout", "-q", "-b", "lane")
    _git(root, "commit", "-q", "--allow-empty", "-m", "lane")
    _git(root, "checkout", "-q", "-b", "upstream", base)
    _git(root, "commit", "-q", "--allow-empty", "-m", "upstream moves")
    ref = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "checkout", "-q", "lane")
    head = _git(root, "rev-parse", "HEAD").strip()
    _write(root / "dirty.txt", "uncommitted\n")
    gate = _gate_module()
    tree = gate._working_tree_hash(root)
    assert tree and tree != _git(root, "rev-parse", "HEAD^{tree}").strip()
    command = [PY, "-c", "pass", "--base", "upstream", "--keep-going"]
    for preflight in (FAILING_PREFLIGHT, "echo moved > dirty.txt; " + FAILING_PREFLIGHT):
        runner, args = _gate_in_process(tmp_path, monkeypatch, root, preflight)
        assert runner.run_admitted(args, command) == 65

    refused, moved = _ledger_rows(tmp_path)
    assert refused["kind"] == "preflight-refused" and refused["preflight"] == "failed"
    assert refused["verdict"] == "fail" and refused["invalid_reason"] is None
    assert refused["head_sha"] == head == refused["head_sha_at_start"]
    assert refused["head_sha_at_end"] == head == refused["head_at_finish"]
    assert refused["tree_sha"] == tree == refused["tree_at_start"] == refused["tree_at_end"]
    assert refused["base"] == "upstream"
    assert refused["base_ref_sha"] == ref and ref != base
    assert refused["merge_base_sha"] == base == refused["base_sha"]
    assert refused["payload_started"] is False
    assert refused["run_id"] and str(refused["started_utc"]) <= str(refused["finished_utc"])
    assert moved["verdict"] == "invalid" and moved["exit_code"] == 65
    assert moved["tree_at_start"] == tree and moved["tree_at_end"] not in (None, tree)
    assert "working tree changed" in str(moved["invalid_reason"])
    assert moved["payload_started"] is False and moved["run_id"] != refused["run_id"]
    # A trailing --base now refuses the start; see the spelling test above.


def test_the_ledger_says_whether_the_gated_command_started(tmp_path: Path) -> None:
    """#3142: an admitted command is payload-started even when it fails, and
    a command gate.py couldn't spawn at all isn't."""
    env = _env(tmp_path)
    ran = subprocess.run([PY, str(GATE), "--", PY, "-c", "raise SystemExit(3)"],
                         env=env, capture_output=True, text=True, timeout=60)
    assert ran.returncode == 3, ran.stdout
    missing = subprocess.run(
        [PY, str(GATE), "--", str(tmp_path / "no-such-command")],
        env=env, capture_output=True, text=True, timeout=60)
    assert missing.returncode != 0
    started, never = _ledger_rows(tmp_path)
    assert started["payload_started"] is True and started["exit_code"] == 3
    assert never["payload_started"] is False and never["aborted"] is None


def test_an_abort_before_the_spawn_is_not_a_payload_abort(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3142: the abort handlers go in just before the command does, so the
    ledger has to tell a signal in that window from one that stopped a
    running command. The custody start is that window."""
    root, _ = _gated_repo(tmp_path)
    gate, args = _gate_in_process(tmp_path, monkeypatch, root, "true")
    monkeypatch.chdir(root)

    def abort() -> object:
        raise gate._Aborted(signal.SIGTERM)

    monkeypatch.setattr(gate, "_orphan_custody", abort)
    assert gate.run_admitted(args, [PY, "-c", "pass"]) == 128 + signal.SIGTERM
    [row] = _ledger_rows(tmp_path)
    assert row["verdict"] == "aborted" and "not started" in str(row["aborted"])
    assert row["payload_started"] is False


def test_the_spool_keeps_what_the_ledger_cannot_rebuild(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3147: one entry per run beside the ledger, with the effective argv,
    modelled environment by value, the rest by presence, and the row
    inline. Nothing reads it yet, and it can't change a verdict."""
    # Every modelled variable arrives set to something unusable, so
    # one `_env` let through couldn't hide: the entry below may name
    # only the variable this test sets for itself.
    for key in _modelled_env_keys():
        monkeypatch.setenv(key, "bogus")
    env = _env(tmp_path)
    assert not set(_modelled_env_keys()) & env.keys()
    env.update({"VALIDATE_MAX_STEPS": "7", "VALIDATE_DAGRUN_FLAGS": "--odd",
                "GATE_BLACKOUT_NOW": "2026-12-16T00:00:00Z"})
    config = tmp_path / "config" / "agent-utils"
    config.mkdir(parents=True)
    (config / "validate.env").write_text(
        "npm_config_registry=https://example.invalid/\n", encoding="utf-8")
    env["XDG_CONFIG_HOME"] = str(tmp_path / "config")
    command = [PY, "-c", "pass", "--base", "HEAD"]
    assert subprocess.run([PY, str(GATE), "--", *command], env=env,
                          capture_output=True, text=True, timeout=60).returncode == 0
    spool = tmp_path / "gate-spool"
    [entry_path] = [p for p in spool.glob("*.json") if p.name != "counters.json"]
    entry = json.loads(entry_path.read_text())
    [row] = _ledger_rows(tmp_path)
    assert entry["schema"] == "agent-utils-gate-spool/v1"
    assert entry["argv"] == command and entry["ledger_row"] == row
    assert entry["run_id"] == row["run_id"] and entry["identity"]["head_sha"]
    assert entry["granted_cpus"] > 0
    # The receipt builds before retention, or says why it couldn't.
    assert entry["receipt"] is not None or entry["receipt_unavailable"]
    assert entry["environment"]["modelled"] == {"VALIDATE_MAX_STEPS": "7"}
    assert entry["environment"]["invalid"] == []
    assert "VALIDATE_DAGRUN_FLAGS" in entry["environment"]["present"]
    assert "--odd" not in entry_path.read_text()
    assert entry["environment"]["validate_env"]["keys"] == ["npm_config_registry"]
    assert "example.invalid" not in entry_path.read_text()
    assert "GATE_BLACKOUT_NOW" not in entry_path.read_text()
    assert entry_path.stat().st_mode & 0o777 == 0o600


def test_only_this_checkouts_validate_gains_an_evidence_directory(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3147: a fake validate.py never gains a flag it doesn't know, a
    named directory stays, and the spool bounds count their drops."""
    gate = _gate_module()
    monkeypatch.setenv("GATE_LOG_ROOT", str(tmp_path / "logs"))
    fake = tmp_path / "validate.py"
    fake.write_text("", encoding="utf-8")
    assert gate._evidence_dir_for([PY, str(fake)], "r1") == ([PY, str(fake)], None, {})
    real = [PY, str(gate._repo_root() / "scripts" / "validate.py"), "--keep-going"]
    effective, directory, facts = gate._evidence_dir_for(real, "r1")
    assert facts["effective_base"] == "origin/main" and facts["effective_base_ref_sha"]
    assert directory == tmp_path / "gate-evidence" / "r1"
    assert effective[-2:] == ["--evidence-dir", str(directory)]
    named = [*real, "--evidence-dir", str(tmp_path / "mine")]
    assert gate._evidence_dir_for(named, "r1")[:2] == (named, tmp_path / "mine")
    assert gate._evidence_dir_for([*real, "--list"], "r1")[1] is None

    monkeypatch.setattr(gate, "SPOOL_KEEP", 2)
    root = tmp_path / "spool"
    root.mkdir()
    for name in ("1.json", "2.json", "3.json"):
        (root / name).write_text("{}", encoding="utf-8")
    gate._prune_spool(root)
    assert sorted(p.name for p in root.glob("*.json")) == [
        "2.json", "3.json", "counters.json"]
    counters = json.loads((root / "counters.json").read_text())
    assert counters["dropped_bounds"] == 1 and counters["dropped_bounds_by_stratum"]

    # The plan rides inline, so pruning the records can't lose the selection.
    import argparse

    evidence = tmp_path / "evidence"
    evidence.mkdir()
    (evidence / "plan.json").write_text('{"schema": "plan"}', encoding="utf-8")
    monkeypatch.setenv("GATE_SPOOL_ROOT", str(tmp_path / "spool2"))
    gate._spool_run(argparse.Namespace(ledger=None, cls="shared"), real,
                    {"run_id": "r2", "kind": "gate"}, evidence)
    entry = json.loads((tmp_path / "spool2" / "r2.json").read_text())
    assert entry["plan"] == {"schema": "plan"}


def test_spool_recognition_and_bounds_survive_the_review_cases(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3147 review: equals forms and duplicates, an oversized plan,
    concurrent writers, evidence failure, and a refusal's entry."""
    import argparse
    import threading

    gate = _gate_module()
    monkeypatch.setenv("GATE_LOG_ROOT", str(tmp_path / "logs"))
    script = str(gate._repo_root() / "scripts" / "validate.py")
    mine = tmp_path / "mine"
    command = [PY, script, "--base=HEAD", f"--evidence-dir={mine}"]
    assert gate._evidence_dir_for(command, "r1")[:2] == (command, mine)
    assert gate._evidence_dir_for(command, "r1")[2]["effective_base"] == "HEAD"
    doubled = [PY, script, "--base", "HEAD", "--base=origin/main"]
    assert gate._evidence_dir_for(doubled, "r1")[2]["duplicate_options"] == ["--base"]

    blocked = tmp_path / "file"
    blocked.write_text("", encoding="utf-8")
    monkeypatch.setenv("GATE_LOG_ROOT", str(blocked / "logs"))
    unchanged, directory, facts = gate._evidence_dir_for([PY, script], "r1")
    assert unchanged == [PY, script] and directory is None
    assert str(facts["evidence_unavailable"]).startswith("cannot-create")

    monkeypatch.setenv("GATE_SPOOL_ROOT", str(tmp_path / "spool"))
    evidence = tmp_path / "evidence"
    evidence.mkdir()
    (evidence / "plan.json").write_text("x" * 64, encoding="utf-8")
    monkeypatch.setattr(gate, "SPOOL_PLAN_MAX_BYTES", 8)
    args = argparse.Namespace(ledger=None, cls="shared")
    gate._spool_run(args, [PY, script], {"run_id": "big", "kind": "gate"}, evidence)
    entry = json.loads((tmp_path / "spool" / "big.json").read_text())
    assert entry["plan"] is None and entry["plan_unavailable"] == "oversized:64"
    monkeypatch.setattr(gate, "SPOOL_KEEP", 3)
    (tmp_path / "spool" / "counters.json").write_text(
        '{"dropped_bounds": "lots", "odd": {"x": -1}}', encoding="utf-8")
    threads = [threading.Thread(target=gate._spool_run, args=(
        args, [PY, "-c", "pass"], {"run_id": f"r{i}", "kind": "gate",
                                   "verdict": "pass"}, None)) for i in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    entries = [p for p in (tmp_path / "spool").glob("*.json") if p.name != "counters.json"]
    assert len(entries) == 3 and all(json.loads(p.read_text()) for p in entries)
    counters = json.loads((tmp_path / "spool" / "counters.json").read_text())
    assert counters["dropped_bounds"] >= 5


def test_a_preflight_refusal_and_a_spool_failure_both_leave_a_trace(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    env = _env(tmp_path)
    env["GATE_PREFLIGHT_COMMAND"] = FAILING_PREFLIGHT
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass"], env=env,
                          capture_output=True, text=True, timeout=60)
    assert done.returncode == 65
    [entry_path] = [p for p in (tmp_path / "gate-spool").glob("*.json")
                    if p.name != "counters.json"]
    entry = json.loads(entry_path.read_text())
    assert entry["kind"] == "preflight-refused" and entry["identity"]["tree_at_start"]

    import argparse

    gate = _gate_module()
    monkeypatch.setenv("GATE_SPOOL_ROOT", str(tmp_path / "spool"))
    monkeypatch.setattr(gate, "_spool_run",
                        lambda *_a: (_ for _ in ()).throw(OSError("full")))
    gate._record_ledger(argparse.Namespace(ledger=str(tmp_path / "l.jsonl"), cls="shared"),
                        [PY, "-c", "pass"], 0.0, 1.0, 0, set(), set(), "OK")
    counters = json.loads((tmp_path / "spool" / "counters.json").read_text())
    assert counters == {"spool_failures:gate:pass": 1}


def _hold(tmp_path: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = _env(tmp_path)
    env.pop("GATE_HOLD_NOW", None)
    return subprocess.run([PY, str(GATE), "hold", *args], env=env,
                          capture_output=True, text=True, timeout=30)


def _set_hold(tmp_path: Path, reason: str = "cpu measurement") -> None:
    done = _hold(tmp_path, "--until", "2999-01-01T00:00:00Z", "--reason", reason)
    assert done.returncode == 0, done.stdout


def test_a_hold_blocks_the_preflight_until_it_is_released(tmp_path: Path) -> None:
    """#1370: a hold stops a new gate before its preflight, not only before
    its ticket (2026-11-12: preflight dagrun scopes ran 7:43-7:54 inside a
    7:26-8:01 hold). Release lets the same invocation proceed in order."""
    marker = tmp_path / "preflight-ran"
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": f"touch {marker}"}
    env.pop("GATE_HOLD_NOW", None)
    _set_hold(tmp_path)
    output = tmp_path / "gate-output.txt"
    with output.open("w") as stream:
        proc = subprocess.Popen([PY, str(GATE), "--", PY, "-c", "pass"], env=env,
                                stdout=stream, stderr=subprocess.STDOUT, text=True)
        try:
            deadline = time.time() + 10
            text = ""
            while "admission hold active" not in text:
                assert time.time() < deadline, "the gate never reported the hold"
                assert proc.poll() is None, output.read_text()
                text = output.read_text() if output.exists() else ""
                time.sleep(0.05)
            assert not marker.exists(), "the preflight ran while the hold was active"
            assert not list((tmp_path / "admission" / "queue").glob("*.json"))
            released = _hold(tmp_path, "--release")
            assert released.returncode == 0, released.stdout
            proc.wait(timeout=30)
        finally:
            if proc.poll() is None:
                proc.kill()
    text = output.read_text()
    assert proc.returncode == 0, text
    assert marker.exists()
    assert text.index("admission hold active") < text.index("preflight passed")
    assert "admission hold lifted" in text


def test_no_wait_hold_refuses_before_the_preflight(tmp_path: Path) -> None:
    """#1370: --no-wait-hold chooses refusal over waiting, with the reason
    and end time in the message, and the preflight never runs."""
    marker = tmp_path / "preflight-ran"
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": f"touch {marker}"}
    env.pop("GATE_HOLD_NOW", None)
    _set_hold(tmp_path, "quiet please")
    done = subprocess.run([PY, str(GATE), "--no-wait-hold", "--", PY, "-c", "pass"],
                          env=env, capture_output=True, text=True, timeout=30)
    assert done.returncode == 79, done.stdout
    assert "admission hold" in done.stdout and "quiet please" in done.stdout
    assert "2999-01-01" in done.stdout
    assert not marker.exists()
    assert not list((tmp_path / "admission" / "queue").glob("*.json"))


def test_an_expired_hold_is_ignored(tmp_path: Path) -> None:
    """#1370: a hold whose end has passed blocks nothing and is reaped."""
    state = tmp_path / "admission"
    state.mkdir(parents=True)
    (state / "hold.json").write_text(
        json.dumps({"until": 1, "reason": "long over", "set_at": 0}))
    marker = tmp_path / "preflight-ran"
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": f"touch {marker}"}
    env.pop("GATE_HOLD_NOW", None)
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass"],
                          env=env, capture_output=True, text=True, timeout=30)
    assert done.returncode == 0, done.stdout
    assert marker.exists()
    assert "admission hold" not in done.stdout
    status = subprocess.run([PY, str(GATE), "status"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert "no admission hold" in status.stdout, status.stdout


def test_status_shows_the_hold(tmp_path: Path) -> None:
    """#1370: `gate status` (and bare `gate hold`) name the hold's reason
    and end time; after release both say there is none."""
    _set_hold(tmp_path, "neighbour KVM window")
    status = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert status.returncode == 0, status.stdout
    assert "admission hold active until 2999-01-01T00:00:00Z" in status.stdout
    assert "neighbour KVM window" in status.stdout
    shown = _hold(tmp_path)
    assert shown.returncode == 0 and "neighbour KVM window" in shown.stdout
    assert _hold(tmp_path, "--release").returncode == 0
    status = subprocess.run([PY, str(GATE), "status"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert "no admission hold" in status.stdout, status.stdout


def test_hold_until_accepts_iso_times_and_durations() -> None:
    """#1370: --until takes an ISO 8601 time or a duration from now."""
    gate = _gate_module()
    assert gate.parse_hold_until("30m", now=1000.0) == 1000.0 + 30 * 60
    assert gate.parse_hold_until("2h", now=1000.0) == 1000.0 + 2 * 3600
    assert gate.parse_hold_until("2999-01-01T00:00:00Z", now=1000.0) > 1000.0
    with pytest.raises(gate.HoldError):
        gate.parse_hold_until("whenever", now=1000.0)


def test_contained_command_applies_the_cpu_cap_and_nice_10(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1370: the containment wrapper carries the per-gate CPU cap and
    nice 10, for gates and for the preflight alike."""
    gate = _gate_module()
    monkeypatch.delenv("GATE_CPU_CONTAINMENT", raising=False)
    wrapped, contained = gate._contained_command(["echo", "hi"], "1370-test", 48)
    assert contained and "CPUQuota=4800%" in wrapped
    assert any(word.endswith("nice") for word in wrapped) and "10" in wrapped


#: Arguments systemd-run would rewrite if it expanded the environment (#2316).
_EXPANSION_PAYLOAD = ["A:${PROBE}", "B:$$", "C:${x%% *}", "$PROBE", "D:$PROBE"]


@pytest.mark.parametrize("supported", [True, False])
def test_contained_command_turns_expansion_off_when_systemd_run_accepts_it(
    monkeypatch: pytest.MonkeyPatch, supported: bool
) -> None:
    """#2316: the scope gets --expand-environment=no right before the
    separator when systemd-run accepts it, and the old argv otherwise."""
    gate = _gate_module()
    monkeypatch.delenv("GATE_CPU_CONTAINMENT", raising=False)
    systemd_run = shutil.which("systemd-run")
    if systemd_run is None:
        pytest.skip("no systemd-run here")
    monkeypatch.setattr(gate, "_NO_EXPAND_SUPPORTED", {systemd_run: supported})
    wrapped, contained = gate._contained_command(["sh", "-c", "echo ${HOME} $$"], "2316-t", 4)
    separator = wrapped.index("--")
    assert contained
    assert wrapped[-3:] == ["sh", "-c", "echo ${HOME} $$"]
    assert (wrapped[separator - 1] == "--expand-environment=no") is supported, wrapped
    assert ("--expand-environment=no" in wrapped) is supported, wrapped


@pytest.mark.parametrize(
    ("script", "supported"),
    [
        ('[ "$1" = --expand-environment=no ] && [ "$2" = --version ] && exit 0\nexit 9\n', True),
        ("echo \"systemd-run: unrecognized option '$1'\" >&2\nexit 1\n", False),
    ],
    ids=["accepts", "refuses"],
)
def test_no_expand_probe_is_asked_once_and_a_refusal_is_noted(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], script: str, supported: bool
) -> None:
    gate = _gate_module()
    calls = tmp_path / "calls"
    fake = tmp_path / "systemd-run"
    fake.write_text(f"#!/bin/sh\necho call >> '{calls}'\n{script}")
    fake.chmod(0o755)
    expected = ["--expand-environment=no"] if supported else []
    assert gate._systemd_run_no_expand_args(str(fake)) == expected
    assert gate._systemd_run_no_expand_args(str(fake)) == expected
    assert calls.read_text().splitlines() == ["call"]
    out = capsys.readouterr().out
    assert ("refuses --expand-environment=no" in out and "#2316" in out) is (not supported), out


def test_contained_preflight_and_gate_command_get_dollar_text_byte_for_byte(
    tmp_path: Path,
) -> None:
    """#2316, live: through real contained scopes, the shell-text preflight
    and the admitted command both see ${PROBE}, $$, ${x%% *} and a
    whole-word $PROBE unchanged although the gate has PROBE set."""
    if shutil.which("systemd-run") is None:
        pytest.skip("no systemd-run here")
    preflight_out = tmp_path / "preflight.txt"
    gate_out = tmp_path / "gate.txt"
    quoted = " ".join(f"'{arg}'" for arg in _EXPANSION_PAYLOAD)
    env = {**_env(tmp_path), "PROBE": "expanded",
           "GATE_PREFLIGHT_COMMAND": f"printf '%s\\n' {quoted} > {preflight_out}"}
    env.pop("GATE_CPU_CONTAINMENT", None)
    env.pop("GATE_HOLD_NOW", None)
    env.pop("x", None)
    writer = "import sys; open(sys.argv[1], 'w').write(chr(10).join(sys.argv[2:]) + chr(10))"
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", writer, str(gate_out),
                           *_EXPANSION_PAYLOAD],
                          env=env, capture_output=True, text=True, timeout=120)
    if "running without CPU containment" in done.stdout:
        pytest.skip(f"no contained scope here:\n{done.stdout}")
    assert done.returncode == 0, done.stdout + done.stderr
    assert "preflight containment" in done.stdout, done.stdout
    assert preflight_out.read_text().splitlines() == _EXPANSION_PAYLOAD, done.stdout
    assert gate_out.read_text().splitlines() == _EXPANSION_PAYLOAD, done.stdout


def test_the_preflight_runs_contained_like_a_gate(tmp_path: Path) -> None:
    """#1370: the preflight child sees the capped scheduler widths and
    runs at nice 10 under the per-gate CPU quota."""
    env_file = tmp_path / "preflight.env"
    nice_file = tmp_path / "preflight.nice"
    env = {**_env(tmp_path), "GATE_CPU_QUOTA_CPUS": "7",
           "GATE_PREFLIGHT_COMMAND": (
               f"env > {env_file}; {PY} -c \"import os; print(os.nice(0))\" > {nice_file}")}
    env.pop("GATE_CPU_CONTAINMENT", None)
    env.pop("GATE_HOLD_NOW", None)
    env.pop("VALIDATE_MAX_CPUS", None)
    env.pop("GOMAXPROCS", None)
    done = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass"],
                          env=env, capture_output=True, text=True, timeout=60)
    assert done.returncode == 0, done.stdout
    assert "preflight containment" in done.stdout and "CPUQuota=700%" in done.stdout
    recorded = dict(line.split("=", 1) for line in env_file.read_text().splitlines() if "=" in line)
    assert recorded["GATE_CPU_QUOTA_CPUS"] == "7"
    assert recorded["VALIDATE_MAX_CPUS"] == "7" and recorded["GOMAXPROCS"] == "7"
    # `nice -n 10` raises this process's niceness by 10 (capped at 19); a
    # lane starts at 0, so there the preflight runs at exactly nice 10.
    assert int(nice_file.read_text()) == min(19, os.nice(0) + 10)


def test_a_dead_queue_ticket_never_blocks_admission(tmp_path: Path) -> None:
    state = tmp_path / "admission" / "queue"
    state.mkdir(parents=True)
    (state / "0-dead.json").write_text(
        '{"id": "0-dead", "pid": 99999999, "class": "exclusive", "queued_at": 0}')
    proc = _start(tmp_path, "--", PY, "-c", "pass")
    out, _ = proc.communicate(timeout=30)
    assert proc.returncode == 0
    assert "queued at position" not in out
    assert time.time() > 0  # the dead ticket was reaped, not waited on


def test_an_owner_ticket_stays_ahead_of_a_long_waiting_normal(tmp_path: Path) -> None:
    """#1219: the owner tier is absolute — a fresh owner ticket ranks
    ahead of a normal ticket that has waited many hours, and FIFO holds
    inside each tier. No field promotes a normal ticket."""
    gate = _gate_module()
    adm = gate.Admission(tmp_path / "admission", 2)
    queue = tmp_path / "admission" / "queue"
    now = time.time()
    rows = [
        ("100-old-normal", "shared", False, {}, now - 12 * 3600),
        ("200-rerun", "exclusive", True, {}, now - 30),
        ("300-owner", "shared", False,
         {"priority": "owner", "priority_reason": "#1 owner UI"}, now - 10),
        ("400-young-normal", "shared", False, {}, now - 60),
    ]
    for run_id, cls, rerun, extra, queued in rows:
        (queue / f"{run_id}.json").write_text(json.dumps(
            {"id": run_id, "pid": os.getpid(), "class": cls, "queued_at": queued,
             "command": [], "rerun": rerun, **extra}))
    assert [str(d["id"]) for _, d in adm.tickets()] == [
        "300-owner", "200-rerun", "100-old-normal", "400-young-normal"]


def test_queue_shows_cwd_and_warns_about_starved_normals(tmp_path: Path) -> None:
    """#1219: the read-only queue view shows position, class, priority,
    age and cwd (a dash for tickets predating the field), and warns when
    a normal ticket has waited over 2h. It must not rewrite tickets."""
    now = time.time()
    root = tmp_path / "admission"
    _write_ticket(root, "queue", "100-starved", {
        "id": "100-starved", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 3 * 3600, "rerun": False,
        "cwd": "/slots/alpha/repo", "command": [PY, "-c", "pass"]})
    _write_ticket(root, "queue", "200-legacy", {
        "id": "200-legacy", "pid": os.getpid(), "class": "shared",
        "queued_at": now - 30, "rerun": False, "command": [PY, "-c", "pass"]})
    before = (root / "queue" / "100-starved.json").read_text()
    shown = subprocess.run([PY, str(GATE), "queue", "--explain"], env=_env(tmp_path),
                           capture_output=True, text=True, timeout=30)
    assert shown.returncode == 0, shown.stdout
    assert "#1 100-starved" in shown.stdout and "cwd=/slots/alpha/repo" in shown.stdout
    assert "cwd=-" in shown.stdout, "a ticket predating the cwd field shows a dash"
    assert "warning: 1 normal ticket(s) have waited over 2h" in shown.stdout
    assert (root / "queue" / "100-starved.json").read_text() == before


def _history_rows(root: Path, rows: list[dict[str, object]]) -> None:
    root.mkdir(parents=True, exist_ok=True)
    (root / "history.jsonl").write_text(
        "".join(json.dumps(row) + "\n" for row in rows))


def test_interleave_puts_oldest_non_owner_next_after_two_owners(tmp_path: Path) -> None:
    """#1219 interleave: with two consecutive owner admissions in the
    record, the oldest non-owner ticket sorts ahead of waiting owners,
    in memory only — its ticket file is never rewritten."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    now = time.time()
    _history_rows(root, [
        {"id": "h1", "started_at": now - 300, "priority": "owner"},
        {"id": "h2", "started_at": now - 200, "priority": "owner"},
    ])
    queue = root / "queue"
    rows = [
        ("100-normal-old", {}, now - 3600),
        ("200-normal-young", {}, now - 60),
        ("300-owner", {"priority": "owner", "priority_reason": "#1"}, now - 30),
        ("400-owner", {"priority": "owner", "priority_reason": "#1"}, now - 20),
    ]
    for run_id, extra, queued in rows:
        (queue / f"{run_id}.json").write_text(json.dumps(
            {"id": run_id, "pid": os.getpid(), "class": "shared", "queued_at": queued,
             "command": [], "rerun": False, **extra}))
    before = (queue / "100-normal-old.json").read_text()
    tickets = adm.tickets()
    assert [str(d["id"]) for _, d in tickets] == [
        "100-normal-old", "300-owner", "400-owner", "200-normal-young"]
    assert tickets[0][1].get("interleave_selected") is True
    assert (queue / "100-normal-old.json").read_text() == before


def test_interleave_marked_tickets_are_normal(tmp_path: Path) -> None:
    """#1219: a stopgap ticket marked interleave: in its reason orders
    as ordinary FIFO and breaks an owner streak, never owner tier."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    now = time.time()
    _history_rows(root, [
        {"id": "h1", "started_at": now - 300, "priority": "owner"},
        {"id": "h2", "started_at": now - 200, "priority": "owner",
         "priority_reason": "interleave: oldest normal"},
    ])
    assert adm._trailing_owner_admissions() == 0
    queue = root / "queue"
    (queue / "100-marked.json").write_text(json.dumps(
        {"id": "100-marked", "pid": os.getpid(), "class": "shared",
         "queued_at": now - 3600, "command": [], "rerun": False,
         "priority": "owner", "priority_reason": "interleave: oldest normal"}))
    (queue / "200-owner.json").write_text(json.dumps(
        {"id": "200-owner", "pid": os.getpid(), "class": "shared",
         "queued_at": now - 60, "command": [], "rerun": False,
         "priority": "owner", "priority_reason": "#1 owner UI"}))
    assert [str(d["id"]) for _, d in adm.tickets()] == ["200-owner", "100-marked"]


def test_interleave_host_setting(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    gate = _gate_module()
    config = tmp_path / "gate-interleave.toml"
    monkeypatch.setenv("GATE_INTERLEAVE_CONFIG", str(config))
    monkeypatch.delenv("GATE_INTERLEAVE_AFTER", raising=False)
    assert gate.interleave_after() == (2, "default 2")
    config.write_text("after_owners = 3\n")
    value, source = gate.interleave_after()
    assert value == 3 and "host file" in source
    monkeypatch.setenv("GATE_INTERLEAVE_AFTER", "1")
    value, source = gate.interleave_after()
    assert value == 1 and source.startswith("env")
    monkeypatch.setenv("GATE_INTERLEAVE_AFTER", "bogus")
    value, _ = gate.interleave_after()
    assert value == 2


def test_interleaved_admission_order_end_to_end(tmp_path: Path) -> None:
    """#1219: 5 owner and 3 normal tickets behind a busy box, one slot,
    admit O O N O O N O N."""
    order = tmp_path / "order.txt"

    def note(tag: str) -> str:
        return (f"open({str(order)!r}, 'a').write({tag!r} + '\\n'); "
                "import time; time.sleep(1)")

    gate_file = tmp_path / "release"
    running = _start(tmp_path, "--exclusive", "--", PY, "-c",
                     f"import os, time\nwhile not os.path.exists({str(gate_file)!r}): time.sleep(0.05)")
    _wait_for_runs(tmp_path, 1)
    normals = []
    for i in (1, 2, 3):
        normals.append(_start(tmp_path, "--slots", "1", "--", PY, "-c", note(f"N{i}")))
        _wait_for_queue(tmp_path, i)
    owner_env = {**_env(tmp_path), "GATE_PRIORITY": "owner",
                 "GATE_PRIORITY_REASON": "#1 owner UI"}
    owners = []
    for i in (1, 2, 3, 4, 5):
        owners.append(_start_env(tmp_path, owner_env, "--slots", "1", "--",
                                 PY, "-c", note(f"O{i}")))
        _wait_for_queue(tmp_path, 3 + i)
    gate_file.write_text("")
    for proc in [running, *normals, *owners]:
        out, _ = proc.communicate(timeout=120)
        assert proc.returncode == 0, out
    assert order.read_text().split() == [
        "O1", "O2", "N1", "O3", "O4", "N2", "O5", "N3"]


def test_no_starvation_warning_for_young_or_owner_waits(tmp_path: Path) -> None:
    gate = _gate_module()
    now = time.time()
    tickets = [
        (Path("a.json"), {"queued_at": now - 3 * 3600, "priority": "owner"}),
        (Path("b.json"), {"queued_at": now - 60}),
    ]
    assert gate._starvation_warning(tickets, now) is None
    tickets.append((Path("c.json"), {"queued_at": now - 3 * 3600}))
    warning = gate._starvation_warning(tickets, now)
    assert warning is not None and "oldest 3.0h" in warning


# ------------------------------------------------- cargo target pruning (#940)


def _gate_module() -> ModuleType:
    spec = importlib.util.spec_from_file_location("gate_under_test", GATE)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    return module


def test_sharding_modes_dont_gate_through_interpreter_flags() -> None:
    """#3244: land-main trusts the newest passing gate row, so a shard
    mustn't reach the ledger through interpreter flags either."""
    gate = _gate_module()
    validate = str(GATE.parent / "validate.py")
    for command in ([PY, validate, "--steps", "x"],
                    [PY, "-u", validate, "--steps=x"],
                    [PY, "-uB", "--", validate, "--groups", "rust"],
                    [PY, "-W", "ignore", validate, "--steps", "x"],
                    [PY, "-uWignore", "-X", "dev", "-bbx", validate, "--steps", "x"],
                    [PY, "-Xdev", "--check-hash-based-pycs", "always",
                     validate, "--groups", "rust"],
                    [PY, "-uRt", validate, "--steps", "x"],
                    [validate, "--steps", "x"]):
        assert gate._validate_script_index(command) is not None, command
        assert gate.run_admitted(argparse.Namespace(), command) == 2, command
    # -c and -m name no script.
    assert gate._validate_script_index([PY, "-c", validate]) is None
    assert gate._validate_script_index([PY, "-m", "validate"]) is None


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def _cargo(ws: Path, target: Path, *args: str) -> list[dict[str, object]]:
    # Incremental caches are part of what the prune is tested on, so they are
    # built whatever the caller's CARGO_INCREMENTAL says (a gate run with it
    # at 0 left none to count).
    out = subprocess.run(
        ["cargo", *args, "--offline", "--message-format=json", "--manifest-path", str(ws / "Cargo.toml"),
         "--target-dir", str(target)],
        env={**os.environ, "CARGO_INCREMENTAL": "1"},
        capture_output=True, text=True, timeout=300, check=True,
    ).stdout
    return [m for m in map(json.loads, out.splitlines()) if m.get("reason") == "compiler-artifact"]


def _age(target: Path, seconds: float) -> None:
    """Make everything built so far look *seconds* old (fingerprints and
    incremental caches are what the prune reads). Both layouts (#3001
    cargo-build-dir-layout): the unit directories themselves too, which is
    all a record-less unit has."""
    old = time.time() - seconds
    for path in [*target.rglob(".fingerprint/*"), *target.rglob(".fingerprint/*/*"),
                 *target.rglob("build/*/*"), *target.rglob("build/*/*/fingerprint/*"),
                 *target.rglob("incremental/*")]:
        os.utime(path, (old, old))


def _package_units(target: Path, package: str) -> set[str]:
    """A package's debug units as ``<package>-<hash>``, whichever layout cargo wrote."""
    profile = target / "debug"
    names = {path.name for path in (profile / ".fingerprint").glob(f"{package}-*")}
    new = profile / "build" / package
    if new.is_dir():
        names |= {f"{package}-{path.name}" for path in new.iterdir() if path.is_dir()}
    return names


@pytest.mark.skipif(shutil.which("cargo") is None, reason="needs cargo")
def test_prune_drops_superseded_builds_and_a_rerun_rebuilds_nothing(tmp_path: Path) -> None:
    """#940: a build superseded by a version change goes, with its incremental
    cache; the two variants two commands still need stay (`cargo build` and
    `cargo test` see `dep` with different features), and so does a dependency
    built days ago that the current builds still use. Rerunning both commands
    afterwards finds every unit fresh."""
    ws = tmp_path / "ws"
    _write(ws / "Cargo.toml", '[workspace]\nmembers = ["app", "dep", "base"]\nresolver = "2"\n')
    _write(ws / "base/Cargo.toml", '[package]\nname = "base"\nversion = "0.1.0"\nedition = "2021"\n')
    _write(ws / "base/src/lib.rs", "pub fn one() -> u32 { 1 }\n")
    dep_manifest = ('[package]\nname = "dep"\nversion = "{v}"\nedition = "2021"\n'
                    '[features]\nextra = []\n[dependencies]\nbase = {{ path = "../base" }}\n')
    _write(ws / "dep/Cargo.toml", dep_manifest.format(v="0.1.0"))
    _write(ws / "dep/src/lib.rs", "pub fn f() -> u32 { base::one() }\n")
    _write(ws / "app/Cargo.toml", '[package]\nname = "app"\nversion = "0.1.0"\nedition = "2021"\n'
           '[dependencies]\ndep = { path = "../dep" }\n'
           '[dev-dependencies]\ndep = { path = "../dep", features = ["extra"] }\n')
    _write(ws / "app/src/main.rs", "fn main() { println!(\"{}\", dep::f()); }\n")
    _write(ws / "app/tests/t.rs", "#[test]\nfn t() { assert_eq!(dep::f(), 1); }\n")
    target = tmp_path / "target"
    _cargo(ws, target, "build")
    _cargo(ws, target, "test", "--no-run")
    old_dep = _package_units(target, "dep")
    assert old_dep
    _age(target, 3 * 86400)
    _write(ws / "dep/Cargo.toml", dep_manifest.format(v="0.2.0"))
    _cargo(ws, target, "build")
    _cargo(ws, target, "test", "--no-run")
    incremental_before = len(list((target / "debug/incremental").glob("dep-*")))

    gate = _gate_module()
    (root, profiles), = gate.target_dirs(target).items()
    result = gate.prune_target_root(root, profiles, now=time.time() + 2 * 3600)
    assert result.skipped is None and result.units > 0 and result.freed > 0

    left = _package_units(target, "dep")
    assert left and not (left & old_dep)
    deps = target / "debug/deps"
    assert not deps.is_dir() or not [
        p for p in deps.iterdir() if any(h.rsplit("-", 1)[1] in p.name for h in old_dep)]
    assert not [(target / "debug/build/dep" / h.rsplit("-", 1)[1]) for h in old_dep
                if (target / "debug/build/dep" / h.rsplit("-", 1)[1]).exists()]
    assert _package_units(target, "base")
    assert len(list((target / "debug/incremental").glob("dep-*"))) < incremental_before
    for command in (["build"], ["test", "--no-run"]):
        stale = [m["target"] for m in _cargo(ws, target, *command) if not m.get("fresh")]
        assert stale == [], (command, stale)


def _synthetic_unit(profile: Path, layout: str, package: str, unit_hash: str, stem: str, *,
                    mtime: float, fingerprint: int, deps: tuple[int, ...] = (),
                    rustc: int = 1) -> Path:
    """One unit as cargo leaves it, in either layout, with one artifact.

    The record is what the prune reads: the same configuration for every
    unit, so two roots with one stem differ only in compiler, age and what
    they were linked against.
    """
    if layout == "new":
        unit = profile / "build" / package / unit_hash
        fingerprint_dir = unit / "fingerprint"
        _write(unit / "out/artifact", "x" * 9000)
    else:
        unit = profile / ".fingerprint" / f"{package}-{unit_hash}"
        fingerprint_dir = unit
        _write(profile / f"deps/lib{package}-{unit_hash}.rlib", "x" * 9000)
    record = {"rustc": rustc, "features": "[]", "target": 1, "profile": 2,
              "deps": [[0, "dep", False, value] for value in deps],
              "rustflags": [], "config": 3, "compile_kind": 0}
    _write(fingerprint_dir / f"{stem}.json", json.dumps(record))
    _write(fingerprint_dir / stem, fingerprint.to_bytes(8, "little").hex())
    os.utime(fingerprint_dir / f"{stem}.json", (mtime, mtime))
    return unit


def test_prune_discovers_a_new_layout_profile_and_a_triple(tmp_path: Path) -> None:
    """#3001 cargo-build-dir-layout: a profile is a build/<pkg>/<16hex> unit
    too, fingerprint or bare doctest out/ alike, in a triple directory as
    well; a stray, empty or old-layout build/ makes no profile."""
    gate = _gate_module()
    target = tmp_path / "target"
    _write(target / "CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n")
    now = time.time()
    _synthetic_unit(target / "debug", "new", "app", "a" * 16, "bin-app",
                    mtime=now, fingerprint=11, rustc=2)
    triple = target / "x86_64-unknown-linux-gnu"
    _write(triple / "CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n")
    (triple / "release/build/app" / ("b" * 16) / "out").mkdir(parents=True)
    (tmp_path / "empty/build").mkdir(parents=True)
    (tmp_path / "bare/build/app" / ("c" * 16)).mkdir(parents=True)
    (tmp_path / "short/build/app/0123/out").mkdir(parents=True)
    (tmp_path / "old-build/build" / f"app-{'d' * 16}" / "out").mkdir(parents=True)
    # Cargo tags the triple directory too, so it is a target root of its own.
    assert gate.target_dirs(tmp_path) == {
        target: [target / "debug"], triple: [triple / "release"]}


def test_prune_takes_dead_units_from_both_layouts_in_one_pass(tmp_path: Path) -> None:
    """#3001 cargo-build-dir-layout: a mixed target is one fingerprint graph.

    The newest root is new-layout, so the dead new root, the dead old root
    (another compiler), the libraries only they used and a record-less
    doctest unit all go, each by its own layout's removal; the library the
    live root still uses, the uplifted binary, malformed shapes and
    symlinked layout directories stay.
    """
    gate = _gate_module()
    target = tmp_path / "target"
    profile = target / "debug"
    _write(target / "CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n")
    now = time.time()
    day = 86400.0
    live = _synthetic_unit(profile, "new", "app", "a" * 16, "bin-app",
                           mtime=now - 7200, fingerprint=10, deps=(11,), rustc=2)
    live_lib = _synthetic_unit(profile, "new", "dep", "b" * 16, "lib-dep",
                               mtime=now - 10 * day, fingerprint=11, rustc=2)
    dead_new = _synthetic_unit(profile, "new", "app", "c" * 16, "bin-app",
                               mtime=now - 3 * day, fingerprint=20, deps=(22,), rustc=2)
    dead_new_lib = _synthetic_unit(profile, "new", "dep", "d" * 16, "lib-dep",
                                   mtime=now - 3 * day, fingerprint=22, rustc=2)
    dead_old = _synthetic_unit(profile, "old", "app", "e" * 16, "bin-app",
                               mtime=now - 4 * day, fingerprint=30, deps=(33,))
    dead_old_lib = _synthetic_unit(profile, "old", "dep", "f" * 16, "lib-dep",
                                   mtime=now - 4 * day, fingerprint=33)
    _write(profile / "build" / f"app-{'e' * 16}" / "out/gen", "x")
    _write(profile / "examples" / f"ex-{'e' * 16}", "x")
    doctest = profile / "build/app/0123456789abcdef"
    (doctest / "out").mkdir(parents=True)
    os.utime(doctest, (now - 3 * day, now - 3 * day))
    _write(profile / "app", "uplifted")
    _write(profile / "build/stray/0123/out/kept", "x")
    _write(profile / "build/stray/0123456789ABCDEF/out/kept", "x")
    outside = tmp_path / "outside" / ("9" * 16)
    _write(outside / "fingerprint/kept", "x")
    (profile / "build/linked").mkdir(parents=True)
    (profile / "build/linked" / ("9" * 16)).symlink_to(outside, target_is_directory=True)
    (profile / ".fingerprint" / f"gone-{'8' * 16}").symlink_to(
        outside / "fingerprint", target_is_directory=True)

    (root, profiles), = gate.target_dirs(target).items()
    result = gate.prune_target_root(root, profiles, now=now)
    assert result.skipped is None and result.units == 5 and result.freed > 0
    assert live.is_dir() and live_lib.is_dir()
    assert not any(path.exists() for path in
                   (dead_new, dead_new_lib, dead_old, dead_old_lib, doctest,
                    profile / f"deps/libapp-{'e' * 16}.rlib",
                    profile / f"deps/libdep-{'f' * 16}.rlib",
                    profile / "build" / f"app-{'e' * 16}",
                    profile / "examples" / f"ex-{'e' * 16}"))
    assert (profile / "app").read_text() == "uplifted"
    assert (profile / "build/stray/0123/out/kept").is_file()
    assert (profile / "build/stray/0123456789ABCDEF/out/kept").is_file()
    assert (outside / "fingerprint/kept").is_file()
    assert (profile / "build/linked" / ("9" * 16)).is_symlink()
    assert (profile / ".fingerprint" / f"gone-{'8' * 16}").is_symlink()


def test_prune_skips_a_locked_or_unreadable_new_layout_target(tmp_path: Path) -> None:
    """#3001 cargo-build-dir-layout: cargo's lock and an unreadable new
    fingerprint refuse the whole target, as in the old layout."""
    gate = _gate_module()
    profile = tmp_path / "target/debug"
    doctest = profile / "build/app/0123456789abcdef"
    (doctest / "out").mkdir(parents=True)
    old = time.time() - 7200
    os.utime(doctest, (old, old))
    _write(tmp_path / "target/CACHEDIR.TAG",
           "Signature: 8a477f597d28d172789f06886806bc55\n")
    lock = profile / ".cargo-build-lock"
    lock.touch()
    with lock.open() as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        result = gate.prune_target_root(tmp_path / "target", [profile], now=time.time())
    assert result.skipped == "cargo is using it" and doctest.is_dir()
    _write(profile / "build/odd/0123456789abcdee/fingerprint/lib-odd.json", "{not json")
    result = gate.prune_target_root(tmp_path / "target", [profile], now=time.time())
    assert result.skipped and result.skipped.startswith("unreadable fingerprint")
    assert doctest.is_dir()


def test_prune_skips_a_target_dir_cargo_is_using(tmp_path: Path) -> None:
    """#940: with cargo's build lock held, nothing in that target dir is touched."""
    profile = tmp_path / "target/debug"
    (profile / ".fingerprint/gone-0123456789abcdef").mkdir(parents=True)
    (tmp_path / "target/CACHEDIR.TAG").write_text("Signature: 8a477f597d28d172789f06886806bc55\n")
    lock = profile / ".cargo-build-lock"
    lock.touch()
    gate = _gate_module()
    with lock.open() as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        result = gate.prune_target_root(tmp_path / "target", [profile], now=time.time() + 7200)
    assert result.skipped == "cargo is using it"
    assert (profile / ".fingerprint/gone-0123456789abcdef").is_dir()
    unreadable = profile / ".fingerprint/odd-0123456789abcdee/lib-odd.json"
    _write(unreadable, "{not json")
    result = gate.prune_target_root(tmp_path / "target", [profile], now=time.time() + 7200)
    assert result.skipped and result.skipped.startswith("unreadable fingerprint")
    assert (profile / ".fingerprint/gone-0123456789abcdef").is_dir()


def _stale_target(top: Path, unit_hash: str = "0123456789abcdef") -> Path:
    unit = top / f"debug/.fingerprint/gone-{unit_hash}"
    unit.mkdir(parents=True)
    _write(top / f"debug/deps/libgone-{unit_hash}.rlib", "x" * 9000)
    old = time.time() - 7200
    os.utime(unit, (old, old))
    return top


def test_prune_syncs_only_the_image_filesystems_it_pruned(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3391 gate-prune-sync: the sync exists so an image's journal commits
    the frees before the prune reads its host allocation, and that is the
    only case that earns one. A plain target dir has no allocation to read,
    and an image nothing was removed from has no frees to commit, so neither
    may drag in a sync — least of all the host-wide one, whose cost is every
    neighbour's dirty data. The condition is the loop device rather than a
    resolved allocation, though: an image whose backing file this namespace
    can't find still holds its frees in a journal. The trim still runs
    whenever anything went."""
    gate = _gate_module()
    plain = _stale_target(tmp_path / "plain/target")
    image = _stale_target(tmp_path / "image/target")
    unresolved = _stale_target(tmp_path / "unresolved/target")
    untouched = tmp_path / "untouched/target"
    untouched.mkdir(parents=True)
    images = {image: (tmp_path / "image.img", 4096),
              untouched: (tmp_path / "untouched.img", 8192)}
    events: list[object] = []
    monkeypatch.setattr(gate, "host_allocation", lambda top: images.get(top))
    devices = {image: 710, unresolved: 711, untouched: 712}
    monkeypatch.setattr(gate, "_loop_device", lambda top: devices.get(top))
    monkeypatch.setattr(gate.os, "sync", lambda: events.append("host-wide sync"))

    def sync(tops: list[tuple[Path, int]], prefix: str) -> int:
        events.append(("sync", list(tops)))
        return 0

    monkeypatch.setattr(gate, "_sync_pruned_images", sync)

    def trim(prefix: str) -> int:
        events.append("trim")
        return 0

    def settled(tops: list[Path]) -> dict[Path, int]:
        events.append("settled")
        return {tmp_path / "image.img": 0, tmp_path / "untouched.img": 8192}

    monkeypatch.setattr(gate, "_trim", trim)
    monkeypatch.setattr(gate, "_settled_host_allocations", settled)

    result = gate.prune_targets([plain])
    assert events == ["trim"], events
    assert result["host_bytes_before"] is None and result["trim_exit"] == 0

    events.clear()
    result = gate.prune_targets([unresolved])
    assert events == [("sync", [(unresolved, 711)]), "trim"], events
    assert result["host_bytes_before"] is None, "no backing file resolved, so no bytes to report"

    events.clear()
    _stale_target(plain, "0123456789abcdee")
    result = gate.prune_targets([plain, image, untouched])
    assert events == [("sync", [(image, 710)]), "trim", "settled"], events
    assert result["host_bytes_before"] == 12288 and result["host_bytes_after"] == 8192

    events.clear()
    gate.prune_targets([image, untouched])
    assert events == [], "a prune that removed nothing syncs and trims nothing"

    _stale_target(image, "0123456789abcdec")
    gate.prune_targets([image], dry_run=True)
    assert events == [], "a report removes nothing, so it syncs nothing either"


def test_sync_pruned_images_syncs_a_filesystem_once_and_reports_a_refusal(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    """#3391 gate-prune-sync: two target dirs on one image are one syncfs,
    and a file system that won't sync is named and left, never widened into
    a host-wide sync and never the gate's problem."""
    gate = _gate_module()
    tops = [tmp_path / name for name in ("rs", "vibe-talk")]
    for top in tops:
        top.mkdir()
    synced: list[int] = []
    monkeypatch.setattr(gate, "_syncfs", lambda fd: synced.append(os.fstat(fd).st_dev))
    monkeypatch.setattr(gate.os, "sync", lambda: pytest.fail("host-wide sync"))
    device = tmp_path.stat().st_dev
    assert gate._sync_pruned_images([(top, device) for top in tops], "gate") == 0
    assert synced == [device]

    def refuse(fd: int) -> None:
        raise OSError(5, "Input/output error")

    monkeypatch.setattr(gate, "_syncfs", refuse)
    assert gate._sync_pruned_images([(top, device) for top in tops], "gate prune") == 1
    out = capsys.readouterr().out
    assert f"gate prune: could not sync {tops[0]}" in out and "Input/output error" in out
    assert str(tops[1]) not in out, "the same file system isn't retried under its other name"

    synced.clear()
    monkeypatch.setattr(gate, "_syncfs", lambda fd: synced.append(os.fstat(fd).st_dev))
    assert gate._sync_pruned_images([(tops[0], device + 1)], "gate") == 1
    assert synced == [], "a target dir replaced since the prune syncs nothing"
    assert "no longer on the image" in capsys.readouterr().out

    missing = tmp_path / "gone"
    assert gate._sync_pruned_images([(missing, device), (tops[1], device)], "gate") == 0
    assert synced == [device], "a deleted target dir doesn't veto its sibling's image"


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="syncfs and sysfs are Linux")
def test_the_syncfs_and_sysfs_seams_run_for_real(tmp_path: Path) -> None:
    """#3391 gate-prune-sync: the cases above mock both platform seams, which
    would leave the ctypes signature and the sysfs path covered only by a
    hand probe that never reruns. A bad descriptor exercises the call and
    its errno without syncing anybody's file system, while a fake sysfs
    root makes the loop lookup answer both ways, so a typo in that path
    goes red instead of quietly answering None for everything."""
    gate = _gate_module()
    with pytest.raises(OSError) as refused:
        gate._syncfs(-1)
    assert refused.value.errno == 9
    assert gate._loop_device(tmp_path / "gone") is None
    device = tmp_path.stat().st_dev
    root = tmp_path / "sysfs"
    entry = root / f"{os.major(device)}:{os.minor(device)}"
    entry.mkdir(parents=True)
    assert gate._loop_device(tmp_path, root) is None, "a block device without loop/ isn't one"
    (entry / "loop").mkdir()
    assert gate._loop_device(tmp_path, root) == device
    assert gate._loop_sysfs(tmp_path, root) == entry


def test_a_finished_gate_prunes_its_own_targets_and_records_the_bytes(tmp_path: Path) -> None:
    """#940: a gate prunes its own checkout's target dir and nothing else, and
    reports target bytes before and after in its output and its ledger line,
    with the verdict still last; a failed build's leftovers go once older than
    an hour. Its subprocesses get a hang backstop rather than a budget
    (#3391 gate-prune-sync): fe44's log couldn't separate the host-wide sync
    this removed from the trim spawn after it, and nothing here asserts
    latency, so a tight number would only keep pricing the neighbours in."""
    checkout = tmp_path / "checkout"
    (checkout / "scripts").mkdir(parents=True)
    shutil.copy(GATE, checkout / "scripts/gate.py")
    # gate.py loads its private temp root helper from beside itself (#2383).
    shutil.copy(GATE.with_name("private_tmp.py"), checkout / "scripts/private_tmp.py")
    # gate.py likewise loads its orphan-custody helper from beside itself (#2759).
    shutil.copy(GATE.with_name("orphan_custody.py"), checkout / "scripts/orphan_custody.py")
    old = time.time() - 7200
    stale: list[Path] = []
    for top in (checkout / "rs/target", tmp_path / "other/rs/target"):
        unit = top / "debug/.fingerprint/gone-0123456789abcdef"
        unit.mkdir(parents=True)
        _write(top / "debug/deps/libgone-0123456789abcdef.rlib", "x" * 9000)
        os.utime(unit, (old, old))
        stale.append(unit)
    env = {**_env(tmp_path), "GATE_TRIM_COMMAND": f"{PY} -c \"print('blocks returned')\""}
    env.pop("GATE_PRUNE_TARGETS")
    # A run ID leaked from an outer gate (this test runs inside one) is not a nested gate.
    env["GATE_ADMISSION_RUN_ID"] = "1-leaked-from-an-outer-gate"
    failing = {**env, "GATE_TRIM_COMMAND": f"{PY} -c \"raise SystemExit(5)\""}
    result = subprocess.run([PY, str(checkout / "scripts/gate.py"), "--", PY, "-c", "print('validate: OK')"],
                            env=env, capture_output=True, text=True, timeout=300)
    assert result.returncode == 0, result.stdout
    assert f"cargo target {checkout / 'rs/target'}:" in result.stdout, result.stdout
    assert "pruned 1 stale unit(s)" in result.stdout
    assert "gate: trim: blocks returned" in result.stdout, "a prune that freed space runs the trim"
    assert result.stdout.splitlines()[-1] == "validate: OK"
    assert not stale[0].exists() and not (checkout / "rs/target/debug/deps/libgone-0123456789abcdef.rlib").exists()
    assert stale[1].is_dir(), "another checkout's target dir is never pruned by a gate"
    row = json.loads((tmp_path / "ledger.jsonl").read_text().splitlines()[-1])
    assert row["target_bytes_before"] > row["target_bytes_after"]
    assert row["host_bytes_before"] is None  # a temp dir is not on a slot image
    assert row["trim_exit"] == 0 and row["host_sync_failures"] == 0

    unit = checkout / "rs/target/debug/.fingerprint/gone-0123456789abcdee"
    unit.mkdir(parents=True)
    os.utime(unit, (old, old))
    failed_trim = subprocess.run([PY, str(checkout / "scripts/gate.py"), "--", PY, "-c", "print('validate: OK')"],
                                 env=failing, capture_output=True, text=True, timeout=300)
    assert failed_trim.returncode == 0, "a failing trim never fails the gate"
    assert "gate: trim command exited 5" in failed_trim.stdout, failed_trim.stdout

    report = subprocess.run([PY, str(checkout / "scripts/gate.py"), "prune", str(tmp_path / "other/rs/target")],
                            capture_output=True, text=True, timeout=300)
    assert report.returncode == 2 and "--other-checkouts" in report.stderr
    report = subprocess.run([PY, str(checkout / "scripts/gate.py"), "prune", "--other-checkouts",
                             str(tmp_path / "other/rs/target")], capture_output=True, text=True, timeout=300)
    assert report.returncode == 0 and "would prune 1 stale unit(s)" in report.stdout, report.stdout
    assert stale[1].is_dir(), "a report removes nothing"


_CHILD_TREE = """
import os, signal, subprocess, sys, time
if sys.argv[2] == "ignore":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
grandchild = subprocess.Popen([sys.executable, "-c",
    "import signal, sys, time\\n"
    "if sys.argv[1] == 'ignore': signal.signal(signal.SIGTERM, signal.SIG_IGN)\\n"
    "time.sleep(300)", sys.argv[2]])
with open(sys.argv[1], "w") as fh:
    fh.write(f"{os.getpid()} {grandchild.pid}")
time.sleep(300)
"""


def _alive_pid(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    # A zombie still answers kill(0); it no longer runs.
    try:
        return Path(f"/proc/{pid}/stat").read_text().split(") ")[1][0] != "Z"
    except (OSError, IndexError):
        return False


def _start_tree(tmp_path: Path, mode: str) -> tuple[subprocess.Popen[str], list[int]]:
    pids = tmp_path / "pids"
    script = tmp_path / "tree.py"
    script.write_text(_CHILD_TREE)
    env = {**_env(tmp_path), "GATE_ABORT_GRACE_S": "1"}
    gate = subprocess.Popen([PY, str(GATE), "--", PY, str(script), str(pids), mode], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    deadline = time.time() + 15
    while time.time() < deadline and not (pids.exists() and pids.read_text().strip()):
        time.sleep(0.05)
    assert pids.exists(), "the gated command did not start"
    return gate, [int(p) for p in pids.read_text().split()]


@pytest.mark.parametrize("mode", ["obey", "ignore"])
def test_a_stopped_gate_stops_its_whole_command_tree_and_records_the_abort(
        tmp_path: Path, mode: str) -> None:
    """SIGTERM to gate.py reaches the command's grandchildren too (they used to
    be orphaned and keep running outside admission); a tree that ignores
    SIGTERM is SIGKILLed after the grace period. The slot is released and the
    ledger says aborted."""
    gate, pids = _start_tree(tmp_path, mode)
    assert all(_alive_pid(pid) for pid in pids)
    gate.send_signal(signal.SIGTERM)
    out, _ = gate.communicate(timeout=30)
    assert gate.returncode == 128 + signal.SIGTERM, out
    deadline = time.time() + 5
    while time.time() < deadline and any(_alive_pid(pid) for pid in pids):
        time.sleep(0.05)
    assert not any(_alive_pid(pid) for pid in pids), (mode, out)
    expected = "stopped by SIGTERM" if mode == "obey" else "SIGKILLed after 2s"
    assert f"gate: aborted by SIGTERM; run's process group {expected}" in out
    assert not list((tmp_path / "admission" / "runs").glob("*.json"))
    row = json.loads((tmp_path / "ledger.jsonl").read_text().splitlines()[-1])
    assert row["verdict"] == "aborted"
    assert row["aborted"].startswith("SIGTERM")
    # #3142: somebody stopped a command that had started measuring.
    assert row["payload_started"] is True
    stats = subprocess.run([PY, str(GATE), "stats"], env=_env(tmp_path),
                           capture_output=True, text=True, timeout=30)
    assert "1 run(s) aborted by a signal" in stats.stdout
    assert "0 first-run gate(s)" in stats.stdout


# ------------------------------------------------- merge-queue deferral (#1406)

_STUB_UNIT = "protected-queue-7.service"


def _stub_systemctl(tmp_path: Path) -> tuple[Path, Path, Path]:
    """A stubbed systemctl on PATH (never the real one): it reports the
    protected unit while the flag file exists, and counts its calls so a
    test can prove the gate's poll is paced, never an unbounded spawn loop."""
    bindir = tmp_path / "stubbin"
    bindir.mkdir(exist_ok=True)
    flag = tmp_path / "unit-active"
    calls = tmp_path / "systemctl-calls"
    stub = bindir / "systemctl"
    stub.write_text(
        "#!/usr/bin/env python3\n"
        "import pathlib, sys\n"
        f"flag = pathlib.Path({str(flag)!r})\n"
        f"calls = pathlib.Path({str(calls)!r})\n"
        "calls.write_text(str(int(calls.read_text()) + 1) if calls.exists() else '1')\n"
        "if flag.exists():\n"
        f"    print({_STUB_UNIT!r} + ' loaded active running stub')\n"
    )
    stub.chmod(0o755)
    return bindir, flag, calls


def _defer_env(tmp_path: Path, bindir: Path, **overrides: str) -> dict[str, str]:
    env = _env(tmp_path)
    env["PATH"] = str(bindir) + os.pathsep + env.get("PATH", "")
    env["GATE_DEFER_UNIT_PATTERN"] = "protected-*"
    env.update(overrides)
    return env


def _wait_for_deferred(tmp_path: Path) -> None:
    deferred = tmp_path / "admission" / "deferred"
    deadline = time.time() + 10
    while time.time() < deadline:
        if deferred.exists() and list(deferred.glob("*.json")):
            return
        time.sleep(0.05)
    raise AssertionError("gate did not record a deferred wait")


def test_a_gate_defers_while_a_protected_unit_is_active_then_starts(tmp_path: Path) -> None:
    """#1406: the command does not run while the stubbed unit is active,
    `status` shows the deferred gate and its unit, and the gate starts when
    the unit finishes — with no deadline that could fail it."""
    bindir, flag, calls = _stub_systemctl(tmp_path)
    flag.touch()
    marker = tmp_path / "ran"
    gate = subprocess.Popen(
        [PY, str(GATE), "--", PY, "-c", f"open({str(marker)!r}, 'w').close()"],
        env=_defer_env(tmp_path, bindir),
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        _wait_for_deferred(tmp_path)
        assert not marker.exists()
        assert gate.poll() is None
        status = subprocess.run([PY, str(GATE), "status"], env=_defer_env(tmp_path, bindir),
                                capture_output=True, text=True, timeout=30)
        assert status.returncode == 0, status.stdout
        assert "deferred" in status.stdout and _STUB_UNIT in status.stdout
    finally:
        flag.unlink(missing_ok=True)
    out, _ = gate.communicate(timeout=30)
    assert gate.returncode == 0, out
    assert marker.exists()
    assert f"deferred: waiting on {_STUB_UNIT}" in out
    assert "deferral cleared" in out
    # Paced poll (0.05 s in this env over a short wait), never a spawn loop.
    assert 0 < int(calls.read_text()) < 400


def test_an_empty_or_unset_pattern_means_no_deferral(tmp_path: Path) -> None:
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    flag.touch()
    for pattern in ("", None):
        env = _defer_env(tmp_path, bindir)
        if pattern is None:
            del env["GATE_DEFER_UNIT_PATTERN"]
        else:
            env["GATE_DEFER_UNIT_PATTERN"] = pattern
        result = subprocess.run([PY, str(GATE), "--", "/bin/true"], env=env,
                                capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stdout
        assert "deferred" not in result.stdout


def test_owner_priority_defers_unless_the_host_file_exempts_it(tmp_path: Path) -> None:
    """#1406 choice: owner gates defer too by default; the host file alone
    can exempt them with owner_defers = false."""
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    flag.touch()
    config = tmp_path / "gate-defer.toml"
    config.write_text('defer_unit_pattern = "protected-*"\n')
    env = _defer_env(tmp_path, bindir)
    del env["GATE_DEFER_UNIT_PATTERN"]  # the host file decides
    gate = subprocess.Popen(
        [PY, str(GATE), "--priority", "owner", "--priority-reason", "#1406 test",
         "--", "/bin/true"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        _wait_for_deferred(tmp_path)
        assert gate.poll() is None
    finally:
        flag.unlink(missing_ok=True)
    out, _ = gate.communicate(timeout=30)
    assert gate.returncode == 0, out
    assert f"deferred: waiting on {_STUB_UNIT}" in out
    config.write_text('defer_unit_pattern = "protected-*"\nowner_defers = false\n')
    flag.touch()
    result = subprocess.run(
        [PY, str(GATE), "--priority", "owner", "--priority-reason", "#1406 test",
         "--", "/bin/true"],
        env=env, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert "deferred" not in result.stdout


def test_a_running_gate_is_never_paused_by_a_new_deferral(tmp_path: Path) -> None:
    """#1406: deferral is start-only. A gate already running when the
    protected unit becomes active runs to completion untouched."""
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    marker = tmp_path / "ran"
    script = (
        "import pathlib, time\n"
        f"mark = pathlib.Path({str(flag)!r})\n"
        "mark.touch()\n"
        "time.sleep(2)\n"
        f"open({str(marker)!r}, 'w').close()\n"
    )
    result = subprocess.run([PY, str(GATE), "--", PY, "-c", script],
                            env=_defer_env(tmp_path, bindir),
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert marker.exists()
    assert "deferred: waiting" not in result.stdout


def test_a_malformed_defer_file_refuses_the_start(tmp_path: Path) -> None:
    (tmp_path / "gate-defer.toml").write_text('defer_unit_pattern = 3\n')
    result = subprocess.run([PY, str(GATE), "--", "/bin/true"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 2, result.stdout
    assert "gate defer config" in result.stdout


def _marker_hold(tmp_path: Path, name: str, status_text: str, cap: object = 3600,
          declaration: str | None = None) -> Path:
    holds = tmp_path / "holds"
    holds.mkdir(parents=True, exist_ok=True)
    status = tmp_path / f"{name}-status.txt"
    status.write_text(status_text)
    if declaration is None:
        declaration = json.dumps({"marker_file": str(status), "max_hold_seconds": cap})
    (holds / f"{name}.json").write_text(declaration)
    return holds


_NOW = dt.datetime(2026, 11, 12, 12, 0, tzinfo=dt.timezone.utc)


def test_measurement_hold_fixtures(tmp_path: Path) -> None:
    """#1406 hold contract: active, ended, expired, unparseable (fails
    closed) and empty-directory cases."""
    gate = _gate_module()
    active = _marker_hold(tmp_path / "a", "w", "WINDOW-START 2026-11-12T11:30:00Z\n")
    blockers = gate.measurement_hold_blockers(str(active), _NOW)
    assert len(blockers) == 1 and blockers[0].startswith("hold w ("), blockers
    ended = _marker_hold(tmp_path / "b", "w",
                  "WINDOW-START 2026-11-12T11:00:00Z\nWINDOW-END 2026-11-12T11:30:00Z\n")
    assert gate.measurement_hold_blockers(str(ended), _NOW) == []
    expired = _marker_hold(tmp_path / "c", "w", "WINDOW-START 2026-11-12T08:00:00Z\n", cap=3600)
    assert gate.measurement_hold_blockers(str(expired), _NOW) == []
    bad = _marker_hold(tmp_path / "d", "w", "irrelevant\n", declaration="{not json")
    blockers = gate.measurement_hold_blockers(str(bad), _NOW)
    assert len(blockers) == 1 and "hold declaration" in blockers[0], blockers
    assert str(bad / "w.json") in blockers[0]
    empty = tmp_path / "empty-holds"
    empty.mkdir()
    assert gate.measurement_hold_blockers(str(empty), _NOW) == []
    assert gate.measurement_hold_blockers(str(tmp_path / "absent-holds"), _NOW) == []
    # A relative marker path resolves against the host-configured root, and
    # the status_file spelling names the same file.
    rel = tmp_path / "rel"
    (rel / "holds").mkdir(parents=True)
    (rel / "marker.txt").write_text("WINDOW-START 2026-11-12T11:30:00Z\n")
    (rel / "holds" / "r.json").write_text(json.dumps(
        {"marker_file": "marker.txt", "max_hold_seconds": 3600}))
    assert len(gate.measurement_hold_blockers(str(rel / "holds"), _NOW, str(rel))) == 1
    (rel / "holds" / "r.json").write_text(json.dumps(
        {"status_file": "marker.txt", "max_hold_seconds": 3600}))
    assert len(gate.measurement_hold_blockers(str(rel / "holds"), _NOW, str(rel))) == 1


def test_a_measurement_hold_defers_a_gate_until_it_ends(tmp_path: Path) -> None:
    holds = _marker_hold(tmp_path, "w", "WINDOW-START 2026-11-12T11:30:00Z\n")
    status = tmp_path / "w-status.txt"
    env = {**_env(tmp_path), "GATE_DEFER_HOLDS_DIR": str(holds),
           "GATE_DEFER_NOW": "2026-11-12T12:00:00+00:00"}
    gate = subprocess.Popen([PY, str(GATE), "--", "/bin/true"], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        _wait_for_deferred(tmp_path)
        shown = subprocess.run([PY, str(GATE), "status"], env=env,
                               capture_output=True, text=True, timeout=30)
        assert "deferred" in shown.stdout and "hold w" in shown.stdout
        with status.open("a") as fh:
            fh.write("WINDOW-END 2026-11-12T12:00:01Z\n")
        out, _ = gate.communicate(timeout=30)
    finally:
        if gate.poll() is None:
            gate.kill()
            gate.communicate(timeout=30)
    assert gate.returncode == 0, out
    assert "deferred: waiting on hold w" in out


def test_the_quiet_command_fails_closed(tmp_path: Path) -> None:
    gate = _gate_module()
    assert gate.quiet_command_blocker("") is None
    assert gate.quiet_command_blocker("/bin/true") is None
    blocker = gate.quiet_command_blocker("/bin/false")
    assert blocker is not None and "exited 1" in blocker


def test_defer_help_documents_the_host_file(tmp_path: Path) -> None:
    result = subprocess.run([PY, str(GATE), "--help"], env=_env(tmp_path),
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 0
    assert "~/.local/etc/agent-utils/gate-defer.toml" in result.stdout
    assert "defer_unit_pattern" in result.stdout
    assert "owner_defers" in result.stdout
    assert "never paused" in result.stdout


# --------------------------------- defer patterns and observe (#1489)


def _multi_unit_systemctl(tmp_path: Path) -> Path:
    """A stubbed systemctl reporting a fixed active set, filtered by the
    glob argument the way the real command filters, so include and
    exclude matching in gate.py is what the test exercises."""
    bindir = tmp_path / "multibin"
    bindir.mkdir(exist_ok=True)
    stub = bindir / "systemctl"
    stub.write_text(
        "#!/usr/bin/env python3\n"
        "import fnmatch, sys\n"
        "units = ['protected-alpha.service', 'protected-worker.service',\n"
        "         'other-queue.service']\n"
        "pattern = sys.argv[4] if len(sys.argv) > 4 else '*'\n"
        "for unit in units:\n"
        "    if fnmatch.fnmatchcase(unit, pattern):\n"
        "        print(unit + ' loaded active running stub')\n"
    )
    stub.chmod(0o755)
    return bindir


def test_defer_list_pattern_and_exclude_matching(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1489: a list of include globs defers on any of them, and an
    excluded name never defers even when an include glob catches it."""
    gate = _gate_module()
    bindir = _multi_unit_systemctl(tmp_path)
    monkeypatch.setenv("PATH", str(bindir) + os.pathsep + os.environ.get("PATH", ""))
    units, problem = gate.active_defer_units(("protected-*",), ("*-worker.service",))
    assert problem is None
    assert units == ["protected-alpha.service"], units
    units, problem = gate.active_defer_units(
        ("protected-*", "other-*"), ("*-worker.service",))
    assert problem is None
    assert units == ["other-queue.service", "protected-alpha.service"], units
    units, _problem = gate.active_defer_units(("protected-*",), ())
    assert units == ["protected-alpha.service", "protected-worker.service"], units


def test_defer_config_accepts_a_list_and_validates_the_new_keys() -> None:
    """#1489: defer_unit_pattern takes a string or a list of strings;
    the new keys refuse malformed values instead of ignoring them."""
    gate = _gate_module()
    single = gate._defer_from_mapping({"defer_unit_pattern": "protected-*"}, "t")
    assert single.patterns == ("protected-*",)
    listed = gate._defer_from_mapping(
        {"defer_unit_pattern": ["a-*", "b-*"], "defer_unit_exclude": ["*-worker.service"],
         "defer_mode": "observe", "defer_observe_log": "/tmp/observe.jsonl"}, "t")
    assert listed.patterns == ("a-*", "b-*")
    assert listed.excludes == ("*-worker.service",)
    assert listed.mode == "observe"
    assert listed.observe_log == "/tmp/observe.jsonl"
    assert gate._defer_from_mapping({}, "t").mode == "enforce"
    for raw in ({"defer_unit_pattern": ["a-*", 3]},
                {"defer_unit_pattern": [3]},
                {"defer_unit_exclude": "*-worker.service"},
                {"defer_unit_exclude": [3]},
                {"defer_mode": "sometimes"},
                {"defer_mode": 3},
                {"defer_observe_log": 3},
                {"defer_observe_log": ["/tmp/x"]}):
        with pytest.raises(gate.DeferConfigError):
            gate._defer_from_mapping(raw, "t")


def test_observe_mode_logs_and_never_waits(tmp_path: Path) -> None:
    """#1489 observe: with a protected unit permanently active the gate
    still runs at once, one JSON line per would-have-deferred check names
    the units (excluded ones absent), and status shows the mode."""
    bindir = _multi_unit_systemctl(tmp_path)
    observe_log = tmp_path / "observe.jsonl"
    (tmp_path / "gate-defer.toml").write_text(
        'defer_unit_pattern = ["protected-*", "other-*"]\n'
        'defer_unit_exclude = ["*-worker.service"]\n'
        'defer_mode = "observe"\n'
        f'defer_observe_log = "{observe_log}"\n')
    env = _env(tmp_path)
    env["PATH"] = str(bindir) + os.pathsep + env.get("PATH", "")
    marker = tmp_path / "ran"
    result = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", f"open({str(marker)!r}, 'w').close()"],
        env=env, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert marker.exists()
    assert "deferred: waiting" not in result.stdout
    lines = [json.loads(line) for line in observe_log.read_text().splitlines() if line.strip()]
    assert lines, "observe mode recorded nothing"
    for line in lines:
        assert line["mode"] == "observe"
        assert line["units"] == ["other-queue.service", "protected-alpha.service"], line
        assert line["gate_id"]
        assert line["time"].endswith("Z")
    status = subprocess.run([PY, str(GATE), "status"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert status.returncode == 0, status.stdout
    assert "observe" in status.stdout


def test_enforce_with_a_list_pattern_still_defers(tmp_path: Path) -> None:
    """#1489: enforce is unchanged apart from the list form — the gate
    waits while a listed pattern matches and starts when it clears."""
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    flag.touch()
    (tmp_path / "gate-defer.toml").write_text('defer_unit_pattern = ["protected-*"]\n')
    env = _env(tmp_path)
    env["PATH"] = str(bindir) + os.pathsep + env.get("PATH", "")
    gate = subprocess.Popen([PY, str(GATE), "--", "/bin/true"], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        _wait_for_deferred(tmp_path)
        assert gate.poll() is None
    finally:
        flag.unlink(missing_ok=True)
    out, _ = gate.communicate(timeout=30)
    assert gate.returncode == 0, out
    assert f"deferred: waiting on {_STUB_UNIT}" in out


# --------------------------------- shared measurement holds (#1521)


def _shared_hold(holds: Path, name: str, **fields: object) -> Path:
    holds.mkdir(parents=True, exist_ok=True)
    path = holds / f"{name}.json"
    data: dict[str, object] = {
        "schema_version": 1, "marker_file": str(path), "max_hold_seconds": 3600,
        "owner": "team-a/lane-1", "reason": "qualification run",
        "started_at": "2026-11-12T11:30:00Z",
    }
    data.update(fields)
    path.write_text(json.dumps(data))
    return path


def test_shared_hold_active_exempt_and_combined(tmp_path: Path) -> None:
    """#1521: an active shared hold defers (naming owner, reason and
    remaining time), the owner's own gate is exempt from it but not from
    another hold, and both hold directories combine."""
    gate = _gate_module()
    shared = tmp_path / "shared"
    _shared_hold(shared, "s")
    blockers, findings = gate.evaluate_measurement_holds(str(shared), _NOW, shared=True)
    assert len(blockers) == 1, blockers
    assert "team-a/lane-1" in blockers[0] and "qualification run" in blockers[0]
    assert "1800s remaining" in blockers[0], blockers
    assert findings[0].status == "active" and findings[0].owner == "team-a/lane-1"
    blockers, findings = gate.evaluate_measurement_holds(
        str(shared), _NOW, shared=True, measurement_owner="team-a/lane-1")
    assert blockers == [] and findings[0].status == "exempt", findings
    blockers, findings = gate.evaluate_measurement_holds(
        str(shared), _NOW, shared=True, measurement_owner="team-b/lane-2")
    assert len(blockers) == 1 and findings[0].status == "active"
    legacy = _marker_hold(tmp_path / "legacy", "w", "WINDOW-START 2026-11-12T11:30:00Z\n")
    settings = gate.DeferSettings((), True, "t", holds_dir=str(legacy),
                                  shared_holds_dir=str(shared))
    _units, holds, _quiet, _problem = gate.defer_signals(settings, _NOW)
    assert len(holds) == 2, holds


def test_shared_hold_expired_reported_once_and_malformed_hourly(tmp_path: Path) -> None:
    """#1521 (amended): expired holds never defer and are reported once;
    malformed holds defer (fail closed) and are re-reported hourly.
    Injected `now` only — no sleeps."""
    gate = _gate_module()
    state = tmp_path / "reports.json"
    shared = tmp_path / "shared"
    _shared_hold(shared, "old", started_at="2026-11-12T08:00:00Z")
    blockers, findings = gate.evaluate_measurement_holds(str(shared), _NOW, shared=True)
    assert blockers == [] and findings[0].status == "expired", findings
    assert len(gate.due_hold_reports(findings, _NOW, state)) == 1
    assert gate.due_hold_reports(findings, _NOW, state) == []
    bad = tmp_path / "badshared"
    bad.mkdir()
    (bad / "b.json").write_text("{not json")
    blockers, findings = gate.evaluate_measurement_holds(str(bad), _NOW, shared=True)
    assert len(blockers) == 1 and findings[0].status == "malformed", findings
    assert str(bad / "b.json") in blockers[0], blockers
    assert len(gate.due_hold_reports(findings, _NOW, state)) == 1
    assert gate.due_hold_reports(
        findings, _NOW + dt.timedelta(minutes=30), state) == []
    assert len(gate.due_hold_reports(
        findings, _NOW + dt.timedelta(minutes=61), state)) == 1
    missing = tmp_path / "missingshared"
    _shared_hold(missing, "m")
    data = json.loads((missing / "m.json").read_text())
    del data["started_at"]
    (missing / "m.json").write_text(json.dumps(data))
    blockers, findings = gate.evaluate_measurement_holds(str(missing), _NOW, shared=True)
    assert len(blockers) == 1 and findings[0].status == "malformed", findings


def test_shared_hold_missing_marker_future_vs_expired(tmp_path: Path) -> None:
    """#1521 (amended): a missing marker counts as expired only when the
    hold has no future end; with a future cap it defers and is reported."""
    gate = _gate_module()
    state = tmp_path / "reports.json"
    future = tmp_path / "future"
    gone = str(tmp_path / "gone-marker.json")
    _shared_hold(future, "f", marker_file=gone)
    blockers, findings = gate.evaluate_measurement_holds(str(future), _NOW, shared=True)
    assert len(blockers) == 1 and findings[0].status == "missing-marker", findings
    assert len(gate.due_hold_reports(findings, _NOW, state)) == 1
    past = tmp_path / "past"
    _shared_hold(past, "p", marker_file=gone, started_at="2026-11-12T08:00:00Z")
    blockers, findings = gate.evaluate_measurement_holds(str(past), _NOW, shared=True)
    assert blockers == [] and findings[0].status == "expired", findings


def test_shared_holds_config_and_owner_exempt_gate(tmp_path: Path) -> None:
    """#1521: the host key defaults to the shared directory and validates,
    status names the hold, and an owner-exempt gate runs at once."""
    gate = _gate_module()
    default = gate._defer_from_mapping({}, "t")
    assert default.shared_holds_dir == "~/.local/state/measurement-holds", default
    named = gate._defer_from_mapping({"defer_shared_holds_dir": "/tmp/holds"}, "t")
    assert named.shared_holds_dir == "/tmp/holds"
    assert gate._defer_from_mapping({"defer_shared_holds_dir": ""}, "t").shared_holds_dir == ""
    with pytest.raises(gate.DeferConfigError):
        gate._defer_from_mapping({"defer_shared_holds_dir": 3}, "t")
    shared = tmp_path / "shared"
    _shared_hold(shared, "s")
    env = {**_env(tmp_path), "GATE_DEFER_SHARED_HOLDS_DIR": str(shared),
           "GATE_DEFER_NOW": "2026-11-12T12:00:00+00:00",
           "GATE_MEASUREMENT_OWNER": "team-a/lane-1"}
    status = subprocess.run([PY, str(GATE), "status"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert status.returncode == 0, status.stdout
    assert "team-a/lane-1" in status.stdout and "exempt" in status.stdout, status.stdout
    result = subprocess.run([PY, str(GATE), "--", "/bin/true"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    assert "deferred: waiting on hold s" not in result.stdout
    env["GATE_MEASUREMENT_OWNER"] = "team-b/lane-2"
    status = subprocess.run([PY, str(GATE), "status"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert "1800s remaining" in status.stdout, status.stdout


def test_an_invalid_max_hold_is_malformed_never_an_overflow(tmp_path: Path) -> None:
    """#1521: 1e999 (inf), a huge integer, NaN and a cap past any sane
    measurement are invalid fields -- malformed and deferring, naming
    the file -- never an OverflowError out of the expiry arithmetic."""
    gate = _gate_module()
    for name, raw in (("inf", "1e999"), ("huge", "1" + "0" * 400),
                      ("nan", "NaN"), ("sane", str(400 * 24 * 3600))):
        holds = tmp_path / name
        path = _shared_hold(holds, "s")
        path.write_text(path.read_text().replace("3600", raw))
        blockers, findings = gate.evaluate_measurement_holds(
            str(holds), _NOW, shared=True)
        assert len(blockers) == 1 and findings[0].status == "malformed", (name, findings)
        assert "max_hold_seconds" in blockers[0] and str(path) in blockers[0], blockers
    far = tmp_path / "far"
    _shared_hold(far, "s", started_at="9999-12-31T23:30:00Z")
    blockers, findings = gate.evaluate_measurement_holds(str(far), _NOW, shared=True)
    assert blockers == [] and findings[0].status == "inactive", findings


def _meminfo_file(tmp_path: Path, total_gib: float, avail_gib: float) -> Path:
    # Atomic (tmp + replace): a gate polling this file at 0.05s must
    # never read a half-written meminfo (#2062 torn-read follow-up).
    path = tmp_path / "meminfo"
    staging = tmp_path / "meminfo.staging"
    staging.write_text(
        f"MemTotal:       {int(total_gib * 1024 * 1024)} kB\n"
        f"MemAvailable:   {int(avail_gib * 1024 * 1024)} kB\n")
    os.replace(staging, path)
    return path


def _start_gate_below_floor(tmp_path: Path, env: dict[str, str]) -> tuple[subprocess.Popen[str], Path]:
    """Start a gate that must wait below the memory floor, and return
    it only once its own output shows the wait (#2171: condition, not
    a sleep — subprocess startup under load outlasts any fixed one).
    The 120s is only a backstop against a gate that never waits."""
    out_path = tmp_path / "gate-output.log"
    out_file = out_path.open("w")
    proc = subprocess.Popen(
        [PY, str(GATE), "--memory-need-gib", "32", "--", PY, "-c", "pass"],
        env=env, stdout=out_file, stderr=subprocess.STDOUT, text=True)
    out_file.close()
    deadline = time.time() + 120
    while "memory-floor: waiting" not in out_path.read_text():
        assert proc.poll() is None, (
            "the gate exited before ever waiting below the floor: " + out_path.read_text())
        assert time.time() < deadline, (
            "the gate never waited below the floor (backstop): " + out_path.read_text())
        time.sleep(0.05)
    return proc, out_path


def test_memory_floor_waits_then_admits_and_is_recorded(tmp_path: Path) -> None:
    """#2062: below the floor the gate waits (observably); when memory
    frees it starts, and the wait lands in the ledger. Heavy floor on a
    200 GiB host is 64 GiB; need 32, so 90 available (58 left) waits
    and 150 available (118 left) admits."""
    (tmp_path / "memory-floor.toml").write_text("poll_s = 0.05\n")
    info = _meminfo_file(tmp_path, 200.0, 90.0)
    env = {**_env(tmp_path), "MEMORY_FLOOR_MEMINFO": str(info)}
    proc, out_path = _start_gate_below_floor(tmp_path, env)
    try:
        assert proc.poll() is None, "the gate must still be waiting below the floor"
        _meminfo_file(tmp_path, 200.0, 150.0)
        proc.wait(timeout=60)
    finally:
        if proc.poll() is None:
            proc.kill()
    out = out_path.read_text()
    assert proc.returncode == 0, out
    assert "memory-floor: waiting" in out
    assert "memory floor admits" in out
    rows = [json.loads(line) for line in (tmp_path / "ledger.jsonl").read_text().splitlines()]
    assert rows[-1]["memory_waiting"] is True and rows[-1]["memory_wait_s"] > 0
    assert rows[-1]["memory_class"] == "heavy" and rows[-1]["memory_need_gib"] == 32.0


def test_memory_floor_malformed_config_refuses(tmp_path: Path) -> None:
    (tmp_path / "memory-floor.toml").write_text("heavy_min_gib = 'lots'\n")
    info = _meminfo_file(tmp_path, 200.0, 200.0)
    env = {**_env(tmp_path), "MEMORY_FLOOR_MEMINFO": str(info)}
    result = subprocess.run([PY, str(GATE), "--", PY, "-c", "pass"], env=env,
                            capture_output=True, text=True, timeout=30)
    assert result.returncode == 2, result.stdout
    assert "memory floor unusable" in result.stdout


def test_memory_floor_light_rerun_class(tmp_path: Path) -> None:
    """#2062 (c): a --rerun --selected single step is light (16 GiB)."""
    gate = _gate_module()
    args = type("A", (), {"memory_class": None, "cls": "shared"})()
    assert gate.memory_class(args, ["x", "--selected", "repository.hygiene.site"], True) == "light"
    assert gate.memory_class(args, ["validate.py"], False) == "heavy"


def test_a_torn_meminfo_read_mid_wait_neither_crashes_nor_refuses(tmp_path: Path) -> None:
    """#2062 torn-read follow-up: one torn read during a floor wait is
    'not admitted this poll', logged; the gate keeps waiting and
    starts when memory frees. No traceback, no refusal."""
    (tmp_path / "memory-floor.toml").write_text("poll_s = 0.05\n")
    info = _meminfo_file(tmp_path, 200.0, 90.0)
    env = {**_env(tmp_path), "MEMORY_FLOOR_MEMINFO": str(info)}
    proc, out_path = _start_gate_below_floor(tmp_path, env)
    try:
        info.write_text("MemTotal:")  # a torn, half-written meminfo
        deadline = time.time() + 120
        while "cannot read the floor this poll" not in out_path.read_text():
            assert proc.poll() is None, "one torn read must not kill or refuse the gate"
            assert time.time() < deadline, "the torn read was never logged (backstop)"
            time.sleep(0.05)
        _meminfo_file(tmp_path, 200.0, 150.0)
        proc.wait(timeout=60)
    finally:
        if proc.poll() is None:
            proc.kill()
    out = out_path.read_text()
    assert proc.returncode == 0, out
    assert "cannot read the floor this poll" in out
    assert "Traceback" not in out
    assert "memory floor admits" in out
def test_defer_settings_reload_sees_changes_and_keeps_last_good(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2064: each poll re-reads the host file; a signal dropped there
    reaches a queued gate, and a file turned malformed mid-wait keeps
    the last good settings with a named problem, never a silent drop."""
    gate = _gate_module()
    cfg = tmp_path / "gate-defer.toml"
    cfg.write_text('defer_unit_pattern = "protected-*"\n')
    monkeypatch.setenv("GATE_DEFER_CONFIG", str(cfg))
    first, problem = gate.reload_defer_settings(gate.defer_settings())
    assert problem is None and first.patterns == ("protected-*",)
    cfg.write_text("")
    second, problem = gate.reload_defer_settings(first)
    assert problem is None and second.patterns == ()
    cfg.write_text("defer_unit_pattern = [\n")
    third, problem = gate.reload_defer_settings(second)
    assert third is second and problem is not None and "gate-defer.toml" in problem


def test_a_defer_waiting_head_holds_no_slot_and_blocks_nobody(tmp_path: Path) -> None:
    """#2064 (deterministic): with one slot, a defer-waiting head ticket
    does not block the admissible ticket behind it; once its deferral
    clears (field emptied, as its own gate does), it blocks again."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    _write_ticket(root, "queue", "100-deferred", {
        "id": "100-deferred", "pid": os.getpid(), "class": "shared",
        "queued_at": 0, "command": [], "rerun": False,
        "defer_waiting": ["unit protected-x.service"]})
    _write_ticket(root, "queue", "200-ready", {
        "id": "200-ready", "pid": os.getpid(), "class": "shared",
        "queued_at": 1, "command": [], "rerun": False})
    tickets = adm.tickets()
    assert [str(data["id"]) for _, data in tickets] == ["100-deferred", "200-ready"]
    assert adm.grant_blockers("200-ready", "shared", tickets, []) == []
    assert adm.try_grant("200-ready", "shared")
    # The deferred ticket, deferral cleared, takes its place again.
    _write_ticket(root, "queue", "100-deferred", {
        "id": "100-deferred", "pid": os.getpid(), "class": "shared",
        "queued_at": 0, "command": [], "rerun": False, "defer_waiting": []})
    _write_ticket(root, "queue", "300-later", {
        "id": "300-later", "pid": os.getpid(), "class": "shared",
        "queued_at": 2, "command": [], "rerun": False})
    tickets = adm.tickets()
    assert adm.grant_blockers("300-later", "shared", tickets,
                              adm.runs()) != []


def test_a_queued_gate_sees_a_signal_removed_from_the_host_file(tmp_path: Path) -> None:
    """#2064 (the incident): a gate queued behind a defer signal starts
    when the operator drops that signal from the host file, even while
    the protected unit itself is still active."""
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    flag.touch()
    config = tmp_path / "gate-defer.toml"
    config.write_text('defer_unit_pattern = "protected-*"\n')
    env = _defer_env(tmp_path, bindir)
    del env["GATE_DEFER_UNIT_PATTERN"]  # the host file decides
    marker = tmp_path / "ran"
    gate = subprocess.Popen(
        [PY, str(GATE), "--", PY, "-c", f"open({str(marker)!r}, 'w').close()"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    try:
        _wait_for_deferred(tmp_path)
        assert not marker.exists() and gate.poll() is None
        config.write_text("")  # operator drops the signal mid-wait
        out, _ = gate.communicate(timeout=30)
    finally:
        if gate.poll() is None:
            gate.kill()
    assert gate.returncode == 0, out
    assert marker.exists()  # started while the unit is still active
    assert "deferral cleared" in out


def test_a_queued_gate_clears_when_the_last_signal_is_removed(tmp_path: Path) -> None:
    """#2064: a gate already queued (ticket written) that began deferring
    there, then sees the operator remove the last configured signal, must
    clear its ticket's defer_waiting and fold the deferral out of
    --wait-timeout.  Clearance inside the still-applies branch left the
    stale field and gave up with 75 for time spent deferred."""
    bindir, flag, _calls = _stub_systemctl(tmp_path)
    config = tmp_path / "gate-defer.toml"
    config.write_text('defer_unit_pattern = "protected-*"\n')
    env = _defer_env(tmp_path, bindir, GATE_SLOTS="1",
                     GATE_DEFER_SHARED_HOLDS_DIR="")
    del env["GATE_DEFER_UNIT_PATTERN"]  # the host file is the only signal
    release = tmp_path / "release"
    holder = subprocess.Popen(
        [PY, str(GATE), "--", PY, "-c",
         "import pathlib, time\n"
         f"r = pathlib.Path({str(release)!r})\n"
         "while not r.exists(): time.sleep(0.02)\n"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    queued = None
    try:
        _wait_for_runs(tmp_path, 1)
        marker = tmp_path / "ran"
        queued = subprocess.Popen(
            [PY, str(GATE), "--wait-timeout", "5", "--", PY, "-c",
             f"open({str(marker)!r}, 'w').close()"],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        queue = tmp_path / "admission" / "queue"

        def ticket() -> dict[str, object]:
            files = list(queue.glob("*.json")) if queue.exists() else []
            return json.loads(files[0].read_text()) if files else {}

        deadline = time.time() + 120
        while not ticket():
            assert queued.poll() is None and time.time() < deadline, "never queued"
            time.sleep(0.01)
        flag.touch()  # the signal begins while the ticket queues
        while not ticket().get("defer_waiting"):
            assert queued.poll() is None and time.time() < deadline, "never deferred"
            time.sleep(0.01)
        # Stay deferred past the whole wait timeout, by the ticket's own
        # clock: only deferral time may explain surviving it.
        queued_at = float(ticket()["queued_at"])  # type: ignore[arg-type]
        while time.time() - queued_at < 7:
            assert queued.poll() is None, "deferral must never fail a gate"
            time.sleep(0.02)
        config.write_text("")  # the last configured signal is removed
        while ticket() and ticket().get("defer_waiting"):
            assert queued.poll() is None, "gave up instead of clearing (75)"
            assert time.time() < deadline, "defer_waiting stayed stale (backstop)"
            time.sleep(0.01)
        release.touch()
        out, _ = queued.communicate(timeout=120)
        assert queued.returncode == 0, out
        assert marker.exists() and "deferral cleared" in out, out
    finally:
        release.touch()
        for proc in (queued, holder):
            if proc is not None and proc.poll() is None:
                proc.kill()


def _ticket(root: Path, run_id: str, queued_at: float, **kw: object) -> None:
    _write_ticket(root, "queue", run_id, {
        "id": run_id, "pid": os.getpid(), "class": "shared",
        "queued_at": queued_at, "command": [], "rerun": False, **kw})


def test_an_aged_rerun_is_promoted_ahead_of_full_gates(tmp_path: Path) -> None:
    """#2085: one slot, two full gates ahead; a rerun queued past the
    promotion age (queued_at 0) takes the free slot, while a young
    rerun (queued now) would still wait behind them."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    now = time.time()
    _ticket(root, "100-full", now - 7200)
    _ticket(root, "200-full", now - 7000)
    _ticket(root, "300-rerun", 0, rerun=True)
    tickets = adm.tickets()
    by_id = {str(d["id"]): d for _, d in tickets}
    assert by_id["300-rerun"].get("rerun_promoted") is True
    assert adm.grant_blockers("300-rerun", "shared", tickets, []) == []
    assert adm.try_grant("300-rerun", "shared")


def test_a_young_rerun_is_not_promoted(tmp_path: Path) -> None:
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    now = time.time()
    _ticket(root, "100-full", now - 7200)
    _ticket(root, "300-rerun", now, rerun=True)
    tickets = adm.tickets()
    by_id = {str(d["id"]): d for _, d in tickets}
    assert "rerun_promoted" not in by_id["300-rerun"]


def test_promotion_never_passes_the_owner_tier(tmp_path: Path) -> None:
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    now = time.time()
    _ticket(root, "100-owner", now - 7200, priority="owner", priority_reason="test")
    _ticket(root, "300-rerun", 0, rerun=True)
    tickets = adm.tickets()
    assert adm.grant_blockers("300-rerun", "shared", tickets, []) != []


def test_full_gates_progress_after_the_promoted_rerun(tmp_path: Path) -> None:
    """One promotion per cycle: after the promoted rerun is granted,
    the next tickets() call may promote the next aged rerun, but an
    ordinary ticket is granted as soon as a slot is actually free."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    now = time.time()
    _ticket(root, "100-full", now - 7200)
    _ticket(root, "300-rerun", 0, rerun=True)
    tickets = adm.tickets()
    assert adm.try_grant("300-rerun", "shared")
    tickets = adm.tickets()
    assert adm.grant_blockers("100-full", "shared", tickets, adm.runs()) != []
    adm.finish("300-rerun")
    tickets = adm.tickets()
    assert adm.try_grant("100-full", "shared")


def test_promotion_bypasses_the_ahead_shared_slot_count(tmp_path: Path) -> None:
    """#2085, the bypass itself: in grant order as a legacy client
    would list them (ordinary tickets first), a promoted rerun is
    blocked only by actually-running work, not by the queued tickets
    ahead of it; unpromoted, the same list blocks it."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 1)
    now = time.time()
    _ticket(root, "100-full", now - 7200)
    _ticket(root, "200-full", now - 7000)
    _ticket(root, "300-rerun", 0, rerun=True)
    tickets = adm.tickets()
    rerun_data = {str(d["id"]): d for _, d in tickets}["300-rerun"]
    assert rerun_data.get("rerun_promoted") is True
    legacy_order = [(p, d) for p, d in tickets if str(d["id"]) != "300-rerun"]
    legacy_order.append(next((p, d) for p, d in tickets if str(d["id"]) == "300-rerun"))
    assert adm.grant_blockers("300-rerun", "shared", legacy_order, []) == []
    rerun_data.pop("rerun_promoted")
    assert adm.grant_blockers("300-rerun", "shared", legacy_order, []) != []


def test_gate_logs_are_kept_outside_the_worktree_and_recorded(tmp_path: Path) -> None:
    """#2078: the admitted command sees $DAGRUN_LOG_DIR pointing at a
    per-gate directory outside the worktree, and the ledger row's
    log_path names that same directory."""
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    result = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "import os; print('logdir=' + os.environ.get('DAGRUN_LOG_DIR', ''))"],
        env=env, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout
    shown = next(line.split("=", 1)[1] for line in result.stdout.splitlines()
                 if line.startswith("logdir="))
    rows = [json.loads(line) for line in ledger.read_text().splitlines()]
    assert rows[-1]["log_path"] == shown
    assert str(tmp_path) in shown
    # Not created by the gate itself: dagrun creates it (0700) or
    # refuses a pre-existing one, so a non-dagrun command leaves it
    # absent — the regression below proves dagrun fills it.


def test_gate_log_retention_is_bounded(tmp_path: Path) -> None:
    """#2078: only the newest GATE_LOG_KEEP directories stay."""
    gate = _gate_module()
    root = tmp_path / "gate-logs"
    for i in range(7):
        d = root / f"run-{i}"
        d.mkdir(parents=True)
        (d / "step.log").write_text("x")
        os.utime(d, (1000 + i, 1000 + i))
    removed = gate.prune_gate_logs(keep=3)
    assert removed == 4
    assert sorted(d.name for d in root.iterdir()) == ["run-4", "run-5", "run-6"]


def test_pruning_archives_the_whole_journal_before_the_logs_go(tmp_path: Path) -> None:
    """A green run's journal outlives its log directory: the prune gzips it whole
    to gate-journals/<run-id>.jsonl.gz first, and only then removes the logs."""
    gate = _gate_module()
    root = tmp_path / "gate-logs"
    journal = (b'{"event":"step_end","step":"a.green","ok":true,'
               b'"memory_peak_bytes":"12345"}\n{"event":"run_end"}\n')
    old = root / "run-old"
    old.mkdir(parents=True)
    (old / "journal.jsonl").write_bytes(journal)
    (old / "a.green.log").write_text("log")
    os.utime(old, (1000, 1000))
    bare = root / "run-bare"
    bare.mkdir()
    os.utime(bare, (1001, 1001))
    kept = root / "run-kept"
    kept.mkdir()
    (kept / "journal.jsonl").write_bytes(b"kept\n")
    os.utime(kept, (1002, 1002))
    # Idempotent: archiving the same run again lands the same bytes.
    assert gate.archive_gate_journal(old)
    archive = tmp_path / "gate-journals" / "run-old.jsonl.gz"
    first = archive.read_bytes()
    assert gate.archive_gate_journal(old)
    assert archive.read_bytes() == first
    assert gate.prune_gate_logs(keep=1) == 2
    assert sorted(d.name for d in root.iterdir()) == ["run-kept"]
    assert gzip.decompress(archive.read_bytes()) == journal
    # Nothing to archive is not a failure, and a kept run is not archived early.
    assert sorted(d.name for d in (tmp_path / "gate-journals").iterdir()) == ["run-old.jsonl.gz"]


def test_a_journal_that_cannot_be_archived_keeps_its_directory(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """Retention never deletes the only copy: an unwritable archive root and a
    symlinked journal both keep their directory, loudly."""
    gate = _gate_module()
    root = tmp_path / "gate-logs"
    old = root / "run-old"
    old.mkdir(parents=True)
    (old / "journal.jsonl").write_bytes(b"{}\n")
    blocked = tmp_path / "not-a-directory"
    blocked.write_text("x")
    monkeypatch.setenv("GATE_JOURNAL_ROOT", str(blocked))
    assert gate.prune_gate_logs(keep=0) == 0
    assert old.is_dir()
    assert "could not be archived" in capsys.readouterr().out
    # A journal symlink is not followed either, however readable its target is.
    monkeypatch.delenv("GATE_JOURNAL_ROOT")
    (old / "journal.jsonl").unlink()
    (tmp_path / "elsewhere.jsonl").write_bytes(b"{}\n")
    (old / "journal.jsonl").symlink_to(tmp_path / "elsewhere.jsonl")
    assert gate.prune_gate_logs(keep=0) == 0
    assert old.is_dir()
    assert "the directory stays" in capsys.readouterr().out
    assert not (tmp_path / "gate-journals" / "run-old.jsonl.gz").exists()


def test_admitted_command_gets_the_durable_profile_store_beside_the_ledger(
        tmp_path: Path) -> None:
    """The gate supplies $DAGRUN_PROFILE_DIR only when nobody chose: a caller value
    survives, and a command naming its own store gets no variable at all."""
    ledger = tmp_path / "state" / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    env.pop("DAGRUN_PROFILE_DIR", None)
    env.pop("VALIDATE_DAGRUN_FLAGS", None)
    env.pop("BOX_FLAGS", None)
    script = "import os; print('profiledir=' + os.environ.get('DAGRUN_PROFILE_DIR', '<unset>'))"

    def shown(extra_env: dict[str, str], *args: str) -> str:
        result = subprocess.run(
            [PY, str(GATE), "--", PY, "-c", script, *args],
            env={**env, **extra_env}, capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stdout
        return next(line.split("=", 1)[1] for line in result.stdout.splitlines()
                    if line.startswith("profiledir="))

    assert shown({}) == str(tmp_path / "state" / "profiles")
    assert shown({"DAGRUN_PROFILE_DIR": "/caller/store"}) == "/caller/store"
    assert shown({}, "--perf-dir", "/caller/store") == "<unset>"


def test_profile_default_respects_choices_it_can_see(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    gate = _gate_module()
    monkeypatch.delenv("DAGRUN_PROFILE_DIR", raising=False)
    monkeypatch.delenv("VALIDATE_DAGRUN_FLAGS", raising=False)
    monkeypatch.delenv("BOX_FLAGS", raising=False)
    ledger = str(tmp_path / "state" / "ledger.jsonl")
    durable = {"DAGRUN_PROFILE_DIR": str(tmp_path / "state" / "profiles")}
    assert gate._profile_environment(["validate.py"], ledger) == durable
    # Feedback off is not profiling off: the store still gets written.
    assert gate._profile_environment(["dagrun", "run", "--no-profile-feedback"], ledger) == durable
    for command in (["dagrun", "run", "--perf-dir=/x"], ["dagrun", "run", "--no-profile"],
                    ["/bin/sh", "-c", "dagrun run --perf-dir /x"]):
        assert gate._profile_environment(command, ledger) == {}, command
    monkeypatch.setenv("VALIDATE_DAGRUN_FLAGS", "--keep-going --perf-dir /x")
    assert gate._profile_environment(["validate.py"], ledger) == {}
@pytest.mark.parametrize("raw", ["nan", "inf", "-inf", "-2", "lots"])
def test_gate_memory_need_refuses_non_finite(tmp_path: Path, raw: str) -> None:
    """#2062 follow-up: GATE_MEMORY_NEED_GIB / MemoryMax / --memory-need-gib
    values that are not finite numbers refuse instead of weakening
    the floor (nan) or blocking forever (inf)."""
    gate = _gate_module()
    args = type("A", (), {"memory_need_gib": raw, "ledger": None})()
    with pytest.raises(ValueError):
        gate.memory_need_gib(args, "heavy")


def _peaks_ledger(tmp_path: Path, rows: list[dict[str, float | None]]) -> Path:
    ledger = tmp_path / "peaks-ledger.jsonl"
    ledger.write_text("".join(json.dumps(row) + "\n" for row in rows))
    return ledger


def test_measured_need_decays_and_never_reads_recorded_needs(tmp_path: Path) -> None:
    """#2062 decay: needs gate.py recorded are never read back; only
    measured peaks, in a bounded recent window, feed the estimate."""
    gate = _gate_module()
    giant_need: list[dict[str, float | None]] = [{"memory_need_gib": 900.0, "memory_peak_gib": None}]
    args = type("A", (), {"memory_need_gib": None,
                          "ledger": str(_peaks_ledger(tmp_path, giant_need))})()
    need, source = gate.memory_need_gib(args, "light")
    assert need == 8.0 and "cold-start" in source  # the 900 GiB need is ignored
    ten: float | None = 10.0
    rows: list[dict[str, float | None]] = [{"memory_peak_gib": 100.0}]
    rows += [{"memory_peak_gib": ten} for _ in range(60)]
    args = type("A", (), {"memory_need_gib": None,
                          "ledger": str(_peaks_ledger(tmp_path, rows))})()
    need, source = gate.memory_need_gib(args, "heavy")
    # The old 100 GiB peak scrolled out of the last-50 window; p90 of 10s.
    assert need == 10.0 and "recent window" in source


def test_measured_need_capped_at_half_of_memtotal(tmp_path: Path) -> None:
    gate = _gate_module()
    five_hundred: float | None = 500.0
    rows: list[dict[str, float | None]] = [{"memory_peak_gib": five_hundred} for _ in range(5)]
    args = type("A", (), {"memory_need_gib": None,
                          "ledger": str(_peaks_ledger(tmp_path, rows))})()
    need, _source = gate.memory_need_gib(args, "heavy")
    # The fixture meminfo totals 200 GiB, so the cap is 100 GiB.
    assert need == 100.0


def test_a_need_that_can_never_fit_admits_with_a_warning(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#2062: need > MemTotal - floor must not wait forever."""
    gate = _gate_module()
    (tmp_path / "memory-floor.toml").write_text("poll_s = 0.05\n")
    _meminfo_file(tmp_path, 200.0, 190.0)
    monkeypatch.setenv("MEMORY_FLOOR_CONFIG", str(tmp_path / "memory-floor.toml"))
    waited, ever = gate._wait_memory_floor("heavy", 500.0, "test", 0.05)
    assert waited < 5 and ever is False
    assert "can never be admitted; starting anyway" in capsys.readouterr().out


def _known_red_file(tmp_path: Path, body: str) -> Path:
    path = tmp_path / "known-red.toml"
    path.write_text(body if "version" in body else "version = 2\n" + body)
    return path


def _entry(step: str, issue: str = "#1", expires: str = "2026-12-10", **fields: object) -> str:
    """One [[known-red]] entry; `fields` are written as TOML (strings single-quoted, so a
    regular expression needs no escaping; lists and booleans as TOML)."""
    lines = [f'step = "{step}"', f'issue = "{issue}"', f'expires = "{expires}"',
             'main_control = "main-tip gate row 1"']
    for key, value in fields.items():
        if isinstance(value, bool):
            lines.append(f"{key} = {'true' if value else 'false'}")
        elif isinstance(value, list):
            lines.append(f"{key} = [" + ", ".join(f"'{one}'" for one in value) + "]")
        else:
            lines.append(f"{key} = '{value}'")
    return "[[known-red]]\n" + "\n".join(lines) + "\n"


def _step_logs(tmp_path: Path, logs: dict[str, str]) -> Path:
    """A run's log directory holding `logs` as step logs, under dagrun's file names."""
    gate = _gate_module()
    directory = tmp_path / "run-logs"
    directory.mkdir(exist_ok=True)
    for step, text in logs.items():
        (directory / gate.dagrun_log_name(step)).write_text(text)
    return directory


def _journal(logs: Path, step: str, cpu_timed_out: str, culprit: str = "",
             in_flight: tuple[str, ...] = (), count: bool = True) -> None:
    """The run journal: a non-object line, the step's cpu_timeout boundary event (when it timed
    out) and its step_end."""
    lines = ["[1, 2]"]
    if cpu_timed_out == "true":
        event: dict[str, str] = {"event": "cpu_timeout", "step": step, "culprit_test": culprit,
                                 "in_flight_tests": ",".join(f"{t}@12.5s" for t in in_flight)}
        if count:
            event["in_flight_count"] = str(len(in_flight))
        lines.append(json.dumps(event))
    lines.append(json.dumps({"event": "step_end", "step": step, "ok": False,
                             "cpu_timed_out": cpu_timed_out, "cpu_limit_s": "1200"}))
    (logs / "journal.jsonl").write_text("\n".join(lines) + "\n")


@pytest.fixture
def known_red_today(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("GATE_KNOWN_RED_TODAY", "2026-12-01")


# Real shapes, copied verbatim from kept gate evidence (2026-11-28 to 12-01): test names and
# assertion texts only.
# rust.agentctl.test through case_timings run-cargo: a failed ##TEST-END near the top of a log of
# several hundred kilobytes, and its failure block at the end.
_TMUX = "tmux_lifecycle/tmux_lifecycle::tmux_unknown_harness_pins_actual_foreground_program"
_RUST_PASSING = "".join(
    f"##TEST-START agentctl/agentctl::worker_reset::tests::case_{n}\n"
    f"##TEST-END agentctl/agentctl::worker_reset::tests::case_{n} ok\n" for n in range(2200))
_RUST_FAILED_LOG = (
    f"##TEST-START {_TMUX}\n##TEST-END {_TMUX} failed\n" + _RUST_PASSING
    + f"{_TMUX}:\n\nthread 'tmux_unknown_harness_pins_actual_foreground_program' (593092) panicked at "
    "agentctl/tests/tmux_lifecycle.rs:700:5:\nassertion failed: created.status.success()\n"
    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\n"
    "case-timings run-cargo: 3267 case(s), 3264 passed, 1 failed across 29 test binar(ies)\n")
_TMUX_SIGNATURE = r"assertion failed: created\.status\.success\(\)"
# rust.merge-queue.test killed by its CPU limit: one test failed, another left in flight, no
# summary (the kill came first).
_MQ_CULPRIT = "cli_pipeline/cli_pipeline::first_batch_validates_before_completed_plan_is_consumed"
_MQ_KILLED = (
    "##TEST-START cli_run/cli_run::command_driver_with_batches_allowed_lands_the_batch\n"
    "##TEST-END cli_run/cli_run::batch_gate_below_the_rate_forces_width_one ok\n"
    "##TEST-END cli_run/cli_run::adaptive_window_grows_on_landings_and_halves_on_a_red_that_timed_out failed\n"
    "##TEST-END cli_run/cli_run::command_driver_with_batches_allowed_lands_the_batch ok\n"
    + _RUST_PASSING + f"##TEST-START {_MQ_CULPRIT}\n")
# A browser walk's failure (vibe-talk.check.search-unmatched-browser).
_WALK = ("  File \"tests/search_unmatched_browser.py\", line 609, in walk_desk\n"
         "Traceback (most recent call last):\n"
         "AssertionError: desk: All channels did not interleave the other channel's hit\n")
_WALK_SIGNATURE = "All channels did not interleave the other channel"


def test_known_red_test_form_matches_inside_the_failing_tests_own_block(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    """#2536: a test form names its exact failing test ids; the whole log is read (a failed
    ##TEST-END hundreds of kilobytes above the end still counts), every failing test must be
    named, nothing else may fail, and the signature must match inside each failing test's own
    block, not anywhere in the log."""
    gate = _gate_module()
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, _entry(
        "rust.agentctl.test", "#2477", tests=[_TMUX], signature=_TMUX_SIGNATURE))))
    assert len(_RUST_FAILED_LOG) > 200_000

    def decide(text: str) -> dict[str, str]:
        logs = _step_logs(tmp_path, {"rust.agentctl.test": text})
        verdict: dict[str, str] = gate.known_red_decide({"rust.agentctl.test"}, log_dir=logs).match[
            "rust.agentctl.test"]
        return verdict

    assert decide(_RUST_FAILED_LOG) == {"verdict": "matched", "issue": "#2477"}
    other = "##TEST-END agentctl/agentctl::revive::tests::new_regression failed\n" + _RUST_FAILED_LOG
    assert "new_regression" in decide(other)["line"]
    # The signature in a passing test's output, not in the failing test's block, is not enough.
    elsewhere = _RUST_FAILED_LOG.replace("assertion failed: created.status.success()",
                                         "assertion failed: a different check") \
        .replace(_RUST_PASSING, "assertion failed: created.status.success() (printed by a passing test)\n"
                 + _RUST_PASSING)
    assert decide(elsewhere)["verdict"] == "new-signature"
    # A failing test with no block of its own is not covered.
    assert decide(_RUST_FAILED_LOG.split(f"{_TMUX}:\n")[0])["verdict"] == "new-signature"


def test_known_red_two_entries_for_one_step_pick_the_one_that_covers_the_failure(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    """#2536: one step may be listed for several forms; the issue of the entry that covers the
    failure labels it."""
    gate = _gate_module()
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, (
        _entry("rust.agentctl.test", "#2401", tests=["agentctl/agentctl::revive::tests::slow"],
               signature="the revive never finished")
        + _entry("rust.agentctl.test", "#2477", tests=[_TMUX], signature=_TMUX_SIGNATURE)))))
    logs = _step_logs(tmp_path, {"rust.agentctl.test": _RUST_FAILED_LOG})
    assert gate.known_red_decide({"rust.agentctl.test"}, log_dir=logs).match["rust.agentctl.test"] \
        == {"verdict": "matched", "issue": "#2477"}


def test_known_red_cpu_timeout_form_is_matched_in_the_journal_and_reads_the_whole_log(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    """#2536: a CPU-timeout form matches the run journal: cpu_timed_out, a culprit string-equal
    to the entry's, at most one test in flight (or only the culprit), a known in-flight count;
    and the WHOLE log shows no failure, so a test that failed before the kill, far above the end,
    is not excused. Text in the log never stands in for the journal."""
    gate = _gate_module()
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, _entry(
        "rust.merge-queue.test", "#2458", cpu_timeout=True, culprit=_MQ_CULPRIT))))

    def decide(text: str, *journal: object, **options: bool) -> list[str]:
        logs = _step_logs(tmp_path, {"rust.merge-queue.test": text})
        _journal(logs, "rust.merge-queue.test", *journal, **options)  # type: ignore[arg-type]
        known: list[str] = gate.known_red_decide({"rust.merge-queue.test"}, log_dir=logs).known
        return known

    clean = _MQ_KILLED.replace(" failed\n", " ok\n")
    assert decide(clean, "true", _MQ_CULPRIT, (_MQ_CULPRIT,)) == ["rust.merge-queue.test"]
    assert decide(_MQ_KILLED, "true", _MQ_CULPRIT, (_MQ_CULPRIT,)) == []
    assert decide(clean + "CPU-TIMEOUT >2400s cpu\n", "false") == []
    assert decide(clean, "true", "x/" + _MQ_CULPRIT, ("x/" + _MQ_CULPRIT,)) == []
    assert decide(clean, "true", _MQ_CULPRIT, (_MQ_CULPRIT, "cli_run/cli_run::other")) == []
    assert decide(clean, "true", _MQ_CULPRIT, (_MQ_CULPRIT,), count=False) == []


def test_known_red_walk_form_matches_only_the_walks_final_error(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    """#2536: a walk form (no_tests, only on -browser and vibe-talk.shots.* steps) covers a log
    with no test boundaries and exactly one walk failure, whose FINAL error line its signature
    matches; a signature found elsewhere in the log is not enough."""
    gate = _gate_module()
    step = "vibe-talk.check.search-unmatched-browser"
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, _entry(
        step, "#2650", no_tests=True, signature=_WALK_SIGNATURE))))

    def known(text: str) -> list[str]:
        result: list[str] = gate.known_red_decide({step}, log_dir=_step_logs(tmp_path, {step: text})).known
        return result

    assert known(_WALK) == [step]
    assert known(f"note: {_WALK_SIGNATURE} was logged earlier\nTraceback (most recent call last):\n"
                 "AssertionError: desk: the steps back brought nothing older\n") == []
    assert known(_WALK_SIGNATURE + " appears, but nothing failed\n") == []
    assert known(_WALK + _WALK) == []
    assert known(_WALK + "##TEST-END crate/t::x failed\n") == []


@pytest.mark.parametrize(("body", "named"), [
    (_entry("rust.*.test", tests=["a::b::c_d_e_f_g"], signature="the collision was not observed"),
     "not a glob"),
    (_entry("rust.merge-queue.test", tests=["cli_donor/cli_donor::*"],
            signature="the collision was not observed"), "not globs"),
    (_entry("rust.merge-queue.test", signature="the collision was not observed"), "needs tests"),
    (_entry("rust.dagrun.test", no_tests=True, signature="the collision was not observed"),
     "only for a browser walk"),
    (_entry("vibe-talk.check.x-browser", no_tests=True, signature="raise SystemExit"),
     "passing runs"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature="##TEST-START "),
     "passing runs"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature="zzzzzzzzzzzz|#"),
     "alternation"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature="short form"), "literal text"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature="AssertionError: assert"),
     "different steps"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature=r"(?:xyzxyzxyzxyz)?"),
     "matches"),
    (_entry("rust.merge-queue.test", tests=["a::b::c_d_e_f_g"], signature="unclosed (group of text"),
     "not a regular expression"),
    (_entry("rust.merge-queue.test", cpu_timeout=True), "needs culprit"),
    (_entry("rust.merge-queue.test", cpu_timeout=True, culprit=_MQ_CULPRIT,
            signature="the collision was not observed"), "no signature"),
    ('[[known-red]]\nstep = "s-browser"\nissue = "#1"\nexpires = "2026-12-10"\nno_tests = true\n'
     "signature = 'the collision was not observed'\n", "needs main_control"),
    (_entry("s-browser", expires="2026-12-16", no_tests=True, signature="the collision was not observed"),
     "more than 14 days ahead"),
])
def test_known_red_list_with_a_bad_entry_labels_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None, body: str, named: str) -> None:
    """#2536: the loader refuses every bypass the cold checks found (a step glob, a test glob, a
    test form without tests, a walk form on a non-walk step, a signature matching passing runs,
    alternation, a short literal, one matching several steps' failures) and every incomplete
    entry; the whole list then labels nothing, and the problem names the entry."""
    gate = _gate_module()
    good = _entry("vibe-talk.check.search-unmatched-browser", "#2650", no_tests=True, signature=_WALK_SIGNATURE)
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, good + body)))
    step = "vibe-talk.check.search-unmatched-browser"
    verdict = gate.known_red_decide({step}, log_dir=_step_logs(tmp_path, {step: _WALK}))
    assert verdict.known == [] and verdict.match == {}
    assert verdict.problem and named in verdict.problem, verdict.problem
    assert gate.known_red_entries()[0] == []


def test_known_red_lists_without_entries_or_with_several_signatures(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    gate = _gate_module()
    step = "vibe-talk.check.search-unmatched-browser"
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, "# header\nversion = 2\n")))
    verdict = gate.known_red_decide({step}, log_dir=_step_logs(tmp_path, {step: _WALK}))
    assert (verdict.known, verdict.unknown, verdict.match, verdict.problem) == ([], [step], {}, None)
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, _entry(
        step, "#2650", no_tests=True, signature=["some other walk form here", _WALK_SIGNATURE]))))
    assert gate.known_red_decide({step}, log_dir=_step_logs(tmp_path, {step: _WALK})).known == [step]


def test_known_red_expired_unlisted_and_unreadable_steps_are_never_known(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, known_red_today: None) -> None:
    gate = _gate_module()
    walk = "vibe-talk.check.search-unmatched-browser"
    monkeypatch.setenv("GATE_KNOWN_RED", str(_known_red_file(tmp_path, (
        _entry(walk, "#2650", no_tests=True, signature=_WALK_SIGNATURE)
        + _entry("vibe-talk.check.old-browser", "#3", expires="2026-11-30", no_tests=True,
                 signature=_WALK_SIGNATURE)))))
    logs = _step_logs(tmp_path, {walk: _WALK, "vibe-talk.check.old-browser": _WALK, "other.step": "boom\n"})
    verdict = gate.known_red_decide({walk, "vibe-talk.check.old-browser", "other.step"}, log_dir=logs)
    assert verdict.known == [walk] and verdict.expired == ["vibe-talk.check.old-browser"]
    assert "other.step" not in verdict.match
    assert gate.known_red_split({walk, "other.step"}, log_dir=logs) == ([walk], ["other.step"], [])
    assert gate.known_red_decide({walk}).match == {walk: {"verdict": "no-text"}}


def test_known_red_reads_node_unittest_and_killed_pytest_shapes() -> None:
    """The failing-test reading of every runner shape: node's spec header "✖ failing tests:" is
    not a test; unittest's "FAILED (failures=N)" is a count and its tracebacks belong to its
    blocks; a pytest run killed mid-way names its failures in progress lines; two real lines that
    are not tests (dagrun's cgroup refusal, a walk's own FAIL line) are not read as tests."""
    gate = _gate_module()
    node = gate._failures("✖ timeline renders its rows (12.3ms)\nℹ fail 1\n✖ failing tests:\n\n"
                          "✖ timeline renders its rows (12.3ms)\n")
    assert node.named == {"timeline renders its rows"} and node.unattributed == []
    unit = gate._failures("FAIL: test_reload (pkg.tests.test_config.ConfigTest.test_reload)\n"
                          "Traceback (most recent call last):\n  AssertionError: x\n\nFAILED (failures=1)\n")
    assert unit.named == {"test_reload (pkg.tests.test_config.ConfigTest.test_reload)"}
    assert unit.unattributed == []
    assert gate._failures("FAIL: a (p.T.a)\nTraceback (most recent call last):\nFAILED (failures=1, errors=1)\n"
                          ).unattributed != []
    killed = gate._failures("tests/test_slow.py::test_first PASSED                          [ 10%]\n"
                            "tests/test_slow.py::test_new_regression FAILED                 [ 20%]\n"
                            "tests/test_slow.py::test_waits_for_the_daemon\n")
    assert killed.named == {"tests/test_slow.py::test_new_regression"}
    assert gate._failures("ERROR: step could not join its dagrun cgroup; refusing uncontained run\n"
                          "FAIL: typing a search moved the row being read:\n").named == set()
    blocks = gate._failure_blocks(
        "=================================== FAILURES ===================================\n"
        "____________________________ test_new_regression _____________________________\n"
        "E   AssertionError: the daemon never answered\n"
        "=========================== short test summary info ============================\n")
    assert "the daemon never answered" in blocks["test_new_regression"]


def test_known_red_test_end_agrees_with_dagruns_recogniser() -> None:
    """gate.py's failing-test parse follows dagrun's test-boundary recogniser on the shapes both
    read, so a step's failures and its culprit come from the same reading."""
    gate = _gate_module()
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    try:
        from dagrun import attribution
    finally:
        sys.path.pop(0)
    for line in ("##TEST-END cli_run/cli_run::a_test failed", "##TEST-END crate/t::b ok",
                 "test plan::tests::adds ... FAILED", "test src/lib.rs - plan::Plan (line 41) ... ok",
                 "test that it works ... done", "tests/x.py::test_y FAILED", "tests/x.py::test_y PASSED",
                 "not ok 3 - timeline renders", "ok 4 - timeline scrolls"):
        event = attribution.recognize(line)
        mine = gate._test_end(line)
        theirs = None if event is None or event.kind != "end" else (event.name, event.verdict)
        assert mine == theirs, (line, mine, theirs)


def test_only_known_red_gate_row_is_labelled(tmp_path: Path) -> None:
    """#2114 + #2536 end to end: a gate whose only failure is a listed walk failing in its listed
    form is labelled only-known-red in the ledger and its own output, with the labelling issue in
    known_red_match; the same step failing in a new form is not, and the gate names it."""
    step = "vibe-talk.check.search-unmatched-browser"
    _known_red_file(tmp_path, _entry(step, "#2650", expires="2999-01-01", no_tests=True,
                                     signature=_WALK_SIGNATURE))
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger), "GATE_KNOWN_RED_TODAY": "2998-12-25"}

    def gate_failing(text: str) -> subprocess.CompletedProcess[str]:
        script = ("import os, pathlib; d = pathlib.Path(os.environ['DAGRUN_LOG_DIR']); "
                  "d.mkdir(parents=True, exist_ok=True); "
                  f"(d / '{step}.log').write_text({text!r}); "
                  f"print('[{step}] ✗ FAIL y'); print('validate: FAILED'); raise SystemExit(3)")
        return subprocess.run([PY, str(GATE), "--", PY, "-c", script],
                              env=env, capture_output=True, text=True)

    bad = gate_failing(_WALK)
    assert bad.returncode == 3, bad.stdout
    assert "ONLY known-red steps failed" in bad.stdout
    row = [json.loads(line) for line in ledger.read_text().splitlines()][-1]
    assert row["known_red_steps"] == [step] and row["only_known_red"] is True
    assert row["known_red_match"] == {step: {"verdict": "matched", "issue": "#2650"}}
    new = gate_failing("Traceback (most recent call last):\nAssertionError: something else entirely\n")
    assert "ONLY known-red" not in new.stdout
    assert f"{step} is on the known-red list but failed in a NEW form" in new.stdout
    row = [json.loads(line) for line in ledger.read_text().splitlines()][-1]
    assert row["known_red_steps"] == [] and row["only_known_red"] is False
    assert row["known_red_match"][step]["verdict"] == "new-signature"
    worse = subprocess.run(
        [PY, str(GATE), "--", PY, "-c",
         "print('[z.step] ✗ FAIL y'); print('validate: FAILED'); raise SystemExit(3)"],
        env=env, capture_output=True, text=True)
    assert worse.returncode == 3
    row = [json.loads(line) for line in ledger.read_text().splitlines()][-1]
    assert row["known_red_steps"] == [] and row["only_known_red"] is False


def test_a_real_dagrun_step_fills_the_kept_log_directory(tmp_path: Path) -> None:
    """#2078 regression (2026-11-23): the recorded log_path must
    actually hold the step's log after a real dagrun run through a
    gate — dagrun refuses a pre-created evidence directory, so the
    gate must leave creation to it."""
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    repo = Path(GATE).parents[1]
    # Hosted CI skips cgroup scope setup by policy and dagrun then
    # refuses to run unboxed unless told; mirror the workflow flag
    # there only, so local runs stay strict.
    unboxed = ["--allow-cgroup-failure"] if env.get("GITHUB_ACTIONS") else []
    result = subprocess.run(
        [PY, str(GATE), "--rerun", "--", str(repo / "common/bin/dagrun"), "run",
         "--dag", "validation.dag.yaml", "--keep-going", *unboxed,
         "--selected", "repository.hygiene.site"],
        env=env, capture_output=True, text=True, timeout=300, cwd=repo)
    assert result.returncode == 0, result.stdout[-2000:]
    rows = [json.loads(line) for line in ledger.read_text().splitlines()]
    log_dir = Path(rows[-1]["log_path"])
    assert (log_dir / "repository.hygiene.site.log").is_file()


# ------------------------------- state files published whole (#1954)


class _MidWritePause:
    """Pause one state-file write halfway, in one writer thread (#1954).

    It covers both ways a gate.py can write a state file: Path.write_text
    straight at the final name, and os.write into a file that is renamed
    into place. The first write the armed thread makes stops after half its
    bytes, sets `paused`, and continues only once the test sets `resume`;
    every other write, in any thread, goes straight through."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch) -> None:
        self.writer: int | None = None
        self.paused = threading.Event()
        self.resume = threading.Event()
        self.hits = 0
        real_write = os.write
        real_write_text = Path.write_text
        seam = self

        def write(fd: int, data: bytes | memoryview) -> int:
            if not seam._armed():
                return real_write(fd, data)
            view = memoryview(data)
            done = real_write(fd, view[:max(1, len(view) // 2)])
            seam._pause()
            return done

        def write_text(path: Path, data: str, *args: object, **kwargs: object) -> int:
            if not seam._armed():
                return real_write_text(path, data, *args, **kwargs)  # type: ignore[arg-type]
            half = len(data) // 2
            with open(path, "w") as handle:
                handle.write(data[:half])
                handle.flush()
                seam._pause()
                handle.write(data[half:])
            return len(data)

        monkeypatch.setattr(os, "write", write)
        monkeypatch.setattr(Path, "write_text", write_text)

    def _armed(self) -> bool:
        return self.writer == threading.get_ident() and self.hits == 0

    def _pause(self) -> None:
        self.hits += 1
        self.paused.set()
        # A hang guard only: the test sets `resume` as soon as it has read.
        if not self.resume.wait(120):
            raise AssertionError("the paused write was never resumed")

    def run(self, action: Callable[[], object]) -> tuple[threading.Thread, list[object]]:
        """Start `action` in an armed writer thread; return it and its result box."""
        box: list[object] = []

        def body() -> None:
            self.writer = threading.get_ident()
            box.append(action())

        thread = threading.Thread(target=body, daemon=True)
        thread.start()
        return thread, box


def _raw_tickets(queue: Path) -> tuple[list[dict[str, object]], list[tuple[str, str]]]:
    """Every queue file as a strict outside reader sees it: whole tickets,
    and (name, body) of any that is not whole JSON."""
    whole: list[dict[str, object]] = []
    partial: list[tuple[str, str]] = []
    for path in sorted(queue.glob("*.json")):
        try:
            text = path.read_text()
        except FileNotFoundError:
            continue
        try:
            whole.append(json.loads(text))
        except ValueError:
            partial.append((path.name, text))
    return whole, partial


def test_a_reader_racing_a_paused_ticket_write_never_sees_a_partial_ticket(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1954: while the enqueue's write is stopped halfway, neither a strict
    outside reader nor gate.py's own lock-free reader sees a partial ticket;
    once it finishes, the whole ticket is there."""
    gate = _gate_module()
    root = tmp_path / "admission"
    writer = gate.Admission(root, 2)
    reader = gate.Admission(root, 2)
    seam = _MidWritePause(monkeypatch)
    queued: list[tuple[str, Path]] = []
    thread, _box = seam.run(lambda: queued.append(writer.enqueue("shared", ["true"])))
    try:
        assert seam.paused.wait(120), "the enqueue never wrote its ticket"
        whole, partial = _raw_tickets(root / "queue")
        assert partial == [], f"a reader saw a partial ticket mid-write: {partial}"
        assert whole == []
        assert reader.tickets() == []
    finally:
        seam.resume.set()
        thread.join(120)
    assert not thread.is_alive()
    [(run_id, path)] = queued
    whole, partial = _raw_tickets(root / "queue")
    assert partial == [] and [ticket["id"] for ticket in whole] == [run_id]
    assert sorted(item.name for item in (root / "queue").iterdir()) == [path.name]


def test_a_reader_racing_a_paused_ticket_rewrite_sees_the_old_ticket(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1954: rewriting a queued ticket (its defer_waiting) in place would
    show readers an empty or half file; published whole, they see the old
    ticket until the new one replaces it."""
    gate = _gate_module()
    root = tmp_path / "admission"
    writer = gate.Admission(root, 2)
    reader = gate.Admission(root, 2)
    run_id, _path = writer.enqueue("shared", ["true"])
    seam = _MidWritePause(monkeypatch)
    thread, _box = seam.run(lambda: writer.set_defer_waiting(run_id, ["unit busy.service"]))
    try:
        assert seam.paused.wait(120), "the rewrite never wrote the ticket"
        whole, partial = _raw_tickets(root / "queue")
        assert partial == [], f"a reader saw a partial ticket mid-rewrite: {partial}"
        assert [ticket["defer_waiting"] for ticket in whole] == [[]]
        assert [data["defer_waiting"] for _, data in reader.tickets()] == [[]]
    finally:
        seam.resume.set()
        thread.join(120)
    assert not thread.is_alive()
    whole, partial = _raw_tickets(root / "queue")
    assert partial == [] and [t["defer_waiting"] for t in whole] == [["unit busy.service"]]


def test_a_reader_polling_the_queue_during_many_enqueues_sees_only_whole_tickets(
        tmp_path: Path) -> None:
    """#1954 acceptance: a strict reader reads the queue over and over while
    another thread enqueues many tickets; it never meets a partial one, and
    the order of the files is the enqueue order."""
    gate = _gate_module()
    root = tmp_path / "admission"
    writer = gate.Admission(root, 2)
    ids: list[str] = []
    done = threading.Event()

    def enqueue_all() -> None:
        try:
            for _ in range(30):
                ids.append(writer.enqueue("shared", ["true"])[0])
        finally:
            done.set()

    thread = threading.Thread(target=enqueue_all, daemon=True)
    thread.start()
    passes = 0
    while not done.is_set() or passes == 0:
        _whole, partial = _raw_tickets(root / "queue")
        assert partial == [], f"pass {passes}: partial ticket {partial}"
        passes += 1
    thread.join(120)
    whole, partial = _raw_tickets(root / "queue")
    assert partial == [] and [ticket["id"] for ticket in whole] == ids
    assert not [p.name for p in (root / "queue").iterdir() if not p.name.endswith(".json")]


def test_a_lock_free_reader_rereads_an_empty_ticket_until_it_is_whole(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#1954: an empty ticket from a writer that writes in place (another
    lane's gate.py may be any version) is re-read, not taken as no ticket."""
    gate = _gate_module()
    root = tmp_path / "admission"
    reader = gate.Admission(root, 2)
    late = root / "queue" / "100-late.json"
    late.write_text("")
    ticket = {"id": "100-late", "pid": os.getpid(), "class": "shared", "queued_at": 0,
              "command": [], "rerun": False}
    pauses: list[int] = []

    def writer_finishes() -> None:
        pauses.append(1)
        late.write_text(json.dumps(ticket))

    monkeypatch.setattr(gate, "_settle_pause", writer_finishes, raising=False)
    assert [str(data["id"]) for _, data in reader.tickets()] == ["100-late"]
    assert len(pauses) == 1
    assert "#1954" not in capsys.readouterr().err


def test_a_lock_free_reader_leaves_out_a_ticket_that_stays_empty_and_names_it(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#1954: a ticket still empty after the bounded re-reads is left out of
    this pass with a note naming it; one that vanishes mid-read is simply
    absent; the whole ticket beside them is listed."""
    gate = _gate_module()
    root = tmp_path / "admission"
    reader = gate.Admission(root, 2)
    queue = root / "queue"
    (queue / "100-empty.json").write_text("")
    (queue / "200-whole.json").write_text(json.dumps(
        {"id": "200-whole", "pid": os.getpid(), "class": "shared", "queued_at": 0,
         "command": [], "rerun": False}))
    pauses: list[int] = []
    monkeypatch.setattr(gate, "_settle_pause", lambda: pauses.append(1), raising=False)
    assert [str(data["id"]) for _, data in reader.tickets()] == ["200-whole"]
    assert len(pauses) == gate.ADMISSION_SETTLE_READS - 1
    err = capsys.readouterr().err
    assert "100-empty.json" in err and "empty" in err and "(#1954)" in err
    assert "200-whole" not in err

    gone = queue / "300-gone.json"
    gone.write_text('{"id": "300-go')
    (queue / "100-empty.json").unlink()
    monkeypatch.setattr(gate, "_settle_pause", lambda: gone.unlink(), raising=False)
    assert [str(data["id"]) for _, data in reader.tickets()] == ["200-whole"]
    assert "#1954" not in capsys.readouterr().err


def test_a_torn_hold_file_is_reread_and_never_taken_for_no_hold(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1954: hold readers take no lock; a hold.json caught mid-write must
    not read as "no hold", or a waiting gate proceeds past the hold."""
    gate = _gate_module()
    root = tmp_path / "admission"
    root.mkdir()
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(root))
    hold = {"until": 4102444800.0, "reason": "measurement window", "set_at": 1.0}
    text = json.dumps(hold)
    (root / "hold.json").write_text(text[: len(text) // 2])
    monkeypatch.setattr(gate, "_settle_pause",
                        lambda: (root / "hold.json").write_text(text), raising=False)
    active = gate.active_hold(now=1000.0)
    assert active is not None and active["reason"] == "measurement window"


def test_the_reap_removes_interrupted_writes_and_dead_writers_temporaries(
        tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    """#1954: under the admission lock no write is in progress, so an empty
    ticket is an interrupted write: removed, with a note. A temporary file
    is removed once its writer is gone and kept while it lives."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    queue = root / "queue"
    (queue / "100-torn.json").write_text("")
    dead = queue / ".200-x.json.99999999.0123abcd.tmp"
    live = queue / f".300-y.json.{os.getpid()}.0123abcd.tmp"
    stray = root / ".hold.json.99999999.89abcdef.tmp"
    for path in (dead, live, stray):
        path.write_text("{")
    adm._locked()
    try:
        adm._reap()
    finally:
        adm._unlocked()
    assert sorted(p.name for p in queue.iterdir()) == [live.name]
    assert not stray.exists()
    err = capsys.readouterr().err
    assert "removed" in err and "100-torn.json" in err and "(#1954)" in err


def test_the_reap_keeps_a_record_it_cannot_read_or_that_is_whole_json(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#1954 review: a read error (out of descriptors, EIO) says nothing about
    the record, which may be a live gate's run; removing it would free that
    gate's slot. Whole JSON of another shape is no interrupted write either.
    Both stay, each with a note; only a torn body is removed."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    live_run = root / "runs" / "100-live.json"
    live_run.write_text(json.dumps({"id": "100-live", "pid": os.getpid(), "class": "exclusive",
                                    "queued_at": 0, "command": [], "rerun": False}))
    odd = root / "queue" / "200-odd.json"
    odd.write_text("[1, 2]")
    torn = root / "queue" / "300-torn.json"
    torn.write_text('{"id": "300-to')
    real_read_bytes, real_read_text = Path.read_bytes, Path.read_text

    def out_of_descriptors(path: Path) -> None:
        raise OSError(24, "Too many open files", str(path))

    def read_bytes(path: Path) -> bytes:
        if path == live_run:
            out_of_descriptors(path)
        return real_read_bytes(path)

    def read_text(path: Path, *args: str, **kwargs: str) -> str:
        if path == live_run:
            out_of_descriptors(path)
        return real_read_text(path, *args, **kwargs)

    with monkeypatch.context() as patched:
        patched.setattr(Path, "read_bytes", read_bytes)
        patched.setattr(Path, "read_text", read_text)
        adm._locked()
        try:
            adm._reap()
        finally:
            adm._unlocked()
    assert live_run.exists(), "a record the reap could not read was removed"
    assert odd.exists() and not torn.exists()
    err = capsys.readouterr().err
    assert "100-live.json" in err and "Too many open files" in err
    assert "200-odd.json" in err and "not a JSON object" in err
    assert "removed" in err and "300-torn.json" in err


def test_a_failed_state_write_keeps_the_old_file_and_leaves_no_temporary(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1954: a write that fails (a full disk at fsync) leaves the previous
    contents in place and removes its temporary file."""
    gate = _gate_module()
    target = tmp_path / "queue" / "100-a.json"
    target.parent.mkdir()
    target.write_text('{"id": "100-a"}')

    def full_disk(fd: int) -> None:
        raise OSError(28, "No space left on device")

    with monkeypatch.context() as patched:
        patched.setattr(os, "fsync", full_disk)
        with pytest.raises(OSError):
            gate.write_state_atomic(target, '{"id": "100-a", "defer_waiting": ["x"]}')
    assert json.loads(target.read_text()) == {"id": "100-a"}
    assert sorted(p.name for p in target.parent.iterdir()) == ["100-a.json"]


def test_a_hold_file_that_stays_torn_counts_as_held_until_a_whole_write(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#1954, fail closed: a hold.json still torn after the bounded re-reads
    is a hold with no end, named in a note; only an absent file is no hold,
    and the next whole write decides again (here an expired hold: none)."""
    gate = _gate_module()
    root = tmp_path / "admission"
    root.mkdir()
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(root))
    pauses: list[int] = []
    monkeypatch.setattr(gate, "_settle_pause", lambda: pauses.append(1), raising=False)
    assert gate.active_hold(now=1000.0) is None and pauses == []
    huge = '{"until": ' + "9" * 400 + ', "reason": "past float range"}'
    for torn in ("", '{"until": 41024', "[1, 2]", '{"reason": "no end"}', huge):
        (root / "hold.json").write_text(torn)
        held = gate.active_hold(now=1000.0)
        assert held is not None, f"torn hold {torn!r} read as no hold"
        assert "unusable hold file" in str(held["reason"])
        assert gate._hold_text(held).startswith(
            "until released with `gate.py hold --release` (unusable hold file")
    assert len(pauses) == 2 * (gate.ADMISSION_SETTLE_READS - 1)  # only the two unparseable bodies
    err = capsys.readouterr().err
    assert "counted as a hold until released" in err and "hold.json" in err and "(#1954)" in err
    (root / "hold.json").write_text(json.dumps({"until": 1.0, "reason": "over", "set_at": 0}))
    assert gate.active_hold(now=1000.0) is None
    assert not (root / "hold.json").exists()  # the expired hold is reaped as before


def test_a_gate_refuses_past_a_torn_hold_and_admits_after_a_whole_write(tmp_path: Path) -> None:
    """#1954, end to end: with a torn hold.json a --no-wait-hold gate refuses
    (exit 79) instead of proceeding past the hold; once a whole, expired
    hold replaces it, the same gate runs."""
    state = tmp_path / "admission"
    state.mkdir(parents=True)
    (state / "hold.json").write_text('{"until": 2999')
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": "true"}
    env.pop("GATE_HOLD_NOW", None)
    refused = subprocess.run([PY, str(GATE), "--no-wait-hold", "--", PY, "-c", "pass"],
                             env=env, capture_output=True, text=True, timeout=120)
    assert refused.returncode == 79, refused.stdout + refused.stderr
    assert "unusable hold file" in refused.stdout
    assert "gate.py hold --release" in refused.stdout
    assert "hold.json" in refused.stderr and "(#1954)" in refused.stderr
    (state / "hold.json").write_text(json.dumps({"until": 1, "reason": "over", "set_at": 0}))
    admitted = subprocess.run([PY, str(GATE), "--no-wait-hold", "--", PY, "-c", "pass"],
                              env=env, capture_output=True, text=True, timeout=120)
    assert admitted.returncode == 0, admitted.stdout + admitted.stderr


def test_a_measurement_hold_removed_mid_listing_is_absent_and_a_torn_one_is_reread(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1954: a declaration that vanishes between the listing and the read
    is a hold being removed, not a malformed hold that defers; one caught
    mid-write is re-read until whole."""
    gate = _gate_module()
    shared = tmp_path / "shared"
    _shared_hold(shared, "live")
    whole = (shared / "live.json").read_text()
    (shared / "live.json").write_text(whole[: len(whole) // 2])
    monkeypatch.setattr(gate, "_settle_pause",
                        lambda: (shared / "live.json").write_text(whole), raising=False)
    _blockers, findings = gate.evaluate_measurement_holds(str(shared), _NOW, shared=True)
    assert [f.status for f in findings] != ["malformed"], findings
    assert [f.name for f in findings] == ["live"]
    (shared / "gone.json").write_text("{")
    monkeypatch.setattr(gate, "_settle_pause",
                        lambda: (shared / "gone.json").unlink(), raising=False)
    _blockers, findings = gate.evaluate_measurement_holds(str(shared), _NOW, shared=True)
    assert [f.name for f in findings] == ["live"], findings


# ------------------------- unusable run records block grants (#2660)


def test_a_run_record_that_cannot_be_read_blocks_every_grant_until_it_reads(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> None:
    """#2660: a runs/ record this process cannot read (out of descriptors)
    may be a live gate's slot, even an exclusive one; leaving it out of the
    count would admit a gate beside it. No grant until it reads again."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    record = root / "runs" / "100-live.json"
    record.write_text(json.dumps({"id": "100-live", "pid": os.getpid(), "class": "shared",
                                  "queued_at": 0, "command": [], "rerun": False}))
    _ticket(root, "200-mine", 0)
    real_read_bytes, real_read_text = Path.read_bytes, Path.read_text

    def failing(path: Path) -> None:
        raise OSError(24, "Too many open files", str(path))

    def read_bytes(path: Path) -> bytes:
        if path == record:
            failing(path)
        return real_read_bytes(path)

    def read_text(path: Path, *args: str, **kwargs: str) -> str:
        if path == record:
            failing(path)
        return real_read_text(path, *args, **kwargs)

    for cls in ("shared", "exclusive"):
        with monkeypatch.context() as patched:
            patched.setattr(Path, "read_bytes", read_bytes)
            patched.setattr(Path, "read_text", read_text)
            assert adm.try_grant("200-mine", cls) is False, f"{cls} granted past an unreadable run"
    assert record.exists()
    err = capsys.readouterr().err
    assert "100-live.json" in err and "Too many open files" in err and "(#2660)" in err
    assert "remove it once no gate owns it" in err
    assert adm.try_grant("200-mine", "shared") is True


def test_a_run_record_of_another_json_shape_blocks_grants_and_is_named(
        tmp_path: Path) -> None:
    """#2660, strict: whole JSON that is not an object is no interrupted
    write, so the reap keeps it, and it blocks every grant; `gate.py queue`,
    `queue --explain` and `status` name it with how to clear it. Removing it
    lets the grant through."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    odd = root / "runs" / "100-odd.json"
    odd.write_text("[1, 2]")
    _ticket(root, "200-mine", 0)
    assert adm.try_grant("200-mine", "shared") is False
    assert odd.exists()
    env = {**_env(tmp_path), "GATE_ADMISSION_DIR": str(root)}
    queue = subprocess.run([PY, str(GATE), "queue", "--explain"], env=env,
                           capture_output=True, text=True, timeout=120)
    assert queue.returncode == 0, queue.stdout + queue.stderr
    assert f"unreadable run record {odd} (not a JSON object)" in queue.stdout, queue.stdout
    assert f"blocked by an unreadable run record {odd} (not a JSON object)" in queue.stdout
    assert "remove it once no gate owns it" in queue.stdout
    status = subprocess.run([PY, str(GATE), "status"], env=env,
                            capture_output=True, text=True, timeout=120)
    assert f"unreadable run record {odd} (not a JSON object)" in status.stdout, status.stdout
    assert odd.exists()
    odd.unlink()
    assert adm.try_grant("200-mine", "shared") is True


def test_a_transient_hold_read_error_is_reread_before_it_counts_as_held(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2660: an EIO or out-of-descriptors error reading hold.json is re-read
    like a torn body; when the re-read finds no hold file there is no hold.
    A read error that persists still counts as held (fail closed), naming
    the file."""
    gate = _gate_module()
    root = tmp_path / "admission"
    root.mkdir()
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(root))
    hold_file = root / "hold.json"
    real_read_bytes = Path.read_bytes
    failures = [OSError(5, "Input/output error", str(hold_file))]

    def read_bytes(path: Path) -> bytes:
        if path == hold_file and failures:
            raise failures.pop()
        return real_read_bytes(path)

    pauses: list[int] = []
    monkeypatch.setattr(gate, "_settle_pause", lambda: pauses.append(1), raising=False)
    with monkeypatch.context() as patched:
        patched.setattr(Path, "read_bytes", read_bytes)
        assert gate.active_hold(now=1000.0) is None
    assert pauses == [1]

    def always_failing(path: Path) -> bytes:
        if path == hold_file:
            raise OSError(24, "Too many open files", str(path))
        return real_read_bytes(path)

    hold_file.write_text(json.dumps({"until": 1.0, "reason": "over", "set_at": 0}))
    with monkeypatch.context() as patched:
        patched.setattr(Path, "read_bytes", always_failing)
        held = gate.active_hold(now=1000.0)
    assert held is not None and str(hold_file) in str(held["reason"])
    assert "Too many open files" in str(held["reason"])


def test_a_no_wait_hold_refusal_names_the_unusable_hold_file_and_the_release(
        tmp_path: Path) -> None:
    """#2660: a hold.json that cannot be read at all (here a directory) is a
    hold with no end; the --no-wait-hold refusal names the file and the
    release command instead of suggesting it will expire."""
    state = tmp_path / "admission"
    (state / "hold.json").mkdir(parents=True)
    env = {**_env(tmp_path), "GATE_PREFLIGHT_COMMAND": "true"}
    env.pop("GATE_HOLD_NOW", None)
    refused = subprocess.run([PY, str(GATE), "--no-wait-hold", "--", PY, "-c", "pass"],
                             env=env, capture_output=True, text=True, timeout=120)
    assert refused.returncode == 79, refused.stdout + refused.stderr
    assert f"unusable hold file {state / 'hold.json'}" in refused.stdout, refused.stdout
    assert "Release it with `gate.py hold --release` (an unusable hold file has no end)" \
        in refused.stdout
    assert "wait for it to expire" not in refused.stdout


def test_loadgen_counts_only_published_run_records(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2660: cross/loadgen.py counts running gates from runs/; a record's
    publish temporary (".<name>.<pid>.<token>.tmp") is not a gate."""
    runs = tmp_path / "admission" / "runs"
    runs.mkdir(parents=True)
    (runs / "100-a.json").write_text("{}")
    (runs / ".200-b.json.4242.0123abcd.tmp").write_text("{")
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "admission"))
    spec = importlib.util.spec_from_file_location(
        "loadgen_under_test", GATE.parents[1] / "cross" / "loadgen.py")
    assert spec and spec.loader
    loadgen = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loadgen)
    assert loadgen._own_gates_running() == 1


def test_one_read_error_on_any_read_of_a_live_run_never_admits_beside_it(
        tmp_path: Path) -> None:
    """#2660 review race: a grant read each run record twice, so a record
    that read whole the first time and failed the second was dropped from
    the class rules' count, and a shared ticket was admitted beside a live
    exclusive run. One snapshot decides now: whichever single read of the
    record fails, the grant is refused."""
    gate = _gate_module()
    for failing_read in range(1, 9):
        root = tmp_path / f"case-{failing_read}" / "admission"
        adm = gate.Admission(root, 2)
        record = root / "runs" / "100-live.json"
        record.write_text(json.dumps({"id": "100-live", "pid": os.getpid(), "class": "exclusive",
                                      "queued_at": 0, "command": [], "rerun": False}))
        _ticket(root, "200-mine", 1)
        reads = [0]
        real_read_bytes = Path.read_bytes

        def read_bytes(path: Path, record: Path = record, reads: list[int] = reads,
                       failing_read: int = failing_read) -> bytes:
            if path == record:
                reads[0] += 1
                if reads[0] == failing_read:
                    raise OSError(24, "Too many open files", str(path))
            return real_read_bytes(path)

        with pytest.MonkeyPatch.context() as patched:
            patched.setattr(Path, "read_bytes", read_bytes)
            granted = adm.try_grant("200-mine", "shared")
        assert granted is False, f"admitted beside an exclusive run when read {failing_read} failed"
        assert record.exists()


def test_a_shared_run_that_failed_one_read_admits_once_it_reads_again(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2660: the refusal lasts only while the record cannot be read; with
    a free shared slot the next pass admits."""
    gate = _gate_module()
    root = tmp_path / "admission"
    adm = gate.Admission(root, 2)
    record = root / "runs" / "100-live.json"
    record.write_text(json.dumps({"id": "100-live", "pid": os.getpid(), "class": "shared",
                                  "queued_at": 0, "command": [], "rerun": False}))
    _ticket(root, "200-mine", 1)
    real_read_bytes = Path.read_bytes

    def read_bytes(path: Path) -> bytes:
        if path == record:
            raise OSError(5, "Input/output error", str(path))
        return real_read_bytes(path)

    with monkeypatch.context() as patched:
        patched.setattr(Path, "read_bytes", read_bytes)
        assert adm.try_grant("200-mine", "shared") is False
    assert adm.try_grant("200-mine", "shared") is True


def test_a_hold_read_that_errors_then_reads_a_live_hold_is_held(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#2660: a read error followed by a whole, live hold on the re-read is
    that hold (its own end and reason), not "no hold"."""
    gate = _gate_module()
    root = tmp_path / "admission"
    root.mkdir()
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(root))
    hold_file = root / "hold.json"
    hold_file.write_text(json.dumps({"until": 4102444800.0, "reason": "cpu reading", "set_at": 1}))
    real_read_bytes = Path.read_bytes
    failures = [OSError(5, "Input/output error", str(hold_file))]

    def read_bytes(path: Path) -> bytes:
        if path == hold_file and failures:
            raise failures.pop()
        return real_read_bytes(path)

    monkeypatch.setattr(gate, "_settle_pause", lambda: None, raising=False)
    with monkeypatch.context() as patched:
        patched.setattr(Path, "read_bytes", read_bytes)
        held = gate.active_hold(now=1000.0)
    assert held is not None and held["reason"] == "cpu reading"
    assert held["until"] == 4102444800.0


def test_a_full_gate_refuses_a_slot_root_with_nested_worktrees(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """#2044: a slot root's stale branch is never gated silently."""
    gate = _gate_module()
    repo = tmp_path / "slot"
    repo.mkdir()
    env = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
           "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}
    for words in (["init", "-q", "-b", "main"], ["commit", "-q", "--allow-empty", "-m", "x"],
                  ["worktree", "add", "-q", "-b", "lane", "nested/lane"]):
        subprocess.run(["git", "-C", str(repo), *words], env=env, check=True, capture_output=True)
    assert gate._slot_root_problem(repo) is not None
    assert gate._slot_root_problem(repo, allow=True) is None
    assert gate._slot_root_problem(repo / "nested/lane") is None
    monkeypatch.setattr(gate, "_repo_root", lambda: repo)
    monkeypatch.delenv("GATE_ADMISSION_RUN_ID", raising=False)
    args = type("A", (), {"allow_slot_root": False, "blackout_config": None})()
    assert gate.run_admitted(args, [PY, str(repo / "scripts/validate.py"), "--all"]) == 2
    out = capsys.readouterr().out
    assert " on main" in out and "refusing a slot root" in out and "--allow-slot-root" in out

    # Direct validate refuses the same root; detached head is named.
    subprocess.run(["git", "-C", str(repo), "checkout", "-q", "--detach"],
                   env=env, check=True, capture_output=True)
    assert gate._checkout_head(repo).endswith(" on detached")
    monkeypatch.syspath_prepend(str(GATE.parent))
    spec = importlib.util.spec_from_file_location(
        "validate_slot_test", GATE.with_name("validate.py"))
    assert spec is not None and spec.loader is not None
    validate = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = validate
    spec.loader.exec_module(validate)
    monkeypatch.setattr(validate, "REPO_ROOT", repo)
    assert validate._main(["--all"], None) == 2
    assert "refusing a slot root" in capsys.readouterr().out

    # A fake validate elsewhere is not this checkout's gate, and the
    # gate allowance never reaches validation steps.
    monkeypatch.setattr(gate, "_wait_for_hold", lambda _args: 99)
    assert gate.run_admitted(args, [PY, str(tmp_path / "validate.py"), "--all"]) == 99
    monkeypatch.setattr(validate, "REPO_ROOT", GATE.parents[1])
    monkeypatch.setenv("AGENT_UTILS_ALLOW_SLOT_ROOT", "1")
    assert validate._main(["--self-test"], None) == 0
    assert "AGENT_UTILS_ALLOW_SLOT_ROOT" not in os.environ
    shutil.rmtree(repo / "nested/lane")
    assert gate._slot_root_problem(repo) is None  # prunable only


def test_a_gate_row_names_the_merge_base_and_ref_at_start(tmp_path: Path) -> None:
    """#957: a branch behind its base ref records both, separately."""
    root, env = _gated_repo(tmp_path)
    base = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "checkout", "-q", "-b", "lane")
    _git(root, "commit", "-q", "--allow-empty", "-m", "lane")
    _git(root, "checkout", "-q", "-b", "upstream", base)
    _git(root, "commit", "-q", "--allow-empty", "-m", "upstream moves")
    ref = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "checkout", "-q", "lane")
    move = (
        "import subprocess; "
        "new=subprocess.run(['git','commit-tree','upstream^{tree}','-p','upstream',"
        "'-m','moves mid-run'],capture_output=True,text=True,check=True).stdout.strip(); "
        "subprocess.run(['git','update-ref','refs/heads/upstream',new],check=True); "
        "print('validate: OK')"
    )
    done = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", move, "--base", "upstream"],
        cwd=root, env=env, capture_output=True, text=True, timeout=300)
    assert done.returncode == 0, done.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["merge_base_sha"] == base == row["base_sha"]
    assert row["base_ref_sha"] == ref and ref != base
    assert _git(root, "rev-parse", "upstream").strip() != ref
    assert row["tree_sha"] == _git(root, "rev-parse", "HEAD^{tree}").strip()
    assert row["head_at_finish"] == row["head_sha"]


def test_known_red_row_hash_names_the_list_it_read(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#2701: git blob hash of exact bytes, or none when absent."""
    gate = _gate_module()
    path = tmp_path / "known.toml"
    monkeypatch.setenv("GATE_KNOWN_RED", str(path))
    assert gate.known_red_decide({"a.step"}).blob == "none"
    path.write_bytes(b"# a different list\nversion = 2\n")
    expected = subprocess.run(
        ["git", "hash-object", str(path)], capture_output=True, text=True, check=True
    ).stdout.strip()
    assert gate.known_red_decide({"a.step"}).blob == expected


def test_repeated_no_result_health_line(tmp_path: Path) -> None:
    """#2317: two latest NO_RESULT gates alert; a completed run clears."""
    ledger = tmp_path / "ledger.jsonl"
    def row(n: int, incomplete: list[str], passed: list[str]) -> str:
        return json.dumps({"kind": "gate", "verdict": "partial" if incomplete else "pass",
            "finished_utc": f"2026-12-0{n}T00:00:00Z", "run_id": f"g{n}",
            "head_sha": f"h{n}", "incomplete_steps": incomplete,
            "passed_steps": passed, "failed_steps": [], "suite_incomplete": bool(incomplete)})
    ledger.write_text("\n".join([row(1, ["a.step"], []), row(2, ["a.step"], []),
                                  row(3, ["b.step"], [])]) + "\n")
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    out = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True, timeout=60)
    assert 'HEALTH: repeated-no-result stale age_secs=NA threshold_secs=0 detail="step=a.step gates=g2,g1 heads=h2,h1"' in out.stdout
    assert "b.step" not in out.stdout
    with ledger.open("a") as f:
        f.write(row(4, [], ["a.step"]) + "\n")
    out = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True, timeout=60)
    assert "HEALTH:" not in out.stdout


def test_no_result_writer_fields(tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    done = subprocess.run([PY, str(GATE), "--", PY, "-c",
        "print('[a.step] \u25cc NO_RESULT x (1s, NO_RESULT: killed at a learned memory cap)'); "
        "print('validate: PARTIAL'); raise SystemExit(3)"],
        env=env, capture_output=True, text=True, timeout=60)
    [row] = [json.loads(x) for x in ledger.read_text().splitlines()]
    assert row["suite_incomplete"] is True and row["run_id"]
    assert row["incomplete_details"]["a.step"]["reason"] == "learned-cap-oom"


def test_invalid_reruns_neither_clear_nor_count_and_journal_counts(tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    def row(n: int, kind: str = "gate", verdict: str = "partial",
            incomplete: tuple[str, ...] = ("a.step",),
            passed: tuple[str, ...] = ()) -> str:
        return json.dumps({"kind": kind, "verdict": verdict,
            "finished_utc": f"2026-12-0{n}T00:00:00Z", "run_id": f"g{n}",
            "head_sha": f"h{n}", "incomplete_steps": list(incomplete),
            "passed_steps": list(passed), "failed_steps": []})
    ledger.write_text("\n".join([
        row(1), row(2, "exclusive-rerun", "invalid", (), ("a.step",)),
        row(3), row(4, "exclusive-rerun", "aborted")]) + "\n")
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    out = subprocess.run([PY, str(GATE), "stats"], env=env, capture_output=True, text=True, timeout=60)
    assert "gates=g3,g1" in out.stdout, out.stdout
    # Writer: step_end counts survive bad lines and later events.
    ledger.write_text("")
    code = (
        "import json,os,pathlib; p=pathlib.Path(os.environ['DAGRUN_LOG_DIR']); p.mkdir(parents=True,exist_ok=True); "
        "(p/'journal.jsonl').write_text('bad\\n'+json.dumps({'event':'step_end','step':'a.step','tests_started':'7','tests_completed':'5'})+'\\n'+json.dumps({'event':'artifact_ready','step':'a.step'})+'\\n'); "
        "print('[a.step] \u25cc NO_RESULT x (1s, NO_RESULT: killed at a learned memory cap)'); "
        "print('validate: PARTIAL'); raise SystemExit(3)")
    subprocess.run([PY, str(GATE), "--", PY, "-c", code], env=env, capture_output=True, text=True, timeout=60)
    [written] = [json.loads(x) for x in ledger.read_text().splitlines()]
    assert written["incomplete_details"]["a.step"] == {
        "reason": "learned-cap-oom", "tests_started": 7, "tests_completed": 5}


def test_completed_gate_row_is_not_incomplete(tmp_path: Path) -> None:
    ledger = tmp_path / "ledger.jsonl"
    env = {**_env(tmp_path), "GATE_LEDGER": str(ledger)}
    subprocess.run([PY, str(GATE), "--", PY, "-c", "print('[a.step] \u2713 PASS x'); print('validate: OK')"],
                   env=env, capture_output=True, text=True, timeout=60, check=True)
    [row] = [json.loads(x) for x in ledger.read_text().splitlines()]
    assert row["suite_incomplete"] is False and row["incomplete_details"] == {}


def test_the_receipt_builds_before_retention_prunes_the_run(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3145 review: with retention keeping nothing, the spool entry still
    carries a receipt, because gate.py reads the journal and records
    before it prunes them."""
    root, _ = _gated_repo(tmp_path)
    script = root / "scripts" / "validate.py"
    script.parent.mkdir()
    script.write_text(
        "import json, os, sys\n"
        "from pathlib import Path\n"
        "evidence = Path(sys.argv[sys.argv.index('--evidence-dir') + 1])\n"
        "(evidence / 'case-timings').mkdir(parents=True, exist_ok=True)\n"
        "(evidence / 'cross-coverage').mkdir(exist_ok=True)\n"
        "(evidence / 'plan.json').write_text(json.dumps({\n"
        " 'schema': 'agent-utils-validate-plan/v1', 'mode': 'path',\n"
        " 'options': {'keep_going': True},\n"
        " 'phases': {'main': ['a.step'], 'gate_exclusive': []}}))\n"
        "(evidence / 'records.json').write_text(json.dumps({\n"
        " 'schema': 'agent-utils-validate-records/v1', 'verdict': 'pass',\n"
        " 'cross_coverage': {}, 'case_timings': {}, 'files': []}))\n"
        "logs = Path(os.environ['DAGRUN_LOG_DIR']); logs.mkdir(parents=True)\n"
        "(logs / 'journal.jsonl').write_text(json.dumps({\n"
        " 'event': 'step_end', 'step': 'a.step', 'ok': True}) + '\\n')\n"
        "print('validate: OK')\n",
        encoding="utf-8")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "validate")
    gate, args = _gate_in_process(tmp_path, monkeypatch, root, "true")
    monkeypatch.setenv("GATE_LOG_KEEP", "0")
    args.no_local_preflight = "fixture"
    monkeypatch.chdir(root)
    assert gate.run_admitted(
        args, [PY, "scripts/validate.py", "--keep-going"]) == 0
    [entry_path] = [p for p in (tmp_path / "gate-spool").glob("*.json")
                    if p.name != "counters.json"]
    entry = json.loads(entry_path.read_text())
    assert entry["receipt"] is not None, entry["receipt_unavailable"]
    assert entry["receipt"]["steps"]["a.step"]["outcome"] == "passed"
    assert entry["granted_cpus"] > 0

def test_spool_binds_default_base_and_proven_rerun_identity(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3182: receipt, entry and request carry one identity."""

    import argparse

    gate = _gate_module()
    monkeypatch.setenv("GATE_SPOOL_ROOT", str(tmp_path / "spool"))
    script = str(gate._repo_root() / "scripts" / "validate.py")
    head, tree = gate._tree_identity(Path.cwd())
    row = {"run_id": "gate-1", "kind": "gate", "head_sha": head,
           "tree_at_start": tree, "tree_at_end": tree, "head_sha_at_end": head,
           "base": None, "base_ref_sha": None, "merge_base_sha": None,
           "verdict": "pass", "exit_code": 0, "payload_started": False,
           "passed_steps": [], "failed_steps": [], "incomplete_steps": []}
    facts = gate._validate_facts([PY, script], None)
    gate._spool_run(argparse.Namespace(ledger=None, cls="shared", rescues=None),
                    [PY, script], row, None, facts)
    entry = json.loads((tmp_path / "spool" / "gate-1.json").read_text())
    assert entry["identity"]["base"] == "origin/main"
    assert entry["identity"]["base_ref_sha"] == facts["effective_base_ref_sha"]
    assert entry["receipt"]["identity"]["base_ref_sha"] == facts["effective_base_ref_sha"]
    assert entry["identity"]["merge_base_sha"] == facts["effective_merge_base_sha"]
    assert entry["receipt"]["identity"]["merge_base_sha"] == facts["effective_merge_base_sha"]
    assert entry["ledger_row"]["base_ref_sha"] is None  # the ledger keeps its meaning

    # An explicit base stays exactly as recorded.
    explicit = {**row, "run_id": "gate-2", "base": "HEAD",
                "base_ref_sha": head, "merge_base_sha": head}
    gate._spool_run(argparse.Namespace(ledger=None, cls="shared", rescues=None),
                    [PY, script, "--base", "HEAD"], explicit, None,
                    gate._validate_facts([PY, script, "--base", "HEAD"], "HEAD"))
    entry = json.loads((tmp_path / "spool" / "gate-2.json").read_text())
    assert entry["identity"]["base_ref_sha"] == head

    # A rerun inherits only a rescued entry naming the same head and tree.
    rerun = {**row, "run_id": "rerun-1", "kind": "exclusive-rerun"}
    gate._spool_run(argparse.Namespace(ledger=None, cls="exclusive", rescues="gate-1", rerun=True),
                    ["dagrun", "run", "--selected=a.step"], rerun, None, {})
    entry = json.loads((tmp_path / "spool" / "rerun-1.json").read_text())
    assert entry["identity"]["base_ref_sha"] == facts["effective_base_ref_sha"]
    assert entry["spool_facts"]["identity_from_rescued_run"] == "gate-1"
    moved = {**rerun, "run_id": "rerun-2", "tree_at_start": "0" * 40}
    gate._spool_run(argparse.Namespace(ledger=None, cls="exclusive", rescues="gate-1", rerun=True),
                    ["dagrun", "run", "--selected=a.step"], moved, None, {})
    entry = json.loads((tmp_path / "spool" / "rerun-2.json").read_text())
    assert entry["identity"]["base_ref_sha"] is None
    assert entry["identity"]["merge_base_sha"] is None
    # Unknown, moved-head, missing, non-rerun and escaping names inherit nothing.
    cases = [
        ("unknown", {**rerun, "head_sha": None, "tree_at_start": None}, "gate-1", True),
        ("moved-head", {**rerun, "head_sha": "0" * 40}, "gate-1", True),
        ("missing", rerun, "no-such", True),
        ("plain", rerun, "gate-1", False),
        ("escape", rerun, "../outside", True),
    ]
    for name, case_row, rescues, is_rerun in cases:
        gate._spool_run(
            argparse.Namespace(ledger=None, cls="exclusive", rescues=rescues,
                               rerun=is_rerun),
            ["dagrun", "run", "--selected=a.step"],
            {**case_row, "run_id": name}, None, {})
        got = json.loads((tmp_path / "spool" / f"{name}.json").read_text())
        assert got["identity"]["base_ref_sha"] is None, name


@pytest.mark.parametrize("explicit", [False, True])
def test_base_identity_moves_with_the_queue(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, explicit: bool) -> None:
    """#3182: a ref moving during preflight can't leave a stale binding."""

    root, _ = _gated_repo(tmp_path)
    script = root / "scripts" / "validate.py"
    script.parent.mkdir()
    script.write_text("import sys; print('validate: OK')\n", encoding="utf-8")
    _git(root, "add", "-A"); _git(root, "commit", "-q", "-m", "validate")
    old = _git(root, "rev-parse", "HEAD").strip()
    _git(root, "update-ref", "refs/remotes/origin/main", old)
    _git(root, "update-ref", "refs/heads/upstream", old)
    # Preflight moves both refs and the checkout, as a queue wait can.
    mover = ("git commit -q --allow-empty -m moved && "
              "git update-ref refs/remotes/origin/main HEAD && "
              "git update-ref refs/heads/upstream HEAD")
    gate, args = _gate_in_process(tmp_path, monkeypatch, root, mover)
    args.no_local_preflight = "fixture"
    monkeypatch.chdir(root)
    command = [PY, "scripts/validate.py", "--keep-going"]
    if explicit:
        command += ["--base", "upstream"]
    assert gate.run_admitted(args, command) == 0
    [entry_path] = [p for p in (tmp_path / "gate-spool").glob("*.json")
                    if p.name != "counters.json"]
    entry = json.loads(entry_path.read_text())
    moved = _git(root, "rev-parse", "HEAD").strip()
    assert moved != old
    assert entry["identity"]["head_sha"] == moved
    assert entry["identity"]["base_ref_sha"] == moved
    assert entry["identity"]["merge_base_sha"] == moved
    assert entry["spool_facts"]["effective_base_ref_sha"] == moved


def test_the_real_known_red_list_loads(monkeypatch: pytest.MonkeyPatch) -> None:
    """#3247: routing known-red narrowly needs something that judges it,
    and until now only a gate log warning would have named a malformed
    entry."""
    gate = _gate_module()
    monkeypatch.setenv("GATE_KNOWN_RED", str(gate.DEFAULT_KNOWN_RED))
    entries, problem = gate.known_red_entries()
    assert problem is None, problem
    assert all(isinstance(entry.get("step"), str) for entry in entries)


def test_a_typod_known_red_table_refuses(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    gate = _gate_module()
    for body in ("version = 2\n[[known_red]]\nstep = \"x\"\n",
                 "version = 99\n", "version = 2\njunk = 1\n", ""):
        path = tmp_path / "known-red.toml"
        path.write_text(body)
        monkeypatch.setenv("GATE_KNOWN_RED", str(path))
        entries, problem = gate.known_red_entries()
        assert entries == [] and problem, body


def test_toolchain_versions_are_best_effort() -> None:
    gate = _gate_module()
    found = gate._toolchain()
    assert found["python"] and found["host"]
    assert set(found) >= {"mypy", "pytest", "rustc", "cargo"}
    assert gate._toolchain() is found


# ------------------------------------------------- disk admission (#3485)
#
# One ledger-only pool by default: a 200,000-byte budget with 30,000 of
# fixed encumbrances, so 170,000 can be sold and two 100,000-byte gates
# can't run at once, while each fits an empty pool under its ceiling. The
# pools are fixture files in tmp_path and the commands are the suite's
# usual stubs, so nothing here touches a live pool or waits on a clock:
# every wait is on a file or a ticket field, with a generous backstop.

def _disk_pool_file(
        tmp_path: Path, *, gate_root: Path | None = None, kind: str = "ledger-only",
        budget: int = 200_000, ceiling: int = 100_000, free_floor: int = 0,
        control: Path | None = None,
        classes: dict[str, int] | None = None) -> Path:
    """Write the fixture pool file `_env` points at; return the gate cwd."""
    project = gate_root if gate_root is not None else tmp_path / "project"
    project.mkdir(parents=True, exist_ok=True)
    table = {"shared": 100_000, "exclusive": 100_000} if classes is None else classes
    lines = [
        "version = 1",
        "[[pools]]",
        'id = "gates"',
        f"kind = {json.dumps(kind)}",
        f"control_dir = {json.dumps(str(control or tmp_path / 'pool-control'))}",
        f"budget_bytes = {budget}",
        "metadata_reserve_bytes = 10000",
        "unallocated_floor_bytes = 10000",
        "contingency_bytes = 10000",
        "default_lane_bytes = 50000",
        "default_validate_bytes = 50000",
        f"ceiling_bytes = {ceiling}",
        "lease_seconds = 86400",
    ]
    if kind == "ledger-only":
        lines += [
            'drain_date = "2999-03-31"',
            f"free_path = {json.dumps(str(tmp_path))}",
            f"free_floor_bytes = {free_floor}",
        ]
    inline = ", ".join(f"{name} = {need}" for name, need in sorted(table.items()))
    lines += [
        "project_roots = []",
        f"gate_roots = [{json.dumps(str(project))}]",
        f"gate_classes = {{ {inline} }}" if inline else "gate_classes = {}",
    ]
    (tmp_path / "disk-pools.toml").write_text("\n".join(lines) + "\n")
    return project


def _disk_sidecars(tmp_path: Path) -> list[dict[str, object]]:
    """The fixture pool's ledger rows, read through the core itself."""
    import dataclasses

    from wrkslots import pooladmission
    pool_file = pooladmission.load_pool_file(tmp_path / "disk-pools.toml")
    assert pool_file is not None
    return [dataclasses.asdict(row)
            for row in pooladmission.load_pool_sidecars(pool_file.pools[0])]


def _disk_wait_until(what: str, probe: Callable[[], bool]) -> None:
    """Wait on a condition, never a sleep; the bound is only a backstop."""
    deadline = time.time() + 120
    while not probe():
        assert time.time() < deadline, f"{what} never happened (backstop)"
        time.sleep(0.02)


def _disk_queue(tmp_path: Path) -> list[dict[str, object]]:
    queue = tmp_path / "admission" / "queue"
    return _raw_tickets(queue)[0] if queue.exists() else []


def _disk_env(tmp_path: Path) -> dict[str, str]:
    env = _env(tmp_path)
    env.pop("GATE_ADMISSION_RUN_ID", None)  # a fresh start, not a nested gate
    return env


def _disk_start(tmp_path: Path, project: Path, *args: str) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [PY, str(GATE), *args], env=_disk_env(tmp_path), cwd=project,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)


def _disk_run(
        tmp_path: Path, project: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [PY, str(GATE), *args], env=_disk_env(tmp_path), cwd=project,
        capture_output=True, text=True, timeout=120)


def _disk_history(tmp_path: Path) -> list[dict[str, object]]:
    path = tmp_path / "admission" / "history.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines()]


def test_disk_never_admissible_refuses_before_the_ticket_exists(tmp_path: Path) -> None:
    """#3485: a need past the ceiling refuses at enqueue, by name, with
    the ledger-only class said out loud; nothing queues behind it and
    the command never runs."""
    project = _disk_pool_file(tmp_path)
    marker = tmp_path / "ran"
    result = _disk_run(
        tmp_path, project, "--disk-need-bytes", "100001", "--", PY, "-c",
        f"open({str(marker)!r}, 'w').close()")
    assert result.returncode == 2, result.stdout
    assert "reservation-never-admissible" in result.stdout
    assert "ledger-only, not backed" in result.stdout
    assert not marker.exists()
    assert _disk_queue(tmp_path) == []
    runs = tmp_path / "admission" / "runs"
    assert not runs.exists() or list(runs.glob("*.json")) == []
    assert _disk_sidecars(tmp_path) == []


def test_disk_malformed_pool_file_refuses_every_start_by_name(tmp_path: Path) -> None:
    """#3485: a present but malformed pool file is a refusal, never a
    quiet fall back to inert or to numbers nobody set."""
    project = tmp_path / "project"
    project.mkdir()
    (tmp_path / "disk-pools.toml").write_text("version = 1\npools = [\n")
    result = _disk_run(tmp_path, project, "--", PY, "-c", "pass")
    assert result.returncode == 2, result.stdout
    assert "disk-pool-file-malformed" in result.stdout
    assert _disk_queue(tmp_path) == []


def test_disk_declaration_floors_backed_and_missing_class(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: --disk-need-bytes raises the class need and can't lower it;
    a backed pool and a missing class need refuse by name, because
    gate.py has no backed evidence and required numbers have no
    defaults."""
    gate = _gate_module()
    # The hermetic fixture points at a pool file that doesn't exist, and
    # an inert declaration never imports the pool package at all.
    assert gate._disk_declaration("shared", None, None) == (None, None)
    assert gate._DISK_POOL_MODULE is None
    project = _disk_pool_file(tmp_path, classes={"shared": 40_000})
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    monkeypatch.chdir(project)
    fields, problem = gate._disk_declaration("shared", 80_000, None)
    assert problem is None and fields["disk_need_bytes"] == 80_000
    assert "class floor 40000" in str(fields["disk_need_source"])
    fields, problem = gate._disk_declaration("shared", 1, None)
    assert problem is None and fields["disk_need_bytes"] == 40_000
    assert "can't lower the class floor" in str(fields["disk_need_source"])
    fields, problem = gate._disk_declaration("exclusive", None, None)
    assert fields is None and "disk-pool-gate-class-missing" in str(problem)
    fields, problem = gate._disk_declaration("shared", 0, None)
    assert fields is None and "positive byte count" in str(problem)
    _disk_pool_file(tmp_path, kind="backed")
    fields, problem = gate._disk_declaration("shared", None, None)
    assert fields is None
    assert "reservation-backed-evidence-unavailable" in str(problem)


def test_disk_waiting_at_grant_then_progress_after_release(tmp_path: Path) -> None:
    """#3485, the door itself: slots stand free, but the pool can't sell
    a second gate its need, so the waiter holds its place as
    disk_waiting — visible on the ticket, in status and in queue — and
    starts once the holder's finally returns the bytes. The wait lands
    in history and the ledger, and the ledger ends empty."""
    project = _disk_pool_file(tmp_path)
    release = tmp_path / "release-holder"
    holder_script = (
        "import pathlib, time\n"
        f"flag = pathlib.Path({str(release)!r})\n"
        "while not flag.exists(): time.sleep(0.02)\n")
    holder = _disk_start(tmp_path, project, "--slots", "3", "--", PY, "-c", holder_script)
    waiter: subprocess.Popen[str] | None = None
    try:
        _disk_wait_until("the holder's live reservation",
                         lambda: len(_disk_sidecars(tmp_path)) == 1)
        [held] = _disk_sidecars(tmp_path)
        assert held["state"] == "live" and held["kind"] == "gate"
        assert held["bytes"] == 100_000 and held["pool_id"] == "gates"
        marker = tmp_path / "waiter-ran"
        waiter = _disk_start(
            tmp_path, project, "--slots", "3", "--", PY, "-c",
            f"open({str(marker)!r}, 'w').close()")
        _disk_wait_until(
            "the waiter's disk_waiting ticket",
            lambda: bool(_disk_queue(tmp_path)
                         and _disk_queue(tmp_path)[0].get("disk_waiting")))
        [ticket] = _disk_queue(tmp_path)
        assert ticket["disk_pool_id"] == "gates"
        assert ticket["disk_need_bytes"] == 100_000
        assert ticket["disk_reservation_id"] is None
        waiting = ticket["disk_waiting"]
        assert isinstance(waiting, list)
        [blocker] = waiting
        assert "reservation-budget-exceeded" in str(blocker)
        assert "ledger-only, not backed" in str(blocker)
        assert str(held["name"]) in str(blocker)  # holders, in plain words
        assert not marker.exists() and waiter.poll() is None
        for view in (("status",), ("queue", "--explain")):
            shown = subprocess.run(
                [PY, str(GATE), *view], env=_disk_env(tmp_path), cwd=project,
                capture_output=True, text=True, timeout=120)
            assert shown.returncode == 0, shown.stdout + shown.stderr
            assert "disk admission on" in shown.stdout, (view, shown.stdout)
            assert "disk-waiting" in shown.stdout, (view, shown.stdout)
            assert "reservation-budget-exceeded" in shown.stdout, (view, shown.stdout)
        release.touch()
        waiter_out, _ = waiter.communicate(timeout=120)
        holder_out, _ = holder.communicate(timeout=120)
    finally:
        release.touch()
        for proc in (waiter, holder):
            if proc is not None and proc.poll() is None:
                proc.kill()
    assert holder.returncode == 0, holder_out
    assert waiter is not None and waiter.returncode == 0, waiter_out
    assert marker.exists()
    assert "disk-waiting: reservation-budget-exceeded" in waiter_out
    assert "the disk pool admits this gate" in waiter_out
    assert _disk_sidecars(tmp_path) == []
    rows = _ledger_rows(tmp_path)
    waited = [row for row in rows if row["disk_waiting"]]
    assert len(waited) == 1, rows
    assert "reservation-budget-exceeded" in str(waited[0]["disk_waiting"])
    assert float(str(waited[0]["disk_wait_s"])) > 0
    assert waited[0]["disk_pool_id"] == "gates"
    assert waited[0]["disk_need_bytes"] == 100_000
    assert waited[0]["disk_reservation_id"]
    assert waited[0]["disk_release_error"] is None
    history = [row for row in _disk_history(tmp_path) if row.get("disk_waiting")]
    assert len(history) == 1
    assert history[0]["disk_reservation_id"] == waited[0]["disk_reservation_id"]


def test_disk_wait_does_not_count_against_the_wait_timeout() -> None:
    """#3485: the timeout judges queueing alone, with deferral, memory
    and disk segments each left out — judged on stated numbers, since a
    wall-clock version would measure the host instead."""
    gate = _gate_module()
    assert not gate._wait_timeout_exceeded(10.0, 0.0, 100.0, 0.0, 0.0, 95.0)
    assert gate._wait_timeout_exceeded(10.0, 0.0, 100.0, 0.0, 0.0, 80.0)
    assert not gate._wait_timeout_exceeded(10.0, 0.0, 100.0, 40.0, 30.0, 25.0)
    assert not gate._wait_timeout_exceeded(0.0, 0.0, 100.0, 0.0, 0.0, 0.0)
    # The segment stays open across the next pass's probes, so the
    # timeout check sees the defer and memory time since the refused
    # attempt as disk time rather than a poll of queue time each pass.
    assert gate._disk_wait_total(5.0, 10.0, 100.0) == 95.0
    assert gate._disk_wait_total(5.0, None, 100.0) == 5.0
    assert not gate._wait_timeout_exceeded(
        10.0, 0.0, 100.0, 0.0, 0.0, gate._disk_wait_total(0.0, 5.0, 100.0))


def _disk_ticket(
        root: Path, project: Path, run_id: str, need: int, operation: str,
        **kw: object) -> None:
    _write_ticket(root, "queue", run_id, {
        "id": run_id, "pid": os.getpid(), "class": "shared", "queued_at": 0,
        "command": [], "rerun": False, "cwd": str(project),
        "defer_waiting": [], "disk_pool_id": "gates",
        "disk_pool_kind": "ledger-only",
        "disk_control_dir": str(project.parent / "pool-control"),
        "disk_pool_file_sha256": "0" * 64, "disk_need_bytes": need,
        "disk_need_source": "pool gates gate_classes.shared",
        "disk_operation_id": operation * 32, "disk_waiting": [],
        "disk_reservation_id": None, "disk_exempt": None, **kw})


def _disk_queued(root: Path, run_id: str) -> dict[str, object]:
    data: dict[str, object] = json.loads((root / "queue" / f"{run_id}.json").read_text())
    return data


def test_disk_no_leapfrog_inside_a_tier_and_room_beside_the_head(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485 (deterministic): the head never polls here, exactly as a
    head parked in its memory wait doesn't, and it carries no disk
    marker at all — yet its need stands protected, so the ticket behind
    it can't steal the bytes. A later need that still fits beside the
    head does run, and the head then takes what was kept for it."""
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-head", 100_000, "a")
    _disk_ticket(root, project, "200-later", 100_000, "b")
    # Slots stand free and the class rules admit the later ticket; only
    # the head's protected bytes stand in its way.
    assert adm.grant_blockers("200-later", "shared", adm.tickets(), []) == []
    assert adm.try_grant("200-later", "shared") is False
    waiting = _disk_queued(root, "200-later")["disk_waiting"]
    assert "reservation-budget-exceeded" in str(waiting)
    assert "protected=100000" in str(waiting)
    assert _disk_sidecars(tmp_path) == []
    assert adm.try_grant("100-head", "shared") is True
    assert adm.try_grant("200-later", "shared") is False  # the holder's bytes now
    assert adm.release_disk("100-head") is None
    adm.finish("100-head")
    assert adm.try_grant("200-later", "shared") is True
    assert adm.release_disk("200-later") is None
    adm.finish("200-later")
    # Protection isn't a blanket blocker: 50,000 beside a protected
    # 100,000 fits the 170,000 the pool can sell, and the head follows.
    _disk_ticket(root, project, "300-head", 100_000, "c")
    _disk_ticket(root, project, "400-small", 50_000, "d")
    assert adm.try_grant("400-small", "shared") is True
    assert adm.try_grant("300-head", "shared") is True
    assert len(_disk_sidecars(tmp_path)) == 2


def test_disk_defer_waiting_head_protects_no_bytes(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485 with #2064: a defer-waiting ticket holds no slot and blocks
    nobody, disk included, so the admissible ticket behind it reserves
    rather than wait idle behind a protected validation."""
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-deferred", 100_000, "a",
                 defer_waiting=["unit protected-x.service"])
    _disk_ticket(root, project, "200-ready", 100_000, "b")
    assert adm.try_grant("200-ready", "shared") is True
    assert len(_disk_sidecars(tmp_path)) == 1


def test_disk_doubt_mid_queue_pauses_the_grant_by_name(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: the pool file going away, or turning malformed, while a
    ticket queues pauses its grant in disk_waiting. The ticket keeps
    its place and the gate doesn't die for an operator's edit."""
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-only", 100_000, "a")
    (tmp_path / "disk-pools.toml").unlink()
    assert adm.try_grant("100-only", "shared") is False
    assert "disk-pool-file-missing" in str(_disk_queued(root, "100-only")["disk_waiting"])
    (tmp_path / "disk-pools.toml").write_text("version = 1\npools = [\n")
    assert adm.try_grant("100-only", "shared") is False
    assert "disk-pool-file-malformed" in str(_disk_queued(root, "100-only")["disk_waiting"])
    _disk_pool_file(tmp_path)
    assert adm.try_grant("100-only", "shared") is True
    run = json.loads((root / "runs" / "100-only.json").read_text())
    assert run["disk_waiting"] == [] and run["disk_reservation_id"]


def test_disk_inert_without_a_pool_file_or_a_matching_pool(tmp_path: Path) -> None:
    """#3485: no pool file is today's behaviour exactly, and so is a pool
    file whose gate_roots don't cover this cwd. The run record the
    command copies out carries no disk field, in the field order an
    older gate.py writes."""
    project = tmp_path / "project"
    project.mkdir()
    copied = tmp_path / "ticket.json"
    script = (
        "import os, pathlib\n"
        "root = pathlib.Path(os.environ['GATE_ADMISSION_DIR'])\n"
        "body = (root / 'runs' / (os.environ['GATE_ADMISSION_RUN_ID'] + '.json')).read_text()\n"
        f"pathlib.Path({str(copied)!r}).write_text(body)\n")
    expected = [
        "id", "pid", "class", "queued_at", "command", "rerun", "nested_phase",
        "phase_priority", "priority", "priority_reason", "cwd",
        "cross_differentials_opt_in", "defer_waiting", "started_at"]
    result = _disk_run(tmp_path, project, "--", PY, "-c", script)
    assert result.returncode == 0, result.stdout
    assert list(json.loads(copied.read_text())) == expected
    _disk_pool_file(tmp_path, gate_root=tmp_path / "elsewhere")
    result = _disk_run(tmp_path, project, "--", PY, "-c", script)
    assert result.returncode == 0, result.stdout
    assert list(json.loads(copied.read_text())) == expected
    assert _disk_sidecars(tmp_path) == []
    assert all(row["disk_pool_id"] is None and row["disk_waiting"] == []
               for row in _ledger_rows(tmp_path))
    shown = subprocess.run(
        [PY, str(GATE), "status"], env=_disk_env(tmp_path), cwd=project,
        capture_output=True, text=True, timeout=120)
    assert "disk admission on" in shown.stdout  # the file stands; it just doesn't match


def test_disk_nested_live_phase_is_not_charged_again(tmp_path: Path) -> None:
    """#3485: the pool can sell one of these gates, never two, so a phase
    charged on top of its blocked parent would wait forever on bytes
    only that parent could return. The phase rides the live parent's
    reservation instead, and both rows say so."""
    project = _disk_pool_file(tmp_path)
    marker = tmp_path / "nested-ran"
    nested_script = (
        "import subprocess, sys\n"
        f"done = subprocess.run([sys.executable, {str(GATE)!r}, '--exclusive', '--', "
        f"sys.executable, '-c', \"open({str(marker)!r}, 'w').close()\"])\n"
        "sys.exit(done.returncode)\n")
    result = _disk_run(tmp_path, project, "--", PY, "-c", nested_script)
    assert result.returncode == 0, result.stdout
    assert marker.exists()
    assert "reserves nothing again" in result.stdout
    assert _disk_sidecars(tmp_path) == []
    nested, outer = _ledger_rows(tmp_path)
    assert nested["nested_phase"] is True
    assert nested["disk_pool_id"] == "gates"
    assert nested["disk_need_bytes"] == 0
    assert nested["disk_reservation_id"] is None
    assert "live parent" in str(nested["disk_exempt"])
    assert outer["disk_reservation_id"] and outer["disk_exempt"] is None


def test_disk_release_failure_never_changes_the_exit_code(tmp_path: Path) -> None:
    """#3485: the command returns its own reservation early, so the
    finally's release finds nothing to release. That's printed and
    recorded, and the verdict the gate earned stands."""
    project = _disk_pool_file(tmp_path)
    py_dir = str(GATE.resolve().parents[1] / "py")
    script = (
        "import sys\n"
        f"sys.path.insert(0, {py_dir!r})\n"
        "from wrkslots import pooladmission as pools\n"
        "pool = pools.load_pool_file().pools[0]\n"
        "[row] = pools.load_pool_sidecars(pool)\n"
        "pools.release(pool, row.reservation_id, proof='run-finished')\n")
    result = _disk_run(tmp_path, project, "--", PY, "-c", script)
    assert result.returncode == 0, result.stdout
    assert "couldn't be released" in result.stdout
    assert "exit code doesn't change" in result.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["verdict"] == "pass" and row["exit_code"] == 0
    assert row["disk_reservation_id"] and row["disk_release_error"]


def test_disk_pool_appearing_during_the_preflight_judges_the_gate(
        tmp_path: Path) -> None:
    """#3485 rollout: no pool stands there when the gate starts, and an
    operator lands one while its preflight runs. The declaration before
    the enqueue catches it, never-admissible included, instead of the
    early check making the pool invisible for the whole run."""
    project = _disk_pool_file(tmp_path)
    staged = tmp_path / "staged-pools.toml"
    (tmp_path / "disk-pools.toml").replace(staged)
    env = {**_disk_env(tmp_path),
           "GATE_PREFLIGHT_COMMAND": f"cp {staged} {tmp_path / 'disk-pools.toml'}"}
    refused = subprocess.run(
        [PY, str(GATE), "--disk-need-bytes", "100001", "--", PY, "-c", "pass"],
        env=env, cwd=project, capture_output=True, text=True, timeout=120)
    assert refused.returncode == 2, refused.stdout
    assert "reservation-never-admissible" in refused.stdout
    assert _disk_queue(tmp_path) == []
    (tmp_path / "disk-pools.toml").unlink()
    admitted = subprocess.run(
        [PY, str(GATE), "--", PY, "-c", "pass"],
        env=env, cwd=project, capture_output=True, text=True, timeout=120)
    assert admitted.returncode == 0, admitted.stdout
    assert "disk admission: pool gates" in admitted.stdout
    [row] = _ledger_rows(tmp_path)
    assert row["disk_pool_id"] == "gates" and row["disk_reservation_id"]


def test_disk_dangling_symlink_refuses_and_a_bad_edit_spares_the_phase(
        tmp_path: Path) -> None:
    """#3485: a dangling symlink is a broken rollout, never absence. The
    same bad edit landed mid-run only warns, since the nested phase's
    parent already holds the bytes."""
    project = tmp_path / "project"
    project.mkdir()
    (tmp_path / "disk-pools.toml").symlink_to(tmp_path / "nowhere.toml")
    refused = _disk_run(tmp_path, project, "--", PY, "-c", "pass")
    assert refused.returncode == 2, refused.stdout
    assert "disk-pool-file-malformed" in refused.stdout
    assert _disk_queue(tmp_path) == []
    (tmp_path / "disk-pools.toml").unlink()
    project = _disk_pool_file(tmp_path)
    marker = tmp_path / "phase-ran"
    pools = tmp_path / "disk-pools.toml"
    outer_script = (
        "import pathlib, subprocess, sys\n"
        f"pathlib.Path({str(pools)!r}).write_text('version = 1\\npools = [\\n')\n"
        f"done = subprocess.run([sys.executable, {str(GATE)!r}, '--exclusive', '--', "
        f"sys.executable, '-c', \"open({str(marker)!r}, 'w').close()\"])\n"
        "sys.exit(done.returncode)\n")
    result = _disk_run(tmp_path, project, "--", PY, "-c", outer_script)
    assert result.returncode == 0, result.stdout
    assert marker.exists()
    assert "can't be judged now" in result.stdout
    assert "reserves nothing again" in result.stdout
    nested, outer = _ledger_rows(tmp_path)
    assert nested["disk_exempt"] and outer["disk_reservation_id"]


def test_disk_moved_ledger_pauses_a_queued_ticket(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: the ticket freezes the control directory and the pool
    file's digest, so an edit that moves the ledger mid-queue can't
    sell this ticket from the new directory while the old one still
    counts its rows. A corrected budget in the same home still reaches
    it, which the restore below shows."""
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    monkeypatch.chdir(project)
    fields, problem = gate._disk_declaration("shared", None, None)
    assert problem is None and fields is not None
    assert fields["disk_control_dir"] == str(tmp_path / "pool-control")
    assert len(str(fields["disk_pool_file_sha256"])) == 64
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-only", 100_000, "a",
                 disk_pool_file_sha256=fields["disk_pool_file_sha256"])
    _disk_pool_file(tmp_path, control=tmp_path / "moved-control")
    assert adm.try_grant("100-only", "shared") is False
    waiting = str(_disk_queued(root, "100-only")["disk_waiting"])
    assert "disk-pool-moved" in waiting
    assert str(tmp_path / "moved-control") in waiting
    assert _disk_sidecars(tmp_path) == []  # nothing sold from the new home
    _disk_pool_file(tmp_path, budget=210_000)
    assert adm.try_grant("100-only", "shared") is True


def test_disk_two_heads_sum_and_the_live_floor_counts_them(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: protection sums every head ahead rather than keeping the
    largest, and a nonzero live floor subtracts protected and reserved
    bytes alike. Free space is fixed through the core's own measuring
    seam, since the host's real free bytes would make the floor case a
    weather report."""
    from wrkslots import pooladmission
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 4)
    # 30,000 fixed and a 60,000 request fit beside either 60,000 head
    # alone; beside both they don't, and the refusal says 120,000.
    _disk_ticket(root, project, "100-head", 60_000, "a")
    _disk_ticket(root, project, "200-head", 60_000, "b")
    _disk_ticket(root, project, "300-later", 60_000, "c")
    assert adm.try_grant("300-later", "shared") is False
    waiting = str(_disk_queued(root, "300-later")["disk_waiting"])
    assert "protected=120000" in waiting
    # The budget now fits everything, so only the floor can refuse:
    # 500,000 free, a 350,000 floor, and 100,000 each for head and
    # later ticket leaves 300,000 where the floor wants 350,000.
    _disk_pool_file(tmp_path, budget=1_000_000, ceiling=400_000, free_floor=350_000)
    monkeypatch.setattr(pooladmission, "_measure_free", lambda pool: 500_000)
    floored = tmp_path / "floored"
    adm = gate.Admission(floored, 3)
    _disk_ticket(floored, project, "100-head", 100_000, "d")
    _disk_ticket(floored, project, "200-later", 100_000, "e")
    assert adm.try_grant("200-later", "shared") is False
    waiting = str(_disk_queued(floored, "200-later")["disk_waiting"])
    assert "reservation-host-floor" in waiting
    assert adm.try_grant("100-head", "shared") is True
    # The head's live pathless row keeps counting against the floor.
    assert adm.try_grant("200-later", "shared") is False
    assert "reservation-host-floor" in str(_disk_queued(floored, "200-later")["disk_waiting"])


def test_disk_failed_commit_and_run_record_strand_nothing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: grant state stands from the reserve landing, so a failed
    commit leaves a row this process can release and a ticket naming
    it — the gate behind isn't charged its bytes twice, and the retry
    commits the same row. A run record meeting ENOSPC then gives the
    bytes back and keeps the ticket."""
    from wrkslots import pooladmission
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-head", 100_000, "a")
    _disk_ticket(root, project, "200-later", 50_000, "b")
    real_commit = pooladmission.commit
    failures = [True]

    def flaky_commit(*args: object, **kw: object) -> object:
        if failures:
            failures.clear()
            raise OSError("commit met a full disk")
        return real_commit(*args, **kw)  # type: ignore[arg-type]
    monkeypatch.setattr(pooladmission, "commit", flaky_commit)
    assert adm.try_grant("100-head", "shared") is False
    assert "100-head" in adm._disk_grants
    assert _disk_queued(root, "100-head")["disk_reservation_id"]
    [row] = _disk_sidecars(tmp_path)
    assert row["state"] == "reserved"
    # 30,000 fixed, the reserved 100,000 and this 50,000 fit; counting
    # the head again as protection wouldn't.
    assert adm.try_grant("200-later", "shared") is True
    assert adm.try_grant("100-head", "shared") is True
    assert {str(row["state"]) for row in _disk_sidecars(tmp_path)} == {"live"}
    for run_id in ("100-head", "200-later"):
        assert adm.release_disk(run_id) is None
        adm.finish(run_id)
    _disk_ticket(root, project, "300-only", 100_000, "c")
    real_write = gate.write_state_atomic

    def full_runs(path: Path, data: object, **kw: object) -> None:
        if path.parent.name == "runs":
            raise OSError(28, "No space left on device")
        real_write(path, data, **kw)
    monkeypatch.setattr(gate, "write_state_atomic", full_runs)
    assert adm.try_grant("300-only", "shared") is False
    assert _disk_sidecars(tmp_path) == []  # released, never stranded live
    ticket = _disk_queued(root, "300-only")
    assert ticket["disk_reservation_id"] is None
    assert "disk-grant-record-failed" in str(ticket["disk_waiting"])
    monkeypatch.setattr(gate, "write_state_atomic", real_write)
    assert adm.try_grant("300-only", "shared") is True


def test_disk_setup_failure_after_the_grant_releases_row_and_slot(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: the evidence directory meeting ENOSPC between the grant
    and the run's finally used to exit with the row live. The wrapper
    gives the bytes and the slot back, and the failure travels on."""
    project = _disk_pool_file(tmp_path)
    gate, args = _gate_in_process(tmp_path, monkeypatch, project, "true")
    monkeypatch.chdir(project)

    def full_evidence(*args_: object, **kw: object) -> object:
        raise OSError(28, "No space left on device")
    monkeypatch.setattr(gate, "_evidence_dir_for", full_evidence)
    with pytest.raises(OSError, match="No space"):
        gate.run_admitted(args, [PY, "-c", "pass"])
    assert _disk_sidecars(tmp_path) == []
    runs = tmp_path / "admission" / "runs"
    assert not runs.exists() or list(runs.glob("*.json")) == []


def test_disk_busy_pool_flock_waits_instead_of_freezing_the_queue(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: another client holds the pool flock, and the grant's brief
    lock timeout turns that into a wait rather than 120 seconds under
    the admission lock. The disk ticket waits by name, a gate no pool
    matches grants in the same queue meanwhile, and a release under the
    same contention fails by name while keeping its grant state."""
    from wrkslots import reservations
    gate = _gate_module()
    project = _disk_pool_file(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "disk-pools.toml"))
    root = tmp_path / "admission"
    adm = gate.Admission(root, 3)
    _disk_ticket(root, project, "100-disk", 100_000, "a")
    _write_ticket(root, "queue", "200-inert", {
        "id": "200-inert", "pid": os.getpid(), "class": "shared",
        "queued_at": 0, "command": [], "rerun": False, "cwd": str(project),
        "defer_waiting": []})
    with reservations.admission_lock(tmp_path / "pool-control"):
        assert adm.try_grant("100-disk", "shared") is False
        assert "reservation-admission-lock-busy" in str(
            _disk_queued(root, "100-disk")["disk_waiting"])
        assert _disk_sidecars(tmp_path) == []
        assert adm.try_grant("200-inert", "shared") is True
    assert adm.try_grant("100-disk", "shared") is True
    with reservations.admission_lock(tmp_path / "pool-control"):
        error = adm.release_disk("100-disk")
        assert error is not None and "reservation-admission-lock-busy" in error
        assert "100-disk" in adm._disk_grants
    assert adm.release_disk("100-disk") is None


def test_disk_queue_abandon_releases_a_reserved_row(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3485: the reserve lands, the commit fails, and the memory floor
    then refuses the start outright. Abandoning the queue gives the
    reserved row back with the ticket."""
    from wrkslots import pooladmission
    project = _disk_pool_file(tmp_path)
    gate, args = _gate_in_process(tmp_path, monkeypatch, project, "true")
    monkeypatch.chdir(project)
    def failing_commit(*a: object, **kw: object) -> object:
        raise OSError("full disk")
    monkeypatch.setattr(pooladmission, "commit", failing_commit)
    verdicts = iter([True, True, False])
    monkeypatch.setattr(gate, "memory_verdict",
                        lambda cls, need: {"admit": next(verdicts, False)})
    waits = [True]

    def wait_memory(*a: object, **kw: object) -> tuple[float, bool]:
        if waits:
            waits.clear()
            return 0.0, False
        raise gate._MemoryFloorRefused("floor gone")
    monkeypatch.setattr(gate, "_wait_memory_floor", wait_memory)
    assert gate.run_admitted(args, [PY, "-c", "pass"]) == 2
    assert _disk_sidecars(tmp_path) == []
    assert _disk_queue(tmp_path) == []
