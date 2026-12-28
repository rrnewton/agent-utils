"""One sparse btrfs image holding a project's whole slots tree.

Opt-in via the ``worktrees_image`` configuration section. Two layouts hold
the slots in one sparse btrfs image file that lives outside the mount, on
the host file system. In the default bind layout the image mounts beside
the control directory and every slot subvolume is bind-mounted at its slot
path. With ``mount_at: worktrees_dir`` the project's slots directory
(``worktrees_dir``) is itself the mount point and slot subvolumes are the
image's top-level entries, with no bind mounts or bind records. Every slot
lives inside the image either way, so guest metadata (millions of
small build files) stays out of the host file system, slots can reflink
and snapshot between each other, and per-slot qgroup quotas apply inside
the guest. The registry and journals stay outside the image, beside the
slots directory, so an unmounted or corrupt guest can still be diagnosed.

Mounting is kernel-only: ``sudo -n mount -o loop``. There is no
unprivileged fallback for btrfs (no fuse2fs equivalent exists); a host
without passwordless sudo for mount/loop cannot enable this feature and
keeps plain directories or per-slot ext4 images (``slotimage.py``).

Nothing here changes lifecycle policy. The safety rule is narrow and
hard: when the feature is configured, slot-writing commands refuse
unless the configured mount point verifiably *is* the configured image
mounted as btrfs. An unmounted, empty mount point is never written into, so
slots can never be created silently on the host underneath the mount.
"""

from __future__ import annotations

import array
import contextlib
import struct
import threading
import dataclasses
import fcntl
import json
import os
import re
import stat
import subprocess
import sys
import time
import uuid
from collections.abc import Callable, Iterator, Sequence
from pathlib import Path

from wrkslots import privexec, slotimage, supervise

SCHEMA = "wrkslots-worktrees-image/v1"

#: Loop backings and queue limits are read unprivileged from
#: ``slotimage.SYS_BLOCK`` (one constant for both editions of the
#: backing check, so tests patch one place); writes go through
#: ``_run(sudo=True)``.
MIN_SIZE_BYTES = 1024**3
_I64_MAX = 2**63 - 1
FILESYSTEMS = ("btrfs",)
MOUNTS = ("kernel", "auto")

#: Where the image mounts: beside the control directory with a bind per
#: slot (``binds``, the default), or at the slots directory itself with
#: slot subvolumes as its top-level entries (``worktrees_dir``).
MOUNT_AT_BINDS = "binds"
MOUNT_AT_WORKTREES_DIR = "worktrees_dir"
MOUNT_ATS = (MOUNT_AT_BINDS, MOUNT_AT_WORKTREES_DIR)

#: Quota accounting for a new image: btrfs simple quotas (the default where
#: supported) or full qgroups. See ``apply_quota_mode``.
QUOTA_MODES = ("simple", "full")

#: Name of the validation-slots directory: inside the image it is the
#: top-level ``validate`` entry; in every layout validation slots surface
#: at ``<managed-root>/validate/<slot>`` (see ``validate_external_dir``).
VALIDATE_SUBDIR = "validate"

#: Name of the in-image Eden backing directory: a top-level subvolume of
#: its own holding one directory per backing repo (#1567). It is never a
#: slot (the dot prefix cannot be a slot name) and never removed with one.
EDEN_BACKING_SUBDIR = ".eden-backing"

#: Mount classification states (see ``classify_mount``).
MOUNTED = "mounted"
NOT_MOUNTED = "not-mounted"
WRONG_MOUNT = "wrong-mount"
NOT_EMPTY_UNMOUNTED = "not-empty-unmounted"
MISSING = "missing"


class WorktreesImageError(RuntimeError):
    """A worktrees-image operation could not be completed safely."""


class WorktreesImageTimeout(WorktreesImageError):
    """A bounded worktrees-image command timed out (#3187).

    Its own type because a timeout isn't an ordinary failure on
    the privileged routes.  The bounded reap brings the caller
    back and kills the process group the caller can reach, but a
    transient service under the user manager isn't in that group,
    and a root command can outlive the ``sudo`` that started it.
    Callers that would otherwise carry on to the next mount
    operation need to tell the two apart without reading the
    message.
    """


@dataclasses.dataclass(frozen=True)
class EdenBacking:
    """One configured in-image Eden backing repo (#1804).

    ``name`` is the plain directory name ``create --eden`` selects by;
    ``path`` is the normalized relative suffix under ``.eden-backing/``
    where the repo lives (equal to ``name`` unless a map says otherwise).
    """

    name: str
    path: str


@dataclasses.dataclass(frozen=True)
class WorktreesImageSettings:
    """Configuration for the project worktrees image.

    ``machines`` scopes the whole section to named hosts: the section
    usually lives in a tracked configuration file read on every host
    that checks out the project, while the image exists on one. None
    means the section applies on every host.
    """

    relative_path: str
    size_bytes: int
    filesystem: str = "btrfs"
    mount: str = "kernel"
    slot_quota_bytes: int | None = None
    machines: tuple[str, ...] | None = None
    mount_at: str = MOUNT_AT_BINDS
    quota_mode: str = "simple"
    #: In-image Eden backing repos (#1567, #1804): every configured
    #: name/suffix under ``.eden-backing/`` an Eden slot in this
    #: project's image may clone from. None keeps caller-supplied
    #: backing paths (the historical behaviour).
    eden_backing_repos: tuple[EdenBacking, ...] | None = None

    @property
    def eden_backing_repo(self) -> str | None:
        """The sole configured backing name, when exactly one is set."""
        if self.eden_backing_repos is not None and len(self.eden_backing_repos) == 1:
            return self.eden_backing_repos[0].name
        return None

    def applies_on(self, machine: str) -> bool:
        """Whether this section applies on the host named ``machine``."""

        return self.machines is None or machine in self.machines

    def image_file(self, root: Path) -> Path:
        """The backing image file for a project rooted at ``root``."""

        return root / self.relative_path

    @property
    def direct(self) -> bool:
        """Whether the image mounts at the slots directory itself."""

        return self.mount_at == MOUNT_AT_WORKTREES_DIR

    def mount_point(self, control: Path, worktrees: Path) -> Path:
        """Where this project's image mounts under the configured layout."""

        return worktrees if self.direct else image_mount_dir(control)


#: The comment written above each ``worktrees_image`` key in a literate
#: configuration.
WORKTREES_IMAGE_DOCS: dict[str, str] = {
    "path": (
        "Project-relative backing file for the one sparse btrfs image holding every slot. "
        "It lives outside the mount, on the host file system."
    ),
    "size_bytes": (
        "Apparent size of the worktrees image in bytes. The file is sparse: an upper "
        "bound, not a reservation. Grow it later with `wrkslots worktrees-image grow`."
    ),
    "fs": "File system inside the worktrees image. Only btrfs is supported.",
    "mount": (
        "How the worktrees image is mounted: kernel (sudo -n mount -o loop) or auto "
        "(the same; btrfs has no unprivileged FUSE fallback). fuse is refused."
    ),
    "slot_quota_bytes": (
        "Optional per-slot qgroup limit in bytes (referenced, post-compression). "
        "Each new slot becomes a btrfs subvolume inside the image."
    ),
    "machines": (
        "Optional list of machine names (the configuration's machine identity) "
        "the worktrees image applies on. A host not listed behaves exactly as "
        "if the section were absent, so the section is safe to commit: the "
        "image exists on the named hosts only. Absent means every host."
    ),
    "mount_at": (
        "Where the image mounts: binds (default; mounted beside the control files, "
        "one bind mount per slot) or worktrees_dir (mounted at the slots directory, "
        "slot subvolumes as its top-level entries, no binds). Change it only with "
        "`wrkslots worktrees-image migrate-layout`."
    ),
    "quota_mode": (
        "Quota accounting for a new image: simple (default; btrfs simple quotas "
        "where the kernel and btrfs-progs support them, else full qgroups) or full. "
        "Mounting never changes an existing image's mode; status reports the active one."
    ),
    "eden_backing_repo": (
        "Optional Eden backing repositories inside the image: one plain name, "
        "a list of names, or a map of name to relative path suffix, each under "
        "<image mount>/.eden-backing/ (its own subvolume outside every slot). "
        "When set, create --eden accepts only a configured name or its resolved "
        "in-image path and refuses anything else, so Eden metadata stays in "
        "the image. Seed each with `wrkslots worktrees-image seed-eden-backing`; "
        "absent keeps caller-supplied backing paths. The list and map forms "
        "need every wrkslots reader on the host to include #1804: older readers "
        "refuse a non-string value."
    ),
}


def settings_from_obj(value: object) -> WorktreesImageSettings:
    """Validate one ``worktrees_image`` section value (already a mapping)."""

    if not isinstance(value, dict):
        raise WorktreesImageError("configuration.worktrees_image must be a mapping")
    unknown = sorted(
        set(value)
        - {
            "path",
            "size_bytes",
            "fs",
            "mount",
            "slot_quota_bytes",
            "machines",
            "mount_at",
            "quota_mode",
            "eden_backing_repo",
        }
    )
    if unknown:
        raise WorktreesImageError(
            f"configuration.worktrees_image has unknown keys: {', '.join(unknown)}"
        )
    raw_path = value.get("path")
    if not isinstance(raw_path, str) or not raw_path.strip():
        raise WorktreesImageError("configuration.worktrees_image.path must be a non-empty string")
    candidate = Path(raw_path)
    if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
        raise WorktreesImageError(
            "configuration.worktrees_image.path must be a project-relative path without '..'"
        )
    size = value.get("size_bytes")
    if not isinstance(size, int) or isinstance(size, bool) or size < MIN_SIZE_BYTES:
        raise WorktreesImageError(
            f"configuration.worktrees_image.size_bytes must be an integer of at least {MIN_SIZE_BYTES}"
        )
    filesystem = value.get("fs", "btrfs")
    if filesystem not in FILESYSTEMS:
        raise WorktreesImageError(
            f"configuration.worktrees_image.fs must be one of {', '.join(FILESYSTEMS)}, not {filesystem!r}"
        )
    mount = value.get("mount", "kernel")
    if mount == "fuse":
        raise WorktreesImageError(
            "configuration.worktrees_image.mount 'fuse' is unavailable: btrfs has no "
            "unprivileged FUSE driver (no fuse2fs equivalent); use 'kernel' with "
            "passwordless sudo, or do not enable worktrees_image on this host"
        )
    if mount not in MOUNTS:
        raise WorktreesImageError(
            f"configuration.worktrees_image.mount must be one of {', '.join(MOUNTS)}, not {mount!r}"
        )
    quota = value.get("slot_quota_bytes")
    if quota is not None and (not isinstance(quota, int) or isinstance(quota, bool) or quota < 1):
        raise WorktreesImageError("configuration.worktrees_image.slot_quota_bytes must be a positive integer")
    machines = value.get("machines")
    if machines is not None:
        # Validated on every host, named or not: a malformed scope must
        # never silently read as "applies everywhere" or "nowhere".
        if (
            not isinstance(machines, list)
            or not machines
            or any(not isinstance(name, str) or not name.strip() for name in machines)
            or len(set(machines)) != len(machines)
        ):
            raise WorktreesImageError(
                "configuration.worktrees_image.machines must be a non-empty list of "
                "unique non-empty machine names"
            )
    mount_at = value.get("mount_at", MOUNT_AT_BINDS)
    if mount_at not in MOUNT_ATS:
        raise WorktreesImageError(
            f"configuration.worktrees_image.mount_at must be one of {', '.join(MOUNT_ATS)}, not {mount_at!r}"
        )
    quota_mode = value.get("quota_mode", "simple")
    if quota_mode not in QUOTA_MODES:
        raise WorktreesImageError(
            f"configuration.worktrees_image.quota_mode must be one of {', '.join(QUOTA_MODES)}, not {quota_mode!r}"
        )
    eden_backing = value.get("eden_backing_repo")
    eden_backings = (
        _parse_eden_backing(eden_backing) if eden_backing is not None else None
    )
    return WorktreesImageSettings(
        relative_path=candidate.as_posix(),
        size_bytes=size,
        filesystem=str(filesystem),
        mount=str(mount),
        slot_quota_bytes=quota,
        machines=tuple(machines) if machines is not None else None,
        mount_at=str(mount_at),
        quota_mode=str(quota_mode),
        eden_backing_repos=eden_backings,
    )


@dataclasses.dataclass(frozen=True)
class ReservationImageSettings:
    """Configuration for the reservation image (#2814).

    A second project image beside the worktrees image: device size
    equals the project budget, fully allocated, simple quotas,
    ``nodiscard`` with discard disabled at the loop queue. Binds
    layout only; there is no filesystem, mount, direct-layout, or
    quota-mode choice to spell in configuration. Lane and reserve
    bytes are required, with no code defaults, so a configured image
    can never imply an uncapped lane; S1 still creates no lane.
    ``machines`` scopes the section exactly as the worktrees image's
    does.
    """

    relative_path: str
    size_bytes: int
    default_lane_bytes: int
    metadata_reserve_bytes: int
    machines: tuple[str, ...] | None = None

    def applies_on(self, machine: str) -> bool:
        """Whether this section applies on the host named ``machine``."""

        return self.machines is None or machine in self.machines

    def image_file(self, root: Path) -> Path:
        """The backing image file for a project rooted at ``root``."""

        return root / self.relative_path


#: The comment written above each ``reservation_image`` key in a
#: literate configuration.
RESERVATION_IMAGE_DOCS: dict[str, str] = {
    "path": (
        "Project-relative backing file for the reservation image. It lives "
        "outside the mount, on the host file system, beside the worktrees "
        "image file."
    ),
    "size_bytes": (
        "Size of the reservation image in bytes: the project budget. The "
        "file is fully allocated at creation (never sparse), so admitted "
        "reservations are backed on the host before the first write. Grow "
        "it with the reservation grow path; admissions refuse past it."
    ),
    "default_lane_bytes": (
        "Required default level-0 qgroup limit in bytes (referenced, "
        "post-compression) for a lane reservation. No default is supplied "
        "by wrkslots, and an uncapped lane is not representable."
    ),
    "metadata_reserve_bytes": (
        "Required integer byte reserve for btrfs metadata and block-group "
        "pinning, counted against size_bytes before any lane is admitted. "
        "A byte floor, never a fraction alone; size it for this image."
    ),
    "machines": (
        "Optional list of machine names the reservation image applies on. "
        "A host not listed behaves exactly as if the section were absent. "
        "Absent means every host."
    ),
}


def reservation_settings_from_obj(value: object) -> ReservationImageSettings:
    """Validate one ``reservation_image`` section value (already a mapping)."""

    label = "configuration.reservation_image"
    if not isinstance(value, dict):
        raise WorktreesImageError(f"{label} must be a mapping")
    unknown = sorted(
        set(value)
        - {"path", "size_bytes", "default_lane_bytes", "metadata_reserve_bytes", "machines"}
    )
    if unknown:
        raise WorktreesImageError(f"{label} has unknown keys: {', '.join(unknown)}")
    raw_path = value.get("path")
    if not isinstance(raw_path, str) or not raw_path.strip():
        raise WorktreesImageError(f"{label}.path must be a non-empty string")
    candidate = Path(raw_path)
    if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
        raise WorktreesImageError(
            f"{label}.path must be a project-relative path without '..'"
        )
    # Byte counts are i64 in both editions: a value the Rust reader's
    # as_i64 refuses must not pass here.
    size = value.get("size_bytes")
    if (
        not isinstance(size, int)
        or isinstance(size, bool)
        or not MIN_SIZE_BYTES <= size <= _I64_MAX
    ):
        raise WorktreesImageError(
            f"{label}.size_bytes must be an integer of at least {MIN_SIZE_BYTES}"
        )
    lane = value.get("default_lane_bytes")
    if not isinstance(lane, int) or isinstance(lane, bool) or not 1 <= lane <= _I64_MAX:
        raise WorktreesImageError(f"{label}.default_lane_bytes must be a positive integer")
    reserve = value.get("metadata_reserve_bytes")
    if not isinstance(reserve, int) or isinstance(reserve, bool) or not 1 <= reserve <= _I64_MAX:
        raise WorktreesImageError(
            f"{label}.metadata_reserve_bytes must be a positive integer"
        )
    if lane + reserve > size:
        raise WorktreesImageError(
            f"{label}.default_lane_bytes plus metadata_reserve_bytes "
            f"({lane + reserve}) exceeds size_bytes ({size})"
        )
    machines = value.get("machines")
    if machines is not None:
        if (
            not isinstance(machines, list)
            or not machines
            or any(not isinstance(name, str) or not name.strip() for name in machines)
            or len(set(machines)) != len(machines)
        ):
            raise WorktreesImageError(
                f"{label}.machines must be a non-empty list of "
                "unique non-empty machine names"
            )
    return ReservationImageSettings(
        relative_path=candidate.as_posix(),
        size_bytes=size,
        default_lane_bytes=lane,
        metadata_reserve_bytes=reserve,
        machines=tuple(machines) if machines is not None else None,
    )


def _eden_backing_name_problem(name: object) -> str | None:
    if (
        not isinstance(name, str)
        or not name
        or name != name.strip()
        or "/" in name
        or name in {".", "..", VALIDATE_SUBDIR}
        or any(char.isspace() for char in name)
    ):
        return (
            "configuration.worktrees_image.eden_backing_repo names must be "
            "plain directory names (no path separators, spaces, or 'validate')"
        )
    return None


