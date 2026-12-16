#!/usr/bin/env python3
"""Per-owner sparse ext4 images with fail-closed mount identity (#3111).

Use the fuse2fs built by ``rs/farmd/build-fuse2fs.sh``. Admission is a
check, not a reservation, so callers serialize it with allocation.
"""
from __future__ import annotations

import argparse
import dataclasses
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "py"))
from wrkslots import slotimage  # noqa: E402

MIN_BYTES = 64 * 1024 * 1024


@dataclasses.dataclass
class ImageRow:
    owner: str
    image: str
    mount: str
    present: bool = False
    physical_bound: bool = False
    mount_state: str = "absent"
    mount_detail: str = ""
    apparent_bytes: int = 0
    allocated_bytes: int = 0
    capacity_bytes: int = 0
    available_bytes: int = 0
    host_available_bytes: int | None = None
    host_ancestor: str = ""


def refuse(msg: str) -> int:
    print(json.dumps({"ok": False, "refusal": msg}))
    return 3


def probe_truncate(directory: Path) -> None:
    path = directory / f".host-image-trunc-{uuid.uuid4()}"
    created = False
    try:
        with open(path, "xb") as f:
            created = True
            f.write(bytes(i % 251 for i in range(100_000)))
            f.flush(); os.fsync(f.fileno())
        want = bytes(255 - i % 251 for i in range(1_000))
        with open(path, "wb") as f:
            f.write(want); f.flush(); os.fsync(f.fileno())
        if path.read_bytes() != want:
            raise RuntimeError("fuse filesystem ignores O_TRUNC")
    finally:
        if created:
            path.unlink(missing_ok=True)


def image_row(owner: str, image: Path, mount: Path) -> ImageRow:
    row = ImageRow(owner, str(image), str(mount), present=image.exists())
    if image.exists():
        st = image.stat()
        row.apparent_bytes, row.allocated_bytes = st.st_size, st.st_blocks * 512
        if mount.exists():
            row.mount_state, row.mount_detail = slotimage.mount_state(image, mount)
            if row.mount_state == "fuse":
                vfs = os.statvfs(mount)
                row.capacity_bytes = vfs.f_blocks * vfs.f_frsize
                row.available_bytes = vfs.f_bavail * vfs.f_frsize
                row.physical_bound = row.capacity_bytes <= row.apparent_bytes + 1024 * 1024
    ancestor = image.parent
    while not ancestor.exists() and ancestor != ancestor.parent:
        ancestor = ancestor.parent
    if ancestor.exists():
        row.host_ancestor = str(ancestor)
        vfs = os.statvfs(ancestor)
        row.host_available_bytes = vfs.f_bavail * vfs.f_frsize
    return row


def admit(row: ImageRow, request: int, floor: int) -> str | None:
    if request <= 0 or floor < 0:
        return "request must be positive and floor non-negative"
    if not row.physical_bound:
        return "storage isn't this image mounted as a physical bound"
    if request > row.available_bytes:
        return "request exceeds image available bytes"
    if row.host_available_bytes is None or row.host_available_bytes - request < floor:
        return "request would cross the host disk floor"
    return None


