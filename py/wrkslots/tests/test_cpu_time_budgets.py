"""#2219: work budgets count CPU time, with a wall hang backstop.

Every clock here is injected through the cli seams
(``_process_cpu_seconds`` / ``_wall_now`` / ``_scan_thread_cpu_seconds``);
no verdict depends on real wall time.
"""

from __future__ import annotations

import contextlib
import os
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_census_subject_progress import _fixture


class FakeClocks:
    """Mutable CPU/wall readings shared with forked census workers."""

    def __init__(self, cpu: float = 0.0, wall: float = 0.0) -> None:
        self.cpu = cpu
        self.wall = wall

    def install(self, monkeypatch: pytest.MonkeyPatch) -> "FakeClocks":
        monkeypatch.setattr(cli, "_process_cpu_seconds", lambda: self.cpu)
        monkeypatch.setattr(cli, "_wall_now", lambda: self.wall)
        return self


def test_item_budget_ignores_wall_beyond_old_budget_under_cpu_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=100.0, wall=1000.0).install(monkeypatch)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        # Wall is past the old 60-second wall budget, CPU is not.
        clocks.wall = 1000.0 + 120.0
        clocks.cpu = 100.0 + 10.0
        assert cli._item_seconds_left("the /proc scan") == pytest.approx(50.0)
        assert cli._item_wall_seconds_left("the /proc scan") == pytest.approx(
            600.0 - 120.0
        )


def test_item_budget_refuses_on_cpu_naming_cpu_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=0.0, wall=0.0).install(monkeypatch)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        clocks.cpu = 61.0
        with pytest.raises(cli.Refusal) as caught:
            cli._item_seconds_left("the /proc scan")
    message = str(caught.value)
    assert "60-second CPU work budget" in message
    assert "CPU 61.0 seconds" in message
    assert "hang backstop" not in message


def test_item_budget_refuses_on_wall_naming_hang_backstop(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=0.0, wall=0.0).install(monkeypatch)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        clocks.wall = 601.0
        with pytest.raises(cli.Refusal) as caught:
            cli._item_seconds_left("the /proc scan")
    message = str(caught.value)
    assert "600-second wall-clock hang backstop" in message
    assert "CPU 0.0 seconds" in message


def test_item_scan_completes_when_wall_passes_old_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=0.0, wall=0.0).install(monkeypatch)
    monkeypatch.setattr(cli, "_scan_thread_cpu_seconds", lambda _thread: 1.0)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        clocks.wall = 120.0

        def work(cancel: threading.Event) -> str:
            return "scanned"

        assert (
            cli._run_item_scan(work, "the /proc scan after the path fence")
            == "scanned"
        )


def test_item_scan_refuses_on_cpu_naming_cpu_budget(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=0.0, wall=0.0).install(monkeypatch)
    monkeypatch.setattr(cli, "_scan_thread_cpu_seconds", lambda _thread: 999.0)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):

        def work(cancel: threading.Event) -> str:
            cancel.wait(30)
            return "scanned"

        with pytest.raises(cli.Refusal) as caught:
            cli._run_item_scan(work, "the /proc scan after the path fence")
    assert "CPU work budget" in str(caught.value)


