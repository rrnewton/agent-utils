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


def test_dagrun_custody_leader_registering_mid_predicate_is_never_an_adoptee() -> None:
    """#3002: the predicate reads one registry snapshot, not mutable entries.

    Registration does not take the reap lock, so a leader can register while
    a pass is classifying its already-exited pid. Reading the entries
    themselves let that leader be absent from the leader check yet present,
    no longer pending, for the cgroup check -- its status stolen. The trap
    entry stands in for that thread, scheduled exactly where the predicate
    reads the registry after the pending step: its ``leader`` sets the
    fields ``register_leader`` sets. It cannot call ``register_leader``
    itself, because the fixed predicate holds the registry lock while it
    copies, which is precisely what makes a real registration wait until
    the copy is whole.
    """
    module = _load_module(
        "dagrun_orphan_custody_interleaving", REPO_ROOT / "py/dagrun/orphan_custody.py"
    )
    custody = module._Custody()
    custody.active = True
    custody.register_pending("step-a", Path("/sys/fs/cgroup/scope/step-a"))
    entry = custody._steps["step-a"]

    class _RegistersTheLeader:
        cgroup = None
        pending = True

        @property
        def leader(self) -> int | None:
            entry.leader = 4242
            entry.pending = False
            return None

    custody._steps["scheduled-here"] = _RegistersTheLeader()
    assert not custody.is_adoptee(4242, "/scope/step-a"), (
        "a leader registering mid-predicate was treated as an adoptee"
    )
    # The registration did take effect: the leader is excluded by pid and
    # its cgroup is open to everyone else.
    assert not custody.is_adoptee(4242, "/scope/step-a")
    assert custody.is_adoptee(7777, "/scope/step-a")


@pytest.mark.parametrize("edition", ["dagrun", "scripts"])
def test_scan_pause_is_armed_after_the_snapshot_reaping(edition: str) -> None:
    """#3002: a reap phase longer than the pause licenses no immediate rescan.

    A stated clock, not a duration: reaping the snapshot's one adoptee
    advances it far past the pause, and the next pass must still be paused.
    """
    module = _load_module(
        f"orphan_custody_pause_{edition}",
        REPO_ROOT / "py/dagrun/orphan_custody.py"
        if edition == "dagrun"
        else SCRIPTS / "orphan_custody.py",
    )
    clock = [100.0]

    class _Clock:
        @staticmethod
        def monotonic() -> float:
            return clock[0]

        @staticmethod
        def sleep(seconds: float) -> None:
            clock[0] += seconds

    setattr(module, "time", _Clock())
    if edition == "dagrun":
        custody = module._Custody()
        custody.active = True
        custody.register_pending("step-a", Path("/sys/fs/cgroup/scope/step-a"))
        custody.register_leader("step-a", 111)
        setattr(module, "_proc_cgroup_path", lambda pid: "/scope/step-a")
    else:
        custody = module.OrphanCustody()
        custody.register_leader(111)
    scans = [0]

    def snapshot() -> list[int]:
        scans[0] += 1
        return [222]

    def reap_slowly(pid: int) -> bool:
        clock[0] += 10.0
        return True

    custody._peek_exited_child = lambda: 111
    custody._zombie_children = snapshot
    custody._reap_pid = reap_slowly
    assert custody._reap_adoptees()
    assert custody._next_scan_at == 110.0 + module._PROC_SCAN_PAUSE_SECONDS
    assert not custody._reap_adoptees()
    assert scans == [1], "a pass rescanned inside the pause its reaping armed"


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


