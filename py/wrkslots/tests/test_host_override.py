"""Untracked per-host configuration (#3081 wrkslots-host-override).

The tracked file holds the shared defaults and
``.wrkslots.local.yml`` deep-merges the evidenced host keys only:
machine, the Eden mount root and cap, the worktrees-image host list,
and the CPU quota prefixes. Absent is the historical behaviour,
shared and unknown keys refuse by dotted name, and status and
doctor name the file and its keys.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli


@pytest.fixture(autouse=True)
def no_machine_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("WRKSLOTS_MACHINE", raising=False)


def _root(tmp_path: Path, extra: str = "", *, floor: str | None = "0.13.0") -> Path:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        + (f"min_wrkslots_version: {floor}\n" if floor is not None else "")
        + "machine: shared\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        + extra
    )
    return root


def _local(root: Path, text: str) -> Path:
    path = root / ".wrkslots.local.yml"
    path.write_text(text)
    return path


def _load(root: Path, machine: str | None = None) -> cli.Config:
    return cli._load_config(
        str(root), machine, mount_images=False, establish_binds=False
    )


def _registry(root: Path, machine: str = "shared") -> None:
    control = root / "worktrees"
    (control / f"ACTIVE.{machine}.json").write_text(
        json.dumps({"schema": 2, "machine": machine, "revision": 0, "slots": []})
    )
    (control / f"ARCHIVED.{machine}.json").write_text(
        json.dumps({"schema": 2, "machine": machine, "revision": 0, "records": []})
    )


def _git(cwd: Path, *args: str) -> None:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=wrkslots test",
            "-c",
            "user.email=wrkslots@example.invalid",
            *args,
        ],
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
        env=env,
    )


def test_absent_override_is_the_historical_load(tmp_path: Path) -> None:
    root = _root(tmp_path, "eden_host_cap: 2\n")
    config, sha256 = cli._load_config_with_sha(str(root), None)
    assert config.local_config_path is None
    assert config.local_config_keys == ()
    assert config.eden_host_cap == 2
    assert config.machine_source == "configuration.machine"
    # The coherence hash is the tracked bytes alone, byte for byte.
    assert sha256 == hashlib.sha256((root / ".wrkslots.yml").read_bytes()).hexdigest()
    assert cli._current_config_sha256(config) == sha256
    assert cli._local_override_field(config) == {}
    assert cli._local_override_line(config) is None


def test_host_keys_deep_merge_and_lists_replace(tmp_path: Path) -> None:
    shared_mounts = tmp_path / "shared-mounts"
    local_mounts = tmp_path / "local-mounts"
    root = _root(
        tmp_path,
        "eden_host_cap: 2\n"
        f"eden_mount_root: {shared_mounts}\n"
        "sandbox:\n"
        "  limits:\n"
        "    memory_max: 32G\n"
        "    cpu_quota: 400%\n"
        "    slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 800%}]\n"
        "worktrees_image:\n"
        "  path: worktrees.img\n"
        "  size_bytes: 1073741824\n"
        "  machines: [shared]\n",
    )
    tracked = (root / ".wrkslots.yml").read_bytes()
    path = _local(
        root,
        "machine: node-a\n"
        "eden_host_cap: 9\n"
        f"eden_mount_root: {local_mounts}\n"
        "sandbox:\n"
        "  limits:\n"
        "    slot_cpu_quotas:\n"
        "      - {slot_prefix: wide, cpu_quota: 1600%}\n"
        "      - {slot_prefix: tiny, cpu_quota: 100%}\n"
        "worktrees_image: {machines: [node-a]}\n",
    )
    config = _load(root)
    assert config.machine == "node-a"
    assert config.machine_source == ".wrkslots.local.yml machine"
    assert config.eden_host_cap == 9
    assert config.eden_mount_root == local_mounts
    # The mappings merged: tracked limits and image fields stand,
    # and each allowlisted list replaced rather than appended.
    assert config.sandbox_settings.limits.memory_max == "32G"
    assert config.sandbox_settings.limits.cpu_quota == "400%"
    assert config.sandbox_settings.limits.slot_cpu_quotas == (
        ("wide", "1600%"),
        ("tiny", "100%"),
    )
    assert config.worktrees_image is not None
    assert config.worktrees_image.relative_path == "worktrees.img"
    assert config.worktrees_image.size_bytes == 1073741824
    assert config.worktrees_image.machines == ("node-a",)
    assert config.local_config_path == path.resolve().parent / path.name
    assert config.local_config_keys == cli.LOCAL_OVERRIDE_KEYS
    assert (root / ".wrkslots.yml").read_bytes() == tracked
    # A flag still wins over the host file, as over the tracked one.
    flagged = _load(root, "flag-host")
    assert (flagged.machine, flagged.machine_source) == ("flag-host", "--machine")
    assert flagged.worktrees_image is None
    assert flagged.worktrees_image_skipped is not None


@pytest.mark.parametrize(
    ("text", "named"),
    [
        ("worktrees_dir: elsewhere\n", "worktrees_dir"),
        ("default_remote: other\n", "default_remote"),
        ("min_wrkslots_version: 0.13.0\n", "min_wrkslots_version"),
        ("ignorable_keys: [eden_host_cap]\n", "ignorable_keys"),
        ("reservation_image: {machines: [node-a]}\n", "reservation_image"),
        ("eden_host_capp: 9\n", "eden_host_capp"),
        ("sandbox: {read_write: [/scratch]}\n", "sandbox.read_write"),
        ("sandbox: {limits: {cpu_quota: 900%}}\n", "sandbox.limits.cpu_quota"),
        ("worktrees_image: {path: other.img}\n", "worktrees_image.path"),
        ("worktrees_image: {mount_at: binds, path: x}\n", "mount_at, "),
    ],
)
def test_shared_and_unknown_keys_refuse_by_name(
    tmp_path: Path, text: str, named: str
) -> None:
    root = _root(tmp_path)
    _local(root, text)
    with pytest.raises(cli.StateError) as refused:
        _load(root)
    assert "may not set" in str(refused.value)
    assert named in str(refused.value)
    assert "sandbox.limits.slot_cpu_quotas" in str(refused.value)


@pytest.mark.parametrize("floor", [None, "0.12.6"])
def test_override_requires_the_tracked_version_floor(
    tmp_path: Path, floor: str | None
) -> None:
    # An older reader ignores the file outright; the floor is what
    # makes it refuse instead of acting on the shared defaults.
    # 0.12.6 shipped without the override, so the floor is the
    # version that ships it, never an earlier one that reader meets.
    root = _root(tmp_path, floor=floor)
    _local(root, "eden_host_cap: 9\n")
    with pytest.raises(cli.StateError, match=r"min_wrkslots_version 0\.13\.0"):
        _load(root)


def test_malformed_override_refuses_by_file(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(root, "")
    with pytest.raises(cli.StateError, match="local configuration override must be a mapping"):
        _load(root)
    _local(root, "sandbox: 3\n")
    with pytest.raises(cli.StateError, match="sandbox must be a mapping"):
        _load(root)
    _local(root, "eden_host_cap: 9\neden_host_cap: 10\n")
    with pytest.raises(cli.StateError, match="local configuration override is malformed"):
        _load(root)


def test_override_is_never_a_symlink(tmp_path: Path) -> None:
    root = _root(tmp_path)
    elsewhere = tmp_path / "elsewhere.yml"
    elsewhere.write_text("eden_host_cap: 9\n")
    (root / ".wrkslots.local.yml").symlink_to(elsewhere)
    with pytest.raises(cli.StateError, match="must not be a symlink"):
        _load(root)


def test_tracked_or_staged_override_refuses(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(root, "eden_host_cap: 9\n")
    _git(root, "init", "-q")
    assert _load(root).eden_host_cap == 9  # untracked in a repository
    _git(root, "add", "-f", ".wrkslots.local.yml")
    with pytest.raises(cli.StateError, match="tracked or staged in Git"):
        _load(root)
    _git(root, "commit", "-q", "-m", "host file, by mistake")
    with pytest.raises(cli.StateError, match=r"git rm --cached \.wrkslots\.local\.yml"):
        _load(root)
    # The index is the criterion: removing it there releases the
    # file at once, before that removal is committed.
    _git(root, "rm", "-q", "--cached", ".wrkslots.local.yml")
    assert _load(root).eden_host_cap == 9
    _git(root, "add", "-N", "-f", ".wrkslots.local.yml")
    with pytest.raises(cli.StateError, match="tracked or staged in Git"):
        _load(root)


def test_override_staged_from_a_repository_above_refuses(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(root, "eden_host_cap: 9\n")
    _git(tmp_path, "init", "-q")
    _git(tmp_path, "add", "-f", "project/.wrkslots.local.yml")
    with pytest.raises(cli.StateError, match="tracked or staged in Git"):
        _load(root)


@pytest.mark.parametrize("marker", ["empty", "junk"])
def test_indeterminate_git_refuses_the_override(tmp_path: Path, marker: str) -> None:
    # An empty marker makes Git deny the repository above it, a junk
    # one makes it fail: neither proves the file untracked.
    root = _root(tmp_path)
    _local(root, "eden_host_cap: 9\n")
    if marker == "empty":
        (root / ".git").mkdir()
    else:
        (root / ".git").write_text("junk\n")
    with pytest.raises(cli.StateError, match="cannot determine whether"):
        _load(root)


def test_override_must_be_a_regular_file(tmp_path: Path) -> None:
    root = _root(tmp_path)
    path = _local(root, "eden_host_cap: 9\n")
    config = _load(root)
    path.unlink()
    os.mkfifo(path)
    with pytest.raises(cli.StateError, match="is not a regular file"):
        _load(root)
    # The coherence hash refuses the FIFO too, never waiting on it.
    assert cli._current_config_sha256(config) is None
    path.unlink()
    path.mkdir()
    with pytest.raises(cli.StateError, match="is not a regular file"):
        _load(root)


def test_environment_machine_wins_over_the_override(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _root(tmp_path)
    _local(root, "machine: node-a\neden_host_cap: 9\n")
    monkeypatch.setenv("WRKSLOTS_MACHINE", "env-host")
    config = _load(root)
    assert (config.machine, config.machine_source) == ("env-host", "WRKSLOTS_MACHINE")
    assert config.eden_host_cap == 9


def test_tracked_section_must_be_a_mapping_to_merge(tmp_path: Path) -> None:
    root = _root(tmp_path, "sandbox: 3\n")
    _local(root, "sandbox: {limits: {slot_cpu_quotas: []}}\n")
    with pytest.raises(cli.StateError, match=r"configuration\.sandbox must be a mapping"):
        _load(root)


@pytest.mark.parametrize(
    "text",
    [
        "eden_host_cap: 0\n",
        "machine: 'not a name'\n",
        "sandbox: {limits: {slot_cpu_quotas: [{slot_prefix: wide}]}}\n",
        "worktrees_image: {machines: [node-a]}\n",
    ],
)
def test_override_values_take_the_ordinary_validation(
    tmp_path: Path, text: str
) -> None:
    # The last case has no tracked image section: the host list alone
    # cannot invent the image it would scope.
    root = _root(tmp_path)
    _local(root, text)
    with pytest.raises((cli.StateError, cli.Refusal)):
        _load(root)


def test_empty_override_is_named_with_no_keys(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(root, "{}\n")
    config = _load(root)
    assert config.local_config_keys == ()
    assert cli._local_override_line(config) is not None
    assert str(cli._local_override_line(config)).endswith("keys=-")


def test_coherence_hash_covers_both_files(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(root, "eden_host_cap: 9\n")
    config, sha256 = cli._load_config_with_sha(str(root), None)
    assert cli._current_config_sha256(config) == sha256
    identity = cli._registry_identity(config)
    _local(root, "eden_host_cap: 9\n# same value, other bytes\n")
    assert cli._current_config_sha256(config) != sha256
    assert cli._registry_identity(config).config_sha256 != identity.config_sha256
    (root / ".wrkslots.local.yml").unlink()
    assert cli._current_config_sha256(config) == hashlib.sha256(
        (root / ".wrkslots.yml").read_bytes()
    ).hexdigest()


def test_mutation_reload_sees_a_changed_or_new_override(tmp_path: Path) -> None:
    root = _root(tmp_path)
    config = _load(root)
    _local(root, "eden_host_cap: 9\n")
    with pytest.raises(cli.Refusal, match="configuration changed"), cli._mutation_locks(
        config, 5
    ):
        pass
    changed = _load(root)
    _local(root, "eden_host_cap: 10\n")
    with pytest.raises(cli.Refusal, match="configuration changed"), cli._mutation_locks(
        changed, 5
    ):
        pass


def test_config_writers_never_bake_the_override_in(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _local(
        root,
        "machine: node-a\neden_host_cap: 9\n"
        "sandbox: {limits: {slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 1600%}]}}\n",
    )
    assert cli.main(["--project-root", str(root), "config", "convert", "--to", "json"]) == 0
    tracked = cast(dict[str, object], json.loads((root / ".wrkslots.yml").read_text()))
    assert tracked["machine"] == "shared"
    assert "eden_host_cap" not in tracked
    assert "sandbox" not in tracked
    assert _load(root).eden_host_cap == 9


def test_status_and_doctor_name_the_override(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _root(tmp_path)
    _registry(root)
    path = _local(root, "eden_host_cap: 9\nsandbox: {limits: {slot_cpu_quotas: []}}\n")
    expected = {
        "path": str(path.resolve().parent / path.name),
        "keys": ["eden_host_cap", "sandbox.limits.slot_cpu_quotas"],
    }
    line = (
        f"local-override: {expected['path']} "
        "keys=eden_host_cap,sandbox.limits.slot_cpu_quotas"
    )
    for args in (
        ["status", "--format", "json"],
        ["doctor", "--format", "json"],
        ["doctor", "--quick", "--format", "json"],
    ):
        assert cli.main(["--project-root", str(root), *args]) == 0
        assert json.loads(capsys.readouterr().out)["local_override"] == expected
    for args in (["status"], ["doctor"], ["doctor", "--quick"]):
        assert cli.main(["--project-root", str(root), *args]) == 0
        assert line in capsys.readouterr().out.splitlines()


def test_absent_override_adds_no_status_or_doctor_field(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _root(tmp_path)
    _registry(root)
    for args in (
        ["status", "--format", "json"],
        ["doctor", "--format", "json"],
        ["doctor", "--quick", "--format", "json"],
    ):
        assert cli.main(["--project-root", str(root), *args]) == 0
        assert "local_override" not in json.loads(capsys.readouterr().out)
    for args in (["status"], ["doctor"], ["doctor", "--quick"]):
        assert cli.main(["--project-root", str(root), *args]) == 0
        assert "local-override:" not in capsys.readouterr().out