def ext4_magic(image: Path) -> bool:
    try:
        with open(image, "rb") as f:
            f.seek(1080)
            return f.read(2) == b"\x53\xef"
    except OSError:
        return False


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("command", choices=("mount", "doctor", "admit", "unmount"))
    p.add_argument("--owner", required=True)
    p.add_argument("--image", type=Path, required=True)
    p.add_argument("--mount", type=Path, required=True)
    p.add_argument("--size-bytes", type=int, default=0)
    p.add_argument("--fuse2fs", type=Path)
    p.add_argument("--request-bytes", type=int, default=0)
    p.add_argument("--host-floor-bytes", type=int, default=0)
    a = p.parse_args(argv)
    image, mount = a.image.resolve(), a.mount.resolve()
    if image == mount or image.is_relative_to(mount) or mount.is_relative_to(image):
        return refuse("image and mount paths overlap")
    if a.command in ("doctor", "admit"):
        row = image_row(a.owner, image, mount)
        if a.command == "admit" and (why := admit(row, a.request_bytes, a.host_floor_bytes)):
            return refuse(why)
        print(json.dumps(dataclasses.asdict(row), sort_keys=True))
        return 0
    fusermount = shutil.which("fusermount3") or shutil.which("fusermount")
    if not fusermount:
        return refuse("no fusermount")
    if a.command == "unmount":
        if not image.parent.exists():
            return refuse(f"image parent doesn't exist: {image.parent}")
        lock = open(image.with_suffix(image.suffix + ".lock"), "a+")
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return refuse("another host-image operation holds this image")
        state, detail = slotimage.mount_state(image, mount)
        if state != "fuse":
            return refuse(f"refusing unmount: {state}: {detail}")
        try:
            r = subprocess.run([fusermount, "-u", str(mount)], timeout=10, capture_output=True)
        except subprocess.TimeoutExpired:
            return refuse("fusermount timed out; writers keep the mount")
        return 0 if r.returncode == 0 else refuse("mount is busy or wouldn't detach; writers keep it")
    if a.fuse2fs is None or not a.fuse2fs.is_absolute() or not a.fuse2fs.is_file() or not os.access(a.fuse2fs, os.X_OK):
        return refuse("fuse2fs must name the absolute pinned executable from rs/farmd/build-fuse2fs.sh; no PATH fallback")
    try:
        version = subprocess.run([str(a.fuse2fs), "-V"], timeout=10, capture_output=True, text=True)
        match = re.search(r"fuse2fs (\d+)\.(\d+)\.(\d+)", version.stdout + version.stderr)
    except (OSError, subprocess.TimeoutExpired):
        match = None
    if match is None or tuple(map(int, match.groups())) < (1, 47, 4):
        return refuse("fuse2fs must be 1.47.4 or newer from rs/farmd/build-fuse2fs.sh")
    if a.size_bytes < MIN_BYTES:
        return refuse(f"image under the {MIN_BYTES}-byte minimum")
    image.parent.mkdir(parents=True, exist_ok=True)
    mount.mkdir(parents=True, exist_ok=True)
    lock = open(image.with_suffix(image.suffix + ".lock"), "a+")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return refuse("another host-image operation holds this image")
    if slotimage.mount_state(image, mount)[0] != "absent" or slotimage.fuse_servers(image):
        return refuse("image or mount is already in use")
    if image.exists() and not ext4_magic(image):
        return refuse("existing image has no ext4 magic; refusing to reformat it")
    if not image.exists():
        tmp = image.with_name(image.name + f".tmp-{uuid.uuid4()}")
        try:
            with open(tmp, "xb") as f:
                f.truncate(a.size_bytes)
            os.chmod(tmp, 0o600)
            mkfs = "/usr/sbin/mkfs.ext4" if Path("/usr/sbin/mkfs.ext4").exists() else shutil.which("mkfs.ext4")
            try:
                formatted = bool(mkfs) and subprocess.run([str(mkfs), "-q", "-F", "-m", "0", str(tmp)], timeout=120).returncode == 0
            except subprocess.TimeoutExpired:
                return refuse("mkfs.ext4 timed out; no image was published")
            if not formatted:
                return refuse("mkfs.ext4 couldn't format the image")
            os.replace(tmp, image)
        finally:
            tmp.unlink(missing_ok=True)
    elif image.stat().st_size != a.size_bytes:
        return refuse("existing image size differs; migration owns resizing")
    before = mount.stat().st_dev
    try:
        r = subprocess.run([str(a.fuse2fs), "-o", "rw,fakeroot", str(image), str(mount)], timeout=30)
        if r.returncode:
            raise RuntimeError("fuse2fs mount refused")
        if mount.stat().st_dev == before:
            raise RuntimeError("mount tool mounted nothing")
        row = image_row(a.owner, image, mount)
        if not row.physical_bound:
            raise RuntimeError(f"mount identity isn't this image: {row.mount_state}: {row.mount_detail}")
        probe_truncate(mount)
    except Exception as exc:
        suffix = ""
        if slotimage.mount_state(image, mount)[0] == "fuse":
            try:
                detached = subprocess.run([fusermount, "-uz", str(mount)], timeout=10, capture_output=True)
                ok = detached.returncode == 0
            except subprocess.TimeoutExpired:
                ok = False
            suffix = "" if ok else "; mount wouldn't detach, left for the operator"
        return refuse(str(exc) + suffix)
    print(json.dumps(dataclasses.asdict(row), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
