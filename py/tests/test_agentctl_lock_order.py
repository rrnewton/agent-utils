"""#2640: a drain never waits for queue delivery while it holds the pane.

The competitor in these tests is the documented order itself: it takes
the queue delivery lock first and then waits for the same host-wide pane
lock, as rename, move, repair and revive paths do.  Every drain here has
no deadline unless the test is about a deadline, so a pane-then-delivery
wait would be permanent rather than merely long.  A wedged drain is
rescued before the assertion fails, so a red run never hangs the suite.
"""

from __future__ import annotations

import fcntl
import os
import threading
import time
from collections.abc import Callable
from pathlib import Path

import pytest

import agentctl.agent as agent_api
from agentctl.agent import QueueResult, Target, drain, enqueue
from agentctl.errors import AgentDeliveryError
from agentctl.client import AgentPaneInfo
from agentctl.submission import SubmissionReceipt

from .test_herdr_agent import FakeAgentHerdr, client


class _ContendedPane(FakeAgentHerdr):
    """One Claude pane whose status the test moves under the pane lock."""

    def __init__(self) -> None:
        super().__init__()
        self.agent = "claude"
        self.session_agent = "claude"
        self.status = "idle"
        self.calls = 0
        self.working_reads = 0
        self.events: list[str] = []
        self.on_call: Callable[[int], None] | None = None
        self.on_prompt: Callable[[], None] | None = None

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        assert pane_id == "w1:p1"
        self.calls += 1
        if self.on_call is not None:
            self.on_call(self.calls)
        status = self.status
        if status == "working":
            self.working_reads += 1
            # The recheck and the wait it returns to both see the pane
            # working; only then does it become idle again.
            if self.working_reads >= 2:
                self.status = "idle"
        return AgentPaneInfo(pane_id, "w1", self.cwd, self.agent, status,
                             self.session_agent, self.session)

    def prompt_agent(self, pane_id: str, text: str) -> SubmissionReceipt | None:
        if self.on_prompt is not None:
            self.on_prompt()
        self.events.append("prompt")
        return super().prompt_agent(pane_id, text)


class _DeliveryThenPane:
    """One competitor in the documented order, on its own thread."""

    def __init__(self, root: Path, under_pane: Callable[[], None]) -> None:
        self.root = root
        self.under_pane = under_pane
        self.delivery_held = threading.Event()
        self.got_pane = False
        self.error: BaseException | None = None
        self._descriptor: int | None = None
        self._descriptor_lock = threading.Lock()
        self.thread = threading.Thread(target=self._run, daemon=True)

    def _close_delivery(self) -> None:
        with self._descriptor_lock:
            descriptor, self._descriptor = self._descriptor, None
        if descriptor is not None:
            os.close(descriptor)

    def _run(self) -> None:
        try:
            descriptor = os.open(self.root / ".delivery.lock", os.O_RDWR)
            with self._descriptor_lock:
                self._descriptor = descriptor
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            self.delivery_held.set()
            lock = agent_api._lock_target("w1:p1", "host-wide target lock")
            try:
                self.got_pane = True
                self.under_pane()
            finally:
                lock.close()
        except BaseException as error:  # surfaced by the assertions below
            self.error = error
        finally:
            self._close_delivery()

    def start(self) -> None:
        self.thread.start()
        assert self.delivery_held.wait(5), "competitor never took the delivery lock"

    def rescue(self) -> None:
        """Break a deadlocked interleaving so a red run can report it."""
        self._close_delivery()


def _drain_beside(fake: _ContendedPane, root: Path,
                  competitor: _DeliveryThenPane, **options: float) -> QueueResult:
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"),
                                 str(root), **options))  # type: ignore[arg-type]
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    worker.join(5)
    if worker.is_alive():
        competitor.rescue()
        worker.join(5)
        competitor.thread.join(5)
        raise AssertionError(
            "the unbounded drain waited for delivery while holding the pane, "
            "and the delivery-then-pane competitor waited for the pane")
    competitor.thread.join(5)
    assert not competitor.thread.is_alive(), "competitor never finished"
    assert competitor.error is None, repr(competitor.error)
    result = outcome[0]
    assert isinstance(result, QueueResult), repr(result)
    return result


