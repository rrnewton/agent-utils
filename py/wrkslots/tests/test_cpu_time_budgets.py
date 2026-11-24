"""#2219: work budgets count CPU time, with a wall hang backstop.

Every clock here is injected through the cli seams
(``_process_cpu_seconds`` / ``_wall_now`` / ``_scan_thread_cpu_seconds``);
no verdict depends on real wall time.
"""

from __future__ import annotations

import threading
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
