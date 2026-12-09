"""Orphan custody: a test's orphan reparents to its runner, not the user manager (#2759).

Each dynamic case leaves an orphan the same way: an intermediate starts a
grandchild in its own session and exits at once. The grandchild waits until
it has been reparented, writes its ``getppid()``, and waits. The test
asserts that pid is the runner's *before anything is signalled*; only then
does it release the grandchild, which re-checks its parent against the
recorded pid and sends SIGTERM. The runner must report the cancellation.
Without custody the reported parent is not the runner, the assertion fails,
and nothing is signalled.

Local runs of these tests belong inside their own transient user scope;
under validate they run inside their dagrun step's cgroup. Cleanup signals
only recorded pids whose start time still matches the recorded identity.
"""

from __future__ import annotations

import importlib.util
import json
import os
import signal
import subprocess
import sys
import time
from collections.abc import Mapping
from pathlib import Path
from types import ModuleType

import pytest

pytestmark = pytest.mark.skipif(
    not sys.platform.startswith("linux") or not hasattr(os, "waitid"),
    reason="orphan custody needs Linux subreapers and waitid",
)

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = REPO_ROOT / "scripts"
PY = sys.executable

_ORPHAN = """
import os, signal, sys, time
from pathlib import Path

report, release, sent = (Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))
initial = os.getppid()
deadline = time.monotonic() + 15
while os.getppid() == initial and time.monotonic() < deadline:
    time.sleep(0.01)
recorded = os.getppid()
report.write_text(str(recorded), encoding="utf-8")
deadline = time.monotonic() + 90
while not release.exists() and time.monotonic() < deadline:
    time.sleep(0.01)
if os.getppid() == recorded:
    sent.write_text("sent", encoding="utf-8")
    os.kill(os.getppid(), signal.SIGTERM)
else:
    sent.write_text("not-sent", encoding="utf-8")
"""

_INTERMEDIATE = """
import subprocess, sys
from pathlib import Path

orphan, report, release, sent, identity = sys.argv[1:6]
child = subprocess.Popen(
    [sys.executable, orphan, report, release, sent], start_new_session=True
)
stat = Path(f"/proc/{child.pid}/stat").read_bytes()
starttime = stat[stat.rfind(b") ") + 2:].split()[19].decode("ascii")
Path(identity).write_text(f"{child.pid} {starttime}", encoding="utf-8")
"""

_STANDIN = """
import subprocess, sys, time

subprocess.run([sys.executable, *sys.argv[1:]], check=True)
time.sleep(120)
"""

_FIXTURE_TEST = """
import os, subprocess, sys, time
from pathlib import Path


def _runner_pid():
    pid = os.getpid()
    while pid > 1:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
        ppid = int(stat[stat.rfind(b") ") + 2:].split()[1])
        if ppid <= 1:
            break
        cmdline = Path(f"/proc/{ppid}/cmdline").read_bytes().replace(b"\\0", b" ").decode()
        if "run_pytest_shard.py" in cmdline and "--_worker-basetemp" not in cmdline:
            return ppid
        pid = ppid
    raise AssertionError("shard supervisor not found among ancestors")


def test_orphan_reports_supervisor():
    root = Path(os.environ["ORPHAN_FIXTURE_ROOT"])
    subprocess.run(
        [sys.executable, str(root / "intermediate.py"), str(root / "orphan.py"),
         str(root / "report"), str(root / "release"), str(root / "sent"),
         str(root / "identity")],
        check=True,
    )
    deadline = time.monotonic() + 20
    while not (root / "report").exists() and time.monotonic() < deadline:
        time.sleep(0.01)
    assert (root / "report").exists(), "orphan never reported its parent"
    reported = int((root / "report").read_text(encoding="utf-8"))
    assert reported == _runner_pid(), f"orphan parent {reported} is not the shard supervisor"
    (root / "release").write_text("go", encoding="utf-8")
    time.sleep(60)
"""


def _load_module(name: str, path: Path) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def _write_fixture(root: Path) -> None:
    (root / "orphan.py").write_text(_ORPHAN, encoding="utf-8")
    (root / "intermediate.py").write_text(_INTERMEDIATE, encoding="utf-8")
    (root / "standin.py").write_text(_STANDIN, encoding="utf-8")


def _fixture_args(root: Path) -> list[str]:
    return [
        str(root / "intermediate.py"),
        str(root / "orphan.py"),
        str(root / "report"),
        str(root / "release"),
        str(root / "sent"),
        str(root / "identity"),
    ]


def _starttime(pid: int) -> int | None:
    try:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
    except OSError:
        return None
    return int(stat[stat.rfind(b") ") + 2 :].split()[19])