def _compete_at_readiness(fake: _ContendedPane,
                          competitor: _DeliveryThenPane) -> None:
    # Pane-only target: the first check is the drain's reclassification
    # look under delivery, the second resolves the pane to lock, and the
    # third confirms it under the pane lock with delivery released.
    fake.on_call = lambda call: competitor.start() if call == 3 else None


def test_readiness_yields_the_pane_then_rechecks_before_typing(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()

    def under_pane() -> None:
        fake.events.append("competitor")
        fake.status = "working"

    competitor = _DeliveryThenPane(tmp_path, under_pane)
    _compete_at_readiness(fake, competitor)

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.working_reads >= 2, "readiness was not rechecked after the yield"
    assert fake.events == ["competitor", "prompt"]
    assert result.delivered == ("m1",)
    assert fake.runs == ["hello"]


def test_a_blocked_readiness_is_rechecked_after_the_competitor(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    fake.status = "blocked"

    def under_pane() -> None:
        fake.events.append("competitor")
        fake.status = "idle"

    competitor = _DeliveryThenPane(tmp_path, under_pane)
    _compete_at_readiness(fake, competitor)

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.events == ["competitor", "prompt"]
    assert result.delivered == ("m1",)


def test_typing_yields_the_pane_before_the_commit_lock(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    fake.receipt = SubmissionReceipt("enter", 1, 0.1, "composer cleared")
    competitor = _DeliveryThenPane(
        tmp_path, lambda: fake.events.append("competitor"))
    fake.on_prompt = competitor.start

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.events == ["prompt", "competitor"]
    assert result.delivered == ("m1",)
    assert fake.runs == ["hello"]
    assert (tmp_path / "processed/m1.json").exists()


def test_a_second_drain_in_one_thread_takes_the_delivery_lock_again(
        tmp_path: Path) -> None:
    """A raw unlock once left the counted hold registered, so every later
    relock in the thread was a no-op and the claim ran unprotected.

    Both drains run on the one worker thread, because the counted
    registry keys a hold by thread id: a first drain elsewhere could
    not leave a hold this worker would mistake for its own.  The main
    thread only holds delivery between them, so it can rescue a wedged
    worker before a red run reports it."""
    fake = _ContendedPane()
    enqueue(str(tmp_path), "first", message_id="m1")
    first_done = threading.Event()
    go = threading.Event()
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path),
                                 ready_timeout=0))
            first_done.set()
            assert go.wait(5), "main thread never took the delivery lock"
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path),
                                 ready_timeout=0, deadline=0.2))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)
            first_done.set()

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    assert first_done.wait(5), "the first drain never finished"
    first = outcome[0]
    assert isinstance(first, QueueResult), repr(first)
    assert first.delivered == ("m1",)
    enqueue(str(tmp_path), "second", message_id="m2")
    holder = os.open(tmp_path / ".delivery.lock", os.O_RDWR)
    fcntl.flock(holder, fcntl.LOCK_EX)
    go.set()
    try:
        worker.join(5)
        assert not worker.is_alive(), "the second drain typed past the delivery holder"
    finally:
        os.close(holder)
        worker.join(5)
    assert isinstance(outcome[1], AgentDeliveryError), repr(outcome[1])
    assert "deadline" in str(outcome[1])
    assert "queue delivery lock" in str(outcome[1])
    assert fake.runs == ["first"]
    assert (tmp_path / "inbox/m2.json").exists()


