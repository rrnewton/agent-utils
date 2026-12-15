"""Differential: the host override in Rust (#3081 wrkslots-host-override).

The Python loader in ``test_host_override`` is the oracle: the Rust
edition must deep-merge the same allowlisted keys, refuse shared and
unknown keys and a missing version floor with the same message, name
the file and its keys in status and doctor, and show the merged CPU
quota prefixes in ``sandbox show-config``.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
from pathlib import Path

import pytest
from wrkslots import cli, imagecmd

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_host_override import _git, _local, _registry, _root


AU_ROOT = Path(__file__).resolve().parents[3]


@pytest.fixture(autouse=True)
def no_machine_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("WRKSLOTS_MACHINE", raising=False)


def _rust(root: Path, command: str, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env.pop("WRKSLOTS_MACHINE", None)
    return subprocess.run(
        [str(rust_wrkslotsd()), command, "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def test_validate_config_deep_merges_the_host_keys(tmp_path: Path) -> None:
    mounts = tmp_path / "local-mounts"
    root = _root(
        tmp_path,
        "eden_host_cap: 2\n"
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
    path = _local(
        root,
        "machine: node-a\n"
        "eden_host_cap: 9\n"
        f"eden_mount_root: {mounts}\n"
        "sandbox: {limits: {slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 1600%}]}}\n"
        "worktrees_image: {machines: [node-a]}\n",
    )
    result = _rust(root, "validate-config")
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert payload["machine"] == "node-a"
    assert payload["machine_source"] == ".wrkslots.local.yml machine"
    assert payload["eden_host_cap"] == 9
    assert payload["eden_mount_root"] == str(mounts)
    assert payload["sandbox"]["limits"]["memory_max"] == "32G"
    assert payload["sandbox"]["limits"]["cpu_quota"] == "400%"
    assert payload["sandbox"]["limits"]["slot_cpu_quotas"] == [
        {"slot_prefix": "wide", "cpu_quota": "1600%"}
    ]
    assert payload["worktrees_image"]["path"] == "worktrees.img"
    assert payload["worktrees_image"]["machines"] == ["node-a"]
    assert payload["local_override"] == {
        "path": str(path.resolve().parent / path.name),
        "keys": list(cli.LOCAL_OVERRIDE_KEYS),
    }


def test_absent_override_adds_no_payload_field(tmp_path: Path) -> None:
    root = _root(tmp_path)
    result = _rust(root, "validate-config")
    assert result.returncode == 0, result.stderr
    assert "local_override" not in json.loads(result.stdout)


@pytest.mark.parametrize(
    ("floor", "text"),
    [
        ("0.13.0", "worktrees_dir: elsewhere\n"),
        ("0.13.0", "sandbox: {limits: {cpu_quota: 900%}}\n"),
        ("0.13.0", "eden_host_capp: 9\n"),
        ("0.12.6", "eden_host_cap: 9\n"),
        (None, "eden_host_cap: 9\n"),
    ],
)
def test_refusals_match_python(tmp_path: Path, floor: str | None, text: str) -> None:
    root = _root(tmp_path, floor=floor)
    _local(root, text)
    with pytest.raises(cli.StateError) as caught:
        cli._load_config(str(root), None)
    result = _rust(root, "validate-config")
    assert result.returncode == 1
    assert str(caught.value) in result.stderr


def _refusal_matches_python(root: Path) -> None:
    with pytest.raises(cli.StateError) as caught:
        cli._load_config(str(root), None)
    result = _rust(root, "validate-config")
    assert result.returncode == 1
    assert str(caught.value) in result.stderr


def test_tracked_and_nonregular_refusals_match_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    path = _local(root, "eden_host_cap: 9\n")
    _git(root, "init", "-q")
    _git(root, "add", "-f", ".wrkslots.local.yml")
    _refusal_matches_python(root)
    _git(root, "commit", "-q", "-m", "host file, by mistake")
    _refusal_matches_python(root)
    # The index releases it at once, before that removal is committed.
    _git(root, "rm", "-q", "--cached", ".wrkslots.local.yml")
    result = _rust(root, "validate-config")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["eden_host_cap"] == 9
    path.unlink()
    os.mkfifo(path)
    _refusal_matches_python(root)
    # An empty marker makes Git deny a repository: indeterminate,
    # never proof the file is untracked.
    bad = _root(tmp_path / "bad")
    _local(bad, "eden_host_cap: 9\n")
    (bad / ".git").mkdir()
    _refusal_matches_python(bad)


def test_status_and_doctor_name_the_override(tmp_path: Path) -> None:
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
    for command, args in (
        ("status-text", ("--format", "json")),
        ("doctor-text", ("--format", "json")),
        ("doctor-text", ("--quick", "--format", "json")),
    ):
        result = _rust(root, command, *args)
        assert result.returncode == 0, result.stderr
        assert json.loads(result.stdout)["local_override"] == expected
    for command, human_args in (
        ("status-text", ()),
        ("doctor-text", ()),
        ("doctor-text", ("--quick",)),
    ):
        result = _rust(root, command, *human_args)
        assert result.returncode == 0, result.stderr
        assert line in result.stdout.splitlines()


def test_sandbox_show_config_shows_the_merged_quotas(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _root(
        tmp_path,
        "sandbox:\n  limits:\n    cpu_quota: 400%\n"
        "    slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 800%}]\n",
    )
    _local(
        root,
        "sandbox: {limits: {slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 1600%}]}}\n",
    )
    args = argparse.Namespace(project_root=str(root), machine=None)
    assert imagecmd._cmd_sandbox_show(args) == 0
    expected = capsys.readouterr().out
    env = {**os.environ, "WRKSLOTS_PYCOMPAT": "1"}
    env.pop("WRKSLOTS_MACHINE", None)
    result = subprocess.run(
        [str(rust_wrkslotsd()), "sandbox", "show-config"],
        cwd=root, capture_output=True, text=True, check=False, timeout=900, env=env,
    )
    assert (result.returncode, result.stdout) == (0, expected)
    assert "1600%" in expected