# One reaping pass, driven in a clean subprocess (#3002
# orphan-reaper-latency). A subprocess because the scenario forks real
# zombie children and becomes a subreaper: in the pytest process its
# snapshot could see another case's children, and leader exclusion would
# happily reap them. The cgroup reading is the one stubbed seam in the
# dagrun arm (its predicate has its own case above; a test process cannot
# put children in three step cgroups), and the peek is stubbed to the
# leader, because which zombie ``waitid(WNOWAIT)`` reports first is the
# kernel's choice, not a contract -- the regression is what a pass does
# once the peek blocks. The snapshot, the zombies and every ``waitpid``
# are real. Waiting is on observed ``/proc`` state, never a duration: the
# deadlines only bound a failure, and no assertion reads a clock except
# through deadlines the scenario sets itself.
_REAPER_PASS_SCENARIO = """
import importlib.util
import json
import os
import sys
import time
from pathlib import Path

edition, module_path = sys.argv[1], sys.argv[2]
spec = importlib.util.spec_from_file_location("orphan_custody_scenario", module_path)
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


def stat_of(pid):
    try:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
    except OSError:
        return None
    tail = stat[stat.rfind(b") ") + 2:].split()
    return tail[0].decode("ascii"), int(tail[1])


def wait_until(predicate, what):
    deadline = time.monotonic() + 60
    while not predicate():
        assert time.monotonic() < deadline, f"never observed: {what}"
        time.sleep(0.005)


def zombie_of(pid, parent):
    return stat_of(pid) == ("Z", parent)


def fork_exit(code):
    pid = os.fork()
    if pid == 0:
        os._exit(code)
    return pid


def adopted_zombies(count):
    # An intermediate leaves count exited children and then exits itself,
    # so the zombies reparent to this subreaper exactly as a step's do.
    report_r, report_w = os.pipe()
    release_r, release_w = os.pipe()
    intermediate = os.fork()
    if intermediate == 0:
        os.close(report_r)
        os.close(release_w)
        pids = [fork_exit(3) for _ in range(count)]
        os.write(report_w, json.dumps(pids).encode("utf-8"))
        os.close(report_w)
        os.read(release_r, 1)
        os._exit(0)
    os.close(report_w)
    os.close(release_r)
    chunks = []
    while True:
        chunk = os.read(report_r, 65536)
        if not chunk:
            break
        chunks.append(chunk)
    os.close(report_r)
    pids = json.loads(b"".join(chunks))
    wait_until(
        lambda: all(zombie_of(pid, intermediate) for pid in pids),
        "the intermediate's children as its zombies",
    )
    os.write(release_w, b"x")
    os.close(release_w)
    waited, _status = os.waitpid(intermediate, 0)
    assert waited == intermediate
    wait_until(
        lambda: all(zombie_of(pid, os.getpid()) for pid in pids),
        "the zombies reparented to the subreaper",
    )
    return intermediate, pids


if edition == "dagrun":
    module._set_child_subreaper(True)
    custody = module._Custody()
    custody.active = True
    cgroups = {}
    module._proc_cgroup_path = cgroups.get
else:
    module.set_child_subreaper(True)
    custody = module.OrphanCustody()
    cgroups = {}

leader = fork_exit(7)
second_leader = fork_exit(8)
gone, adoptees = adopted_zombies(12)
protected = {leader: 7, second_leader: 8}
if edition == "dagrun":
    helper = fork_exit(9)
    unknown = fork_exit(10)
    protected[helper] = 9
    protected[unknown] = 10
    custody.register_pending("step-a", Path("/sys/fs/cgroup/scope/step-a"))
    custody.register_pending("step-b", Path("/sys/fs/cgroup/scope/step-b"))
    custody.register_leader("step-a", leader)
    custody.register_leader("step-b", second_leader)
    cgroups[leader] = "/scope/step-a"
    cgroups[second_leader] = "/scope/step-b"
    cgroups[helper] = "/scope"
    # unknown is absent: an unreadable cgroup is never an adoptee. gone
    # keeps a step cgroup so the snapshot really reaches its waitpid.
    cgroups[gone] = "/scope/step-a"
    for index, pid in enumerate(adoptees):
        cgroups[pid] = ("/scope/step-a", "/scope/step-a/nested", "/scope/step-b")[index % 3]
else:
    custody.register_leader(leader)
    custody.register_leader(second_leader)
wait_until(
    lambda: all(zombie_of(pid, os.getpid()) for pid in protected),
    "the protected children as zombies",
)

# The peek blocks on the leader, and the snapshot opens with a candidate
# that is already gone: its ECHILD must not abandon the rest. One pass,
# one scan, every adoptee -- the count is the regression, because a return
# to one adoptee per scan would leave eleven zombies standing here.
real_snapshot = custody._zombie_children
custody._zombie_children = lambda: [gone, *real_snapshot()]
custody._peek_exited_child = lambda: leader
pass_started = time.monotonic()
assert custody._reap_adoptees(), "the blocked pass reaped nothing"
assert custody.proc_scans == 1, f"one pass took {custody.proc_scans} scans"
assert custody._next_scan_at > pass_started, "the scan armed no pause"
assert sorted(custody.reaped_adoptees) == sorted(adoptees), custody.reaped_adoptees
assert all(stat_of(pid) is None for pid in adoptees), "adoptee zombies remain"
assert all(zombie_of(pid, os.getpid()) for pid in protected), "a protected zombie was taken"
del custody._zombie_children

# No adoptees behind the lingering leader: passes inside the pause never
# scan, and the first pass after it scans exactly once and finds nothing.
custody._next_scan_at = time.monotonic() + 3600
for _ in range(20):
    assert not custody._reap_adoptees()
assert custody.proc_scans == 1, f"paused passes scanned: {custody.proc_scans}"
custody._next_scan_at = 0.0
assert not custody._reap_adoptees()
assert custody.proc_scans == 2, f"the due pass took {custody.proc_scans - 1} scans"
assert all(zombie_of(pid, os.getpid()) for pid in protected)

# The peek path is not paced: with the scan pause far in the future, one
# pass drains every adoptee the peek yields and scans not at all.
peeked = [fork_exit(3) for _ in range(3)]
for pid in peeked:
    cgroups[pid] = "/scope/step-a"
wait_until(
    lambda: all(zombie_of(pid, os.getpid()) for pid in peeked),
    "the peek-path children as zombies",
)
custody._next_scan_at = time.monotonic() + 3600
sequence = iter([*peeked, None])
custody._peek_exited_child = lambda: next(sequence)
assert custody._reap_adoptees()
assert custody.proc_scans == 2, "the peek path scanned"
assert all(stat_of(pid) is None for pid in peeked)

# A peeked adoptee that is already gone ends the pass at once -- the peek
# would only report that same zombie again -- and scans nothing.
custody._peek_exited_child = lambda: peeked[0]
assert not custody._reap_adoptees()
assert custody.proc_scans == 2

# Every protected status is still its own waiter's to take, intact.
for pid, code in protected.items():
    waited, status = os.waitpid(pid, 0)
    assert waited == pid and os.WIFEXITED(status) and os.WEXITSTATUS(status) == code, pid
print(json.dumps({"adoptees": len(adoptees), "protected": len(protected),
                  "proc_scans": custody.proc_scans}))
"""