def test_a_new_conversation_takes_delivery_before_the_pane(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    from .test_agentctl_launch_spec import _resumed_elsewhere

    sessions, _fake, queue = _resumed_elsewhere(tmp_path, monkeypatch)
    record = sessions.get("worker")
    assert record.pane_id is not None
    pane = agent_api._lock_target(record.pane_id, "host-wide target lock")
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(sessions.anchor_new_conversation("worker", "sess-new"))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    try:
        delivery = Path(queue) / ".delivery.lock"
        held = False
        end = time.monotonic() + 3
        while time.monotonic() < end and worker.is_alive():
            descriptor = os.open(delivery, os.O_RDWR)
            try:
                try:
                    fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    held = True
                    break
                fcntl.flock(descriptor, fcntl.LOCK_UN)
            finally:
                os.close(descriptor)
            time.sleep(0.01)
        assert held, "anchor waited for the pane without holding queue delivery"
    finally:
        pane.close()
        worker.join(5)
    assert not worker.is_alive()
    assert isinstance(outcome[0], dict), repr(outcome[0])


def test_an_item_retired_during_the_yield_is_never_typed(tmp_path: Path) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()

    def under_pane() -> None:
        (tmp_path / "cancelled").mkdir(exist_ok=True)
        os.rename(tmp_path / "inbox/m1.json", tmp_path / "cancelled/m1.json")

    competitor = _DeliveryThenPane(tmp_path, under_pane)
    _compete_at_readiness(fake, competitor)

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.runs == []
    assert result.delivered == ()


def _retire_leaving_the_inbox_item(root: Path, mode: str) -> None:
    """Retire m1 the way cancellation can while a competitor holds
    delivery: the tombstone is written without a lock and its delivery
    try-lock fails, or a cancelled copy appears, and either way the
    inbox item is still there (#2640)."""
    if mode == "tombstone":
        (root / "cancel").mkdir(exist_ok=True)
        (root / "cancel/m1.json").write_text('{"id": "m1"}\n', encoding="utf-8")
    else:
        (root / "cancelled").mkdir(exist_ok=True)
        (root / "cancelled/m1.json").write_bytes((root / "inbox/m1.json").read_bytes())


@pytest.mark.parametrize("mode", ["tombstone", "cancelled-copy"])
def test_a_retirement_leaving_the_inbox_item_is_never_typed(
        tmp_path: Path, mode: str) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    enqueue(str(tmp_path), "next", message_id="m2")
    fake = _ContendedPane()
    competitor = _DeliveryThenPane(
        tmp_path, lambda: _retire_leaving_the_inbox_item(tmp_path, mode))
    _compete_at_readiness(fake, competitor)

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.runs == ["next"], "the retired prompt was typed, or its follower was lost"
    assert result.cancelled == ("m1",)
    assert result.delivered == ("m2",)
    assert not (tmp_path / "inbox/m1.json").exists()
    assert (tmp_path / "cancelled/m1.json").exists()
    assert not (tmp_path / "inflight/m1.json").exists()
    assert not (tmp_path / "inflight/m1.json.claim").exists()
    # The tombstone has done its work, as in Rust: leaving it would make
    # every later Python send or drain refuse the queue, with no item
    # left for a Rust drain to set aside and clear it.
    assert not (tmp_path / "cancel/m1.json").exists()
    enqueue(str(tmp_path), "later", message_id="m3")
    follow_up = drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path),
                      ready_timeout=5.0)
    assert follow_up.delivered == ("m3",)
    assert fake.runs == ["next", "later"]


@pytest.mark.parametrize("mode", ["tombstone", "cancelled-copy"])
def test_a_blocked_retirement_is_set_aside_not_written_back(
        tmp_path: Path, mode: str) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    fake.status = "blocked"
    competitor = _DeliveryThenPane(
        tmp_path, lambda: _retire_leaving_the_inbox_item(tmp_path, mode))
    _compete_at_readiness(fake, competitor)

    result = _drain_beside(fake, tmp_path, competitor, ready_timeout=5.0)

    assert competitor.got_pane
    assert fake.runs == []
    assert result.cancelled == ("m1",)
    assert result.blocked is None
    assert result.pending == ()
    assert not (tmp_path / "inbox/m1.json").exists()
    assert (tmp_path / "cancelled/m1.json").exists()
    assert not (tmp_path / "cancel/m1.json").exists()