def test_census_budget_kinds_name_the_tripped_limit(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    clocks = FakeClocks(cpu=100.0, wall=1000.0).install(monkeypatch)
    budget = cli._CensusBudget.start(5.0)
    # Wall past the old 5-second wall budget, CPU under: no refusal.
    clocks.cpu, clocks.wall = 102.0, 1010.0
    budget.check("traversal")
    assert budget.expired() is None
    # CPU over: refusal names the CPU work budget with measured values.
    clocks.cpu = 106.0
    with pytest.raises(cli._AuditCacheTimeout) as caught:
        budget.check("traversal")
    assert caught.value.kind == "cpu"
    assert "CPU work budget of 5 seconds" in str(caught.value)
    assert "CPU 6.0 seconds" in str(caught.value)
    # Wall past the backstop: refusal names the hang backstop.
    clocks.cpu, clocks.wall = 101.0, 1400.0
    with pytest.raises(cli._AuditCacheTimeout) as caught:
        budget.check("traversal")
    assert caught.value.kind == "wall"
    assert "wall-clock hang backstop of 300 seconds" in str(caught.value)


def test_census_completes_when_wall_passes_old_wall_budget(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    fixture = _fixture(tmp_path, {"subject": (2,)})
    wall_calls = [0]

    def wall() -> float:
        wall_calls[0] += 1
        return 0.0 if wall_calls[0] <= 1 else 10.0

    monkeypatch.setattr(cli, "_process_cpu_seconds", lambda: 0.0)
    monkeypatch.setattr(cli, "_wall_now", wall)
    measured, _counters = fixture.run(100000)
    assert measured["subject"].status == "complete"
    assert measured["subject"].bytes == fixture.expected_bytes("subject")


# #2754: a running child's CPU is sampled live (``cli._live_pid_cpu_seconds``) because it reaches
# the process total only once the child is reaped. These tests inject that reading, so the
# children below sleep or block and burn no real CPU: only the injected value can reach a
# budget, and no verdict depends on real CPU or wall time.


class LiveChildReading:
    """Inject the live child CPU reading in one census phase and count the polls it answered.

    ``phase`` is ``binding`` (the root-binding worker), ``walk`` (a traversal worker before
    the root reaches its finalize phase) or ``finalize`` (a finalizing traversal worker).
    Every other poll reads 0.0.
    """

    def __init__(self, monkeypatch: pytest.MonkeyPatch, value: float, phase: str) -> None:
        self.value, self.phase = value, phase
        self.operation = ""
        self.finalizing = False
        self.injected = 0
        real_worker = cli._run_audit_cache_worker
        real_resume = cli._resume_audit_cache_root

        def worker(
            operation: str,
            work: Callable[[], Mapping[str, object]],
            *,
            deadline: cli._CensusBudget | float,
            result_limit: int,
        ) -> Mapping[str, object]:
            previous, self.operation = self.operation, operation
            try:
                return real_worker(operation, work, deadline=deadline, result_limit=result_limit)
            finally:
                self.operation = previous

        def resume(
            cache: cli.CacheDirectory,
            root_identity: Sequence[int],
            root: dict[str, object],
            *,
            budget: cli._AuditWorkBudget,
            deadline: cli._CensusBudget | float,
            finalize: bool = True,
        ) -> bool:
            previous = self.finalizing
            self.finalizing = finalize and root.get("phase") == "finalize"
            try:
                return real_resume(
                    cache, root_identity, root, budget=budget, deadline=deadline, finalize=finalize
                )
            finally:
                self.finalizing = previous

        monkeypatch.setattr(cli, "_run_audit_cache_worker", worker)
        monkeypatch.setattr(cli, "_resume_audit_cache_root", resume)
        monkeypatch.setattr(cli, "_live_pid_cpu_seconds", self.read)

    def current_phase(self) -> str:
        if self.operation == "root binding":
            return "binding"
        if self.operation == "traversal":
            return "finalize" if self.finalizing else "walk"
        return ""

    def read(self, _pid: int) -> float | None:
        if self.current_phase() == self.phase:
            self.injected += 1
            return self.value
        return 0.0


@pytest.mark.parametrize(
    ("phase", "status"),
    [("binding", "error"), ("walk", "error"), ("finalize", "partial")],
)
def test_census_counts_a_live_child_reading_that_reaches_the_cpu_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, phase: str, status: str
) -> None:
    fixture = _fixture(tmp_path, {"subject": (2,)})
    FakeClocks().install(monkeypatch)
    # The fixture's census runs with a 5-second CPU limit; its own CPU reads 0.0 throughout.
    reading = LiveChildReading(monkeypatch, 5.0, phase)
    measured, _counters = fixture.run(100000)
    assert reading.injected >= 1
    assert measured["subject"].status == status
    assert measured["subject"].bytes is None


@pytest.mark.parametrize("phase", ["binding", "walk", "finalize"])
def test_census_completes_with_a_live_child_reading_just_under_the_cpu_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, phase: str
) -> None:
    fixture = _fixture(tmp_path, {"subject": (2,)})
    FakeClocks().install(monkeypatch)
    reading = LiveChildReading(monkeypatch, 4.99, phase)
    measured, _counters = fixture.run(100000)
    assert reading.injected >= 1
    assert measured["subject"].status == "complete"
    assert measured["subject"].bytes == fixture.expected_bytes("subject")


