"""Per-slot build cache roots (#2946 slot-build-cache-roots)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from wrkslots import cli, sandbox
from wrkslots.tests.test_lifecycle import (
    command,
    create,
    finish,
    make_project,
    mark_owner_dead,
    remove,
    set_liveness,
)


def _project_with_cache(tmp_path: Path, extra: str = "") -> tuple[Path, Path]:
    project, _repository, _remote = make_project(tmp_path)
    base = tmp_path / "targets"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'build_cache_root: "{base}"\n'
        + extra,
        encoding="utf-8",
    )
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    return project, base


def test_derivation_and_env(tmp_path: Path) -> None:
    project, base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    assert root.parent.parent == base
    assert root.name == "slot01"
    env = cli._slot_build_cache_env(config, "slot01")
    assert env["CARGO_TARGET_DIR"] == str(root / "cargo")
    assert env["WRKSLOTS_BUILD_CACHE_ROOT"] == str(root)
    assert "RUSTC_WRAPPER" not in env


def test_env_derivation(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "env-targets"))
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None and str(root).startswith(str(tmp_path / "env-targets"))


def test_kache_opt_in_requires_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _base = _project_with_cache(tmp_path, extra='kache: "opt-in"\n')
    config = cli._load_config(str(project), "testhost")
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: False)
    assert "RUSTC_WRAPPER" not in cli._slot_build_cache_env(config, "slot01")
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: True)
    env = cli._slot_build_cache_env(config, "slot01")
    assert env["RUSTC_WRAPPER"] == cli._kache_wrapper()
    assert env["KACHE_RUSTC_PATH_NORMALIZE"] == "0"
    assert env["KACHE_CC_PATH_NORMALIZE"] == "0"
    assert env["KACHE_BUILD_SCRIPT_CACHE"] == "0"


def test_none_disables_derivation(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8") + 'build_cache_root: "none"\n',
        encoding="utf-8",
    )
    config = cli._load_config(str(project), "testhost")
    assert cli._slot_build_cache_root(config, "slot01") is None
    assert cli._slot_build_cache_env(config, "slot01") == {}


def test_env_none_disables_derivation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    assert cli._slot_build_cache_root(config, "slot01") is None


def test_kache_mode_change_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _base = _project_with_cache(tmp_path, extra='kache: "opt-in"\n')
    config = cli._load_config(str(project), "testhost")
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: True)
    cli._assert_kache_mode(config, "slot01")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "cargo" / "artifact").write_bytes(b"x")
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: False)
    with pytest.raises(cli.StateError, match="clean-caches"):
        cli._assert_kache_mode(config, "slot01")


def test_clean_caches_removes_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "cargo").mkdir(parents=True)
    (root / "cargo" / "artifact").write_bytes(b"x" * 4096)
    (root / "buck-out").mkdir(parents=True)
    (root / "buck-out" / "artifact").write_bytes(b"y" * 8192)
    report = command(project, "clean-caches", "--format", "json")
    assert report.returncode == 0, report.stderr
    rows = {row["slot"]: row for row in json.loads(report.stdout)["slots"]}
    assert rows["slot01"]["build_cache_bytes"] >= 12288
    assert rows["slot01"]["cargo_bytes"] >= 4096
    assert rows["slot01"]["buck_out_bytes"] >= 8192
    assert (
        rows["slot01"]["build_cache_bytes"]
        == rows["slot01"]["cargo_bytes"] + rows["slot01"]["buck_out_bytes"]
    )
    assert rows["slot01"]["build_cache_root"] == str(root)
    assert (root / "cargo").is_dir()
    cleaned = command(project, "clean-caches", "--only", "slot01", "--format", "json")
    assert cleaned.returncode == 0, cleaned.stderr
    assert not (root / "cargo").exists()
    assert root.is_dir()


def test_remove_deletes_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "cargo").mkdir(parents=True)
    (root / "cargo" / "artifact").write_bytes(b"x")
    finished = finish(project, "slot01", agent="agent-1")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    mark_owner_dead(project)
    set_liveness(project, "dead")
    removed = remove(project, "slot01")
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not root.exists()


def test_child_environment_exports(tmp_path: Path) -> None:
    view = sandbox.SlotView(
        slot="slot01",
        slot_type="agent",
        slot_path=tmp_path / "slot01",
        state_directory=tmp_path / "state",
        git_directories=(),
        control_directory=tmp_path / "control",
        representation="worktree",
        build_cache_root=tmp_path / "targets" / "slot01",
        kache=True,
    )
    env = sandbox.child_environment(view, sandbox.SandboxSettings(), {})
    assert env["CARGO_TARGET_DIR"] == str(tmp_path / "targets" / "slot01" / "cargo")
    assert env["RUSTC_WRAPPER"] == "kache"
    assert env["KACHE_RUSTC_PATH_NORMALIZE"] == "0"
    assert env["KACHE_CC_PATH_NORMALIZE"] == "0"
    assert env["KACHE_BUILD_SCRIPT_CACHE"] == "0"


def test_status_reports_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    result = command(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert str(root) in result.stdout