def test_the_first_pane_lock_ends_at_the_deadline(tmp_path: Path) -> None:
    """The pane is held before the drain starts, so its first pane lock
    is the wait: that wait ends at the drain's deadline and leaves the
    untyped prompt pending, instead of blocking in the kernel."""
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    pane = agent_api._lock_target("w1:p1", "host-wide target lock")
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path),
                                 ready_timeout=5.0, deadline=1.0))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    try:
        worker.join(8)
        assert not worker.is_alive(), "the first pane lock outlived the drain deadline"
    finally:
        pane.close()
        worker.join(5)
    result = outcome[0]
    assert isinstance(result, QueueResult), repr(result)
    assert result.pending == ("m1",)
    assert result.blocked is not None
    assert "deadline" in result.blocked
    assert "host-wide target lock" in result.blocked
    assert fake.runs == []
    assert (tmp_path / "inbox/m1.json").exists()


def test_the_pane_retake_ends_at_the_deadline(tmp_path: Path) -> None:
    """The competitor gives delivery back but keeps the pane, so the
    drain retakes delivery and then waits for the pane: that wait ends
    at the drain's deadline instead of holding delivery past it."""
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    release_pane = threading.Event()

    def under_pane() -> None:
        competitor._close_delivery()
        assert release_pane.wait(10), "the test never released the pane"

    competitor = _DeliveryThenPane(tmp_path, under_pane)
    _compete_at_readiness(fake, competitor)
    outcome: list[object] = []

    def run() -> None:
        try:
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path),
                                 ready_timeout=5.0, deadline=2.0))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    try:
        worker.join(8)
        assert not worker.is_alive(), "the pane retake outlived the drain deadline"
    finally:
        release_pane.set()
        worker.join(5)
        competitor.thread.join(5)
    assert competitor.got_pane
    assert competitor.error is None, repr(competitor.error)
    assert isinstance(outcome[0], AgentDeliveryError), repr(outcome[0])
    assert "deadline" in str(outcome[0])
    assert "host-wide target lock" in str(outcome[0])
    assert fake.runs == []
    assert (tmp_path / "inbox/m1.json").exists()


def test_a_failed_commit_retake_does_not_leak_the_claim(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    fake.receipt = SubmissionReceipt("enter", 1, 0.1, "composer cleared")
    typed = threading.Event()
    fake.on_prompt = typed.set
    original = agent_api._verify_queue_lock

    def verify(root: str, directory_identity: tuple[int, int], path: str,
               descriptor: int, purpose: str) -> None:
        if typed.is_set():
            raise OSError("queue generation changed")
        original(root, directory_identity, path, descriptor, purpose)

    monkeypatch.setattr(agent_api, "_verify_queue_lock", verify)

    with pytest.raises(OSError, match="queue generation changed"):
        drain(client(fake), Target(pane_id="w1:p1"), str(tmp_path), ready_timeout=0)

    assert fake.runs == ["hello"]
    assert (tmp_path / "inflight/m1.json").exists()
    assert not agent_api._claim_owner_alive(str(tmp_path / "inflight"), "m1.json"), \
        "the failed retake leaked the claim flock to a dead owner"


def test_a_caller_holding_delivery_drains_without_yielding_it(tmp_path: Path) -> None:
    # The counted hold is the caller's (#1723): the drain takes the pane
    # after delivery and never unlocks a lock it does not own.
    enqueue(str(tmp_path), "hello", message_id="m1")
    fake = _ContendedPane()
    outcome: list[object] = []
    holder: list[int] = []

    def run() -> None:
        descriptor = os.open(tmp_path / ".delivery.lock", os.O_RDWR)
        holder.append(descriptor)
        took = agent_api._acquire_flock(descriptor)
        try:
            outcome.append(drain(client(fake), Target(pane_id="w1:p1"),
                                 str(tmp_path), ready_timeout=0))
        except BaseException as error:  # surfaced by the assertions below
            outcome.append(error)
        finally:
            agent_api._release_flock(descriptor, took)
            os.close(descriptor)

    worker = threading.Thread(target=run, daemon=True)
    worker.start()
    worker.join(5)
    if worker.is_alive():
        os.close(holder[0])
        worker.join(5)
        raise AssertionError("a drain under its caller's delivery lock wedged")
    result = outcome[0]
    assert isinstance(result, QueueResult), repr(result)
    assert result.delivered == ("m1",)