def _parse_eden_backing(value: object) -> tuple[EdenBacking, ...]:
    """Validate ``eden_backing_repo``: a name, a list of names, or a map.

    Validated on every host like ``machines``. Names are unique plain
    directory components; a map suffix must be a relative, normalized
    path with no ``..`` that stays under ``.eden-backing/`` (the
    symlink-resolved containment is rechecked when a path is resolved).
    """

    pairs: list[tuple[object, object]] = []
    if isinstance(value, str):
        pairs = [(value, value)]
    elif isinstance(value, list):
        pairs = [(item, item) for item in value]
    elif isinstance(value, dict):
        pairs = list(value.items())
    if not pairs:
        raise WorktreesImageError(
            "configuration.worktrees_image.eden_backing_repo must be one "
            "plain directory name, a non-empty list of names, or a "
            "non-empty map of name to relative path"
        )
    entries: list[EdenBacking] = []
    seen: set[str] = set()
    for name, suffix in pairs:
        problem = _eden_backing_name_problem(name)
        if problem is not None:
            raise WorktreesImageError(problem)
        assert isinstance(name, str)
        if name in seen:
            raise WorktreesImageError(
                "configuration.worktrees_image.eden_backing_repo has a "
                f"duplicate name: {name!r}"
            )
        seen.add(name)
        if (
            not isinstance(suffix, str)
            or not suffix
            or suffix != suffix.strip()
            or "\\" in suffix
        ):
            raise WorktreesImageError(
                "configuration.worktrees_image.eden_backing_repo paths must "
                "be non-empty relative paths under .eden-backing/"
            )
        candidate = Path(suffix)
        parts = candidate.parts
        if (
            candidate.is_absolute()
            or not parts
            or any(part in {"", ".", ".."} for part in parts)
            or parts[0] == VALIDATE_SUBDIR
            or candidate.as_posix() != suffix
        ):
            raise WorktreesImageError(
                "configuration.worktrees_image.eden_backing_repo paths must "
                "be normalized relative paths under .eden-backing/ "
                "(no absolute paths, '..', or 'validate')"
            )
        entries.append(EdenBacking(name=name, path=suffix))
    return tuple(entries)


def classify_mount(
    slots_dir: Path,
    entries: Sequence[slotimage.MountEntry],
    *,
    slots_dir_exists: bool,
    slots_dir_empty: bool,
) -> str:
    """Classify the slots directory's mount state from a mount table.

    Pure: callers supply the table (``host_mount_table()`` in
    production, fixtures in tests) and the directory facts, so every
    state in the design's table is testable without a real mount.
    """

    if not slots_dir_exists:
        return MISSING
    top = None
    for entry in entries:
        if entry.mount_point == slots_dir:
            top = entry  # last match wins: the topmost mount at the path
    if top is None:
        return NOT_MOUNTED if slots_dir_empty else NOT_EMPTY_UNMOUNTED
    if top.fstype != "btrfs":
        return WRONG_MOUNT
    return MOUNTED


def current_state(root: Path, worktrees: Path, settings: WorktreesImageSettings) -> str:
    """Classify the live image mount (reads the real mount table).

    The mount classified is the configured one: beside the control
    directory in the bind layout, the slots directory itself when
    ``settings.direct``. ``root`` is kept for call-site stability.
    """

    mount_dir = worktrees if settings.direct else worktrees.parent / IMAGE_MOUNT_NAME
    exists = mount_dir.is_dir()
    empty = True
    if exists:
        try:
            empty = next(mount_dir.iterdir(), None) is None
        except OSError:
            empty = False
    return classify_mount(
        mount_dir, host_mount_table(), slots_dir_exists=exists, slots_dir_empty=empty
    )


def validate_image_dir(slots_dir: Path) -> Path:
    """The validation storage directory inside the mounted image."""

    return slots_dir / VALIDATE_SUBDIR


def eden_backing_root(mount_point: Path) -> Path:
    """The in-image Eden backing root: a top-level entry of the mount (#1567)."""

    return mount_point / EDEN_BACKING_SUBDIR


def eden_backing_repo_path(mount_point: Path, name: str) -> Path:
    """One in-image Eden backing repo inside :func:`eden_backing_root`."""

    return eden_backing_root(mount_point) / name


def eden_backing_path(mount_point: Path, backing: EdenBacking) -> Path:
    """The in-image path of one configured backing, containment-checked.

    The configured suffix was validated lexically at load; this rechecks
    after resolving symlinks, so a link inside ``.eden-backing/`` cannot
    point a backing outside it (#1804).
    """

    root = eden_backing_root(mount_point)
    resolved_root = Path(os.path.realpath(root))
    resolved = Path(os.path.realpath(root / backing.path))
    if resolved != resolved_root and resolved_root not in resolved.parents:
        raise WorktreesImageError(
            f"Eden backing {backing.name!r} resolves outside "
            f"{root}: {resolved}"
        )
    return resolved


def hgcache_path(mount_point: Path) -> Path:
    """The in-image remotefilelog cache lazy backings fetch into (#1804)."""

    return mount_point / ".hgcache"


def ensure_eden_backing_root(mount_point: Path) -> Path:
    """Create the backing root as its own subvolume if absent (no quota).

    Bounded by the image itself; a per-slot quota must never cap the
    store every slot shares. Never removed with a slot: every slot
    deletion path names only that slot's own subvolume or path.
    """

    root = eden_backing_root(mount_point)
    if not root.exists():
        create_slot_subvolume(root, None)
    return root


def validate_external_dir(slots_dir: Path) -> Path:
    """Where validation slots surface, in every layout.

    ``worktrees/validate`` when the slots directory is named ``slots``
    (the managed root is its parent), else inside the slots directory
    itself, where it coincides with the image directory.
    """

    managed = slots_dir.parent if slots_dir.name == "slots" else slots_dir
    return managed / VALIDATE_SUBDIR


def _mounted_at(point: Path) -> bool:
    return any(entry.mount_point == point for entry in host_mount_table())


def ensure_validate_bind(slots_dir: Path) -> None:
    """Bind the image's validate directory at its surface path.

    One extra bind, owned by wrkslots: mounted here and in
    ``mount_image``, unmounted in ``unmount_image`` and reported in
    ``status_report``. When the surface coincides with the storage
    directory there is nothing to bind.
    """

    internal = validate_image_dir(slots_dir)
    internal.mkdir(parents=True, exist_ok=True)
    external = validate_external_dir(slots_dir)
    if external == internal:
        return
    external.mkdir(parents=True, exist_ok=True)
    if _mounted_at(external):
        return
    _bind_private(internal, external)


def unmount_validate_bind(slots_dir: Path) -> None:
    """Unmount the validate bind, if it is mounted."""

    external = validate_external_dir(slots_dir)
    if external == validate_image_dir(slots_dir):
        return
    if _mounted_at(external):
        unmount_bind(external)


def ensure_image_mounted(
    root: Path,
    control: Path,
    settings: WorktreesImageSettings,
    slots_dir: Path,
) -> None:
    """Mount the image at its configured mount point if it is not mounted.

    The check and the mount hold the bind-records lock, so two
    commands starting together after a boot cannot each see the
    image unmounted and stack two mounts on its mount point (#2178).
    """

    if not settings.direct:
        # Unlocked quick check (#2178): an already-mounted image
        # needs no lock at all; the locked pass below re-reads and
        # re-checks before mounting anything.
        quick_dir = image_mount_dir(control)
        if quick_dir.is_dir() and classify_mount(
            quick_dir,
            host_mount_table(),
            slots_dir_exists=True,
            slots_dir_empty=next(quick_dir.iterdir(), None) is None,
        ) == MOUNTED:
            return
    with _records_lock(control):
        if settings.direct:
            mount_image(settings.image_file(root), slots_dir, settings)
            ensure_validate_bind(slots_dir)
            return
        mount_dir = image_mount_dir(control)
        mount_dir.mkdir(parents=True, exist_ok=True)
        state = classify_mount(
            mount_dir,
            host_mount_table(),
            slots_dir_exists=True,
            slots_dir_empty=next(mount_dir.iterdir(), None) is None,
        )
        if state == MOUNTED:
            return
        if not settings.image_file(root).is_file():
            # A missing image file can only fail to mount; classify
            # without reaching sudo (#2685: a read of the classified
            # state, e.g. doctor on a fixture, must not run a
            # privileged mount attempt).
            raise WorktreesImageError(
                f"worktrees image file is missing: {settings.image_file(root)}"
            )
        _run(
            ["mount", "-o", "loop,compress=zstd:3,noatime", str(settings.image_file(root)), str(mount_dir)],
            sudo=True,
        )
        apply_quota_mode(mount_dir, settings.image_file(root), settings.quota_mode)


_LOOP_NAME_PATTERN = r"loop[0-9]+"


def _loop_name(device: str) -> str | None:
    """The ``loopN`` name of a whole loop device path, or None."""

    name = os.path.basename(device)
    if device != f"/dev/{name}":
        return None
    return name if re.fullmatch(_LOOP_NAME_PATTERN, name) else None


def loop_discard_max_bytes(name: str) -> int | None:
    """The loop queue's discard ceiling from sysfs, or None if unreadable."""

    try:
        text = (slotimage.SYS_BLOCK / name / "queue" / "discard_max_bytes").read_text(
            encoding="utf-8"
        )
        return int(text.strip())
    except (OSError, ValueError):
        return None


def loop_backing_mismatch(source: str, image_file: Path, point: Path) -> str | None:
    """None when ``source`` is a whole loop device backed by ``image_file``.

    The worktrees-image census check only: it stats the path sysfs
    renders, so it proves what that path now names, not the inode
    the kernel holds (a namespace-relative rendering, or a symlink
    swapped in at the rendered path, can mislead it). The
    reservation image does not use it; see
    :func:`_reservation_loop_mismatch`.
    """

    name = _loop_name(source)
    if name is None:
        return f"the mount at {point} comes from {source}, not a loop device"
    try:
        backing = (slotimage.SYS_BLOCK / name / "loop" / "backing_file").read_text(
            encoding="utf-8", errors="surrogateescape"
        ).removesuffix("\n")
        held, image = os.stat(backing), os.stat(image_file)
    except OSError as exc:
        return f"the backing file of {source} at {point} cannot be compared ({exc})"
    if (held.st_dev, held.st_ino) != (image.st_dev, image.st_ino):
        return f"the mount at {point} is backed by {backing}, not by {image_file}"
    return None


def _image_helper(operation: str, device: str, image_file: Path) -> None:
    """One verified loop operation in the root helper, through sudo.

    The ``--`` matches the slot-image helper argv an auditor grants.
    """

    helper = Path(__file__).resolve().with_name("imagehelper.py")
    _run(
        ["--", os.path.realpath(sys.executable), "-I", str(helper),
         operation, device, str(image_file)],
        sudo=True,
    )


def _reservation_loop_mismatch(
    source: str, image_file: Path, point: Path
) -> str | None:
    """None when the kernel proves ``source`` is a plain view of the image.

    LOOP_GET_STATUS64 device+inode, offset, size limit and the
    read-only flag, checked in the root helper (a loop device is not
    unprivileged-readable, and the helper also proves the image is
    the invoking user's). Only ensure and launch call this;
    read-only classification runs no privileged call.
    """

    if _loop_name(source) is None:
        return f"the mount at {point} comes from {source}, not a loop device"
    try:
        _image_helper("verify-loop", source, image_file)
    except WorktreesImageError as exc:
        return f"the loop device {source} at {point} is not verified: {exc}"
    return None


def _detach_loop(device: str, image_file: Path) -> None:
    """Detach a self-attached device and remove it from the loop pool.

    ``discard_max_bytes=0`` is one-way for a loop device's lifetime
    (M0: it survives detach and rebind, and raising it is EINVAL), so
    returning the device would silently take trim from the next ext4
    or worktrees image handed it. The helper re-proves the backing
    on the descriptor it detaches, then LOOP_CTL_REMOVE.
    """

    _image_helper("detach-remove-loop", device, image_file)


def _cleanup_own_loop(device: str, image_file: Path, context: str) -> str | None:
    """Detach/remove a self-attached device; the combined failure, or None.

    A removal failure is never suppressed: a discard-incapable
    device left in the pool is exactly what M0 said not to return,
    so it rides on the refusal that caused the cleanup.
    """

    try:
        _detach_loop(device, image_file)
    except WorktreesImageError as exc:
        return f"{context}; detaching and removing {device} also failed: {exc}"
    return None


def _loop_attachments(image_file: Path) -> list[str]:
    """Devices ``losetup -j`` matches, by kernel backing, to the image."""

    holders = _run(["losetup", "-j", str(image_file)], sudo=True).stdout.strip()
    # Real output is ``/dev/loop7: [0803]:1234 (/path)``: the device
    # field carries a trailing colon.
    return [
        line.split(":", 1)[0].strip()
        for line in holders.splitlines()
        if line.split(":", 1)[0].strip()
    ]


def attach_loop(
    image_file: Path, *, mount_point: Path | None = None
) -> tuple[str, bool]:
    """Attach ``image_file`` to a loop device with discard disabled.

    Census first (``losetup -j``, matched by the kernel on backing
    dev+ino): one attachment is reused, one whose *root* is mounted
    elsewhere (not at ``mount_point``) refuses by name, more than
    one refuses by name. Subvolume binds alone do not refuse: they
    keep the superblock and loop alive after the root is unmounted,
    and re-mounting the root beside them is the recovery, exactly as
    :func:`_reservation_mount_refusal` refuses only a second root.
    A fresh attach is deliberately *not*
    ``--nooverlap``: that flag returns an attachment another hand
    made in the census-to-attach race, indistinguishable from this
    call's own, so a later cleanup could detach somebody else's
    device. A plain ``--find`` always creates this call's device
    (M0 measured a second plain attach succeeding); a census again
    after it refuses, detaching only that device, when the race
    left two. The device is then kernel-verified (backing, offset,
    size limit, read-only) before the queue's ``discard_max_bytes``
    is written 0 through the privileged gateway (``tee``, never a
    root shell) and read back unprivileged. Returns ``(device,
    attached_here)``: whether this call made the attachment (and
    therefore owns detaching it on refusal).
    """

    devices = _loop_attachments(image_file)
    if len(devices) > 1:
        raise WorktreesImageError(
            f"reservation-image-identity-mismatch: {image_file} has {len(devices)} loop attachments "
            f"({', '.join(devices)}); refusing to guess which holds it"
        )
    device: str
    attached_here = False
    if devices:
        device = devices[0]
        foreign = [
            entry.mount_point
            for entry in host_mount_table()
            if entry.source == device
            and entry.root == "/"
            and entry.mount_point != mount_point
        ]
        if foreign:
            raise WorktreesImageError(
                f"reservation-image-identity-mismatch: {image_file} is attached as {device} and "
                f"mounted at {foreign[0]}, not at {mount_point}; refusing"
            )
    else:
        device = _run(
            ["losetup", "--find", "--show", str(image_file)], sudo=True
        ).stdout.strip()
        attached_here = True
    name = _loop_name(device)
    if name is None:
        # Refuse without detaching: the name is unvalidated, so this
        # step cannot prove the device is its own to detach.
        raise WorktreesImageError(
            f"losetup returned {device!r} for {image_file}, not a loop device"
        )
    try:
        if attached_here:
            now = _loop_attachments(image_file)
            if now != [device]:
                raise WorktreesImageError(
                    "reservation-image-identity-mismatch: "
                    f"{image_file} has loop attachments {', '.join(now) or 'none'} "
                    f"after attaching {device}; refusing to guess which holds it"
                )
        _image_helper("verify-loop", device, image_file)
        _run(
            ["tee", f"/sys/block/{name}/queue/discard_max_bytes"],
            sudo=True,
            stdin="0",
        )
        if loop_discard_max_bytes(name) != 0:
            raise WorktreesImageError(
                f"reservation-image-discard-capable: discard_max_bytes for {device} "
                    "did not read back 0; "
                "refusing to mount a discard-capable reservation image"
            )
    except BaseException as exc:
        # Detach only a device this call attached. A reused device
        # predates this call; refusing without detaching leaves it
        # for its owner (or doctor) instead of tearing down state
        # this step does not own.
        if attached_here:
            failure = _cleanup_own_loop(device, image_file, str(exc))
            if failure is not None:
                raise WorktreesImageError(failure) from exc
        raise
    return device, attached_here


def _enable_simple_quotas(mount_dir: Path, image_file: Path) -> None:
    """Enable simple quotas on a fresh reservation image, never full.

    ``apply_quota_mode`` falls back to a plain ``quota enable``
    (full qgroups) when ``--simple`` fails, which would persist a
    mode this design forbids. Here: already-simple is fine, quotas
    off gets ``--simple`` only, anything else refuses.
    """

    mode = quota_mode_at(mount_dir, image_file)
    if mode == "simple":
        return
    if mode != "none":
        raise WorktreesImageError(
            f"reservation-image-quota-mode: quota mode is {mode}, not simple; refusing"
        )
    _run(["btrfs", "quota", "enable", "--simple", str(mount_dir)], sudo=True)
    if quota_mode_at(mount_dir, image_file) != "simple":
        raise WorktreesImageError(
            "reservation-image-quota-mode: quota mode is not simple after enable; refusing"
        )


# --- reservation extent attestation (#2814 S2) ---------------------------
#
# M0 settled the shape: st_blocks alone passes a reflinked backing
# (full coverage, SHARED on every extent) and FIEMAP alone cannot see
# NOCOW, so both run. Coverage must be [0, N) with no gap or overlap;
# UNWRITTEN is the normal fallocated state, and every other flag bit
# -- SHARED, INLINE, DELALLOC, UNKNOWN, ENCODED, a bit this code
# predates -- refuses rather than being read as allocated.

_FIEMAP_FLAG_NAMES = {
    0x0001: "LAST",
    0x0002: "UNKNOWN",
    0x0004: "DELALLOC",
    0x0008: "ENCODED",
    0x0080: "DATA_ENCRYPTED",
    0x0100: "NOT_ALIGNED",
    0x0200: "DATA_INLINE",
    0x0400: "DATA_TAIL",
    0x0800: "UNWRITTEN",
    0x1000: "MERGED",
    0x2000: "SHARED",
}
_FIEMAP_ALLOWED = 0x0001 | 0x0800
_FS_IOC_FIEMAP = 0xC020660B
_FS_IOC_GETFLAGS = 0x80086601
_FS_NOCOW_FL = 0x00800000


@dataclasses.dataclass(frozen=True)
class FileExtent:
    """One FIEMAP extent: logical offset, length and raw flags."""

    logical: int
    length: int
    flags: int


@dataclasses.dataclass(frozen=True)
class ReservationAttestation:
    """Extent attestation of one reservation image file."""

    size_bytes: int
    covered_bytes: int
    allocated_bytes: int
    extents: int
    nocow: bool
    problems: tuple[str, ...]

    @property
    def ok(self) -> bool:
        """Whether the image attested cleanly, with no problem."""

        return not self.problems