@pytest.mark.parametrize("edition", ["dagrun", "scripts"])
def test_one_pass_reaps_every_adoptee_behind_a_leader_zombie(
    tmp_path: Path, edition: str
) -> None:
    """#3002: one blocked pass is one ``/proc`` scan, however many adoptees.

    The dagrun arm also leaves a helper (outside every step cgroup) and an
    unknown-cgroup child in the snapshot; the scripts arm's protected
    children are its registered leaders, leader exclusion being its whole
    identification. In the scripts arm this is also the starvation case:
    before the snapshot fallback, a leader zombie ahead of the adoptees
    left all of them unreaped until the leader's waiter ran.
    """
    scenario = tmp_path / "reaper_pass_scenario.py"
    scenario.write_text(_REAPER_PASS_SCENARIO, encoding="utf-8")
    module_path = (
        REPO_ROOT / "py/dagrun/orphan_custody.py"
        if edition == "dagrun"
        else SCRIPTS / "orphan_custody.py"
    )
    proc = subprocess.run(
        [PY, str(scenario), edition, str(module_path)],
        capture_output=True,
        text=True,
        timeout=240,
        check=False,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    report = json.loads(proc.stdout.strip().splitlines()[-1])
    assert report["adoptees"] == 12
    assert report["protected"] == (4 if edition == "dagrun" else 2)
    assert report["proc_scans"] == 2


# Concurrent teardown drains behind one blocker (#3002). Same clean
# subprocess and same two stubbed seams as the pass scenario above -- the
# cgroup reading and the peek, which also reports which drains have begun,
# so the pause can be released only once every drain is polling behind it
# and no assertion depends on thread timing. The children are forked
# directly: adoption is the boxed cases' subject, and what is under test
# is how many real /proc scans the drains cost between them.
_CONCURRENT_DRAIN_SCENARIO = """
import importlib.util
import json
import os
import sys
import threading
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location("orphan_custody_drains", sys.argv[1])
module = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = module
spec.loader.exec_module(module)


def stat_of(pid):
    try:
        stat = Path(f"/proc/{pid}/stat").read_bytes()
    except OSError:
        return None
    tail = stat[stat.rfind(b") ") + 2:].split()
    return tail[0].decode("ascii"), int(tail[1])


def wait_until(predicate, what):
    deadline = time.monotonic() + 60
    while not predicate():
        assert time.monotonic() < deadline, f"never observed: {what}"
        time.sleep(0.005)


def zombie_of(pid):
    return stat_of(pid) == ("Z", os.getpid())


def fork_exit(code):
    pid = os.fork()
    if pid == 0:
        os._exit(code)
    return pid


custody = module._Custody()
custody.active = True
cgroups = {}
# A reaped pid reads as unknown, as /proc does, not as its old cgroup.
module._proc_cgroup_path = (
    lambda pid: cgroups.get(pid) if Path(f"/proc/{pid}").exists() else None
)

# The blocker and every adoptee first, pinning their pids; the draining
# steps' leaders are then waited exactly as teardown waits them, so no
# leader pid can be reused under the scenario.
blocker = fork_exit(7)
tags = [f"step-{index}" for index in range(8)]
adoptees = {tag: [fork_exit(3) for _ in range(3)] for tag in tags}
custody.register_pending("blocker", Path("/sys/fs/cgroup/scope/blocker"))
custody.register_leader("blocker", blocker)
cgroups[blocker] = "/scope/blocker"
for tag in tags:
    leader = fork_exit(0)
    assert os.waitpid(leader, 0)[0] == leader
    custody.register_pending(tag, Path(f"/sys/fs/cgroup/scope/{tag}"))
    custody.register_leader(tag, leader)
    for pid in adoptees[tag]:
        cgroups[pid] = f"/scope/{tag}"
wait_until(
    lambda: zombie_of(blocker) and all(zombie_of(pid) for pids in adoptees.values() for pid in pids),
    "the blocker and adoptees as zombies",
)

seen = set()
seen_lock = threading.Lock()


def peek():
    with seen_lock:
        seen.add(threading.get_ident())
    return blocker


custody._peek_exited_child = peek
# Paused until every drain is polling: a drain probing /proc for itself,
# outside the pause, would scan here -- once per step per poll.
custody._next_scan_at = time.monotonic() + 3600
threads = [
    threading.Thread(target=custody.drain_and_unregister, args=(tag, 60.0)) for tag in tags
]
for thread in threads:
    thread.start()
wait_until(
    lambda: {thread.ident for thread in threads} <= seen, "every drain polling behind the pause"
)
assert custody.proc_scans == 0, f"paused drains scanned: {custody.proc_scans}"
custody._next_scan_at = 0.0
for thread in threads:
    thread.join(timeout=90)
    assert not thread.is_alive(), "a teardown drain never finished"
assert custody.proc_scans == 1, f"eight drains took {custody.proc_scans} scans"
assert all(stat_of(pid) is None for pids in adoptees.values() for pid in pids)
assert all(tag not in custody._steps for tag in tags)
assert zombie_of(blocker), "the blocker was taken"

# A drain that begins after that scan may not stop on it, and a scan whose
# waitpid for its own adoptee fails is not clean: this adoptee arrives
# behind the blocker afterwards and its first reaping is refused, so the
# drain costs exactly the scan that finds it and the paced scan that
# retries it -- never a stop on the shared scan above, never a probe.
late = fork_exit(3)
late_leader = fork_exit(0)
assert os.waitpid(late_leader, 0)[0] == late_leader
custody.register_pending("late", Path("/sys/fs/cgroup/scope/late"))
custody.register_leader("late", late_leader)
cgroups[late] = "/scope/late"
wait_until(lambda: zombie_of(late), "the late adoptee as a zombie")
real_reap = custody._reap_pid
refused = []


def refuse_once(pid):
    if pid == late and not refused:
        refused.append(pid)
        return False
    return real_reap(pid)


custody._reap_pid = refuse_once
custody._next_scan_at = 0.0
custody.drain_and_unregister("late", timeout=60.0)
assert refused == [late]
assert custody.proc_scans == 3, f"the late drain took {custody.proc_scans - 1} scans"
assert stat_of(late) is None, "the late adoptee was left standing"
assert "late" not in custody._steps

waited, status = os.waitpid(blocker, 0)
assert waited == blocker and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 7
print(json.dumps({"drains": len(tags), "proc_scans": custody.proc_scans}))
"""


def test_concurrent_teardown_drains_share_one_paced_scan(tmp_path: Path) -> None:
    """#3002: teardown is inside the scan pause, process-wide.

    Eight steps draining behind one leader zombie, every one of them
    polling before the pause is released, cost one ``/proc`` scan between
    them and none at all while paused. A drain beginning after that scan
    does not stop on it, and one whose adoptee's ``waitpid`` fails waits
    for the paced retry instead of reading the scan as clean.
    """
    scenario = tmp_path / "concurrent_drain_scenario.py"
    scenario.write_text(_CONCURRENT_DRAIN_SCENARIO, encoding="utf-8")
    proc = subprocess.run(
        [PY, str(scenario), str(REPO_ROOT / "py/dagrun/orphan_custody.py")],
        capture_output=True,
        text=True,
        timeout=240,
        check=False,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    report = json.loads(proc.stdout.strip().splitlines()[-1])
    assert report == {"drains": 8, "proc_scans": 3}
