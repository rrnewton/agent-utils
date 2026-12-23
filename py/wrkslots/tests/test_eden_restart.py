"""Per-slot Eden daemon restart checks (#1977, #2758).

Fake ``eden`` and fake user-manager runners only: no real daemon, no
real systemctl, no mounts, no signals. The fake eden answers ``info``
from scenario modes; ``config-only`` models the 12-03 defect (config
on disk answers, daemon dead), so health must come from the daemon
socket plus the host-namespace mount read, never from ``info`` alone.
"""

from __future__ import annotations

import dataclasses
import json
import os
from collections.abc import Sequence
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import eden

REV = "a" * 40
DIGEST = "b" * 64

_FAKE_EDEN = """#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path
log = Path(os.environ["FAKE_EDEN_LOG"])
log.parent.mkdir(parents=True, exist_ok=True)
with log.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(sys.argv[1:]) + "\\n")
scenario = json.loads(Path(os.environ["FAKE_EDEN_SCENARIO"]).read_text())
started_path = Path(os.environ["FAKE_EDEN_STARTED"])
started = set(json.loads(started_path.read_text())) if started_path.exists() else set()
argv = sys.argv[1:]
config_dir = argv[argv.index("--config-dir") + 1]
verb = argv[argv.index("--config-dir") + 2]
mode = scenario.get(config_dir, "healthy")
live = mode in ("healthy", "garbage", "hang", "mount-dead") or config_dir in started
if verb == "socket":
    if mode == "socket-fails":
        print("socket exploded", file=sys.stderr)
        raise SystemExit(2)
    if mode == "socket-outside":
        print("/elsewhere/socket")
        raise SystemExit(0)
    print(config_dir + "/socket")
    raise SystemExit(0)
if verb == "list":
    mount = str(Path(config_dir).parent / "checkout")
    print(mount if live else mount + " (not mounted)")
    raise SystemExit(0)
if verb == "info":
    mount = argv[argv.index("info") + 1]
    if mode == "hang":
        time.sleep(30)
        print("daemon is not running", file=sys.stderr)
        raise SystemExit(1)
    if mode == "garbage" and config_dir not in started:
        print("not json")
        raise SystemExit(0)
    if live or mode == "config-only":
        print(json.dumps({
            "mount": mount,
            "state_dir": config_dir + "/client",
            "backing_repo": "/backing/repo",
            "checked_out_revision": "a" * 40,
        }))
        raise SystemExit(0)
    print("daemon is not running", file=sys.stderr)
    raise SystemExit(1)
print(f"unexpected verb {verb}", file=sys.stderr)
raise SystemExit(2)
"""


def _project(
    tmp_path: Path, name: str = "project", extra_config: str = "", layout: str = "flat"
) -> Path:
    root = tmp_path / name
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        f"layout: {layout}\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {tmp_path}/eden-mounts\n"
        + extra_config
    )
    return root


def _record_for(
    root: Path,
    slot: str,
    checkouts: tuple[wrkslots_cli.Checkout, ...],
) -> wrkslots_cli.ActiveRecord:
    return wrkslots_cli.ActiveRecord(
        slot=slot,
        agent=f"agent-{slot}",
        task="task-1",
        purpose="testing",
        slot_type="agent",
        machine="node-a",
        generation=1,
        created_at="2026-11-20T00:00:00Z",
        heartbeat_at="2026-11-20T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=wrkslots_cli._read_process_identity(os.getpid()),
        coordinator_recovery_note=None,
        handoff=None,
        checkouts=checkouts,
    )


def _record(root: Path, slot: str) -> wrkslots_cli.ActiveRecord:
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, slot, "agent")
    (slot_path / ".eden-state").mkdir(parents=True)
    (slot_path / "checkout").mkdir(parents=True)
    return _record_for(
        root,
        slot,
        (
            wrkslots_cli.Checkout(
                name="main",
                path=(slot_path / "checkout").relative_to(config.root).as_posix(),
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )


def _git_record(root: Path, slot: str) -> wrkslots_cli.ActiveRecord:
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, slot, "agent")
    slot_path.mkdir(parents=True, exist_ok=True)
    (root.parent / "repo").mkdir(exist_ok=True)
    return _record_for(
        root,
        slot,
        (
            wrkslots_cli.Checkout(
                name="main",
                path=slot_path.relative_to(config.root).as_posix(),
                repository="../repo",
                branch="main",
                start_point=REV,
                remote="origin",
                remote_url_sha256=DIGEST,
                landed_ref="refs/remotes/origin/main",
                head=REV,
                containing_remote_refs=(),
                vcs="git",
            ),
        ),
    )


def _write_row(root: Path, record: wrkslots_cli.ActiveRecord) -> None:
    config = wrkslots_cli._load_config(str(root), "node-a")
    wrkslots_cli._ensure_state_shard(config)
    state = wrkslots_cli._load_active(config)
    wrkslots_cli._write_active_state(
        config,
        wrkslots_cli._append_record(state, record),
        action="slot-created",
        slot=record.slot,
        evidence={
            "slot_type": record.slot_type,
            "coordinator_authorized": True,
            "coordinator": wrkslots_cli._identity_to_obj(record.coordinator_lease),
        },
    )


def _config_dir(root: Path, slot: str) -> str:
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, slot, "agent")
    return str(slot_path / ".eden-state")