def extent_problems(
    extents: Sequence[FileExtent], size_bytes: int
) -> tuple[int, tuple[str, ...]]:
    """Covered bytes and why ``extents`` do not fully allocate [0, N).

    Pure, so the sparse, hole-punched, reflinked and inline shapes
    M0 measured are gate tests without a kernel. An extent may run
    past the end of file (fallocate rounds to blocks); only its
    part inside [0, N) covers anything.
    """

    problems: list[str] = []
    covered = 0
    cursor = 0
    for extent in sorted(extents, key=lambda item: (item.logical, item.length)):
        bad = extent.flags & ~_FIEMAP_ALLOWED
        if bad:
            named = [
                name for bit, name in _FIEMAP_FLAG_NAMES.items() if bad & bit
            ]
            unnamed = bad & ~sum(_FIEMAP_FLAG_NAMES)
            if unnamed:
                named.append(f"flags 0x{unnamed:x}")
            problems.append(
                f"extent at {extent.logical} carries {', '.join(named)}"
            )
        if extent.length <= 0:
            problems.append(f"extent at {extent.logical} has no length")
            continue
        if extent.logical < 0 or extent.logical >= size_bytes:
            problems.append(f"extent at {extent.logical} lies outside [0, {size_bytes})")
            continue
        if extent.logical > cursor:
            problems.append(f"gap [{cursor}, {extent.logical}) is not allocated")
        elif extent.logical < cursor:
            problems.append(f"extent at {extent.logical} overlaps coverage to {cursor}")
        end = min(extent.logical + extent.length, size_bytes)
        if end > cursor:
            covered += end - max(cursor, extent.logical)
            cursor = end
    if cursor < size_bytes:
        problems.append(f"gap [{cursor}, {size_bytes}) is not allocated")
    return covered, tuple(problems)


def _fiemap_extents(descriptor: int) -> list[FileExtent]:
    """Every FIEMAP extent of an open file, following LAST."""

    extents: list[FileExtent] = []
    start = 0
    while True:
        count = 512
        buffer = bytearray(
            struct.pack("=QQIIII", start, 0xFFFFFFFFFFFFFFFF, 0, 0, count, 0)
            + bytes(56 * count)
        )
        fcntl.ioctl(descriptor, _FS_IOC_FIEMAP, buffer, True)
        mapped = int(struct.unpack_from("=QQIIII", buffer, 0)[3])
        if mapped == 0:
            return extents
        last = False
        for index in range(mapped):
            logical, _physical, length, _r1, _r2, flags = struct.unpack_from(
                "=QQQQQI", buffer, 32 + 56 * index
            )
            extents.append(FileExtent(int(logical), int(length), int(flags)))
            start = int(logical) + int(length)
            last = bool(int(flags) & 0x0001)
        if last:
            return extents
        if start <= extents[-mapped].logical:
            raise OSError("FIEMAP made no progress")


def _inode_flags(descriptor: int) -> int:
    flags = array.array("i", [0])
    fcntl.ioctl(descriptor, _FS_IOC_GETFLAGS, flags, True)
    return int(flags[0])


def attest_reservation_image(
    image_file: Path, size_bytes: int
) -> ReservationAttestation:
    """Attest full host allocation; the caller names the refusal.

    A symlink or non-regular file, a size other than the configured
    budget, allocated blocks (``st_blocks``) below the budget, an
    unreadable FIEMAP or flag word, a gap, a shared or otherwise
    unproven extent, and a missing NOCOW flag are all problems,
    never zeros. Read-only and unprivileged.
    """

    try:
        # O_NONBLOCK so a FIFO reaches the regular-file check below
        # instead of hanging the open (the landed S1 hazard).
        descriptor = os.open(
            image_file,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK,
        )
    except OSError as exc:
        return ReservationAttestation(
            size_bytes, 0, 0, 0, False, (f"cannot open {image_file}: {exc}",)
        )
    try:
        info = os.fstat(descriptor)
        if not stat.S_ISREG(info.st_mode):
            return ReservationAttestation(
                size_bytes, 0, 0, 0, False,
                (f"{image_file} is not a regular file",),
            )
        problems: list[str] = []
        if info.st_size != size_bytes:
            problems.append(
                f"file size {info.st_size} is not the configured {size_bytes}"
            )
        allocated = info.st_blocks * 512
        if allocated < size_bytes:
            problems.append(
                f"allocated blocks cover {allocated} bytes (st_blocks), "
                f"below the configured {size_bytes}"
            )
        try:
            extents = _fiemap_extents(descriptor)
            covered, extent_issues = extent_problems(extents, size_bytes)
            problems.extend(extent_issues)
        except OSError as exc:
            extents, covered = [], 0
            problems.append(f"FIEMAP is unreadable: {exc}")
        try:
            nocow = bool(_inode_flags(descriptor) & _FS_NOCOW_FL)
        except OSError as exc:
            nocow = False
            problems.append(f"inode flags are unreadable: {exc}")
        if not nocow:
            problems.append("NOCOW is not set (chattr +C before allocation)")
        return ReservationAttestation(
            size_bytes, covered, allocated, len(extents), nocow, tuple(problems)
        )
    finally:
        os.close(descriptor)


def _underallocated(image_file: Path, size_bytes: int) -> str | None:
    attestation = attest_reservation_image(image_file, size_bytes)
    if attestation.ok:
        return None
    return (
        "reservation-image-underallocated: "
        f"{image_file} covers {attestation.covered_bytes} of {size_bytes} "
        f"bytes in {attestation.extents} extents (nocow={attestation.nocow}): "
        + "; ".join(attestation.problems)
        + "; refusing admissions and launches until the image is the "
        "fully allocated file wrkslots created"
    )


def _read_only(entry: slotimage.MountEntry) -> bool:
    return "ro" in entry.options.split(",") or "ro" in entry.super_options.split(",")


def _reservation_mount_refusal(
    mount_dir: Path,
    entries: Sequence[slotimage.MountEntry],
    image_file: Path,
    *,
    check_quota: bool = True,
    size_bytes: int | None = None,
) -> str | None:
    """Why the standing reservation mount must refuse, or None.

    Ensure and launch both re-prove it: btrfs root, no foreign root
    mount, read-write, discard disabled at queue and superblock,
    kernel-verified loop backing, and (unless ensure is about to
    enable them itself) simple quotas. A standing full- or no-quota
    mount therefore never launches, even when an establishing load
    only warned and left the classified state ``mounted``.
    """

    standing = [entry for entry in entries if entry.mount_point == mount_dir]
    if not standing:
        return None
    if len(standing) > 1:
        # Table order is not stacking evidence (#2178), and S1 does
        # not collapse duplicates: any stack refuses rather than
        # guessing which layer writes would reach.
        return (
            f"reservation-image-identity-mismatch: {len(standing)} mounts "
            f"stacked at {mount_dir}; refusing to guess which is on top"
        )
    top = standing[0]
    if top.fstype != "btrfs" or top.root != "/":
        return (
            f"reservation-image-identity-mismatch: mount at {mount_dir} is "
            f"{top.fstype} root {top.root}, not the btrfs image root"
        )
    foreign = [
        entry.mount_point
        for entry in entries
        if entry.source == top.source
        and entry.root == "/"
        and entry.mount_point != mount_dir
    ]
    if foreign:
        return (
            f"reservation-image-identity-mismatch: image is also mounted "
            f"at {foreign[0]}, not only at {mount_dir}; refusing"
        )
    name = _loop_name(top.source)
    if name is None:
        return f"reservation-image-identity-mismatch: mount at {mount_dir} comes from {top.source}, not a loop device"
    if _read_only(top):
        return (
            f"reservation-image-identity-mismatch: image at {mount_dir} "
            "is mounted read-only; refusing"
        )
    # M0: the zero queue is the real FITRIM barrier, but a standing
    # `discard` superblock option names another hand remounting it;
    # refuse either. `nodiscard` never appears in mountinfo, so only
    # the positive token is evidence.
    if any(
        token == "discard" or token.startswith("discard=")
        for token in top.super_options.split(",")
    ):
        return (
            f"reservation-image-discard-capable: image at {mount_dir} "
            f"is mounted with discard ({top.super_options}); refusing"
        )
    discard = loop_discard_max_bytes(name)
    if discard != 0:
        return (
            f"reservation-image-discard-capable: image at {mount_dir} "
            f"(discard_max_bytes={discard}); refusing launches and admissions"
        )
    mismatch = _reservation_loop_mismatch(top.source, image_file, mount_dir)
    if mismatch is not None:
        return f"reservation-image-identity-mismatch: {mismatch}"
    try:
        attached = _loop_attachments(image_file)
    except WorktreesImageError as exc:
        return f"reservation-image-identity-mismatch: loop census failed: {exc}"
    if attached != [top.source]:
        return (
            "reservation-image-identity-mismatch: "
            f"{image_file} has loop attachments {', '.join(attached) or 'none'}, "
            f"not only {top.source}; refusing"
        )
    if size_bytes is not None:
        under = _underallocated(image_file, size_bytes)
        if under is not None:
            return under
    if check_quota:
        mode = quota_mode_at(mount_dir, image_file)
        if mode != "simple":
            return (
                f"reservation-image-quota-mode: quota mode is {mode}, "
                "not simple; refusing"
            )
    return None


def _check_standing_reservation(
    mount_dir: Path, entries: Sequence[slotimage.MountEntry], image_file: Path
) -> None:
    """Ensure's standing branch: identity, then simple quotas or refusal.

    Quotas off gets ``--simple`` only; full qgroups refuse with no
    fallback, exactly as a fresh mount.
    """

    refusal = _reservation_mount_refusal(
        mount_dir, entries, image_file, check_quota=False
    )
    if refusal is not None:
        raise WorktreesImageError(refusal)
    _enable_simple_quotas(mount_dir, image_file)


def ensure_reservation_image_mounted(
    root: Path,
    control: Path,
    settings: ReservationImageSettings,
) -> None:
    """Mount the reservation image if needed, discard disabled throughout.

    Mirrors :func:`ensure_image_mounted`'s locking discipline under
    the reservation records lock. The image must already exist
    (`reservation-image create`); a missing file refuses, and extent
    attestation runs before any mount judgement, so a hole punched
    by another hand is caught at the next ensure. After a fresh
    mount the quota mode must read ``simple`` or the mount is torn
    down and refused: the reservation image never runs full
    qgroups.
    """

    mount_dir = reservation_image_mount_dir(control)
    image_file = settings.image_file(root)
    if not os.path.lexists(image_file):
        raise WorktreesImageError(
            f"reservation image file does not exist: {image_file}; "
            "create it with 'wrkslots reservation-image create'"
        )
    under = _underallocated(image_file, settings.size_bytes)
    if under is not None:
        raise WorktreesImageError(under)
    entries = host_mount_table()
    if mount_dir.is_dir() and classify_mount(
        mount_dir,
        entries,
        slots_dir_exists=True,
        slots_dir_empty=next(mount_dir.iterdir(), None) is None,
    ) == MOUNTED:
        _check_standing_reservation(mount_dir, entries, image_file)
        return
    with _records_lock(control, reservation=True):
        mount_dir.mkdir(parents=True, exist_ok=True)
        entries = host_mount_table()
        state = classify_mount(
            mount_dir,
            entries,
            slots_dir_exists=True,
            slots_dir_empty=next(mount_dir.iterdir(), None) is None,
        )
        if state == MOUNTED:
            _check_standing_reservation(mount_dir, entries, image_file)
            return
        if state != NOT_MOUNTED:
            raise WorktreesImageError(
                f"reservation image mount point {mount_dir} is {state}; refusing"
            )
        device, attached_here = attach_loop(image_file, mount_point=mount_dir)
        try:
            _run(
                [
                    "mount",
                    "-o",
                    "compress=zstd:3,noatime,nodiscard",
                    device,
                    str(mount_dir),
                ],
                sudo=True,
            )
            _enable_simple_quotas(mount_dir, image_file)
        except BaseException as exc:
            # The mount itself may be what failed, so its umount is
            # best-effort; a device left behind is not.
            with contextlib.suppress(WorktreesImageError):
                _run(["umount", str(mount_dir)], sudo=True)
            if attached_here:
                failure = _cleanup_own_loop(device, image_file, str(exc))
                if failure is not None:
                    raise WorktreesImageError(failure) from exc
            raise


def proven_reservation_mount(
    root: Path,
    control: Path,
    settings: ReservationImageSettings,
    *,
    entries: Sequence[slotimage.MountEntry] | None = None,
) -> slotimage.MountEntry | str:
    """The one proven standing mount entry, or why admissions pause.

    The whole launch proof minus the slot: mounted btrfs root,
    kernel-verified loop, one attachment, discard disabled, full
    extents, simple quotas. Privileged reads included -- this is
    the writer's check, never status's. The entry comes from the
    same single table read the proof judged (a stack refuses
    there), so a caller never re-reads the table and guesses which
    layer is on top.
    """

    mount_dir = reservation_image_mount_dir(control)
    table = list(entries) if entries is not None else host_mount_table()
    standing = [entry for entry in table if entry.mount_point == mount_dir]
    if not standing:
        return (
            f"reservation-image-identity-mismatch: image is not mounted "
            f"at {mount_dir}; refusing"
        )
    refusal = _reservation_mount_refusal(
        mount_dir, table, settings.image_file(root), size_bytes=settings.size_bytes
    )
    if refusal is not None:
        return refusal
    return standing[0]  # the refusal above left exactly one


def create_reservation_image(
    root: Path, control: Path, settings: ReservationImageSettings
) -> Path:
    """Create, format and mount the budget image (#2814 S2).

    Order is the M0 order and every step is proven, not assumed: a
    zero-byte 0600 file, ``chattr +C`` with NOCOW read back from the
    inode (on a host where +C silently does nothing this refuses),
    ``fallocate`` over the whole [0, N), extent attestation,
    ``mkfs.btrfs -K`` (no discard), attestation again, then the S1
    ensure -- explicit loop, queue discard 0 read back,
    ``nodiscard``, simple quotas only. Anything at the path refuses;
    a failure before the formatted image is proven removes only the
    file this call created. A mount failure after that keeps the
    valid image, which any establishing load retries.

    The whole create holds the reservation records lock ensure
    takes: after ``fallocate`` an unformatted or being-formatted
    file already passes attestation, so without it a concurrent
    establishing load could loop-attach and try to mount the image
    during ``mkfs``. Under the lock it waits (or refuses by name
    when the lock timeout runs out) and reclassifies afterwards,
    and a second create reaches the already-exists refusal. The
    lock is thread-reentrant, so the final ensure cannot
    self-deadlock.
    """

    with _records_lock(control, reservation=True):
        return _create_reservation_image_locked(root, control, settings)


def _create_reservation_image_locked(
    root: Path, control: Path, settings: ReservationImageSettings
) -> Path:
    """Create under the reservation records lock; see the caller."""

    image_file = settings.image_file(root)
    if os.path.lexists(image_file):
        raise WorktreesImageError(
            f"reservation image already exists: {image_file}; refusing to "
            "overwrite anything"
        )
    image_file.parent.mkdir(parents=True, exist_ok=True)
    try:
        descriptor = os.open(
            image_file, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_CLOEXEC, 0o600
        )
    except FileExistsError:
        # Something outside wrkslots won the gap after the check.
        raise WorktreesImageError(
            f"reservation image already exists: {image_file}; refusing to "
            "overwrite anything"
        ) from None
    try:
        try:
            _run(["chattr", "+C", str(image_file)])
            if not _inode_flags(descriptor) & _FS_NOCOW_FL:
                raise WorktreesImageError(
                    "reservation-image-underallocated: chattr +C left NOCOW "
                    f"unset on {image_file}; the host file system cannot "
                    "hold a reservation image"
                )
            os.posix_fallocate(descriptor, 0, settings.size_bytes)
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
        under = _underallocated(image_file, settings.size_bytes)
        if under is not None:
            raise WorktreesImageError(under)
        _run(
            [
                "mkfs.btrfs", "-K", "-f", "-m", "single", "-d", "single",
                "-L", "wrkslots-reservations", str(image_file),
            ],
            sudo=True,
        )
        under = _underallocated(image_file, settings.size_bytes)
        if under is not None:
            raise WorktreesImageError(under)
    except BaseException as exc:
        try:
            image_file.unlink()
        except OSError as cleanup:
            raise WorktreesImageError(
                f"{exc}; removing the unproven image {image_file} also "
                f"failed: {cleanup}"
            ) from exc
        if isinstance(exc, WorktreesImageError) or not isinstance(exc, Exception):
            raise
        raise WorktreesImageError(
            f"creating the reservation image {image_file} failed: {exc}"
        ) from exc
    ensure_reservation_image_mounted(root, control, settings)
    return image_file


def reservation_slot_identity(
    slot_path: Path,
    control: Path,
    settings: ReservationImageSettings,
    root: Path,
    *,
    entries: Sequence[slotimage.MountEntry] | None = None,
    ino: int | None = None,
) -> str | None:
    """None when ``slot_path`` provably is its reservation subvolume.

    Identity is the mount-table entry: the one mount at the slot
    path (a stack at either point refuses; table order is not
    stacking evidence, #2178), on the reservation image's
    filesystem (major:minor equal to the image mount's, whose loop
    backing is verified by
    LOOP_GET_STATUS64, simple quotas re-proved), showing the
    recorded subvolume as its root, read-write, at a
    subvolume root (inode 256). ``st_dev`` is never compared: btrfs
    gives every subvolume its own anonymous st_dev.
    """

    records = load_bind_records(control, reservation=True)
    targeted = [
        (slot, item) for slot, item in records.items() if item.target == str(slot_path)
    ]
    if len(targeted) > 1:
        return (
            "reservation-image-identity-mismatch: several reservation "
            f"records target {slot_path}"
        )
    if targeted:
        record = targeted[0][1]
    elif slot_path.name in records:
        record = records[slot_path.name]
        if record.target is not None:
            return (
                "reservation-image-identity-mismatch: reservation slot "
                f"{slot_path.name} is recorded at {record.target}, not {slot_path}"
            )
    else:
        return f"no reservation bind record names {slot_path}"
    table = list(entries) if entries is not None else host_mount_table()
    mount_dir = reservation_image_mount_dir(control)
    image_entries = [entry for entry in table if entry.mount_point == mount_dir]
    slot_entries = [entry for entry in table if entry.mount_point == slot_path]
    if not image_entries:
        return f"reservation image is not mounted at {mount_dir}"
    # Also refuses a stack at the image point, so one entry remains.
    refusal = _reservation_mount_refusal(
        mount_dir, table, settings.image_file(root), size_bytes=settings.size_bytes
    )
    if refusal is not None:
        return refusal
    image_entry = image_entries[0]
    if len(slot_entries) > 1:
        return (
            f"reservation-image-identity-mismatch: {len(slot_entries)} mounts "
            f"stacked at {slot_path}; refusing to guess which is on top"
        )
    if not slot_entries:
        return f"reservation slot {slot_path.name} is not mounted at {slot_path}"
    slot_entry = slot_entries[0]
    if _read_only(slot_entry):
        return (
            f"reservation-image-identity-mismatch: mount at {slot_path} "
            "is read-only; refusing"
        )
    if slot_entry.device != image_entry.device:
        return (
            f"reservation-image-identity-mismatch: mount at {slot_path} is on device {slot_entry.device}, "
            f"not the reservation image device {image_entry.device}"
        )
    wanted_root = f"/{record.subvolume}"
    if slot_entry.root != wanted_root:
        return (
            f"reservation-image-identity-mismatch: mount at {slot_path} shows root {slot_entry.root}, "
            f"not the recorded subvolume {wanted_root}"
        )
    actual_ino = ino
    if actual_ino is None:
        try:
            actual_ino = slot_path.stat().st_ino
        except OSError as exc:
            return f"cannot stat reservation slot {slot_path}: {exc}"
    if actual_ino != 256:
        return f"reservation-image-identity-mismatch: {slot_path} is not a subvolume root (inode {actual_ino}, not 256)"
    return None


