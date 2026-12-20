"""Differential: wrkslotsd validate-config against `_load_config`.

#562 rust-primary-wrkslots slice 2. Fixture roots are built on disk; the
Python loader's Config is serialized in the same shape the Rust command
prints, and both must agree, including refusal messages on bad fixtures.
"""

from __future__ import annotations

import dataclasses
import json
import os
import socket
import subprocess
from pathlib import Path

import pytest
from wrkslots import __version__ as wrkslots_version
from wrkslots import cli as wrkslots_cli
from wrkslots import sandbox as sandbox_module

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]


def _root(tmp_path: Path, extra: str = "") -> Path:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/heads/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        + extra
    )
    return root


def _expected(
    root: Path, machine_override: str | None = None
) -> dict[str, object]:
    config = wrkslots_cli._load_config(str(root), machine_override)
    return {
        "cache_globs": list(config.cache_globs),
        "config_path": str(config.config_path),
        "control": str(config.control),
        "default_landed_ref": config.default_landed_ref,
        "default_remote": config.default_remote,
        "disk_advisory_bytes": config.disk_advisory_bytes,
        "disk_emergency_bytes": config.disk_emergency_bytes,
        "disk_provisioning_floor_bytes": config.disk_provisioning_floor_bytes,
        "heartbeat_ttl_seconds": config.heartbeat_ttl_seconds,
        "identity": (
            None if config.identity is None else dataclasses.asdict(config.identity)
        ),
        "harness_repo": config.harness_repo,
        "product_repos": list(config.product_repos),
        "image": dataclasses.asdict(config.image_settings),
        "layout": config.layout,
        "liveness_batch_command": (
            None if config.liveness_batch_command is None else str(config.liveness_batch_command)
        ),
        "liveness_command": str(config.liveness_command),
        "machine": config.machine,
        "machine_source": config.machine_source,
        "max_active_slots": config.max_active_slots,
        "post_provision_hooks": list(config.post_provision_hooks),
        "post_provision_hook_slot_types": [
            None if types is None else list(types)
            for types in config.post_provision_hook_slot_types
        ],
        "pre_remove_hooks": list(config.pre_remove_hooks),
        "pre_remove_hook_slot_types": [
            None if types is None else list(types)
            for types in config.pre_remove_hook_slot_types
        ],
        "reclaimable_ignored_paths": list(config.reclaimable_ignored_paths),
        "validation_exclusion_roots": [
            str(path) for path in config.validation_exclusion_roots
        ],
        "provisioned_allowlist": list(config.provisioned_allowlist),
        "repo_cache_globs": [[name, list(globs)] for name, globs in config.repo_cache_globs],
        "retire_freeze": config.retire_freeze,
        "root": str(config.root),
        "salvage_push_remotes": list(config.salvage_push_remotes),
        "share_submodules": config.share_submodules,
        "remote_ssh_commands": [
            {
                "remote": name,
                "identity_file": settings.identity_file,
                "identity_agent": settings.identity_agent,
                "proxy_command": settings.proxy_command,
            }
            for name, settings in config.remote_ssh_commands
        ],
        "ttl_rescue_ref_root": config.ttl_rescue_ref_root,
        "sandbox": sandbox_module.settings_to_obj(config.sandbox_settings),
        "slot_representation": config.slot_representation,
        "worktrees": str(config.worktrees),
        "worktrees_image": (
            None
            if config.worktrees_image is None
            else {
                "eden_backing_repo": (
                    None
                    if config.worktrees_image.eden_backing_repos is None
                    else [
                        [entry.name, entry.path]
                        for entry in config.worktrees_image.eden_backing_repos
                    ]
                ),
                "fs": config.worktrees_image.filesystem,
                "machines": (
                    None
                    if config.worktrees_image.machines is None
                    else list(config.worktrees_image.machines)
                ),
                "mount": config.worktrees_image.mount,
                "mount_at": config.worktrees_image.mount_at,
                "path": config.worktrees_image.relative_path,
                "quota_mode": config.worktrees_image.quota_mode,
                "size_bytes": config.worktrees_image.size_bytes,
                "slot_quota_bytes": config.worktrees_image.slot_quota_bytes,
            }
        ),
        "worktrees_image_skipped": config.worktrees_image_skipped,
        "reservation_image": (
            None
            if config.reservation_image is None
            else {
                "default_lane_bytes": config.reservation_image.default_lane_bytes,
                "machines": (
                    None
                    if config.reservation_image.machines is None
                    else list(config.reservation_image.machines)
                ),
                "metadata_reserve_bytes": (
                    config.reservation_image.metadata_reserve_bytes
                ),
                "path": config.reservation_image.relative_path,
                "size_bytes": config.reservation_image.size_bytes,
            }
        ),
        "reservation_image_skipped": config.reservation_image_skipped,
    }


