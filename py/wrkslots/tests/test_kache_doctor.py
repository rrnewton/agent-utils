"""Kache store identity in the full doctor (#3067, first slice)."""

from __future__ import annotations

import json
import os
import time
from pathlib import Path

import pytest

from wrkslots import cli, kachedoctor

UNIT = "kache-test.service"
DAEMON = ("/bin/kache-engine", "daemon", "run")


def _proc(tmp_path: Path) -> Path:
    root = tmp_path / "proc"
    root.mkdir(exist_ok=True)
    (root / "stat").write_text("btime 1700000000\n", encoding="ascii")
    return root


def _process(
    proc: Path,
    pid: int,
    cmdline: tuple[str, ...],
    env: dict[str, str],
    *,
    cgroup: str = f"/user.slice/{UNIT}",
    fds: tuple[Path, ...] = (),
    start_ticks: int = 100,
) -> None:
    directory = proc / str(pid)
    (directory / "fd").mkdir(parents=True)
    (directory / "cmdline").write_bytes(b"\0".join(item.encode() for item in cmdline) + b"\0")
    (directory / "environ").write_bytes(
        b"\0".join(f"{key}={value}".encode() for key, value in env.items()) + b"\0"
    )
    (directory / "cgroup").write_text(f"0::{cgroup}\n", encoding="utf-8")
    fields = ["S", *(["0"] * 18), str(start_ticks)]
    (directory / "stat").write_text(f"{pid} (kache) {' '.join(fields)}\n", encoding="ascii")
    for index, target in enumerate(fds):
        (directory / "fd" / str(index + 3)).symlink_to(target)


def _store(tmp_path: Path, pid: int | None = 10) -> Path:
    store = tmp_path / "store"
    (store / "run").mkdir(parents=True, exist_ok=True)
    (store / "index.db").write_bytes(b"index")
    if pid is not None:
        (store / "run" / "daemon.state.json").write_text(
            json.dumps({"pid": pid, "phase": "serving"}), encoding="utf-8"
        )
    return store


def _runner(
    state: str = "active", pid: int = 10, control_group: str | None = None
) -> kachedoctor.Runner:
    def run(argv: list[str]) -> tuple[int, str] | None:
        assert argv[0] == "systemctl" and "Environment" not in " ".join(argv)
        group = f"/user.slice/{UNIT}" if control_group is None else control_group
        return 0, f"MainPID={pid}\nActiveState={state}\nControlGroup={group}\n"

    return run


def _inspect(
    tmp_path: Path,
    store: Path | None,
    *,
    runner: kachedoctor.Runner | None = None,
    environ: dict[str, str] | None = None,
    sandbox_env: tuple[tuple[str, str], ...] = (),
    scan_bound_seconds: float = 30.0,
    deadline: float | None = None,
) -> tuple[dict[str, object], list[tuple[str, str]]]:
    return kachedoctor.inspect(
        store, UNIT, sandbox_env,
        environ={"XDG_CACHE_HOME": str(tmp_path / "cache"), **(environ or {})},
        proc_root=tmp_path / "proc", runner=runner or _runner(),
        uid=os.getuid(), own_pid=999, scan_bound_seconds=scan_bound_seconds,
        deadline=deadline,
    )


def _daemon_env(store: Path) -> dict[str, str]:
    return {
        "KACHE_CACHE_DIR": str(store),
        "KACHE_CONFIG": str(store / "kache.toml"),
        "KACHE_RUNTIME_DIR": str(store / "run"),
        "SECRET_TOKEN": "must-not-appear",
    }