def assert_reservation_launch_ok(
    control: Path,
    slot: str,
    slot_path: Path,
    settings: ReservationImageSettings | None,
    root: Path,
) -> None:
    """Refuse launching ``slot`` unless its reservation identity holds.

    Slots with no reservation bind record are not reservation slots
    and pass untouched. A slot WITH a record but no configured
    reservation image refuses: records outliving their key must
    never launch onto bare slot paths.
    """

    records = load_bind_records(control, reservation=True)
    targeted = [
        name for name, item in records.items() if item.target == str(slot_path)
    ]
    if slot not in records and not targeted:
        return
    if targeted and slot not in targeted:
        raise WorktreesImageError(
            "reservation-image-identity-mismatch: "
            f"{slot_path} is the recorded reservation target of "
            f"{', '.join(sorted(targeted))}, not {slot}; refusing to launch"
        )
    if settings is None:
        raise WorktreesImageError(
            f"reservation-image-not-configured: slot {slot} cannot launch: "
            "reservations/bind-records.json "
            "names it but reservation_image is not configured on this host; "
            "remedy: restore the reservation_image section or retire the slot"
        )
    reason = reservation_slot_identity(slot_path, control, settings, root)
    if reason is not None:
        raise WorktreesImageError(
            f"reservation slot {slot} cannot launch: {reason}; "
            "remedy: mount the reservation image (any wrkslots command "
            "re-establishes it) or repair the bind"
        )


def assert_reservation_box_cwd_ok(
    control: Path,
    cwd: Path,
    settings: ReservationImageSettings | None,
    root: Path,
    slot_roots: Sequence[Path],
) -> None:
    """Refuse a coordinator box whose cwd is in an unproven reservation slot.

    A box is writable across the project, so landing it inside a
    recorded slot whose identity fails would write the bare host
    directory under an unmounted (or wrong, or full-quota) image,
    exactly what the slot launch check refuses (#2814). The cwd is
    judged as spelled and with links resolved. A cwd elsewhere is
    not a reservation launch and passes; the box's wider writable
    roots remain the coordinator's own responsibility, stated in
    the guide.
    """

    records = load_bind_records(control, reservation=True)
    views = {cwd, Path(os.path.realpath(cwd))}
    for slot in sorted(records):
        record = records[slot]
        paths = (
            [Path(record.target)]
            if record.target is not None
            else [base / slot for base in slot_roots]
        )
        for path in paths:
            if any(view == path or path in view.parents for view in views):
                assert_reservation_launch_ok(control, slot, path, settings, root)
                return


#: Bound for one privileged (sudo) command. A wedged mount or
#: umount must fail its own command, never freeze every wrkslots
#: command behind the records lock (#2178).
_SUDO_TIMEOUT_SECONDS = 120.0


def _root_mount_id(mountinfo: Path) -> int | None:
    """The mount ID of the root mount in one mountinfo table."""

    try:
        text = mountinfo.read_text(encoding="utf-8", errors="surrogateescape")
    except OSError:
        return None
    for line in text.splitlines():
        fields = line.split()
        if len(fields) >= 5 and fields[4] == "/":
            try:
                return int(fields[0])
            except ValueError:
                return None
    return None


def _mount_namespace_state() -> bool | None:
    """True in the host namespace, False in a peer one, None unknown.

    The namespace-link comparison is refused (EACCES) in agent
    shells, so it cannot be the only evidence: mountinfo is
    world-readable, and the root mount's ID differs between
    namespaces, so the root IDs decide whenever the links cannot
    be read. Unknown is fail-closed for every caller: privileged
    mount work runs in the host namespace regardless, and bind
    truth reads refuse rather than judge from a peer table.
    """

    try:
        return os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt")
    except OSError:
        pass
    own = _root_mount_id(Path("/proc/self/mountinfo"))
    host = _root_mount_id(Path("/proc/1/mountinfo"))
    if own is None or host is None:
        return None
    return own == host


def _in_host_mount_namespace() -> bool:
    """Whether this process provably sits in the host mount namespace."""

    return _mount_namespace_state() is True


def host_mount_table(
    *, timeout: float | None = None
) -> list[slotimage.MountEntry]:
    """The host namespace's mount table (pid 1's view).

    Bind truth lives in the host namespace: a bind made private in a
    caller's private namespace stays shared in the host table, so
    every classification, peer-view and unmount decision here reads
    the host table (#1733 namespace form). An unreadable host table
    refuses: judging binds from a peer namespace's table is how a
    shared bind once read as private.

    A ``timeout`` asks for the bounded shape a budget needs
    (#3187), and that shape doesn't first ask which namespace this
    process sits in.  The question itself reads both tables direct
    whenever the namespace links are refused, which would put an
    unbounded read in front of the bounded one, and its answer
    changes nothing here anyway: a coordinator box reads the host
    fresh through the user manager, the way ``slotimage`` already
    did there, and everywhere else pid 1's table is the host's
    whether this process shares it or not.  ``slotimage`` puts
    that second read in a killable child -- supervised inside a
    scope, a bounded process group outside one -- so the
    timeout clips it rather than merely pricing it afterwards.  The plain call
    keeps its old route, own table where the namespace is provably
    the host's, because its many callers didn't ask for a child.
    """

    try:
        if timeout is not None and slotimage.box_kind() == "coordinator":
            return slotimage.verification_table(fresh=True, timeout=timeout)
        if timeout is None:
            if _mount_namespace_state() is True:
                return slotimage.mount_table()
            return slotimage.mount_table(Path("/proc/1/mountinfo"))
        return slotimage.mount_table(Path("/proc/1/mountinfo"), timeout=timeout)
    except slotimage.ImageError as exc:
        raise WorktreesImageError(
            f"cannot read the host mount table (/proc/1/mountinfo): {exc}; "
            "refusing to judge binds from this namespace's table"
        ) from exc


def _check_capped_result(
    result: subprocess.CompletedProcess[str],
    stdout_limit: int | None,
    stderr_limit: int | None,
) -> None:
    """Refuse a supervised result over a cap, or not UTF-8, by name.

    The supervised protocol has no cap seam (#3487), so a capped
    caller checks what came back rather than pretending the bound
    held while the command ran.  The words are the bounded
    runner's, since a row mustn't say which route read the command.
    """

    for text, limit in ((result.stdout, stdout_limit), (result.stderr, stderr_limit)):
        raw = text.encode("utf-8", "surrogateescape")
        if limit is not None and len(raw) > limit:
            raise WorktreesImageError(f"output exceeds {limit} bytes")
        try:
            raw.decode("utf-8")
        except UnicodeDecodeError:
            raise WorktreesImageError("output is not UTF-8") from None


def _run_result(
    argv: list[str],
    *,
    sudo: bool = False,
    timeout: float | None = None,
    stdin: str | None = None,
    stdout_limit: int | None = None,
    stderr_limit: int | None = None,
    term_grace_seconds: float | None = None,
    reap_seconds: float | None = None,
) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """One command's result and routed command line, nonzero included.

    ``_run`` turns a nonzero result into this module's usual refusal.
    A read-only caller that reports the command's own stderr as a gap
    instead (the redirection census) needs the result itself, since
    the refusal text carries the routed command in front of it and
    parsing that back apart would guess at where the command ends.
    Output caps and strict UTF-8 (#3487) arrive as this module's
    error in the runner's exact words, so a status caller that
    already turns that error into a quiet answer isn't crashed by
    a command that wrote too much.
    """

    command = (["sudo", "-n"] if sudo else []) + argv
    if sudo and not _in_host_mount_namespace():
        # Mount operations must land in the host namespace: executed
        # in a caller's private namespace, a bind's make-private
        # privatises only the caller's copy and the host copy stays
        # shared. The user-manager service joins the host namespace
        # (PrivateMounts=no), exactly the back-out form.
        command = [
            "systemd-run", "--user", "--wait", "--pipe", "--collect",
            "-p", "PrivateMounts=no", "--", *command,
        ]
    if sudo:
        refused = privexec.refusal(command, "worktreesimage._run")  # #2685
        if refused is not None:
            raise WorktreesImageError(refused)
    # #2659: an unprivileged sbin tool (btrfs here) is resolved through PATH,
    # then /usr/sbin and /sbin, since a service unit's PATH may lack them. A
    # privileged command keeps its bare name (sudo resolves it through its own
    # secure path) and its exact command line. An unprivileged command under
    # supervision is journaled with the resolved path, which is also the argv
    # of the process it starts. Messages keep naming the command as written.
    executed = command if sudo else [slotimage.admin_program(argv[0]), *argv[1:]]
    bound = timeout if timeout is not None else (_SUDO_TIMEOUT_SECONDS if sudo else None)
    if stdin is not None and supervise.active():
        # The supervised spawn protocol carries no stdin payload; fail
        # closed rather than bypass supervision discipline (#2392 B6).
        # Stdin helpers (the loop discard write) run at config load,
        # outside removal scopes.
        raise WorktreesImageError(
            f"{' '.join(command)} cannot run with stdin under supervision"
        )
    if supervise.active() and bound is not None:
        # #2392 seat B6: a killable child with a hard deadline; a timeout
        # raises supervise.Abandoned (the privileged command may still run)
        # and no further mount call follows in this scope.
        operation = _supervised_operation(argv)
        result = supervise.run_command(
            executed,
            op=operation,
            timeout=bound,
            result="delete-timeout" if operation == "delete" else "unmount-timeout",
        )
        if stdout_limit is not None or stderr_limit is not None:
            _check_capped_result(result, stdout_limit, stderr_limit)
    elif bound is not None:
        # A bounded command runs in its own session, and a timeout
        # brings the caller back under a bound after killing the
        # group it can reach (#3187).  The supervised branch above
        # already tainted its scope through its child; this one
        # used ``subprocess.run(timeout=...)``, which kills the
        # ``sudo`` or ``systemd-run`` wrapper and then waits without
        # a bound for pipes its helper may still hold.  The helper
        # itself isn't always gone: a transient service's parent is
        # the user manager, and a root command can outlive ``sudo``.
        try:
            result = slotimage.run_bounded_text(
                executed,
                timeout=bound,
                input=stdin,
                stdout_limit=stdout_limit,
                stderr_limit=stderr_limit,
                term_grace_seconds=term_grace_seconds,
                reap_seconds=reap_seconds,
            )
        except subprocess.TimeoutExpired:
            raise WorktreesImageTimeout(
                f"{' '.join(command)} timed out after {bound:g}s"
            ) from None
        except (slotimage.CommandOutputLimit, slotimage.CommandOutputNotUtf8) as exc:
            raise WorktreesImageError(str(exc)) from None
    else:
        # Only an unprivileged command nobody bounded reaches here,
        # and it keeps the runner it always had.
        result = subprocess.run(
            executed, capture_output=True, text=True, check=False, input=stdin
        )
    return result, command


def _run(
    argv: list[str],
    *,
    sudo: bool = False,
    timeout: float | None = None,
    stdin: str | None = None,
) -> subprocess.CompletedProcess[str]:
    result, command = _run_result(argv, sudo=sudo, timeout=timeout, stdin=stdin)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise WorktreesImageError(f"{' '.join(command)} failed: {detail}")
    return result


def btrfs_read_command(
    argv: list[str],
    *,
    sudo: bool = False,
    timeout: float,
    stdout_limit: int,
    stderr_limit: int,
    term_grace_seconds: float | None = None,
    reap_seconds: float | None = None,
) -> subprocess.CompletedProcess[str]:
    """One bounded btrfs reading, with a nonzero exit returned, not raised.

    The command takes ``_run``'s routing whole: ``sudo -n`` and the
    host mount namespace for a privileged reading, the sbin search
    for an unprivileged one, and the privileged-exec policy either
    way. A timeout still raises ``WorktreesImageTimeout``, because
    its helper may outlive the wrapper. Only the exit status belongs
    to the caller, who is pricing storage and can name a failed
    reading as a gap in its own row.  The caller names both output
    caps, and output that isn't UTF-8 refuses in the runner's words.
    It may also name the cleanup bounds a timeout or cap spends
    (#3487), which the bounded runner honours; supervised execution
    keeps its own abandonment discipline either way, since a tainted
    scope isn't a budget a caller can clip.  Audit doesn't run the
    census under a scope.
    """

    result, _command = _run_result(
        argv,
        sudo=sudo,
        timeout=timeout,
        stdout_limit=stdout_limit,
        stderr_limit=stderr_limit,
        term_grace_seconds=term_grace_seconds,
        reap_seconds=reap_seconds,
    )
    return result


def _supervised_operation(argv: Sequence[str]) -> str:
    """The x.removal_policy.abandoned op name of one helper command."""

    if argv[:1] == ["umount"]:
        return "unmount"
    if argv[:1] == ["mount"]:
        return "mount"
    if argv[:3] == ["btrfs", "subvolume", "delete"]:
        return "delete"
    if argv[:2] == ["btrfs", "qgroup"]:
        return "qgroup"
    return "helper"


def btrfs_number(text: str) -> int | None:
    """One number btrfs prints: plain non-negative decimal, in row range.

    The census reads every btrfs field this way in both editions, so
    a sign, an underscore, a digit from another script, or a
    magnitude no 64-bit row holds is a line that didn't parse rather
    than a number one language's parser happened to accept.
    """

    if not text or not text.isascii() or not text.isdigit():
        return None
    # Judge the significant digits rather than the width, since a
    # long field of leading zeros still names a small number.
    significant = text.lstrip("0") or "0"
    if len(significant) > 19:
        return None
    value = int(significant)
    return value if value <= _I64_MAX else None


def _qgroup_rows(text: str) -> dict[str, tuple[str, ...]]:
    """Raw ``qgroup show`` data fields by qgroup id, first line winning.

    The one place that knows the columns: ``0/256 <rfer> <excl> ...``,
    with a header whose fields aren't numbers. A line needs at least
    an id and a referenced field to count as a row at all, which is
    the shape ``_parse_qgroup_referenced`` has always accepted.
    Fields split on ASCII whitespace alone (#3487), since the
    languages' own splitting doesn't agree about control bytes
    such as ``\\x1c`` and a qgroup table must price the same either way.
    """

    rows: dict[str, tuple[str, ...]] = {}
    for line in text.split("\n"):
        fields = [field for field in re.split(r"[ \t\r\v\f]+", line) if field]
        if len(fields) >= 2 and fields[0] not in rows:
            rows[fields[0]] = tuple(fields)
    return rows


def _parse_qgroup_referenced(text: str, qgroupid: str) -> int | None:
    """Referenced bytes for one qgroup from raw ``qgroup show`` output."""

    row = _qgroup_rows(text).get(qgroupid)
    if row is None:
        return None
    try:
        return int(row[1])
    except ValueError:
        return None


def parse_qgroup_show(text: str) -> dict[str, tuple[int, int]]:
    """Referenced and exclusive bytes by qgroup id from ``qgroup show -re``.

    A row with no exclusive field, or with a field that isn't a
    plain btrfs number, isn't in the answer: its caller names the
    qgroup as missing rather than pricing half of it. The first line
    for an id wins even when it's the malformed one, since a repeated
    id means the table can't be trusted to price that subvolume.
    """

    answer: dict[str, tuple[int, int]] = {}
    for qgroupid, row in _qgroup_rows(text).items():
        if len(row) < 3:
            continue
        referenced, exclusive = btrfs_number(row[1]), btrfs_number(row[2])
        if referenced is not None and exclusive is not None:
            answer[qgroupid] = (referenced, exclusive)
    return answer


def qgroup_referenced_bytes(
    mount_point: Path, subvolume: Path, *, timeout_seconds: float | None = None
) -> int | None:
    """Referenced bytes of one subvolume, or None when unavailable.

    Each command is bounded: by ``timeout_seconds`` when given (the
    unit-proof teardown's telemetry passes a short bound, #2392 F4),
    otherwise by the privileged-command bound.
    """

    bound = _SUDO_TIMEOUT_SECONDS if timeout_seconds is None else timeout_seconds
    try:
        rootid = _run(
            ["btrfs", "inspect-internal", "rootid", str(subvolume)], timeout=bound
        ).stdout.strip()
        output = _run(
            ["btrfs", "qgroup", "show", "-re", "--raw", str(mount_point)],
            sudo=True,
            timeout=bound,
        ).stdout
    except (WorktreesImageError, slotimage.AdminToolMissing):
        # Telemetry, None when unavailable (#2659): a btrfs found nowhere is
        # unavailable too, and must never escape into the supervised removal
        # step that reads this (it would skip that step's own refusal path).
        return None
    if not rootid.isdigit():
        return None
    return _parse_qgroup_referenced(output, f"0/{rootid}")


def _quotas_enabled(mount_point: Path) -> bool:
    """Whether quota accounting is on for the file system at ``mount_point``."""

    try:
        _run(["btrfs", "qgroup", "show", str(mount_point)], sudo=True)
    except WorktreesImageError:
        return False
    return True


def _simple_quota_flag(image_file: Path) -> bool:
    """Whether the image superblock carries the simple-quota feature flag.

    The flag is sticky: once ``quota enable --simple`` sets it, ``quota
    disable`` keeps it, and a later plain ``quota enable`` runs simple
    accounting again. So flag plus quotas-enabled is the active mode.
    """

    try:
        output = _run(["btrfs", "inspect-internal", "dump-super", str(image_file)]).stdout
    except WorktreesImageError:
        return False
    return "SIMPLE_QUOTA" in output


