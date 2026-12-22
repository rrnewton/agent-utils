"""Dark bus-masking contract; no run enables it yet.

The mask binds /dev/null over five manager sockets inside a step's mount
namespace. It validates every path before mounting anything: relevant
mounts (points between a trusted base and a socket, or the socket
itself), symlink ancestors, hardlinks, and socket type. A leaf that's
already the parent run's /dev/null mask stays as it is, so nested runs
work, while unrelated submounts such as a container tmpfs under the
runtime don't refuse an ordinary host.
"""

from __future__ import annotations

import ctypes
import os
import stat
from collections.abc import Mapping
from pathlib import Path

VERSION = 1
SOCKETS = ("bus", "systemd/private", "systemd/io.systemd.Manager")
SYSTEM = ("/run/dbus/system_bus_socket", "/run/systemd/io.systemd.Manager")
SYSTEM_BASE = "/run"


def masked_paths(runtime: str) -> tuple[str, ...]:
    runtime = runtime.rstrip("/") or "/"
    return tuple(f"{runtime}/{x}" for x in SOCKETS) + SYSTEM


def refusal(env: Mapping[str, str]) -> str | None:
    if env.get("DAGRUN_DIRECT_CGROUP"):
        return "bus-masking-direct-cgroup"
    return None


def _unescape(field: bytes) -> bytes:
    out = bytearray()
    i = 0
    while i < len(field):
        if field[i : i + 1] == b"\\" and i + 3 < len(field) + 1 and field[i + 1 : i + 4].isdigit():
            try:
                out.append(int(field[i + 1 : i + 4], 8))
                i += 4
                continue
            except ValueError:
                pass
        out.append(field[i])
        i += 1
    return bytes(out)


def _mounts() -> list[tuple[bytes, bytes, bytes]]:
    """(root, point, fstype) for every mount, parsed as bytes."""
    try:
        raw = Path("/proc/self/mountinfo").read_bytes()
    except OSError:
        raise OSError(1, "bus-masking-mountinfo") from None
    return _parse_mounts(raw)


def _parse_mounts(raw: bytes) -> list[tuple[bytes, bytes, bytes]]:
    mounts = []
    for line in raw.splitlines():
        head, sep, tail = line.partition(b" - ")
        fields = head.split(b" ")
        if not sep or len(fields) < 5 or not tail.split(b" ")[0]:
            raise OSError(1, "bus-masking-mountinfo")
        mounts.append((_unescape(fields[3]), _unescape(fields[4]), tail.split(b" ")[0]))
    if not any(point == b"/" for _, point, _ in mounts):
        raise OSError(1, "bus-masking-mountinfo")
    return mounts


def _contains(point: bytes, path: bytes) -> bool:
    return path == point or path.startswith(point.rstrip(b"/") + b"/")


def _is_null(path: str) -> bool:
    try:
        info = os.lstat(path)
    except OSError:
        return False
    return stat.S_ISCHR(info.st_mode) and os.major(info.st_rdev) == 1 and os.minor(info.st_rdev) == 3


def apply_mask(
    runtime: str,
    system: tuple[str, ...] = SYSTEM,
    system_base: str = SYSTEM_BASE,
) -> None:
    if not runtime:
        raise OSError(1, "bus-masking-runtime-absent")
    runtime = runtime.rstrip("/") or "/"
    if not runtime.startswith("/") or any(x in ("..", ".", "") for x in runtime.split("/")[1:]):
        raise OSError(1, f"bus-masking-path: {runtime}")
    runtime_base = "/run" if runtime.startswith("/run/") else str(Path(runtime).parent)
    targets = [(f"{runtime}/{x}", runtime_base) for x in SOCKETS]
    targets += [(x, system_base) for x in system]
    mounts = _mounts()
    todo: list[str] = []
    for path, base in targets:
        nested = False
        for root, point, fstype in mounts:
            if not _contains(point, os.fsencode(path)):
                continue
            if not _contains(os.fsencode(base), point):
                continue  # above the trusted base
            if point == os.fsencode(base):
                if fstype != b"tmpfs" or root != b"/":
                    raise OSError(1, f"bus-masking-bind: {path}")
                continue
            if point == os.fsencode(runtime):
                # logind's runtime is a tmpfs root; a dummy bind isn't.
                if fstype != b"tmpfs" or root != b"/":
                    raise OSError(1, f"bus-masking-bind: {path}")
                continue
            if point == os.fsencode(path) and root == b"/null" and _is_null(path):
                nested = True
                continue
            raise OSError(1, f"bus-masking-bind: {path}")
        if nested:
            continue
        for ancestor in Path(path).parents:
            if str(ancestor) != "/" and ancestor.is_symlink():
                raise OSError(1, f"bus-masking-alias: {path}")
        try:
            info = os.lstat(path)
        except OSError:
            raise OSError(1, f"bus-masking-absent: {path}") from None
        if stat.S_ISLNK(info.st_mode) or info.st_nlink != 1:
            raise OSError(1, f"bus-masking-alias: {path}")
        if not stat.S_ISSOCK(info.st_mode):
            raise OSError(1, f"bus-masking-type: {path}")
        todo.append(path)
    libc = ctypes.CDLL(None, use_errno=True)
    for path in todo:
        if libc.mount(b"/dev/null", os.fsencode(path), None, 4096, None):
            raise OSError(1, f"bus-masking-refused: {path} ({ctypes.get_errno()})")


def preflight(
    env: Mapping[str, str], allow_cgroup_failure: bool = False, expected: int = VERSION
) -> str | None:
    if env.get("DAGRUN_BUS_MASKING") != "1":
        return None
    if env.get("DAGRUN_DIRECT_CGROUP"):
        return "bus-masking-direct-cgroup"
    if allow_cgroup_failure:
        return "bus-masking-cgroup-allowance"
    if expected != VERSION:
        return "bus-masking-version-mismatch"
    if not env.get("XDG_RUNTIME_DIR"):
        return "bus-masking-runtime-absent"
    return None
