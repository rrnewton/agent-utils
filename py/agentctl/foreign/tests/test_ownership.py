"""Generation-safe process ownership: pinning, tree cleanup, and their refusals.

Every process these tests signal is one they started (or a descendant of one).
PID and process-group reuse are simulated by recording a stale start tick or
boot identity for a live child and asserting that the child survives.
"""
from __future__ import annotations

import ast
import contextlib
import json
import os
import secrets
import shutil
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Protocol

import pytest

from agentctl.foreign import agent_runner, lib, ownership
from agentctl.procstat import ProcessStat

PY_ROOT = Path(ownership.__file__).resolve().parents[2]
SLEEP = (sys.executable, "-c", "import time; time.sleep(30)")


# --------------------------------------------------------------------------- #
# Helpers
# --------------------------------------------------------------------------- #


def _stat(pid: int) -> ProcessStat | None:
    try:
        return ownership.read_stat(pid)
    except lib.AgentOperationError:
        return None


def _running(pid: int, starttime: int | None = None) -> bool:
    current = _stat(pid)
    return (current is not None and current.state not in ("Z", "X", "x")
            and (starttime is None or current.starttime == starttime))


def _wait_until(predicate: Callable[[], bool], timeout: float = 10.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.02)
    return predicate()


def _identity(pid: int) -> ownership.ProcessIdentity:
    current = ownership.read_stat(pid)
    assert current is not None
    return ownership.ProcessIdentity(pid, str(current.starttime), ownership.current_boot_id())


class _Descendants:
    """Processes this test started, directly or through its children.

    Teardown pins each by start tick and kills it only through a pidfd, so a
    number the kernel has meanwhile reused is never touched.
    """

    def __init__(self) -> None:
        self.processes: dict[int, int] = {}

    def add(self, pid: int) -> int:
        current = _stat(pid)
        if current is not None:
            self.processes[pid] = current.starttime
        return pid

    def alive(self, pid: int) -> bool:
        return _running(pid, self.processes.get(pid))

    def cleanup(self) -> None:
        for pid, starttime in self.processes.items():
            result = ownership.pin(ownership.ProcessIdentity(pid, str(starttime), ownership.current_boot_id()))
            if result.process is not None:
                with result.process as process:
                    process.send(signal.SIGKILL)
                    process.wait(5)


@pytest.fixture()
def descendants() -> Iterator[_Descendants]:
    tracked = _Descendants()
    try:
        yield tracked
    finally:
        tracked.cleanup()


@pytest.fixture()
def child(descendants: _Descendants) -> Iterator[subprocess.Popen[bytes]]:
    process = subprocess.Popen(SLEEP, start_new_session=True)
    descendants.add(process.pid)
    try:
        yield process
    finally:
        with contextlib.suppress(OSError):
            process.kill()
        process.wait(timeout=5)


_TREE = r'''
import json, os, subprocess, sys, time
out, mode = sys.argv[1], sys.argv[2]
clean = {"PATH": os.environ.get("PATH", "")}
sleep = [sys.executable, "-c", "import time; time.sleep(30)"]
pids = {}
pids["session_child"] = subprocess.Popen(sleep).pid
pids["escapee_with_generation"] = subprocess.Popen(sleep, start_new_session=True).pid
pids["session_without_generation"] = subprocess.Popen(sleep, env=clean).pid
read, write = os.pipe()
middle = os.fork()
if middle == 0:
    os.setsid()
    grandchild = os.fork()
    if grandchild == 0:
        os.execve(sys.executable, sleep, clean)
    os.write(write, str(grandchild).encode())
    os._exit(0)
os.waitpid(middle, 0)
pids["double_fork_without_generation"] = int(os.read(read, 32))
pids["leader"] = os.getpid()
temporary = out + ".tmp"
with open(temporary, "w") as stream:
    json.dump(pids, stream)
os.replace(temporary, out)
if mode == "exit":
    sys.exit(0)
time.sleep(30)
'''

_DRIVER = r'''
import json, os, sys
sys.path.insert(0, sys.argv[1])
from pathlib import Path
from agentctl.foreign import ownership
argv, record_path = json.loads(sys.argv[2]), Path(sys.argv[3])
if os.environ.get("TEST_NO_PIDFD") == "1":
    ownership.pidfds_supported = lambda: False
ownership.set_child_subreaper()
def record(value):
    temporary = record_path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value.document("recorded")))
    os.replace(temporary, record_path)
stat = ownership.read_stat(os.getpid())
runner = ownership.ProcessIdentity(os.getpid(), str(stat.starttime), ownership.current_boot_id())
proc = ownership.spawn_owned_harness(argv, cwd=str(record_path.parent), stdin=False, runner=runner, record=record)
print("spawned", proc.pid, flush=True)
command = sys.stdin.readline().strip()
if command == "kill_tree":
    report = proc.kill_tree()
    proc.wait()
elif command == "wait":
    proc.wait()
    report = proc.cleanup
else:
    raise SystemExit(f"unknown command {command!r}")
proc.finish()
print(json.dumps({"returncode": proc.returncode,
                  "complete": report is None or report.complete,
                  "killed": 0 if report is None else report.killed,
                  "describe": "" if report is None else report.describe()}), flush=True)
sys.stdin.readline()
'''