def _rust(
    root: Path, machine: str | None = None
) -> subprocess.CompletedProcess[str]:
    argv = [str(rust_wrkslotsd()), "validate-config", "--root", str(root)]
    if machine is not None:
        argv.extend(("--machine", machine))
    return subprocess.run(
        argv,
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


def test_validate_config_matches_python(tmp_path: Path) -> None:
    root = _root(
        tmp_path,
        "max_active_slots: 3\ncache_globs: [target/**, 'node_modules/**']\n"
        "reclaimable_ignored_paths: [ignored/split/target, 'ignored/**/out']\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_validate_config_harness_mode_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path, "harness_repo: harness\nproduct_repos: [product, other]\n")
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)
    assert json.loads(result.stdout)["harness_repo"] == "harness"


def test_validate_config_machine_resolution_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("WRKSLOTS_MACHINE", raising=False)
    host = socket.gethostname().split(".")[0]
    cases = (
        (None, host, "host name (machine absent)"),
        ("auto", host, "host name (machine: auto)"),
        ("configured", "configured", "configuration.machine"),
    )
    for configured, expected_machine, expected_source in cases:
        root = _root(tmp_path / (configured or "absent"))
        config_path = root / ".wrkslots.yml"
        text = config_path.read_text()
        if configured is None:
            text = text.replace("machine: node-a\n", "")
        else:
            text = text.replace("machine: node-a", f"machine: {configured}")
        config_path.write_text(text)
        result = _rust(root)
        assert result.returncode == 0, result.stderr
        payload = json.loads(result.stdout)
        assert payload == _expected(root)
        assert payload["machine"] == expected_machine
        assert payload["machine_source"] == expected_source


def test_validate_config_machine_overrides_match_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _root(tmp_path)
    config_path = root / ".wrkslots.yml"
    config_path.write_text(config_path.read_text().replace("machine: node-a\n", ""))

    monkeypatch.setenv("WRKSLOTS_MACHINE", "env-machine")
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)
    assert json.loads(result.stdout)["machine_source"] == "WRKSLOTS_MACHINE"

    result = _rust(root, machine="flag-machine")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, "flag-machine")
    assert json.loads(result.stdout)["machine_source"] == "--machine"


def test_validate_config_eden_mount_root_matches_python(tmp_path: Path) -> None:
    mount_root = tmp_path / "eden-mounts"
    root = _root(tmp_path, f"eden_mount_root: {mount_root}\n")
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["eden_mount_root"] == str(mount_root)
    config = wrkslots_cli._load_config(str(root), None)
    assert config.eden_mount_root == mount_root

    inside = _root(tmp_path / "inner", f"eden_mount_root: {tmp_path}/inner/project/mounts\n")
    refused = _rust(inside)
    assert refused.returncode != 0
    assert "eden_mount_root" in refused.stderr
    with pytest.raises(wrkslots_cli.StateError, match="eden_mount_root"):
        wrkslots_cli._load_config(str(inside), None)


def test_validate_config_kache_store_matches_python(tmp_path: Path) -> None:
    # #2946: kache_store is parsed as build_cache_root is, in both
    # editions: relative to the project root, ~ expanded, 'none' for
    # no store (the Rust payload keeps the off value, as it does for
    # build_cache_root), and a non-string refused by the same name.
    root = _root(tmp_path, 'kache: "opt-in"\nkache_store: stores/kache\n')
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert payload["kache"] == "opt-in"
    assert payload["kache_store"] == str(root / "stores" / "kache")
    assert wrkslots_cli._load_config(str(root), None).kache_store == (
        root / "stores" / "kache"
    )

    home = _root(tmp_path / "home", 'kache_store: "~/kache-store"\n')
    result = _rust(home)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["kache_store"] == str(Path.home() / "kache-store")
    assert wrkslots_cli._load_config(str(home), None).kache_store == (
        Path.home() / "kache-store"
    )

    none = _root(tmp_path / "none", 'kache: "opt-in"\nkache_store: "none"\n')
    result = _rust(none)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["kache_store"] == "none"
    assert wrkslots_cli._load_config(str(none), None).kache_store is None

    bad = _root(tmp_path / "bad", "kache_store: 3\n")
    refused = _rust(bad)
    assert refused.returncode != 0
    assert "configuration.kache_store must be a string" in refused.stderr
    with pytest.raises(
        wrkslots_cli.StateError, match=r"configuration\.kache_store must be a string"
    ):
        wrkslots_cli._load_config(str(bad), None)

    # Bound writable into every slot box, so empty, /, home, the
    # project and ancestors of project/control/slots refuse in both
    # editions, however spelled (control is the worktrees dir here).
    for name, value, fragment in (
        ("empty", '""', "configuration.kache_store must not be empty"),
        ("slash", '"/"', "must not be /, the home directory"),
        ("guarded-home", '"~"', "must not be /, the home directory"),
        ("dot", '"."', "must not be /, the home directory"),
        ("parent", '"stores/../.."', "must not be /, the home directory"),
        ("slots", "worktrees", "must not be /, the home directory"),
    ):
        guarded = _root(tmp_path / name, f"kache_store: {value}\n")
        refused = _rust(guarded)
        assert refused.returncode != 0, name
        assert fragment in refused.stderr, refused.stderr
        with pytest.raises(wrkslots_cli.StateError, match="kache_store"):
            wrkslots_cli._load_config(str(guarded), None)

    unit = _root(tmp_path / "unit", 'kache_daemon_unit: "kache-test.service"\n')
    result = _rust(unit)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["kache_daemon_unit"] == "kache-test.service"
    assert wrkslots_cli._load_config(str(unit), None).kache_daemon_unit == "kache-test.service"
    assert wrkslots_cli._load_config(str(root), None).kache_daemon_unit == (
        "kache-engine-449.service"
    )
    bad_unit = _root(tmp_path / "bad-unit", 'kache_daemon_unit: "../kache.service"\n')
    refused = _rust(bad_unit)
    assert refused.returncode != 0
    assert "configuration.kache_daemon_unit must be a .service unit name" in refused.stderr
    with pytest.raises(wrkslots_cli.StateError, match=r"kache_daemon_unit must be a \.service"):
        wrkslots_cli._load_config(str(bad_unit), None)


