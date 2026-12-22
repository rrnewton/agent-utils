"""Per-slot build cache roots (#2946 slot-build-cache-roots)."""

from __future__ import annotations

import dataclasses
import json
import os
import re
import subprocess
from collections.abc import Callable
from pathlib import Path

import pytest

from wrkslots import cli, sandbox, slotimage, worktreesimage
from wrkslots.tests.test_lifecycle import (
    active_slots,
    command,
    create,
    finish,
    make_project,
    mark_owner_dead,
    raw_command_with_census_authority_stub,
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


def test_nested_slot_allows_only_its_exact_build_out_link(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    record = next(item for item in cli._load_active(config).slots if item.slot == "slot01")
    slot = cli._assert_slot_contents(config, record)
    cache = cli._slot_build_cache_root(config, "slot01")
    assert cache is not None
    (cache / "cargo").mkdir(parents=True)
    link = slot / "build-out"
    link.symlink_to(cache)
    assert cli._assert_slot_contents(config, record) == slot
    # A sibling target is stray contents, not provisioning.
    link.unlink()
    sibling = cache.parent / "slot02"
    sibling.mkdir()
    link.symlink_to(sibling)
    with pytest.raises(cli.Refusal, match="unexpected entries build-out"):
        cli._assert_slot_contents(config, record)
    link.unlink()
    link.mkdir()
    with pytest.raises(cli.Refusal, match="unexpected entries build-out"):
        cli._assert_slot_contents(config, record)


def test_unregistered_slot_cleans_only_with_its_exact_build_out_link(
    tmp_path: Path,
) -> None:
    # A provisioned slot that lost its registry row (#3333): the
    # unregistered census used to refuse its exact link as a
    # non-checkout entry, and a selected slot re-raises, so one
    # orphan aborted a bulk sweep for the whole project. The sweep
    # is therefore the case, not just the census function.
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    slot = config.worktrees / "orphan"
    checkout = slot / "repo"
    checkout.mkdir(parents=True)
    subprocess.run(["git", "init", "-q", "-b", "main", str(checkout)], check=True)
    cache = cli._slot_build_cache_root(config, "orphan")
    assert cache is not None
    (cache / "cargo").mkdir(parents=True)
    (cache / "cargo" / "artifact").write_bytes(b"x" * 4096)
    link = slot / "build-out"
    link.symlink_to(cache)
    swept = command(project, "clean-caches", "--yes", "--format", "json")
    assert swept.returncode == 0, swept.stdout + swept.stderr
    rows = {row["slot"]: row for row in json.loads(swept.stdout)["slots"]}
    assert rows["orphan"]["state"] == "unregistered"
    assert rows["orphan"]["action"] == "REMOVED"
    assert rows["orphan"]["cache_error"] is None
    assert not (cache / "cargo").exists()
    # Cleaning took the derived cache, not the slot or its link.
    assert (checkout / ".git").is_dir()
    assert link.is_symlink()
    # The name alone allows nothing. A sibling target is still a
    # non-checkout entry, and a directory by that name still
    # refuses -- through Git where no repository holds it, as a
    # non-root where one does -- with the cache left standing.
    (cache / "cargo").mkdir(parents=True)
    (cache / "cargo" / "artifact").write_bytes(b"x" * 4096)
    link.unlink()
    sibling = cache.parent / "slot01"
    sibling.mkdir(exist_ok=True)
    link.symlink_to(sibling)
    refused = command(project, "clean-caches", "--only", "orphan")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "cannot clean selected slot orphan" in refused.stderr
    assert "contains a non-checkout entry" in refused.stderr
    assert str(link) in refused.stderr
    link.unlink()
    link.mkdir()
    (link / "keep").write_bytes(b"directory")
    refused = command(project, "clean-caches", "--only", "orphan")
    assert refused.returncode == 3, refused.stdout + refused.stderr
    assert "cannot clean selected slot orphan" in refused.stderr
    assert str(link) in refused.stderr
    assert (link / "keep").read_bytes() == b"directory"
    assert (cache / "cargo" / "artifact").is_file()


# --- strict disk provisioning (#3333) -----------------------------------
#
# The handler tests stand in for the two mount proofs, which the unit
# tests below judge against real records and mount tables; standing
# in for them here keeps a plain-worktree fixture from needing sudo
# or fuse2fs to exercise the lock, the link, and the cargo directory.


def _provision_refusals() -> list[str]:
    """The facts agentctl's detector reads as proof, from its own source.

    Parsed rather than copied, so a wording change on either side
    that breaks the typed exit-3 ``REFUSED:`` contract fails here
    instead of turning a provable violation into a checker notice,
    or a corrupt config into a freeze.
    """

    source = (
        Path(__file__).resolve().parents[3]
        / "rs" / "agentctl" / "src" / "strict_disk.rs"
    ).read_text(encoding="utf-8")
    block = source.split("const PROVISION_REFUSALS", 1)[1].split("];", 1)[0]
    phrases = re.findall(r'"([^"]+)"', block)
    assert phrases, "agentctl's PROVISION_REFUSALS moved or emptied"
    return phrases


def _strict_known(message: str) -> bool:
    """Whether agentctl's ``typed_refusal`` would type this refusal."""

    return any(phrase in message for phrase in _provision_refusals()) or (
        " points at " in message and ", not " in message
    )


def _strict_project(tmp_path: Path) -> tuple[Path, Path]:
    project, base = _project_with_cache(tmp_path)
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8") + "strict_disk: true\n",
        encoding="utf-8",
    )
    return project, base


def _strict_run(
    project: Path, capsys: pytest.CaptureFixture[str], *args: str
) -> tuple[int, str, str]:
    code = cli.main(
        ["--project-root", str(project), "--machine", "testhost", *args]
    )
    captured = capsys.readouterr()
    return code, captured.out, captured.err


def _proved_mounts(monkeypatch: pytest.MonkeyPatch) -> None:
    doc = {"source": "/dev/loop7", "mount_point": "/x", "fstype": "btrfs"}
    monkeypatch.setattr(cli, "_strict_mount_table", list)
    monkeypatch.setattr(
        cli, "_strict_slot_image_mount",
        lambda *_a: {**doc, "kind": "slot-image"},
    )
    monkeypatch.setattr(
        cli, "_strict_build_cache_mount",
        lambda *_a: {**doc, "kind": "build-cache"},
    )


def _strict_cache(project: Path, slot: str = "slot01") -> Path:
    config = cli._load_config(str(project), "testhost")
    cache = cli._slot_build_cache_root(config, slot)
    assert cache is not None
    return cache


def test_strict_check_verifies_the_cargo_directory_it_skips_creating(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, _base = _strict_project(tmp_path)
    _proved_mounts(monkeypatch)
    cache = _strict_cache(project)
    slot_dir = cli._slot_directory(
        cli._load_config(str(project), "testhost"), "slot01"
    )
    link = slot_dir / "build-out"

    code, _out, err = _strict_run(
        project, capsys, "strict-provision", "slot01", "--check"
    )
    assert code == 3 and err.startswith("REFUSED: ") and _strict_known(err)
    assert "build-out" in err and "is absent" in err
    assert not cache.exists() and not link.is_symlink()

    # A link with no cache behind it used to pass its own report,
    # because --check skipped creating cargo and never looked for it.
    link.symlink_to(cache)
    code, _out, err = _strict_run(
        project, capsys, "strict-provision", "slot01", "--check"
    )
    assert code == 3 and _strict_known(err)
    assert f"{cache / 'cargo'} is absent" in err
    assert not cache.exists()

    code, out, _err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 0
    document = json.loads(out)
    assert document["strict_disk"] is True
    assert document["slot"] == "slot01"
    assert document["build_cache"] == str(cache)
    assert (cache / "cargo").is_dir() and link.is_symlink()
    code, _out, _err = _strict_run(
        project, capsys, "strict-provision", "slot01", "--check"
    )
    assert code == 0
    # Provisioning again is the same answer, not a second link.
    code, _out, _err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 0

    # A file where cargo belongs is a provisioning fact, not a
    # traceback from mkdir, in both modes.
    (cache / "cargo").rmdir()
    (cache / "cargo").write_text("not a directory\n", encoding="utf-8")
    for args in (("strict-provision", "slot01", "--check"),
                 ("strict-provision", "slot01")):
        code, _out, err = _strict_run(project, capsys, *args)
        assert code == 3 and err.startswith("REFUSED: ") and _strict_known(err)
        assert "a file stands at" in err


def test_strict_provision_refuses_validate_slots_and_judges_the_link_first(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, _base = _strict_project(tmp_path)
    made = create(project, slot="val01", slot_type="validate", branch=None,
                  agent="validator")
    assert made.returncode == 0, made.stdout + made.stderr
    _proved_mounts(monkeypatch)
    cache = _strict_cache(project)

    # The refusal lives in strict-provision itself, so a caller that
    # never asked about the type can't box a lane into validation
    # storage. The proved mounts above would have let it through.
    for args in (("strict-provision", "val01"),
                 ("strict-provision", "val01", "--check")):
        code, _out, err = _strict_run(project, capsys, *args)
        assert code == 3 and err.startswith("REFUSED: ") and _strict_known(err)
        assert "val01 is a validate slot" in err
    assert not _strict_cache(project, "val01").exists()

    code, _out, err = _strict_run(project, capsys, "strict-provision", "ghost")
    assert code == 3 and _strict_known(err) and "is not an active slot on" in err

    # A link at a sibling refuses before the cache is created, rather
    # than leaving a cargo directory beside a refused lane.
    slot_dir = cli._slot_directory(
        cli._load_config(str(project), "testhost"), "slot01"
    )
    sibling = cache.parent / "slot02"
    sibling.mkdir(parents=True)
    (slot_dir / "build-out").symlink_to(sibling)
    code, _out, err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 3 and _strict_known(err) and " points at " in err
    assert not cache.exists()


def test_strict_provisioning_holds_the_registry_lock(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, _base = _strict_project(tmp_path)
    _proved_mounts(monkeypatch)
    cache = _strict_cache(project)
    config = cli._load_config(str(project), "testhost")

    # A mutation holding the registry locks excludes provisioning and
    # its report alike, so the record a proof judged can't be removed
    # or recycled before the cache lands. A busy lock names no
    # provisioning fact, so the detector can't read it as one.
    with cli._mutation_locks(config, 0.0):
        for args in (("strict-provision", "slot01"),
                     ("strict-provision", "slot01", "--check")):
            code, _out, err = _strict_run(
                project, capsys, "--wait-lock", "0", *args
            )
            assert code == 3 and err.startswith("REFUSED: ")
            assert "lock is busy" in err and not _strict_known(err), err
            assert not cache.exists()

    code, _out, _err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 0 and (cache / "cargo").is_dir()


def test_strict_corrupt_config_and_broken_checker_are_not_violations(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, _base = _strict_project(tmp_path)
    config_path = project / ".wrkslots.yml"
    good = config_path.read_text(encoding="utf-8")

    config_path.write_text(
        good.replace("strict_disk: true", 'strict_disk: "yes"'), encoding="utf-8"
    )
    code, _out, err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 3 and err.startswith("REFUSED: ")
    assert "configuration.strict_disk must be a boolean" in err
    assert not _strict_known(err)

    config_path.write_text(good, encoding="utf-8")

    def no_table() -> list[slotimage.MountEntry]:
        raise slotimage.ImageError("mountinfo went away")

    monkeypatch.setattr(slotimage, "mount_table", no_table)
    code, _out, err = _strict_run(
        project, capsys, "strict-provision", "slot01", "--check"
    )
    assert code == 3 and err.startswith("REFUSED: ")
    assert "couldn't judge this lane" in err and not _strict_known(err)


def _provisioned_slot(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> tuple[Path, Path, Path, Path]:
    """One slot provisioned for real, with a cache artifact and a sibling.

    Only the two mount proofs stand in, as they do above: the link,
    the cargo directory and the record are strict-provision's own,
    so the lifecycle below judges the shape it actually makes.
    """

    project, _base = _strict_project(tmp_path)
    _proved_mounts(monkeypatch)
    code, _out, err = _strict_run(project, capsys, "strict-provision", "slot01")
    assert code == 0, err
    cache = _strict_cache(project)
    (cache / "cargo" / "artifact").write_bytes(b"built")
    sibling = cache.parent / "slot02"
    (sibling / "cargo").mkdir(parents=True)
    (sibling / "cargo" / "keep").write_bytes(b"sibling")
    config = cli._load_config(str(project), "testhost")
    return project, cache, cli._slot_directory(config, "slot01"), sibling


def _remove_interrupted(
    project: Path, point: str
) -> subprocess.CompletedProcess[str]:
    return command(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        env={"WRKSLOTS_TEST_INTERRUPT": point},
    )


def _recover(project: Path) -> subprocess.CompletedProcess[str]:
    # Through the census stub, as the other recovery tests run it:
    # the real absent-slot census reaches for a root helper, which
    # the test guard refuses, and none of this is about the census.
    return raw_command_with_census_authority_stub(
        project,
        "recover",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
    )


def test_a_provisioned_slot_finishes_and_is_removed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The lifecycle, not the contents check alone (#3333). That
    # check passed while the storage census in front of it still
    # called build-out an unexpected entry, and the fenced check
    # behind it required the checkouts exactly, so no provisioned
    # slot could finish or leave. The interruption is what proves
    # the disposal: it lands after the fenced directory is gone and
    # before removal's cache cleanup, so an artifact still standing
    # there wasn't followed through the link.
    project, cache, slot_dir, sibling = _provisioned_slot(
        tmp_path, monkeypatch, capsys
    )
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stdout + status.stderr
    assert json.loads(status.stdout)["registry_storage_inconsistencies"] == []

    # A sibling target still refuses, at the census rather than
    # later, and leaves the slot exactly as it stood.
    link = slot_dir / "build-out"
    link.unlink()
    link.symlink_to(sibling)
    refused = finish(project, "slot01", agent="agent-1")
    assert refused.returncode != 0
    assert "build-out" in refused.stdout + refused.stderr
    assert (slot_dir / "product").is_dir()
    link.unlink()
    link.symlink_to(cache)

    finished = finish(project, "slot01", agent="agent-1")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    mark_owner_dead(project)
    set_liveness(project, "dead")
    interrupted = _remove_interrupted(project, "after-remove-fenced-directory")
    assert interrupted.returncode == 86, interrupted.stdout + interrupted.stderr
    assert not slot_dir.exists()
    assert (cache / "cargo" / "artifact").read_bytes() == b"built"
    assert (sibling / "cargo" / "keep").read_bytes() == b"sibling"

    recovered = _recover(project)
    assert recovered.returncode == 0, recovered.stdout + recovered.stderr
    assert active_slots(project) == []
    assert (sibling / "cargo" / "keep").read_bytes() == b"sibling"


def test_removal_resumes_over_the_link_the_checkouts_left(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The other fenced copy (#3333): a resume finds every checkout
    # journaled removed and the link still standing, where it used
    # to read as unexpected residue. It isn't residue, so recovery
    # unlinks it and finishes rather than archiving the cache's name.
    project, cache, slot_dir, sibling = _provisioned_slot(
        tmp_path, monkeypatch, capsys
    )
    finished = finish(project, "slot01", agent="agent-1")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    mark_owner_dead(project)
    set_liveness(project, "dead")
    interrupted = _remove_interrupted(project, "after-remove-worktree")
    assert interrupted.returncode == 86, interrupted.stdout + interrupted.stderr
    fenced = sorted(slot_dir.parent.glob(".slot01.fenced.1.*"))
    assert len(fenced) == 1, fenced
    assert {entry.name for entry in fenced[0].iterdir()} == {"build-out"}
    assert (fenced[0] / "build-out").is_symlink()
    assert (cache / "cargo" / "artifact").read_bytes() == b"built"

    recovered = _recover(project)
    assert recovered.returncode == 0, recovered.stdout + recovered.stderr
    assert active_slots(project) == []
    assert not fenced[0].exists()
    assert (sibling / "cargo" / "keep").read_bytes() == b"sibling"


def test_a_provisioned_slot_recycles_and_keeps_its_link(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # Recycle shares the contents check and keeps the slot, so the
    # link and the cache behind it are the next lane's (#3333). The
    # census stub and the private gate directory are test_recycle's
    # own arrangement, for its reasons.
    monkeypatch.setenv("GATE_ADMISSION_DIR", str(tmp_path / "gate-admission"))
    project, cache, slot_dir, _sibling = _provisioned_slot(
        tmp_path, monkeypatch, capsys
    )
    mark_owner_dead(project)
    recycled = raw_command_with_census_authority_stub(
        project,
        "recycle",
        "slot01",
        "--agent",
        "agent-1",
        "--to-agent",
        "muse-2",
        "--task",
        "task-next",
        "--purpose",
        "the next lane's work",
        "--expected-generation",
        "1",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--json",
    )
    assert recycled.returncode == 0, recycled.stdout + recycled.stderr
    assert json.loads(recycled.stdout)["generation"] == 2
    assert (slot_dir / "build-out").is_symlink()
    assert os.path.realpath(slot_dir / "build-out") == os.path.realpath(cache)
    assert (cache / "cargo" / "artifact").read_bytes() == b"built"
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stdout + status.stderr
    assert json.loads(status.stdout)["registry_storage_inconsistencies"] == []


def _mount_id(path: Path) -> int:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        return cli._fd_mount_id(fd, str(path))
    finally:
        os.close(fd)


def _strict_record(project: Path) -> tuple[cli.Config, cli.ActiveRecord, Path]:
    config = cli._load_config(str(project), "testhost")
    record = next(
        item for item in cli._load_active(config).slots if item.slot == "slot01"
    )
    return config, record, cli._record_slot_directory(config, record)


def test_strict_slot_image_is_the_recorded_one_and_no_other(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _base = _strict_project(tmp_path)
    config, record, slot_dir = _strict_record(project)
    loop = slotimage.MountEntry(slot_dir, "btrfs", "/dev/loop7", "7:7", "/")
    eden = slotimage.MountEntry(slot_dir, "fuse.edenfs", "edenfs:", "0:99", "/")

    # No record at all: an unrelated loop and an Eden mount both used
    # to satisfy the old heuristic, and neither is this slot's image.
    for table in ([loop], [eden], []):
        with pytest.raises(cli.Refusal) as caught:
            cli._strict_slot_image_mount(config, record, slot_dir, table)
        assert _strict_known(str(caught.value))
        assert "no per-slot image is recorded" in str(caught.value)

    directory = slotimage.image_directory(config.control, "agent", "slot01")
    directory.mkdir(parents=True)
    image = slotimage.SlotImage(
        directory=directory, slot="slot01", slot_type="agent",
        location=slot_dir, ceiling_bytes=1024, state_ceiling_bytes=512,
        backend="fuse", created_at="2026-01-01T00:00:00+00:00", phase="ready",
    )
    image.slot_image.write_bytes(b"s" * 1024)
    slotimage._write_record(image)
    monkeypatch.setattr(cli, "_mount_visible_at", lambda *_a: None)
    own = slotimage.MountEntry(
        slot_dir, "fuse.ext4", str(image.slot_image), "0:42", "/"
    )
    proved = cli._strict_slot_image_mount(config, record, slot_dir, [own])
    assert proved["kind"] == "slot-image" and proved["source"] == str(image.slot_image)

    sibling = tmp_path / "sibling.img"
    sibling.write_bytes(b"x" * 1024)
    foreign = [
        eden,
        slotimage.MountEntry(slot_dir, "fuse.ext4", str(sibling), "0:43", "/"),
        slotimage.MountEntry(slot_dir, "tmpfs", "tmpfs", "0:44", "/"),
        # A bind of part of the slot's own image isn't the slot.
        dataclasses.replace(own, root="/checkout"),
        dataclasses.replace(own, mount_point=slot_dir.parent),
    ]
    for entry in foreign:
        # The parent entry is the slot merely sitting under an image.
        with pytest.raises(cli.Refusal) as caught:
            cli._strict_slot_image_mount(config, record, slot_dir, [entry])
        assert _strict_known(str(caught.value)), str(caught.value)

    # A loop nobody can identify, a stack in no provable order, and a
    # hidden layer: the first two prove nothing about the lane, and
    # the third proves a lookup doesn't reach its image.
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(
            config, record, slot_dir,
            [slotimage.MountEntry(slot_dir, "ext4", "/dev/loop99", "7:99", "/")],
        )
    assert not _strict_known(str(caught.value)), str(caught.value)
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(config, record, slot_dir, [own, eden])
    assert not _strict_known(str(caught.value))
    monkeypatch.setattr(
        cli, "_mount_visible_at",
        lambda *_a: f"{slot_dir} reaches mount 1, not the listed mount 2",
    )
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(config, record, slot_dir, [own])
    assert _strict_known(str(caught.value))
    monkeypatch.setattr(cli, "_mount_visible_at", lambda *_a: None)

    # An unfinished or corrupt record is a checker to fix, however
    # cleanly the mount itself reads.
    slotimage._write_record(dataclasses.replace(image, phase="provisioning"))
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(config, record, slot_dir, [own])
    assert not _strict_known(str(caught.value))
    image.record_path.write_text("{", encoding="utf-8")
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(config, record, slot_dir, [own])
    assert not _strict_known(str(caught.value))


def test_strict_worktrees_image_bind_and_direct_layouts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _base = _strict_project(tmp_path)
    config, record, slot_dir = _strict_record(project)
    monkeypatch.setattr(cli, "_mount_visible_at", lambda *_a: None)
    monkeypatch.setattr(cli, "_loop_backing_mismatch", lambda *_a: None)
    settings = worktreesimage.WorktreesImageSettings(
        relative_path="worktrees.img", size_bytes=2 * cli.GIB
    )
    bound = dataclasses.replace(config, worktrees_image=settings)
    own = slotimage.MountEntry(slot_dir, "btrfs", "/dev/loop7", "7:7", "/slot01")

    # The image being configured records nothing for this slot.
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(bound, record, slot_dir, [own])
    assert _strict_known(str(caught.value))
    assert "no worktrees-image bind is recorded" in str(caught.value)

    worktreesimage.save_binds(config.control, {"slot01": "slot01"})
    assert cli._strict_slot_image_mount(bound, record, slot_dir, [own])["kind"] == (
        "worktrees-bind"
    )
    foreign = [
        dataclasses.replace(own, root="/slot02"),  # a sibling's subvolume
        dataclasses.replace(own, root="/"),
        slotimage.MountEntry(slot_dir, "fuse.edenfs", "edenfs:", "0:99", "/"),
        slotimage.MountEntry(slot_dir, "ext4", "/dev/loop7", "7:7", "/slot01"),
    ]
    for entry in foreign:
        with pytest.raises(cli.Refusal) as caught:
            cli._strict_slot_image_mount(bound, record, slot_dir, [entry])
        assert _strict_known(str(caught.value)), str(caught.value)
    # Another project's image at the same place is provable; a loop
    # whose backing file can't be compared isn't.
    monkeypatch.setattr(
        cli, "_loop_backing_mismatch",
        lambda *_a: f"the mount at {slot_dir} is backed by /other.img, "
        f"not by {settings.image_file(config.root)}",
    )
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(bound, record, slot_dir, [own])
    assert _strict_known(str(caught.value))
    monkeypatch.setattr(
        cli, "_loop_backing_mismatch",
        lambda *_a: "the backing file of /dev/loop7 cannot be compared (gone)",
    )
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(bound, record, slot_dir, [own])
    assert not _strict_known(str(caught.value))
    monkeypatch.setattr(cli, "_loop_backing_mismatch", lambda *_a: None)

    # Direct: the project's image at the slots directory, reached by
    # the slot as its own subvolume. A plain directory inside the
    # image has no quota of its own and doesn't count.
    direct = dataclasses.replace(
        config,
        worktrees_image=dataclasses.replace(
            settings, mount_at=worktreesimage.MOUNT_AT_WORKTREES_DIR
        ),
    )
    image_mount = slotimage.MountEntry(
        config.worktrees, "btrfs", "/dev/loop7", "7:7", "/",
        mount_id=_mount_id(slot_dir),
    )
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_slot_image_mount(direct, record, slot_dir, [image_mount])
    assert _strict_known(str(caught.value))
    assert "plain directory" in str(caught.value)
    monkeypatch.setattr(worktreesimage, "is_subvolume", lambda _p: True)
    assert cli._strict_slot_image_mount(
        direct, record, slot_dir, [image_mount]
    )["kind"] == "worktrees-direct"
    covered = dataclasses.replace(
        image_mount, mount_id=_mount_id(slot_dir) + 999999
    )
    for table in ([covered], [], [dataclasses.replace(image_mount, fstype="tmpfs")]):
        with pytest.raises(cli.Refusal) as caught:
            cli._strict_slot_image_mount(direct, record, slot_dir, table)
        assert _strict_known(str(caught.value)), str(caught.value)


def test_strict_build_cache_needs_an_image_it_can_reach(tmp_path: Path) -> None:
    root = Path(os.path.realpath(tmp_path))
    cache = root / "targets" / "slug" / "slot01"
    (root / "targets").mkdir()
    image_file = root / "build.img"
    image_file.write_bytes(b"x" * 1024)

    def entry(
        fstype: str, source: str, mount_id: int | None = None
    ) -> slotimage.MountEntry:
        return slotimage.MountEntry(
            root, fstype, source, "7:7", "/",
            mount_id=_mount_id(root) if mount_id is None else mount_id,
        )

    assert cli._strict_build_cache_mount(
        cache, [entry("btrfs", "/dev/loop7")]
    )["kind"] == "build-cache"
    assert cli._strict_build_cache_mount(
        cache, [entry("fuse.ext4", str(image_file))]
    )["kind"] == "build-cache"
    # The host file system, Eden, sshfs, a fuse2fs source that isn't
    # a file, and a listed layer a lookup doesn't reach.
    foreign = [
        entry("ext4", "/dev/sda1"),
        entry("fuse.edenfs", "edenfs:"),
        entry("fuse.sshfs", "host:/srv"),
        entry("fuse.ext4", str(root / "missing.img")),
        entry("btrfs", "/dev/loop7", mount_id=_mount_id(root) + 999999),
    ]
    for item in foreign:
        with pytest.raises(cli.Refusal) as caught:
            cli._strict_build_cache_mount(cache, [item])
        assert _strict_known(str(caught.value)), str(caught.value)
    with pytest.raises(cli.Refusal) as caught:
        cli._strict_build_cache_mount(
            cache,
            [dataclasses.replace(entry("btrfs", "/dev/loop7"), mount_id=None),
             dataclasses.replace(entry("tmpfs", "tmpfs"), mount_id=None)],
        )
    assert not _strict_known(str(caught.value))