class BlockedChild:
    """A child in its own process group that waits on a pipe the test holds, burning no CPU."""

    def __init__(self) -> None:
        read_fd, self.write_fd = os.pipe()
        try:
            self.process = subprocess.Popen(
                [sys.executable, "-c", "import os,sys; os.read(int(sys.argv[1]), 1)", str(read_fd)],
                pass_fds=(read_fd,),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                start_new_session=True,
            )
        finally:
            os.close(read_fd)

    def release(self) -> None:
        os.write(self.write_fd, b"x")

    def close(self) -> None:
        os.close(self.write_fd)
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        for stream in (self.process.stdout, self.process.stderr):
            if stream is not None:
                stream.close()


class InjectedChildReading:
    """Answer every live read of ``child`` with ``value``, releasing it at read ``release_at``.

    A reading just under the allowance releases the child at the first read, so the command
    finishes once the reading has been consulted. A reading at the allowance releases it only
    at a late read, a hang guard: a budget that counts the reading kills the child at the first
    read, and one that ignores it lets the command finish instead of hanging.
    """

    def __init__(
        self,
        monkeypatch: pytest.MonkeyPatch,
        child: BlockedChild,
        value: float,
        *,
        release_at: int,
    ) -> None:
        self.child, self.value, self.release_at = child, value, release_at
        self.reads = 0
        monkeypatch.setattr(cli, "_live_pid_cpu_seconds", self.read)

    def read(self, pid: int) -> float | None:
        assert pid == self.child.process.pid
        self.reads += 1
        if self.reads == self.release_at:
            self.child.release()
        return self.value


# Each check: (command seconds, item seconds or None, own CPU at the call, the reading that
# reaches the allowance). "own" is a command's CPU allowance with no item active (as for a
# nested-Git judgment), "item" is the remove-agent-batch item total, and "item-command" is a
# command's own allowance while an item is active.
_COMMUNICATE_CHECKS = {
    "own": (5.0, None, 0.0, 5.0),
    "item": (1000.0, 60.0, 50.0, 10.0),
    "item-command": (5.0, 60.0, 0.0, 5.0),
}


def _communicate_with_reading(
    monkeypatch: pytest.MonkeyPatch, check: str, value: float, *, release_at: int
) -> tuple[BlockedChild, InjectedChildReading, object]:
    seconds, item_seconds, own_cpu, _limit = _COMMUNICATE_CHECKS[check]
    clocks = FakeClocks().install(monkeypatch)
    refusal = cli.Refusal("the injected CPU refusal")
    child = BlockedChild()
    reading = InjectedChildReading(monkeypatch, child, value, release_at=release_at)
    context = (
        None if item_seconds is None else cli._AgentRemoveBatchContext({}, item_seconds=item_seconds)
    )
    outcome: object
    try:
        with cli._agent_batch_item_deadline(context):
            clocks.cpu = own_cpu
            try:
                outcome = cli._communicate_within(
                    child.process,
                    None,
                    seconds=seconds,
                    what="the injected command",
                    timeout_refusal=None,
                    cpu_refusal=refusal,
                )
            except cli.Refusal as caught:
                assert caught is refusal
                outcome = caught
    finally:
        child.close()
    return child, reading, outcome


@pytest.mark.parametrize("check", sorted(_COMMUNICATE_CHECKS))
def test_communicate_within_counts_a_live_child_reading_that_reaches_the_allowance(
    monkeypatch: pytest.MonkeyPatch, check: str
) -> None:
    limit = _COMMUNICATE_CHECKS[check][3]
    child, reading, outcome = _communicate_with_reading(monkeypatch, check, limit, release_at=100)
    assert isinstance(outcome, cli.Refusal)
    # Counted at the first read, before the hang guard could release the child, so only the
    # budget's group kill ended it.
    assert reading.reads == 1
    assert child.process.returncode is not None and child.process.returncode < 0


@pytest.mark.parametrize("check", sorted(_COMMUNICATE_CHECKS))
def test_communicate_within_lets_a_command_finish_with_a_live_reading_just_under_it(
    monkeypatch: pytest.MonkeyPatch, check: str
) -> None:
    limit = _COMMUNICATE_CHECKS[check][3]
    child, reading, outcome = _communicate_with_reading(
        monkeypatch, check, limit - 0.01, release_at=1
    )
    assert outcome == (b"", b"")
    assert reading.reads >= 1
    assert child.process.returncode == 0


