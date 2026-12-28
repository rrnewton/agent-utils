"""Per-slot build cache roots (#2946 slot-build-cache-roots)."""

from __future__ import annotations

import dataclasses
import json
import subprocess
from collections.abc import Callable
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
    # The daemon's custody setup creates the store; an active missing
    # store refuses (#2946), so the fixture creates it too.
    (tmp_path / "kache-store").mkdir(exist_ok=True)
    return f'kache: "opt-in"\nkache_store: "{tmp_path / "kache-store"}"\n'


#: A parent environment already wrapping builds at a stale store.
_DIRTY = {
    "RUSTC_WRAPPER": "/stale/kache",
    "KACHE_CACHE_DIR": "/stale/store",
    "KACHE_CONFIG": "/stale/store/kache.toml",
    "KACHE_RUNTIME_DIR": "/stale/store/run",
    "KACHE_RUSTC_PATH_NORMALIZE": "1",
    "KACHE_SOME_FUTURE_KNOB": "1",
    "WRKSLOTS_BUCK_OUT_ROOT": "/stale/buck-out",
    "WRKSLOTS_BUILD_CACHE_ROOT": "/stale/cache",
    "CARGO_TARGET_DIR": "/stale/cache/cargo",
    "KEEP": "yes",
}


def _wrapper_vars(env: dict[str, str]) -> dict[str, str]:
    return {
        key: value
        for key, value in env.items()
        if key == "RUSTC_WRAPPER" or key.startswith("KACHE_")
    }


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
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: False)
    assert cli._slot_build_cache_env(config, "slot01") == plain
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: True)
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
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: True)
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

    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: True)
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


