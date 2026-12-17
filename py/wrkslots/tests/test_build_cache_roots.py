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
    # The buck-out root follows the cache root alone: still this
    # slot's when kache is off/storeless, absent with no cache root
    # and in a coordinator box (even one carrying a root), never the
    # stale inherited value.
    for inactive, buck_out in (
        (dataclasses.replace(view, kache=False), str(root / "buck-out")),
        (dataclasses.replace(view, kache_store=None), str(root / "buck-out")),
        (dataclasses.replace(view, build_cache_root=None), None),
        (dataclasses.replace(view, coordinator=True), None),
    ):
        env = sandbox.child_environment(inactive, sandbox.SandboxSettings(), dict(_DIRTY))
        assert _wrapper_vars(env) == {}, inactive
        assert env.get("WRKSLOTS_BUCK_OUT_ROOT") == buck_out, inactive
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
    env = sandbox.child_environment(view, deliberate, dict(_DIRTY))
    assert env["RUSTC_WRAPPER"] == "my-wrapper"
    assert env["KACHE_CACHE_DIR"] == "/deliberate"
    assert env["WRKSLOTS_BUCK_OUT_ROOT"] == "/deliberate-buck-out"


def test_status_reports_root(tmp_path: Path) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    result = command(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert str(root) in result.stdout


def _admission_text(
    *,
    new_step: int = 197,
    pause: int = 195,
    hard_stop: int = 190,
    agent: int = 128,
    validate: int = 64,
    version: str | None = "0.18.0",
    semantics: str = "marginal-only",
) -> str:
    version_line = "" if version is None else f'min_wrkslots_version: "{version}"\n'
    return (
        version_line
        + "build_cache_admission: {"
        + f'semantics: "{semantics}", '
        + f"new_step_floor_bytes: {new_step}, pause_floor_bytes: {pause}, "
        + f"hard_stop_floor_bytes: {hard_stop}, "
        + f"agent_reservation_bytes: {agent}, "
        + f"validate_reservation_bytes: {validate}"
        + "}\n"
    )


def _admission_project(tmp_path: Path, extra: str = "") -> tuple[Path, Path]:
    tmp_path.mkdir(parents=True, exist_ok=True)
    project, _repository, _remote = make_project(tmp_path)
    base = tmp_path / "targets" / "deep"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'build_cache_root: "{base}"\n'
        + (extra or _admission_text()),
        encoding="utf-8",
    )
    return project, base


def test_build_cache_admission_fits_each_slot_type_above_the_floor(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, base = _admission_project(tmp_path)
    config = cli._load_config(str(project), "testhost")
    assert config.build_cache_admission == cli.BuildCacheAdmission(
        "marginal-only", 197, 195, 190, 128, 64
    )
    free = {"bytes": 0}
    seen: list[Path] = []

    def measure(path: Path) -> int:
        seen.append(path)
        # The slot filesystem stays plentiful, so only the linked
        # cache filesystem can refuse these creates.
        return free["bytes"] if path == tmp_path else 10**12

    monkeypatch.setattr(cli, "_free_bytes", measure)
    for value, state in (
        (189, "hard-stop"),
        (190, "pause"),
        (194, "pause"),
        (195, "no-new-step"),
        (196, "no-new-step"),
        (197, "healthy"),
    ):
        free["bytes"] = value
        status = cli._build_cache_disk_status(config)
        assert status["state"] == state, value
        assert status["path"] == str(base)
        assert status["free_bytes"] == value
    # The base doesn't exist yet, so its nearest existing ancestor
    # names the filesystem create will make it on.
    assert seen[-1] == tmp_path

    for slot_type, needed in (("validate", 261), ("agent", 325)):
        free["bytes"] = needed
        cli._assert_create_disk_space(config, False, slot_type)
        free["bytes"] = needed - 1
        with pytest.raises(cli.Refusal) as caught:
            # The provisioning override must not reach this check.
            cli._assert_create_disk_space(config, True, slot_type)
        message = str(caught.value)
        assert f"refuses a new {slot_type} slot" in message
        assert f"needs at least {needed} bytes free" in message
        assert "Active slots, builds and caches are untouched" in message
        assert "--override-disk-floor does not bypass" in message


def test_build_cache_admission_unconfigured_and_unavailable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "plain").mkdir()
    project, _repository, _remote = make_project(tmp_path / "plain")
    plain = cli._load_config(str(project), "testhost")
    assert cli._build_cache_disk_status(plain)["state"] == "unconfigured"
    cli._assert_build_cache_admission(plain, "agent")

    project, _base = _admission_project(tmp_path / "configured")
    config = cli._load_config(str(project), "testhost")
    # A configured root beats the environment, so drop it to reach the
    # environment's off switch the way a derived root would.
    derived = dataclasses.replace(config, build_cache_root=None)
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", "none")
    status = cli._build_cache_disk_status(derived)
    assert status["state"] == "unavailable"
    assert status["path"] is None and status["free_bytes"] is None
    with pytest.raises(cli.Refusal, match="no linked build cache root"):
        cli._assert_build_cache_admission(derived, "validate")