class _Runner:
    """A stand-in runner process owning one harness tree."""

    def __init__(self, tmp_path: Path, descendants: _Descendants, mode: str,
                 *, environment: dict[str, str] | None = None) -> None:
        self.tmp_path = tmp_path
        self.descendants = descendants
        tree = tmp_path / "tree.py"
        tree.write_text(_TREE)
        driver = tmp_path / "driver.py"
        driver.write_text(_DRIVER)
        self.pids_path = tmp_path / "pids.json"
        self.record_path = tmp_path / "record.json"
        env = dict(os.environ)
        env.pop(ownership.CGROUP_MODE_ENV, None)
        env.update(environment or {})
        self.process = subprocess.Popen(
            [sys.executable, str(driver), str(PY_ROOT),
             json.dumps([sys.executable, str(tree), str(self.pids_path), mode]), str(self.record_path)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
        )
        descendants.add(self.process.pid)
        assert self.process.stdout is not None
        line = self.process.stdout.readline()
        assert line.startswith("spawned"), (line, self.process.stderr.read() if self.process.stderr else "")
        assert _wait_until(self.pids_path.exists), "harness tree never reported"
        self.pids: dict[str, int] = json.loads(self.pids_path.read_text())
        for pid in self.pids.values():
            descendants.add(pid)
        self.record = ownership.parse_harness_record(json.loads(self.record_path.read_text()))

    def command(self, word: str) -> dict[str, object]:
        assert self.process.stdin is not None and self.process.stdout is not None
        self.process.stdin.write(word + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        assert line, self.process.stderr.read() if self.process.stderr else ""
        value: object = json.loads(line)
        assert isinstance(value, dict)
        return value

    def crash(self) -> None:
        self.process.kill()
        self.process.communicate(timeout=10)

    def close(self) -> None:
        if self.process.poll() is None:
            with contextlib.suppress(BrokenPipeError):
                assert self.process.stdin is not None
                self.process.stdin.write("\n")
                self.process.stdin.flush()
            try:
                self.process.communicate(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.communicate(timeout=10)


class _RunnerFactory(Protocol):
    def __call__(self, mode: str, *, environment: dict[str, str] | None = None) -> _Runner: ...


@pytest.fixture()
def runner_factory(tmp_path: Path, descendants: _Descendants) -> Iterator[_RunnerFactory]:
    created: list[_Runner] = []

    def make(mode: str, *, environment: dict[str, str] | None = None) -> _Runner:
        directory = tmp_path / f"runner-{len(created)}"
        directory.mkdir()
        runner = _Runner(directory, descendants, mode, environment=environment)
        created.append(runner)
        return runner

    try:
        yield make
    finally:
        for runner in created:
            runner.close()


def _all_gone(descendants: _Descendants, pids: dict[str, int], timeout: float = 5.0) -> list[str]:
    """Labels of tracked processes still alive after ``timeout``."""
    deadline = time.monotonic() + timeout
    while True:
        alive = [label for label, pid in pids.items() if descendants.alive(pid)]
        if not alive or time.monotonic() >= deadline:
            return alive
        time.sleep(0.02)


def _gone(descendants: _Descendants, pid: int, timeout: float = 5.0) -> bool:
    return not _all_gone(descendants, {"process": pid}, timeout)


def _generation_holders(generation: str) -> list[int]:
    holders = []
    for stat in ownership._scan_processes():
        if stat.state not in ("Z", "X", "x") and ownership.carries_generation(stat.pid, generation):
            holders.append(stat.pid)
    return holders


# --------------------------------------------------------------------------- #
# Pinning and same-boot identity
# --------------------------------------------------------------------------- #


def test_pin_requires_the_recorded_boot_and_start_tick(child: subprocess.Popen[bytes]) -> None:
    exact = _identity(child.pid)
    pinned = ownership.pin(exact)
    assert pinned.verdict == ownership.ALIVE and pinned.process is not None
    pinned.process.close()

    stale = ownership.ProcessIdentity(child.pid, str(int(exact.started_at or "0") + 1), exact.boot_id)
    assert ownership.pin(stale).verdict == ownership.GONE

    other_boot = ownership.ProcessIdentity(child.pid, exact.started_at, "00000000-0000-4000-8000-000000000000")
    result = ownership.pin(other_boot)
    assert result.verdict == ownership.GONE and "earlier boot" in result.reason

    legacy = ownership.ProcessIdentity(child.pid, exact.started_at, None)
    assert ownership.pin(legacy).verdict == ownership.UNPROVEN
    proven = ownership.pin(legacy, legacy_proof=lambda pid, _stat: pid == child.pid)
    assert proven.verdict == ownership.ALIVE and proven.process is not None
    proven.process.close()

    without_start = ownership.ProcessIdentity(child.pid, None, exact.boot_id)
    assert ownership.pin(without_start).verdict == ownership.UNPROVEN
    assert _running(child.pid)


def test_pin_einval_on_a_live_process_is_unproven_never_dead(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """pidfd_open EINVAL (the number names a thread, #1938) must fail closed."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    result = ownership.pin(exact)
    assert result.verdict == ownership.UNPROVEN and result.process is None
    assert _running(child.pid, int(exact.started_at or "0"))


def test_pin_einval_with_an_unreadable_stat_raises_unknown(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """EINVAL must not swallow a procfs read error as death (#1938 review)."""
    exact = _identity(child.pid)
    real_open, real_read = os.pidfd_open, ownership._read_stat_bytes

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    def unreadable(pid: int) -> bytes:
        if pid == child.pid:
            raise PermissionError(13, "Permission denied")
        return real_read(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    monkeypatch.setattr(ownership, "_read_stat_bytes", unreadable)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.pin(exact)
    assert caught.value.code == "runner_identity_unknown"
    assert child.poll() is None


def test_pin_einval_with_a_malformed_stat_raises_unknown(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """EINVAL plus a stably malformed stat record raises, never certifies (#1938 review)."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    monkeypatch.setattr(ownership, "_read_stat_bytes", lambda pid: b"not a stat record")
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.pin(exact)
    assert caught.value.code == "runner_identity_unknown"
    assert child.poll() is None


def test_stop_process_refuses_a_live_exact_match_under_einval(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """stop_process under EINVAL refuses and leaves the child untouched (#1938 review)."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.stop_process(exact, grace=0)
    assert caught.value.code == "runner_identity_unproven"
    assert _running(child.pid, int(exact.started_at or "0"))


def test_pin_enoent_on_a_live_process_is_unproven_never_dead(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """pidfd_open ENOENT (Linux 7.1 thread refusal, #2027) must fail closed."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(2, "No such file or directory")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    result = ownership.pin(exact)
    assert result.verdict == ownership.UNPROVEN and result.process is None
    assert _running(child.pid, int(exact.started_at or "0"))


def test_pin_enoent_with_a_malformed_stat_raises_unknown(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """ENOENT must not swallow a procfs read error as death (#2027)."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(2, "No such file or directory")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    monkeypatch.setattr(ownership, "_read_stat_bytes", lambda pid: b"not a stat record")
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.pin(exact)
    assert caught.value.code == "runner_identity_unknown"
    assert child.poll() is None


def test_stop_process_refuses_a_live_exact_match_under_enoent(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """stop_process under ENOENT refuses and leaves the child untouched (#2027)."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(2, "No such file or directory")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.stop_process(exact, grace=0)
    assert caught.value.code == "runner_identity_unproven"
    assert _running(child.pid, int(exact.started_at or "0"))


def test_pin_enoent_with_no_such_task_in_procfs_is_gone(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Forced ENOENT plus no task in procfs is the only ENOENT death proof (#2027).

    Seam-based: procfs is scripted absent for the child's pid, so no real
    reaped pid (and no pid-reuse window) is involved; the child stays alive
    and unsignalled while the verdict is read.
    """
    identity = _identity(child.pid)
    real_open, real_read = os.pidfd_open, ownership._read_stat_bytes

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(2, "No such file or directory")
        return real_open(pid)

    def absent(pid: int) -> bytes:
        if pid == child.pid:
            raise FileNotFoundError(2, "No such file or directory")
        return real_read(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    monkeypatch.setattr(ownership, "_read_stat_bytes", absent)
    result = ownership.pin(identity)
    assert result.verdict == ownership.GONE and result.process is None
    assert child.poll() is None


def test_pin_einval_on_a_thread_is_unproven_even_with_stale_ticks(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Forced EINVAL with Tgid != pid in procfs is unproven (#2027 review).

    On Linux 7.1 this branch never runs against the real kernel (which
    answers ENOENT), so the errno is forced and procfs is the real one.
    """
    script = (
        "import threading, time\n"
        "threading.Thread(target=lambda: (print(threading.get_native_id(), flush=True),"
        " time.sleep(30)), daemon=True).start()\n"
        "time.sleep(30)\n"
    )
    proc = subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, text=True)
    descendants.add(proc.pid)
    try:
        assert proc.stdout is not None
        tid = int(proc.stdout.readline())
        assert tid != proc.pid
        leader = _identity(proc.pid)
        real_open = os.pidfd_open

        def refuse(pid: int) -> int:
            if pid == tid:
                raise OSError(22, "Invalid argument")
            return real_open(pid)

        monkeypatch.setattr(os, "pidfd_open", refuse)
        stale = ownership.ProcessIdentity(
            tid, str(int(leader.started_at or "0") + 999), leader.boot_id)
        result = ownership.pin(stale)
        assert result.verdict == ownership.UNPROVEN and result.process is None
        assert _running(proc.pid)
    finally:
        proc.kill()
        proc.wait(timeout=5)


def test_pin_einval_with_unreadable_status_falls_back_to_ticks(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """EINVAL with no readable Tgid falls back to the ticks compare (#2027 review)."""
    exact = _identity(child.pid)
    real_open = os.pidfd_open

    def refuse(pid: int) -> int:
        if pid == child.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(os, "pidfd_open", refuse)
    monkeypatch.setattr(ownership, "_read_tgid", lambda pid: None)
    stale = ownership.ProcessIdentity(
        child.pid, str(int(exact.started_at or "0") + 1), exact.boot_id)
    assert ownership.pin(stale).verdict == ownership.GONE
    result = ownership.pin(exact)
    assert result.verdict == ownership.UNPROVEN and result.process is None
    assert _running(child.pid, int(exact.started_at or "0"))


def test_a_reaped_session_leader_whose_session_lives_on_pins_gone(
    descendants: _Descendants,
) -> None:
    """Real kernel: a reaped session leader EINVALs pidfd_open while its
    session survives; pin must still certify gone from procfs (#1938 review)."""
    script = (
        "import subprocess, sys, time\n"
        "child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])\n"
        "print(child.pid, flush=True)\n"
        "time.sleep(0.2)\n"
    )
    leader = subprocess.Popen(
        [sys.executable, "-c", script], start_new_session=True,
        stdout=subprocess.PIPE, text=True,
    )
    descendants.add(leader.pid)
    assert leader.stdout is not None
    session_child = int(leader.stdout.readline())
    descendants.add(session_child)
    identity = _identity(leader.pid)
    leader.wait(timeout=5)
    assert _wait_until(lambda: ownership._quiet_stat(leader.pid) is None)
    result = ownership.pin(identity)
    assert result.verdict == ownership.GONE and result.process is None
    assert _running(session_child)


def test_a_skipped_cgroup_member_is_reported_remaining_and_never_signalled(
    tmp_path: Path, child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A cgroup member pidfd_open refuses (EINVAL) stays remaining (#1938 review)."""
    directory = tmp_path / "agentctl-harness-fake"
    directory.mkdir()
    (directory / "cgroup.events").write_text("populated 1\n")
    (directory / "cgroup.procs").write_text(f"{child.pid}\n")

    def refuse(pid: int) -> int:
        raise OSError(22, "Invalid argument")

    monkeypatch.setattr(ownership, "_open_pidfd", refuse)
    monkeypatch.setattr(ownership, "_cgroup_relative", lambda path: "/agentctl-harness-fake")
    killed, remaining = ownership._kill_cgroup(directory, time.monotonic() + 0.2)
    assert killed == 1
    assert any(f"pid {child.pid}" in item for item in remaining), remaining
    assert _running(child.pid)


def test_cgroup_events_without_empty_proof_reports_remaining(
    tmp_path: Path, child: subprocess.Popen[bytes],
) -> None:
    """Unreadable or malformed cgroup.events never reads as empty (#1952).

    A directory in place of the file forces a non-ENOENT read error without
    depending on permissions. Non-empty fake directories would survive rmdir
    in any case, so their decisive evidence is the remaining report; the
    bare live directory below is decisive on removal itself.
    """
    def make(name: str) -> Path:
        directory = tmp_path / name
        directory.mkdir()
        return directory

    def kill(directory: Path) -> tuple[int, list[str]]:
        return ownership._kill_cgroup(directory, time.monotonic() + 0.05)

    def synthetic(directory: Path) -> list[str]:
        return [f"cgroup {directory} (not proven empty)"]

    named = make("unreadable-named")
    (named / "cgroup.events").mkdir()
    (named / "cgroup.procs").write_text(f"{child.pid}\n")
    (named / "cgroup.kill").write_text("")
    killed, remaining = kill(named)
    assert killed == 1
    assert (named / "cgroup.kill").read_text() == "1\n"
    assert len(remaining) == 1 and f"pid {child.pid}" in remaining[0] and str(named) in remaining[0]
    assert not ownership.CleanupReport(ownership.CONTAINMENT_CGROUP, remaining=remaining).complete
    assert named.is_dir() and _running(child.pid)

    for name in ("unreadable-empty", "unreadable-procs"):
        directory = make(name)
        (directory / "cgroup.events").mkdir()
        if name == "unreadable-procs":
            (directory / "cgroup.procs").mkdir()
        else:
            (directory / "cgroup.procs").write_text("")
        assert kill(directory) == (0, synthetic(directory))
        assert directory.is_dir()

    missing_key = make("missing-populated")
    (missing_key / "cgroup.events").write_text("frozen 0\n")
    (missing_key / "cgroup.procs").write_text(f"{child.pid}\n")
    (missing_key / "cgroup.kill").write_text("")
    killed, remaining = kill(missing_key)
    assert killed == 1 and (missing_key / "cgroup.kill").read_text() == "1\n"
    assert len(remaining) == 1 and f"pid {child.pid}" in remaining[0]

    for name, events in (
        ("malformed", "populated 2\n"),
        ("populated-empty-procs", "populated 1\n"),
        ("live-without-events", None),
    ):
        directory = make(name)
        if events is not None:
            (directory / "cgroup.events").write_text(events)
        (directory / "cgroup.procs").write_text("")
        assert kill(directory) == (0, synthetic(directory))

    # Exactly one populated key: neither order may pick a winner.
    for name, events in (
        ("duplicate-1-0", "populated 1\npopulated 0\n"),
        ("duplicate-0-1", "populated 0\npopulated 1\n"),
        ("duplicate-0-0", "populated 0\npopulated 0\n"),
    ):
        directory = make(name)
        (directory / "cgroup.events").write_text(events)
        (directory / "cgroup.procs").write_text("")
        assert ownership._cgroup_populated_verdict(directory) is None
        assert kill(directory) == (0, synthetic(directory))

    invalid = make("invalid-utf8")
    (invalid / "cgroup.events").write_bytes(b"populated 0\n\xff\n")
    (invalid / "cgroup.procs").write_text("")
    assert ownership._cgroup_populated_verdict(invalid) is None
    assert kill(invalid) == (0, synthetic(invalid))

    # Malformed member tokens name nobody and never abort cleanup. A
    # superscript passes str.isdigit(), and a long digit run exceeds the
    # integer conversion limit; the valid member is still named.
    malformed_procs = make("malformed-procs")
    (malformed_procs / "cgroup.events").write_text("frozen 0\n")
    (malformed_procs / "cgroup.procs").write_text(
        f"² {child.pid} 0 2147483648 {'9' * 5000} {'0' * 5000}\n")
    (malformed_procs / "cgroup.kill").write_text("")
    killed, remaining = kill(malformed_procs)
    assert killed == 1 and len(remaining) == 1 and f"pid {child.pid}" in remaining[0]

    # A bare directory is decisive on removal: rmdir would remove it.
    bare = make("bare-live")
    assert kill(bare) == (0, synthetic(bare))
    assert bare.is_dir()

    # A transient read error is waited out, not reported incomplete early.
    transient = make("transient-events")
    (transient / "cgroup.events").mkdir()
    (transient / "cgroup.procs").write_text(f"{child.pid}\n")
    (transient / "cgroup.kill").write_text("")

    def recover() -> None:
        (transient / "cgroup.events").rmdir()
        (transient / "cgroup.events").write_text("populated 0\n")

    timer = threading.Timer(0.1, recover)
    timer.start()
    try:
        assert ownership._kill_cgroup(transient, time.monotonic() + 5) == (1, [])
    finally:
        timer.join()

    # A directory removed between the cgroup.kill check and its write is
    # the gone case, not an abort.
    vanished = make("vanished-on-kill")
    (vanished / "cgroup.events").write_text("populated 1\n")
    (vanished / "cgroup.procs").write_text(f"{child.pid}\n")
    (vanished / "cgroup.kill").write_text("")

    def vanish(self: Path, *args: object, **kwargs: object) -> int:
        shutil.rmtree(vanished)
        raise FileNotFoundError(str(self))

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(Path, "write_text", vanish)
        assert kill(vanished) == (1, [])
    assert not vanished.exists()

    empty = make("populated-zero")
    (empty / "cgroup.events").write_text("populated 0\n")
    (empty / "cgroup.procs").write_text(f"{child.pid}\n")
    assert kill(empty) == (1, [])
    assert kill(tmp_path / "missing") == (0, [])
    not_directory = tmp_path / "not-a-directory"
    not_directory.write_text("")
    assert kill(not_directory) == (0, synthetic(not_directory))


def test_finish_refuses_a_cgroup_not_proven_empty(tmp_path: Path) -> None:
    """finish keeps the leader handle until cgroup.events proves empty (#1952)."""
    def finished(directory: Path) -> tuple[ownership.OwnedHarnessProcess, ownership.PinnedProcess]:
        proc = ownership.OwnedHarnessProcess([sys.executable, "-c", "pass"], text=True)
        assert proc.wait(timeout=5) == 0
        read_fd, write_fd = os.pipe()
        os.close(write_fd)
        handle = ownership.PinnedProcess(proc.pid, read_fd, 1)
        proc._bind(
            ownership.HarnessRecord(
                runner=ownership.ProcessIdentity(os.getpid(), None),
                leader=ownership.ProcessIdentity(proc.pid, None),
                process_group=proc.pid,
                generation=None,
                containment=ownership.CONTAINMENT_CGROUP,
                cgroup=directory,
            ),
            handle,
        )
        return proc, handle

    directory = tmp_path / "cgroup"
    directory.mkdir()
    (directory / "cgroup.events").mkdir()
    proc, handle = finished(directory)
    try:
        assert proc.finish() is False
        assert handle.descriptor >= 0 and directory.is_dir()
        # A live directory without cgroup.events is not the gone case.
        (directory / "cgroup.events").rmdir()
        assert proc.finish() is False
        assert handle.descriptor >= 0 and directory.is_dir()
        (directory / "cgroup.events").write_text("populated 0\n")
        assert proc.finish() is True
        with pytest.raises(ValueError, match="pidfd is closed"):
            _ = handle.descriptor
    finally:
        handle.close()

    proc, handle = finished(tmp_path / "missing")
    try:
        assert proc.finish() is True
    finally:
        handle.close()


def test_tree_alive_refuses_duplicate_or_unreadable_populated(tmp_path: Path) -> None:
    """tree_alive shares the cleanup parser: no duplicate winner, no raw
    decode error (#1952)."""
    directory = tmp_path / "cgroup"
    directory.mkdir()
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(os.getpid(), None),
        leader=ownership.ProcessIdentity(os.getpid(), None, ownership.current_boot_id()),
        process_group=os.getpid(),
        generation=None,
        containment=ownership.CONTAINMENT_CGROUP,
        cgroup=directory,
    )
    for events in (b"populated 1\npopulated 0\n", b"populated 0\npopulated 1\n",
                   b"populated 0\n\xff\n"):
        (directory / "cgroup.events").write_bytes(events)
        with pytest.raises(ownership.AgentOperationError) as caught:
            ownership.tree_alive(record)
        assert caught.value.code == "harness_identity_unknown"
    (directory / "cgroup.events").write_text("populated 0\n")
    assert ownership.tree_alive(record) is None


def test_pin_a_thread_id_is_never_the_recorded_leader(descendants: _Descendants) -> None:
    """A live non-leader thread id is refused by pidfd_open (EINVAL on older
    kernels, ENOENT on Linux 7.1); pinning it proves nothing on either."""
    script = (
        "import threading, time\n"
        "threading.Thread(target=lambda: (print(threading.get_native_id(), flush=True),"
        " time.sleep(30)), daemon=True).start()\n"
        "time.sleep(30)\n"
    )
    proc = subprocess.Popen([sys.executable, "-c", script], stdout=subprocess.PIPE, text=True)
    descendants.add(proc.pid)
    try:
        assert proc.stdout is not None
        tid = int(proc.stdout.readline())
        assert tid != proc.pid
        leader = _identity(proc.pid)
        result = ownership.pin(ownership.ProcessIdentity(tid, leader.started_at, leader.boot_id))
        assert result.verdict == ownership.UNPROVEN and result.process is None
        assert _running(proc.pid)
    finally:
        proc.kill()
        proc.wait(timeout=5)


def test_stop_process_never_signals_a_reused_pid_or_an_earlier_boot(child: subprocess.Popen[bytes]) -> None:
    """Adversarial: the recorded number now names an unrelated live process."""
    exact = _identity(child.pid)
    for recorded in (
        ownership.ProcessIdentity(child.pid, str(int(exact.started_at or "0") - 1), exact.boot_id),
        ownership.ProcessIdentity(child.pid, exact.started_at, "00000000-0000-4000-8000-000000000000"),
    ):
        assert ownership.stop_process(recorded, grace=0) is False
        assert lib.terminate_runner_identity(recorded, grace=0) is False
    time.sleep(0.05)
    assert _running(child.pid, int(exact.started_at or "0"))


def test_stop_process_terminates_then_kills_through_the_pidfd(descendants: _Descendants) -> None:
    stubborn = subprocess.Popen(
        [sys.executable, "-c", "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); "
         "print('ready', flush=True); time.sleep(30)"],
        stdout=subprocess.PIPE, text=True,
    )
    descendants.add(stubborn.pid)
    assert stubborn.stdout is not None and stubborn.stdout.readline() == "ready\n"
    started = time.monotonic()
    assert ownership.stop_process(_identity(stubborn.pid), grace=0.3) is True
    assert stubborn.wait(timeout=5) == -signal.SIGKILL
    assert time.monotonic() - started >= 0.3


def test_a_process_that_outlives_sigkill_is_reported_not_forgotten(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    """D-state stand-in: the pidfd never reports an exit within the bound."""
    monkeypatch.setattr(ownership.PinnedProcess, "wait", lambda _self, _timeout: False)
    monkeypatch.setattr(ownership.PinnedProcess, "send", lambda _self, _signum: True)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.stop_process(_identity(child.pid), grace=0, kill_wait=0.05)
    assert caught.value.code == "runner_stop_incomplete"
    assert f"pid {child.pid}" in caught.value.message


def test_unsupported_pidfds_refuse_rather_than_signal_by_number(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ownership, "pidfds_supported", lambda: False)
    signals: list[tuple[int, int]] = []
    monkeypatch.setattr(os, "kill", lambda pid, signum: signals.append((pid, signum)))
    monkeypatch.setattr(os, "killpg", lambda pid, signum: signals.append((pid, signum)))
    identity = _identity(child.pid)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.stop_process(identity, grace=0)
    assert caught.value.code == "pidfd_unsupported"
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(os.getpid(), str(_identity(os.getpid()).started_at), identity.boot_id),
        leader=identity, process_group=child.pid, generation=secrets.token_hex(16),
        containment=ownership.CONTAINMENT_PROCESS,
    )
    with pytest.raises(lib.AgentOperationError) as tree:
        ownership.kill_harness_tree(record)
    assert tree.value.code == "pidfd_unsupported"
    assert signals == []
    # A positively dead identity needs no pidfd to be recognized as gone.
    assert ownership.stop_process(
        ownership.ProcessIdentity(child.pid, str(int(identity.started_at or "0") + 1), identity.boot_id),
        grace=0,
    ) is False
    assert _running(child.pid)


def _fake_stat_record(pid: int, starttime: int) -> bytes:
    tail = ["S", "10", "20", "20", *(["0"] * 15), str(starttime), *(["0"] * 30)]
    return f"{pid} (fake proc) {' '.join(tail)}\n".encode()


def test_read_stat_treats_an_exited_process_record_as_gone(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
) -> None:
    fake_proc = tmp_path / "proc"
    (fake_proc / "4243").mkdir(parents=True)
    (fake_proc / "4243" / "stat").write_bytes(b"")
    monkeypatch.setattr(ownership, "PROC", fake_proc)
    # An empty record is what a teardown read leaves behind (#1495).
    assert ownership.read_stat(4243) is None
    # A missing record is positive disappearance.
    assert ownership.read_stat(7777) is None
    # A record that stays readable and malformed still refuses.
    (fake_proc / "5555").mkdir(parents=True)
    (fake_proc / "5555" / "stat").write_bytes(b"garbage")
    with pytest.raises(lib.AgentOperationError, match="cannot parse"):
        ownership.read_stat(5555)

    # A truncated record that vanishes on re-read is a process mid-exit.
    script: Iterator[bytes | FileNotFoundError] = iter(
        [b"4244 (fake) S 10", FileNotFoundError("gone")]
    )

    def vanishing(_pid: int) -> bytes:
        item = next(script)
        if isinstance(item, FileNotFoundError):
            raise item
        return item

    monkeypatch.setattr(ownership, "_read_stat_bytes", vanishing)
    assert ownership.read_stat(4244) is None

    # A truncated record that a re-read completes is the live record.
    reads = iter([b"4245 (fake) S 10", _fake_stat_record(4245, 777)])
    monkeypatch.setattr(
        ownership, "_read_stat_bytes", lambda _pid: next(reads),
    )
    stat = ownership.read_stat(4245)
    assert stat is not None and stat.starttime == 777


def test_unreadable_boot_identity_is_not_a_death_certificate(
    child: subprocess.Popen[bytes], monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
) -> None:
    fake_proc = tmp_path / "proc"
    (fake_proc / "sys/kernel/random").mkdir(parents=True)
    (fake_proc / "sys/kernel/random/boot_id").write_text("not-a-uuid\n")
    monkeypatch.setattr(ownership, "PROC", fake_proc)
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.pin(ownership.ProcessIdentity(child.pid, "1", "00000000-0000-4000-8000-000000000000"))
    assert caught.value.code == "runner_identity_unknown"


# --------------------------------------------------------------------------- #
# Records
# --------------------------------------------------------------------------- #


def test_harness_records_round_trip_and_reject_malformed_ownership(tmp_path: Path) -> None:
    generation = secrets.token_hex(16)
    boot = ownership.current_boot_id()
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(10, "100", boot), leader=ownership.ProcessIdentity(11, "101", boot),
        process_group=11, generation=generation, containment=ownership.CONTAINMENT_PROCESS,
    )
    document = record.document("now")
    assert {"runner_pid", "runner_started_at", "pid", "started_at"} <= set(document)
    assert ownership.parse_harness_record(json.loads(json.dumps(document))) == record
    legacy = ownership.parse_harness_record(
        {"runner_pid": 10, "runner_started_at": "100", "pid": 11, "started_at": "101"})
    assert legacy.legacy and legacy.generation is None and legacy.leader.boot_id is None
    broken_documents: list[object] = [
        {**document, "generation": "short"},
        {**document, "boot_id": "nope"},
        {**document, "containment": "cgroup"},
        {**document, "containment": "cgroup", "cgroup": "/sys/fs/cgroup/other"},
        {**document, "containment": "cgroup", "cgroup": f"relative/agentctl-harness-{generation}"},
        {**document, "cgroup": f"/sys/fs/cgroup/agentctl-harness-{generation}"},
        {**document, "schema": "agentctl-headless-harness/v9"},
        {**document, "pid": True},
        [],
    ]
    for broken in broken_documents:
        with pytest.raises(lib.AgentOperationError) as caught:
            ownership.parse_harness_record(broken)
        assert caught.value.code == "harness_identity_unknown"


# --------------------------------------------------------------------------- #
# Harness trees
# --------------------------------------------------------------------------- #


def test_spawn_holds_the_harness_inert_until_its_record_is_durable(tmp_path: Path) -> None:
    marker = tmp_path / "executed"
    observed: list[str] = []

    def record(value: ownership.HarnessRecord) -> None:
        cmdline = (Path("/proc") / str(value.leader.pid) / "cmdline").read_bytes().split(b"\0")
        observed.append(os.fsdecode(cmdline[1]))
        assert not marker.exists()

    runner = ownership.ProcessIdentity(os.getpid(), str(_identity(os.getpid()).started_at),
                                       ownership.current_boot_id())
    script = f"from pathlib import Path; Path({str(marker)!r}).write_text('ran')"
    proc = ownership.spawn_owned_harness([sys.executable, "-c", script], cwd=str(tmp_path), stdin=False,
                                         runner=runner, record=record)
    assert proc.wait(timeout=10) == 0
    assert proc.finish()
    assert observed and observed[0].endswith("_launch_gate.py")
    assert marker.read_text() == "ran"

    def refuse(_value: ownership.HarnessRecord) -> None:
        raise OSError("disk full")

    with pytest.raises(OSError, match="disk full"):
        ownership.spawn_owned_harness([sys.executable, "-c", script.replace("ran", "late")],
                                      cwd=str(tmp_path), stdin=False, runner=runner, record=refuse)
    assert marker.read_text() == "ran"
    with pytest.raises(FileNotFoundError):
        ownership.spawn_owned_harness(["definitely-not-an-installed-harness"], cwd=str(tmp_path),
                                      stdin=False, runner=runner, record=record)


def test_runner_kill_tree_reaches_session_members_escapees_and_orphans(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    runner = runner_factory("sleep")
    result = runner.command("kill_tree")
    assert result["complete"] is True, result
    assert _all_gone(descendants, runner.pids) == []


def test_leftovers_are_swept_before_the_exited_leader_is_reaped(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    """Leader-dead/child-live inside the runner: the zombie leader pins its session."""
    runner = runner_factory("exit")
    result = runner.command("wait")
    assert result["returncode"] == 0 and result["complete"] is True, result
    assert int(str(result["killed"])) >= 4
    assert _all_gone(descendants, runner.pids) == []


def test_another_process_cleans_a_crashed_runners_tree_by_proof_only(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    """Runner and leader are dead; only the generation still proves membership."""
    runner = runner_factory("sleep")
    runner.crash()
    pids = runner.pids
    # The leader carries the runner's parent-death signal and dies with it.
    assert _gone(descendants, pids["leader"])
    assert all(descendants.alive(pids[label]) for label in (
        "session_child", "escapee_with_generation", "session_without_generation",
        "double_fork_without_generation"))
    report = ownership.kill_harness_tree(runner.record, wait_s=5)
    assert report.complete, report.describe()
    assert _gone(descendants, pids["session_child"])
    assert _gone(descendants, pids["escapee_with_generation"])
    # Same session number, but the leader no longer holds it: not proven, not signalled.
    time.sleep(0.1)
    assert descendants.alive(pids["session_without_generation"])
    assert any(f"pid {pids['session_without_generation']}" in item for item in report.unproven)
    assert descendants.alive(pids["double_fork_without_generation"])


def test_another_process_cleans_a_live_runners_tree(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    runner = runner_factory("sleep")
    report = ownership.kill_harness_tree(runner.record, wait_s=5)
    assert report.complete and report.converged, report.describe()
    assert _all_gone(descendants, runner.pids) == []


def test_without_pidfds_the_runner_peels_only_its_own_unreaped_children(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    runner = runner_factory("sleep", environment={"TEST_NO_PIDFD": "1"})
    result = runner.command("kill_tree")
    assert result["complete"] is True, result
    assert _all_gone(descendants, runner.pids) == []


def test_a_recycled_session_number_is_never_signalled(child: subprocess.Popen[bytes]) -> None:
    """Adversarial: the recorded leader is gone and its number now leads an unrelated session."""
    exact = _identity(child.pid)
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(1, "1", exact.boot_id),
        leader=ownership.ProcessIdentity(child.pid, str(int(exact.started_at or "0") - 1), exact.boot_id),
        process_group=child.pid, generation=secrets.token_hex(16),
        containment=ownership.CONTAINMENT_PROCESS,
    )
    report = ownership.kill_harness_tree(record, wait_s=1)
    assert report.complete and report.killed == 0
    assert any(f"pid {child.pid}" in item for item in report.unproven)
    time.sleep(0.05)
    assert _running(child.pid, int(exact.started_at or "0"))


def _session_sleep(descendants: _Descendants, generation: str | None = None) -> subprocess.Popen[bytes]:
    environment = dict(os.environ)
    environment.pop(ownership.GENERATION_ENV, None)
    if generation is not None:
        environment[ownership.GENERATION_ENV] = generation
    process = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(300)"],
        start_new_session=True, env=environment,
    )
    descendants.add(process.pid)
    return process


def _reaped_leader_and_generation_candidate(
    descendants: _Descendants,
) -> tuple[subprocess.Popen[bytes], ownership.HarnessRecord]:
    """A reaped leader and one live sleep carrying only this turn's generation."""
    leader = _session_sleep(descendants)
    identity = _identity(leader.pid)
    generation = secrets.token_hex(16)
    candidate = _session_sleep(descendants, generation)
    leader.kill()
    leader.wait(timeout=10)
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(1, "1", identity.boot_id),
        leader=identity, process_group=leader.pid, generation=generation,
        containment=ownership.CONTAINMENT_PROCESS,
    )
    return candidate, record


def _reap(process: subprocess.Popen[bytes]) -> None:
    with contextlib.suppress(OSError):
        process.kill()
    process.wait(timeout=10)


def _assert_untouched(process: subprocess.Popen[bytes]) -> None:
    assert process.poll() is None
    current = _stat(process.pid)
    assert current is not None and current.state not in ("T", "t", "Z", "X", "x"), current


def test_an_unprovable_generation_member_is_listed_once_and_never_signalled(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1953: a pidfd refusal names the candidate; repeat rounds do not duplicate it."""
    candidate, record = _reaped_leader_and_generation_candidate(descendants)
    real_open = ownership._open_pidfd

    def refuse(pid: int) -> int | None:
        if pid == candidate.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(ownership, "_open_pidfd", refuse)
    try:
        report = ownership.kill_harness_tree(record, wait_s=120)
        assert report.complete and report.killed == 0, report.describe()
        assert report.unproven == [
            f"pid {candidate.pid} (generation proof; pid {candidate.pid} cannot be pinned: "
            "pidfd_open refused the number)"
        ]
        _assert_untouched(candidate)
    finally:
        _reap(candidate)


def test_a_transient_pidfd_refusal_pinned_by_a_later_round_is_not_listed(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1953: a refusal the no-leader round then pins and kills is not unproven."""
    candidate, record = _reaped_leader_and_generation_candidate(descendants)
    real_open = ownership._open_pidfd
    attempts = 0

    def refuse_first(pid: int) -> int | None:
        nonlocal attempts
        if pid == candidate.pid:
            attempts += 1
            if attempts == 1:
                raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(ownership, "_open_pidfd", refuse_first)
    try:
        report = ownership.kill_harness_tree(record, wait_s=120)
        assert attempts >= 2
        assert report.complete and report.killed == 1, report.describe()
        assert report.unproven == []
        assert candidate.wait(timeout=10) == -signal.SIGKILL
    finally:
        _reap(candidate)


def test_a_candidate_proven_gone_at_the_pin_is_not_listed(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1953: no such process at the pidfd is positive death, not unproven."""
    candidate, record = _reaped_leader_and_generation_candidate(descendants)
    real_open = ownership._open_pidfd

    def gone(pid: int) -> int | None:
        return None if pid == candidate.pid else real_open(pid)

    monkeypatch.setattr(ownership, "_open_pidfd", gone)
    try:
        report = ownership.kill_harness_tree(record, wait_s=120)
        assert report.complete and report.killed == 0 and report.unproven == [], report.describe()
        _assert_untouched(candidate)
    finally:
        _reap(candidate)


def test_an_unprovable_recorded_leader_is_listed_once(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1953: one recorded-leader entry, not that plus a session remnant."""
    leader = _session_sleep(descendants)
    identity = _identity(leader.pid)
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(1, "1", identity.boot_id),
        leader=identity, process_group=leader.pid, generation=None,
        containment=ownership.CONTAINMENT_PROCESS,
    )
    real_open = ownership._open_pidfd

    def refuse(pid: int) -> int | None:
        if pid == leader.pid:
            raise OSError(22, "Invalid argument")
        return real_open(pid)

    monkeypatch.setattr(ownership, "_open_pidfd", refuse)
    try:
        report = ownership.kill_harness_tree(record, wait_s=120)
        assert report.complete and report.killed == 0, report.describe()
        assert report.unproven == [
            f"pid {leader.pid} (recorded leader; pid {leader.pid} cannot be pinned: "
            "pidfd_open refused the number)"
        ]
        _assert_untouched(leader)
    finally:
        _reap(leader)


def test_pin_member_lists_changed_vanished_and_malformed_evidence(
    descendants: _Descendants, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#1953: the proof re-read lists what it cannot prove, and raises nothing."""
    child = _session_sleep(descendants)
    stat = _stat(child.pid)
    assert stat is not None
    starttime = stat.starttime
    identity = _identity(child.pid)
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(1, "1", identity.boot_id),
        leader=identity, process_group=4242, generation=None,
        containment=ownership.CONTAINMENT_PROCESS,
    )
    real_read = ownership._read_stat_bytes
    try:
        # Same starttime in another session (the fake record's session is 20).
        monkeypatch.setattr(
            ownership, "_read_stat_bytes",
            lambda pid: _fake_stat_record(pid, starttime) if pid == child.pid else real_read(pid),
        )
        result = ownership._pin_member(stat, "session", record)
        assert result.verdict == ownership.UNPROVEN and result.handle is None
        assert result.entry == f"pid {child.pid} (session proof; its session changed after it was pinned)"

        reads = 0

        def absent_after_pin(pid: int) -> bytes:
            nonlocal reads
            if pid != child.pid:
                return real_read(pid)
            reads += 1
            if reads == 1:
                return real_read(pid)
            raise FileNotFoundError(2, "No such file or directory")

        monkeypatch.setattr(ownership, "_read_stat_bytes", absent_after_pin)
        result = ownership._pin_member(stat, "session", record)
        assert result.verdict == ownership.UNPROVEN and result.handle is None
        assert result.entry == (
            f"pid {child.pid} (session proof; vanished from procfs while its pidfd was open)"
        )

        reads = 0

        def malformed_after_pin(pid: int) -> bytes:
            nonlocal reads
            if pid != child.pid:
                return real_read(pid)
            reads += 1
            return real_read(pid) if reads == 1 else b"not a stat record"

        monkeypatch.setattr(ownership, "_read_stat_bytes", malformed_after_pin)
        result = ownership._pin_member(stat, "session", record)
        assert result.verdict == ownership.UNPROVEN and result.handle is None
        assert result.entry == (
            f"pid {child.pid} (session proof; cannot parse runner process {child.pid} identity)"
        )
        monkeypatch.undo()
        _assert_untouched(child)
    finally:
        _reap(child)


def test_cleanup_transcript_names_unproven_members(monkeypatch: pytest.MonkeyPatch) -> None:
    """#1953: both runner transcript gates log a complete-but-unproven cleanup."""
    entry = "pid 4242 (generation proof; pidfd_open refused the number)"
    report = ownership.CleanupReport(ownership.CONTAINMENT_PROCESS, unproven=[entry])
    events: list[str] = []
    monkeypatch.setattr(agent_runner, "_append", lambda _name, text: events.append(text))
    proc = ownership.OwnedHarnessProcess([sys.executable, "-c", "pass"], text=True)
    proc.wait(timeout=10)
    proc.cleanup = report
    agent_runner._finish_ownership("worker", proc)
    assert len(events) == 1 and "===HARNESS CLEANUP " in events[0] and entry in events[0]

    events.clear()
    boot = ownership.current_boot_id()
    record = ownership.HarnessRecord(
        runner=ownership.ProcessIdentity(1, "1", boot),
        leader=ownership.ProcessIdentity(4242, "1", boot),
        process_group=4242, generation=None, containment=ownership.CONTAINMENT_PROCESS,
    )
    monkeypatch.setattr(lib, "read_active_harness", lambda _name: record)
    monkeypatch.setattr(ownership, "kill_harness_tree", lambda _record: report)
    monkeypatch.setattr(lib, "remove_active_harness", lambda _name, _record: events.append("removed"))
    agent_runner._clear_previous_harness("worker")
    assert len(events) == 2 and entry in events[0] and events[1] == "removed"


_FORKER = r'''
import os, sys, time
out = sys.argv[1]
spawners = []
for _ in range(4):
    pid = os.fork()
    if pid == 0:
        for _ in range(40):
            if os.fork() == 0:
                time.sleep(30)
                os._exit(0)
            time.sleep(0.01)
        time.sleep(30)
        os._exit(0)
    spawners.append(pid)
open(out, "w").write(" ".join(map(str, spawners)))
time.sleep(30)
'''


def test_processes_forked_during_the_census_are_still_killed(
    tmp_path: Path, descendants: _Descendants,
) -> None:
    script = tmp_path / "forker.py"
    script.write_text(_FORKER)
    started = tmp_path / "started"
    # A recorded runner that is provably gone, so "child of the runner" (here,
    # of pytest) never applies; the generation and session proofs must suffice.
    runner_identity = ownership.ProcessIdentity(os.getpid(), "1", ownership.current_boot_id())
    records: list[ownership.HarnessRecord] = []
    proc = ownership.spawn_owned_harness([sys.executable, str(script), str(started)], cwd=str(tmp_path),
                                         stdin=False, runner=runner_identity, record=records.append)
    descendants.add(proc.pid)
    try:
        assert _wait_until(started.exists)
        generation = records[0].generation
        assert generation is not None
        # Cleanup from outside the runner while all four spawners keep forking.
        report = ownership.kill_harness_tree(records[0], wait_s=8)
        assert report.complete, report.describe()
        assert _wait_until(lambda: not _generation_holders(generation), 5), _generation_holders(generation)
    finally:
        proc.kill()
        proc.wait(timeout=10)
        for holder in _generation_holders(records[0].generation or "-"):
            descendants.add(holder)


def test_incomplete_cleanup_keeps_the_record_and_says_what_remains(
    runner_factory: _RunnerFactory, descendants: _Descendants,
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path,
) -> None:
    runner = runner_factory("sleep")
    survivor = runner.pids["session_child"]
    real_exited = ownership.PinnedProcess.exited
    real_wait = ownership.PinnedProcess.wait

    def exited(self: ownership.PinnedProcess) -> bool:
        return False if self.pid == survivor else real_exited(self)

    def wait(self: ownership.PinnedProcess, timeout: float | None) -> bool:
        return False if self.pid == survivor else real_wait(self, timeout)

    monkeypatch.setattr(ownership.PinnedProcess, "exited", exited)
    monkeypatch.setattr(ownership.PinnedProcess, "wait", wait)
    base = tmp_path / "subagents"
    monkeypatch.setattr(lib, "BASE", base)
    monkeypatch.setattr(lib, "STATE", base / "state")
    monkeypatch.setattr(lib, "REGISTRY", base / "registry.json")
    monkeypatch.setattr(lib, "LOCKFILE", base / ".registry.lock")
    lib.ensure_agent_dirs("stuck")
    lib.active_harness_path("stuck").write_text(runner.record_path.read_text())
    rec = lib.AgentRecord(
        name="stuck", harness="codex", backend="tmux", tmux_target="subagents:stuck", cwd=str(tmp_path),
        model=None, session_id=None, status="busy", runner_pid=runner.record.runner.pid,
        runner_started_at=runner.record.runner.started_at, next_seq=1, created_at=lib.now_iso(),
        last_turn_at=None, runner_boot_id=runner.record.runner.boot_id,
    )
    monkeypatch.setattr(ownership, "KILL_WAIT_S", 0.5)
    with pytest.raises(lib.AgentOperationError) as caught:
        lib.terminate_active_harness(rec)
    assert caught.value.code == "harness_cleanup_incomplete"
    assert f"pid {survivor}" in caught.value.message
    assert lib.active_harness_path("stuck").exists()
    monkeypatch.undo()


def test_cgroup_containment_kills_what_no_process_proof_can_reach(
    runner_factory: _RunnerFactory, descendants: _Descendants,
) -> None:
    parent = ownership.own_cgroup_directory()
    if parent is None or not (parent / "cgroup.kill").exists() or not os.access(parent, os.W_OK):
        pytest.skip("no writable cgroup v2 directory with cgroup.kill for this test process")
    probe = parent / f"{ownership.CGROUP_PREFIX}{secrets.token_hex(16)}"
    try:
        probe.mkdir()
    except OSError as exc:
        pytest.skip(f"cannot create a child cgroup here: {exc}")
    probe.rmdir()
    runner = runner_factory("sleep", environment={ownership.CGROUP_MODE_ENV: "require"})
    assert runner.record.containment == ownership.CONTAINMENT_CGROUP and runner.record.cgroup is not None
    runner.crash()
    orphan = runner.pids["double_fork_without_generation"]
    assert descendants.alive(orphan)
    report = ownership.kill_harness_tree(runner.record, wait_s=5)
    assert report.complete, report.describe()
    assert _all_gone(descendants, runner.pids) == []
    assert not runner.record.cgroup.exists()


def test_cgroup_require_fails_closed_and_auto_falls_back(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ownership, "own_cgroup_directory", lambda: tmp_path / "missing" / "cgroup")
    runner = _identity(os.getpid())
    notes: list[str] = []
    records: list[ownership.HarnessRecord] = []
    monkeypatch.setenv(ownership.CGROUP_MODE_ENV, "auto")
    proc = ownership.spawn_owned_harness([sys.executable, "-c", "pass"], cwd=str(tmp_path), stdin=False,
                                         runner=runner, record=records.append, on_cgroup_fallback=notes.append)
    assert proc.wait(timeout=10) == 0 and proc.finish()
    assert records[0].containment == ownership.CONTAINMENT_PROCESS and notes
    monkeypatch.setenv(ownership.CGROUP_MODE_ENV, "require")
    with pytest.raises(lib.AgentOperationError) as caught:
        ownership.spawn_owned_harness([sys.executable, "-c", "pass"], cwd=str(tmp_path), stdin=False,
                                      runner=runner, record=records.append)
    assert caught.value.code == "harness_cgroup_unavailable"
    monkeypatch.setenv(ownership.CGROUP_MODE_ENV, "sometimes")
    with pytest.raises(lib.AgentOperationError) as invalid:
        ownership.cgroup_mode()
    assert invalid.value.code == "invalid_cgroup_mode"


def test_runtime_never_signals_by_number_outside_the_parent_pinned_fallback() -> None:
    """Every numeric kill left in the runtime targets this process's own unreaped child.

    The scan matches any ``.kill``/``.killpg``/``.send_signal``/``.terminate``
    call, whatever the receiver, so a numeric fallback cannot hide behind
    ``Popen.kill`` or ``super().send_signal``. The allowlist is the complete
    account: the two parent-pinned ``os.kill`` sites, ``OwnedHarnessProcess``
    dispatching to its own verified ``send_signal``, and the runner's
    test-double branch (production harnesses are always owned processes and
    take ``kill_tree``).
    """
    allowed = {
        ("ownership.py", "send"),
        ("ownership.py", "_peel_children"),
        ("ownership.py", "terminate"),
        ("ownership.py", "kill"),
        ("agent_runner.py", "_kill_harness"),
    }
    package = Path(ownership.__file__).resolve().parent
    found: list[tuple[str, str, int]] = []
    for path in sorted(package.rglob("*.py")):
        if "tests" in path.parts:
            continue
        tree = ast.parse(path.read_text(), str(path))
        for function in ast.walk(tree):
            if not isinstance(function, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            for node in ast.walk(function):
                if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)
                        and node.func.attr in ("kill", "killpg", "send_signal", "terminate")):
                    found.append((path.name, function.name, node.lineno))
    unexpected = [item for item in found if (item[0], item[1]) not in allowed]
    assert unexpected == [], unexpected
    assert {(name, function) for name, function, _line in found} <= allowed


# --------------------------------------------------------------------------- #
# The corpus shared with the other edition's retirement proof
# --------------------------------------------------------------------------- #

CORPUS = PY_ROOT.parent / "rs" / "agentctl" / "testdata" / "headless-ownership" / "cases.json"
_CORPUS_ROW: dict[str, object] = {
    "name": "worker", "harness": "codex", "backend": "tmux", "tmux_target": "subagents:worker",
    "cwd": "/work/project", "model": None, "session_id": "thread", "status": "idle", "runner_pid": 4242,
    "runner_started_at": "555", "next_seq": 3, "created_at": "2026-10-01T00:00:00+00:00",
    "last_turn_at": None, "mode": "headless", "presentation_pane": None,
    "codex_bypass_permissions": False, "harness_args": [],
}


def _corpus() -> dict[str, object]:
    value: object = json.loads(CORPUS.read_text())
    assert isinstance(value, dict)
    return value


def _corpus_cases() -> list[dict[str, object]]:
    cases = _corpus()["cases"]
    assert isinstance(cases, list)
    return [case for case in cases if isinstance(case, dict)]


def _stat_line(pid: int, start: int, state: str) -> str:
    return f"{pid} (corpus (proc)) {state} 1 {pid} {pid} 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 {start} 1000 10\n"


@pytest.mark.parametrize("case", _corpus_cases(), ids=lambda case: str(case["name"]))
def test_shared_corpus_verdicts(
    case: dict[str, object], tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    corpus = _corpus()
    boot, other_boot = str(corpus["boot"]), str(corpus["other_boot"])
    cgroup_root = tmp_path / "cgroup"
    cgroup_root.mkdir()

    def expand(text: str) -> str:
        return (text.replace("$OTHER_BOOT", other_boot).replace("$BOOT", boot)
                .replace("$CGROUP", str(cgroup_root)))

    fake_proc = tmp_path / "proc"
    (fake_proc / "self").mkdir(parents=True)
    (fake_proc / "self" / "status").write_text("Name:\tagentctl\nNSpid:\t100\n")
    if case.get("boot", "current") is not None:
        (fake_proc / "sys/kernel/random").mkdir(parents=True)
        (fake_proc / "sys/kernel/random/boot_id").write_text(boot + "\n")
    processes = case["processes"]
    assert isinstance(processes, list)
    for entry in processes:
        assert isinstance(entry, dict)
        pid, start, process_state = int(entry["pid"]), int(entry["start"]), str(entry["state"])
        (fake_proc / str(pid)).mkdir()
        (fake_proc / str(pid) / "stat").write_text(_stat_line(pid, start, process_state))
        environ = entry.get("environ")
        if isinstance(environ, list):
            (fake_proc / str(pid) / "environ").write_bytes(
                b"".join(str(item).encode() + b"\0" for item in environ))
    cgroups = case["cgroups"]
    assert isinstance(cgroups, dict)
    for directory, events in cgroups.items():
        (cgroup_root / str(directory)).mkdir()
        (cgroup_root / str(directory) / "cgroup.events").write_text(str(events))
    home = tmp_path / "runtime"
    state = home / "state" / "worker"
    state.mkdir(parents=True)
    rows = [] if case.get("row", "default") is None else [_CORPUS_ROW]
    (home / "registry.json").write_text(json.dumps(rows))
    files = case["files"]
    assert isinstance(files, dict)
    for file_name, content in files.items():
        text = content if isinstance(content, str) else json.dumps(content)
        (state / str(file_name)).write_text(expand(text))
    monkeypatch.setattr(ownership, "PROC", fake_proc)
    monkeypatch.setattr(lib, "BASE", home)
    monkeypatch.setattr(lib, "STATE", home / "state")
    monkeypatch.setattr(lib, "REGISTRY", home / "registry.json")
    monkeypatch.setattr(lib, "LOCKFILE", home / ".registry.lock")
    verdict, detail = lib.recorded_liveness("worker")
    assert verdict == case["expect"], f"{case['name']}: {case['why']}: {detail}"