def _cmdline(pid: int) -> str:
    try:
        return Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode(
            errors="replace"
        )
    except OSError:
        return ""


def _ancestors(pid: int) -> list[int]:
    chain: list[int] = []
    current = pid
    while current > 1:
        try:
            stat = Path(f"/proc/{current}/stat").read_bytes()
        except OSError:
            break
        ppid = int(stat[stat.rfind(b") ") + 2 :].split()[1])
        if ppid <= 1:
            break
        chain.append(ppid)
        current = ppid
    return chain


def _cleanup_orphan(root: Path) -> None:
    identity = root / "identity"
    if not identity.exists():
        return
    try:
        pid_text, starttime_text = identity.read_text(encoding="utf-8").split()
        pid, starttime = int(pid_text), int(starttime_text)
    except (OSError, ValueError):
        return
    if _starttime(pid) == starttime:
        try:
            os.kill(pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass


def _wait_report(root: Path, proc: subprocess.Popen[str], timeout: float = 60.0) -> int:
    report = root / "report"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if report.exists():
            return int(report.read_text(encoding="utf-8").strip())
        if proc.poll() is not None:
            output = proc.communicate(timeout=5)[0] if proc.stdout else ""
            raise AssertionError(f"runner exited before the orphan reported:\n{output}")
        time.sleep(0.02)
    raise AssertionError("orphan never reported its parent")


def _release_and_expect_cancelled(
    root: Path, proc: subprocess.Popen[str], timeout: float = 60.0
) -> tuple[int, str]:
    (root / "release").write_text("go", encoding="utf-8")
    try:
        output = proc.communicate(timeout=timeout)[0]
    except subprocess.TimeoutExpired:
        proc.kill()
        output = proc.communicate(timeout=10)[0]
        raise AssertionError(f"runner did not report the orphan's SIGTERM:\n{output}") from None
    sent = root / "sent"
    assert sent.exists() and sent.read_text(encoding="utf-8") == "sent", (
        "orphan did not signal its recorded parent"
    )
    return proc.returncode, output


def _stop(proc: subprocess.Popen[str] | None) -> None:
    if proc is not None and proc.poll() is None:
        proc.kill()
        proc.wait(timeout=10)


def test_custody_reaps_adoptee_and_preserves_leader_status(tmp_path: Path) -> None:
    custody_module = _load_module("orphan_custody_under_test", SCRIPTS / "orphan_custody.py")
    assert custody_module.get_child_subreaper() is False
    custody = custody_module.OrphanCustody()
    assert custody.start()
    try:
        leader = subprocess.Popen([PY, "-c", "import sys; sys.exit(7)"])
        custody.register_leader(leader.pid)
        # An intermediate leaves an orphan that exits without signalling:
        # custody must reap the adoptee and leave the leader's status alone.
        intermediate = subprocess.Popen(
            [
                PY,
                "-c",
                "import os, sys\n"
                "pid = os.fork()\n"
                "if pid == 0:\n"
                "    os.setsid()\n"
                "    import time; time.sleep(0.5); os._exit(3)\n"
                "print(pid, flush=True)\n",
            ],
            stdout=subprocess.PIPE,
            text=True,
        )
        assert intermediate.stdout is not None
        orphan_pid = int(intermediate.stdout.read().strip())
        (tmp_path / "identity").write_text(
            f"{orphan_pid} {_starttime(orphan_pid)}", encoding="utf-8"
        )
        intermediate.wait(timeout=30)
        assert leader.wait(timeout=30) == 7, "custody took the leader's exit status"
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline and _starttime(orphan_pid) is not None:
            time.sleep(0.02)
        assert _starttime(orphan_pid) is None, "adopted orphan was not reaped"
        assert orphan_pid in custody.reaped_adoptees
    finally:
        _cleanup_orphan(tmp_path)
        custody.stop()
    assert custody_module.get_child_subreaper() is False


def test_dagrun_custody_predicate_is_adoptee_only() -> None:
    module = _load_module("dagrun_orphan_custody_under_test", REPO_ROOT / "py/dagrun/orphan_custody.py")
    custody = module._Custody()
    custody.register_pending("step-a", Path("/sys/fs/cgroup/scope/step-a"))
    assert not custody.is_adoptee(7777, "/scope/step-a"), "inactive custody registered a step"
    custody.active = True
    custody.register_pending("step-a", Path("/sys/fs/cgroup/scope/step-a"))
    assert not custody.is_adoptee(7777, "/scope/step-a"), "pending step reaped before its leader"
    custody.register_leader("step-a", 4242)
    assert custody.is_adoptee(7777, "/scope/step-a")
    assert custody.is_adoptee(7777, "/scope/step-a/supervisor")
    assert not custody.is_adoptee(4242, "/scope/step-a"), "leader was treated as an adoptee"
    assert not custody.is_adoptee(7777, "/scope/step-ab"), "sibling cgroup matched by prefix"
    assert not custody.is_adoptee(7777, "/scope"), "helper cgroup was treated as a step"
    assert not custody.is_adoptee(7777, None), "unknown cgroup was treated as an adoptee"
    custody.unregister("step-a")
    assert not custody.is_adoptee(7777, "/scope/step-a")


def test_orphan_custody_shard_runner(tmp_path: Path) -> None:
    _write_fixture(tmp_path)
    fixture_test = tmp_path / "test_orphan_fixture.py"
    fixture_test.write_text(_FIXTURE_TEST, encoding="utf-8")
    private_tmp = tmp_path / "tmp"
    private_tmp.mkdir()
    env = {**os.environ, "TMPDIR": str(private_tmp), "ORPHAN_FIXTURE_ROOT": str(tmp_path)}
    proc: subprocess.Popen[str] | None = None
    try:
        proc = subprocess.Popen(
            [PY, str(SCRIPTS / "run_pytest_shard.py"), "--shard", "0/1", "--",
             "-q", "-p", "no:cacheprovider", str(fixture_test)],
            cwd=tmp_path,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        reported = _wait_report(tmp_path, proc)
        assert reported == proc.pid, (
            f"orphan parent {reported} ({_cmdline(reported)}) is not the shard supervisor {proc.pid}"
        )
        returncode, output = _release_and_expect_cancelled(tmp_path, proc)
        assert returncode == 128 + signal.SIGTERM, output
    finally:
        _cleanup_orphan(tmp_path)
        _stop(proc)


def _runner_ancestor(marker: str) -> int:
    pid = os.getpid()
    while pid > 1:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
        ppid = int(stat[stat.rfind(b") ") + 2 :].split()[1])
        if ppid <= 1:
            break
        if marker in _cmdline(ppid):
            return ppid
        pid = ppid
    raise AssertionError(f"no ancestor running {marker}")


def test_orphan_custody_component_inner(tmp_path: Path) -> None:
    """The inner half of the component-runner case; skipped in ordinary runs."""
    if os.environ.get("ORPHAN_CUSTODY_INNER") != "1":
        pytest.skip("inner case runs only under test_orphan_custody_component_runner")
    _write_fixture(tmp_path)
    subprocess.run([PY, *_fixture_args(tmp_path)], check=True, timeout=30)
    deadline = time.monotonic() + 20
    while not (tmp_path / "report").exists() and time.monotonic() < deadline:
        time.sleep(0.01)
    assert (tmp_path / "report").exists(), "orphan never reported its parent"
    reported = int((tmp_path / "report").read_text(encoding="utf-8"))
    assert reported == _runner_ancestor("run_component_tests.py"), (
        f"orphan parent {reported} is not the component runner"
    )
    (tmp_path / "release").write_text("go", encoding="utf-8")
    time.sleep(60)


def test_orphan_custody_component_runner(tmp_path: Path) -> None:
    env = {**os.environ, "ORPHAN_CUSTODY_INNER": "1", "TMPDIR": str(tmp_path)}
    proc: subprocess.Popen[str] | None = None
    try:
        proc = subprocess.Popen(
            [PY, str(SCRIPTS / "run_component_tests.py"), "--component",
             "repository-infrastructure", "--", "-q", "-p", "no:cacheprovider",
             "-k", "test_orphan_custody_component_inner"],
            cwd=REPO_ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        # The inner test's tmp_path is pytest's, not ours; it asserts the
        # parent itself and only releases the orphan on a match, so here we
        # assert the runner's cancellation exit.
        try:
            output = proc.communicate(timeout=180)[0]
        except subprocess.TimeoutExpired:
            proc.kill()
            output = proc.communicate(timeout=10)[0]
            raise AssertionError(f"component runner did not cancel:\n{output}") from None
        assert proc.returncode == 128 + signal.SIGTERM, output
    finally:
        _stop(proc)


def _gate_env(tmp_path: Path) -> dict[str, str]:
    (tmp_path / "meminfo").write_text(
        "MemTotal:       209715200 kB\nMemAvailable:   199229440 kB\n", encoding="utf-8"
    )
    return {
        **os.environ,
        "GATE_ADMISSION_DIR": str(tmp_path / "admission"),
        "GATE_LEDGER": str(tmp_path / "ledger.jsonl"),
        "GATE_PRUNE_TARGETS": "off",
        "GATE_SLOTS_CONFIG": str(tmp_path / "gate-slots.toml"),
        "GATE_INTERLEAVE_CONFIG": str(tmp_path / "gate-interleave.toml"),
        "GATE_PHASE_PRIORITY_CONFIG": str(tmp_path / "gate-phase-priority.toml"),
        "GATE_BLACKOUT_CONFIG": str(tmp_path / "gate.toml"),
        "GATE_DEFER_CONFIG": str(tmp_path / "gate-defer.toml"),
        "MEMORY_FLOOR_CONFIG": str(tmp_path / "memory-floor.toml"),
        "GATE_RERUN_PROMOTE_CONFIG": str(tmp_path / "rerun-promote.toml"),
        "GATE_LOG_ROOT": str(tmp_path / "gate-logs"),
        "GATE_KNOWN_RED": str(tmp_path / "known-red.toml"),
        "MEMORY_FLOOR_MEMINFO": str(tmp_path / "meminfo"),
        "GATE_DEFER_SHARED_HOLDS_DIR": str(tmp_path / "no-shared-holds"),
        "GATE_DEFER_HOLD_REPORT_STATE": str(tmp_path / "hold-reports.json"),
        "GATE_DEFER_POLL_S": "0.05",
        "GATE_SLOTS": "2",
        "GATE_CPU_CONTAINMENT": "off",
        "GATE_PREFLIGHT_COMMAND": "true",
        "GATE_ABORT_GRACE_S": "1",
        "TMPDIR": str(tmp_path),
    }


def test_orphan_custody_gate(tmp_path: Path) -> None:
    _write_fixture(tmp_path)
    proc: subprocess.Popen[str] | None = None
    try:
        proc = subprocess.Popen(
            [PY, str(SCRIPTS / "gate.py"), "--no-prune", "--",
             PY, str(tmp_path / "standin.py"), *_fixture_args(tmp_path)],
            cwd=REPO_ROOT,
            env=_gate_env(tmp_path),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        reported = _wait_report(tmp_path, proc)
        assert reported == proc.pid, (
            f"orphan parent {reported} ({_cmdline(reported)}) is not gate.py {proc.pid}"
        )
        returncode, output = _release_and_expect_cancelled(tmp_path, proc)
        assert returncode == 128 + signal.SIGTERM, output
        assert "aborted" in output, output
    finally:
        _cleanup_orphan(tmp_path)
        _stop(proc)


@pytest.mark.parametrize("edition", ["python", "rust"])
def test_orphan_custody_dagrun_boxed(
    tmp_path: Path,
    edition: str,
    inherited_runner_authority_env: Mapping[str, str],
) -> None:
    if inherited_runner_authority_env.get("DAGRUN_DELEGATED_UNBOXED") == "1":
        pytest.skip("parent validation is explicitly unboxed; boxed custody cannot be verified")
    _write_fixture(tmp_path)
    dag = {
        "steps": [
            {
                "group": "custody",
                "job": "orphan",
                "desc": "leave an orphan and wait",
                "cmd": " ".join(
                    [PY, str(tmp_path / "standin.py"), *_fixture_args(tmp_path)]
                ),
                "timeout": 180,
            }
        ]
    }
    dag_path = tmp_path / "dag.json"
    dag_path.write_text(json.dumps(dag), encoding="utf-8")
    # The inner run is a deliberate nested boxed invocation (this test
    # is its review): without the flag the inner scheduler refuses to
    # compete with the outer gate step that launched this test.
    if edition == "python":
        argv = [PY, "-m", "dagrun", "run", "--dag", str(dag_path), "--no-profile",
                "--allow-unwise-nest-dagruns"]
    else:
        argv = [str(REPO_ROOT / "rs/bin/dagrun"), "run", "--dag", str(dag_path),
                "--no-profile", "--allow-unwise-nest-dagruns"]
    env = {**os.environ, **inherited_runner_authority_env, "TMPDIR": str(tmp_path)}
    env.pop("CI", None)
    proc: subprocess.Popen[str] | None = None
    try:
        proc = subprocess.Popen(
            argv,
            cwd=REPO_ROOT / "py" if edition == "python" else tmp_path,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            reported = _wait_report(tmp_path, proc, timeout=240)
        except AssertionError:
            if proc.poll() == 3:
                output = proc.communicate(timeout=5)[0]
                pytest.skip(f"cgroup boxing unavailable for {edition} dagrun: {output}")
            raise
        assert "dagrun" in _cmdline(reported), (
            f"orphan parent {reported} ({_cmdline(reported)}) is not dagrun"
        )
        assert proc.pid in _ancestors(reported) or reported == proc.pid, (
            f"orphan parent {reported} is not this dagrun run (outer pid {proc.pid})"
        )
        returncode, output = _release_and_expect_cancelled(tmp_path, proc, timeout=120)
        assert returncode != 0, output
    finally:
        _cleanup_orphan(tmp_path)
        _stop(proc)