def quota_mode_at(mount_point: Path, image_file: Path) -> str:
    """The active quota mode at a mounted image: ``none``, ``full`` or ``simple``."""

    if not _quotas_enabled(mount_point):
        return "none"
    return "simple" if _simple_quota_flag(image_file) else "full"


def apply_quota_mode(mount_point: Path, image_file: Path, quota_mode: str) -> None:
    """Enable quotas after a fresh mount, never flipping an existing mode.

    A file system that already accounts (either mode) only gets the plain
    idempotent ``quota enable`` every mount uses today; verified on
    kernel 7.1 that it never turns simple quotas back into full qgroups.
    A new file system gets ``--simple`` when configured and supported,
    falling back to a plain enable (full qgroups) when the kernel or
    btrfs-progs refuse it; ``quota_mode_at`` then reports the truth.
    """

    if _quotas_enabled(mount_point):
        _run(["btrfs", "quota", "enable", str(mount_point)], sudo=True)
        return
    if quota_mode == "simple":
        try:
            _run(["btrfs", "quota", "enable", "--simple", str(mount_point)], sudo=True)
            return
        except WorktreesImageError:
            pass
    _run(["btrfs", "quota", "enable", str(mount_point)], sudo=True)


def create_image(image_file: Path, size_bytes: int) -> None:
    """Create the sparse btrfs image. Refuses to overwrite anything.

    Order is load-bearing on a btrfs host (measured in the trial):
    the backing file must be created zero-byte, marked NOCOW
    (``chattr +C``), *then* truncated to size, *then* formatted.
    Setting ``+C`` after ``truncate`` silently leaves the flag unset
    and the host COW-fragments the image per guest write.
    """

    if image_file.exists():
        raise WorktreesImageError(f"worktrees image already exists: {image_file}")
    image_file.parent.mkdir(parents=True, exist_ok=True)
    # 0600, like the per-slot images: the file holds every slot, so no
    # other local user may read slots out of it.
    descriptor = os.open(image_file, os.O_CREAT|os.O_EXCL|os.O_WRONLY, 0o600)
    os.close(descriptor)
    try:
        _run(["chattr", "+C", str(image_file)])
        with open(image_file, "r+b") as handle:
            handle.truncate(size_bytes)
        _run(
            ["mkfs.btrfs", "-f", "-m", "single", "-d", "single", "-L", "wrkslots-worktrees", str(image_file)],
            sudo=True,
        )
    except BaseException:
        image_file.unlink(missing_ok=True)
        raise


def _ensure_mount_root_owner(mount_point: Path) -> None:
    """Give the user the image root so slot create and fence renames work.

    A fresh btrfs root is root-owned; slots are renamed and created at
    the top level in the direct layout, and rename needs write access
    to the parent. The bind layout never needed this (its mount-point
    directories live on the host), so it keeps its root-owned root.
    """

    try:
        owner = mount_point.stat().st_uid
    except OSError as exc:
        raise WorktreesImageError(f"cannot inspect mount root {mount_point}: {exc}") from exc
    if owner != os.getuid():
        _run(["chown", f"{os.getuid()}:{os.getgid()}", str(mount_point)], sudo=True)


def mount_image(
    image_file: Path,
    mount_point: Path,
    settings: WorktreesImageSettings | None = None,
) -> None:
    """Mount the image at ``mount_point`` (idempotent).

    With direct-layout ``settings`` the image root becomes the user's
    and the configured quota mode is applied after a fresh mount.
    """

    direct = settings is not None and settings.direct
    state = classify_mount(
        mount_point,
        host_mount_table(),
        slots_dir_exists=mount_point.is_dir(),
        slots_dir_empty=(next(mount_point.iterdir(), None) is None if mount_point.is_dir() else True),
    )
    if state == MOUNTED:
        if direct:
            _ensure_mount_root_owner(mount_point)
            ensure_validate_bind(mount_point)
        return
    if state in (WRONG_MOUNT, NOT_EMPTY_UNMOUNTED):
        raise WorktreesImageError(
            f"refusing to mount over {mount_point}: state is {state}; "
            "inspect the directory and any existing mount first"
        )
    if not image_file.is_file():
        raise WorktreesImageError(f"worktrees image file is missing: {image_file}")
    mount_point.mkdir(parents=True, exist_ok=True)
    _run(
        ["mount", "-o", "loop,compress=zstd:3,noatime", str(image_file), str(mount_point)],
        sudo=True,
    )
    apply_quota_mode(
        mount_point, image_file, settings.quota_mode if settings is not None else "simple"
    )
    if direct:
        _ensure_mount_root_owner(mount_point)
        ensure_validate_bind(mount_point)


def unmount_image(mount_point: Path) -> None:
    """Unmount the worktrees image from ``mount_point``.

    For the direct layout (``mount_point`` is the slots directory) the
    validate bind at ``validate_external_dir(mount_point)`` comes down
    first; unmounting the image would otherwise leave it dangling.
    """

    unmount_validate_bind(mount_point)
    _run(["umount", str(mount_point)], sudo=True)


def grow_image(image_file: Path, mount_point: Path, new_size_bytes: int) -> None:
    """Grow online: truncate, refresh loop capacity, resize to max.

    The loop-capacity refresh is required (measured): without
    ``losetup -c`` the device keeps its attach-time size and
    ``btrfs filesystem resize max`` silently keeps the old size.
    """

    current = image_file.stat().st_size
    if new_size_bytes <= current:
        raise WorktreesImageError(
            f"new size {new_size_bytes} does not exceed current apparent size {current}"
        )
    with open(image_file, "r+b") as handle:
        handle.truncate(new_size_bytes)
    holders = _run(["losetup", "-j", str(image_file)], sudo=True).stdout.strip()
    for line in holders.splitlines():
        device = line.split(":", 1)[0].strip()
        if device:
            _run(["losetup", "-c", device], sudo=True)
    _run(["btrfs", "filesystem", "resize", "max", str(mount_point)], sudo=True)


def trim_image(mount_point: Path) -> str:
    """Return freed guest blocks to the host sparse file via fstrim."""

    return _run(["fstrim", "-v", str(mount_point)], sudo=True).stdout.strip()


def is_subvolume(path: Path) -> bool:
    """True when ``path`` is a btrfs subvolume root (inode 256)."""

    try:
        return path.stat().st_ino == 256
    except OSError:
        return False


def create_slot_subvolume(path: Path, quota_bytes: int | None) -> None:
    """Create one slot directory as a btrfs subvolume, with optional quota."""

    _run(["btrfs", "subvolume", "create", str(path)], sudo=True)
    _run(["chown", f"{os.getuid()}:{os.getgid()}", str(path)], sudo=True)
    if quota_bytes is not None:
        _run(["btrfs", "qgroup", "limit", str(quota_bytes), str(path)], sudo=True)


def delete_slot_subvolume(path: Path) -> None:
    """Delete an emptied slot subvolume."""

    _run(["btrfs", "subvolume", "delete", str(path)], sudo=True)


def _content_hash(path: Path) -> str:
    import hashlib

    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while chunk := handle.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def listing_signature(root: Path) -> list[tuple[str, str, int, int, str]]:
    """Sorted (path, kind, size, mode, proof) for every migratable entry.

    Proof is the link target for a symlink and the SHA-256 of the
    contents for a file, so the migrate compare catches a same-size
    content difference, a mode change, and a retargeted link — not
    just a different listing. Special files (FIFOs, sockets, devices
    — runtime residue in build caches) are skipped: they cannot be
    copied and are never slot content, so migration neither copies
    nor compares them.
    """

    import stat as stat_module

    signature: list[tuple[str, str, int, int, str]] = []
    for current, dirs, files in os.walk(root):
        for name in dirs + files:
            entry = Path(current) / name
            relative = entry.relative_to(root).as_posix()
            if entry.is_symlink():
                mode = stat_module.S_IMODE(entry.lstat().st_mode)
                signature.append((relative, "link", 0, mode, os.readlink(entry)))
            elif entry.is_dir():
                mode = stat_module.S_IMODE(entry.stat().st_mode)
                signature.append((relative, "dir", 0, mode, ""))
            elif entry.is_file():
                info = entry.stat()
                signature.append(
                    (
                        relative,
                        "file",
                        info.st_size,
                        stat_module.S_IMODE(info.st_mode),
                        _content_hash(entry),
                    )
                )
    return sorted(signature)


def git_state_signature(root: Path) -> list[tuple[str, str, str]]:
    """Sorted (checkout, HEAD, status) for each Git checkout under root.

    A directory holding a ``.git`` entry (directory or worktree
    pointer file) contributes its ``HEAD`` and porcelain status, so
    the migrate compare also proves the copy is the same checkout in
    the same state, not merely the same bytes. A checkout Git cannot
    read contributes its error text, which must then match too.
    """

    states: list[tuple[str, str, str]] = []
    for current, dirs, _files in os.walk(root):
        directory = Path(current)
        if ".git" not in dirs and not (directory / ".git").is_file():
            continue
        relative = directory.relative_to(root).as_posix()
        values: list[str] = []
        for argv in (
            ["rev-parse", "HEAD"],
            ["status", "--porcelain=v1", "--untracked-files=no"],
        ):
            # --no-optional-locks: a copied linked worktree shares its
            # administrative directory with the original, and a status
            # refresh must never write the shared index from here.
            result = subprocess.run(
                ["git", "--no-optional-locks", "-C", str(directory), *argv],
                capture_output=True,
                text=True,
                check=False,
            )
            values.append(
                result.stdout.strip()
                if result.returncode == 0
                else f"unreadable: {(result.stderr or result.stdout).strip()}"
            )
        states.append((relative, values[0], values[1]))
        if ".git" in dirs:
            dirs.remove(".git")
    return sorted(states)


def _skip_special(directory: str, names: list[str]) -> list[str]:
    """``shutil.copytree`` ignore callback: skip special files."""

    skipped: list[str] = []
    for name in names:
        entry = Path(directory) / name
        if not entry.is_symlink() and not entry.is_dir() and not entry.is_file():
            skipped.append(name)
    return skipped


def process_inside(path: Path) -> bool:
    """Best-effort: any process whose cwd is inside ``path``."""

    target = str(path)
    try:
        proc = Path("/proc")
        entries = list(proc.iterdir())
    except OSError:
        return True
    for entry in entries:
        if not entry.name.isdigit():
            continue
        try:
            cwd = os.readlink(entry / "cwd")
        except OSError:
            continue
        if cwd == target or cwd.startswith(target + "/"):
            return True
    return False


IMAGE_MOUNT_NAME = ".slots-image"
RECORD_NAME = ".worktrees-image.json"

#: The reservation image mounts beside the worktrees image mount, and
#: its bind records live in their own file under ``reservations/`` so
#: each image's ensure pass reads only its own records (#2814).
RESERVATION_IMAGE_MOUNT_NAME = ".reservations-image"
RESERVATION_RECORD_RELATIVE = Path("reservations") / "bind-records.json"


def image_mount_dir(control: Path) -> Path:
    """Where the project image is mounted: beside the control files."""

    return control / IMAGE_MOUNT_NAME


def reservation_image_mount_dir(control: Path) -> Path:
    """Where the reservation image is mounted: beside the control files."""

    return control / RESERVATION_IMAGE_MOUNT_NAME


def record_path(control: Path, *, reservation: bool = False) -> Path:
    """The durable record of slot bind mounts, beside the registry.

    The reservation image's records live in their own file so the
    worktrees image's ensure pass can never re-bind a reservation
    slot from the wrong image.
    """

    if reservation:
        return control / RESERVATION_RECORD_RELATIVE
    return control / RECORD_NAME


@dataclasses.dataclass(frozen=True)
class BindRecord:
    """One slot's recorded bind: its subvolume and the mount's identity.

    ``mount_id`` is the ID the bind had in the mounting namespace when it
    was made (field 1 of its mountinfo line). Mount IDs are namespace-local,
    so callers match a live mount by target path, mount root (the subvolume)
    and device, exactly as the slot-image census matches its owned mounts;
    the recorded ID names this exact mount in diagnostics and records.
    """

    subvolume: str
    mount_id: int | None = None
    #: Absolute path the bind currently targets: the canonical slot path, or
    #: its fenced sibling while a removal holds the fence. Relocating the
    #: bind updates this in the same step, so re-establishing binds after a
    #: reboot or config reload never resurrects the canonical mount of a
    #: fenced slot. None in records written before targets were kept; those
    #: bind at the canonical path.
    target: str | None = None


#: A slot name, as cli.NAME_RE spells it (this module cannot import cli).
_SLOT_NAME_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")


def _reservation_record_problem(slot: str, record: BindRecord) -> str | None:
    """Why a reservation record is not a shape bind_slot could write.

    The reservation file is new, so it carries no legacy forms: the
    key is a slot name, the subvolume is that slot (``bind_slot``
    binds ``mount_dir / slot`` and records exactly that, so any
    other subvolume -- ``../../etc`` included -- is unusable), and a
    target is a normalized absolute path naming the slot or its
    fenced sibling. Containment under a slot root is judged where
    the roots are known (:func:`ensure_binds`).
    """

    if _SLOT_NAME_RE.fullmatch(slot) is None or slot in (".", ".."):
        return f"{slot!r} is not a slot name"
    if record.subvolume != slot:
        return f"slot {slot} records subvolume {record.subvolume!r}"
    if record.target is not None:
        target = Path(record.target)
        fenced = re.fullmatch(
            rf"\.{re.escape(slot)}\.fenced\.[0-9]+\.[0-9a-f]{{32}}", target.name
        )
        if (
            not target.is_absolute()
            or str(target) != record.target
            or ".." in target.parts
            or (target.name != slot and fenced is None)
        ):
            return f"slot {slot} records target {record.target!r}"
    return None


def _validate_reservation_targets(
    records: dict[str, BindRecord], slot_roots: Sequence[Path]
) -> None:
    """Refuse a recorded target outside the project's slot roots.

    ``ensure_binds`` sudo-binds a recorded target, so a target the
    project does not own a slot root for must refuse before any
    privileged call, however well-shaped it is.
    """

    for slot in sorted(records):
        target = records[slot].target
        if target is not None and Path(target).parent not in slot_roots:
            raise WorktreesImageError(
                "malformed reservation bind record: slot "
                f"{slot} targets {target}, outside the slot roots "
                f"{', '.join(str(base) for base in slot_roots)}"
            )


def load_bind_records(
    control: Path, *, reservation: bool = False
) -> dict[str, BindRecord]:
    """Recorded binds with their mount identity (the earlier string form included).

    Lock-free: writers rename a complete file into place, so a reader
    sees the whole old record or the whole new one, never a mixture.
    Absence is only a missing path: a symlink (broken or not), a
    directory, or any non-regular record refuses, never reads as no
    records. Reservation records are shape-validated besides.
    """

    path = record_path(control, reservation=reservation)
    label = "reservation bind record" if reservation else "worktrees image record"
    try:
        # O_NONBLOCK so a FIFO reaches the regular-file check below
        # instead of blocking every load until a writer appears; it
        # is harmless for a regular file.
        descriptor = os.open(
            path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
        )
    except FileNotFoundError:
        return {}
    except OSError as exc:
        raise WorktreesImageError(f"malformed {label}: {path} ({exc})") from exc
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise WorktreesImageError(f"malformed {label}: {path} is not a regular file")
        with os.fdopen(descriptor, encoding="utf-8") as handle:
            descriptor = -1
            value = json.loads(handle.read())
    except WorktreesImageError:
        raise
    except (OSError, ValueError) as exc:
        raise WorktreesImageError(f"malformed {label}: {path} ({exc})") from exc
    finally:
        if descriptor >= 0:
            os.close(descriptor)
    binds = value.get("binds") if isinstance(value, dict) else None
    if not isinstance(binds, dict) or (
        reservation and set(value) != {"binds"}
    ):
        raise WorktreesImageError(f"malformed {label}: {path}")
    records: dict[str, BindRecord] = {}
    for slot, item in binds.items():
        if isinstance(item, str) and not reservation:
            records[str(slot)] = BindRecord(subvolume=item)
        elif isinstance(item, dict) and isinstance(item.get("subvolume"), str):
            mount_id = item.get("mount_id")
            target = item.get("target")
            if reservation and (
                not set(item) <= {"subvolume", "mount_id", "target"}
                or not (mount_id is None or (isinstance(mount_id, int) and not isinstance(mount_id, bool)))
                or not (target is None or isinstance(target, str))
            ):
                raise WorktreesImageError(f"malformed {label}: {path}")
            records[str(slot)] = BindRecord(
                subvolume=item["subvolume"],
                mount_id=mount_id if isinstance(mount_id, int) else None,
                target=target if isinstance(target, str) else None,
            )
        else:
            raise WorktreesImageError(f"malformed {label}: {path}")
        if reservation:
            problem = _reservation_record_problem(str(slot), records[str(slot)])
            if problem is not None:
                raise WorktreesImageError(f"malformed {label}: {path} ({problem})")
    return records


def _load_records_for(control: Path, reservation: bool) -> dict[str, BindRecord]:
    """Load bind records, calling the old-image form without keywords.

    Internal callers use this dispatch so the old-image call shape
    stays exactly as it was before the reservation parameter
    existed (existing test fakes of ``load_bind_records`` keep
    working untouched).
    """

    if reservation:
        return load_bind_records(control, reservation=True)
    return load_bind_records(control)


def _update_records_for(
    control: Path,
    mutate: Callable[[dict[str, BindRecord]], dict[str, BindRecord]],
    reservation: bool,
) -> dict[str, BindRecord]:
    if reservation:
        return _update_bind_records(control, mutate, reservation=True)
    return _update_bind_records(control, mutate)


def _records_lock_for(control: Path, reservation: bool) -> contextlib.AbstractContextManager[None]:
    if reservation:
        return _records_lock(control, reservation=True)
    return _records_lock(control)


def load_binds(control: Path, *, reservation: bool = False) -> dict[str, str]:
    """Recorded binds: slot name to subvolume name inside the image."""

    return {
        slot: record.subvolume
        for slot, record in _load_records_for(control, reservation).items()
    }


#: The flock file serialising every bind-record read-modify-write.
RECORD_LOCK_NAME = ".worktrees-image.json.lock"


