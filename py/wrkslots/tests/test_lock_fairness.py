"""Writer-fair admission, config gate and named lock refusals (#2833).

The turnstile no longer lets readers barge past a waiting writer on a
timer: admission is held across the global acquisition, a writer's
intent hold is capped below the reader floor, and the one narrow
escape is a proven re-entrant child. Mutations queue without the
config pair and gate on the configuration SHA under the registry
locks. Every verdict compares acquisition events, probe results and
refusal contents; timeouts only keep a broken run from hanging.
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import os
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import TypedDict

import pytest

from wrkslots import cli
from wrkslots.tests.test_fenced_finish_lock_wait import (
    _hold_state_lock,
    _paused_remover,
    _validate_project,
)
from wrkslots.tests.test_lifecycle import (
    active_slots,
    control_directory,
    create,
    make_project,
    source_environment,
)
from wrkslots.tests.test_lock_order import _active_row, _intent_held, _wait_for

_FLAGS_FILE = os.O_RDWR | os.O_CREAT | os.O_CLOEXEC
_FLAGS_DIR = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    monkeypatch.setenv("WRKSLOTS_LOCK_ORDER_CHECK", "1")


def _wait_for_thread(
    condition: Callable[[], bool], description: str, *threads: threading.Thread
) -> None:
    """`_wait_for` for thread parties: liveness is `is_alive`, not `poll`."""

    deadline = time.monotonic() + 120.0
    while not condition():
        for thread in threads:
            assert thread.is_alive(), description
        assert time.monotonic() < deadline, description
        time.sleep(0.05)


def _flock_free(path: Path, flags: int) -> bool:
    fd = os.open(path, flags, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        fcntl.flock(fd, fcntl.LOCK_UN)
        return True
    finally:
        os.close(fd)


def _spawn_cli(
    project: Path, argv: list[str], *, env: dict[str, str] | None = None
) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [
            sys.executable,
            "-m",
            "wrkslots.tests.idle_validation_host",
            "--project-root",
            str(project),
            *argv,
        ],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=source_environment(env),
    )


def _project_with_slots(tmp_path: Path) -> Path:
    project, _repository, _remote = make_project(tmp_path)
    for index in (1, 2):
        made = create(
            project,
            slot=f"slot{index:02d}",
            agent=f"codex-{index}",
            branch=f"codex/task{index}",
        )
        assert made.returncode == 0, made.stderr
    return project


def _hold_shared(
    subject: Path, entered: threading.Event, release: threading.Event
) -> threading.Thread:
    def hold() -> None:
        with cli._locked(subject, exclusive=False, wait_seconds=30):
            entered.set()
            release.wait(timeout=300)

    thread = threading.Thread(target=hold, daemon=True)
    thread.start()
    return thread


def test_t1_post_announcement_reader_refuses_instead_of_barging(
    tmp_path: Path,
) -> None:
    subject = tmp_path / "ACTIVE"
    holder_entered, holder_release = threading.Event(), threading.Event()
    holder = _hold_shared(subject, holder_entered, holder_release)
    assert holder_entered.wait(timeout=120)
    writer_acquired = threading.Event()
    writer_errors: list[BaseException] = []

    def writer() -> None:
        try:
            with cli._locked(subject, exclusive=True, wait_seconds=60):
                writer_acquired.set()
        except BaseException as exc:  # noqa: BLE001 - recorded for the verdict
            writer_errors.append(exc)

    writer_thread = threading.Thread(target=writer, daemon=True)
    writer_thread.start()
    try:
        _wait_for_thread(
            lambda: _intent_held(tmp_path), "writer never announced", writer_thread
        )
        outcomes: list[str] = []

        def late_reader() -> None:
            try:
                with cli._locked(subject, exclusive=False, wait_seconds=0.5):
                    outcomes.append("acquired")
            except cli._LockBusy:
                outcomes.append("refused")

        reader_thread = threading.Thread(target=late_reader, daemon=True)
        reader_thread.start()
        reader_thread.join(timeout=120)
        assert outcomes == ["refused"], outcomes
        assert not writer_acquired.is_set()
    finally:
        holder_release.set()
        holder.join(timeout=120)
    writer_thread.join(timeout=120)
    assert writer_errors == []
    assert writer_acquired.is_set()


def test_t2_admission_is_atomic_against_a_writer_announcement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    subject = tmp_path / "ACTIVE"
    holder_entered, holder_release = threading.Event(), threading.Event()
    holder = _hold_shared(subject, holder_entered, holder_release)
    assert holder_entered.wait(timeout=120)
    real_until = cli._flock_until
    real_blocking = cli._flock_blocking
    paused = threading.Event()
    proceed = threading.Event()
    reader_acquired = threading.Event()
    writer_blocking = threading.Event()
    writer_granted = threading.Event()
    calls: dict[int, int] = {}
    calls_lock = threading.Lock()

    def pausing_until(fd: int, operation: int, deadline: float) -> bool:
        identity = threading.get_ident()
        with calls_lock:
            calls[identity] = calls.get(identity, 0) + 1
            count = calls[identity]
        # The reader's second shared flock is its global acquisition:
        # hold it there, between admission passage and global grant.
        if operation == fcntl.LOCK_SH and count == 2 and threading.current_thread().name == "t2-reader":
            paused.set()
            proceed.wait(timeout=300)
        granted = real_until(fd, operation, deadline)
        if operation == fcntl.LOCK_EX and threading.current_thread().name == "t2-writer":
            if granted:
                writer_granted.set()
        return granted

    def signaling_blocking(fd: int, operation: int, deadline: float) -> bool:
        if threading.current_thread().name == "t2-writer":
            writer_blocking.set()
        return real_blocking(fd, operation, deadline)

    monkeypatch.setattr(cli, "_flock_until", pausing_until)
    monkeypatch.setattr(cli, "_flock_blocking", signaling_blocking)

    def reader() -> None:
        with cli._locked(subject, exclusive=False, wait_seconds=60):
            reader_acquired.set()

    reader_thread = threading.Thread(target=reader, name="t2-reader", daemon=True)
    writer_acquired = threading.Event()

    def writer() -> None:
        with cli._locked(subject, exclusive=True, wait_seconds=60):
            writer_acquired.set()

    writer_thread = threading.Thread(target=writer, name="t2-writer", daemon=True)
    try:
        reader_thread.start()
        assert paused.wait(timeout=120), "reader never reached its global flock"
        writer_thread.start()
        # State proof, no window: the writer is blocked inside its
        # admission wait while the reader still holds admission shared
        # (paused before its global flock), so the writer cannot have
        # announced. On the old code the writer's admission grant
        # fires instead, because the reader already released it.
        _wait_for_thread(
            lambda: writer_blocking.is_set() or writer_granted.is_set(),
            "writer admission never settled",
            writer_thread,
        )
        assert writer_blocking.is_set(), "writer announced during reader passage"
        assert not writer_granted.is_set()
        assert not _intent_held(tmp_path), "writer announced during reader passage"
    finally:
        proceed.set()
        holder_release.set()
    reader_thread.join(timeout=120)
    writer_thread.join(timeout=120)
    holder.join(timeout=120)
    assert reader_acquired.is_set()
    assert writer_acquired.is_set()


def _create_argv(slot: str, agent: str) -> list[str]:
    return [
        "--wait-lock",
        "120",
        "create",
        slot,
        "--slot-type",
        "agent",
        "--coordinator-authorized",
        "--agent",
        agent,
        "--task",
        f"task-{slot}",
        "--purpose",
        f"test {slot}",
        "--owner-pid",
        str(os.getpid()),
        "--coordinator-pid",
        str(os.getpid()),
        "--repo",
        "product=repo",
        "--branch",
        f"product=codex/{slot}",
    ]


def _assert_queued_without_config(
    project: Path, party: subprocess.Popen[str]
) -> None:
    control = control_directory(project)
    _wait_for(lambda: _intent_held(control), "the writer never queued", party)
    assert _flock_free(project, _FLAGS_DIR), "project-root flock held while queued"
    assert _flock_free(control / "config.lock", _FLAGS_FILE), (
        "config.lock held while queued"
    )


def test_t3_queued_create_and_register_hold_no_config_lock(tmp_path: Path) -> None:
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    reader_fd = os.open(control / "ACTIVE.global.lock", _FLAGS_FILE, 0o600)
    fcntl.flock(reader_fd, fcntl.LOCK_SH)
    create_party: subprocess.Popen[str] | None = None
    register_party: subprocess.Popen[str] | None = None
    try:
        create_party = _spawn_cli(project, _create_argv("slot03", "codex-3"))
        _assert_queued_without_config(project, create_party)
        os.close(reader_fd)
        reader_fd = -1
        _out, err = create_party.communicate(timeout=300)
        assert create_party.returncode == 0, err

        # A direct keeper: register an existing worktree as a slot.
        subprocess.run(
            [
                "git",
                "-C",
                str(project / "repo"),
                "worktree",
                "add",
                str(project / "worktrees" / "slot04" / "product"),
                "-b",
                "codex/slot04",
            ],
            check=True,
            capture_output=True,
            text=True,
        )
        reader_fd = os.open(control / "ACTIVE.global.lock", _FLAGS_FILE, 0o600)
        fcntl.flock(reader_fd, fcntl.LOCK_SH)
        register_party = _spawn_cli(
            project,
            [
                "--wait-lock",
                "120",
                "register",
                "slot04",
                "--slot-type",
                "agent",
                "--coordinator-authorized",
                "--agent",
                "codex-4",
                "--task",
                "task-slot04",
                "--purpose",
                "test slot04",
                "--owner-pid",
                str(os.getpid()),
                "--coordinator-pid",
                str(os.getpid()),
                "--verified-live",
                "--repo",
                "product=repo",
            ],
        )
        _assert_queued_without_config(project, register_party)
        os.close(reader_fd)
        reader_fd = -1
        _out, err = register_party.communicate(timeout=300)
        assert register_party.returncode == 0, err
    finally:
        if reader_fd >= 0:
            os.close(reader_fd)
        for party in (create_party, register_party):
            if party is not None and party.poll() is None:
                party.kill()
    slots = {row["slot"] for row in active_slots(project) if isinstance(row, dict)}
    assert {"slot03", "slot04"} <= slots


def test_t3_keeper_family_queues_without_config_and_ledger_stays_clean(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The no-pair-while-queued ledger across the keeper family: a
    fenced finish, a direct mutation, and a prevalidated round."""
    project = _project_with_slots(tmp_path)
    config = cli._load_config(str(project), "testhost")
    control = control_directory(project)
    events: list[tuple[int, str]] = []
    sequence = [0]
    real_config = cli._locked_config
    real_locked = cli._locked

    def stamp(kind: str) -> None:
        sequence[0] += 1
        events.append((sequence[0], kind))

    @contextlib.contextmanager
    def ledger_config(*args: object, **kwargs: object) -> Iterator[None]:
        stamp("config-enter")
        try:
            with real_config(*args, **kwargs):  # type: ignore[arg-type]
                yield
        finally:
            stamp("config-exit")

    @contextlib.contextmanager
    def ledger_locked(
        subject: Path, **kwargs: object
    ) -> Iterator[None]:
        if subject.name == "ACTIVE":
            stamp("global-enter")
        with real_locked(subject, **kwargs):  # type: ignore[arg-type]
            yield

    monkeypatch.setattr(cli, "_locked_config", ledger_config)
    monkeypatch.setattr(cli, "_locked", ledger_locked)
    outcome: list[str] = []

    def run_queued(name: str, body: object) -> None:
        entered, release = threading.Event(), threading.Event()
        holder = _hold_shared(control / "ACTIVE", entered, release)
        assert entered.wait(timeout=120)
        thread = threading.Thread(target=body, daemon=True)  # type: ignore[arg-type]
        thread.start()
        try:
            _wait_for_thread(lambda: _intent_held(control), f"{name} never queued", thread)
            assert _flock_free(project, _FLAGS_DIR), (
                f"project-root flock held while {name} queued"
            )
            assert _flock_free(control / "config.lock", _FLAGS_FILE), (
                f"config.lock held while {name} queued"
            )
        finally:
            release.set()
            thread.join(timeout=120)
            holder.join(timeout=120)

    def fenced() -> None:
        try:
            with cli._fenced_finish_locks(
                config, "revalidate the fenced finish", control / "FINISH.test.journal"
            ):
                outcome.append("fenced-acquired")
        except cli.Refusal as exc:
            outcome.append(str(exc))

    def direct() -> None:
        try:
            with cli._mutation_locks(config, 30):
                outcome.append("direct-acquired")
        except cli.Refusal as exc:
            outcome.append(str(exc))

    def prevalidated() -> None:
        try:
            result: tuple[str, list[object]] = cli._run_prevalidated_mutation(
                config,
                30,
                "probe",
                lambda: object(),
                lambda _identity, _prepared: ("done", []),
            )
            outcome.append(f"prevalidated-{result[0]}")
        except cli.Refusal as exc:
            outcome.append(str(exc))

    run_queued("fenced finish", fenced)
    run_queued("direct mutation", direct)
    run_queued("prevalidated round", prevalidated)
    assert outcome == [
        "fenced-acquired",
        "direct-acquired",
        "prevalidated-done",
    ], outcome
    config_spans = [
        (enter, exit_)
        for (enter, kind), (exit_, kind2) in zip(events, events[1:])
        if kind == "config-enter" and kind2 == "config-exit"
    ]
    global_enters = [seq for seq, kind in events if kind == "global-enter"]
    assert len(config_spans) >= 3 and len(global_enters) >= 3, events
    for enter, exit_ in config_spans:
        following = [seq for seq in global_enters if seq > enter]
        assert following and exit_ < following[0], events
        assert not any(enter < seq < exit_ for seq in global_enters), events


