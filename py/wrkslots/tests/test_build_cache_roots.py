"""Per-slot build cache roots (#2946 slot-build-cache-roots)."""

from __future__ import annotations

import dataclasses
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


def _opt_in_with_store(tmp_path: Path) -> str:
    return f'kache: "opt-in"\nkache_store: "{tmp_path / "kache-store"}"\n'


def _kache_vars(store: Path, wrapper: str) -> dict[str, str]:
    return {
        "RUSTC_WRAPPER": wrapper,
        "KACHE_RUSTC_PATH_NORMALIZE": "0",
        "KACHE_CC_PATH_NORMALIZE": "0",
        "KACHE_BUILD_SCRIPT_CACHE": "0",
        "KACHE_CACHE_DIR": str(store),
        "KACHE_CONFIG": str(store / "kache.toml"),
        "KACHE_RUNTIME_DIR": str(store / "run"),
    }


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
    assert root is not None
    assert root.parent.parent == tmp_path / "env-targets"
    assert root.name == "slot01"


def test_env_slot_root_is_not_double_nested(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A box exports the per-slot root itself; wrkslots inside the box
    # (clean-caches derives through this same function) must not treat
    # it as a base and derive <root>/<project>/<slot>.
    project, _repository, _remote = make_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(tmp_path / "env-targets"))
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(root) + "/")
    assert cli._slot_build_cache_root(config, "slot01") == root
    # Another slot named from inside this box derives beside it, not under it.
    assert cli._slot_build_cache_root(config, "slot02") == root.parent / "slot02"
    # A different project's slug is still an ordinary base override.
    other = tmp_path / "env-targets" / "other-12345678" / "slot01"
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(other))
    derived = cli._slot_build_cache_root(config, "slot01")
    assert derived is not None and derived.parent.parent == other


def test_kache_opt_in_requires_daemon(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _base = _project_with_cache(tmp_path, extra=_opt_in_with_store(tmp_path))
    config = cli._load_config(str(project), "testhost")
    assert config.kache_store == tmp_path / "kache-store"
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    plain = {
        "CARGO_TARGET_DIR": str(root / "cargo"),
        "WRKSLOTS_BUILD_CACHE_ROOT": str(root),
        "WRKSLOTS_BUCK_OUT_ROOT": str(root / "buck-out"),
    }
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: False)
    assert cli._slot_build_cache_env(config, "slot01") == plain
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: True)
    assert cli._slot_build_cache_env(config, "slot01") == {
        **plain,
        **_kache_vars(tmp_path / "kache-store", cli._kache_wrapper()),
    }
    off = dataclasses.replace(config, kache="off")
    assert cli._slot_build_cache_env(off, "slot01") == plain


def test_kache_opt_in_without_store_is_uncached(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # No configured store means no wrapper at all, even with the daemon
    # active: the kache default store is never used silently.
    project, _base = _project_with_cache(tmp_path, extra='kache: "opt-in"\n')
    config = cli._load_config(str(project), "testhost")
    assert config.kache_store is None
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: True)
    env = cli._slot_build_cache_env(config, "slot01")
    assert "RUSTC_WRAPPER" not in env
    assert not any(key.startswith("KACHE_") for key in env)
    # The mode marker uses the same full predicate: plain, not kache.
    cli._assert_kache_mode(config, "slot01")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    marker = root / "cargo" / cli.KACHE_MODE_MARKER
    assert marker.read_text(encoding="utf-8") == "plain\n"


def test_kache_store_is_a_writable_box_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The kache client writes the store and reaches its daemon socket
    # under <store>/run, so a confined box binds it writable beside
    # the slot root; without a store only the slot root is writable.
    from wrkslots import imagecmd

    monkeypatch.setattr(cli, "_kache_daemon_active", lambda: True)
    project, _base = _project_with_cache(tmp_path, extra=_opt_in_with_store(tmp_path))
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    view = imagecmd.slot_view(config, "slot01", "agent")
    assert view.writable == (root, tmp_path / "kache-store")
    storeless = dataclasses.replace(config, kache_store=None)
    # The slot was marked kache above; a storeless view is plain mode,
    # so clear the marker the way clean-caches would.
    (root / "cargo" / cli.KACHE_MODE_MARKER).unlink()
    assert imagecmd.slot_view(storeless, "slot01", "agent").writable == (root,)


def test_kache_store_parsing(tmp_path: Path) -> None:
    # build_cache_root's parsing exactly: ~ expansion, relative to the
    # project root, and 'none' for no store.
    root = tmp_path / "project"
    assert cli._parse_kache_store({}, root) is None
    assert cli._parse_kache_store({"kache_store": "none"}, root) is None
    assert cli._parse_kache_store({"kache_store": "stores/kache"}, root) == (
        root / "stores" / "kache"
    )
    assert cli._parse_kache_store({"kache_store": "~/kache-store"}, root) == (
        Path.home() / "kache-store"
    )
    assert cli._parse_kache_store({"kache_store": "/srv/kache"}, root) == Path("/srv/kache")
    with pytest.raises(cli.StateError, match=r"configuration\.kache_store must be a string"):
        cli._parse_kache_store({"kache_store": 3}, root)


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
    project, _base = _project_with_cache(tmp_path, extra=_opt_in_with_store(tmp_path))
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
        kache_store=tmp_path / "kache-store",
    )
    env = sandbox.child_environment(view, sandbox.SandboxSettings(), {})
    assert env["CARGO_TARGET_DIR"] == str(tmp_path / "targets" / "slot01" / "cargo")
    assert {
        key: value
        for key, value in env.items()
        if key == "RUSTC_WRAPPER" or key.startswith("KACHE_")
    } == _kache_vars(tmp_path / "kache-store", "kache")
    # A view claiming kache without a store exports no wrapper either.
    storeless = dataclasses.replace(view, kache_store=None)
    env = sandbox.child_environment(storeless, sandbox.SandboxSettings(), {})
    assert "RUSTC_WRAPPER" not in env
    assert not any(key.startswith("KACHE_") for key in env)


def test_status_reports_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    result = command(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert str(root) in result.stdout
