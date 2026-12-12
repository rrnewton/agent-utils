"""Synthetic lifecycle brackets and actual kernel controls for CPU observations."""

import ctypes
import errno
import json
import os
import re
import resource
import select
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Callable

import pytest

from dagrun import proccpu as cpu
from dagrun.proccpu import subtree_cpu_seconds


def _write_stat(root: Path, pid: int, comm: str, pgrp: int, ticks: tuple[int, int, int, int]) -> None:
    directory = root / str(pid)
    directory.mkdir(parents=True)
    fields = [str(pid), f"({comm})", "R", "1", str(pgrp), *("0" for _ in range(8)), *(str(v) for v in ticks)]
    (directory / "stat").write_text(" ".join(fields), encoding="utf-8")


class _Row:
    def __init__(self, original: cpu._Stat, bits: int = 0, fresh: cpu._Stat | None = None, error: str = "") -> None:
        self.original = original
        self.bits = bits
        self.fresh = fresh
        self.error = error
        self.closed = False

    def valid(self, deadline: cpu._Deadline) -> bool:
        def read() -> cpu._Stat | None:
            if self.error:
                raise cpu.Unavailable(self.error)
            return self.fresh
        return cpu._accept(self.bits, self.original, read)

    def close(self) -> None:
        self.closed = True