def _mount_of(root: Path, slot: str) -> str:
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, slot, "agent")
    return str(slot_path / "checkout")


class _FakeManager:
    """Fake user manager: records argv, never touches real systemctl."""

    def __init__(
        self,
        scenario: dict[str, str],
        started_path: Path,
        *,
        mounts: dict[str, str] | None = None,
        units: dict[str, tuple[str, str]] | None = None,
        bus_down: bool = False,
        show_timeout: bool = False,
        probe_bus_down: bool = False,
    ) -> None:
        self.scenario = scenario
        self.started_path = started_path
        self.mounts = mounts or {}
        self.units = units or {}
        self.bus_down = bus_down
        self.show_timeout = show_timeout
        self.probe_bus_down = probe_bus_down
        self.log: list[list[str]] = []

    def _started(self) -> set[str]:
        if self.started_path.exists():
            return set(json.loads(self.started_path.read_text()))
        return set()

    def _mark_started(self, config_dir: str) -> None:
        started = self._started()
        started.add(config_dir)
        self.started_path.write_text(json.dumps(sorted(started)))

    def __call__(
        self, argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        args = list(argv)
        self.log.append(args)
        if args[:2] == ["systemctl", "--user"]:
            verb, unit = args[2], args[-1]
            if self.bus_down:
                return (1, "", "Failed to connect to bus: No medium found")
            if verb == "show":
                if self.show_timeout:
                    import subprocess as _sp

                    raise _sp.TimeoutExpired(args, timeout or 0)
                active, load = self.units.get(unit, ("inactive", "loaded"))
                return (0, f"ActiveState={active}\nLoadState={load}\n", "")
            if verb == "start":
                config_dir = next(
                    (c for c, u in ((c, eden.unit_name(c)) for c in self.scenario) if u == unit),
                    None,
                )
                if config_dir is None:
                    return (1, "", f"Unit {unit} not found")
                mode = self.scenario.get(config_dir, "healthy")
                if mode == "start-fails":
                    return (1, "", "start boom")
                self._mark_started(config_dir)
                if mode == "rival":
                    return (1, "", "start boom (another starter won)")
                return (0, "", "")
        if args[0] == "systemd-run":
            if self.probe_bus_down:
                return (1, "", "Failed to connect to bus: No medium found")
            mount = args[args.index("-R") + 1]
            config_dir = self.mounts.get(mount, "")
            mode = self.scenario.get(config_dir, "healthy")
            live = (
                mode in ("healthy", "garbage", "hang")
                or config_dir in self._started()
            )
            if live and mode != "mount-dead":
                return (0, mount + "\n", "")
            return (1, "", "sl root: transport endpoint is not connected")
        return (2, "", f"unexpected manager argv {args!r}")


def _install_fakes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    modes: dict[str, str],
    roots: list[Path],
    *,
    units: dict[str, tuple[str, str]] | None = None,
    bus_down: bool = False,
    show_timeout: bool = False,
    probe_bus_down: bool = False,
) -> tuple[Path, _FakeManager]:
    bin_dir = tmp_path / "fake-bin"
    bin_dir.mkdir(exist_ok=True)
    binary = bin_dir / "eden"
    binary.write_text(_FAKE_EDEN)
    binary.chmod(0o755)
    scenario = tmp_path / "fake-eden-scenario.json"
    scenario.write_text(json.dumps(modes))
    log = tmp_path / "fake-eden-log.jsonl"
    started_path = tmp_path / "fake-eden-started.json"
    monkeypatch.setenv("FAKE_EDEN_LOG", str(log))
    monkeypatch.setenv("FAKE_EDEN_SCENARIO", str(scenario))
    monkeypatch.setenv("FAKE_EDEN_STARTED", str(started_path))
    monkeypatch.setenv("PATH", f"{bin_dir}:{os.environ['PATH']}")
    mounts: dict[str, str] = {}
    for root in roots:
        config = wrkslots_cli._load_config(str(root), "node-a")
        for state_dir in sorted(config.worktrees.glob("*/.eden-state")):
            slot_path = state_dir.parent
            mounts[str(slot_path / "checkout")] = str(state_dir)
    manager = _FakeManager(
        modes,
        started_path,
        mounts=mounts,
        units=units,
        bus_down=bus_down,
        show_timeout=show_timeout,
        probe_bus_down=probe_bus_down,
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_manager_runner", manager)

    def fake_connect(path: str, timeout: float = 5.0) -> bool:
        config_dir = path[: -len("/socket")] if path.endswith("/socket") else path
        started = (
            set(json.loads(started_path.read_text())) if started_path.exists() else set()
        )
        return (
            modes.get(config_dir, "healthy")
            in ("healthy", "garbage", "hang", "mount-dead")
            or config_dir in started
        )

    monkeypatch.setattr(wrkslots_cli, "_eden_socket_connect", fake_connect)
    return log, manager


def _calls(log: Path) -> list[list[str]]:
    if not log.exists():
        return []
    return [json.loads(line) for line in log.read_text().splitlines() if line.strip()]


def _eden_verbs(log: Path, config_dir: str) -> list[str]:
    return [
        argv[argv.index("--config-dir") + 2]
        for argv in _calls(log)
        if argv[argv.index("--config-dir") + 1] == config_dir
    ]


def _manager_starts(manager: _FakeManager) -> list[list[str]]:
    return [
        argv
        for argv in manager.log
        if argv[:3] == ["systemctl", "--user", "start"]
    ]


def _run(root: Path, *extra: str) -> int:
    return wrkslots_cli.main(
        [
            "--project-root",
            str(root),
            "--machine",
            "node-a",
            "eden",
            "restart-slot-daemons",
            "--format",
            "json",
            *extra,
        ]
    )


def test_dead_daemon_restarted_healthy_skipped_and_idempotent(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    _write_row(root, _record(root, "eden-b"))
    dead, healthy = _config_dir(root, "eden-a"), _config_dir(root, "eden-b")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {dead: "dead", healthy: "healthy"}, [root]
    )

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "restarted", "eden-b": "already-healthy"}
    assert report["refused"] == 0
    assert len(_manager_starts(manager)) == 1
    assert _eden_verbs(log, healthy).count("start") == 0

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "already-healthy", "eden-b": "already-healthy"}
    assert len(_manager_starts(manager)) == 1, "two runs start each daemon at most once"