def test_communicate_within_stops_the_group_once_when_an_escaped_child_holds_the_pipes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#3187: the exception path doesn't spend the cleanup a second time.

    The child leaves the group and keeps stdout and stderr, so the waiter
    stays blocked in ``communicate()`` after the group is dead.  That was
    exactly the state in which the exception path ran ``kill_group()``
    again, grace and reap waits included.  The injected wall clock expires
    the allowance at the first live reading, and the verdict is the signals
    sent, so no elapsed time here proves anything.
    """

    clocks = FakeClocks().install(monkeypatch)

    def expire(pid: int) -> float:
        clocks.wall = 10.0
        return 0.0

    monkeypatch.setattr(cli, "_live_pid_cpu_seconds", expire)
    monkeypatch.setattr(cli, "_AGENT_REMOVE_BATCH_TERM_GRACE_SECONDS", 0.2)
    monkeypatch.setattr(cli, "_AGENT_REMOVE_BATCH_REAP_SECONDS", 0.2)
    pids_file = tmp_path / "pids"
    script = (
        "import os, pathlib, subprocess, sys, time\n"
        "child = subprocess.Popen(\n"
        "    [sys.executable, '-c', 'import time; time.sleep(600)'],\n"
        "    start_new_session=True,\n"
        ")\n"
        "pathlib.Path(sys.argv[1]).write_text(f'{os.getpid()} {child.pid}')\n"
        "time.sleep(600)\n"
    )
    process = subprocess.Popen(
        [sys.executable, "-c", script, str(pids_file)],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    child_pid: int | None = None
    try:
        # Synchronise on the escaped child existing, not on startup speed.
        deadline = time.monotonic() + 60.0
        while not pids_file.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        leader_pid, child_pid = (
            int(item) for item in pids_file.read_text(encoding="utf-8").split()
        )
        assert leader_pid == process.pid
        signals: list[tuple[int, int]] = []
        real_killpg = os.killpg

        def recording(pgid: int, signum: int) -> None:
            signals.append((pgid, signum))
            real_killpg(pgid, signum)

        monkeypatch.setattr(os, "killpg", recording)
        refusal = cli.Refusal("the injected wall refusal")
        with pytest.raises(cli.Refusal) as caught:
            cli._communicate_within(
                process,
                None,
                seconds=1.0,
                what="the escaped-child command",
                timeout_refusal=refusal,
            )
        assert caught.value is refusal
        assert signals == [
            (process.pid, signal.SIGTERM),
            (process.pid, signal.SIGKILL),
        ]
    finally:
        if child_pid is not None:
            with contextlib.suppress(OSError):
                os.kill(child_pid, signal.SIGKILL)
        with contextlib.suppress(OSError):
            process.kill()
        with contextlib.suppress(subprocess.TimeoutExpired):
            process.wait(timeout=60.0)
        for stream in (process.stdout, process.stderr):
            if stream is not None:
                stream.close()


def test_an_eden_stretch_spends_neither_item_clock(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187: Eden pools bound Eden, while the item keeps the rest.

    The readings are the reclaim that found this, in the shape it
    read them: a clean Eden pass had spent 775.9 CPU-seconds and
    836 wall-seconds before the registered liveness command was
    even spawned.  A nested stretch can't credit that time back
    twice, a refusal inside one still excludes it, and the
    deadline a path fence already paused stays paused.
    """

    clocks = FakeClocks(cpu=100.0, wall=1000.0).install(monkeypatch)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        deadline = cli._ITEM_DEADLINE.get()
        assert deadline is not None
        clocks.cpu, clocks.wall = 110.0, 1020.0
        cli._set_item_phase("salvage")
        with cli._eden_item_stretch("Eden enumeration"):
            assert deadline.phase == "Eden enumeration"
            assert deadline.state == "paused"
            clocks.cpu += 775.9
            clocks.wall += 836.0
            with cli._eden_item_stretch("Eden call"):
                assert deadline.phase == "Eden call"
                clocks.cpu += 100.0
                clocks.wall += 100.0
            assert deadline.phase == "Eden enumeration"
            assert deadline.cpu_elapsed() == pytest.approx(10.0)
            assert deadline.wall_elapsed() == pytest.approx(20.0)
            assert cli._item_seconds_left("a Sapling child") is None
        assert deadline.phase == "salvage"
        assert deadline.state == "active"
        assert cli._item_seconds_left("the registered liveness command") == pytest.approx(
            50.0
        )
        assert cli._item_wall_seconds_left(
            "the registered liveness command"
        ) == pytest.approx(580.0)
        with pytest.raises(cli.Refusal, match="pool=locked"):
            with cli._eden_item_stretch("Eden proof"):
                clocks.cpu += 500.0
                clocks.wall += 500.0
                raise cli.Refusal("Eden removal budget spent; pool=locked")
        assert deadline.cpu_elapsed() == pytest.approx(10.0)
        cli._pause_item_deadline()
        with cli._eden_item_stretch("Eden proof"):
            clocks.cpu += 500.0
            clocks.wall += 500.0
        assert deadline.state == "paused"
        cli._resume_item_deadline()
        cli._end_item_deadline()
        # Ending the deadline by hand is what this case can see, and
        # the Eden finish never does it (#3187): a whole pure-Eden
        # removal pins the null that leaves in the report.  Where a
        # finish does end one, excluding Eden from the budget doesn't
        # rewrite history, so the field keeps the wall time the item
        # really took.
        assert deadline.seconds_before_deletion == pytest.approx(
            20.0 + 836.0 + 100.0 + 500.0 + 500.0
        )