class _Files:
    """Explicit kernel-observation seam; synthetic files are never a live API fallback."""
    def __init__(self, root: Path) -> None:
        self.root = root

    def samples(self, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
        rows: list[cpu._Observation] = []
        for path in sorted(self.root.iterdir()):
            original = cpu._stat((path / "stat").read_text())
            if original.group in groups:
                rows.append(_Row(original))
        return rows


def _synthetic_seconds(pgid: int, root: Path) -> float | None:
    try:
        groups = cpu._scan(_Files(root), {pgid}, cpu._deadline())
    except (OSError, cpu.Unavailable):
        return None
    return None if pgid not in groups else groups[pgid].total_ticks / os.sysconf("SC_CLK_TCK")


def test_sums_only_the_named_group_and_includes_reaped_children(tmp_path: Path) -> None:
    _write_stat(tmp_path, 100, "leader", 100, (10, 5, 20, 5))
    _write_stat(tmp_path, 101, "child (x)", 100, (30, 0, 0, 0))
    _write_stat(tmp_path, 200, "stranger", 200, (9999, 9999, 9999, 9999))
    got = _synthetic_seconds(100, tmp_path)
    assert got == pytest.approx(70 / os.sysconf("SC_CLK_TCK"))


def test_zero_is_a_reading_but_absence_is_unknown(tmp_path: Path) -> None:
    _write_stat(tmp_path, 100, "leader", 100, (0, 0, 0, 0))
    assert _synthetic_seconds(100, tmp_path) == 0.0
    assert _synthetic_seconds(999, tmp_path) is None


def test_unreadable_or_malformed_procfs_is_unknown(tmp_path: Path) -> None:
    assert _synthetic_seconds(100, tmp_path / "missing") is None
    bad = tmp_path / "100"
    bad.mkdir()
    (bad / "stat").write_text("malformed", encoding="utf-8")
    assert _synthetic_seconds(100, tmp_path) is None
    assert subtree_cpu_seconds(100, proc_root=tmp_path) is None


def test_refuses_degenerate_process_groups(tmp_path: Path) -> None:
    assert subtree_cpu_seconds(0, proc_root=tmp_path) is None
    assert subtree_cpu_seconds(1, proc_root=tmp_path) is None


def test_shared_canonical_lifecycle_corpus() -> None:
    data: object = json.loads((Path(__file__).parents[2] / "rs/testrun-core/tests/fixtures/proccpu-generation.json").read_text())
    assert isinstance(data, list)
    for case in data:
        assert isinstance(case, dict)
        events: list[str] = []
        rows: list[_Row] = []
        class Source:
            def samples(self, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
                for raw in case["rows"]:
                    events.append(f"sample:{raw['pid']}")
                    original = cpu._Stat(raw["pid"], raw["group"], "R", raw["ticks"])
                    if original.group not in groups:
                        continue
                    fresh = None if raw["state"] == "gone" else cpu._Stat(raw.get("fresh_pid", raw["pid"]), raw["group"], raw["state"], raw.get("fresh_ticks", 0))
                    rows.append(_Row(original, raw["poll"], fresh, raw.get("error", "")))
                return list(rows)
        try:
            result = cpu._scan(Source(), {100}, cpu._deadline())
        except cpu.Unavailable:
            assert case.get("error"), case["name"]
        else:
            assert not case.get("error"), case["name"]
            group = result.get(100)
            assert (None if group is None else group.total_ticks) == case["expected"], case["name"]
            if group is not None:
                assert sum(member.own_ticks + member.waited_ticks for member in group.members) == group.total_ticks, case["name"]
        assert all(row.closed for row in rows), case["name"]


def test_scan_samples_all_members_before_validating() -> None:
    events: list[str] = []
    class Row(_Row):
        def valid(self, deadline: cpu._Deadline) -> bool:
            assert events[:3] == ["sample:0", "sample:1", "sample:2"]
            events.append("validate")
            return True
    class Source:
        def samples(self, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            rows: list[cpu._Observation] = []
            for index in range(3):
                events.append(f"sample:{index}")
                rows.append(Row(cpu._Stat(100 + index, 100, "R", 1)))
            return rows
    assert cpu._scan(Source(), {100}, cpu._deadline()) == {
        100: cpu._GroupCpu(3, (cpu._MemberTicks(100, 1, 0), cpu._MemberTicks(101, 1, 0), cpu._MemberTicks(102, 1, 0)))
    }
    assert events == ["sample:0", "sample:1", "sample:2", "validate", "validate", "validate"]


def test_pairing_reads_fdinfo_after_stat_open_and_rejects_reuse(monkeypatch: pytest.MonkeyPatch) -> None:
    events: list[str] = []
    class Proc(cpu._Proc):
        def __init__(self) -> None:
            pass
        def open(self, path: str, deadline: cpu._Deadline | None = None) -> int:
            events.append("stat-open")
            return os.open("/dev/null", os.O_RDONLY)
        def pid(self, pidfd: int, deadline: cpu._Deadline) -> int:
            events.append("fdinfo")
            return -1
    def pidfd(pid: int, deadline: cpu._Deadline) -> int:
        events.append("pidfd")
        return os.open("/dev/null", os.O_RDONLY)
    monkeypatch.setattr(cpu, "_pidfd", pidfd)
    monkeypatch.setattr(cpu, "_stat", lambda text: cpu._Stat(100, 100, "Z", 999))
    before = len(list(Path("/proc/self/fd").iterdir()))
    with pytest.raises(cpu.Unavailable, match="generation mismatch"):
        Proc().pair(100, cpu._deadline())
    assert events == ["pidfd", "stat-open", "fdinfo"]
    assert len(list(Path("/proc/self/fd").iterdir())) == before


def test_bounded_interrupts_and_deadline() -> None:
    calls = 0
    def interrupted() -> int:
        nonlocal calls
        calls += 1
        ctypes.set_errno(errno.EINTR)
        return -1
    with pytest.raises(cpu.Unavailable, match="interrupted"):
        cpu._native(interrupted, cpu._deadline())
    assert calls == cpu._MAX_INTERRUPTS + 1
    with pytest.raises(cpu.Unavailable, match="deadline"):
        cpu._native(interrupted, cpu._Deadline(time.thread_time() - 1, time.monotonic() + 60))
    assert calls == cpu._MAX_INTERRUPTS + 1


def test_stat_and_fdinfo_refusals() -> None:
    for raw in ["Pid: -1\nPid: 100\n", "Pid: 0", "Pid: nope", ""]:
        with pytest.raises(cpu.Unavailable):
            cpu._fd_pid(raw)
    assert cpu._fd_pid("Pid: -1\n") == -1
    assert cpu._fd_pid("Pid: 100\n") == 100
    for field in ["-1", "18446744073709551616"]:
        raw = "100 (x) R 1 100 " + "0 " * 8 + field + " 0 0 0"
        with pytest.raises(cpu.Unavailable):
            cpu._stat(raw)


# The record the kernel prints for a task reaped while its stat is read (do_task_stat,
# fs/proc/array.c): get_pid_task still found the task, but lock_task_sighand then failed,
# __exit_signal (kernel/exit.c) having cleared its signal handlers after unhashing it, so ppid,
# pgrp and session keep their defaults: 0, -1 and -1, as do utime and stime (0, 0), which a
# whole-process record computes only under that lock. Its flags carry PF_EXITING (0x4). Fifteen
# fields after the name, then thirty-five more: the Rust edition's `released_stat`, byte for byte.
RELEASED_STAT = "4242 (sleep) X 0 -1 -1 0 -1 4194564 0 0 0 0 0 0 0 0" + " 0" * 35 + "\n"
# The same task's record while it lives, leading its own group and session, with 5 + 3 ticks: the
# Rust edition's `whole_stat`.
WHOLE_STAT = "4242 (sleep) S 1 4242 4242 0 -1 4194560 0 0 0 0 5 3 0 0" + " 0" * 35 + "\n"


def test_a_stat_printed_while_its_task_is_reaped_is_released_not_malformed() -> None:
    """#1595: a task reaped while a scan reads its stat is a task that has gone, not a malformed
    record that fails the whole snapshot. Only that exact form is: a negative group under a living
    parent stays malformed (the Rust edition's test of the same name)."""
    with pytest.raises(cpu.Unavailable, match=r"^task released while its stat was read$"):
        cpu._stat(RELEASED_STAT)
    living_parent = RELEASED_STAT.replace(" X 0 -1 -1 ", " S 1 -1 -1 ", 1)
    with pytest.raises(cpu.Unavailable, match=r"^malformed stat$"):
        cpu._stat(living_parent)
    parsed = cpu._stat(WHOLE_STAT)
    assert (parsed.pid, parsed.group, parsed.session, parsed.ticks) == (4242, 4242, 4242, 8)


def _owner_verdict(reads: list[str], polls: list[bool]) -> tuple[tuple[int, int] | str, int, int]:
    """_owner_stat over scripted reads and pidfd polls: the pid and ticks it found, or its reason,
    then how many reads and polls it made. An unscripted read or poll fails the test (IndexError)."""
    reads_left, polls_left = list(reads), list(polls)
    counts = [0, 0]

    def read() -> str:
        counts[0] += 1
        return reads_left.pop(0)

    def exited() -> bool:
        counts[1] += 1
        return polls_left.pop(0)

    verdict: tuple[int, int] | str
    try:
        found = cpu._owner_stat(read, exited)
        verdict = (found.pid, found.ticks)
    except cpu.Unavailable as exc:
        verdict = str(exc)
    return verdict, counts[0], counts[1]


def test_a_released_owner_stat_is_a_dead_owner_only_once_its_pidfd_has_exited() -> None:
    """#1595, cold review: a released owner stat means "owner dead" only once the owner's pidfd says
    it has exited. A living owner prints that form in one race, a non-leader thread's exec, so its
    stat is read once more; a second released form from an owner that still lives is a transient
    failure, never "owner dead". A whole record, or garbage, needs no poll (the Rust edition's test
    of the same name)."""
    lived = "owner stat released while the owner lived"
    assert _owner_verdict([WHOLE_STAT], []) == ((4242, 8), 1, 0)
    assert _owner_verdict(["4242 (sleep)"], []) == ("malformed stat", 1, 0)
    assert _owner_verdict([RELEASED_STAT], [True]) == ("owner dead", 1, 1)
    assert _owner_verdict([RELEASED_STAT, WHOLE_STAT], [False]) == ((4242, 8), 2, 1)
    assert _owner_verdict([RELEASED_STAT, RELEASED_STAT], [False, True]) == ("owner dead", 2, 2)
    assert _owner_verdict([RELEASED_STAT, RELEASED_STAT], [False, False]) == (lived, 2, 2)
    assert cpu._exited(0) is False
    assert cpu._exited(select.POLLIN) is True
    assert cpu._exited(select.POLLIN | select.POLLRDNORM) is True
    assert cpu._exited(select.POLLHUP) is True
    with pytest.raises(cpu.Unavailable, match=r"^unexpected pidfd poll result$"):
        cpu._exited(select.POLLERR)
    with pytest.raises(cpu.Unavailable, match=r"^ambiguous pidfd poll result$"):
        cpu._exited(select.POLLRDNORM)


def test_each_stat_read_treats_a_released_task_as_gone_and_garbage_as_a_failure() -> None:
    """#1595: every read of a task's stat treats a released task as gone. The scan skips it, a
    new pair is refused as gone (so the scan skips it too), a held member counts as no longer
    valid, while garbage still fails each of them (the Rust edition's test of the same name)."""

    def released() -> str:
        return RELEASED_STAT

    def garbage() -> str:
        return "4242 (sleep)"

    def raising(code: int) -> Callable[[], str]:
        def read() -> str:
            raise OSError(code, os.strerror(code))

        return read

    def normal() -> str:
        return WHOLE_STAT

    assert cpu._scanned_stat(released) is None
    assert cpu._scanned_stat(raising(errno.ESRCH)) is None
    assert cpu._scanned_stat(raising(errno.ENOENT)) is None
    with pytest.raises(cpu.Unavailable, match=r"^malformed stat$"):
        cpu._scanned_stat(garbage)
    scanned = cpu._scanned_stat(normal)
    assert scanned is not None and scanned.group == 4242
    with pytest.raises(OSError) as refused:
        cpu._pair_stat(released)
    assert cpu._gone(refused.value)
    with pytest.raises(cpu.Unavailable, match=r"^malformed stat$"):
        cpu._pair_stat(garbage)
    assert cpu._pair_stat(normal).pid == 4242
    assert cpu._held_stat(released) is None
    assert cpu._held_stat(raising(errno.ESRCH)) is None
    with pytest.raises(cpu.Unavailable, match=r"^malformed stat$"):
        cpu._held_stat(garbage)
    held = cpu._held_stat(normal)
    assert held is not None and held.pid == 4242


# How long a native test waits on a setup step (building its fixture, probing for PID namespaces)
# or on its fixture (its next line of output, a state it must reach, its exit) before it calls the
# run hung: a stop for a hang, never a measure of speed (owner rule 346, #2765).
_NATIVE_HANG_TIMEOUT_S = 120


@pytest.fixture
def native_helper(tmp_path: Path) -> Path:
    source = Path(__file__).parents[2] / "rs/testrun-core/tests/fixtures/proccpu-helper.c"
    target = tmp_path / "cpu-helper"
    subprocess.run(["cc", "-Wall", "-Wextra", "-Werror", "-pthread", str(source), "-o", str(target)], check=True, timeout=_NATIVE_HANG_TIMEOUT_S)
    return target


def _line(child: subprocess.Popen[str]) -> str:
    assert child.stdout is not None
    # The fixture's next line is the event; the timeout only stops a hung run, so a hot host
    # just waits longer (owner rule 346, #2765).
    ready, _, _ = select.select([child.stdout], [], [], _NATIVE_HANG_TIMEOUT_S)
    assert ready, f"native fixture output deadline: no line within {_NATIVE_HANG_TIMEOUT_S} s"
    line: object = child.stdout.readline()
    assert isinstance(line, str)
    return line.strip()


def _seconds(reader: cpu.ProcessGroupCpu) -> float:
    """`reader.seconds()`, retrying only a scan-deadline refusal.

    One observation authenticates and scans /proc within the product's
    one-second budget of thread CPU time; a cold census on a busy host can use
    that up, and the reader rightly refuses with "scan deadline". These tests assert what
    an observation says, not that the host ran it within the bound on the
    first try, so ask again until one lands or 30 s pass. Any other refusal
    is the answer and propagates at once. `#389 gate-flakes`.
    """
    deadline = time.monotonic() + 30
    while True:
        try:
            return reader.seconds()
        except cpu.Unavailable as exc:
            if str(exc) != "scan deadline" or time.monotonic() >= deadline:
                raise
            time.sleep(0.01)


def test_native_unreaped_zombie_and_reaping_keep_cpu_and_close_fds(native_helper: Path) -> None:
    before = len(list(Path("/proc/self/fd").iterdir()))
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None and child.stdout is not None
        zombie = int(_line(child))
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            assert reader.proc is not None
            pair = reader.proc.pair(zombie, cpu._deadline())
            try:
                assert pair.original.state == "Z"
                assert pair.original.ticks > 0
                assert cpu._poll(pair.pidfd, cpu._deadline()) & select.POLLIN
                assert pair.valid(cpu._deadline())
                first = _seconds(reader)
                assert first >= pair.original.ticks / cpu._clk_tck()
                child.stdin.write("r"); child.stdin.flush()
                assert _line(child) == "reaped"
                assert not pair.valid(cpu._deadline())
                # Force an observation after reaping without sleeping for cache expiry.
                with cpu._lock:
                    cpu._snapshot_at = float("-inf")
                assert _seconds(reader) >= first
            finally:
                pair.close()
        finally:
            reader.close()
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
        with pytest.raises(cpu.Unavailable, match="closed"):
            reader.seconds()
    assert len(list(Path("/proc/self/fd").iterdir())) == before


def test_native_exited_leader_with_live_worker(native_helper: Path) -> None:
    with subprocess.Popen([str(native_helper), "leader"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        assert _line(child) == "worker"
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            assert reader.owner is not None
            # The leader thread's own exit has no event to wait on (its pidfd polls readable
            # only once the whole group has exited), so poll its state until it shows Z. The
            # timeout only stops a hung run; a hot host just waits longer (owner rule 346, #2765).
            hung = time.monotonic() + _NATIVE_HANG_TIMEOUT_S
            while cpu._stat(cpu._read(reader.owner.statfd, cpu._deadline())).state != "Z":
                assert time.monotonic() < hung, f"the exited leader did not show Z within {_NATIVE_HANG_TIMEOUT_S} s"
                time.sleep(.001)
            assert cpu._poll(reader.owner.pidfd, cpu._deadline()) == 0
            assert reader.owner.valid(cpu._deadline())
            before = _seconds(reader)
            child.stdin.write("b"); child.stdin.flush()
            assert _line(child) == "worked"
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            assert _seconds(reader) > before
        finally:
            reader.close()
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_native_cache_reuses_success_and_refusal_but_requires_owner(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        _line(child)
        first = cpu.ProcessGroupCpu(child.pid)
        second = cpu.ProcessGroupCpu(child.pid)
        original = cpu._KernelSource.samples
        calls = 0
        def failure(source: cpu._KernelSource, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            nonlocal calls
            calls += 1
            raise cpu.Unavailable("injected scanner EACCES")
        try:
            assert first.key != second.key
            monkeypatch.setattr(cpu._KernelSource, "samples", failure)
            for reader in (first, second):
                with pytest.raises(cpu.Unavailable, match="EACCES"):
                    reader.seconds()
            assert calls == 1
            monkeypatch.setattr(cpu._KernelSource, "samples", original)
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            value = _seconds(first)
            at = cpu._snapshot_at
            assert second.seconds() == value
            assert cpu._snapshot_at == at
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
            for reader in (first, second):
                with pytest.raises(cpu.Unavailable):
                    reader.seconds()  # A still-fresh successful cache cannot revive a gone owner.
        finally:
            first.close(); second.close()
            if child.poll() is None:
                child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_an_off_cpu_stall_does_not_use_up_the_scan_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    """A scan that waits to be scheduled has done no work.

    Under load a scan that needed a few hundred milliseconds of CPU took up to a
    second of wall time, and a one-second wall bound refused it. An off-CPU stall
    longer than the whole CPU budget must still yield a reading.
    """
    with subprocess.Popen(["/bin/sleep", "30"], start_new_session=True) as child:
        reader = cpu.ProcessGroupCpu(child.pid)
        original = cpu._KernelSource.samples

        def stalled(source: cpu._KernelSource, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            time.sleep(cpu._SCAN_SECONDS + 0.2)
            return original(source, groups, deadline)

        try:
            monkeypatch.setattr(cpu._KernelSource, "samples", stalled)
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            started = time.monotonic()
            # Every attempt stalls, so a wall-time CPU budget would refuse them all;
            # the retry only absorbs a cold census that really used up its CPU budget.
            value = _seconds(reader)
            assert time.monotonic() - started > cpu._SCAN_SECONDS, "the stall did not happen"
            assert value >= 0.0
        finally:
            reader.close()
            child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_a_slow_first_scan_does_not_expire_its_own_compatibility_entry(monkeypatch: pytest.MonkeyPatch) -> None:
    """#2773: a compatibility entry is stamped when its reading completes.

    A first scan slower than the TTL must not expire the entry before the next call. The
    scan's length is a fake clock, not a sleep: the first reading moves the cache's clock
    past the TTL, and the call right after it must reuse the same owner.
    """
    clock = [1000.0]
    monkeypatch.setattr(cpu, "_clock", lambda: clock[0])
    original = cpu.ProcessGroupCpu.seconds
    slow = [True]

    def first_reading_is_slow(self: cpu.ProcessGroupCpu) -> float:
        value = original(self)
        if slow[0]:
            slow[0] = False
            clock[0] += cpu._SNAPSHOT_TTL_S + 0.001
        return value

    monkeypatch.setattr(cpu.ProcessGroupCpu, "seconds", first_reading_is_slow)
    with subprocess.Popen(["/bin/sleep", "30"], start_new_session=True) as child:
        try:
            first = cpu.subtree_cpu_seconds(child.pid)
            with cpu._lock:
                owner = cpu._compat[child.pid][0]
            second = cpu.subtree_cpu_seconds(child.pid)
            with cpu._lock:
                again = cpu._compat[child.pid][0]
            assert first is not None and second is not None, (first, second)
            assert again is owner, "the second call made a new owner: the entry expired during its own scan"
        finally:
            with cpu._lock:
                entry = cpu._compat.pop(child.pid, None)
            if entry is not None:
                entry[0].close()
            child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_scan_work_past_the_cpu_budget_is_refused() -> None:
    """The CPU budget still bounds the work: a scan that keeps the thread busy past it is refused."""

    class Burner:
        def samples(self, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            started = time.monotonic()
            while True:
                cpu._check(deadline)
                # Give up long past the budget, so a missing check cannot hang.
                if time.monotonic() - started > 30:
                    return []
                sum(range(1000))

    # A small CPU budget and a wall backstop far beyond the give-up point, so only
    # the CPU budget can refuse, however loaded the host is.
    deadline = cpu._Deadline(time.thread_time() + 0.05, time.monotonic() + 60)
    with pytest.raises(cpu.Unavailable, match="^scan deadline$"):
        cpu._scan(Burner(), set(), deadline)


def test_a_blocked_scan_past_the_wall_backstop_is_refused() -> None:
    """The wall backstop bounds a scan that blocks without using CPU, which the CPU
    budget alone would let run on forever."""

    class Blocked:
        def samples(self, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            started = time.monotonic()
            while True:
                cpu._check(deadline)
                # Give up long past the backstop, so a missing check cannot hang.
                if time.monotonic() - started > 5:
                    return []
                time.sleep(0.01)

    deadline = cpu._Deadline(time.thread_time() + cpu._SCAN_SECONDS, time.monotonic() + 0.2)
    started = time.monotonic()
    with pytest.raises(cpu.Unavailable, match="^scan wall deadline$"):
        cpu._scan(Blocked(), set(), deadline)
    assert time.monotonic() - started >= 0.2


def test_a_snapshot_over_either_budget_is_refused() -> None:
    """A finished snapshot is refused when it overran either budget: its CPU time, or
    its wall time past the backstop."""
    with subprocess.Popen(["/bin/sleep", "30"], start_new_session=True) as child:
        reader = cpu.ProcessGroupCpu(child.pid)

        def reading(spent: float, took: float) -> float | str:
            with cpu._lock:
                cpu._snapshot_keys = {reader.key}
                cpu._snapshot = {reader.key: cpu._GroupCpu(0, ())}
                cpu._snapshot_error = None
                cpu._snapshot_spent = spent
                cpu._snapshot_took = took
                # Dated in the future, so it stays inside the freshness window however
                # long a loaded host delays this thread.
                cpu._snapshot_at = time.monotonic() + 3600
            try:
                return reader.seconds()
            except cpu.Unavailable as exc:
                return str(exc)

        try:
            over = 0.001
            assert reading(cpu._SCAN_SECONDS + over, 0.0) == "scan deadline"
            assert reading(0.0, cpu._SCAN_WALL_SECONDS + over) == "scan wall deadline"
            assert reading(cpu._SCAN_SECONDS, cpu._SCAN_WALL_SECONDS) == 0.0
        finally:
            reader.close()
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_a_crossing_reading_names_every_member_and_a_non_crossing_one_nothing_extra(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#1597 proccpu-breach-breakdown: a fixture snapshot served through a real owner
    and the shared cache. A non-crossing reading surfaces nothing extra; the same
    snapshot, crossed at exactly the budget, names every contributing PID with its
    own (utime+stime) and waited (cutime+cstime) ticks, summing to the reported
    total. The record is spelled as the Rust edition spells it. _Files reads pid 100
    before pid 99 (path order), so pid 99 first proves the record sorts by pid, and
    the stranger's ticks appear nowhere."""
    with subprocess.Popen(["/bin/sleep", "30"], start_new_session=True) as child:
        _write_stat(tmp_path, 100, "leader", child.pid, (10, 5, 20, 5))
        _write_stat(tmp_path, 99, "child", child.pid, (30, 0, 25, 5))
        _write_stat(tmp_path, 200, "stranger", child.pid + 999999, (9999, 9999, 9999, 9999))
        reader = cpu.ProcessGroupCpu(child.pid)
        scans = 0

        def fixture(source: cpu._KernelSource, groups: set[int], deadline: cpu._Deadline) -> list[cpu._Observation]:
            nonlocal scans
            scans += 1
            return _Files(tmp_path).samples(groups, deadline)

        try:
            monkeypatch.setattr(cpu._KernelSource, "samples", fixture)
            monkeypatch.setattr(cpu, "_clk_tck", lambda: 100.0)
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            assert reader.reading(2.0) == (1.0, None)
            # Dated in the future, so the crossing reading must explain the cached
            # snapshot itself, however long a loaded host delays this thread.
            with cpu._lock:
                cpu._snapshot_at = time.monotonic() + 3600
            seconds, breakdown = reader.reading(1.0)
            assert scans == 1
            assert seconds == reader.seconds() == 1.0
            assert breakdown is not None
            assert breakdown == (
                "procfs breach breakdown: clk_tck=100 total_ticks=100 "
                "pid=99 own_ticks=30 waited_ticks=30; pid=100 own_ticks=15 waited_ticks=25"
            )
            member_ticks = [int(value) for value in re.findall(r"(?:own|waited)_ticks=(\d+)", breakdown)]
            assert sum(member_ticks) == 100
        finally:
            reader.close()
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_resource_and_scan_errors_are_unavailable_without_fd_leaks(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        _line(child)
        reader = cpu.ProcessGroupCpu(child.pid)
        before = len(list(Path("/proc/self/fd").iterdir()))
        try:
            with monkeypatch.context() as patch:
                patch.setattr(cpu, "_MAX_MEMBERS", 1)
                with pytest.raises(cpu.Unavailable, match="member bound"):
                    reader.seconds()
            assert len(list(Path("/proc/self/fd").iterdir())) == before
            with monkeypatch.context() as patch:
                patch.setattr(resource, "getrlimit", lambda resource: (64, 64))
                with pytest.raises(cpu.Unavailable, match="descriptor reserve"):
                    cpu.ProcessGroupCpu(child.pid)
            assert len(list(Path("/proc/self/fd").iterdir())) == before
            with monkeypatch.context() as patch:
                patch.setattr(cpu, "_MAX_GROUPS", 0)
                with pytest.raises(cpu.Unavailable, match="owner bound"):
                    cpu.ProcessGroupCpu(child.pid)
            assert len(list(Path("/proc/self/fd").iterdir())) == before
        finally:
            reader.close()
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_pid_t_range_is_checked_before_opening_proc(monkeypatch: pytest.MonkeyPatch) -> None:
    def forbidden_open(self: cpu._Proc, path: Path) -> None:
        raise AssertionError("invalid PID must be refused before opening proc")
    monkeypatch.setattr(cpu._Proc, "__init__", forbidden_open)
    for pid in [0, 1, -1, 2147483648, 18446744073709551616]:
        assert cpu.subtree_cpu_seconds(pid) is None
        assert cpu.subtree_cpu_seconds(pid, proc_root=Path("/missing")) is None
        with pytest.raises(cpu.Unavailable, match="invalid process group"):
            cpu.ProcessGroupCpu(pid)


def test_new_owned_reader_evicts_expired_compatibility_registration(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        _line(child)
        old = cpu.ProcessGroupCpu(child.pid)
        try:
            _seconds(old)
            with cpu._lock:
                cpu._compat[child.pid] = (old, time.monotonic() - 1)
            monkeypatch.setattr(cpu, "_MAX_GROUPS", 1)
            new = cpu.ProcessGroupCpu(child.pid)
            try:
                assert new.key != old.key
                assert old.owner is None
                assert _seconds(new) >= 0
                with pytest.raises(cpu.Unavailable, match="closed"):
                    old.seconds()
            finally:
                new.close()
        finally:
            old.close()
            with cpu._lock:
                cpu._compat.pop(child.pid, None)
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_native_nonleader_exec_preserves_held_identity(native_helper: Path) -> None:
    with subprocess.Popen([str(native_helper), "exec"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        assert _line(child) == "thread"
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            assert reader.owner is not None and reader.proc is not None
            key = reader.key
            before = _seconds(reader)
            child.stdin.write("e"); child.stdin.flush()
            assert _line(child) == "executed"
            assert reader.proc.pid(reader.owner.pidfd, cpu._deadline()) == child.pid
            assert cpu._stat(cpu._read(reader.owner.statfd, cpu._deadline())).pid == child.pid
            assert reader.owner.valid(cpu._deadline())
            child.stdin.write("b"); child.stdin.flush()
            assert _line(child) == "worked"
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            after = _seconds(reader)
            assert after > before
            assert reader.key == key
            print(json.dumps({"native": "nonleader-exec", "pid": child.pid, "owner": key, "before_cpu": before, "after_cpu": after}))
            child.stdin.write("x"); child.stdin.flush()
            assert child.wait(timeout=_NATIVE_HANG_TIMEOUT_S) == 0
        finally:
            reader.close()
            if child.poll() is None:
                child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_native_ptrace_reparent_keeps_zombie_until_real_parent_reaps(native_helper: Path) -> None:
    with subprocess.Popen([str(native_helper), "trace"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        tracee = int(_line(child))
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            assert reader.proc is not None and reader.owner is not None
            pair = reader.proc.pair(tracee, cpu._deadline())
            def waited_ticks() -> int:
                assert reader.owner is not None
                fields = cpu._read(reader.owner.statfd, cpu._deadline()).rsplit(")", 1)[1].split()
                return int(fields[13]) + int(fields[14])
            try:
                assert pair.original.state == "Z" and pair.original.ticks > 0
                assert pair.valid(cpu._deadline())
                assert f"TracerPid:\t{child.pid}\n" in Path(f"/proc/{tracee}/status").read_text()
                before_waited = waited_ticks()
                before = _seconds(reader)
                child.stdin.write("t"); child.stdin.flush()
                assert _line(child) == "detached"
                assert "TracerPid:\t0\n" in Path(f"/proc/{tracee}/status").read_text()
                assert waited_ticks() == before_waited, "ptracer EXIT_TRACE branch must not credit child CPU"
                assert pair.valid(cpu._deadline())
                assert cpu._stat(cpu._read(pair.statfd, cpu._deadline())).state == "Z"
                child.stdin.write("r"); child.stdin.flush()
                assert _line(child) == "reaped"
                assert not pair.valid(cpu._deadline())
                with cpu._lock:
                    cpu._snapshot_at = float("-inf")
                after = _seconds(reader)
                assert after >= before
                print(json.dumps({"native": "ptrace-reparent", "pid": child.pid, "tracee": tracee, "zombie_ticks": pair.original.ticks, "ptracer_waited_ticks": before_waited, "before_cpu": before, "after_cpu": after}))
            finally:
                pair.close()
            child.stdin.write("x"); child.stdin.flush()
            assert child.wait(timeout=_NATIVE_HANG_TIMEOUT_S) == 0
        finally:
            reader.close()
            if child.poll() is None:
                child.kill(); child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


def test_native_public_compatibility_and_unusual_comm(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    offset = [0.0]
    monkeypatch.setattr(cpu, "_clock", lambda: time.monotonic() + offset[0])
    with subprocess.Popen([str(native_helper), "comm"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        zombie = int(_line(child))
        raw = Path(f"/proc/{zombie}/stat").read_bytes()
        assert b"p\xff)\n(\x80" in raw
        first = cpu.subtree_cpu_seconds(child.pid)
        assert first is not None and first > 0
        key = cpu._compat[child.pid][0].key
        assert cpu.subtree_cpu_seconds(child.pid) == first
        assert cpu._compat[child.pid][0].key == key
        explicit = cpu.subtree_cpu_seconds(child.pid, proc_root=Path("/proc"))
        assert explicit is not None and explicit >= first
        # Past the TTL on the cache's clock, not by sleeping (#2773).
        offset[0] += cpu._SNAPSHOT_TTL_S + .05
        later = cpu.subtree_cpu_seconds(child.pid)
        assert later is not None and later >= first
        assert cpu._compat[child.pid][0].key != key
        child.stdin.write("r"); child.stdin.flush()
        assert _line(child) == "reaped"
        child.stdin.write("x"); child.stdin.flush()
        child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
        assert cpu.subtree_cpu_seconds(child.pid) is None
        assert child.pid not in cpu._compat


def test_clock_rate_errors_are_typed_at_owned_and_compatibility_apis(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        _line(child)
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            assert _seconds(reader) > 0
            for value in (100, 250):
                with monkeypatch.context() as patch:
                    patch.setattr(os, "sysconf", lambda name, value=value: value)
                    assert cpu._clk_tck() == float(value)
            for value in (0, -1):
                with monkeypatch.context() as patch:
                    patch.setattr(os, "sysconf", lambda name, value=value: value)
                    with pytest.raises(cpu.Unavailable, match="SC_CLK_TCK unavailable"):
                        reader.seconds()
                    assert cpu.subtree_cpu_seconds(child.pid) is None
            for error in (OSError(errno.EIO, "injected query error"), ValueError("injected unsupported name")):
                def fail(name: str, error: Exception = error) -> int:
                    raise error
                with monkeypatch.context() as patch:
                    patch.setattr(os, "sysconf", fail)
                    with pytest.raises(cpu.Unavailable, match="SC_CLK_TCK unavailable"):
                        reader.seconds()
                    assert cpu.subtree_cpu_seconds(child.pid) is None
            assert _seconds(reader) > 0
        finally:
            reader.close()
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
            assert cpu.subtree_cpu_seconds(child.pid) is None


def test_missing_namespace_metadata_is_distinct_and_closes_fds(native_helper: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    original = cpu._read
    def without_namespace(fd: int, deadline: cpu._Deadline) -> str:
        text = original(fd, deadline)
        if os.readlink(f"/proc/self/fd/{fd}").endswith("/status"):
            return "\n".join(line for line in text.splitlines() if not line.startswith("NSpid:"))
        return text
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None
        _line(child)
        before = len(list(Path("/proc/self/fd").iterdir()))
        with monkeypatch.context() as patch:
            patch.setattr(cpu, "_read", without_namespace)
            with pytest.raises(cpu.Unavailable, match="namespace metadata unavailable: NSpid missing"):
                cpu.ProcessGroupCpu(child.pid)
            assert cpu.subtree_cpu_seconds(child.pid) is None
        assert len(list(Path("/proc/self/fd").iterdir())) == before
        child.stdin.write("r"); child.stdin.flush()
        assert _line(child) == "reaped"
        child.stdin.write("x"); child.stdin.flush()
        child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)


@pytest.mark.parametrize("groups", [1, 4, 16])
def test_native_shared_sampling_cost_and_availability(native_helper: Path, groups: int) -> None:
    children: list[subprocess.Popen[str]] = []
    readers: list[cpu.ProcessGroupCpu] = []
    before = len(list(Path("/proc/self/fd").iterdir()))
    try:
        for _ in range(groups):
            child = subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            children.append(child)
            _line(child)
            readers.append(cpu.ProcessGroupCpu(child.pid))
        with cpu._lock:
            cpu._snapshot_at = float("-inf")
        first_start = time.perf_counter(); first_cpu = time.process_time()
        values = [reader.seconds() for reader in readers]
        first_cpu = time.process_time() - first_cpu; first_seconds = time.perf_counter() - first_start
        assert all(value > 0 for value in values)
        captured = cpu._snapshot_at
        cached_start = time.perf_counter(); cached_cpu = time.process_time()
        for _ in range(10):
            for reader in readers:
                assert reader.seconds() > 0
        cached_cpu = time.process_time() - cached_cpu; cached_seconds = time.perf_counter() - cached_start
        # Report whether this batch fit in one cache interval instead of changing its TTL.
        one_snapshot = cpu._snapshot_at == captured
        held = len(list(Path("/proc/self/fd").iterdir()))
        print("PROCCPU_COST " + json.dumps({"edition": "python", "groups": groups, "matching_processes": 2 * groups, "first_wall_s": first_seconds, "first_self_cpu_s": first_cpu, "cached_wall_s": cached_seconds, "cached_self_cpu_s": cached_cpu, "cached_calls": groups * 10, "one_cached_snapshot": one_snapshot, "fd_before": before, "fd_held": held, "rlimit_nofile": resource.getrlimit(resource.RLIMIT_NOFILE)}))
    finally:
        for reader in readers:
            reader.close()
        for child in children:
            assert child.stdin is not None
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            child.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
            child.stdin.close()
            assert child.stdout is not None
            child.stdout.close()
    assert len(list(Path("/proc/self/fd").iterdir())) == before


def test_shared_session_cache_corpus() -> None:
    """The Rust edition runs the same corpus, so both make the same read decisions."""
    data: object = json.loads((Path(__file__).parents[2] / "rs/testrun-core/tests/fixtures/proccpu-session-cache.json").read_text())
    assert isinstance(data, list)

    def allocator(raw: object) -> cpu._Allocator | None:
        if raw is None:
            return None
        assert isinstance(raw, dict)
        return cpu._Allocator(raw["last_pid"], raw["tasks"], raw["forks"])

    for case in data:
        assert isinstance(case, dict)
        pid_max = case.get("pid_max")
        cache = cpu._SessionCache()
        for index, step in enumerate(case["steps"]):
            start = allocator(step["allocator"])
            end = allocator(step["end"]) if "end" in step else start
            sessions = set(step["group_sessions"])
            cache.begin(start, pid_max)
            read: list[int] = []
            skipped: list[tuple[int, int]] = []
            seen: set[int] = set()
            for process in step["processes"]:
                pid, session = process["pid"], process["session"]
                seen.add(pid)
                if cache.skip(pid, sessions):
                    skipped.append((pid, session))
                else:
                    cache.record(pid, session)
                    read.append(pid)
            for pid, session in skipped:
                if start is None or end is None or pid_max is None or cpu._reallocated(start, end, pid_max, pid):
                    cache.record(pid, session)
                    read.append(pid)
            cache.retain(seen)
            assert sorted(read) == sorted(step["read"]), f"{case['name']} step {index}"


def test_allocator_records_parse_and_refuse_ambiguity() -> None:
    assert cpu._parse_loadavg("170.04 167.90 165.36 49/63307 3954637\n") == (3954637, 63307)
    assert cpu._parse_loadavg("1.0 1.0 1.0 1/2") is None
    assert cpu._parse_forks("cpu  1 2 3\nprocesses 1547387564\nprocs_running 4\n") == 1547387564
    assert cpu._parse_forks("cpu 1\n") is None
    assert cpu._parse_forks("processes 1\nprocesses 2\n") is None


def test_reallocated_with_unchanged_last_pid_and_host_forks_is_not_reallocated() -> None:
    # Inside a PID namespace the host-wide fork counter advances while this
    # namespace allocates nothing: start == end with created > 0, below any
    # full lap, so no PID counts as reallocated.
    start = cpu._Allocator(last_pid=5000, tasks=400, forks=90000)
    end = cpu._Allocator(last_pid=5000, tasks=402, forks=90050)
    for pid in (1, 4999, 5000, 5001, 4194303):
        assert not cpu._reallocated(start, end, 4194304, pid), pid


def test_native_second_snapshot_skips_other_sessions(native_helper: Path) -> None:
    """On the live host a second snapshot reads none of the PIDs in foreign
    sessions, and measures the same members. The foreign sessions are spawned
    here, so the result does not depend on how the host groups its processes."""
    with subprocess.Popen([str(native_helper), "zombie"], start_new_session=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        assert child.stdin is not None and child.stdout is not None
        _line(child)
        helpers = [subprocess.Popen(["/bin/sleep", "30"], start_new_session=True) for _ in range(32)]
        reader = cpu.ProcessGroupCpu(child.pid)
        try:
            foreign = [
                helper.pid
                for helper in helpers
                if cpu._stat(Path(f"/proc/{helper.pid}/stat").read_text()).session == helper.pid
                and cpu._stat(Path(f"/proc/{helper.pid}/stat").read_text()).session != reader.session
            ]
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
                cpu._census.begin(None, None)
            first = reader.seconds()
            cold = cpu._snapshot_reads
            with cpu._lock:
                cpu._snapshot_at = float("-inf")
            second = reader.seconds()
            warm = cpu._snapshot_reads
            warm_foreign = [pid for pid in foreign if pid in set(cpu._snapshot_read_pids)]
            cause = (
                "H2-helpers-not-in-foreign-sessions"
                if len(foreign) != len(helpers)
                else "H1-cache-dropped-or-pid-reallocated"
                if warm_foreign
                else "none"
            )
            print(
                "PROCCPU_SESSION_CACHE",
                json.dumps(
                    {
                        "edition": "python",
                        "cold_reads": cold,
                        "warm_reads": warm,
                        "registered_session": reader.session,
                        "helpers": len(helpers),
                        "foreign_helpers": len(foreign),
                        "warm_foreign_reads": len(warm_foreign),
                        "cause": cause,
                    }
                ),
            )
            assert first > 0 and second >= first
            assert len(foreign) == len(helpers), (
                f"H2: {len(helpers) - len(foreign)} of {len(helpers)} setsid helpers were not "
                "in a foreign session; the environment did not isolate them, so nothing was skippable"
            )
            assert not warm_foreign, (
                f"H1: the second snapshot re-read {len(warm_foreign)} foreign-session helpers "
                f"{warm_foreign} of {cold} cold reads; the session cache was dropped or a PID "
                "was judged reallocated"
            )
        finally:
            reader.close()
            for helper in helpers:
                helper.kill()
                helper.wait(timeout=_NATIVE_HANG_TIMEOUT_S)
            child.stdin.write("r"); child.stdin.flush()
            assert _line(child) == "reaped"
            child.stdin.write("x"); child.stdin.flush()
            assert child.wait(timeout=_NATIVE_HANG_TIMEOUT_S) == 0


def test_native_second_snapshot_skips_other_sessions_in_pid_namespace() -> None:
    """The same live test inside a child PID namespace, where the host-wide
    fork counter and the per-namespace last PID disagree. Skips where user
    namespaces are unavailable."""
    unshare = shutil.which("unshare")
    if unshare is None:
        pytest.skip("unshare is unavailable")
    flags = ["--user", "--map-root-user", "--pid", "--fork", "--mount-proc"]
    probe = subprocess.run([unshare, *flags, "true"], capture_output=True, text=True, timeout=_NATIVE_HANG_TIMEOUT_S)
    if probe.returncode != 0:
        pytest.skip(f"PID namespaces unavailable: {probe.stderr.strip()}")
    # The nested run builds the fixture and waits on it, each under the hang timeout, so its own
    # stop sits well above them; it too only stops a hung run (owner rule 346, #2765).
    result = subprocess.run(
        [
            unshare,
            *flags,
            sys.executable,
            "-m",
            "pytest",
            "tests/test_proccpu.py::test_native_second_snapshot_skips_other_sessions",
            "-x",
            "-q",
            "--no-header",
            "-p",
            "no:cacheprovider",
        ],
        capture_output=True,
        text=True,
        timeout=4 * _NATIVE_HANG_TIMEOUT_S,
        cwd=Path(__file__).parents[1],
    )
    assert result.returncode == 0, result.stdout + result.stderr