def test_t4_heartbeat_records_while_reader_loop_still_runs(tmp_path: Path) -> None:
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    subject = control / "ACTIVE"
    cond = threading.Condition()

    class _ChainState(TypedDict):
        attempts: list[int]
        acquired: list[int]
        post: int
        drain: bool
        stop: bool

    state: _ChainState = {
        "attempts": [0, 0],
        "acquired": [0, 0],
        "post": 0,
        "drain": False,
        "stop": False,
    }
    announced = threading.Event()

    gate = threading.Event()

    def reader(index: int) -> None:
        successor = 1 - index
        cycle = 0
        while True:
            if cycle >= 1:
                # The chain does not cycle freely before the create
                # announces: second attempts wait for the gate, so the
                # announcement snapshot is stable.
                gate.wait(timeout=300)
            cycle += 1
            with cond:
                if state["stop"]:
                    return
                state["attempts"][index] += 1
                cond.notify_all()
            try:
                with cli._locked(subject, exclusive=False, wait_seconds=120):
                    with cond:
                        state["acquired"][index] += 1
                        if announced.is_set():
                            state["post"] += 1
                        seen = state["acquired"][successor]
                        cond.notify_all()
                        cond.wait_for(
                            lambda: state["drain"]
                            or state["stop"]
                            or state["acquired"][successor] > seen,
                            timeout=300,
                        )
            except cli._LockBusy:
                with cond:
                    cond.notify_all()
                return

    readers = [
        threading.Thread(target=reader, args=(index,), daemon=True)
        for index in (0, 1)
    ]
    for thread in readers:
        thread.start()
    create_party: subprocess.Popen[str] | None = None
    heartbeat_party: subprocess.Popen[str] | None = None
    recorded = threading.Event()
    heartbeat_done: dict[str, object] = {}

    def watch_heartbeat() -> None:
        assert heartbeat_party is not None
        out, err = heartbeat_party.communicate(timeout=600)
        heartbeat_done["rc"] = heartbeat_party.returncode
        heartbeat_done["out"] = out
        heartbeat_done["err"] = err
        recorded.set()
        with cond:
            cond.notify_all()

    try:
        with cond:
            assert cond.wait_for(
                lambda: state["acquired"] == [1, 1], timeout=120
            ), state
        create_party = _spawn_cli(project, _create_argv("slot03", "codex-3"))
        _wait_for(lambda: _intent_held(control), "create never queued", create_party)
        with cond:
            snap_attempts = list(state["attempts"])
            snap_acquired = list(state["acquired"])
        announced.set()
        # Short-wait branch: a heartbeat queued behind the create
        # refuses naming another writer waiting, and records nothing.
        short_party = _spawn_cli(
            project,
            [
                "--wait-lock",
                "0.5",
                "heartbeat",
                "slot01",
                "--agent",
                "codex-1",
                "--owner-pid",
                str(os.getpid()),
                "--expected-generation",
                "1",
            ],
        )
        _short_out, short_err = short_party.communicate(timeout=120)
        assert short_party.returncode == 3, short_err
        assert "another writer is waiting" in short_err
        heartbeat_party = _spawn_cli(
            project,
            [
                "--wait-lock",
                "300",
                "heartbeat",
                "slot01",
                "--agent",
                "codex-1",
                "--owner-pid",
                str(os.getpid()),
                "--expected-generation",
                "1",
            ],
        )
        watcher = threading.Thread(target=watch_heartbeat, daemon=True)
        watcher.start()
        gate.set()
        with cond:
            settled = cond.wait_for(
                lambda: recorded.is_set()
                or state["post"] >= 2
                or (
                    any(
                        state["attempts"][i] > snap_attempts[i]
                        for i in (0, 1)
                    )
                    and state["acquired"] == snap_acquired
                    and not recorded.is_set()
                ),
                timeout=300,
            )
            assert settled, state
            assert state["post"] == 0, f"readers barged after announcement: {state}"
            # The chain is stably queued behind the create: let the
            # in-flight readers drain. The loop keeps attempting while
            # the create and then the heartbeat run.
            state["drain"] = True
            cond.notify_all()
        assert recorded.wait(timeout=300), heartbeat_done
        assert heartbeat_done["rc"] == 0, heartbeat_done
        assert any(thread.is_alive() for thread in readers), (
            "reader loop stopped before the heartbeat recorded"
        )
        _out, err = create_party.communicate(timeout=300)
        assert create_party.returncode == 0, err
    finally:
        with cond:
            state["stop"] = True
            cond.notify_all()
        for thread in readers:
            thread.join(timeout=120)
        for party in (create_party, heartbeat_party):
            if party is not None and party.poll() is None:
                party.kill()
    assert _active_row(project, "slot01")["slot"] == "slot01"