def test_build_cache_admission_configuration_refusals(tmp_path: Path) -> None:
    cases = (
        (_admission_text(version=None), "requires min_wrkslots_version 0.18.0"),
        (_admission_text(version="0.17.9"), "requires min_wrkslots_version 0.18.0"),
        (_admission_text(pause=197), "hard-stop < pause < new-step"),
        (_admission_text(hard_stop=195), "hard-stop < pause < new-step"),
        (_admission_text(agent=0), "agent_reservation_bytes must be an integer >= 1"),
        # The word "reservation" alone can't enable this: the operator
        # has to sign off on marginal-only semantics by name, and no
        # other semantics exists to ask for.
        (
            _admission_text(semantics="aggregate-ledger"),
            'semantics must be "marginal-only"',
        ),
        (
            _admission_text().replace('semantics: "marginal-only", ', ""),
            "has invalid fields: missing semantics",
        ),
        (
            "ignorable_keys: [build_cache_admission]\n" + _admission_text(),
            "ignorable_keys must not list build_cache_admission",
        ),
        (
            'min_wrkslots_version: "0.18.0"\n'
            "build_cache_admission: {new_step_floor_bytes: 197}\n",
            "has invalid fields: missing",
        ),
        (
            _admission_text().replace("}\n", ", surprise: 1}\n"),
            "has invalid fields: unknown surprise",
        ),
        (
            'min_wrkslots_version: "0.18.0"\nbuild_cache_admission: soon\n',
            "must be a JSON object",
        ),
    )
    for index, (extra, message) in enumerate(cases):
        project, _base = _admission_project(tmp_path / f"case{index}", extra)
        with pytest.raises(cli.StateError, match=message):
            cli._load_config(str(project), "testhost")

    (tmp_path / "none").mkdir()
    project, _repository, _remote = make_project(tmp_path / "none")
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + 'build_cache_root: "none"\n'
        + _admission_text(),
        encoding="utf-8",
    )
    with pytest.raises(cli.StateError, match='cannot combine with build_cache_root: "none"'):
        cli._load_config(str(project), "testhost")


def test_build_cache_admission_create_refusal_leaves_the_active_slot(
    tmp_path: Path,
) -> None:
    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "buck-out").mkdir(parents=True)
    artifact = root / "buck-out" / "artifact"
    artifact.write_bytes(b"active")
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + _admission_text(
            new_step=10**15,
            pause=10**15 - 1,
            hard_stop=10**15 - 2,
            agent=128,
            validate=64,
        ),
        encoding="utf-8",
    )
    refused = create(project, slot="slot02", agent="agent-2", branch="suite/two")
    assert refused.returncode != 0
    assert "build cache admission refuses a new agent slot" in refused.stderr
    assert "state hard-stop" in refused.stderr
    assert not (project / "worktrees" / "slot02").exists()
    assert artifact.read_bytes() == b"active"
    status = command(project, "status", "--slot", "slot01", "--format", "json")
    assert status.returncode == 0, status.stdout + status.stderr
    audit = command(project, "audit", "--format", "json")
    assert audit.returncode in (0, 1), audit.stdout + audit.stderr
    cache_disk = json.loads(audit.stdout)["build_cache_disk"]
    assert cache_disk["state"] == "hard-stop"
    assert cache_disk["agent_reservation_bytes"] == 128
    assert cache_disk["validate_reservation_bytes"] == 64