def test_config_only_daemon_is_unhealthy_regression_2758(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # The 12-03 defect: `eden info` answers from the on-disk config
    # while the daemon is stopped. The probe must still read unhealthy.
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    config_only = _config_dir(root, "eden-a")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {config_only: "config-only"}, [root]
    )

    assert _run(root, "--dry-run") == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "would-restart"}, "config-only must never read healthy"
    assert manager.log == [], "a dry run never touches the user manager"

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "restarted"}
    assert len(_manager_starts(manager)) == 1
    assert "start" not in _eden_verbs(log, config_only), (
        "the daemon is started through the user manager, never by a direct eden start"
    )


def test_start_argv_has_no_scope_and_no_daemon_reload(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    log, manager = _install_fakes(tmp_path, monkeypatch, {dead: "dead"}, [root])

    assert _run(root) == 0
    json.loads(capsys.readouterr().out)
    flat = [arg for argv in manager.log for arg in argv]
    flat += [arg for argv in _calls(log) for arg in argv]
    assert "--scope" not in flat, "a scope inherits the caller's mount namespace (#2758)"
    assert "daemon-reload" not in flat
    starts = _manager_starts(manager)
    assert len(starts) == 1
    assert starts[0][-1] == eden.unit_name(dead)


def test_slot_limiting_and_unknown_slot_refusal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    _write_row(root, _record(root, "eden-b"))
    first, second = _config_dir(root, "eden-a"), _config_dir(root, "eden-b")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {first: "dead", second: "dead"}, [root]
    )

    assert _run(root, "--slot", "eden-a") == 0
    report = json.loads(capsys.readouterr().out)
    assert [row["slot"] for row in report["eden_daemons"]] == ["eden-a"]
    assert len(_manager_starts(manager)) == 1
    assert all(
        argv[argv.index("--config-dir") + 1] != second for argv in _calls(log)
    ), "an unlisted slot is never queried"

    log.write_text("")
    manager.log.clear()
    assert _run(root, "--slot", "eden-b", "--slot", "ghost-slot") == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-b": "restarted", "ghost-slot": "refused"}
    assert report["refused"] == 1
    ghost = next(row for row in report["eden_daemons"] if row["slot"] == "ghost-slot")
    assert "not in this project's active records" in ghost["reason"]

    log.write_text("")
    assert _run(root, "--slot", "bad name") == 3
    captured = capsys.readouterr()
    assert "invalid slot" in captured.err
    assert captured.out == ""
    assert _calls(log) == [], "a malformed slot refuses before any daemon query"


def test_unqueryable_and_start_failure_refuse_one_slot_and_others_proceed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    for slot in ("eden-bad", "eden-dead", "eden-fails"):
        _write_row(root, _record(root, slot))
    bad, dead, fails = (
        _config_dir(root, "eden-bad"),
        _config_dir(root, "eden-dead"),
        _config_dir(root, "eden-fails"),
    )
    log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {bad: "garbage", dead: "dead", fails: "start-fails"},
        [root],
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-dead"]["status"] == "restarted"
    assert rows["eden-bad"]["status"] == "refused"
    assert "cannot query" in rows["eden-bad"]["reason"]
    assert rows["eden-fails"]["status"] == "refused"
    assert "start" in rows["eden-fails"]["reason"]
    assert report["refused"] == 2
    assert all(
        argv[-1] != eden.unit_name(bad) for argv in _manager_starts(manager)
    ), "an unqueryable daemon is never started blindly"


