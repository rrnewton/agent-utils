"""#2659 wrkslots-image-status-btrfs-path: admin tools are found outside a service's PATH.

``agentctl restore`` runs ``wrkslots image status`` from a service unit whose PATH lacks the sbin
directories. The status report's unprivileged quota probe (``btrfs inspect-internal dump-super``)
then died with ``FileNotFoundError: 'btrfs'``, and the restore report showed that step as failed.
An unprivileged sbin tool (btrfs, mkfs.ext4, e2fsck, resize2fs) is now resolved through PATH first,
then ``/usr/sbin``, then ``/sbin``; every other program runs by the name it was given. Privileged
commands keep the bare name: ``sudo`` resolves it through its own secure path, and their command
lines stay exactly as before. A tool found nowhere still fails, naming every place searched, except
in the qgroup telemetry, which reads it as unavailable.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from wrkslots import slotimage, worktreesimage
from wrkslots.tests.test_worktrees_image import _direct_config, _entry


def _tool(directory: Path, name: str, body: str = "exit 0") -> Path:
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / name
    path.write_text(f"#!/bin/sh\n{body}\n")
    path.chmod(0o755)
    return path


@pytest.fixture()
def bare_path(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Path, Path, Path]:
    """PATH holds one empty directory; the sbin fallbacks are two scratch directories."""

    on_path, usr_sbin, sbin = tmp_path / "bin", tmp_path / "usr-sbin", tmp_path / "sbin"
    for directory in (on_path, usr_sbin, sbin):
        directory.mkdir()
    monkeypatch.setenv("PATH", str(on_path))
    # raising=False: on a wrkslots without the fallbacks the tests fail on the behaviour itself.
    monkeypatch.setattr(slotimage, "_ADMIN_TOOL_FALLBACK_DIRS", (usr_sbin, sbin), raising=False)
    return on_path, usr_sbin, sbin


def test_an_admin_tool_resolves_through_path_then_usr_sbin_then_sbin(
    bare_path: tuple[Path, Path, Path],
) -> None:
    on_path, usr_sbin, sbin = bare_path
    in_sbin = _tool(sbin, "probe-tool")
    assert slotimage.resolve_admin_tool("probe-tool") == str(in_sbin)
    in_usr_sbin = _tool(usr_sbin, "probe-tool")
    assert slotimage.resolve_admin_tool("probe-tool") == str(in_usr_sbin)
    on_path_tool = _tool(on_path, "probe-tool")
    assert slotimage.resolve_admin_tool("probe-tool") == str(on_path_tool)  # PATH wins
    # A file that is not executable is never chosen.
    (usr_sbin / "plain-file").write_text("not a program\n")
    (usr_sbin / "plain-file").chmod(0o644)
    in_sbin_too = _tool(sbin, "plain-file")
    assert slotimage.resolve_admin_tool("plain-file") == str(in_sbin_too)
    # A name that already holds a directory is used as given.
    assert slotimage.resolve_admin_tool("./relative/tool") == "./relative/tool"
    assert slotimage.resolve_admin_tool("/opt/x/tool") == "/opt/x/tool"


def test_a_tool_found_nowhere_still_fails_and_names_every_place_searched(
    bare_path: tuple[Path, Path, Path],
) -> None:
    _on_path, usr_sbin, sbin = bare_path
    with pytest.raises(slotimage.AdminToolMissing) as caught:
        slotimage.resolve_admin_tool("absent-tool")
    # The same exception family as before, so no caller turns it into a quiet answer.
    assert isinstance(caught.value, FileNotFoundError)
    assert not isinstance(caught.value, worktreesimage.WorktreesImageError)
    message = str(caught.value)
    assert "absent-tool" in message and "PATH" in message
    assert str(usr_sbin) in message and str(sbin) in message


def test_the_image_status_quota_probe_finds_btrfs_outside_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, bare_path: tuple[Path, Path, Path]
) -> None:
    """The restore failure: ``status_report`` -> ``quota_mode_at`` -> ``_simple_quota_flag``."""

    _on_path, usr_sbin, _sbin = bare_path
    log = tmp_path / "btrfs-calls.log"
    _tool(
        usr_sbin,
        "btrfs",
        f'echo "$@" >> {log}\ncase "$1 $2" in\n'
        '  "inspect-internal dump-super") echo "incompat_flags 0x1 ( SIMPLE_QUOTA )" ;;\n'
        "  *) exit 2 ;;\nesac",
    )
    config = _direct_config(tmp_path / "project", worktreesimage.MOUNTED)
    assert config.worktrees_image is not None
    config.worktrees.mkdir(parents=True)
    monkeypatch.setattr(slotimage, "mount_table", lambda: [_entry(config.worktrees, "btrfs")])
    monkeypatch.setattr(worktreesimage, "_mount_namespace_state", lambda: True)
    # The privileged half (``sudo -n btrfs qgroup show``) is not under test and must not run.
    monkeypatch.setattr(worktreesimage, "_quotas_enabled", lambda _mount_point: True)
    report = worktreesimage.status_report(config.root, config.control, config.worktrees, config.worktrees_image)
    assert report["state"] == worktreesimage.MOUNTED
    assert report["quota_mode"] == "simple"
    image_file = config.worktrees_image.image_file(config.root)
    assert log.read_text().splitlines() == [f"inspect-internal dump-super {image_file}"]


def test_unprivileged_commands_run_the_resolved_tool_and_privileged_ones_keep_the_bare_name(
    monkeypatch: pytest.MonkeyPatch, bare_path: tuple[Path, Path, Path]
) -> None:
    on_path, usr_sbin, _sbin = bare_path
    # Real executables, not a patched runner (#3187): the bounded
    # privileged form runs its own session now, and a stubbed
    # ``subprocess.run`` would neither see it nor prove it spawned.
    log = usr_sbin / "calls.log"
    btrfs = _tool(usr_sbin, "btrfs", f'echo "$0 $@" >> {log}')
    _tool(on_path, "sudo", f'echo "sudo $@" >> {log}')
    monkeypatch.setattr(worktreesimage, "_in_host_mount_namespace", lambda: True)
    monkeypatch.setattr("wrkslots.worktreesimage.privexec.refusal", lambda *a, **k: None)
    worktreesimage._run(["btrfs", "inspect-internal", "rootid", "/x"])
    worktreesimage._run(["btrfs", "qgroup", "show", "/x"], sudo=True)
    assert [line.split() for line in log.read_text().splitlines()] == [
        [str(btrfs), "inspect-internal", "rootid", "/x"],
        ["sudo", "-n", "btrfs", "qgroup", "show", "/x"],
    ]


def test_an_unprivileged_failure_still_names_the_command_as_written(
    monkeypatch: pytest.MonkeyPatch, bare_path: tuple[Path, Path, Path]
) -> None:
    _on_path, usr_sbin, _sbin = bare_path
    _tool(usr_sbin, "btrfs", 'echo "no such image" >&2\nexit 1')
    with pytest.raises(worktreesimage.WorktreesImageError) as caught:
        worktreesimage._run(["btrfs", "inspect-internal", "dump-super", "/x.img"])
    assert str(caught.value) == "btrfs inspect-internal dump-super /x.img failed: no such image"


def test_slot_image_helpers_resolve_their_tools_the_same_way(
    tmp_path: Path, bare_path: tuple[Path, Path, Path]
) -> None:
    _on_path, _usr_sbin, sbin = bare_path
    marker = tmp_path / "ran"
    _tool(sbin, "e2fsck", f": > {marker}")  # a shell builtin: PATH holds no programs here
    slotimage._run(["e2fsck", "-p", "-f", "/x.img"])
    assert marker.is_file()
    # A named tool found nowhere is still the helper's own ImageError, as any
    # spawn failure was, and it says where it looked.
    with pytest.raises(slotimage.ImageError, match="resize2fs failed to run") as caught:
        slotimage._run(["resize2fs", "/x.img"])
    assert "resize2fs: not found on PATH or in" in str(caught.value)


def test_only_the_named_sbin_tools_are_resolved(
    monkeypatch: pytest.MonkeyPatch, bare_path: tuple[Path, Path, Path]
) -> None:
    assert slotimage.SBIN_ADMIN_TOOLS == {"btrfs", "mkfs.ext4", "e2fsck", "resize2fs"}
    _on_path, usr_sbin, _sbin = bare_path
    # Any other program runs by the name it was given, even when an sbin
    # directory happens to hold one: here it is not found, exactly as before.
    _tool(usr_sbin, "probe-tool")
    with pytest.raises(slotimage.ImageError, match="probe-tool failed to run"):
        slotimage._run(["probe-tool"])
    commands: list[list[str]] = []

    def fake_run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        commands.append(list(command))
        return subprocess.CompletedProcess(command, 0, "", "")

    monkeypatch.setattr("wrkslots.worktreesimage.subprocess.run", fake_run)
    worktreesimage._run(["chattr", "+C", "/x.img"])
    assert commands == [["chattr", "+C", "/x.img"]]


def test_qgroup_telemetry_is_none_when_btrfs_is_found_nowhere(
    monkeypatch: pytest.MonkeyPatch, bare_path: tuple[Path, Path, Path]
) -> None:
    """The cold review's MUST: the supervised removal step reads this telemetry.

    A btrfs found nowhere must read as "unavailable" (None), as a failed spawn
    did, and never escape as a FileNotFoundError past that step's own refusal
    path. Nothing is spawned: not the rootid read, not the privileged qgroup read.
    """

    spawned: list[list[str]] = []

    def fake_run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        spawned.append(list(command))
        return subprocess.CompletedProcess(command, 0, "5\n", "")

    monkeypatch.setattr("wrkslots.worktreesimage.subprocess.run", fake_run)
    monkeypatch.setattr("wrkslots.slotimage.subprocess.Popen", fake_run)
    for bound in (None, 10.0):  # the plain form and the teardown's bounded form
        assert worktreesimage.qgroup_referenced_bytes(
            Path("/m"), Path("/m/s"), timeout_seconds=bound
        ) is None
    assert spawned == []


def test_the_default_fallbacks_are_usr_sbin_then_sbin() -> None:
    assert slotimage._ADMIN_TOOL_FALLBACK_DIRS == (Path("/usr/sbin"), Path("/sbin"))