def test_git_still_spends_the_item_budget_after_an_eden_stretch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187: a mixed row's Git accounting isn't Eden work.

    The Eden stretch leaves the earlier phase in place, so the
    refusal the Git work earns names salvage rather than blaming
    the one stretch that can't have spent the budget.  The
    undeclared-scan deadline keeps its own time for the same
    reason: it bounds a walk, not an item.
    """

    clocks = FakeClocks().install(monkeypatch)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    with cli._agent_batch_item_deadline(context):
        cli._set_item_phase("salvage")
        with cli._eden_item_stretch("Eden enumeration"):
            clocks.cpu, clocks.wall = 775.9, 836.0
        clocks.cpu += 61.0
        with pytest.raises(cli.Refusal) as caught:
            cli._GitVcs._bound("git status in /slot", None, None)
    message = str(caught.value)
    assert "60-second CPU work budget" in message and "CPU 61.0 seconds" in message
    assert "(budget phase when it ran out: salvage)" in message

    clocks.cpu, clocks.wall = 0.0, 0.0
    scan = cli._new_item_deadline(
        60.0, label="removal's undeclared nested linked worktree scan", remedy="retry"
    )
    token = cli._ITEM_DEADLINE.set(scan)
    try:
        with cli._eden_item_stretch("Eden proof"):
            clocks.cpu, clocks.wall = 61.0, 601.0
        assert scan.cpu_elapsed() == pytest.approx(61.0)
        assert scan.wall_elapsed() == pytest.approx(601.0)
    finally:
        cli._ITEM_DEADLINE.reset(token)


def test_a_live_git_child_after_eden_counts_only_the_git_cpu(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """#3187: the live-child total takes the same exclusion.

    ``_communicate_within`` used to read ``cpu_started`` direct,
    which was the one consumer an excluded-fields design could
    have missed: a Git child after an Eden pass would have been
    killed at its first live reading for Sapling's CPU.
    """

    clocks = FakeClocks().install(monkeypatch)
    child = BlockedChild()
    reading = InjectedChildReading(monkeypatch, child, 9.99, release_at=1)
    context = cli._AgentRemoveBatchContext({}, item_seconds=60.0)
    try:
        with cli._agent_batch_item_deadline(context):
            clocks.cpu = 50.0
            with cli._eden_item_stretch("Eden enumeration"):
                clocks.cpu += 775.9
                clocks.wall += 836.0
            outcome = cli._communicate_within(
                child.process,
                None,
                seconds=1000.0,
                what="git status in /slot",
                timeout_refusal=None,
            )
    finally:
        child.close()
    assert outcome == (b"", b"")
    assert reading.reads >= 1
    assert child.process.returncode == 0