def test_second_project_state_is_never_queried(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path, "project-a")
    other_root = _project(tmp_path, "project-b")
    _write_row(root, _record(root, "eden-a"))
    _write_row(other_root, _record(other_root, "eden-other"))
    own, other = _config_dir(root, "eden-a"), _config_dir(other_root, "eden-other")
    log, _manager = _install_fakes(
        tmp_path, monkeypatch, {own: "healthy", other: "dead"}, [root, other_root]
    )

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    assert [row["slot"] for row in report["eden_daemons"]] == ["eden-a"]
    assert all(
        argv[argv.index("--config-dir") + 1] != other for argv in _calls(log)
    ), "another project's .eden-state is never queried or started"


def test_dry_run_reports_would_restart_and_starts_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    _write_row(root, _record(root, "eden-b"))
    dead, healthy = _config_dir(root, "eden-a"), _config_dir(root, "eden-b")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {dead: "dead", healthy: "healthy"}, [root]
    )

    assert _run(root, "--dry-run") == 0
    report = json.loads(capsys.readouterr().out)
    assert report["dry_run"] is True
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "would-restart", "eden-b": "already-healthy"}
    assert report["refused"] == 0
    assert manager.log == [], "a dry run must not invoke the user manager at all"
    assert "start" not in _eden_verbs(log, dead)

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "restarted", "eden-b": "already-healthy"}
    assert len(_manager_starts(manager)) == 1


def test_named_git_slot_is_skipped_without_an_eden_query(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _git_record(root, "git-a"))
    _write_row(root, _record(root, "eden-a"))
    eden_dir = _config_dir(root, "eden-a")
    log, _manager = _install_fakes(tmp_path, monkeypatch, {eden_dir: "dead"}, [root])

    assert _run(root, "--slot", "git-a", "--slot", "eden-a") == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["git-a"]["status"] == "skipped"
    assert rows["eden-a"]["status"] == "restarted"
    assert report["refused"] == 0, "a skipped git slot is not a refusal"
    queried = {argv[argv.index("--config-dir") + 1] for argv in _calls(log)}
    assert queried == {eden_dir}, "the git slot is classified, never queried"


def test_symlinked_eden_state_refuses_and_starts_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    _write_row(root, _record(root, "eden-b"))
    linked, healthy = _config_dir(root, "eden-a"), _config_dir(root, "eden-b")
    outside = tmp_path / "another-tree-state"
    outside.mkdir()
    Path(linked).rmdir()
    Path(linked).symlink_to(outside, target_is_directory=True)
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {linked: "dead", healthy: "dead"}, [root]
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "another tree" in rows["eden-a"]["reason"]
    assert rows["eden-b"]["status"] == "restarted"
    assert all(
        argv[argv.index("--config-dir") + 1] != linked for argv in _calls(log)
    ), "a state dir escaping its slot is never queried or started"
    assert all(argv[-1] != eden.unit_name(linked) for argv in _manager_starts(manager))


def test_absolute_mount_slot_escaping_the_slot_root_refuses(tmp_path: Path) -> None:
    slot_root = tmp_path / "slots"
    slot_root.mkdir()
    outside_slot = tmp_path / "outside-slot"
    (outside_slot / ".eden-state").mkdir(parents=True)
    slot_path = slot_root / "eden-abs"
    slot_path.symlink_to(outside_slot, target_is_directory=True)

    problem = eden.eden_state_containment_problem(
        str(slot_path / ".eden-state"), str(slot_path), str(slot_root)
    )
    assert problem is not None
    assert "slot root" in problem

    inside_slot = slot_root / "eden-in"
    (inside_slot / ".eden-state").mkdir(parents=True)
    assert (
        eden.eden_state_containment_problem(
            str(inside_slot / ".eden-state"), str(inside_slot), str(slot_root)
        )
        is None
    )