def test_healthy_fd_and_env(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    alias = tmp_path / "alias"
    alias.symlink_to(store, target_is_directory=True)
    _process(proc, 10, DAEMON, _daemon_env(store),
             cgroup=f"/user.slice/{UNIT}", fds=(alias / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert findings == []
    assert section["identity"] == "fd+env" and section["pid"] == 10
    assert section["daemons"] == 1 and section["bare_wrappers"] == 0
    assert "must-not-appear" not in repr(section)
    assert kachedoctor.format_section(section).startswith(f"kache: store={store} ")


def test_no_index_fd_is_env_basis_not_a_mismatch(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store))
    section, findings = _inspect(tmp_path, store)
    assert (section["identity"], section["fd"], findings) == ("env", "unverifiable", [])


def test_env_elsewhere_and_fd_elsewhere_are_proven(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    other = tmp_path / "other"
    other.mkdir()
    (other / "index.db").write_bytes(b"other")
    _process(proc, 10, DAEMON, {"KACHE_CACHE_DIR": str(other)},
             fds=(other / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == "mismatch"
    assert [kind for kind, _ in findings] == ["kache-daemon-store-mismatch"]
    assert str(other) in findings[0][1] and "index.db" in findings[0][1]


def test_daemon_without_cache_dir_is_on_the_default(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, {})
    _section, findings = _inspect(tmp_path, store)
    assert findings[0][0] == "kache-daemon-store-mismatch"
    assert "default store" in findings[0][1]


def test_second_daemon_and_bare_wrappers_grouped(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    orphan = tmp_path / "cache" / "kache"
    orphan.mkdir(parents=True)
    (orphan / "index.db").write_bytes(b"orphan")
    _process(proc, 10, DAEMON, _daemon_env(store), fds=(store / "index.db",))
    _process(proc, 11, DAEMON, {}, cgroup="/user.slice/old.scope",
             fds=(orphan / "index.db",))
    for pid in (20, 21):
        _process(proc, pid, ("bash",), {"RUSTC_WRAPPER": "/bin/kache", "WRKSLOTS_SLOT": "a",
                                        "SECRET_TOKEN": "must-not-appear"})
    _process(proc, 22, ("bash",), {"RUSTC_WORKSPACE_WRAPPER": "kache",
                                    "KACHE_CACHE_DIR": str(orphan), "WRKSLOTS_SLOT": "b"})
    _process(proc, 23, ("bash",), {"RUSTC_WRAPPER": "kache", "KACHE_CACHE_DIR": str(store)})
    section, findings = _inspect(
        tmp_path, store, environ={"RUSTC_WRAPPER": "/bin/kache"},
        sandbox_env=(("RUSTC_WRAPPER", "/bin/kache"),),
    )
    kinds = [kind for kind, _ in findings]
    # The held default store is the second daemon's, not also a fossil.
    assert kinds == ["kache-second-daemon", *(["kache-wrapper-without-store"] * 4)]
    assert section["daemons"] == 2 and section["bare_wrappers"] == 3
    assert "2 host-visible" in findings[1][1] and "slot a" in findings[1][1]
    assert "this doctor process" in findings[3][1]
    assert "sandbox.env" in findings[4][1]
    assert "must-not-appear" not in repr((section, findings))


def test_inactive_is_a_field_and_default_fossil_is_named(tmp_path: Path) -> None:
    _proc(tmp_path)
    store = _store(tmp_path, pid=None)
    default = tmp_path / "cache" / "kache"
    default.mkdir(parents=True)
    (default / "index.db").write_bytes(b"fossil")
    section, findings = _inspect(tmp_path, store, runner=_runner("inactive", 0))
    assert section["daemon_state"] == "inactive" and section["pid"] is None
    assert [kind for kind, _ in findings] == ["kache-default-store"]


def test_no_bus_fallback_and_unverifiable(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store), cgroup=f"/user.slice/{UNIT}")
    section, findings = _inspect(tmp_path, store, runner=lambda _argv: None)
    assert section["pid_source"] == "daemon-state-fallback" and findings == []
    (store / "run" / "daemon.state.json").unlink()
    section, findings = _inspect(tmp_path, store, runner=lambda _argv: None)
    assert section["daemon_state"] == "unverifiable"
    assert "kache-daemon-unverifiable" in [kind for kind, _ in findings]


def test_no_bus_without_state_in_unit_daemon_is_not_second(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path, pid=None)
    _process(proc, 10, DAEMON, _daemon_env(store), cgroup=f"/user.slice/{UNIT}")
    _process(proc, 11, DAEMON, _daemon_env(store), cgroup=f"/user.slice/{UNIT}/child")
    _process(proc, 12, DAEMON, {}, cgroup="/user.slice/old.scope")
    _process(proc, 13, DAEMON, {}, cgroup=f"/user.slice/old-{UNIT}")
    section, findings = _inspect(tmp_path, store, runner=lambda _argv: None)
    # No bus and no state file leaves the daemon unprovable, but a cgroup
    # naming the unit (or a child of it) is not evidence of a second one.
    assert section["daemon_state"] == "unverifiable" and section["pid"] is None
    second = section["second_daemons"]
    assert isinstance(second, list)
    assert [item["pid"] for item in second] == [12, 13]
    assert [kind for kind, _ in findings] == [
        "kache-daemon-unverifiable", "kache-second-daemon", "kache-second-daemon",
    ]
    # A control group systemctl actually named stays authoritative: the
    # same unit name under another slice does not excuse these daemons.
    section, _findings = _inspect(
        tmp_path, store, runner=_runner(pid=99, control_group=f"/other.slice/{UNIT}")
    )
    second = section["second_daemons"]
    assert isinstance(second, list)
    assert [item["pid"] for item in second] == [10, 11, 12, 13]


def test_off_pays_no_scan_and_quick_names_the_check(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def refuse(*_args: object, **_kwargs: object) -> None:
        raise AssertionError("kache off must not scan")

    monkeypatch.setattr(kachedoctor, "inspect", refuse)
    config = cli.Config(
        root=tmp_path, config_path=tmp_path / ".wrkslots.yml", worktrees=tmp_path,
        control=tmp_path, machine="testhost", default_remote="origin",
        default_landed_ref="main", heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live",
    )
    assert cli._kache_doctor(config) is None
    assert "kache store identity findings" in cli._QUICK_SKIPPED


def test_full_doctor_prints_section_and_findings(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    from wrkslots.tests.test_lifecycle import make_project

    project, _repository, _remote = make_project(tmp_path)
    store = tmp_path / "store"
    store.mkdir()
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'kache: "opt-in"\nkache_store: "{store}"\n',
        encoding="utf-8",
    )
    canned: dict[str, object] = {
        "store": str(store), "unit": UNIT, "daemon_state": "active", "pid": 10,
        "identity": "fd+env", "fd": "matched", "daemons": 2, "bare_wrappers": 1,
        "unreadable_processes": 0, "scan_truncated": False,
    }
    monkeypatch.setattr(
        kachedoctor, "inspect",
        lambda *_args, **_kwargs: (canned, [("kache-second-daemon", "pid 11")]),
    )
    assert cli.main(["--project-root", str(project), "doctor", "--format", "json"]) == 0
    report = json.loads(capsys.readouterr().out)
    assert report["kache"]["identity"] == "fd+env" and "kache" in report["timings"]
    assert report["counts_by_kind"]["kache-second-daemon"] == 1
    assert cli.main(["--project-root", str(project), "doctor"]) == 0
    text = capsys.readouterr().out
    assert "kache: store=" in text and "kache-second-daemon: -: pid 11" in text


def _default_store(tmp_path: Path) -> Path:
    default = tmp_path / "cache" / "kache"
    default.mkdir(parents=True)
    (default / "index.db").write_bytes(b"default")
    return default


@pytest.mark.parametrize("incomplete", ["truncated", "unreadable", "unreadable-fd"])
def test_default_store_is_no_retirement_candidate_on_incomplete_evidence(
    tmp_path: Path, incomplete: str
) -> None:
    proc, store, default = _proc(tmp_path), _store(tmp_path), _default_store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store), fds=(store / "index.db",))
    bound = 30.0
    if incomplete == "truncated":
        bound = 0.0
    elif incomplete == "unreadable":
        (proc / "30").mkdir()
    else:
        _process(proc, 11, DAEMON, {}, cgroup="/user.slice/old.scope",
                 fds=(default / "index.db",))
        (proc / "11" / "fd" / "3").unlink()
        (proc / "11" / "fd").rmdir()
        (proc / "11" / "fd").write_text("unreadable", encoding="utf-8")
    section, findings = _inspect(tmp_path, store, scan_bound_seconds=bound)
    kinds = [kind for kind, _ in findings]
    assert "kache-default-store" not in kinds
    detail = dict(findings)["kache-default-store-unverifiable"]
    assert "not a retirement candidate" in detail and str(default) in detail
    assert section["scan_truncated"] is (incomplete == "truncated")


def test_deleted_default_fd_does_not_hold_the_live_file(tmp_path: Path) -> None:
    proc, store, default = _proc(tmp_path), _store(tmp_path), _default_store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store),
             fds=(Path(f"{default / 'index.db'} (deleted)"),))
    _section, findings = _inspect(tmp_path, store)
    assert [kind for kind, _ in findings] == [
        "kache-daemon-store-mismatch", "kache-default-store",
    ]


def test_stale_state_pid_is_drift_not_a_store_mismatch(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path, pid=77)
    _process(proc, 10, DAEMON, _daemon_env(store), fds=(store / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == "fd+env"
    assert [kind for kind, _ in findings] == ["kache-daemon-state-drift"]
    assert "77" in findings[0][1] and "stale" in findings[0][1]


@pytest.mark.parametrize(
    ("cache_dir", "identity", "kind"),
    [
        ("store", "unverifiable", "kache-daemon-unverifiable"),
        ("~/store", "unverifiable", "kache-daemon-unverifiable"),
        ("", "mismatch", "kache-daemon-store-mismatch"),
    ],
)
def test_relative_or_empty_daemon_cache_dir(
    tmp_path: Path, cache_dir: str, identity: str, kind: str
) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, {"KACHE_CACHE_DIR": cache_dir})
    _process(proc, 20, ("bash",), {"RUSTC_WRAPPER": "kache", "KACHE_CACHE_DIR": "store",
                                    "WRKSLOTS_SLOT": "a"})
    _process(proc, 21, ("bash",), {"RUSTC_WRAPPER": "kache", "KACHE_CACHE_DIR": "",
                                    "WRKSLOTS_SLOT": "b"})
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == identity and findings[0][0] == kind
    details = " ".join(detail for _kind, detail in findings)
    assert "unverifiable" in details and "default store is used" in details


def test_in_unit_children_and_false_daemons_are_not_second(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store), fds=(store / "index.db",))
    _process(proc, 11, DAEMON, _daemon_env(store))
    _process(proc, 12, DAEMON, _daemon_env(store), cgroup=f"/user.slice/{UNIT}/child")
    for pid, argv in (
        (13, ("kache", "daemon", "status")),
        (14, ("/bin/kache-engine", "daemon", "status")),
        (15, ("/bin/mykache", "daemon", "run")),
        (16, ("grep", "daemon")),
    ):
        _process(proc, pid, argv, {}, cgroup="/user.slice/old.scope")
    section, findings = _inspect(tmp_path, store)
    assert findings == [] and section["second_daemons"] == []
    assert section["daemons"] == 3


def test_main_pid_reuse_and_non_daemon_main_are_unverifiable(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store), cgroup="/user.slice/session.scope")
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == "unverifiable"
    assert "control group" in findings[0][1]
    (proc / "10" / "cmdline").write_bytes(b"bash\0")
    section, _findings = _inspect(tmp_path, store)
    assert section["identity"] == "unverifiable" and section["daemons"] == 0


def test_unknown_unit_membership_is_not_claimed_outside(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store))
    _process(proc, 11, DAEMON, {}, cgroup="/user.slice/old.scope")
    section, findings = _inspect(tmp_path, store, runner=_runner(control_group=""))
    second = section["second_daemons"]
    assert isinstance(second, list) and second[0]["unit_membership"] == "unverifiable"
    detail = dict(findings)["kache-second-daemon"]
    assert "not the unit main pid" in detail and f"outside unit {UNIT}" not in detail