def test_validate_config_with_sections_matches_python(tmp_path: Path) -> None:
    root = _root(
        tmp_path,
        "identity: {name: Slot Bot, email: slot-bot@example.invalid}\n"
        "image: {backend: kernel, ceiling_bytes: 2147483648}\n"
        "sandbox: {isolation: cgroup, limits: {memory_max: 32G, tasks_max: 10}}\n"
        "post_provision_hooks: ['true', {command: 'true', slot_types: [validate, agent]}, {command: 'true'}]\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_validate_config_worktrees_image_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The first exercise of the non-null worktrees_image shape: the Rust
    # reader must accept mount_at and quota_mode (#1162) and print the
    # same resolved settings Python does. Python's loader would try to
    # mount the (missing) image on load; neutralise that side effect the
    # way the worktrees-image tests do.
    from wrkslots import worktreesimage

    monkeypatch.setattr(worktreesimage, "ensure_image_mounted", lambda *a: None)
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a: [])
    monkeypatch.setattr(
        worktreesimage, "current_state", lambda *a: worktreesimage.NOT_MOUNTED
    )
    root = _root(
        tmp_path,
        "worktrees_image: {path: wt.img, size_bytes: 2147483648, "
        "slot_quota_bytes: 67108864, mount_at: worktrees_dir, quota_mode: full}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


@pytest.mark.parametrize(
    ("extra", "fragment"),
    [
        ("unknown_key: 1\n", "invalid fields"),
        ("machine: 'bad name'\n", "invalid machine"),
        ("default_landed_ref: main\n", "invalid full default landed ref"),
        ("disk_advisory_bytes: 5\n", "must supply advisory"),
        ("sandbox: {isolation: namespace}\n", "namespace was renamed userns"),
        ("reclaimable_ignored_paths: ['../out']\n", "configuration.reclaimable_ignored_paths: cache glob must stay inside"),
        ("identity: Slot Bot\n", "configuration.identity must be a JSON object"),
        ("identity: {name: Slot Bot}\n", "configuration.identity has invalid fields: missing email"),
        ("identity: {name: Slot Bot, email: x@y, key: 1}\n", "configuration.identity has invalid fields: unknown key"),
        ("identity: {name: 'Bot <b>', email: x@y}\n", "configuration.identity.name must be"),
        ("identity: {name: ' Bot', email: x@y}\n", "configuration.identity.name must be"),
        ("identity: {name: Bot, email: 'a@b@c'}\n", "configuration.identity.email must be"),
        ("identity: {name: Bot, email: 'a b@c'}\n", "configuration.identity.email must be"),
        ("identity: {name: Bot, email: 7}\n", "configuration.identity.email must be a string"),
        (
            "post_provision_hooks: [{command: 'true', slot_types: [agnet]}]\n",
            "unknown slot type 'agnet'",
        ),
        (
            "post_provision_hooks: [{command: 'true', slot_types: []}]\n",
            "must name at least one slot type",
        ),
        (
            "post_provision_hooks: [{command: 'true', slot_types: [agent, agent]}]\n",
            "repeats 'agent'",
        ),
        (
            "post_provision_hooks: [{command: 'true', when: [agent]}]\n",
            "configuration.post_provision_hooks[0] has invalid fields: unknown when",
        ),
        (
            "post_provision_hooks: [{slot_types: [agent]}]\n",
            "configuration.post_provision_hooks[0] has invalid fields: missing command",
        ),
        (
            "post_provision_hooks: [7]\n",
            "configuration.post_provision_hooks[0] must be a JSON object",
        ),
        (
            "post_provision_hooks: [{command: 'true', slot_types: agent}]\n",
            "configuration.post_provision_hooks[0].slot_types must be a JSON array",
        ),
        (
            "post_provision_hooks: [{command: 'true', slot_types: [7]}]\n",
            "configuration.post_provision_hooks[0].slot_types[0] must be a string",
        ),
        (
            "post_provision_hooks: [{command: 'true', slot_types: null}]\n",
            "configuration.post_provision_hooks[0].slot_types must be a JSON array",
        ),
        ("post_provision_hooks: 'true'\n", "configuration.post_provision_hooks must be a JSON array"),
        ("harness_repo: harness\n", "requires configuration.product_repos"),
        ("product_repos: [product]\n", "requires configuration.harness_repo"),
        (
            "harness_repo: harness\nproduct_repos: [harness]\n",
            "as both harness and product",
        ),
        (
            "harness_repo: harness\nproduct_repos: []\n",
            "must name at least one product repo",
        ),
    ],
)
def test_validate_config_refusals_name_the_same_problem(tmp_path: Path, extra: str, fragment: str) -> None:
    root = _root(tmp_path)
    text = (root / ".wrkslots.yml").read_text()
    # Replace or append the offending key.
    lines = [line for line in text.splitlines() if not line.startswith(extra.split(":")[0] + ":")]
    (root / ".wrkslots.yml").write_text("\n".join(lines) + "\n" + extra)
    with pytest.raises(Exception) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


# #1109 wrkslots-config-forward-compat: ignorable_keys and min_wrkslots_version.


@pytest.fixture
def fresh_ignore_warnings(monkeypatch: pytest.MonkeyPatch) -> None:
    """Each test sees the one-per-process warning for every key it ignores."""

    monkeypatch.setattr(wrkslots_cli, "_WARNED_IGNORED_CONFIG_KEYS", set())


def _ignore_warning(root: Path, key: str) -> str:
    return (
        f"WARNING: wrkslots {wrkslots_version} ignores configuration key {key} in "
        f"{root / '.wrkslots.yml'}: it does not know the key, and ignorable_keys lists it"
    )


@pytest.mark.usefixtures("fresh_ignore_warnings")
def test_a_listed_unknown_key_is_ignored_with_a_warning_by_both(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _root(
        tmp_path,
        "ignorable_keys: [future_key, max_active_slots]\n"
        "future_key: {anything: [1, 2]}\n"
        "max_active_slots: 4\n"
        "min_wrkslots_version: 0.7.0\n",
    )
    expected = _expected(root)
    assert expected["max_active_slots"] == 4
    assert capsys.readouterr().err.splitlines() == [_ignore_warning(root, "future_key")]
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == expected
    assert result.stderr.splitlines() == [_ignore_warning(root, "future_key")]


@pytest.mark.usefixtures("fresh_ignore_warnings")
def test_an_older_reader_ignores_only_the_listed_key_it_does_not_know(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A reader from before ``identity`` (#1096), modelled by removing the key it knows."""

    monkeypatch.setattr(
        wrkslots_cli, "OPTIONAL_CONFIG_KEYS", wrkslots_cli.OPTIONAL_CONFIG_KEYS - {"identity"}
    )
    identity = "identity: {name: Slot Bot, email: slot-bot@example.invalid}\n"
    listed = _root(tmp_path / "listed", "ignorable_keys: [identity]\n" + identity)
    config = wrkslots_cli._load_config(str(listed), None)
    assert config.identity is None
    assert capsys.readouterr().err.splitlines() == [_ignore_warning(listed, "identity")]
    # The same file read by this build, which knows the key, uses it silently.
    monkeypatch.undo()
    monkeypatch.setattr(wrkslots_cli, "_WARNED_IGNORED_CONFIG_KEYS", set())
    assert wrkslots_cli._load_config(str(listed), None).identity is not None
    assert capsys.readouterr().err == ""

    monkeypatch.setattr(
        wrkslots_cli, "OPTIONAL_CONFIG_KEYS", wrkslots_cli.OPTIONAL_CONFIG_KEYS - {"identity"}
    )
    unlisted = _root(tmp_path / "unlisted", identity)
    with pytest.raises(wrkslots_cli.StateError, match="invalid fields: unknown identity"):
        wrkslots_cli._load_config(str(unlisted), None)


@pytest.mark.usefixtures("fresh_ignore_warnings")
@pytest.mark.parametrize(
    ("extra", "fragment"),
    [
        # A typo is never ignored, whatever ignorable_keys lists.
        (
            "ignorable_keys: [future_key]\nmax_active_slot: 3\n",
            "configuration has invalid fields: unknown max_active_slot",
        ),
        ("future_key: 1\n", "configuration has invalid fields: unknown future_key"),
        ("ignorable_keys: future_key\n", "configuration.ignorable_keys must be a list of key names"),
        ("ignorable_keys: [7]\n", "configuration.ignorable_keys must be a list of key names"),
        (
            "ignorable_keys: [Future-Key]\n",
            "configuration.ignorable_keys: invalid key name 'Future-Key'",
        ),
        (
            "ignorable_keys: [future_key, future_key]\n",
            "configuration.ignorable_keys must not contain duplicates",
        ),
        (
            "min_wrkslots_version: '1.0'\n",
            "configuration.min_wrkslots_version must be a version MAJOR.MINOR.PATCH",
        ),
        (
            "min_wrkslots_version: 01.0.0\n",
            "configuration.min_wrkslots_version must be a version MAJOR.MINOR.PATCH",
        ),
        ("min_wrkslots_version: 1\n", "configuration.min_wrkslots_version must be a string"),
    ],
)
def test_forward_compat_refusals_name_the_same_problem(
    tmp_path: Path, extra: str, fragment: str
) -> None:
    root = _root(tmp_path, extra)
    with pytest.raises(wrkslots_cli.StateError) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


@pytest.mark.usefixtures("fresh_ignore_warnings")
def test_a_newer_min_wrkslots_version_refuses_naming_both_versions(tmp_path: Path) -> None:
    """Checked before the keys, so an unknown key does not hide the version."""

    root = _root(tmp_path, "min_wrkslots_version: 99.0.0\nfuture_key: 1\n")
    message = (
        f"configuration {root / '.wrkslots.yml'} requires wrkslots 99.0.0 or later "
        f"(min_wrkslots_version); this is wrkslots {wrkslots_version}. Run a newer "
        "wrkslots for this project"
    )
    with pytest.raises(wrkslots_cli.StateError) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert str(caught.value) == message
    result = _rust(root)
    assert result.returncode == 1
    # The Rust edition names the same version as the Python package.
    assert message in result.stderr, result.stderr


def test_validate_config_reservation_image_matches_python(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The reservation_image shape (#2814 S1): the Rust reader accepts
    # the key and prints the same resolved settings Python does.
    # Python's loader would try to mount the (missing) image on load;
    # neutralise that side effect the way the worktrees-image test does.
    from wrkslots import worktreesimage

    monkeypatch.setattr(
        worktreesimage, "ensure_reservation_image_mounted", lambda *a: None
    )
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    root = _root(
        tmp_path,
        "reservation_image: {path: res.img, size_bytes: 2147483648, "
        "default_lane_bytes: 67108864, metadata_reserve_bytes: 33554432}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_validate_config_reservation_image_machines_unlisted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from wrkslots import worktreesimage

    monkeypatch.setattr(
        worktreesimage, "ensure_reservation_image_mounted", lambda *a: None
    )
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    root = _root(
        tmp_path,
        "reservation_image: {path: res.img, size_bytes: 2147483648, "
        "default_lane_bytes: 67108864, metadata_reserve_bytes: 33554432, "
        "machines: [other-host]}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


_RESERVATION = (
    "reservation_image: {path: res.img, size_bytes: 2147483648, "
    "default_lane_bytes: 67108864, metadata_reserve_bytes: 33554432}\n"
)


@pytest.mark.parametrize(
    ("extra", "fragment"),
    [
        (
            "reservation_image: {path: res.img, size_bytes: 2147483648}\n",
            "configuration.reservation_image.default_lane_bytes must be a positive integer",
        ),
        (
            "reservation_image: {path: res.img, size_bytes: 2147483648, "
            "default_lane_bytes: 2147483648, metadata_reserve_bytes: 1}\n",
            "exceeds size_bytes",
        ),
        (
            "reservation_image: {path: res.img, size_bytes: 2147483648, "
            "default_lane_bytes: 1, metadata_reserve_bytes: 1, fs: btrfs}\n",
            "configuration.reservation_image has unknown keys: fs",
        ),
        (
            "ignorable_keys: [reservation_image]\n" + _RESERVATION,
            "configuration.ignorable_keys must not list reservation_image",
        ),
        (
            _RESERVATION.replace("res.img", "worktrees/res.img"),
            "must live outside the slots directory",
        ),
        (
            _RESERVATION.replace("2147483648", "9223372036854775813"),
            "configuration.reservation_image.size_bytes must be an integer",
        ),
        (
            "worktrees_image: {path: wt.img, size_bytes: 2147483648, fs: 123}\n",
            "configuration.worktrees_image.fs must be one of btrfs, not 123",
        ),
        (
            "worktrees_image: {path: wt.img, size_bytes: 2147483648, mount: true}\n",
            "configuration.worktrees_image.mount must be one of kernel, auto, not True",
        ),
    ],
)
def test_reservation_config_refusals_match_python(
    tmp_path: Path, extra: str, fragment: str
) -> None:
    root = _root(tmp_path, extra)
    with pytest.raises(wrkslots_cli.StateError) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


def test_reservation_dangling_symlink_into_slots_refuses_in_both(
    tmp_path: Path,
) -> None:
    # Path.resolve follows a dangling link (#2814 review): the Rust
    # reader must not accept a path Python refuses.
    root = _root(tmp_path, _RESERVATION)
    (root / "res.img").symlink_to("worktrees/res.img")
    fragment = "must live outside the slots directory"
    with pytest.raises(wrkslots_cli.StateError) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


def _rust_verb(root: Path, *argv: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), *(str(root) if a == "{root}" else a for a in argv)],
        cwd=AU_ROOT,
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
        env={**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"},
    )


# One verb per family; cli.rs classification is exhaustive and the
# plumbing suite inventories every variant against it.
_RUST_WRITER_VERBS: list[tuple[str, ...]] = [
    ("ensure-states", "--root", "{root}"),
    ("worktrees-image-trim", "--root", "{root}"),
    ("worktrees-image-mount", "--root", "{root}"),
    ("shell-command", "--root", "{root}", "lane-a"),
    ("remove", "lane-a", "--coordinator-pid", "1", "--expected-generation", "1",
     "--root", "{root}"),
    ("freeze", "--root", "{root}", "set", "reason"),
    ("config", "convert", "--to", "yaml", "--root", "{root}"),
]


def _tree(root: Path) -> dict[str, bytes | None]:
    return {
        str(path.relative_to(root)): (
            None if path.is_dir() and not path.is_symlink() else path.read_bytes()
        )
        for path in sorted(root.rglob("*"))
    }


def test_rust_writers_refuse_reservation_configured(tmp_path: Path) -> None:
    root = _root(tmp_path, _RESERVATION)
    before = _tree(root)
    for argv in _RUST_WRITER_VERBS:
        result = _rust_verb(root, *argv)
        assert result.returncode != 0, argv
        assert "reservation-image-rust-refused" in result.stderr, (argv, result.stderr)
    assert _tree(root) == before  # nothing written anywhere in the project
    assert _rust(root).returncode == 0  # readers keep working


@pytest.mark.parametrize("kind", ["broken-symlink", "symlink", "directory"])
def test_rust_writers_refuse_non_regular_reservation_records(
    tmp_path: Path, kind: str
) -> None:
    root = _root(tmp_path)
    path = root / "worktrees" / "reservations" / "bind-records.json"
    path.parent.mkdir()
    if kind == "directory":
        path.mkdir()
    elif kind == "broken-symlink":
        path.symlink_to(tmp_path / "missing.json")
    else:
        real = tmp_path / "real.json"
        real.write_text('{"binds": {}}', encoding="utf-8")
        path.symlink_to(real)
    result = _rust_verb(root, "ensure-states", "--root", "{root}")
    assert result.returncode != 0
    assert "reservation-image-rust-refused" in result.stderr, result.stderr


@pytest.mark.parametrize(
    "records",
    [
        '{"binds": {"lane-a": {"subvolume": "lane-a"}}}',
        "{not json",
        '{"binds": {}, "extra": 1}',  # malformed in Python, not no records
    ],
)
def test_rust_writers_refuse_reservation_records_without_key(
    tmp_path: Path, records: str
) -> None:
    root = _root(tmp_path)
    path = root / "worktrees" / "reservations" / "bind-records.json"
    # _root's nested control is worktrees/ itself.
    path.parent.mkdir()
    path.write_text(records, encoding="utf-8")
    for argv in _RUST_WRITER_VERBS:
        result = _rust_verb(root, *argv)
        assert result.returncode != 0, argv
        assert "reservation-image-rust-refused" in result.stderr, (argv, result.stderr)
    assert _rust(root).returncode == 0


def test_rust_writers_refuse_reservation_sidecars_without_key(tmp_path: Path) -> None:
    # S2: sidecars are Python-only state, so one on disk gates Rust
    # writers even with no key and no bind records; readers keep working.
    root = _root(tmp_path)
    sidecars = root / "worktrees" / "reservations" / "sidecars"
    sidecars.mkdir(parents=True)
    (sidecars / ".tmp-torn").write_text("{}", encoding="utf-8")
    assert "reservation-image-rust-refused" not in _rust_verb(
        root, "ensure-states", "--root", "{root}"
    ).stderr
    (sidecars / ("a" * 32 + ".json")).write_text("{}", encoding="utf-8")
    for argv in _RUST_WRITER_VERBS:
        result = _rust_verb(root, *argv)
        assert result.returncode != 0, argv
        assert "reservation-image-rust-refused" in result.stderr, (argv, result.stderr)
        assert "sidecar" in result.stderr
    assert _rust(root).returncode == 0


def test_rust_refuses_reservation_image_command(tmp_path: Path) -> None:
    root = _root(tmp_path, _RESERVATION)
    for action in ("create", "status"):
        result = _rust_verb(root, "reservation-image", action)
        assert result.returncode != 0
        assert "stays with the Python edition" in result.stderr, result.stderr


def test_validate_config_worktrees_image_machines_listed(tmp_path: Path) -> None:
    root = _root(
        tmp_path,
        "worktrees_image: {path: wt.img, size_bytes: 2147483648, machines: [node-a]}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


def test_validate_config_worktrees_image_machines_unlisted(tmp_path: Path) -> None:
    root = _root(
        tmp_path,
        "worktrees_image: {path: wt.img, size_bytes: 2147483648, machines: [other-host]}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)


@pytest.mark.parametrize(
    "machines",
    ["[]", "[node-a, node-a]", "[7]", "['']"],
)
def test_validate_config_worktrees_image_machines_invalid(
    tmp_path: Path, machines: str
) -> None:
    root = _root(
        tmp_path,
        f"worktrees_image: {{path: wt.img, size_bytes: 2147483648, machines: {machines}}}\n",
    )
    with pytest.raises(Exception) as caught:
        wrkslots_cli._load_config(str(root), None)
    fragment = "configuration.worktrees_image.machines must be a non-empty list"
    assert fragment in str(caught.value)
    result = _rust(root)
    assert result.returncode == 1
    assert fragment in result.stderr


def test_validate_config_in_image_mounts_match_python(tmp_path: Path) -> None:
    mount_root = tmp_path / "project" / "worktrees" / ".slots-image" / "eden-mounts"
    root = _root(
        tmp_path,
        "worktrees_image:\n"
        "  path: worktrees.img\n"
        "  size_bytes: 2147483648\n"
        "eden_in_image_mounts: true\n"
        "eden_mount_protocol: nfs\n"
        f"eden_mount_root: {mount_root}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert payload["eden_mount_root"] == str(mount_root)
    assert payload["eden_in_image_mounts"] is True
    assert payload["eden_mount_protocol"] == "nfs"
    config = wrkslots_cli._load_config(str(root), None)
    assert config.eden_mount_root == mount_root
    assert config.eden_in_image_mounts
    assert config.eden_mount_protocol == "nfs"

    no_image = _root(tmp_path / "noimg", "eden_in_image_mounts: true\n")
    refused = _rust(no_image)
    assert refused.returncode != 0
    assert "requires worktrees_image" in refused.stderr
    with pytest.raises(wrkslots_cli.StateError, match="requires worktrees_image"):
        wrkslots_cli._load_config(str(no_image), None)


# #2698 wrkslots-configurable-validate-root: configured root, refusal
# precedence (combination, then Eden, then validate_root, then kache),
# and the cache guards. The in-image Eden root without validate_root is
# already covered by test_validate_config_in_image_mounts_match_python.


def _refused_by_both(root: Path, fragment: str, absent: str = "") -> None:
    with pytest.raises(wrkslots_cli.StateError) as caught:
        wrkslots_cli._load_config(str(root), None)
    assert fragment in str(caught.value), str(caught.value)
    if absent:
        assert absent not in str(caught.value), str(caught.value)
    result = _rust(root)
    assert result.returncode != 0, result.stdout
    assert fragment in result.stderr, result.stderr
    if absent:
        assert absent not in result.stderr, result.stderr


def _validate_root_extra(scratch: Path, eden: Path) -> str:
    # Eden is always explicit: the default lives under the real home
    # directory, which a temporary fixture must neither depend on nor
    # accidentally overlap.
    return (
        f"validate_root: {scratch}\n"
        f"min_wrkslots_version: {wrkslots_cli.VALIDATE_ROOT_MIN_VERSION}\n"
        f"eden_mount_root: {eden}\n"
    )


def test_validate_config_validate_root_matches_python(tmp_path: Path) -> None:
    tmp_path = tmp_path.resolve()  # the root must not resolve through a symlink
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    root = _root(tmp_path, _validate_root_extra(scratch, tmp_path / "eden-mounts"))
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["validate_root"] == str(scratch)
    assert wrkslots_cli._load_config(str(root), None).validate_root == scratch

    # Without the version floor an older reader would load the scratch
    # rows this key creates, so both editions refuse by name.
    unfloored = tmp_path / "unfloored"
    root = _root(
        unfloored,
        f"validate_root: {scratch}\neden_mount_root: {tmp_path / 'eden-mounts'}\n",
    )
    _refused_by_both(
        root,
        "configuration.validate_root requires min_wrkslots_version "
        f"{wrkslots_cli.VALIDATE_ROOT_MIN_VERSION} or later",
    )


def test_validate_config_validate_root_refusal_precedence(tmp_path: Path) -> None:
    tmp_path = tmp_path.resolve()
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    floor = f"min_wrkslots_version: {wrkslots_cli.VALIDATE_ROOT_MIN_VERSION}\n"

    # The worktrees-image combination refuses first: a malformed
    # (relative) Eden root must not hide it behind an Eden error.
    root = _root(
        tmp_path / "combination",
        f"validate_root: {scratch}\n"
        + floor
        + "worktrees_image: {path: wt.img, size_bytes: 2147483648}\n"
        + "eden_mount_root: relative/mounts\n",
    )
    _refused_by_both(
        root,
        "configuration.validate_root cannot combine with "
        "configuration.worktrees_image",
        absent="configuration.eden_mount_root must be",
    )

    # Without an image the Eden root is resolved before validate_root,
    # so its malformation wins over a relative validate_root.
    root = _root(
        tmp_path / "eden-first",
        "validate_root: relative/scratch\n" + floor + "eden_mount_root: relative/mounts\n",
    )
    _refused_by_both(
        root,
        "configuration.eden_mount_root must be a canonical absolute path",
        absent="configuration.validate_root must be",
    )

    # And validate_root precedes kache_store, whose ancestor guard
    # needs the validated root: a relative root wins over a store
    # that would itself refuse.
    root = _root(
        tmp_path / "validate-before-kache",
        "validate_root: relative/scratch\n"
        + floor
        + f"eden_mount_root: {tmp_path / 'eden-mounts'}\n"
        + 'kache_store: "/"\n',
    )
    _refused_by_both(
        root,
        "configuration.validate_root must be a canonical absolute path",
        absent="configuration.kache_store",
    )


def test_validate_config_validate_root_eden_overlap_refused_by_both(
    tmp_path: Path,
) -> None:
    tmp_path = tmp_path.resolve()
    for name, scratch, eden in (
        # Eden mounts inside the validation root, and the validation
        # root inside the Eden mounts: overlap either way.
        ("eden-inside", tmp_path / "eden-inside/shared", tmp_path / "eden-inside/shared/mounts"),
        ("scratch-inside", tmp_path / "scratch-inside/shared/scratch", tmp_path / "scratch-inside/shared"),
    ):
        scratch.mkdir(parents=True)
        root = _root(tmp_path / name, _validate_root_extra(scratch, eden))
        _refused_by_both(
            root, "configuration.validate_root must not overlap the Eden mount root"
        )


def test_validate_config_kache_store_guards_validate_root(tmp_path: Path) -> None:
    tmp_path = tmp_path.resolve()
    # The store parent holds only the scratch root -- never the project
    # or the home directory -- so the ancestor case can refuse only for
    # validate_root.
    for name, store in (
        ("equal", "scratch-parent/scratch-root"),
        ("ancestor", "scratch-parent"),
    ):
        base = tmp_path / name
        scratch = base / "scratch-parent" / "scratch-root"
        scratch.mkdir(parents=True)
        root = _root(
            base,
            _validate_root_extra(scratch, base / "eden-mounts")
            + f"kache_store: {base / store}\n",
        )
        _refused_by_both(
            root,
            "configuration.kache_store must not be /, the home directory",
        )

    # A store inside the validation root exposes only itself.
    base = tmp_path / "inside"
    scratch = base / "scratch-parent" / "scratch-root"
    scratch.mkdir(parents=True)
    root = _root(
        base,
        _validate_root_extra(scratch, base / "eden-mounts")
        + f"kache_store: {scratch / 'kache-store'}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["kache_store"] == str(scratch / "kache-store")
    assert wrkslots_cli._load_config(str(root), None).kache_store == scratch / "kache-store"

    # Decision (#2698): build_cache_root gets no such guard, because
    # only <base>/<project>/<slot> is ever used or bound, so a base
    # above the validation root hands a box no sibling slots.
    base = tmp_path / "cache-ancestor"
    scratch = base / "scratch-parent" / "scratch-root"
    scratch.mkdir(parents=True)
    root = _root(
        base,
        _validate_root_extra(scratch, base / "eden-mounts")
        + f"build_cache_root: {base / 'scratch-parent'}\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["build_cache_root"] == str(base / "scratch-parent")
    assert wrkslots_cli._load_config(str(root), None).build_cache_root == (
        base / "scratch-parent"
    )


def test_validate_config_pre_remove_hooks_matches_python(tmp_path: Path) -> None:
    root = _root(
        tmp_path,
        "pre_remove_hooks:\n"
        "  - ./preserve-logs.sh\n"
        "  - command: ./check-before-remove.sh\n"
        "    slot_types:\n"
        "      - agent\n",
    )
    result = _rust(root)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root)
