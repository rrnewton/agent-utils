"""Kache store identity in the full doctor (#3067, first slice)."""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

from wrkslots import cli, kachedoctor

UNIT = "kache-test.service"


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
    cgroup: str = "/user.slice/session.scope",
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


def _runner(state: str = "active", pid: int = 10) -> kachedoctor.Runner:
    def run(argv: list[str]) -> tuple[int, str] | None:
        assert argv[0] == "systemctl" and "Environment" not in " ".join(argv)
        return 0, f"MainPID={pid}\nActiveState={state}\nControlGroup=/user.slice/{UNIT}\n"

    return run


def _inspect(
    tmp_path: Path,
    store: Path | None,
    *,
    runner: kachedoctor.Runner | None = None,
    environ: dict[str, str] | None = None,
    sandbox_env: tuple[tuple[str, str], ...] = (),
) -> tuple[dict[str, object], list[tuple[str, str]]]:
    return kachedoctor.inspect(
        store, UNIT, sandbox_env,
        environ={"XDG_CACHE_HOME": str(tmp_path / "cache"), **(environ or {})},
        proc_root=tmp_path / "proc", runner=runner or _runner(),
        uid=os.getuid(), own_pid=999,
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
    _process(proc, 10, ("/bin/kache-engine", "daemon"), _daemon_env(store),
             cgroup=f"/user.slice/{UNIT}", fds=(alias / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert findings == []
    assert section["identity"] == "fd+env" and section["pid"] == 10
    assert section["daemons"] == 1 and section["bare_wrappers"] == 0
    assert "must-not-appear" not in repr(section)
    assert kachedoctor.format_section(section).startswith(f"kache: store={store} ")


def test_no_index_fd_is_env_basis_not_a_mismatch(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, ("kache", "daemon"), _daemon_env(store))
    section, findings = _inspect(tmp_path, store)
    assert (section["identity"], section["fd"], findings) == ("env", "unverifiable", [])


def test_env_elsewhere_and_fd_elsewhere_are_proven(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    other = tmp_path / "other"
    other.mkdir()
    (other / "index.db").write_bytes(b"other")
    _process(proc, 10, ("kache", "daemon"), {"KACHE_CACHE_DIR": str(other)},
             fds=(other / "index.db",))
    section, findings = _inspect(tmp_path, store)
    assert section["identity"] == "mismatch"
    assert [kind for kind, _ in findings] == ["kache-daemon-store-mismatch"]
    assert str(other) in findings[0][1] and "index.db" in findings[0][1]


def test_daemon_without_cache_dir_is_on_the_default(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    _process(proc, 10, ("kache", "daemon"), {})
    _section, findings = _inspect(tmp_path, store)
    assert findings[0][0] == "kache-daemon-store-mismatch"
    assert "default store" in findings[0][1]


def test_second_daemon_and_bare_wrappers_grouped(tmp_path: Path) -> None:
    proc, store = _proc(tmp_path), _store(tmp_path)
    orphan = tmp_path / "cache" / "kache"
    orphan.mkdir(parents=True)
    (orphan / "index.db").write_bytes(b"orphan")
    _process(proc, 10, ("kache", "daemon"), _daemon_env(store), fds=(store / "index.db",))
    _process(proc, 11, ("/bin/kache-engine", "daemon"), {}, cgroup="/user.slice/old.scope",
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
    _process(proc, 10, ("kache", "daemon"), _daemon_env(store), cgroup=f"/user.slice/{UNIT}")
    section, findings = _inspect(tmp_path, store, runner=lambda _argv: None)
    assert section["pid_source"] == "daemon-state-fallback" and findings == []
    (store / "run" / "daemon.state.json").unlink()
    section, findings = _inspect(tmp_path, store, runner=lambda _argv: None)
    assert section["daemon_state"] == "unverifiable"
    assert "kache-daemon-unverifiable" in [kind for kind, _ in findings]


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