def test_deadline_bounds_the_whole_inspection(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, _daemon_env(store))

    def refuse(_argv: list[str]) -> tuple[int, str] | None:
        raise AssertionError("a passed deadline must not ask systemctl")

    with pytest.raises(TimeoutError):
        _inspect(tmp_path, store, runner=refuse, deadline=time.monotonic() - 1)

    def slow(argv: list[str]) -> tuple[int, str] | None:
        time.sleep(0.1)
        return _runner()(argv)

    with pytest.raises(TimeoutError):
        _inspect(tmp_path, store, runner=slow, deadline=time.monotonic() + 0.05)


def test_systemctl_is_capped_by_the_doctor_deadline(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seen: dict[str, float] = {}
    monkeypatch.setattr(
        kachedoctor, "run_systemctl",
        lambda _argv, timeout=10.0: seen.update(timeout=timeout) or (0, ""),
    )

    def fake(*_args: object, **kwargs: object) -> tuple[dict[str, object], list[tuple[str, str]]]:
        runner = kwargs["runner"]
        assert callable(runner) and kwargs["deadline"] is not None
        runner(["systemctl"])
        return {}, []

    monkeypatch.setattr(kachedoctor, "inspect", fake)
    config = cli.Config(
        root=tmp_path, config_path=tmp_path / ".wrkslots.yml", worktrees=tmp_path,
        control=tmp_path, machine="testhost", default_remote="origin",
        default_landed_ref="main", heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live", kache="opt-in",
    )
    assert cli._kache_doctor(config, time.monotonic() + 2) == ({}, [])
    assert 0 < seen["timeout"] <= 2


def test_kache_timeout_or_memory_error_is_partial(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    from wrkslots.tests.test_lifecycle import make_project

    project, _repository, _remote = make_project(tmp_path)
    store = tmp_path / "store"
    store.mkdir()
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'kache: "opt-in"\nkache_store: "{store}"\n',
        encoding="utf-8",
    )
    for error in (TimeoutError, MemoryError):
        def refuse(*_args: object, _error: type[BaseException] = error, **_kwargs: object) -> None:
            raise _error("bound")

        monkeypatch.setattr(kachedoctor, "inspect", refuse)
        assert cli.main(["--project-root", str(project), "doctor", "--format", "json"]) == 2
        report = json.loads(capsys.readouterr().out)
        assert report["partial"] is True and "kache" not in report


def test_matched_fd_stands_when_env_is_relative(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, DAEMON, {"KACHE_CACHE_DIR": "store"}, fds=(store / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == "fd" and findings == []
