"""write-handoff and release warm the event memo before the locks (#2835).

Both commands used to run the whole-fleet validation inside the exclusive
mutation locks on a cold per-process event memo, so every call parsed and
chain-verified every event file while holding the locks, and fleet-wide
dead-mount probing started one child process per FUSE mount in the same
hold. A herd of writers therefore drained at one full parse per writer.

These tests pin where the work runs now, by counting instrumented
operations split by whether the exclusive lock is held, never by wall
time: the fleet validation runs once before the locks through the
lock-free `_once` form, the locked validation still decides, and under
the locks only the acted slot's mounts are probed. Bounds on thread
waits below are harness backstops only; every verdict is a count, an
event, or a refusal.
"""

from __future__ import annotations

import contextlib
import fcntl
import io
import json
import os
import subprocess
import threading
import time
from collections.abc import Callable
from pathlib import Path

import pytest

from wrkslots import cli, slotimage
from wrkslots.tests.test_lifecycle import (
    checkout,
    command,
    control_directory,
    create,
    make_project,
    raw_command,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")
    monkeypatch.setenv("WRKSLOTS_LOCK_ORDER_CHECK", "1")
    # The permits read the host's #2062 floor file; an operator's real
    # one must not size (or, malformed, shrink) a test's permit set.
    monkeypatch.setenv("MEMORY_FLOOR_CONFIG", str(tmp_path / "memory-floor.toml"))
    monkeypatch.delenv("MEMORY_FLOOR_MEMINFO", raising=False)


def _flock_held(path: Path) -> bool:
    fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        fcntl.flock(fd, fcntl.LOCK_UN)
        return False
    finally:
        os.close(fd)


def _exclusive_held(project: Path) -> bool:
    """Is the ACTIVE registry write lock held, by anyone?"""

    registry = control_directory(project) / "ACTIVE.global.lock"
    return registry.exists() and _flock_held(registry)


class _Ledger:
    """Count parses, mount probes, and lock-free validations by lock state."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch, project: Path) -> None:
        self.project = project
        self.parses: list[tuple[str, bool]] = []
        self.probes: list[tuple[str, bool, str]] = []
        self.validations: list[tuple[bool, bool]] = []
        self.on_first_free_parse: Callable[[], None] | None = None
        self.settled_total = 0
        self.settled_parsed = threading.Event()
        parse = cli._event_from_path

        def counted_parse(
            path: Path,
            machine: str,
            expected_sequence: int,
            previous: str,
            *,
            require_filename: bool = True,
        ) -> dict[str, object]:
            held = _exclusive_held(self.project)
            self.parses.append((str(path), held))
            if not held and self.on_first_free_parse is not None:
                hook = self.on_first_free_parse
                self.on_first_free_parse = None
                hook()
            settled_seen = {name for name, _held in self.parses}
            if self.settled_total and len(settled_seen) >= self.settled_total:
                self.settled_parsed.set()
            return parse(
                path,
                machine,
                expected_sequence,
                previous,
                require_filename=require_filename,
            )

        monkeypatch.setattr(cli, "_event_from_path", counted_parse)
        # Count through whichever probe seam this code has: the
        # three-state probe, or the boolean form it replaced. Either
        # way the counts judge where probing runs, not which name it has.
        probe: Callable[[Path], str] | None = getattr(
            cli, "_mount_point_probe", None
        )
        if probe is not None:

            def counted_probe(point: Path) -> str:
                held = _exclusive_held(self.project)
                result = probe(point)
                self.probes.append((str(point), held, result))
                return result

            monkeypatch.setattr(cli, "_mount_point_probe", counted_probe)
        else:
            is_dead = cli._mount_point_is_dead

            def counted_is_dead(point: Path) -> bool:
                held = _exclusive_held(self.project)
                result = is_dead(point)
                self.probes.append(
                    (str(point), held, "dead" if result else "live")
                )
                return result

            monkeypatch.setattr(cli, "_mount_point_is_dead", counted_is_dead)
        validate_once = cli._validate_global_state_once

        def counted_validate_once(
            config: cli.Config, *, require_repository: bool = True
        ) -> tuple[list[cli.ActiveState], list[cli.ArchiveState]]:
            self.validations.append(
                (_exclusive_held(self.project), require_repository)
            )
            return validate_once(config, require_repository=require_repository)

        monkeypatch.setattr(cli, "_validate_global_state_once", counted_validate_once)

    def settled_under_lock(self, settled: set[str]) -> set[str]:
        return {name for name, held in self.parses if held and name in settled}

    def settled_before_lock(self, settled: set[str]) -> set[str]:
        return {name for name, held in self.parses if not held and name in settled}

    def probes_for(self, point: Path) -> list[tuple[bool, str]]:
        return [
            (held, result)
            for name, held, result in self.probes
            if name == str(point)
        ]


def _event_paths(project: Path) -> list[Path]:
    return sorted((control_directory(project) / "EVENTS.testhost").glob("*.json"))


def _settle(monkeypatch: pytest.MonkeyPatch, project: Path) -> set[str]:
    """Move the memo clock past the stability window; return settled paths."""

    paths = _event_paths(project)
    clock = max(os.lstat(path).st_ctime_ns for path in paths)
    clock += cli._EVENT_MEMO_STABLE_NS
    monkeypatch.setattr(cli, "_event_memo_clock_ns", lambda: clock)
    return {str(path) for path in paths}


def _project_with_slots(tmp_path: Path, count: int = 3) -> Path:
    project, _repository, _remote = make_project(tmp_path)
    for index in range(1, count + 1):
        made = create(
            project,
            slot=f"slot{index:02d}",
            agent=f"codex-{index}",
            branch=f"codex/task{index}",
        )
        assert made.returncode == 0, made.stderr
    return project


def _handoff_source(tmp_path: Path) -> Path:
    source = tmp_path / "handoff-input.md"
    source.write_text("continue from the published commit\n", encoding="utf-8")
    return source


def _write_handoff_argv(project: Path, source: Path) -> list[str]:
    return [
        "--project-root", str(project), "write-handoff", "slot01",
        "--agent", "codex-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--from-file", str(source),
    ]


def _release_argv(project: Path) -> list[str]:
    return [
        "--project-root", str(project), "release", "slot01",
        "--agent", "codex-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1",
    ]


def _published_handoff(project: Path, source: Path) -> None:
    done = raw_command(
        project,
        "write-handoff", "slot01", "--agent", "codex-1",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
        "--from-file", str(source),
    )
    assert done.returncode == 0, done.stderr


def _run_in_thread(argv: list[str]) -> tuple[threading.Thread, dict[str, object]]:
    outcome: dict[str, object] = {}

    def run() -> None:
        stdout = io.StringIO()
        stderr = io.StringIO()
        try:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                outcome["rc"] = cli.main(argv)
        except BaseException as exc:  # noqa: BLE001 -- reported by the assert below
            outcome["error"] = exc
        outcome["out"] = stdout.getvalue()
        outcome["err"] = stderr.getvalue()

    thread = threading.Thread(target=run)
    thread.start()
    return thread, outcome


def _fake_mounts(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    points: list[Path],
    dead: list[Path],
) -> None:
    """List `points` as FUSE mounts; the probe child reports `dead` as dead."""

    table = "24 1 0:22 / / rw shared:1 - ext4 /dev/root rw\n" + "".join(
        f"{100 + index} 24 0:{276 + index} / {point} rw,nosuid,nodev "
        f"shared:{9 + index} - fuse edenfs: rw,user_id=1000\n"
        for index, point in enumerate(points)
    )
    fake = tmp_path / "fake-mountinfo"
    fake.write_text(table)
    monkeypatch.setattr(cli, "_SELF_MOUNTINFO", fake)
    monkeypatch.setattr(
        slotimage, "mount_table", lambda mountinfo=None: slotimage._parse_mount_table(table)
    )
    monkeypatch.setenv(
        "WRKSLOTS_TEST_DEAD_MOUNT_PATHS",
        os.pathsep.join(str(point) for point in dead),
    )


def test_write_handoff_parses_no_settled_event_under_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    settled = _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)
    events_before = len(_event_paths(project))

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 0, (
        capsys.readouterr().err
    )

    # The warming parsed every settled file before the locks; the locked
    # section parsed none of them again.
    assert ledger.settled_before_lock(settled) == settled
    assert ledger.settled_under_lock(settled) == set()
    config = cli._load_config(str(project), "testhost")
    assert cli._handoff_sidecar_path(config, "slot01", 1).is_file()
    kinds = [event["kind"] for event in cli._load_events(config)]
    assert "handoff-written" in kinds
    assert len(_event_paths(project)) > events_before


def test_release_parses_no_settled_event_under_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    _published_handoff(project, _handoff_source(tmp_path))
    settled = _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)
    events_before = len(_event_paths(project))

    assert cli.main(_release_argv(project)) == 0, capsys.readouterr().err

    assert ledger.settled_before_lock(settled) == settled
    assert ledger.settled_under_lock(settled) == set()
    config = cli._load_config(str(project), "testhost")
    kinds = [event["kind"] for event in cli._load_events(config)]
    assert "owner-released" in kinds
    assert len(_event_paths(project)) == events_before + 1


def test_warming_completes_while_a_writer_holds_the_exclusive_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _project_with_slots(tmp_path)
    settled = _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)
    ledger.settled_total = len(settled)
    config = cli._load_config(str(project), "testhost")

    with (
        cli._locked(config.control / "ACTIVE", exclusive=True, wait_seconds=5.0),
        cli._locked(cli._active_path(config), exclusive=True, wait_seconds=5.0),
    ):
        thread, outcome = _run_in_thread(
            _write_handoff_argv(project, _handoff_source(tmp_path))
        )
        # The verdict is the parse counter's event, not the wait bound:
        # every settled file is parsed while this test still holds the
        # exclusive locks, so the warming took no registry lock (its
        # memory permit is not one).
        warmed = ledger.settled_parsed.wait(60)
        parses_at_release = len(ledger.parses)

    thread.join(60)
    assert not thread.is_alive()
    assert warmed
    assert {name for name, _held in ledger.parses[:parses_at_release]} >= settled
    assert "error" not in outcome, outcome.get("error")
    assert outcome["rc"] == 0, outcome["err"]
    # Nothing settled was parsed again once the locked section ran.
    later = {name for name, _held in ledger.parses[parses_at_release:]}
    assert later & settled == set()


def test_warming_uses_the_locked_validations_repository_flag(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 0, (
        capsys.readouterr().err
    )
    free = [flag for held, flag in ledger.validations if not held]
    assert free == [False]

    ledger.validations.clear()
    assert cli.main(_release_argv(project)) == 0, capsys.readouterr().err
    free = [flag for held, flag in ledger.validations if not held]
    assert free == [True]


def test_write_handoff_probes_other_slots_only_before_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [other])
    _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)

    rc = cli.main(_write_handoff_argv(project, _handoff_source(tmp_path)))
    err = capsys.readouterr().err
    assert rc == 0, err

    other_probes = ledger.probes_for(other)
    assert other_probes
    assert all(not held for held, _result in other_probes)
    assert all(result == "dead" for _held, result in other_probes)
    own_probes = ledger.probes_for(own)
    assert any(held for held, _result in own_probes)
    assert err.count(f"WARNING: dead FUSE entry at {other}") == 1
    assert "owning slot slot02" in err


def test_release_probes_other_slots_only_before_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    _published_handoff(project, _handoff_source(tmp_path))
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [other])
    _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)

    rc = cli.main(_release_argv(project))
    err = capsys.readouterr().err
    assert rc == 0, err

    other_probes = ledger.probes_for(other)
    assert other_probes
    assert all(not held for held, _result in other_probes)
    own_probes = ledger.probes_for(own)
    assert any(held for held, _result in own_probes)
    assert err.count(f"WARNING: dead FUSE entry at {other}") == 1


def test_wedged_other_mount_never_blocks_the_locked_section(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project = _project_with_slots(tmp_path)
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [other])
    _settle(monkeypatch, project)
    started = threading.Event()
    release_probe = threading.Event()
    seen: list[tuple[str, bool]] = []

    def wedged(point: Path) -> bool:
        seen.append((str(point), _exclusive_held(project)))
        if point == other:
            started.set()
            release_probe.wait(60)
            return True
        return False

    def wedged_probe(point: Path) -> str:
        return "dead" if wedged(point) else "live"

    monkeypatch.setattr(cli, "_mount_point_probe", wedged_probe, raising=False)
    monkeypatch.setattr(cli, "_mount_point_is_dead", wedged)
    thread, outcome = _run_in_thread(
        _write_handoff_argv(project, _handoff_source(tmp_path))
    )

    started_ok = started.wait(60)
    # The wedged probe is running with no lock held; only then may the
    # command proceed to queue for the locks.
    free_at_start = (str(other), False) in seen
    release_probe.set()
    thread.join(60)
    assert not thread.is_alive()
    assert started_ok
    assert free_at_start
    assert "error" not in outcome, outcome.get("error")
    assert outcome["rc"] == 0, outcome["err"]
    assert f"dead FUSE entry at {other}" in str(outcome["err"])


def test_acted_slot_dead_mount_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [own])
    _settle(monkeypatch, project)
    events_before = len(_event_paths(project))

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 3

    err = capsys.readouterr().err
    assert f"dead FUSE entry at {own}" in err
    assert "lies in slot slot01" in err
    config = cli._load_config(str(project), "testhost")
    assert not cli._handoff_sidecar_path(config, "slot01", 1).exists()
    assert len(_event_paths(project)) == events_before


def test_acted_mount_that_recovers_during_queueing_does_not_refuse(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [own])
    _settle(monkeypatch, project)
    own_calls = 0

    def recovering(point: Path) -> bool:
        nonlocal own_calls
        if point != own:
            return False
        own_calls += 1
        return own_calls == 1

    def recovering_probe(point: Path) -> str:
        return "dead" if recovering(point) else "live"

    monkeypatch.setattr(cli, "_mount_point_probe", recovering_probe, raising=False)
    monkeypatch.setattr(cli, "_mount_point_is_dead", recovering)

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 0, (
        capsys.readouterr().err
    )

    # The fleet pass recorded the point dead; the locked acted-scope
    # re-probe found it live and cleared the finding.
    assert own_calls >= 2
    config = cli._load_config(str(project), "testhost")
    assert cli._handoff_sidecar_path(config, "slot01", 1).is_file()


def test_corrupt_registry_still_refuses_after_swallowed_warming(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    paths = _event_paths(project)
    target = paths[1]
    document = json.loads(target.read_text(encoding="utf-8"))
    digest = str(document["sha256"])
    document["sha256"] = ("0" if digest[0] != "0" else "1") + digest[1:]
    target.write_text(json.dumps(document), encoding="utf-8")
    events_before = len(paths)

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 3

    config = cli._load_config(str(project), "testhost")
    assert not cli._handoff_sidecar_path(config, "slot01", 1).exists()
    assert len(_event_paths(project)) == events_before


def test_writer_committed_during_warming_is_seen_under_the_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    _published_handoff(project, _handoff_source(tmp_path))
    _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)
    fired: list[int] = []

    def concurrent_hold() -> None:
        done = command(project, "hold", "slot01", "--reason", "concurrent writer")
        assert done.returncode == 0, done.stderr
        fired.append(done.returncode)

    ledger.on_first_free_parse = concurrent_hold

    rc = cli.main(_release_argv(project))
    err = capsys.readouterr().err

    # The hook fired during the lock-free warming, and the locked
    # validation judged the registry the hold left behind.
    assert fired == [0]
    assert rc == 3, err
    assert "is held" in err


def test_missing_other_repository_handoff_warms_and_release_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The specified flag scenario, not just the flag ledger (#2835).

    Another slot's repository path is missing. Write-handoff's locked
    call uses ``require_repository=False``, so its warming must too: a
    ``True`` warming would fail, be swallowed, and leave every settled
    parse under the lock. Release requires repositories and refuses.
    """

    project, _repository, remote = make_project(tmp_path)
    made = create(project, slot="slot01", agent="codex-1", branch="codex/task1")
    assert made.returncode == 0, made.stderr
    other = project / "repo-other"
    subprocess.run(
        ["git", "clone", str(remote), str(other)],
        check=True,
        capture_output=True,
        text=True,
    )
    made = create(
        project,
        slot="slot02",
        agent="codex-2",
        branch="codex/task2",
        repository_name="repo-other",
    )
    assert made.returncode == 0, made.stderr
    settled = _settle(monkeypatch, project)
    other.rename(tmp_path / "repo-other-gone")
    ledger = _Ledger(monkeypatch, project)

    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 0, (
        capsys.readouterr().err
    )
    assert ledger.settled_before_lock(settled) == settled
    assert ledger.settled_under_lock(settled) == set()
    config = cli._load_config(str(project), "testhost")
    assert cli._handoff_sidecar_path(config, "slot01", 1).is_file()
    events_before = len(_event_paths(project))

    assert cli.main(_release_argv(project)) == 3
    err = capsys.readouterr().err
    assert "repo-other" in err
    assert len(_event_paths(project)) == events_before


def test_release_acted_slot_dead_mount_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    _published_handoff(project, _handoff_source(tmp_path))
    own = checkout(project, "slot01")
    other = checkout(project, "slot02")
    _fake_mounts(monkeypatch, tmp_path, [own, other], [own])
    _settle(monkeypatch, project)
    events_before = len(_event_paths(project))

    assert cli.main(_release_argv(project)) == 3

    err = capsys.readouterr().err
    assert f"dead FUSE entry at {own}" in err
    assert "lies in slot slot01" in err
    assert len(_event_paths(project)) == events_before


def test_prewarm_discovery_failure_is_swallowed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """`_discover_dead_mounts` itself is inside the try, not after it."""

    project = _project_with_slots(tmp_path)
    config = cli._load_config(str(project), "testhost")
    states, _archives = cli._validate_global_state_once(
        config, require_repository=False
    )

    def broken(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError("synthetic discovery failure")

    monkeypatch.setattr(cli, "_discover_dead_mounts", broken)
    # No raise is the verdict: the failure is swallowed.
    cli._prewarm_dead_mount_discovery(config, states, "slot01")


# --- The bounded warming permits (#2835) ---------------------------------
#
# Warming moves the fleet parse from serial to parallel, and the mutation
# memo keeps it: the issue's synthetic measurement extrapolates 5.446 GiB
# for one warmed process at 103,842 events, so a 200-writer herd exceeds
# the measured host. A writer therefore takes one of a small set of flock
# permits before warming and keeps it while its memo lives; on expiry it
# skips warming with a printed note and proceeds cold, never refused.


def _hold_permit(control: Path, index: int) -> int:
    directory = control / cli._WRITER_WARMING_PERMIT_DIRECTORY
    directory.mkdir(exist_ok=True)
    fd = os.open(
        directory / f"permit-{index:02d}.lock",
        os.O_RDWR | os.O_CREAT | os.O_CLOEXEC,
        0o600,
    )
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return fd


def _drop_permit(fd: int) -> None:
    fcntl.flock(fd, fcntl.LOCK_UN)
    os.close(fd)


def test_warming_permit_count_follows_the_measurement_and_memtotal() -> None:
    gib = 1 << 30
    # The issue measurement itself: 103,842 events at 27,000 bytes each
    # estimates the recorded 5.446 GiB warmed process.
    measured = cli._warmed_process_estimate_bytes(103_842, 103_842 * 27_000)
    assert abs(measured / gib - 5.446) < 0.001
    # The measured host (MemTotal 1,010.415 GiB) is capped, not given the
    # 45 permits its quarter-memory budget alone would allow.
    assert cli._warming_permit_count_for(int(1010.415 * gib), measured) == (
        cli._WRITER_WARMING_PERMIT_CAP
    )
    # The 75% host reserve binds on ordinary hosts, and the budget
    # first pays for the one writer that may parse cold under the
    # locks beside the permit holders.
    assert cli._warming_permit_count_for(256 * gib, measured) == 10
    assert cli._warming_permit_count_for(128 * gib, measured) == 4
    # The heavy floor (64 GiB minimum) binds before the reserve here:
    # an 80 GiB host budgets 16 GiB, not the reserve's 20 GiB, which
    # after the cold writer leaves one permit, not two.
    assert cli._warming_permit_count_for(80 * gib, measured) == 1
    # A host at or below the floor still gets one permit, never zero:
    # the decided bounded doubling (one warmed beside one cold), so
    # warming is not disabled outright below the heavy floor.
    assert cli._warming_permit_count_for(64 * gib, measured) == 1
    assert cli._warming_permit_count_for(16 * gib, measured) == 1
    assert cli._warming_permit_count_for(0, measured) == 1
    # A smaller registry warms more writers at once; the same event count
    # at twice the measured event size warms fewer (bytes are charged,
    # not just files).
    smaller = cli._warmed_process_estimate_bytes(25_000, 25_000 * 27_000)
    assert cli._warming_permit_count_for(256 * gib, smaller) == (
        cli._WRITER_WARMING_PERMIT_CAP
    )
    fatter = cli._warmed_process_estimate_bytes(103_842, 103_842 * 54_000)
    assert cli._warming_permit_count_for(256 * gib, fatter) == 4


def test_warming_census_counts_event_files_and_falls_back_conservatively(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "control"
    for machine, sizes in (("a", [10, 20]), ("b", [7])):
        directory = control / f"EVENTS.{machine}"
        directory.mkdir(parents=True)
        for index, size in enumerate(sizes, start=1):
            (directory / f"{index:020d}.json").write_bytes(b"x" * size)
    # An in-flight atomic write and the ACTIVE pair of a machine with
    # events are not warmed history.
    (control / "EVENTS.a" / f"{3:020d}.json.tmp.1").write_bytes(b"x" * 99)
    (control / "ACTIVE.a.json").write_text("{}")
    assert cli._warming_event_census(control) == (3, 37, 0)

    # Unknowns are one permit, never a guess: an unexpected event-log
    # entry, a census past its named bound, and no readable MemTotal.
    monkeypatch.setattr(cli, "_host_mem_total_bytes", lambda: 256 << 30)
    assert cli._warming_permit_count(control) == cli._WRITER_WARMING_PERMIT_CAP
    (control / "EVENTS.a" / "stray").write_text("x")
    assert cli._warming_event_census(control) is None
    assert cli._warming_permit_count(control) == 1
    (control / "EVENTS.a" / "stray").unlink()
    monkeypatch.setattr(cli, "_WRITER_WARMING_CENSUS_EVENTS_LIMIT", 2)
    assert cli._warming_event_census(control) is None
    monkeypatch.setattr(cli, "_WRITER_WARMING_CENSUS_EVENTS_LIMIT", 1 << 18)
    monkeypatch.setattr(cli, "_host_mem_total_bytes", lambda: None)
    assert cli._warming_permit_count(control) == 1


def test_warming_permit_wait_wakes_on_any_release_and_expires(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    control = tmp_path / "control"
    control.mkdir()
    monkeypatch.setattr(cli, "_warming_permit_count", lambda _control: 2)
    held = [_hold_permit(control, 0), _hold_permit(control, 1)]
    baseline = sum(
        thread.name == "wrkslots-warming-permit" for thread in threading.enumerate()
    )
    outcome: dict[str, tuple[int | None, str | None]] = {}

    def acquire() -> None:
        outcome["result"] = cli._acquire_warming_permit(control, 60.0)

    thread = threading.Thread(target=acquire)
    thread.start()
    # Both permit flocks are being waited on in the kernel (one named
    # helper each), not polled: only then release the second permit, so
    # a waiter blocked on the first permit alone would never return.
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        waiting = sum(
            item.name == "wrkslots-warming-permit" for item in threading.enumerate()
        )
        if waiting >= baseline + 2:
            break
        time.sleep(0.005)
    _drop_permit(held[1])
    thread.join(60)
    assert not thread.is_alive()
    fd, failure = outcome["result"]
    assert failure is None
    assert isinstance(fd, int)
    # The permits live in their own subdirectory, never the control top
    # level a registry identity inventories.
    permits = control / cli._WRITER_WARMING_PERMIT_DIRECTORY
    assert sorted(path.name for path in permits.iterdir()) == [
        "permit-00.lock",
        "permit-01.lock",
    ]
    assert _flock_held(permits / "permit-01.lock")
    cli._release_warming_permit(fd)

    # Every permit held past the bound is an expiry, not a refusal.
    held[1] = _hold_permit(control, 1)
    try:
        fd, failure = cli._acquire_warming_permit(control, 0.05)
        assert fd is None
        assert failure is not None and "no warming permit" in failure
    finally:
        for item in held:
            _drop_permit(item)

    # An unusable permit directory is unavailable, also never a refusal.
    blocked = tmp_path / "blocked"
    blocked.mkdir()
    (blocked / cli._WRITER_WARMING_PERMIT_DIRECTORY).write_text("not a directory")
    fd, failure = cli._acquire_warming_permit(blocked, 60.0)
    assert fd is None
    assert failure is not None


def test_permit_expiry_skips_warming_with_a_note_and_proceeds_cold(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project = _project_with_slots(tmp_path)
    settled = _settle(monkeypatch, project)
    ledger = _Ledger(monkeypatch, project)
    monkeypatch.setattr(cli, "_warming_permit_count", lambda _control: 1)
    held = _hold_permit(control_directory(project), 0)
    try:
        # An explicit zero lock wait bounds the permit wait too, so the
        # one held permit expires at once for both commands.
        argv = _write_handoff_argv(project, _handoff_source(tmp_path))
        argv[2:2] = ["--wait-lock", "0"]
        assert cli.main(argv) == 0
        err = capsys.readouterr().err
        assert "NOTE:" in err and "warming permit" in err
        assert "proceeding cold" in err
        # No lock-free validation ran; the locked one parsed the settled
        # history itself, exactly as the command did before warming.
        assert not [
            held_lock for held_lock, _flag in ledger.validations if not held_lock
        ]
        assert ledger.settled_under_lock(settled) == settled
        config = cli._load_config(str(project), "testhost")
        assert cli._handoff_sidecar_path(config, "slot01", 1).is_file()

        ledger.validations.clear()
        argv = _release_argv(project)
        argv[2:2] = ["--wait-lock", "0"]
        assert cli.main(argv) == 0
        err = capsys.readouterr().err
        assert "NOTE:" in err and "proceeding cold" in err
        assert not [
            held_lock for held_lock, _flag in ledger.validations if not held_lock
        ]
        kinds = [event["kind"] for event in cli._load_events(config)]
        assert "owner-released" in kinds
    finally:
        _drop_permit(held)


def test_warming_permit_is_held_while_the_memo_lives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """Releasing at the end of warming would bound nothing (#2835).

    The parsed history stays in the mutation memo through the lock queue
    and the locked section, so the permit must still be held when the
    locked validation runs, and free once the command's memo scope ends.
    """

    project = _project_with_slots(tmp_path)
    _settle(monkeypatch, project)
    monkeypatch.setattr(cli, "_warming_permit_count", lambda _control: 1)
    permit = (
        control_directory(project)
        / cli._WRITER_WARMING_PERMIT_DIRECTORY
        / "permit-00.lock"
    )
    seen: list[tuple[bool, bool]] = []
    validate_once = cli._validate_global_state_once

    def recording(
        config: cli.Config, *, require_repository: bool = True
    ) -> tuple[list[cli.ActiveState], list[cli.ArchiveState]]:
        seen.append((_exclusive_held(project), _flock_held(permit)))
        return validate_once(config, require_repository=require_repository)

    monkeypatch.setattr(cli, "_validate_global_state_once", recording)
    assert cli.main(_write_handoff_argv(project, _handoff_source(tmp_path))) == 0, (
        capsys.readouterr().err
    )

    # The lock-free warming and at least one locked validation, every
    # one of them under the permit; the memo scope then dropped it.
    assert seen[0] == (False, True)
    assert any(held_lock for held_lock, _permit in seen)
    assert all(held_permit for _lock, held_permit in seen)
    assert not _flock_held(permit)


def test_warming_census_charges_snapshot_only_state(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A legacy archive is not estimated near the intercept (#2835).

    A machine with no events falls back to its unbounded ACTIVE and
    ARCHIVED JSON, and a machine with events may parse its SNAPSHOT
    fold; counting only EVENTS gave a multi-GiB archive the cap.
    """

    gib = 1 << 30
    control = tmp_path / "control"
    (control / "EVENTS.a").mkdir(parents=True)
    (control / "EVENTS.a" / f"{1:020d}.json").write_bytes(b"x" * 10)
    (control / "SNAPSHOT.a.json").write_bytes(b"x" * 11)
    # The pair of a machine with events is not read by the validation.
    (control / "ACTIVE.a.json").write_bytes(b"x" * 1000)
    (control / "ARCHIVED.a.json").write_bytes(b"x" * 1000)
    # A snapshot-only machine (sparse, so the test holds no GiB) and
    # one whose log exists but is empty, which falls back the same way.
    (control / "ACTIVE.legacy.json").write_bytes(b"x" * 5)
    with (control / "ARCHIVED.legacy.json").open("wb") as archive:
        archive.truncate(3 * gib)
    (control / "EVENTS.empty").mkdir()
    (control / "ACTIVE.empty.json").write_bytes(b"x" * 7)
    (control / "ARCHIVED.empty.json").write_bytes(b"x" * 9)
    assert cli._warming_event_census(control) == (1, 10, 3 * gib + 32)

    monkeypatch.setattr(cli, "_host_mem_total_bytes", lambda: 256 * gib)
    # About 6.25 GiB a warmed process: 9 permits on 256 GiB, not the
    # 16 the few event bytes alone would have given.
    assert cli._warming_permit_count(control) == 9
    # Snapshot bytes add to the per-event charge, never hide under it.
    assert cli._warmed_process_estimate_bytes(
        103_842, 103_842 * 27_000, 3 * gib
    ) > cli._warmed_process_estimate_bytes(103_842, 103_842 * 27_000) + 6 * gib

    # A SNAPSHOT past the loader's own cap is never read, so not charged.
    with (control / "SNAPSHOT.a.json").open("wb") as snapshot:
        snapshot.truncate(cli._SNAPSHOT_MAX_BYTES + 1)
    assert cli._warming_event_census(control) == (1, 10, 3 * gib + 21)
    # A symlinked snapshot-only file is what the strict loader refuses:
    # one permit, and the locked validation reports the real problem.
    (control / "ARCHIVED.legacy.json").unlink()
    (control / "ARCHIVED.legacy.json").symlink_to(control / "ACTIVE.legacy.json")
    assert cli._warming_event_census(control) is None
    assert cli._warming_permit_count(control) == 1


def test_warming_permits_read_the_shared_memory_floor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The #2062 floor is the per-host file, not its defaults (#2835)."""

    gib = 1 << 30
    # The contract's meminfo override is honoured too.
    meminfo = tmp_path / "meminfo"
    meminfo.write_text("MemTotal:       268435456 kB\nMemAvailable: 1 kB\n")
    monkeypatch.setenv("MEMORY_FLOOR_MEMINFO", str(meminfo))
    assert cli._host_mem_total_bytes() == 256 * gib

    control = tmp_path / "control"
    control.mkdir()
    monkeypatch.setattr(
        cli,
        "_warming_event_census",
        lambda _control: (103_842, 103_842 * 27_000, 0),
    )
    floor_file = tmp_path / "memory-floor.toml"
    # A MemTotal too large to convert to float -- through the override
    # or a corrupt file; /proc/meminfo cannot produce one -- is unknown,
    # not an OverflowError out of the floor's percent scaling, which
    # even a zero floor reaches (0.0 times the integer still converts
    # it). Judged in bytes, not KiB: 10**308 KiB converts, its byte
    # product does not. One past CPython's integer-string limit likewise.
    for huge in ("9" * 400, "1" + "0" * 308, "9" * 5000):
        meminfo.write_text(f"MemTotal: {huge} kB\n")
        for floor_text in (
            None,
            "heavy_min_gib = 0\nheavy_percent_of_total = 0\n",
        ):
            if floor_text is None:
                floor_file.unlink(missing_ok=True)
            else:
                floor_file.write_text(floor_text)
            assert cli._warming_permit_count(control) == 1, (
                len(huge),
                floor_text,
            )
            assert cli._host_mem_total_bytes() is None, len(huge)
    # A huge but float-representable MemTotal is still read as written.
    meminfo.write_text(f"MemTotal: {'1' + '0' * 305} kB\n")
    assert cli._host_mem_total_bytes() == 1024 * 10**305
    floor_file.unlink()
    monkeypatch.setattr(cli, "_host_mem_total_bytes", lambda: 256 * gib)
    # Absent file: the contract defaults (64 GiB binds at 256 GiB).
    assert cli._heavy_memory_floor_bytes(256 * gib) == 64 * gib
    assert cli._warming_permit_count(control) == 10
    # An operator-raised floor above the 75% reserve binds: 90% of
    # 256 GiB leaves 25.6 GiB, three measured permits after the cold
    # writer, where the hardcoded defaults still gave ten. An absent
    # key keeps its default.
    floor_file.write_text("heavy_percent_of_total = 90\n")
    assert cli._heavy_memory_floor_bytes(256 * gib) == (256 * gib * 90 + 99) // 100
    assert cli._warming_permit_count(control) == 3
    floor_file.write_text("version = 1\nheavy_min_gib = 240\n")
    assert cli._warming_permit_count(control) == 1
    # A lowered floor does not loosen the host reserve.
    floor_file.write_text("heavy_min_gib = 0\nheavy_percent_of_total = 0\n")
    assert cli._warming_permit_count(control) == 10
    # A valid extreme floor clamps to MemTotal instead of overflowing
    # the float-to-bytes conversion: 1e308 is finite, but either key
    # scaled to bytes is not, and anything at or above MemTotal
    # already means a zero budget.
    for extreme in ("heavy_min_gib = 1e308\n", "heavy_percent_of_total = 1e308\n"):
        floor_file.write_text(extreme)
        assert cli._heavy_memory_floor_bytes(256 * gib) == 256 * gib, extreme
        assert cli._warming_permit_count(control) == 1, extreme

    # An integer too large to convert to float is judged, not an
    # OverflowError out of math.isfinite -- and one past CPython's
    # integer-string limit, which tomllib raises as a plain
    # ValueError, likewise: every key, either sign, fails closed to
    # one permit, never a crash or a refused command.
    for huge in ("9" * 400, "9" * 5000):
        for key in (
            "version",
            "heavy_min_gib",
            "heavy_percent_of_total",
            "light_floor_gib",
            "poll_s",
        ):
            for sign in ("", "-"):
                floor_file.write_text(f"{key} = {sign}{huge}\n")
                assert cli._heavy_memory_floor_bytes(256 * gib) is None, (
                    key,
                    sign,
                    len(huge),
                )
                assert cli._warming_permit_count(control) == 1, (
                    key,
                    sign,
                    len(huge),
                )

    # Present but malformed fails closed to one permit, never the
    # defaults and never a refused command -- every key is judged,
    # including the light floor this caller does not use.
    for text in (
        "heavy_min_gib = [\n",
        "unknown_key = 1\n",
        "version = 2\n",
        "heavy_min_gib = -1\n",
        "heavy_percent_of_total = nan\n",
        "heavy_min_gib = true\n",
        'heavy_min_gib = "64"\n',
        "light_floor_gib = -1\n",
        "poll_s = inf\n",
    ):
        floor_file.write_text(text)
        assert cli._heavy_memory_floor_bytes(256 * gib) is None, text
        assert cli._warming_permit_count(control) == 1, text
    floor_file.unlink()
    floor_file.mkdir()
    assert cli._heavy_memory_floor_bytes(256 * gib) is None
    assert cli._warming_permit_count(control) == 1


def _wait_permit_free(path: Path) -> None:
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline and _flock_held(path):
        time.sleep(0.005)
    assert not _flock_held(path)


def test_warming_helper_failure_and_interruption_cancel_the_wait(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Helper startup is a cold proceeding, not a crash (#2835).

    Thread pressure is what the herd itself makes, so a helper that
    will not start answers ``(None, reason)``; and cancellation in a
    ``finally`` means neither that failure nor an interruption leaves
    a started helper to win and hold a permit afterwards.
    """

    real_event = threading.Event
    for mode in ("startup", "interrupted"):
        control = tmp_path / mode
        control.mkdir()
        monkeypatch.setattr(cli, "_warming_permit_count", lambda _control: 2)
        held = [_hold_permit(control, 0), _hold_permit(control, 1)]
        permits = control / cli._WRITER_WARMING_PERMIT_DIRECTORY
        starts: list[int] = []

        class _Thread(threading.Thread):
            def start(self) -> None:
                starts.append(1)
                if mode == "startup" and len(starts) == 2:
                    raise RuntimeError("can't start new thread")
                super().start()

        class _InterruptingEvent(threading.Event):
            def wait(self, timeout: float | None = None) -> bool:
                raise KeyboardInterrupt

        events: list[int] = []

        def event() -> threading.Event:
            events.append(1)
            # ``decided`` is made first; ``stopped`` stays a real event.
            return _InterruptingEvent() if len(events) == 1 else real_event()

        # cli.threading is this same module object.
        with monkeypatch.context() as patched:
            patched.setattr(threading, "Thread", _Thread)
            if mode == "interrupted":
                patched.setattr(threading, "Event", event)
                with pytest.raises(KeyboardInterrupt):
                    cli._acquire_warming_permit(control, 60.0)
            else:
                fd, failure = cli._acquire_warming_permit(control, 60.0)
                assert fd is None
                assert failure is not None and "helper thread" in failure
        # The started helpers were cancelled under the decision lock:
        # when the kernel grants them the released permits they unlock
        # at once instead of holding them for this process's life.
        for item in held:
            _drop_permit(item)
        _wait_permit_free(permits / "permit-00.lock")
        _wait_permit_free(permits / "permit-01.lock")


def test_warming_interruption_during_helper_startup_keeps_its_descriptor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A helper is recorded before ``start()``, not after it (#2835).

    CPython spawns the OS thread and only then waits for it inside
    ``start()``, so an interruption there leaves a live helper that a
    post-``start()`` record never names -- and the cancellation would
    close its descriptor under it, for its ``flock`` to land on a
    closed or reused number. A ``RuntimeError`` is the one startup
    outcome that proves no thread spawned, so only it unrecords.
    """

    for mode in ("interrupted-start", "failed-start"):
        control = tmp_path / mode
        control.mkdir()
        monkeypatch.setattr(cli, "_warming_permit_count", lambda _control: 2)
        held = [_hold_permit(control, 0), _hold_permit(control, 1)]
        permits = control / cli._WRITER_WARMING_PERMIT_DIRECTORY
        attempts: list[int] = []
        threads: list[threading.Thread] = []
        entered = threading.Event()
        gate = threading.Event()
        real_flock = fcntl.flock

        def flock(fd: int, operation: int) -> None:
            if operation == fcntl.LOCK_EX | fcntl.LOCK_NB:
                attempts.append(fd)
            elif operation == fcntl.LOCK_EX:
                # Hold the spawned helper just short of its kernel
                # wait until the interruption has been judged.
                entered.set()
                gate.wait(60)
            real_flock(fd, operation)

        class _Thread(threading.Thread):
            def start(self) -> None:
                threads.append(self)
                if mode == "failed-start":
                    raise RuntimeError("can't start new thread")
                super().start()
                assert entered.wait(60)
                raise KeyboardInterrupt

        try:
            with monkeypatch.context() as patched:
                patched.setattr(threading, "Thread", _Thread)
                patched.setattr(fcntl, "flock", flock)
                if mode == "interrupted-start":
                    with pytest.raises(KeyboardInterrupt):
                        cli._acquire_warming_permit(control, 60.0)
                else:
                    fd, failure = cli._acquire_warming_permit(control, 60.0)
                    assert fd is None
                    assert failure is not None and "helper thread" in failure
            # Checked before anything else can reuse a number.
            assert len(attempts) == 2
            if mode == "interrupted-start":
                os.fstat(attempts[0])  # the live helper's, still open
                with pytest.raises(OSError):
                    os.fstat(attempts[1])  # never started, closed
            else:
                for attempt in attempts:
                    with pytest.raises(OSError):
                        os.fstat(attempt)
        finally:
            for item in held:
                _drop_permit(item)
            gate.set()
        if mode == "interrupted-start":
            threads[0].join(60)
            assert not threads[0].is_alive()
            _wait_permit_free(permits / "permit-00.lock")


def test_warming_never_waits_inside_a_configuration_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The guard sees config locks, not only registry ones (#2835).

    The project-root and ``config.lock`` flocks never register in the
    registry-lock table, so a follow-up conversion warming under a
    configuration lock would have waited for a permit inside it.
    """

    root = tmp_path / "project"
    control = root / "control"
    control.mkdir(parents=True)
    config = cli.Config(
        root=root,
        config_path=root / "config.json",
        worktrees=root / "worktrees",
        control=control,
        machine="testhost",
        default_remote="origin",
        default_landed_ref="main",
        heartbeat_ttl_seconds=60,
        liveness_command=root / "liveness",
    )
    attempts: list[Path] = []

    def acquire(
        where: Path, _wait: float | None
    ) -> tuple[int | None, str | None]:
        attempts.append(where)
        return None, "no permit in this test"

    monkeypatch.setattr(cli, "_acquire_warming_permit", acquire)
    with cli._locked_config(config.config_path, 0.0, control=control):
        assert cli._holds_config_lock()
        assert not cli._holds_registry_lock(control)
        assert cli._prewarm_writer_registry(config, require_repository=False) is None
        assert attempts == []
    assert not cli._holds_config_lock()
    # Outside the section the same call tries for a permit again.
    assert cli._prewarm_writer_registry(config, require_repository=False) is None
    assert attempts == [control]