#: How long a command waits for the bind-records lock before
#: refusing. The lock is now held across sudo mounts, so an unbounded
#: wait would let one wedged holder freeze every wrkslots command on
#: the host; a bounded one fails only its own command, and the config
#: load already warns and continues on WorktreesImageError (#2178).
RECORDS_LOCK_TIMEOUT_SECONDS = 120.0


def _flock_records_until(descriptor: int, deadline: float) -> int | None:
    """Acquire the records flock, kernel-blocked until ``deadline``.

    Mirrors cli.py's ``_flock_until`` pattern without importing it
    (cli.py imports this module): try non-blocking first, then let a
    helper thread block in the kernel on a duplicated descriptor and
    hand that descriptor to the caller as the held one. If the
    deadline passes first the wait is cancelled, and a late
    acquisition by the helper is unlocked and closed at once, so it
    never acts and never leaks the lock. Returns the descriptor that
    holds the lock, or None on timeout.
    """

    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return descriptor
    except BlockingIOError:
        pass
    if time.monotonic() >= deadline:
        return None
    try:
        duplicate = os.dup(descriptor)
    except OSError:
        return None
    acquired = threading.Event()
    decision = threading.Lock()
    state: dict[str, int | bool] = {"cancelled": False, "fd": -1}

    def helper() -> None:
        try:
            fcntl.flock(duplicate, fcntl.LOCK_EX)
        except OSError:
            os.close(duplicate)
            acquired.set()
            return
        with decision:
            if state["cancelled"]:
                fcntl.flock(duplicate, fcntl.LOCK_UN)
                os.close(duplicate)
            else:
                state["fd"] = duplicate
        acquired.set()

    threading.Thread(target=helper, daemon=True).start()
    if not acquired.wait(timeout=max(0.0, deadline - time.monotonic())):
        with decision:
            held = state["fd"]
            if isinstance(held, int) and held >= 0:
                # The helper acquired in the gap between its publish
                # and our timeout: the lock is ours, so use it rather
                # than leaking it on the duplicate descriptor.
                return held
            state["cancelled"] = True
        return None
    held = state["fd"]
    return held if isinstance(held, int) and held >= 0 else None


#: Records locks this thread already holds, by lock path. The lock is
#: reentrant for its holder: bind establishment holds it across a
#: whole re-check-and-bind section whose steps themselves update
#: records through ``_update_bind_records`` (#2178).
_RECORDS_HELD = threading.local()


@contextlib.contextmanager
def _records_lock(control: Path, *, reservation: bool = False) -> Iterator[None]:
    """Hold the one flock that serialises bind-record mutations.

    Every writer reads, modifies and writes under this lock, so two
    concurrent wrkslots processes (migrate, create, a config load
    re-establishing binds) can never drop each other's entries. Bind
    establishment also holds it across its mount-table re-check and
    its one mount, so two config loads cannot each see a checkout
    unmounted and stack identical binds on it (#2178); the work under
    it stays constant-time per slot, with no registry scan.
    """

    control.mkdir(parents=True, exist_ok=True)
    lock_path = (
        control / RESERVATION_RECORD_RELATIVE.parent / "bind-records.json.lock"
        if reservation
        else control / RECORD_LOCK_NAME
    )
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    held: set[Path] = getattr(_RECORDS_HELD, "paths", set())
    _RECORDS_HELD.paths = held
    if lock_path in held:
        yield
        return
    descriptor = os.open(
        lock_path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600
    )
    deadline = time.monotonic() + RECORDS_LOCK_TIMEOUT_SECONDS
    held_descriptor = _flock_records_until(descriptor, deadline)
    if held_descriptor is None:
        os.close(descriptor)
        raise WorktreesImageError(
            f"bind records lock is busy: {lock_path} was not free within "
            f"{RECORDS_LOCK_TIMEOUT_SECONDS:g}s; another wrkslots command "
            "holds it; retry after it exits"
        )
    held.add(lock_path)
    try:
        yield
    finally:
        held.discard(lock_path)
        fcntl.flock(held_descriptor, fcntl.LOCK_UN)
        os.close(held_descriptor)
        if held_descriptor != descriptor:
            os.close(descriptor)