def test_t5_writer_death_leaves_no_stale_intent(tmp_path: Path) -> None:
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    reader_fd = os.open(control / "ACTIVE.global.lock", _FLAGS_FILE, 0o600)
    fcntl.flock(reader_fd, fcntl.LOCK_SH)
    party: subprocess.Popen[str] | None = None
    try:
        party = _spawn_cli(project, _create_argv("slot03", "codex-3"))
        _wait_for(lambda: _intent_held(control), "writer never queued", party)
        party.kill()
        party.communicate(timeout=120)
        _wait_for(
            lambda: not _intent_held(control), "dead writer left its intent held"
        )
        assert (control / "ACTIVE.global.intent.lock").exists()
    finally:
        os.close(reader_fd)
        if party is not None and party.poll() is None:
            party.kill()
    made = _spawn_cli(project, _create_argv("slot03", "codex-3"))
    _out, err = made.communicate(timeout=300)
    assert made.returncode == 0, err


def test_t6_config_change_during_queue_refuses_direct_keeper(
    tmp_path: Path,
) -> None:
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    subprocess.run(
        [
            "git",
            "-C",
            str(project / "repo"),
            "worktree",
            "add",
            str(project / "worktrees" / "slot03" / "product"),
            "-b",
            "codex/slot03",
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    reader_fd = os.open(control / "ACTIVE.global.lock", _FLAGS_FILE, 0o600)
    fcntl.flock(reader_fd, fcntl.LOCK_SH)
    party: subprocess.Popen[str] | None = None
    try:
        party = _spawn_cli(
            project,
            [
                "--wait-lock",
                "120",
                "register",
                "slot03",
                "--slot-type",
                "agent",
                "--coordinator-authorized",
                "--agent",
                "codex-3",
                "--task",
                "task-slot03",
                "--purpose",
                "test slot03",
                "--owner-pid",
                str(os.getpid()),
                "--coordinator-pid",
                str(os.getpid()),
                "--verified-live",
                "--repo",
                "product=repo",
            ],
        )
        _wait_for(lambda: _intent_held(control), "register never queued", party)
        config_path = project / ".wrkslots.yml"
        config_path.write_text(config_path.read_text() + "# gate probe\n")
        os.close(reader_fd)
        reader_fd = -1
        _out, err = party.communicate(timeout=300)
    finally:
        if reader_fd >= 0:
            os.close(reader_fd)
        if party is not None and party.poll() is None:
            party.kill()
    assert party.returncode != 0
    assert "configuration changed while this command was queueing" in err
    assert "nothing was written" in err
    slots = {row["slot"] for row in active_slots(project) if isinstance(row, dict)}
    assert "slot03" not in slots


def test_t6_same_bytes_load_hashes_the_bytes_it_parses(tmp_path: Path) -> None:
    project = _project_with_slots(tmp_path)
    config, sha256 = cli._load_config_with_sha(str(project), "testhost")
    assert sha256 == cli._file_sha256(project / ".wrkslots.yml")
    assert config.machine == "testhost"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(config_path.read_text() + "# changed\n")
    _again, changed_sha = cli._load_config_with_sha(str(project), "testhost")
    assert changed_sha != sha256
    assert changed_sha == cli._file_sha256(config_path)


def _status_child(
    project: Path, *, env: dict[str, str], wait_lock: str = "30"
) -> subprocess.Popen[str]:
    return subprocess.Popen(
        [
            sys.executable,
            "-m",
            "wrkslots.tests.idle_validation_host",
            "--project-root",
            str(project),
            "--wait-lock",
            wait_lock,
            "status",
            "--slot",
            "slot01",
        ],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
    )


def test_t7_reentrant_child_passes_and_non_descendant_waits(
    tmp_path: Path,
) -> None:
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    subject = control / "ACTIVE"
    writer_acquired = threading.Event()

    def writer() -> None:
        with cli._locked(subject, exclusive=True, wait_seconds=120):
            writer_acquired.set()

    writer_thread = threading.Thread(target=writer, daemon=True)
    child: subprocess.Popen[str] | None = None
    stranger: subprocess.Popen[str] | None = None
    sleeper: subprocess.Popen[bytes] | None = None
    try:
        with cli._locked(subject, exclusive=False, wait_seconds=30):
            writer_thread.start()
            _wait_for_thread(
                lambda: _intent_held(control), "writer never announced", writer_thread
            )
            # (i) Direct child with the holder's token passes admission.
            child = _status_child(project, env=cli._spawn_env(source_environment()))
            out, err = child.communicate(timeout=120)
            assert child.returncode == 0, err
            assert "slot01" in out
            assert not writer_acquired.is_set()
            # (iv) A token naming a pid that is not the parent queues.
            sleeper = subprocess.Popen(["sleep", "120"])
            assert sleeper is not None
            lock_path = control / "ACTIVE.global.lock"
            observed = lock_path.stat()
            forged = dict(source_environment())
            forged[cli.HELD_READER_LOCK_ENV] = (
                f"{sleeper.pid}:{'0' * 16}:{observed.st_dev}:{observed.st_ino}"
            )
            stranger = _status_child(project, env=forged, wait_lock="0.5")
            _out, err = stranger.communicate(timeout=120)
            assert stranger.returncode == 3, err
            assert "queued behind a waiting writer" in err
            assert not writer_acquired.is_set()
    finally:
        for party in (child, stranger, sleeper):
            if party is not None and party.poll() is None:
                party.kill()
    writer_thread.join(timeout=120)
    assert writer_acquired.is_set()


def test_t7_grandchild_token_rejected_by_parent_check(tmp_path: Path) -> None:
    """The grandchild does inherit the token through the non-wrkslots
    intermediate; what this proves is the parent-pid rejection."""
    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    subject = control / "ACTIVE"
    writer_acquired = threading.Event()

    def writer() -> None:
        with cli._locked(subject, exclusive=True, wait_seconds=120):
            writer_acquired.set()

    writer_thread = threading.Thread(target=writer, daemon=True)
    try:
        with cli._locked(subject, exclusive=False, wait_seconds=30):
            writer_thread.start()
            _wait_for_thread(
                lambda: _intent_held(control), "writer never announced", writer_thread
            )
            env = cli._spawn_env(source_environment())
            script = (
                "import os, subprocess, sys\n"
                "print(os.environ.get('WRKSLOTS_HELD_READER_LOCK', 'absent'))\n"
                "done = subprocess.run([sys.executable, '-m', "
                "'wrkslots.tests.idle_validation_host', '--project-root', "
                f"{str(project)!r}, '--wait-lock', '0.5', 'status', '--slot', 'slot01'], "
                "text=True, capture_output=True)\n"
                "print(done.returncode)\n"
                "print(done.stderr)\n"
            )
            done = subprocess.run(
                [sys.executable, "-c", script],
                text=True,
                capture_output=True,
                env=env,
                timeout=120,
            )
            lines = done.stdout.splitlines()
            assert lines[0] != "absent", done.stdout
            assert lines[1] == "3", done.stdout
            assert "queued behind a waiting writer" in done.stdout
            assert not writer_acquired.is_set()
    finally:
        writer_thread.join(timeout=120)
    assert writer_acquired.is_set()


def test_t7_token_is_stripped_after_one_generation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(cli.HELD_READER_LOCK_ENV, "1234:token:1:2")
    cli._take_reader_reentry_variable()
    try:
        assert cli.HELD_READER_LOCK_ENV not in os.environ
        assert cli._reader_reentry_claim == "1234:token:1:2"
    finally:
        cli._reader_reentry_claim = None


def test_t7_writer_intent_cap_admits_queued_reader(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_WRITER_INTENT_CAP_SECONDS", 3.0)
    subject = tmp_path / "ACTIVE"
    entered, release = threading.Event(), threading.Event()
    holder = _hold_shared(subject, entered, release)
    assert entered.wait(timeout=120)
    writer_outcome: list[str] = []
    reader_acquired = threading.Event()

    def writer() -> None:
        try:
            with cli._locked(subject, exclusive=True, wait_seconds=120):
                writer_outcome.append("acquired")
        except cli._LockBusy as exc:
            writer_outcome.append(str(exc))

    def reader() -> None:
        with cli._locked(subject, exclusive=False, wait_seconds=30):
            reader_acquired.set()

    writer_thread = threading.Thread(target=writer, daemon=True)
    reader_thread = threading.Thread(target=reader, daemon=True)
    try:
        writer_thread.start()
        # Condition-based wait (rule 346): the writer has announced
        # when the intent lock is held, or it has already reached its
        # outcome (capped and refused) before a poll could see the
        # announcement. The outer timeout is a backstop only; no
        # liveness assertion races the writer's exit.
        announce_deadline = time.monotonic() + 120
        while not (_intent_held(tmp_path) or writer_outcome):
            assert time.monotonic() < announce_deadline, "writer never announced"
            time.sleep(0.05)
        reader_thread.start()
        writer_thread.join(timeout=120)
        assert writer_outcome and "writer-intent limit was reached" in writer_outcome[0]
        assert reader_acquired.wait(timeout=120), "queued reader never admitted"
    finally:
        release.set()
        holder.join(timeout=120)
        reader_thread.join(timeout=120)
    with cli._locked(subject, exclusive=True, wait_seconds=30):
        pass


def test_t7_capped_fenced_finish_refuses_then_recover_completes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _validate_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    from wrkslots.tests.test_lifecycle import stub_validate_batch_censuses

    stub_validate_batch_censuses(monkeypatch)
    monkeypatch.setattr(cli, "_assert_slot_unused", lambda *_a, **_k: None)
    monkeypatch.setattr(cli, "_WRITER_INTENT_CAP_SECONDS", 0.25)
    remover, results, _fenced, proceed = _paused_remover(project, monkeypatch)
    held, release = threading.Event(), threading.Event()
    holder = _hold_state_lock(config, held, release)
    try:
        assert held.wait(timeout=120)
        proceed.set()
        remover.join(timeout=120)
    finally:
        proceed.set()
        release.set()
        remover.join(timeout=120)
        holder.join(timeout=120)
    assert results != [0]
    err = capsys.readouterr().err
    assert "writer-intent limit was reached" in err
    assert "wrkslots recover" in err
    assert cli._validate_batch_seal_journals(config) != []
    assert cli._outstanding_journals(config) != []
    # The named remedy completes it: recover, not a second remove.
    assert (
        cli.main(
            [
                "--project-root",
                str(project),
                "--wait-lock",
                "30",
                "recover",
                "--coordinator-authorized",
                "--coordinator-pid",
                str(os.getpid()),
            ]
        )
        == 0
    )
    assert [row["slot"] for row in active_slots(project) if isinstance(row, dict)] == []
    assert cli._outstanding_journals(config) == []
    assert cli._validate_batch_seal_journals(config) == []


def test_t7_overlap_reread_waits_for_the_writer(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _project_with_slots(tmp_path)
    config = cli._load_config(str(project), "testhost")
    control = control_directory(project)
    # Stage an overlap: slot01 active and archived at once, through
    # the event-sourced archive writer main's loader folds.
    archive = cli._load_archive(config)
    row = next(
        record for record in cli._load_active(config).slots if record.slot == "slot01"
    )
    finished = "2026-09-02T00:00:00Z"
    entry: dict[str, object] = {
        "archive_id": f"{config.machine}:slot01:{row.generation}:{finished}",
        "slot": "slot01",
        "agent": row.agent,
        "task": row.task,
        "purpose": row.purpose,
        "machine": config.machine,
        "generation": row.generation,
        "created_at": finished,
        "finished_at": finished,
        "mode": "remove",
        "actor": "coordinator",
        "physical_storage": "removed",
        "validation": ["staged overlap for the re-read test"],
        "limitations": [],
        "continuation": "none needed",
        "checkouts": cli._record_to_obj(row)["checkouts"],
    }
    cli._write_archive_state(
        config,
        cli.ArchiveState(
            archive.machine, archive.revision + 1, (*archive.records, entry)
        ),
        action="slot-archived",
        slot="slot01",
        evidence={"archive_id": entry["archive_id"]},
    )
    writer_acquired = threading.Event()
    holder_entered, holder_release = threading.Event(), threading.Event()
    holder = _hold_shared(control / "ACTIVE", holder_entered, holder_release)
    assert holder_entered.wait(timeout=120)

    def writer() -> None:
        with cli._locked(control / "ACTIVE", exclusive=True, wait_seconds=120):
            writer_acquired.set()

    writer_thread = threading.Thread(target=writer, daemon=True)
    outcome: list[object] = []

    def reread() -> None:
        try:
            outcome.append(cli._validate_global_state(config))
        except BaseException as exc:  # noqa: BLE001 - recorded for the verdict
            outcome.append(exc)

    reread_thread = threading.Thread(target=reread, name="t7-reread", daemon=True)
    real_until = cli._flock_until
    reread_at_admission = threading.Event()
    admission_bounds: list[float] = []

    def recording_until(fd: int, operation: int, deadline: float) -> bool:
        if threading.current_thread().name == "t7-reread" and operation == fcntl.LOCK_SH:
            if not admission_bounds:
                admission_bounds.append(deadline - time.monotonic())
                reread_at_admission.set()
        return real_until(fd, operation, deadline)

    monkeypatch.setattr(cli, "_flock_until", recording_until)
    try:
        writer_thread.start()
        _wait_for_thread(lambda: _intent_held(control), "writer never announced", writer_thread)
        reread_thread.start()
        assert reread_at_admission.wait(timeout=120), "re-read never reached admission"
        # State proof: the writer holds intent exclusively and the
        # holder still holds shared, so the re-read's admission grant
        # is impossible until the holder releases. The recorded bound
        # is the reader floor, not the old 10 s deferral.
        assert _intent_held(control)
        assert not outcome, f"re-read returned before the writer ran: {outcome}"
        assert admission_bounds and admission_bounds[0] > 60, admission_bounds
        assert not writer_acquired.is_set()
    finally:
        holder_release.set()
        holder.join(timeout=120)
        writer_thread.join(timeout=120)
        reread_thread.join(timeout=120)
    assert writer_acquired.is_set()
    assert outcome and isinstance(outcome[0], cli._RegistryOverlap), outcome


def test_t8_reader_wait_seconds_floor_and_explicit() -> None:
    defaulted = argparse.Namespace(wait_lock=30.0, wait_lock_defaulted=True)
    assert cli._reader_wait_seconds(defaulted) == cli._READER_LOCK_WAIT_FLOOR_SECONDS
    explicit = argparse.Namespace(wait_lock=7.0, wait_lock_defaulted=False)
    assert cli._reader_wait_seconds(explicit) == 7.0
    zero = argparse.Namespace(wait_lock=0.0, wait_lock_defaulted=False)
    assert cli._reader_wait_seconds(zero) == 0.0
    assert cli._OVERLAP_REREAD_LOCK_WAIT_SECONDS == cli._READER_LOCK_WAIT_FLOOR_SECONDS
    assert cli._WRITER_INTENT_CAP_SECONDS < cli._READER_LOCK_WAIT_FLOOR_SECONDS
    assert (
        cli._READER_LOCK_WAIT_FLOOR_SECONDS - cli._WRITER_INTENT_CAP_SECONDS == 60.0
    )


def test_t8_reader_wiring_reaches_top_level_takes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _project_with_slots(tmp_path)
    real_locked = cli._locked
    waits: list[float | None] = []

    @contextlib.contextmanager
    def recording_locked(
        subject: Path, *, exclusive: bool, wait_seconds: float | None
    ) -> Iterator[None]:
        if subject.name == "ACTIVE" and not exclusive:
            waits.append(wait_seconds)
        with real_locked(subject, exclusive=exclusive, wait_seconds=wait_seconds):
            yield

    monkeypatch.setattr(cli, "_locked", recording_locked)
    for argv in (
        ["status", "--slot", "slot01"],
        ["doctor", "--quick"],
        ["audit"],
        ["unpushed"],
    ):
        waits.clear()
        assert cli.main(["--project-root", str(project), *argv]) == 0, argv
        assert waits, argv
        assert all(wait == cli._READER_LOCK_WAIT_FLOOR_SECONDS for wait in waits), (
            argv,
            waits,
        )
    # Candidate reads keep their caller bound.
    waits.clear()
    config = cli._load_config(str(project), "testhost")
    cli._current_retirement_candidates(config, 7.0)
    assert waits == [7.0], waits


def test_t9_refusal_text_names_lock_wait_and_holder_class(
    tmp_path: Path,
) -> None:
    subject = tmp_path / "ACTIVE"
    entered, release = threading.Event(), threading.Event()
    holder = _hold_shared(subject, entered, release)
    assert entered.wait(timeout=120)
    try:
        with pytest.raises(cli._LockBusy) as caught:
            with cli._locked(subject, exclusive=True, wait_seconds=0.2):
                pass
        busy = caught.value
        assert "state lock is busy" in str(busy)
        assert "waited" in str(busy)
        assert busy.holder_class == "shared holders"
        assert busy.lock_name == "ACTIVE.global"
        assert busy.waited_seconds > 0
        assert "retry" in str(busy)
    finally:
        release.set()
        holder.join(timeout=120)
    # An exclusive holder classifies a shared waiter's refusal.
    with cli._locked(subject, exclusive=True, wait_seconds=30):
        with pytest.raises(cli._LockBusy) as caught:
            with cli._locked(subject, exclusive=False, wait_seconds=0.2):
                pass
        assert caught.value.holder_class == "an exclusive holder"


def test_t9_lock_busy_json_keys_are_unchanged(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    import json

    project = _project_with_slots(tmp_path)
    control = control_directory(project)
    fd = os.open(control / "ACTIVE.global.lock", _FLAGS_FILE, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX)
    try:
        rc = cli.main(
            [
                "--project-root",
                str(project),
                "--wait-lock",
                "0.2",
                "status",
                "--slot",
                "slot01",
                "--format",
                "json",
            ]
        )
    finally:
        os.close(fd)
    assert rc == 3
    payload = json.loads(capsys.readouterr().out)
    assert set(payload) == {"status", "reason", "message", "refusal_class", "remedy", "retryable"}
    assert payload["reason"] == "lock-busy"
    assert "state lock is busy" in payload["message"]
    assert "waited" in payload["message"]


def test_t10_deletion_probe_refuses_before_any_write(tmp_path: Path) -> None:
    """Unit test: the probe at `_begin_finish` entry, staged directly."""
    project = _project_with_slots(tmp_path)
    config = cli._load_config(str(project), "testhost")
    control = control_directory(project)
    journal_path = cli._finish_journal_path(config, "slot01")
    holder = subprocess.Popen(
        [
            sys.executable,
            "-c",
            "import fcntl, os, sys, time\n"
            "fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT, 0o644)\n"
            "fcntl.flock(fd, fcntl.LOCK_EX)\n"
            "print('held', flush=True)\n"
            "time.sleep(120)\n",
            str(cli._finish_deletion_lock_path(journal_path)),
        ],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        assert holder.stdout is not None
        assert holder.stdout.readline().strip() == "held"
        state = cli._load_active(config)
        record = cli._find_record(state, "slot01")
        with pytest.raises(cli.Refusal, match="finish deletion already in progress"):
            cli._begin_finish(
                config,
                state,
                record,
                cli._FinishContext(mode="remove", actor="coordinator"),
                journal_path=journal_path,
            )
        assert not journal_path.exists()
    finally:
        holder.kill()
        holder.communicate(timeout=120)