@pytest.mark.ordinary_environment(reason="daemon restart checks host-visible process IDs (#2065)")
def test_hung_daemon_times_out_and_the_other_slot_still_restarts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-hang"))
    _write_row(root, _record(root, "eden-b"))
    hung, dead = _config_dir(root, "eden-hang"), _config_dir(root, "eden-b")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {hung: "hang", dead: "dead"}, [root]
    )
    monkeypatch.setattr(eden, "INFO_TIMEOUT_SECONDS", 10.0)
    monkeypatch.setattr(eden, "START_TIMEOUT_SECONDS", 10.0)
    # The hang is a runner seam raising TimeoutExpired, never a real
    # sleep: no wall-clock budget is being tested (rule 346), and the
    # healthy slot's real subprocess calls keep a generous cap.
    real_runner = wrkslots_cli._eden_runner

    def hang_runner(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        args = list(argv)
        if (
            hung in args
            and args[args.index("--config-dir") + 2] == "info"
        ):
            import subprocess as _sp

            raise _sp.TimeoutExpired(args, timeout or 0)
        return real_runner(argv, timeout=timeout)

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", hang_runner)

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-hang"]["status"] == "refused"
    assert "timed out" in rows["eden-hang"]["reason"]
    assert rows["eden-b"]["status"] == "restarted"
    assert all(argv[-1] != eden.unit_name(hung) for argv in _manager_starts(manager)), (
        "a timed-out query is never started blindly"
    )


def test_failed_start_requeries_before_refusing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-race"))
    raced = _config_dir(root, "eden-race")
    _install_fakes(tmp_path, monkeypatch, {raced: "rival"}, [root])

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-race": "started-elsewhere"}
    assert report["refused"] == 0


def test_daemon_served_by_hand_unit_refuses_naming_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(
        tmp_path,
        extra_config='eden_hand_unit_patterns: ["hand-eden-{slot}.service"]\n',
    )
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {dead: "dead"},
        [root],
        units={"hand-eden-eden-a.service": ("active", "loaded")},
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "hand-eden-eden-a.service" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == [], "never start a second daemon for one state dir"


@pytest.mark.parametrize(
    "state", ["activating", "reloading", "deactivating", "active", ""]
)
def test_non_idle_hand_unit_states_refuse_naming_the_unit(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    state: str,
) -> None:
    root = _project(
        tmp_path,
        extra_config='eden_hand_unit_patterns: ["hand-eden-{slot}.service"]\n',
    )
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {dead: "dead"},
        [root],
        units={"hand-eden-eden-a.service": (state, "loaded")},
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "hand-eden-eden-a.service" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_active_template_unit_with_dead_daemon_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {dead: "dead"},
        [root],
        units={eden.unit_name(dead): ("active", "loaded")},
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "active" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_missing_template_unit_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {dead: "dead"},
        [root],
        units={eden.unit_name(dead): ("inactive", "not-found")},
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "not installed" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_socket_outside_config_and_socket_failure_are_unqueryable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    for mode in ("socket-outside", "socket-fails"):
        root = _project(tmp_path, name=f"project-{mode}")
        _write_row(root, _record(root, "eden-a"))
        config_dir = _config_dir(root, "eden-a")
        _log, manager = _install_fakes(
            tmp_path, monkeypatch, {config_dir: mode}, [root]
        )

        assert _run(root) == 3
        report = json.loads(capsys.readouterr().out)
        rows = {row["slot"]: row for row in report["eden_daemons"]}
        assert rows["eden-a"]["status"] == "refused", mode
        assert "cannot query" in rows["eden-a"]["reason"], mode
        assert _manager_starts(manager) == [], mode


def test_show_timeout_reads_as_manager_unreachable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path, monkeypatch, {dead: "dead"}, [root], show_timeout=True
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "user manager" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_probe_slice_comes_from_configuration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(
        tmp_path, extra_config="eden_probe_slice: probe-test.slice\n"
    )
    _write_row(root, _record(root, "eden-a"))
    healthy = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path, monkeypatch, {healthy: "healthy"}, [root]
    )

    assert _run(root) == 0
    json.loads(capsys.readouterr().out)
    probes = [argv for argv in manager.log if argv[0] == "systemd-run"]
    assert probes and "--slice=probe-test.slice" in probes[0]


def test_manager_unreachable_refuses_and_starts_nothing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path, monkeypatch, {dead: "dead"}, [root], bus_down=True
    )

    assert _run(root, "--dry-run") == 0
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row["status"] for row in report["eden_daemons"]}
    assert rows == {"eden-a": "would-restart"}
    assert manager.log == []

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "user manager" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == [], "no direct-start fallback when the bus is down"