def test_build_cache_admission_judges_a_missing_root_at_run(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Through the real view builder run uses: a slot create never
    # judged (old, imported, or made before the section existed)
    # can't start a brand-new cache below the floor, and the refusal
    # leaves no root behind. Equality admits and creates it, and an
    # existing root then stays ungated however full the filesystem
    # gets, because cleanup and recovery have to keep working.
    from wrkslots import imagecmd

    project, _base = _project_with_cache(tmp_path)
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8") + _admission_text(),
        encoding="utf-8",
    )
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    assert not root.exists()
    free = {"bytes": 324}
    monkeypatch.setattr(cli, "_free_bytes", lambda _path: free["bytes"])
    with pytest.raises(cli.Refusal) as caught:
        imagecmd.slot_view(config, "slot01", "agent")
    message = str(caught.value)
    assert "refuses a new build cache root for agent slot 'slot01'" in message
    assert "needs at least 325 bytes free" in message
    assert "no override" in message
    assert not root.exists()
    free["bytes"] = 325
    assert imagecmd.slot_view(config, "slot01", "agent").build_cache_root == root
    assert (root / "cargo").is_dir()
    free["bytes"] = 0
    assert imagecmd.slot_view(config, "slot01", "agent").build_cache_root == root


def test_build_cache_admission_at_the_configured_real_scale_lines(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The lines an operator actually agreed, in the configuration
    # rather than in code: no new step below 197e9 free, pause below
    # 195e9, hard stop below 190e9, with a 64 GiB validate cache and a
    # 128 GiB lane cache. Scaled-down fixtures above can't catch a
    # bytes-versus-GiB slip, and this case can't catch a monitor that
    # doesn't exist -- pause and hard-stop stay states audit reports.
    from wrkslots import imagecmd

    new_step = 197_000_000_000
    pause = 195_000_000_000
    hard_stop = 190_000_000_000
    lane = 128 * cli.GIB
    validate = 64 * cli.GIB
    assert (validate, lane) == (68_719_476_736, 137_438_953_472)

    project, _base = _project_with_cache(tmp_path)
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    (root / "buck-out").mkdir(parents=True)
    artifact = root / "buck-out" / "artifact"
    artifact.write_bytes(b"active")
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + _admission_text(
            new_step=new_step,
            pause=pause,
            hard_stop=hard_stop,
            agent=lane,
            validate=validate,
        ),
        encoding="utf-8",
    )
    config = cli._load_config(str(project), "testhost")
    assert config.build_cache_admission == cli.BuildCacheAdmission(
        "marginal-only", new_step, pause, hard_stop, lane, validate
    )
    free = {"bytes": 0}
    monkeypatch.setattr(cli, "_free_bytes", lambda _path: free["bytes"])

    # Each line is strict: sitting exactly on it reports the state
    # above, which is why exactly 197e9 reads healthy and still
    # admits nothing below.
    for value, state in (
        (hard_stop - 1, "hard-stop"),
        (hard_stop, "pause"),
        (pause - 1, "pause"),
        (pause, "no-new-step"),
        (new_step - 1, "no-new-step"),
        (new_step, "healthy"),
    ):
        free["bytes"] = value
        status = cli._build_cache_disk_status(config)
        assert status["state"] == state, value
        assert status["free_bytes"] == value
        assert status["new_step_floor_bytes"] == new_step
        assert status["pause_floor_bytes"] == pause
        assert status["hard_stop_floor_bytes"] == hard_stop

    for slot_type, reservation in (("validate", validate), ("agent", lane)):
        needed = new_step + reservation
        # Exactly on the floor, and 10.4e9 above it, the whole
        # reservation still doesn't fit; only equality with the
        # floor plus the reservation does.
        for value in (new_step, 207_400_000_000, needed - 1):
            free["bytes"] = value
            with pytest.raises(cli.Refusal) as caught:
                cli._assert_build_cache_admission(config, slot_type)
            message = str(caught.value)
            assert f"refuses a new {slot_type} slot" in message
            assert f"reservation of {reservation} bytes" in message
            assert f"new-step floor of {new_step} bytes" in message
            assert f"with {value} bytes free" in message
            assert f"needs at least {needed} bytes free" in message
            assert "Active slots, builds and caches are untouched" in message
        free["bytes"] = needed
        cli._assert_build_cache_admission(config, slot_type)
        # Marginal, not a ledger: the same free space admits the same
        # reservation again, because nothing was held between checks.
        cli._assert_build_cache_admission(config, slot_type)

    assert new_step + validate == 265_719_476_736
    assert new_step + lane == 334_438_953_472
    # Refusals and a filesystem under every line leave the active
    # slot's cache exactly as it was, and its existing root stays
    # ungated at run so cleanup and recovery keep working.
    free["bytes"] = 0
    assert imagecmd.slot_view(config, "slot01", "agent").build_cache_root == root
    assert artifact.read_bytes() == b"active"