def _write_bind_records(
    control: Path, records: dict[str, BindRecord], *, reservation: bool = False
) -> None:
    """Write ``records`` durably; the caller holds the records lock.

    A unique temp name per writer, fsync of the file before the rename
    and of the directory after it: a crash leaves the old record or the
    new one, never a torn file, and never a shared temp to clobber.
    """

    path = record_path(control, reservation=reservation)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "binds": {
            slot: {
                "subvolume": record.subvolume,
                "mount_id": record.mount_id,
                "target": record.target,
            }
            for slot, record in sorted(records.items())
        }
    }
    temporary = path.with_name(f"{path.name}.tmp.{os.getpid()}.{uuid.uuid4().hex}")
    descriptor = os.open(
        temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o644
    )
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            handle.write(json.dumps(payload, indent=2, sort_keys=True) + "\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        os.fsync(directory)
    finally:
        os.close(directory)


def _update_bind_records(
    control: Path,
    mutate: Callable[[dict[str, BindRecord]], dict[str, BindRecord]],
    *,
    reservation: bool = False,
) -> dict[str, BindRecord]:
    """The only record-mutation path: lock, load, mutate, write if changed."""

    with _records_lock_for(control, reservation):
        before = _load_records_for(control, reservation)
        after = mutate(dict(before))
        if after != before:
            if reservation:
                _write_bind_records(control, after, reservation=True)
            else:
                _write_bind_records(control, after)
        return after


def save_bind_records(control: Path, records: dict[str, BindRecord]) -> None:
    """Persist the bind records atomically beside the registry."""

    _update_bind_records(control, lambda _current: dict(records))


def record_bind_if_absent(control: Path, slot: str, record: BindRecord) -> bool:
    """Record ``slot``'s bind unless one is recorded; True when added (#2238).

    A locked read-modify-write that touches only ``slot``: a record
    another writer added, changed or dropped for any other slot in the
    meantime is never lost or resurrected, as a whole-map save of an
    earlier unlocked read would.
    """

    added: list[bool] = []

    def add(records: dict[str, BindRecord]) -> dict[str, BindRecord]:
        if slot not in records:
            records[slot] = record
            added.append(True)
        return records

    _update_bind_records(control, add)
    return bool(added)


def restore_bind_records(control: Path, originals: dict[str, BindRecord]) -> list[str]:
    """Put back records a failed multi-slot operation dropped; return them (#2238).

    A locked read-modify-write that touches only the named slots, so
    concurrent changes to every other slot survive. A slot recorded
    again meanwhile keeps its newer record, and a slot whose reclaim
    marker is held is not resurrected: its reclaimer owns it now.
    """

    restored: list[str] = []

    def put_back(records: dict[str, BindRecord]) -> dict[str, BindRecord]:
        for slot, record in sorted(originals.items()):
            if slot in records or reclaim_marker_honoured(control, slot):
                continue
            records[slot] = record
            restored.append(slot)
        return records

    _update_bind_records(control, put_back)
    return restored


def save_binds(control: Path, binds: dict[str, str]) -> None:
    """Persist the bind record atomically beside the registry."""

    save_bind_records(
        control, {slot: BindRecord(subvolume=sub) for slot, sub in binds.items()}
    )


#: Bounded unmount retries after privatising (#1733): a holder that is
#: exiting gets a chance to release its copy; a holder that stays
#: is named by ``describe_mount_holders`` instead of retried forever.
UMOUNT_ATTEMPTS = 3

#: Re-checks of the holder scan waited on between unmount attempts
#: (#1743): the wait ends when the holder set changes or vanishes, and
#: is bounded by this count, never by a wall-clock budget. The poll
#: interval below only paces the re-checks; it decides nothing.
UMOUNT_RECHECKS = 5
UMOUNT_RECHECK_SECONDS = 0.05

#: Injectable wait between unmount retries (tests substitute a counter,
#: never a wall clock).
_sleep = time.sleep

#: Injectable process-tree root for the holder scan (fixtures only).
_PROC_ROOT = Path("/proc")


def _top_entry(
    target: Path, entries: Sequence[slotimage.MountEntry]
) -> slotimage.MountEntry | None:
    found: slotimage.MountEntry | None = None
    for entry in entries:
        if entry.mount_point == target:
            found = entry
    return found


def peer_views(
    target: Path, entries: Sequence[slotimage.MountEntry]
) -> list[Path]:
    """Every mount point showing the same bind as ``target``.

    A slot bind under a mirrored tree appears once per mirror root with
    the same device and mount root. All of them share one peer group
    while the bind is shared, so privatising or unmounting only the
    canonical path leaves the mirror copy able to pin the slot (#1733).
    Falls back to ``target`` alone when the table shows no mount there.
    """

    top = _top_entry(target, entries)
    if top is None:
        return [target]
    views = sorted(
        {
            entry.mount_point
            for entry in entries
            if entry.device == top.device and entry.root == top.root
        }
        | {target}
    )
    return views


def make_private(
    target: Path, entries: Sequence[slotimage.MountEntry] | None = None
) -> None:
    """Make the bind at ``target`` (and every peer view) private.

    Private, not slave: nothing outside wrkslots legitimately needs
    mounts to propagate into a slot bind — a sandbox that needs the
    slot contents reads them through the path, and propagation inward
    is exactly how foreign namespaces came to hold pinning copies.
    """

    table = host_mount_table() if entries is None else entries
    for view in peer_views(target, table):
        _run(["mount", "--make-private", str(view)], sudo=True)


def _bind_private(source: Path, target: Path) -> None:
    """Bind ``source`` at ``target`` and privatise every view at once.

    A bind created shared is copied into every private namespace that
    starts while it exists, so the privatise is part of creating the
    bind, never a later fix-up. If it fails the fresh bind comes down
    again rather than staying shared.
    """

    _run(["mount", "--bind", str(source), str(target)], sudo=True)
    try:
        make_private(target)
        _verify_bind_private(target)
    except BaseException:
        with contextlib.suppress(WorktreesImageError):
            _run(["umount", str(target)], sudo=True)
        raise


def _verify_bind_private(target: Path) -> None:
    """Prove the fresh bind is present and private in the host table.

    make_private judges peer views from the host table, but with no
    host mount at the target its view list degenerates to the target
    alone and the privatise proves nothing. This readback is the
    proof: the host namespace must show the mount, and no view of
    it may still carry a shared peer group.
    """

    entries = host_mount_table()
    top = _top_entry(target, entries)
    if top is None:
        raise WorktreesImageError(
            f"bind at {target} is not visible in the host mount namespace"
        )
    for view in peer_views(target, entries):
        view_top = _top_entry(view, entries)
        if view_top is not None and "shared:" in view_top.propagation:
            raise WorktreesImageError(
                f"bind at {view} is still shared in the host mount "
                f"namespace ({view_top.propagation}); refusing to "
                "leave a shared slot bind"
            )


def _unit_for_pid(proc_root: Path, pid: str) -> str | None:
    try:
        text = (proc_root / pid / "cgroup").read_text(
            encoding="utf-8", errors="replace"
        )
    except OSError:
        return None
    for line in text.splitlines():
        for part in line.rsplit("/", 1)[-1].split("/"):
            if part.endswith((".service", ".scope")):
                return part
    return None


@dataclasses.dataclass(frozen=True)
class _MountHolder:
    """One process whose mount namespace still holds a slot bind (#1743)."""

    pid: str
    comm: str | None
    namespace: str | None
    unit: str | None
    start_epoch: float | None

    @property
    def signature(self) -> tuple[str, str | None]:
        return (self.pid, self.namespace)

    def proven_older_than(self, bind_epoch: float | None) -> bool:
        """Whether this holder certainly starts before the slot's bind."""
        return (
            bind_epoch is not None
            and self.start_epoch is not None
            and self.start_epoch <= bind_epoch
        )

    def describe(self) -> str:
        parts = [
            part
            for part in (
                self.comm,
                f"mnt:[{self.namespace}]" if self.namespace else None,
                self.unit,
            )
            if part
        ]
        return f"pid {self.pid} ({', '.join(parts)})" if parts else f"pid {self.pid}"


def _process_start_epoch(proc_root: Path, pid_dir: Path) -> float | None:
    """Start time of one process as an epoch, from its stat and boot time."""
    try:
        text = (pid_dir / "stat").read_text(encoding="utf-8", errors="replace")
        boot = (proc_root / "stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    close = text.rfind(")")
    if close < 0:
        return None
    fields = text[close + 1 :].split()
    # fields[0] is state (field 3 overall); start time is field 22.
    if len(fields) <= 19:
        return None
    btime = None
    for line in boot.splitlines():
        if line.startswith("btime "):
            try:
                btime = int(line.split()[1])
            except (IndexError, ValueError):
                return None
            break
    if btime is None:
        return None
    try:
        ticks = int(fields[19])
        hertz = os.sysconf("SC_CLK_TCK")
    except (ValueError, OSError):
        return None
    return btime + ticks / hertz


def _namespace_id(pid_dir: Path) -> str | None:
    """Mount-namespace id of one process, from its ``ns/mnt`` link."""
    link = pid_dir / "ns" / "mnt"
    try:
        raw = os.readlink(link)
    except OSError:
        try:
            raw = link.read_text(encoding="utf-8", errors="replace").strip()
        except OSError:
            return None
    start = raw.find("[")
    end = raw.find("]", start + 1) if start >= 0 else -1
    if start < 0 or end < 0:
        return None
    return raw[start + 1 : end] or None


def scan_mount_holders(
    target: Path,
    proc_root: Path | None = None,
    entries: Sequence[slotimage.MountEntry] | None = None,
) -> list[_MountHolder] | None:
    """Every holder of ``target``; None when the process tree is unreadable.

    Read-only (#1743): a holder is never killed or entered, only named.
    """

    root = _PROC_ROOT if proc_root is None else proc_root
    table = host_mount_table() if entries is None else entries
    top = _top_entry(target, table)
    views = set(peer_views(target, table))
    try:
        pid_dirs = sorted(
            (entry for entry in root.iterdir() if entry.name.isdigit()),
            key=lambda entry: int(entry.name),
        )
    except OSError:
        return None
    holders: list[_MountHolder] = []
    for pid_dir in pid_dirs:
        try:
            theirs = slotimage._parse_mount_table(
                (pid_dir / "mountinfo").read_text(
                    encoding="utf-8", errors="surrogateescape"
                )
            )
        except (slotimage.ImageError, OSError):
            continue
        held = any(
            entry.mount_point in views
            or (
                top is not None
                and entry.device == top.device
                and entry.root == top.root
            )
            for entry in theirs
        )
        if not held:
            continue
        try:
            comm = (pid_dir / "comm").read_text(
                encoding="utf-8", errors="replace"
            ).strip() or None
        except OSError:
            comm = None
        holders.append(
            _MountHolder(
                pid=pid_dir.name,
                comm=comm,
                namespace=_namespace_id(pid_dir),
                unit=_unit_for_pid(root, pid_dir.name),
                start_epoch=_process_start_epoch(root, pid_dir),
            )
        )
    return holders


def describe_mount_holders(
    target: Path,
    proc_root: Path | None = None,
    entries: Sequence[slotimage.MountEntry] | None = None,
) -> str:
    """Name the processes whose mount namespaces still hold ``target``.

    Scans each process's mount table for the bind's identity (device
    and mount root) or any of its peer views, and names the pid, comm,
    namespace id and, when the cgroup names one, its unit (#1743).
    """

    holders = scan_mount_holders(target, proc_root=proc_root, entries=entries)
    if holders is None:
        return "holder scan unavailable (process tree unreadable)"
    if not holders:
        return "no process mount namespace still holds it"
    return ", ".join(holder.describe() for holder in holders)


def _wait_on_holder_recheck(
    target: Path,
    previous: list[_MountHolder] | None,
    *,
    wait: Callable[[float], None],
    proc_root: Path | None,
    entries: Sequence[slotimage.MountEntry],
) -> None:
    """Wait until the holder set changes or vanishes (#1743).

    Bounded by UMOUNT_RECHECKS re-checks, never by a wall-clock budget:
    each re-check rescans the holders, and the wait ends as soon as the
    signature set differs. Holders are only read, never disturbed.
    """

    before = (
        None
        if previous is None
        else tuple(holder.signature for holder in previous)
    )
    for _recheck in range(UMOUNT_RECHECKS):
        wait(UMOUNT_RECHECK_SECONDS)
        current = scan_mount_holders(target, proc_root=proc_root, entries=entries)
        if current is None:
            return
        now = tuple(holder.signature for holder in current)
        if not now or now != before:
            return


def unmount_bind(
    target: Path,
    *,
    attempts: int = UMOUNT_ATTEMPTS,
    sleeper: Callable[[float], None] | None = None,
    proc_root: Path | None = None,
    bind_epoch: float | None = None,
) -> None:
    """Privatise then unmount the bind at ``target`` and its peer views.

    After the fence, privatising first stops the unmount from being
    pinned by copies handed to namespaces that started earlier, and
    detaches the mirror view so it cannot re-pin the canonical path
    (#1733). A busy unmount whose every holder is transient -- younger
    than the bind, or gone on re-check -- retries a bounded number of
    times, waiting on holder re-checks between tries (#1743); a holder
    proven older than the bind, and a still-busy unmount after the
    bound, are named in full instead of retried forever. ``bind_epoch``
    defaults to the bind target's own change time, which the slot's
    creation sets before the bind, so an older holder is proven, never
    guessed. Holders are never killed or entered.
    """

    wait = _sleep if sleeper is None else sleeper
    if bind_epoch is None:
        try:
            bind_epoch = target.stat().st_ctime
        except OSError:
            bind_epoch = None
    last_error: WorktreesImageError | None = None
    for attempt in range(max(1, attempts)):
        try:
            table = host_mount_table()
        except slotimage.ImageError:
            table = []
        views = peer_views(target, table)
        try:
            for view in views:
                _run(["mount", "--make-private", str(view)], sudo=True)
            was_mounted = target in {entry.mount_point for entry in table}
            for view in views:
                # Unmounting one view can take its peers down with it
                # (the parent tree is still shared), so re-read the
                # table and skip a view that is already gone. With no
                # table entry at all (a stubbed table in tests) the
                # target is still unmounted unconditionally.
                try:
                    fresh = host_mount_table()
                except slotimage.ImageError:
                    fresh = table
                mounted = {entry.mount_point for entry in fresh}
                if view in mounted or (view == target and not was_mounted):
                    _run(["umount", str(view)], sudo=True)
            return
        except WorktreesImageError as exc:
            last_error = exc
            if "busy" not in str(exc).lower():
                raise
            if attempt + 1 < max(1, attempts):
                holders_now = scan_mount_holders(
                    target, proc_root=proc_root, entries=table
                )
                if holders_now and all(
                    holder.proven_older_than(bind_epoch) for holder in holders_now
                ):
                    break
                _wait_on_holder_recheck(
                    target, holders_now, wait=wait, proc_root=proc_root, entries=table
                )
    holders = describe_mount_holders(target, proc_root=proc_root)
    raise WorktreesImageError(
        f"umount {target}: target is busy after {max(1, attempts)} attempts; "
        f"still held by {holders}"
    ) from last_error


#: Bound on stacked layers one unit-proof unmount takes down per view.
UNMOUNT_ONCE_LAYERS = 4


class WorktreesImageBusy(WorktreesImageError):
    """A non-lazy unmount answered ``EBUSY``: something still uses the bind."""


def unmount_bind_once(target: Path) -> list[Path]:
    """Unmount the bind at ``target`` and its peer views ONCE, never lazily.

    The unit-proof teardown's step 2: the kernel's ``EBUSY`` is the whole
    answer, so a busy view raises :class:`WorktreesImageBusy` at once, with
    no holder scan and no retry (contrast :func:`unmount_bind`). Views are
    privatised first exactly as :func:`unmount_bind` does (#1733). Returns
    the views that were unmounted; an already-unmounted target returns ``[]``.
    """

    try:
        table = host_mount_table()
    except slotimage.ImageError as exc:
        raise WorktreesImageError(f"cannot read the mount table: {exc}") from exc
    views = peer_views(target, table)
    mounted = {entry.mount_point for entry in table}
    if not any(view in mounted for view in views):
        return []
    for view in views:
        if view in mounted:
            _run(["mount", "--make-private", str(view)], sudo=True)
    unmounted: list[Path] = []
    for view in views:
        # A doubled bind (#2039) stacks layers at one point: at most
        # UNMOUNT_ONCE_LAYERS non-lazy unmounts per view, then the caller's
        # "nothing mounted, nothing beneath" check decides.
        for _layer in range(UNMOUNT_ONCE_LAYERS):
            try:
                fresh = {entry.mount_point for entry in host_mount_table()}
            except slotimage.ImageError:
                fresh = mounted if not unmounted else set()
            if view not in fresh:
                break
            try:
                _run(["umount", str(view)], sudo=True)
            except WorktreesImageError as exc:
                if "busy" in str(exc).lower():
                    raise WorktreesImageBusy(
                        f"umount {view}: target is busy (a process in this mount "
                        "namespace still has a file, directory or root beneath it)"
                    ) from exc
                raise
            unmounted.append(view)
    return unmounted


def unmount_point_once(path: Path) -> None:
    """Unmount the one mount at ``path`` ONCE, never lazily (#2392 seat F3).

    The unit-proof form of :func:`umount_point` for a single point (the
    canonical bind a config load re-established beside a fence): the point
    is made private first, so the unmount reaches no peer view, then one
    ``umount``; the kernel's ``EBUSY`` raises :class:`WorktreesImageBusy` at
    once, with no holder scan and no retry. Nothing mounted there: no-op.
    """

    try:
        mounted = {entry.mount_point for entry in host_mount_table()}
    except slotimage.ImageError as exc:
        raise WorktreesImageError(f"cannot read the mount table: {exc}") from exc
    if path not in mounted:
        return
    _run(["mount", "--make-private", str(path)], sudo=True)
    try:
        _run(["umount", str(path)], sudo=True)
    except WorktreesImageError as exc:
        if "busy" in str(exc).lower():
            raise WorktreesImageBusy(
                f"umount {path}: target is busy (a process in this mount namespace "
                "still has a file, directory or root beneath it)"
            ) from exc
        raise


def bind_identity(target: Path) -> tuple[str, str] | None:
    """``(MAJOR:MINOR, root)`` of the mount at ``target`` in this namespace."""

    try:
        table = host_mount_table()
    except slotimage.ImageError:
        return None
    top = _top_entry(target, table)
    if top is None:
        return None
    return top.device, top.root


def removal_journaled_slots(control: Path) -> set[str]:
    """Slots with an outstanding removal journal in ``control``.

    A finish journal names its slot directly; a validate-batch seal
    names each target. An unreadable journal proves nothing either way
    and is left to the journal machinery, as before (#1733).
    """

    slots: set[str] = set()
    patterns = ("FINISH.*.journal", "VALIDATE-BATCH-SEAL.*.journal")
    for pattern in patterns:
        for path in sorted(control.glob(pattern)):
            try:
                raw: object = json.loads(path.read_text(encoding="utf-8"))
            except (OSError, UnicodeError, json.JSONDecodeError):
                continue
            payload = raw.get("journal") if isinstance(raw, dict) else None
            record = payload if isinstance(payload, dict) else raw
            if not isinstance(record, dict):
                continue
            slot = record.get("slot")
            if isinstance(slot, str):
                slots.add(slot)
            targets = record.get("targets")
            if isinstance(targets, list):
                for item in targets:
                    if isinstance(item, dict) and isinstance(item.get("slot"), str):
                        slots.add(item["slot"])
                    elif isinstance(item, (list, tuple)) and item and isinstance(item[0], str):
                        slots.add(item[0])
            listed = record.get("slots")
            if isinstance(listed, list):
                slots.update(name for name in listed if isinstance(name, str))
    return slots


#: Per-slot reclaim marker (#2238): ``<control>/RECLAIM.<slot>.lock``.
#: A reclaimer (wrkslots' own unbind and remove, or a tool outside
#: wrkslots) holds an exclusive flock on it from before its first
#: unmount of the slot's binds until the slot's bind record is dropped,
#: and ``ensure_binds`` leaves a slot alone while that flock is held.
#: The ``.lock`` suffix is deliberate: every reader, older ones
#: included, counts a top-level ``*.journal`` as registry state (its
#: registry and read identities), so a marker named like a journal
#: would cost concurrent mutations validation rounds; every reader
#: already skips ``*.lock`` names, as for ``DELETION-LOCK.*.lock``.
RECLAIM_MARKER_PREFIX = "RECLAIM."
RECLAIM_MARKER_SUFFIX = ".lock"
RECLAIM_MARKER_KIND = "wrkslots-bind-reclaim"
RECLAIM_MARKER_VERSION = 1

#: Reclaim marker states. ``live``: a reclaimer holds its flock, so the
#: slot's bind is not re-established. ``stale``: nobody holds it (its
#: reclaimer exited), so it is ignored and binds behave as before.
#: ``unverifiable``: not an openable regular file; honoured as live, so
#: a doubt never re-binds a checkout that is being reclaimed.
RECLAIM_LIVE = "live"
RECLAIM_STALE = "stale"
RECLAIM_UNVERIFIABLE = "unverifiable"

#: How long a reclaimer waits for another reclaimer of the same slot
#: before refusing. Readers never wait: they test without blocking.
RECLAIM_MARKER_TIMEOUT_SECONDS = 120.0

#: Re-opens when the marker path stopped naming the locked inode
#: between open and flock (another reclaimer finished and unlinked it).
RECLAIM_MARKER_OPEN_ATTEMPTS = 5


def reclaim_marker_path(control: Path, slot: str) -> Path:
    """The reclaim marker of ``slot`` in ``control`` (#2238)."""

    return control / f"{RECLAIM_MARKER_PREFIX}{slot}{RECLAIM_MARKER_SUFFIX}"


def reclaim_marker_state(control: Path, slot: str) -> str | None:
    """Whether a reclaimer holds ``slot``'s reclaim marker (#2238).

    None when there is no marker. Otherwise the marker is opened
    read-only (never created) and tested with a non-blocking shared
    flock: blocked means its reclaimer is alive (``live``), acquired
    means nobody holds it (``stale``, released at once). Anything that
    is not an openable regular file is ``unverifiable``. Constant time:
    one open and one flock attempt, no directory scan.
    """

    path = reclaim_marker_path(control, slot)
    try:
        descriptor = os.open(
            path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
        )
    except FileNotFoundError:
        return None
    except OSError:
        return RECLAIM_UNVERIFIABLE
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            return RECLAIM_UNVERIFIABLE
        try:
            fcntl.flock(descriptor, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            return RECLAIM_LIVE
        except OSError:
            return RECLAIM_UNVERIFIABLE
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        return RECLAIM_STALE
    finally:
        os.close(descriptor)


def reclaim_marker_honoured(control: Path, slot: str) -> bool:
    """Whether bind establishment must leave ``slot`` alone (#2238)."""

    return reclaim_marker_state(control, slot) in (RECLAIM_LIVE, RECLAIM_UNVERIFIABLE)


def reclaim_markers(control: Path) -> dict[str, str]:
    """Every reclaim marker in ``control`` and its state, by slot (status)."""

    try:
        names = sorted(os.listdir(control))
    except OSError:
        return {}
    markers: dict[str, str] = {}
    shortest = len(RECLAIM_MARKER_PREFIX) + len(RECLAIM_MARKER_SUFFIX)
    for name in names:
        if (
            len(name) <= shortest
            or not name.startswith(RECLAIM_MARKER_PREFIX)
            or not name.endswith(RECLAIM_MARKER_SUFFIX)
        ):
            continue
        slot = name[len(RECLAIM_MARKER_PREFIX) : -len(RECLAIM_MARKER_SUFFIX)]
        state = reclaim_marker_state(control, slot)
        if state is not None:
            markers[slot] = state
    return dict(sorted(markers.items()))


class ReclaimMarker:
    """A reclaim marker this process holds; see ``hold_reclaim_marker``."""

    def __init__(self, path: Path, descriptor: int) -> None:
        self.path = path
        self._descriptor = descriptor
        self._unlinked = False

    def unlink(self) -> None:
        """Remove the marker file, still holding its flock (idempotent).

        Only the inode this holder locked is removed: a file that
        replaced it is another reclaimer's and is left in place.
        """

        if self._unlinked:
            return
        self._unlinked = True
        try:
            current = os.lstat(self.path)
        except FileNotFoundError:
            return
        held = os.fstat(self._descriptor)
        if (current.st_dev, current.st_ino) == (held.st_dev, held.st_ino):
            self.path.unlink(missing_ok=True)


#: Reclaim markers this thread holds, by path: taking one again in a
#: nested reclaim reuses it (a second flock on a new descriptor would
#: wait on our own).
_RECLAIMS_HELD = threading.local()


def _acquire_reclaim_marker(path: Path) -> int:
    """Open and exclusively flock ``path``; return the holding descriptor."""

    path.parent.mkdir(parents=True, exist_ok=True)
    deadline = time.monotonic() + RECLAIM_MARKER_TIMEOUT_SECONDS
    for _attempt in range(RECLAIM_MARKER_OPEN_ATTEMPTS):
        try:
            descriptor = os.open(
                path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o644
            )
        except OSError as exc:
            raise WorktreesImageError(f"cannot open reclaim marker {path}: {exc}") from exc
        held = _flock_records_until(descriptor, deadline)
        if held is None:
            os.close(descriptor)
            raise WorktreesImageError(
                f"reclaim marker is busy: {path} was not free within "
                f"{RECLAIM_MARKER_TIMEOUT_SECONDS:g}s; another reclaimer of this "
                "slot holds it; retry after it exits"
            )
        if held != descriptor:
            os.close(descriptor)
        try:
            current: os.stat_result | None = os.lstat(path)
        except FileNotFoundError:
            current = None
        locked = os.fstat(held)
        if current is not None and (current.st_dev, current.st_ino) == (
            locked.st_dev,
            locked.st_ino,
        ):
            return held
        # Another reclaimer unlinked the file we opened before we
        # locked it: our lock guards nothing. Open the path again.
        fcntl.flock(held, fcntl.LOCK_UN)
        os.close(held)
    raise WorktreesImageError(
        f"reclaim marker {path} was replaced on each of "
        f"{RECLAIM_MARKER_OPEN_ATTEMPTS} attempts to take it; retry"
    )


@contextlib.contextmanager
def hold_reclaim_marker(control: Path, slot: str, *, writer: str) -> Iterator[ReclaimMarker]:
    """Hold ``slot``'s reclaim marker for one reclaim (#2238).

    Take it BEFORE the first unmount of the slot's binds and drop the
    bind record with ``forget_bind(..., reclaim=marker)``, which
    removes the marker under the records lock in the same step. On any
    other exit (the reclaim was abandoned and the record kept) the
    marker is removed here, still under its flock, so binds behave as
    before. A crashed holder's flock is released by the kernel: its
    file is then stale, ignored by ``ensure_binds``, and taken over by
    the next reclaim of the slot. The JSON payload is diagnostics only;
    readers decide by the flock alone. Lock order: the marker before
    the records lock (readers holding the records lock never wait on
    a marker).
    """

    held: dict[Path, ReclaimMarker] = getattr(_RECLAIMS_HELD, "markers", {})
    _RECLAIMS_HELD.markers = held
    path = reclaim_marker_path(control, slot)
    if path in held:
        yield held[path]
        return
    descriptor = _acquire_reclaim_marker(path)
    marker = ReclaimMarker(path, descriptor)
    held[path] = marker
    try:
        payload = {
            "kind": RECLAIM_MARKER_KIND,
            "version": RECLAIM_MARKER_VERSION,
            "slot": slot,
            "pid": os.getpid(),
            "started_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "writer": writer,
        }
        data = (json.dumps(payload, sort_keys=True) + "\n").encode("utf-8")
        os.ftruncate(descriptor, 0)
        os.pwrite(descriptor, data, 0)
        yield marker
    finally:
        held.pop(path, None)
        try:
            marker.unlink()
        finally:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
            os.close(descriptor)


def mount_id_at(mount_point: Path, mountinfo: Path | None = None) -> int | None:
    """The mount ID of the topmost mount at ``mount_point``, or None."""

    try:
        if mountinfo is None and _in_host_mount_namespace():
            text = supervise.read_self_mountinfo(slotimage.MOUNTINFO_BYTES_LIMIT)
        elif mountinfo is None:
            # The bind was made in the host namespace; its mount ID
            # lives in that namespace's table.  The read goes
            # through supervision like this process's own (#3187),
            # since a scope that bounded one table and not the
            # other bounded neither where it matters.
            text = supervise.read_mountinfo(
                "/proc/1/mountinfo", slotimage.MOUNTINFO_BYTES_LIMIT
            )
        elif str(mountinfo) in supervise.MOUNTINFO_PATHS:
            text = supervise.read_mountinfo(
                str(mountinfo), slotimage.MOUNTINFO_BYTES_LIMIT
            )
        else:
            text = mountinfo.read_text(encoding="utf-8", errors="surrogateescape")
    except supervise.SupervisedFailure:
        raise
    except OSError:
        return None
    found: int | None = None
    for line in text.splitlines():
        fields = line.split()
        if len(fields) < 5 or fields[4].replace("\\040", " ") != str(mount_point):
            continue
        try:
            found = int(fields[0])
        except ValueError:
            continue
    return found


def _reservation_bind_dir(path: Path, label: str) -> bool:
    """Whether ``path`` exists, refusing anything but a real directory.

    ``lstat``, never a followed check: an existing symlink (dangling
    included) or non-directory at a reservation bind's source or
    target must refuse before any privileged call, because sudo
    ``mount --bind`` would follow the link onto a directory the
    lexical containment check never approved (#2814 review).
    """

    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        return False
    except OSError as exc:
        raise WorktreesImageError(
            f"reservation bind {label} {path} cannot be inspected ({exc}); refusing"
        ) from exc
    if not stat.S_ISDIR(mode):
        raise WorktreesImageError(
            f"reservation bind {label} {path} is not a real directory "
            "(a symlink or non-directory); refusing before any privileged call"
        )
    return True


def bind_slot(
    control: Path,
    mount_dir: Path,
    slot: str,
    slot_path: Path,
    *,
    reservation: bool = False,
) -> None:
    """Bind a slot's image subvolume at its original real path; record it.

    Crash order (mount, then record): a crash between them leaves a
    mounted bind with no record. ``ensure_binds`` ignores it (nothing
    recorded), the mount census counts it as foreign use of the slot
    path until it is unmounted, and a retried bind records it. The
    mount and the record happen under the records lock, so a
    concurrent bind of the same slot serialises instead of stacking
    a second bind on the first (#2178).
    """

    with _records_lock_for(control, reservation):
        source = mount_dir / slot
        if reservation:
            if not _reservation_bind_dir(source, "source"):
                raise WorktreesImageError(f"slot subvolume is missing: {source}")
            _reservation_bind_dir(slot_path, "target")
        elif not source.is_dir():
            raise WorktreesImageError(f"slot subvolume is missing: {source}")
        slot_path.mkdir(parents=True, exist_ok=True)
        _bind_private(source, slot_path)
        mount_id = mount_id_at(slot_path)

        def record(records: dict[str, BindRecord]) -> dict[str, BindRecord]:
            records[slot] = BindRecord(
                subvolume=slot, mount_id=mount_id, target=str(slot_path)
            )
            return records

        _update_records_for(control, record, reservation)


def _identical_bind_layers(layers: Sequence[slotimage.MountEntry]) -> bool:
    """Whether every layer is the same bind repeated (#2178).

    Device, root, source, fstype, per-mount options and propagation
    must all match: a deliberate read-only or differently-propagated
    self-bind is not a duplicate and is never collapsed.
    """

    first = layers[0]
    identity = (
        first.device,
        first.root,
        first.source,
        first.fstype,
        first.options,
        first.propagation,
    )
    return all(
        (entry.device, entry.root, entry.source, entry.fstype, entry.options, entry.propagation)
        == identity
        for entry in layers[1:]
    )


def _ordered_stack(
    layers: Sequence[slotimage.MountEntry],
) -> list[slotimage.MountEntry] | None:
    """Stacked layers bottom-first by their mount-id chain, or None.

    In mountinfo each stacked layer's parent ID names the layer
    beneath it. When IDs are missing, duplicated, or the chain is
    not a single line, the order is ambiguous and the caller refuses
    rather than guessing from table order (#2178).
    """

    by_id: dict[int, slotimage.MountEntry] = {}
    for entry in layers:
        if entry.mount_id is None or entry.mount_id in by_id:
            return None
        by_id[entry.mount_id] = entry
    ids = set(by_id)
    bottoms = [entry for entry in layers if entry.parent_id not in ids]
    if len(bottoms) != 1:
        return None
    ordered = [bottoms[0]]
    seen = {bottoms[0].mount_id}
    while len(ordered) < len(layers):
        nxt = [
            entry
            for entry in layers
            if entry.parent_id == ordered[-1].mount_id and entry.mount_id not in seen
        ]
        if len(nxt) != 1:
            return None
        ordered.append(nxt[0])
        seen.add(nxt[0].mount_id)
    return ordered


def doubled_bind_targets(
    control: Path, slots_dir: Path
) -> list[dict[str, object]]:
    """Recorded targets carrying more than one bind layer (read-only)."""

    records = load_bind_records(control)
    try:
        entries = host_mount_table()
    except slotimage.ImageError:
        return []
    doubled: list[dict[str, object]] = []
    for slot in sorted(records):
        record = records[slot]
        target = Path(record.target) if record.target else slots_dir / slot
        layers = [entry for entry in entries if entry.mount_point == target]
        if len(layers) > 1:
            doubled.append(
                {
                    "slot": slot,
                    "target": str(target),
                    "layers": len(layers),
                    "identical": _identical_bind_layers(layers),
                }
            )
    return doubled


def collapse_duplicate_binds(
    control: Path, slots_dir: Path, *, apply: bool
) -> tuple[list[str], list[str]]:
    """Report, and with ``apply`` collapse, identical stacked binds.

    This is the explicit repair for binds stacked by racing config
    loads before the locked re-check landed (#2178); config load
    itself never unmounts. Without ``apply`` nothing changes: each
    doubled target is reported with what would be done. With
    ``apply``, each slot is handled under the records lock with the
    mount table re-read before every unmount; an unmount proceeds
    only while at least two layers are identical (device, root,
    source, fstype, options, propagation) with an unambiguous
    mount-id order, and only the top copy is unmounted (a plain
    umount of the exact mountpoint, never lazy). A busy top layer is
    skipped and reported as busy. The bind record is rewritten only
    from a fresh read. Returns (done, skipped) report lines.
    """

    records = load_bind_records(control)
    done: list[str] = []
    skipped: list[str] = []
    for slot in sorted(records):
        try:
            _collapse_slot(control, slots_dir, records[slot], slot, apply, done, skipped)
        except (WorktreesImageError, slotimage.ImageError) as exc:
            # One slot's failure never hides another slot's progress.
            skipped.append(f"slot {slot}: {exc}")
    return done, skipped


def _collapse_slot(
    control: Path,
    slots_dir: Path,
    record: BindRecord,
    slot: str,
    apply: bool,
    done: list[str],
    skipped: list[str],
) -> None:
    target = Path(record.target) if record.target else slots_dir / slot
    layers = [
        entry for entry in host_mount_table() if entry.mount_point == target
    ]
    if len(layers) < 2:
        return
    if not _identical_bind_layers(layers):
        skipped.append(
            f"slot {slot}: {len(layers)} binds stacked at {target} "
            "differ in device, root, source, fstype, options or "
            "propagation; left alone"
        )
        return
    ordered = _ordered_stack(layers)
    if ordered is None:
        skipped.append(
            f"slot {slot}: cannot order the {len(layers)} binds at "
            f"{target} by mount id; refusing to collapse"
        )
        return
    if not apply:
        done.append(
            f"slot {slot}: {len(layers)} identical binds stacked at "
            f"{target}; would unmount {len(layers) - 1} top "
            f"cop{'y' if len(layers) == 2 else 'ies'}, leaving "
            f"mount id {ordered[0].mount_id}"
        )
        return
    removed = 0
    stop_reason: str | None = None
    with _records_lock(control):
        # At most one unmount per extra layer seen at discovery: an
        # unmount that exits 0 without changing the table must not
        # spin here issuing sudo calls under the lock.
        max_removals = len(layers) - 1
        while removed < max_removals:
            fresh = [
                entry
                for entry in host_mount_table()
                if entry.mount_point == target
            ]
            if len(fresh) < 2:
                break
            if not _identical_bind_layers(fresh):
                stop_reason = "the remaining layers differ; left alone"
                break
            fresh_ordered = _ordered_stack(fresh)
            if fresh_ordered is None:
                stop_reason = "cannot order the remaining layers by mount id; refusing"
                break
            top = fresh_ordered[-1]
            try:
                _run(["umount", str(target)], sudo=True)
            except WorktreesImageError as exc:
                detail = str(exc)
                kind = (
                    "busy"
                    if "busy" in detail.lower()
                    else "not unmountable here"
                )
                stop_reason = (
                    f"top layer (mount id {top.mount_id}) is {kind}: {detail}"
                )
                break
            removed += 1
        remaining = [
            entry
            for entry in host_mount_table()
            if entry.mount_point == target
        ]
        if (
            stop_reason is None
            and removed >= max_removals
            and len(remaining) >= 2
        ):
            stop_reason = "unmounts did not reduce the stack; left alone"
        if removed and not remaining:
            # A concurrent unmount raced ours and took the last
            # layer too. That is an error, never a success, and the
            # record keeps its previous mount id: the next wrkslots
            # command rebinds from it.
            skipped.append(
                f"slot {slot}: NO bind remains at {target} (a "
                "concurrent unmount raced this one); run 'wrkslots "
                "worktrees-image mount' to rebind"
            )
            return
        if removed:
            survivor_id = mount_id_at(target)

            def name_survivor(
                current_records: dict[str, BindRecord],
            ) -> dict[str, BindRecord]:
                current = current_records.get(slot)
                if current is not None:
                    current_records[slot] = BindRecord(
                        subvolume=current.subvolume,
                        mount_id=survivor_id,
                        target=current.target,
                    )
                return current_records

            _update_bind_records(control, name_survivor)
            if len(remaining) == 1:
                done.append(
                    f"slot {slot}: removed {removed} duplicate "
                    f"bind(s) at {target}; surviving mount id "
                    f"{survivor_id}"
                )
            else:
                done.append(
                    f"slot {slot}: removed {removed} duplicate "
                    f"bind(s) at {target}; {len(remaining)} layers "
                    f"remain, top mount id {survivor_id}"
                )
    if stop_reason is not None and removed == 0:
        skipped.append(f"slot {slot}: {stop_reason}")
    elif stop_reason is not None:
        skipped.append(
            f"slot {slot}: stopped after {removed} removal(s): {stop_reason}"
        )


def relocate_bind(
    control: Path,
    mount_dir: Path,
    slot: str,
    source: Path,
    destination: Path,
    *,
    once: bool = False,
    on_underlay: Callable[[Path], None] | None = None,
    reservation: bool = False,
) -> None:
    """Move a slot's bind from ``source`` to ``destination``; record follows.

    ``on_underlay`` (the unit-proof fence, #2392 seat B3) is called with
    ``destination`` after the rename and before the bind covers it: the
    only moment the bare host directory beneath the bind is visible, so its
    identity can be recorded. A failing callback never fails the fence.

    With ``once`` (the unit-proof teardown, #2392 F3) the bind comes down by
    one non-lazy unmount with no holder scan or retry, and ``EBUSY`` raises
    :class:`WorktreesImageBusy`, leaving everything at ``source``.

    A mount point cannot be renamed, so the bind is unmounted, the empty
    mount point renamed, and the subvolume bound again at the destination.
    A failed unmount changes nothing: the slot, its mount and its record all
    stay at ``source``, so the caller refuses and a retry starts clean.

    Crash order (unmount, rename, mount, then record): before the rename
    the record still names ``source`` and ``ensure_binds`` re-binds there,
    healing the move away. After the rename the record still names the
    old target while the fenced destination exists, and the fenced-sibling
    guard in ``ensure_binds`` leaves the slot alone for recovery.
    """

    current = _load_records_for(control, reservation).get(slot)
    if current is None:
        raise WorktreesImageError(f"slot {slot} has no recorded worktrees-image bind")
    if once:
        unmount_bind_once(source)
    else:
        unmount_bind(source)
    try:
        source.rename(destination)
    except OSError:
        _bind_private(mount_dir / current.subvolume, source)
        raise
    if on_underlay is not None:
        try:
            on_underlay(destination)
        except Exception:  # noqa: BLE001 -- unrecorded, never a failed fence
            pass
    _bind_private(mount_dir / current.subvolume, destination)
    mount_id = mount_id_at(destination)

    def relocate(records: dict[str, BindRecord]) -> dict[str, BindRecord]:
        fresh = records.get(slot, current)
        records[slot] = BindRecord(
            subvolume=fresh.subvolume, mount_id=mount_id, target=str(destination)
        )
        return records

    _update_records_for(control, relocate, reservation)


def forget_bind(
    control: Path,
    slot: str,
    *,
    reclaim: ReclaimMarker | None = None,
    reservation: bool = False,
) -> None:
    """Drop a slot's bind record only; mounts are the caller's business.

    With ``reclaim`` (the slot's held reclaim marker, #2238) the marker
    is removed under the same records lock, right after the record is
    dropped, so a bind establishment that holds the lock sees either
    the marker or no record, never a record without its marker.
    """

    def drop(records: dict[str, BindRecord]) -> dict[str, BindRecord]:
        records.pop(slot, None)
        return records

    with _records_lock_for(control, reservation):
        _update_records_for(control, drop, reservation)
        if reclaim is not None:
            reclaim.unlink()


def umount_point(path: Path) -> None:
    """Unmount the bind at ``path``; the bind record is untouched."""

    unmount_bind(path)


def unbind_slot(
    control: Path, slot: str, slot_path: Path, *, reservation: bool = False
) -> None:
    """Unmount a slot's bind and drop its record (original stays beneath).

    The slot's reclaim marker is held from before the unmount until the
    record is dropped (#2238), so no wrkslots command anywhere re-binds
    the slot in between; a failed unmount removes the marker and keeps
    the record. Crash order (unmount, then record): a crash between
    them leaves a record saying bound with nothing mounted, the
    subvolume intact and a stale marker, and the next config load's
    ``ensure_binds`` re-binds it, so a remove interrupted here retries
    from the bound state. A record that outlives its subvolume (deleted
    outside this order) is skipped by ``ensure_binds``, never re-created
    and never a load failure.
    """

    with hold_reclaim_marker(control, slot, writer="wrkslots unbind") as reclaim:
        unmount_bind(slot_path)
        if reservation:
            forget_bind(control, slot, reclaim=reclaim, reservation=True)
        else:
            forget_bind(control, slot, reclaim=reclaim)


def _binds_need_locked_pass(
    control: Path,
    mount_dir: Path,
    slots_dir: Path,
    records: dict[str, BindRecord],
    entries: Sequence[slotimage.MountEntry],
) -> bool:
    """Whether the locked re-check could have anything to do (#2178).

    Mirrors the locked loop's skips from an unlocked read: journaled
    and fenced slots are left alone either way, a mounted target
    needs the lock only while its top is shared, an unmounted target
    needs it only while its subvolume still exists, and a slot whose
    reclaim marker is held needs nothing (#2238). The marker is tested
    only for a slot that would otherwise need work, so the common
    all-mounted load costs no extra system call.
    """

    mounted_points = {entry.mount_point for entry in entries}
    journaled = removal_journaled_slots(control)
    for slot in sorted(records):
        record = records[slot]
        canonical = slots_dir / slot
        target = Path(record.target) if record.target else canonical
        if slot in journaled:
            continue
        if target == canonical and any(
            sibling.name.startswith(f".{slot}.fenced.")
            for sibling in slots_dir.glob(f".{slot}.fenced.*")
        ):
            continue
        if target in mounted_points:
            top = _top_entry(target, entries)
            if top is not None and "shared:" in top.propagation:
                if reclaim_marker_honoured(control, slot):
                    continue
                return True
            continue
        if (mount_dir / record.subvolume).is_dir():
            if reclaim_marker_honoured(control, slot):
                continue
            return True
    return False


def ensure_binds(
    control: Path,
    mount_dir: Path,
    slots_dir: Path,
    settings: WorktreesImageSettings | None = None,
    *,
    reservation: bool = False,
    slot_roots: Sequence[Path] | None = None,
) -> list[str]:
    """Re-establish the image mount and every recorded bind; return actions.

    Each bind goes back at its recorded target. A slot whose canonical path
    has a fenced sibling is mid-removal: its bind lives at (or is headed to)
    the fenced path, and resurrecting the canonical mount would make every
    later recovery refuse that both paths exist, so it is left alone. A slot
    whose removal is journaled (a finish journal or a validate-batch seal)
    is likewise left alone: re-binding it, shared, is what pinned the
    removal that journaled it (#1733). A slot whose reclaim marker is held
    (``RECLAIM.<slot>.lock``, #2238) is left alone too: a reclaimer has
    unmounted, or is unmounting, its binds and drops its record next,
    and a bind made here would pin the checkout it is removing.
    The marker is tested after the mount table is read under the lock,
    and every reclaimer takes it before its first unmount, so a target
    found unmounted by a live reclaimer always finds its marker held; a
    stale marker (its reclaimer exited) is ignored. A bind that is
    already mounted but still shared is made private here, so existing
    binds migrate without an operator step.

    The direct layout has no binds at all: with direct ``settings`` this
    returns before any record is read or written.
    """

    if settings is not None and settings.direct:
        return []
    actions: list[str] = []
    if not mount_dir.is_dir() or next(mount_dir.iterdir(), None) is None:
        pass
    # Double-checked locking (#2178): most config loads, read-only
    # ones included, find the image mounted and every bind already
    # in place. That case is decided from an unlocked read and never
    # waits on the records lock; the lock is taken, and everything
    # re-read inside it, only when a bind or a privatise is missing.
    unlocked_records = _load_records_for(control, reservation)
    if reservation:
        _validate_reservation_targets(
            unlocked_records, (slots_dir,) if slot_roots is None else slot_roots
        )
    unlocked_entries = host_mount_table()
    if not _binds_need_locked_pass(
        control, mount_dir, slots_dir, unlocked_records, unlocked_entries
    ):
        return []
    # The re-check-and-bind runs under the records lock (#2178):
    # the mount table and the records are read again inside it, so a
    # concurrent config load that bound a slot first is seen, not
    # raced. Each slot's work under the lock is constant-time (one
    # table, one mount at most), never a registry scan. Every binding
    # decision comes from this locked pass alone (#2238, a consumer's
    # binding requirement): it iterates the records loaded under this
    # lock hold, never the unlocked pre-read above (which may only
    # skip work), so a reclaimer that popped a record and unlinked its
    # marker just before this lock is never re-bound from a stale
    # list; and the reclaim-marker probe sits per slot, after this
    # pass's one mount-table snapshot, right before any bind.
    with _records_lock_for(control, reservation):
        records = _load_records_for(control, reservation)
        if reservation:
            _validate_reservation_targets(
                records, (slots_dir,) if slot_roots is None else slot_roots
            )
        entries = host_mount_table()
        mounted_points = {entry.mount_point for entry in entries}
        journaled = removal_journaled_slots(control)
        for slot in sorted(records):
            record = records[slot]
            canonical = slots_dir / slot
            target = Path(record.target) if record.target else canonical
            if slot in journaled:
                continue
            if target == canonical and any(
                sibling.name.startswith(f".{slot}.fenced.")
                for sibling in slots_dir.glob(f".{slot}.fenced.*")
            ):
                continue
            if target in mounted_points:
                top = _top_entry(target, entries)
                if top is not None and "shared:" in top.propagation:
                    if reclaim_marker_honoured(control, slot):
                        continue
                    make_private(target, entries)
                    actions.append(f"made slot {slot} bind private")
                continue
            if not (mount_dir / record.subvolume).is_dir():
                # The record outlived its subvolume (a remove deleted the
                # subvolume outside unbind's crash order). Skip it: do not
                # fail every config load, do not re-create the slot path or
                # subvolume, and do not block the remaining binds.
                continue
            if reclaim_marker_honoured(control, slot):
                # A reclaimer holds the slot (#2238): it unmounted the
                # bind and drops the record next, under this same lock.
                continue
            if reservation:
                bind_slot(control, mount_dir, slot, target, reservation=True)
            else:
                bind_slot(control, mount_dir, slot, target)
            image_kind = "reservation" if reservation else "worktrees"
            actions.append(f"bound slot {slot} from the {image_kind} image")
    return actions


def status_report(root: Path, worktrees: Path, settings: WorktreesImageSettings) -> dict[str, object]:
    """Mount state, quota mode, apparent and host-allocated bytes of the image."""
    image_file = settings.image_file(root)
    mount_point = worktrees if settings.direct else worktrees.parent / IMAGE_MOUNT_NAME
    state = current_state(root, worktrees, settings)
    report: dict[str, object] = {
        "image_file": str(image_file),
        "mount_point": str(mount_point),
        "mount_at": settings.mount_at,
        "configured_size_bytes": settings.size_bytes,
        "state": state,
        "image_exists": image_file.is_file(),
        "quota_mode": (
            quota_mode_at(mount_point, image_file) if state == MOUNTED else "unknown"
        ),
        "configured_quota_mode": settings.quota_mode,
        "binds": {} if settings.direct else load_binds(worktrees.parent),
        "doubled_binds": (
            []
            if settings.direct
            else doubled_bind_targets(worktrees.parent, worktrees)
        ),
        "reclaim_markers": {} if settings.direct else reclaim_markers(worktrees.parent),
        "validate_dir": str(validate_external_dir(worktrees)),
        "validate_bind": (
            "mounted"
            if settings.direct and _mounted_at(validate_external_dir(worktrees))
            else "not-mounted"
            if settings.direct
            else "n/a"
        ),
    }
    if image_file.is_file():
        stat = image_file.stat()
        report["apparent_bytes"] = stat.st_size
        report["allocated_bytes"] = stat.st_blocks * 512
    if settings.eden_backing_repos:
        from wrkslots import eden

        entries: list[dict[str, object]] = []
        for backing in settings.eden_backing_repos:
            try:
                backing_path: Path | None = eden_backing_path(mount_point, backing)
            except WorktreesImageError:
                backing_path = None
            problem = (
                eden.backing_repo_problem(backing_path)
                if state == MOUNTED and backing_path is not None
                else None
            )
            entries.append(
                {
                    "configured_name": backing.name,
                    "path": str(backing_path) if backing_path is not None else "",
                    "present": (
                        backing_path.is_dir()
                        if state == MOUNTED and backing_path is not None
                        else False
                    ),
                    "repo_ok": problem is None and state == MOUNTED and backing_path is not None,
                }
            )
        report["eden_backing"] = entries[0] if len(entries) == 1 else entries
    return report