def test_missing_kache_store_refuses_at_the_view(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Through the real view builder (#2946): a configured store the
    # daemon's custody setup never created is neither created nor
    # bound writable blindly. Daemon inactive keeps the uncached
    # fallback (no store touched, inherited wrapper popped); daemon
    # active refuses by name; an existing directory gets the full
    # environment and the writable root.
    from wrkslots import imagecmd

    store = tmp_path / "kache-store"
    project, _base = _project_with_cache(
        tmp_path,
        extra=(
            'kache: "opt-in"\n'
            f'kache_store: "{store}"\n'
            'kache_daemon_unit: "kache-test.service"\n'
        ),
    )
    config = cli._load_config(str(project), "testhost")
    assert config.kache_daemon_unit == "kache-test.service"
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    probed: list[str] = []

    def daemon(active: bool) -> Callable[[str], bool]:
        def probe(unit: str) -> bool:
            probed.append(unit)
            return active

        return probe

    monkeypatch.setattr(cli, "_kache_daemon_active", daemon(False))
    view = imagecmd.slot_view(config, "slot01", "agent")
    assert view.writable == (root,) and not view.kache
    assert _wrapper_vars(
        sandbox.child_environment(view, sandbox.SandboxSettings(), dict(_DIRTY))
    ) == {}
    monkeypatch.setattr(cli, "_kache_daemon_active", daemon(True))
    with pytest.raises(cli.StateError, match="does not exist or is not a directory"):
        imagecmd.slot_view(config, "slot01", "agent")
    assert not store.exists(), "wrkslots must not create the store"
    store.write_text("not a directory\n", encoding="utf-8")
    with pytest.raises(cli.StateError, match="does not exist or is not a directory"):
        imagecmd.slot_view(config, "slot01", "agent")
    store.unlink()
    store.mkdir()
    (root / "cargo" / cli.KACHE_MODE_MARKER).unlink()
    view = imagecmd.slot_view(config, "slot01", "agent")
    assert view.writable == (root, store)
    env = sandbox.child_environment(view, sandbox.SandboxSettings(), dict(_DIRTY))
    assert _wrapper_vars(env) == _kache_vars(store, cli._kache_wrapper())
    assert probed and set(probed) == {"kache-test.service"}


def test_kache_daemon_unit_default_and_probe(monkeypatch: pytest.MonkeyPatch) -> None:
    assert cli._parse_kache_daemon_unit({}) == "kache-engine-449.service"
    assert (
        cli._parse_kache_daemon_unit({"kache_daemon_unit": "kache@x-1.service"})
        == "kache@x-1.service"
    )
    for bad in ("kache", ".service", "kache test.service", "../kache.service", 3):
        with pytest.raises(cli.StateError, match=r"configuration\.kache_daemon_unit"):
            cli._parse_kache_daemon_unit({"kache_daemon_unit": bad})
    seen: list[list[str]] = []

    def fake_run(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        seen.append(argv)
        return subprocess.CompletedProcess(argv, 0)

    monkeypatch.setattr(subprocess, "run", fake_run)
    assert cli._kache_daemon_active("kache-test.service")
    assert seen == [["systemctl", "--user", "is-active", "--quiet", "kache-test.service"]]


def test_kache_store_parsing(tmp_path: Path) -> None:
    # build_cache_root's parsing exactly: ~ expansion, relative to the
    # project root, and 'none' for no store.
    root = tmp_path / "project"
    guarded = (root, root / "control", root / "worktrees" / "slots")
    assert cli._parse_kache_store({}, *guarded) is None
    assert cli._parse_kache_store({"kache_store": "none"}, *guarded) is None
    assert cli._parse_kache_store({"kache_store": "stores/kache"}, *guarded) == (
        root / "stores" / "kache"
    )
    # Inside a guarded root exposes only the store itself: allowed.
    assert cli._parse_kache_store({"kache_store": "control/kache"}, *guarded) == (
        root / "control" / "kache"
    )
    assert cli._parse_kache_store({"kache_store": "~/kache-store"}, *guarded) == (
        Path.home() / "kache-store"
    )
    assert cli._parse_kache_store({"kache_store": "/srv/kache"}, *guarded) == Path("/srv/kache")
    with pytest.raises(cli.StateError, match=r"configuration\.kache_store must be a string"):
        cli._parse_kache_store({"kache_store": 3}, *guarded)
    with pytest.raises(cli.StateError, match=r"configuration\.kache_store must not be empty"):
        cli._parse_kache_store({"kache_store": ""}, *guarded)
    # Bound writable into every slot box, so a store that is /, home,
    # the project, or an ancestor of project/control/slots refuses --
    # lexically, however it is spelled.
    for value in (
        "/",
        "~",
        "$HOME",
        "~/..",
        ".",
        str(root),
        str(tmp_path),
        "stores/../..",
        "control",
        "worktrees",
        "worktrees/slots",
    ):
        with pytest.raises(cli.StateError, match="must not be /, the home directory"):
            cli._parse_kache_store({"kache_store": value}, *guarded)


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
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: True)
    cli._assert_kache_mode(config, "slot01")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "cargo" / "artifact").write_bytes(b"x")
    monkeypatch.setattr(cli, "_kache_daemon_active", lambda _unit: False)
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
    # A routed store (#3472) is reported, never cleared: a live
    # checkout points into it, so it goes with the slot's removal.
    routed = root / "trees" / "checkout-1234abcd" / "routes" / "rs-target"
    routed.mkdir(parents=True)
    (routed / "artifact").write_bytes(b"r" * 1048576)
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
    assert rows["slot01"]["routed_target_bytes"] >= 1048576
    assert rows["slot01"]["build_cache_root"] == str(root)
    assert (root / "cargo").is_dir()
    # Buck output links out of itself as a matter of course; the
    # links are leaves, and the directory stays for its redirection.
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "keep").write_bytes(b"s" * 4096)
    (root / "buck-out/dangling").symlink_to("/no/such/source.rs")
    (root / "buck-out/outward").symlink_to(outside, target_is_directory=True)
    inode = (root / "buck-out").stat().st_ino
    cleaned = command(project, "clean-caches", "--only", "slot01", "--format", "json")
    assert cleaned.returncode == 0, cleaned.stderr
    rows = {row["slot"]: row for row in json.loads(cleaned.stdout)["slots"]}
    assert rows["slot01"]["removed_bytes"] >= 12288, rows["slot01"]
    assert not (root / "cargo").exists()
    assert (root / "buck-out").is_dir()
    assert (root / "buck-out").stat().st_ino == inode
    assert list((root / "buck-out").iterdir()) == []
    assert (outside / "keep").exists()
    assert (routed / "artifact").read_bytes() == b"r" * 1048576
    assert rows["slot01"]["routed_target_bytes"] >= 1048576
    assert rows["slot01"]["removed_bytes"] < 1048576, rows["slot01"]
    assert root.is_dir()


def test_clean_caches_keeps_a_symlinked_buck_out(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    root.mkdir(parents=True)
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "keep").write_bytes(b"s" * 8192)
    (root / "buck-out").symlink_to(outside, target_is_directory=True)
    (root / "trees" / "x").mkdir(parents=True)
    (root / "trees" / "x" / "artifact").write_bytes(b"r" * 8192)
    report = command(project, "clean-caches", "--only", "slot01", "--dry-run", "--format", "json")
    assert report.returncode == 0, report.stderr
    row = json.loads(report.stdout)["slots"][0]
    assert row["action"] == "BLOCKED" and "symlink" in row["cache_error"], row
    assert row["routed_target_bytes"] == 0 and row["build_cache_bytes"] == 0, row
    cleaned = command(project, "clean-caches", "--only", "slot01", "--format", "json")
    assert cleaned.returncode != 0
    assert (root / "buck-out").is_symlink()
    assert (outside / "keep").exists()