def test_live_daemon_with_dead_mount_refuses_without_restart(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    split = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(tmp_path, monkeypatch, {split: "mount-dead"}, [root])

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "mount" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == [], "restarting a live daemon is out of scope (#2758 Q4)"


def test_runner_without_a_timeout_is_refused_before_anything_runs() -> None:
    calls: list[list[str]] = []

    def argv_only(argv: Sequence[str]) -> tuple[int, str, str]:
        calls.append(list(argv))
        return (1, "", "daemon is not running")

    with pytest.raises(eden.EdenError, match="does not accept a timeout"):
        eden.restart_slot_daemon(argv_only, "/state", "/mount")
    assert calls == [], "an uncappable runner is never invoked at all"

    with pytest.raises(eden.EdenError, match="does not accept a timeout"):
        eden._run_with_timeout(argv_only, ["eden", "info", "/mount"], 15.0)
    assert calls == []


def test_socket_connect_errno_split(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import socket as _socket

    # Short relative names under tmp_path: an absolute path through a
    # long scratch TMPDIR can pass the 107-byte AF_UNIX limit and
    # turn ENOENT into an unqueryable error instead of dead.
    monkeypatch.chdir(tmp_path)
    assert eden.socket_connect("nope/s") is False, "ENOENT proves dead"

    server = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
    server.bind("live")
    server.listen(1)
    try:
        assert eden.socket_connect("live") is True
    finally:
        server.close()

    stale = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
    stale.bind("stale")
    stale.close()
    assert eden.socket_connect("stale") is False, "ECONNREFUSED proves dead"

    with pytest.raises(eden.UnqueryableEdenError):
        eden.socket_connect("x" * 200)


def test_bus_down_during_mount_probe_refuses_as_unreachable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    healthy = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {healthy: "healthy"},
        [root],
        probe_bus_down=True,
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "user manager unreachable" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_unparsable_template_load_state_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(
        tmp_path,
        monkeypatch,
        {dead: "dead"},
        [root],
        units={eden.unit_name(dead): ("inactive", "")},
    )

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "LoadState" in rows["eden-a"]["reason"]
    assert _manager_starts(manager) == []


def test_bad_hand_patterns_and_slice_refuse_at_load(tmp_path: Path) -> None:
    cases = (
        (
            'eden_hand_unit_patterns: ["a-{slot}-{slot}.service"]\n',
            "eden_hand_unit_patterns entries",
        ),
        (
            'eden_hand_unit_patterns: ["bad name-{slot}.service"]\n',
            "eden_hand_unit_patterns entries",
        ),
        (
            'eden_hand_unit_patterns: ["a-{slot}.service", "b-{slot}.service", '
            '"c-{slot}.service", "d-{slot}.service", "e-{slot}.service"]\n',
            "allows at most 4 patterns",
        ),
        ("eden_probe_slice: not-a-slice\n", "eden_probe_slice must be a slice"),
    )
    for index, (bad, pattern) in enumerate(cases):
        root = _project(tmp_path, name=f"p-{index}", extra_config=bad)
        with pytest.raises(Exception, match=pattern):
            wrkslots_cli._load_config(str(root), "node-a")

    four = _project(
        tmp_path,
        name="p-four",
        extra_config=(
            'eden_hand_unit_patterns: ["a-{slot}.service", "b-{slot}.service", '
            '"c-{slot}.service", "d-{slot}.service"]\n'
        ),
    )
    config = wrkslots_cli._load_config(str(four), "node-a")
    assert len(config.eden_hand_unit_patterns) == 4, "exactly four patterns load"


def test_deadline_clips_every_call_timeout(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Every subprocess and socket timeout must be clipped to the
    # budget left (#2758), judged against a fake clock so no
    # wall-clock budget is being tested (rule 346): with the clip
    # removed these record the base caps instead of exactly 2 s.
    import types as _types

    clock = {"now": 1000.0}
    monkeypatch.setattr(
        eden, "time", _types.SimpleNamespace(monotonic=lambda: clock["now"])
    )
    seen: list[float] = []
    argvs: list[list[str]] = []

    def runner(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        assert timeout is not None
        seen.append(timeout)
        args = list(argv)
        argvs.append(args)
        if args[0] == "eden":
            verb = args[args.index("--config-dir") + 2]
            if verb == "socket":
                return (0, "/state/socket\n", "")
            return (
                0,
                json.dumps(
                    {
                        "mount": "/mount",
                        "state_dir": "/state/client",
                        "backing_repo": "/backing/repo",
                        "checked_out_revision": REV,
                    }
                ),
                "",
            )
        if args[0] == "systemd-run":
            return (0, "/mount\n", "")
        return (2, "", f"unexpected argv {args!r}")

    def connect(path: str, timeout: float) -> bool:
        seen.append(timeout)
        return True

    status = eden.restart_slot_daemon(
        runner,
        "/state",
        "/mount",
        manager_runner=runner,
        connect=connect,
        deadline=1002.0,
    )
    assert status == "already-healthy"
    assert seen == [2.0, 2.0, 2.0, 2.0], f"unclipped timeout reached a call: {seen}"
    probe = next(argv for argv in argvs if argv[0] == "systemd-run")
    assert "--property=RuntimeMaxSec=2s" in probe, probe


def test_start_refused_when_budget_cannot_verify(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A start issued with too little budget left to verify it would
    # run on in the manager while the row reported a refusal
    # (#2758): refuse before the start instead.
    import types as _types

    clock = {"now": 1000.0}
    monkeypatch.setattr(
        eden, "time", _types.SimpleNamespace(monotonic=lambda: clock["now"])
    )
    seen: list[float] = []
    started: list[list[str]] = []

    def runner(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        assert timeout is not None
        seen.append(timeout)
        args = list(argv)
        if args[0] == "eden":
            verb = args[args.index("--config-dir") + 2]
            if verb == "socket":
                clock["now"] += 175.0
                return (0, "/state/socket\n", "")
            return (1, "", "daemon is not running")
        if args[:3] == ["systemctl", "--user", "show"]:
            return (0, "ActiveState=inactive\nLoadState=loaded\n", "")
        if args[:3] == ["systemctl", "--user", "start"]:
            started.append(args)
            return (0, "", "")
        return (2, "", f"unexpected argv {args!r}")

    def connect(path: str, timeout: float) -> bool:
        seen.append(timeout)
        return False

    with pytest.raises(eden.EdenError, match="not enough per-slot budget"):
        eden.restart_slot_daemon(
            runner,
            "/state",
            "/mount",
            manager_runner=runner,
            connect=connect,
            deadline=1180.0,
        )
    assert seen == [15.0, 5.0, 5.0, 5.0], seen
    assert started == [], "no start is issued that the budget cannot verify"


def test_deadline_exhausted_refuses_before_any_call() -> None:
    import time as _time

    calls: list[list[str]] = []

    def runner(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        calls.append(list(argv))
        return (0, "", "")

    with pytest.raises(eden.EdenError, match="budget exhausted"):
        eden.restart_slot_daemon(
            runner,
            "/state",
            "/mount",
            manager_runner=runner,
            connect=lambda path, timeout: False,
            deadline=_time.monotonic() - 1.0,
        )
    assert calls == [], "an exhausted budget runs no subprocess at all"


def test_slot_budget_exhausted_refuses_the_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path)
    _write_row(root, _record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    log, manager = _install_fakes(tmp_path, monkeypatch, {dead: "dead"}, [root])
    monkeypatch.setattr(wrkslots_cli, "_EDEN_SLOT_BUDGET_SECONDS", -1.0)

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "budget exhausted" in rows["eden-a"]["reason"]
    assert _calls(log) == [], "no Eden call runs past the slot budget"
    assert manager.log == []


def test_cli_deadline_bounds_a_two_checkout_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # The verb must pass its per-slot deadline into the restart
    # path (#2758): removing deadline=slot_deadline makes the caps
    # below record their base values (the host probe records 20,
    # not the clipped 10) and lets the second checkout probe to
    # already-healthy. The clock lands exactly on the deadline
    # after checkout 1, so the CLI pre-check passes and the
    # in-function clip is what refuses checkout 2. A fake clock
    # (advanced by the runners) keeps this off the wall clock.
    # Nested layout: a flat record may hold only one checkout, and
    # the registry loader refuses a flat two-checkout row.
    root = _project(tmp_path, layout="nested")
    config = wrkslots_cli._load_config(str(root), "node-a")
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    (slot_path / ".eden-state").mkdir(parents=True)
    checkouts = []
    for name in ("checkout", "checkout2"):
        (slot_path / name).mkdir()
        checkouts.append(
            wrkslots_cli.Checkout(
                name=name,
                path=(slot_path / name).relative_to(config.root).as_posix(),
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            )
        )
    _write_row(root, _record_for(root, "eden-a", tuple(checkouts)))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(tmp_path, monkeypatch, {dead: "dead"}, [root])

    clock = {"now": 1000.0}
    monkeypatch.setattr(wrkslots_cli, "_wall_now", lambda: clock["now"])
    import types as _types

    monkeypatch.setattr(
        eden, "time", _types.SimpleNamespace(monotonic=lambda: clock["now"])
    )
    caps: list[tuple[float, float]] = []
    eden_advances = iter([20.0, 20.0, 45.0, 20.0])
    manager_advances = iter([20.0, 45.0, 10.0])
    real_eden_runner = wrkslots_cli._eden_runner

    def eden_wrap(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        assert timeout is not None
        caps.append((timeout, 1180.0 - clock["now"]))
        result = real_eden_runner(argv, timeout=timeout)
        clock["now"] += next(eden_advances, 0.0)
        return result

    def manager_wrap(
        argv: Sequence[str], timeout: float | None = None
    ) -> tuple[int, str, str]:
        assert timeout is not None
        caps.append((timeout, 1180.0 - clock["now"]))
        result = manager(argv, timeout=timeout)
        clock["now"] += next(manager_advances, 0.0)
        return result

    monkeypatch.setattr(wrkslots_cli, "_eden_runner", eden_wrap)
    monkeypatch.setattr(wrkslots_cli, "_eden_manager_runner", manager_wrap)

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["checkout"]: row for row in report["eden_daemons"]}
    assert rows["checkout"]["status"] == "restarted", report
    assert rows["checkout2"]["status"] == "refused", report
    assert "budget exhausted for" in rows["checkout2"]["reason"], report
    assert [cap for cap, _left in caps] == [15.0, 15.0, 10.0, 60.0, 15.0, 15.0, 10.0], caps
    assert all(cap <= left for cap, left in caps), caps


def test_runner_timeout_shapes_receive_the_cap() -> None:
    seen: list[float | None] = []

    def with_timeout(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        seen.append(timeout)
        return (0, "ok", "")

    def with_kwargs(argv: Sequence[str], **kwargs: float) -> tuple[int, str, str]:
        seen.append(kwargs["timeout"])
        return (0, "ok", "")

    assert eden._run_with_timeout(with_timeout, ["eden", "info", "/m"], 15.0) == (0, "ok", "")
    assert eden._run_with_timeout(with_kwargs, ["eden", "info", "/m"], 60.0) == (0, "ok", "")
    assert seen == [15.0, 60.0]



def test_in_image_discovery_mismatch_refuses_restart(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """G3 (#2975): a mismatch is named and the daemon is never started."""

    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        "worktrees_image:\n"
        "  path: worktrees.img\n"
        "  size_bytes: 2147483648\n"
        "eden_in_image_mounts: true\n"
    )
    config = wrkslots_cli._load_config(str(root), "node-a")
    mount = wrkslots_cli._eden_mount_path(config, "eden-a", "agent")
    mount.mkdir(parents=True)
    slot_path = wrkslots_cli._slot_directory(config, "eden-a", "agent")
    (slot_path / ".eden-state").mkdir(parents=True)
    record = _record_for(
        root,
        "eden-a",
        (
            wrkslots_cli.Checkout(
                name="main",
                path=str(mount),
                repository="/backing/repo",
                branch=eden.EDEN_BRANCH,
                start_point=REV,
                remote=eden.EDEN_REMOTE,
                remote_url_sha256=DIGEST,
                landed_ref=eden.EDEN_LANDED_REF,
                head=REV,
                containing_remote_refs=(),
                vcs="eden",
            ),
        ),
    )
    _write_row(root, record)

    manager_calls: list[list[str]] = []

    def manager(argv: Sequence[str], timeout: float | None = None) -> tuple[int, str, str]:
        manager_calls.append(list(argv))
        assert argv[0] == "systemd-run", argv
        inner = list(argv[argv.index("--") + 1 :])
        assert inner[:1] == ["sl"], inner
        return (0, f"{root}\n", "")

    monkeypatch.setattr(wrkslots_cli, "_eden_manager_runner", manager)

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "discovery mismatch" in rows["eden-a"]["reason"]
    assert not any(
        call[:3] == ["systemctl", "--user", "start"] for call in manager_calls
    )


def _dead_owner_record(root: Path, slot: str) -> wrkslots_cli.ActiveRecord:
    identity = wrkslots_cli._read_process_identity(os.getpid())
    return dataclasses.replace(
        _record(root, slot),
        owner=dataclasses.replace(identity, boot_id="an-earlier-boot"),
    )


def test_the_restart_fence_redecides_the_cap_for_an_excluded_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # A proved-dead checkout stopped counting, so reviving it needs
    # room (#3382). Under the cap it restarts; at the cap that slot
    # alone refuses, dry runs included, while a counted dead daemon
    # beside it still restarts without paying for a census.
    root = _project(tmp_path, extra_config="eden_host_cap: 1\n")
    _write_row(root, _dead_owner_record(root, "eden-a"))
    _write_row(root, _record(root, "eden-b"))
    dead, counted = _config_dir(root, "eden-a"), _config_dir(root, "eden-b")
    log, manager = _install_fakes(
        tmp_path, monkeypatch, {dead: "dead", counted: "dead"}, [root]
    )
    monkeypatch.setattr(wrkslots_cli, "_eden_proc_cmdlines", lambda: [])
    # eden-b has no owner, so it's counted; the cap is full without eden-a.
    assert _run(root, "--dry-run") == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert "host cap isn't counting" in rows["eden-a"]["reason"]
    assert "proved-dead not counted" in rows["eden-a"]["reason"]
    assert rows["eden-b"]["status"] == "would-restart"
    assert _manager_starts(manager) == []

    assert _run(root) == 3
    report = json.loads(capsys.readouterr().out)
    rows = {row["slot"]: row for row in report["eden_daemons"]}
    assert rows["eden-a"]["status"] == "refused"
    assert rows["eden-b"]["status"] == "restarted"
    assert len(_manager_starts(manager)) == 1
    # The counted daemon's restart ran no census of its own: every
    # list belongs to eden-a's fence, which lists both state dirs.
    assert _eden_verbs(log, counted).count("list") == 2


def test_an_excluded_daemon_restarts_under_the_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _project(tmp_path, extra_config="eden_host_cap: 1\n")
    _write_row(root, _dead_owner_record(root, "eden-a"))
    dead = _config_dir(root, "eden-a")
    _log, manager = _install_fakes(tmp_path, monkeypatch, {dead: "dead"}, [root])
    monkeypatch.setattr(wrkslots_cli, "_eden_proc_cmdlines", lambda: [])
    monkeypatch.setattr(
        wrkslots_cli, "_eden_host_mount_table", lambda timeout=None: ()
    )

    assert _run(root) == 0
    report = json.loads(capsys.readouterr().out)
    assert [row["status"] for row in report["eden_daemons"]] == ["restarted"]
    assert len(_manager_starts(manager)) == 1
