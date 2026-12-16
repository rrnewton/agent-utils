import importlib.util
import subprocess
import sys
from pathlib import Path
from types import ModuleType

import pytest


def load() -> ModuleType:
    path = Path(__file__).resolve().parents[2] / "scripts" / "host_image.py"
    spec = importlib.util.spec_from_file_location("host_image", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


m = load()


def fake_fusermount(monkeypatch: pytest.MonkeyPatch) -> None:
    # A bare host must not pass these tests through "no fusermount".
    def which(name: str) -> str | None:
        return "/fake/fusermount3" if name.startswith("fusermount") else None

    monkeypatch.setattr(m.shutil, "which", which)


def test_truncate_and_admission(tmp_path: Path) -> None:
    m.probe_truncate(tmp_path)
    row = m.ImageRow("lane", "i", "m", physical_bound=True, available_bytes=100, host_available_bytes=1000)
    assert m.admit(row, 100, 900) is None
    assert "image" in str(m.admit(row, 101, 0))
    assert "floor" in str(m.admit(row, 100, 901))
    assert "positive" in str(m.admit(row, -1, 0))
    row.physical_bound = False
    assert "physical" in str(m.admit(row, 1, 0))


def test_plain_directory_is_not_bound(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch)
    image = tmp_path / "image"
    image.write_bytes(b"")
    mount = tmp_path / "mount"
    mount.mkdir()
    row = m.image_row("lane", image, mount)
    assert row.mount_state == "absent" and not row.physical_bound
    assert m.main(["unmount", "--owner", "lane", "--image", str(image), "--mount", str(mount)]) == 3
    assert "refusing unmount: absent" in capsys.readouterr().out


def test_corrupt_existing_image_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch)
    image = tmp_path / "image"
    image.write_bytes(b"not ext4")
    fuse = tmp_path / "fuse2fs"
    fuse.write_text("#!/bin/sh\necho fuse2fs 1.47.4\n")
    fuse.chmod(0o755)
    argv = ["mount", "--owner", "lane", "--image", str(image), "--mount", str(tmp_path / "m"),
            "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse)]
    assert m.main(argv) == 3
    assert "no ext4 magic; refusing to reformat" in capsys.readouterr().out
    assert image.read_bytes() == b"not ext4"


def test_old_fuse_and_absent_parent_refuse(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch)
    fuse = tmp_path / "fuse2fs"
    fuse.write_text("#!/bin/sh\necho fuse2fs 1.47.3\n")
    fuse.chmod(0o755)
    argv = ["mount", "--owner", "lane", "--image", str(tmp_path / "i"), "--mount", str(tmp_path / "m"),
            "--size-bytes", str(m.MIN_BYTES), "--fuse2fs", str(fuse)]
    assert m.main(argv) == 3
    assert "1.47.4 or newer" in capsys.readouterr().out
    assert m.main(["unmount", "--owner", "lane", "--image", str(tmp_path / "gone/i"),
                   "--mount", str(tmp_path / "m")]) == 3
    assert "image parent doesn't exist" in capsys.readouterr().out


def test_unmount_timeout_refuses_by_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    fake_fusermount(monkeypatch)
    image = tmp_path / "image"
    image.write_bytes(b"")

    def this_image(image: Path, mount: Path) -> tuple[str, str]:
        return "fuse", "this image"

    def timed_out(*args: object, **kwargs: object) -> subprocess.CompletedProcess[bytes]:
        raise subprocess.TimeoutExpired("fusermount", 10)

    monkeypatch.setattr(m.slotimage, "mount_state", this_image)
    monkeypatch.setattr(m.subprocess, "run", timed_out)
    assert m.main(["unmount", "--owner", "lane", "--image", str(image),
                   "--mount", str(tmp_path / "m")]) == 3
    assert "fusermount timed out; writers keep the mount" in capsys.readouterr().out
