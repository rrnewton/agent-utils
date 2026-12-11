"""Regression tests for rrnewton/agent-utils#382: _target_fd_path OSError wrapping."""

from __future__ import annotations

import errno

import pytest

from wrkslots import sandbox


def test_target_fd_path_wraps_permission_error_as_mount_error(monkeypatch: pytest.MonkeyPatch) -> None:
    def deny(_path: str, _flags: int) -> int:
        raise PermissionError(errno.EACCES, "Permission denied", "/var/lib/containers/storage/overlay/x/merged")

    monkeypatch.setattr(sandbox.os, "open", deny)
    with pytest.raises(sandbox.MountError) as excinfo:
        sandbox._target_fd_path("/var/lib/containers/storage/overlay/x/merged")
    assert excinfo.value.errno == errno.EACCES


def test_remount_tree_skips_unwritable_eacces_mount_but_keeps_writable_failure(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    root_only = "/var/lib/containers/storage/overlay/abc/merged"
    user_rw = "/mnt/user-writable"
    monkeypatch.setattr(sandbox, "_mounts", lambda: [(root_only, 0), (user_rw, 0)])
    monkeypatch.setattr(sandbox.os, "lstat", lambda _p: None)

    def fake_open(path: str, _flags: int) -> int:
        raise PermissionError(errno.EACCES, "Permission denied", path)

    monkeypatch.setattr(sandbox.os, "open", fake_open)
    monkeypatch.setattr(sandbox.os, "access", lambda p, _mode: p == user_rw)

    failures = sandbox._remount_tree_read_only("/")
    assert len(failures) == 1
    assert user_rw in failures[0]
    assert root_only not in failures[0]