def test_clean_caches_removes_an_empty_cargo_directory(tmp_path: Path) -> None:
    """Presence plans the removal, not the byte count (#3478).

    An empty cargo directory, and a buck-out holding only an empty
    file, can measure zero allocated bytes. Something was still
    removed, so REMOVED is the honest row where the old byte-count
    plan would have left both standing.
    """
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "cargo").mkdir(parents=True)
    (root / "buck-out").mkdir(parents=True)
    (root / "buck-out/empty").write_bytes(b"")
    cleaned = command(project, "clean-caches", "--only", "slot01", "--format", "json")
    assert cleaned.returncode == 0, cleaned.stderr
    row = json.loads(cleaned.stdout)["slots"][0]
    assert row["action"] == "REMOVED", row
    assert not (root / "cargo").exists()
    assert (root / "buck-out").is_dir() and list((root / "buck-out").iterdir()) == []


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
    (tmp_path / "kache-store").mkdir()
    # A dirty parent: active kache replaces the stale values exactly,
    # future KACHE_* knobs included, and keeps unrelated variables.
    env = sandbox.child_environment(view, sandbox.SandboxSettings(), dict(_DIRTY))
    root = tmp_path / "targets" / "slot01"
    assert env["CARGO_TARGET_DIR"] == str(root / "cargo")
    assert env["WRKSLOTS_BUILD_CACHE_ROOT"] == str(root)
    # #2973 buck-out-cache-root: the real child environment, not only
    # the _slot_build_cache_env overlay, exports this slot's buck-out
    # root -- the stale inherited one never survives.
    assert env["WRKSLOTS_BUCK_OUT_ROOT"] == str(root / "buck-out")
    assert _wrapper_vars(env) == _kache_vars(tmp_path / "kache-store", "kache")
    assert env["KEEP"] == "yes"
    # Not active in any shape -- off, storeless opt-in, no cache root,
    # coordinator box -- pops the inherited wrapper instead of merely
    # not setting one. (Daemon-inactive never reaches a view with
    # kache set; that path is covered through slot_view above.)
    # Every build-cache root follows the cache root alone: still this
    # slot's when kache is off/storeless, absent with no cache root
    # and in a coordinator box (even one carrying a root), never the
    # stale inherited value. The buck-out root got that in #2973 and
    # the other two in #3328, when a lane whose slot had no root of
    # its own turned out to keep building into another slot's.
    roots = {
        "WRKSLOTS_BUILD_CACHE_ROOT": str(root),
        "CARGO_TARGET_DIR": str(root / "cargo"),
        "WRKSLOTS_BUCK_OUT_ROOT": str(root / "buck-out"),
    }
    for inactive, expected_roots in (
        (dataclasses.replace(view, kache=False), roots),
        (dataclasses.replace(view, kache_store=None), roots),
        (dataclasses.replace(view, build_cache_root=None), {}),
        (dataclasses.replace(view, coordinator=True), {}),
    ):
        env = sandbox.child_environment(inactive, sandbox.SandboxSettings(), dict(_DIRTY))
        assert _wrapper_vars(env) == {}, inactive
        assert {key: env[key] for key in roots if key in env} == expected_roots, inactive
        assert env["KEEP"] == "yes"
    # Order, pinned: settings.env is applied last, so
    # configuration.sandbox.env (and --env, merged into it) may re-add
    # a wrapper deliberately even when kache is off, and override the
    # configured one when it is on. Inheritance alone may not.
    deliberate = sandbox.settings_from_obj(
        {
            "env": {
                "RUSTC_WRAPPER": "my-wrapper",
                "KACHE_CACHE_DIR": "/deliberate",
                "WRKSLOTS_BUCK_OUT_ROOT": "/deliberate-buck-out",
                "WRKSLOTS_BUILD_CACHE_ROOT": "/deliberate-cache",
                "CARGO_TARGET_DIR": "/deliberate-cargo",
            }
        }
    )
    off = dataclasses.replace(view, kache=False)
    env = sandbox.child_environment(off, deliberate, dict(_DIRTY))
    assert _wrapper_vars(env) == {
        "RUSTC_WRAPPER": "my-wrapper",
        "KACHE_CACHE_DIR": "/deliberate",
    }
    assert env["WRKSLOTS_BUCK_OUT_ROOT"] == "/deliberate-buck-out"
    assert env["WRKSLOTS_BUILD_CACHE_ROOT"] == "/deliberate-cache"
    assert env["CARGO_TARGET_DIR"] == "/deliberate-cargo"
    env = sandbox.child_environment(view, deliberate, dict(_DIRTY))
    assert env["RUSTC_WRAPPER"] == "my-wrapper"
    assert env["KACHE_CACHE_DIR"] == "/deliberate"
    assert env["WRKSLOTS_BUCK_OUT_ROOT"] == "/deliberate-buck-out"
    assert env["WRKSLOTS_BUILD_CACHE_ROOT"] == "/deliberate-cache"
    assert env["CARGO_TARGET_DIR"] == "/deliberate-cargo"
    # And a slot with no root at all may still be given one by name:
    # only inheritance is refused, never a configured choice.
    env = sandbox.child_environment(
        dataclasses.replace(view, build_cache_root=None), deliberate, dict(_DIRTY)
    )
    assert env["WRKSLOTS_BUILD_CACHE_ROOT"] == "/deliberate-cache"
    assert env["CARGO_TARGET_DIR"] == "/deliberate-cargo"


def test_status_reports_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    result = command(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert str(root) in result.stdout
