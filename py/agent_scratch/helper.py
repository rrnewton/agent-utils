"""The checking root helper. Installed root-owned; never run from a checkout.

Fixed argv, one JSON request on stdin, no general path or command operation.
Paths, budget, caps, and the one served uid come only from the root-owned
configuration. The invoking user is ``SUDO_UID``. The helper's own clock
decides expiry and stamps, so a caller cannot tell it the future. Delete
re-reads metadata and checks name, UUID, and subvolume root before acting.
"""

from __future__ import annotations

import json
import os
import pwd
import re
import subprocess
import sys
import time
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path

from agent_scratch.backends import valid_entry
from agent_scratch.core import (
    CONFIG_PATH,
    HELPER_VERSION,
    Config,
    ScratchError,
    check_admission,
    load_config,
    parse_mountinfo,
    read_entries,
    renew_reservation,
    reservation_from_json,
    stamp_warnings,
    validate_name,
    write_metadata,
)

Runner = Callable[[Sequence[str]], str]


def btrfs_argv(op: str, *args: str) -> list[str]:
    """Pure argv construction, unit-tested as data; no shell anywhere."""
    table = {
        "subvolume_create": ["btrfs", "subvolume", "create"],
        "subvolume_delete": ["btrfs", "subvolume", "delete"],
        "qgroup_limit": ["btrfs", "qgroup", "limit"],
        "qgroup_show": ["btrfs", "qgroup", "show", "-re", "--raw"],
        "rootid": ["btrfs", "inspect-internal", "rootid"],
        "filesystem_show": ["btrfs", "filesystem", "show"],
        "quota_simple": ["btrfs", "quota", "enable", "--simple"],
        "quota_full": ["btrfs", "quota", "enable"],
    }
    if op not in table:
        raise ScratchError(f"unknown btrfs operation {op}")
    return [*table[op], *args]


def _run(argv: Sequence[str]) -> str:
    result = subprocess.run(
        list(argv), capture_output=True, text=True, timeout=180, check=False)
    if result.returncode != 0:
        raise ScratchError(
            f"{' '.join(argv)} failed: {(result.stderr or result.stdout).strip()}")
    return result.stdout




def parse_qgroups(text: str) -> dict[str, int]:
    """Parse referenced bytes by root id."""
    result: dict[str, int] = {}
    for line in text.splitlines():
        fields = line.split()
        if len(fields) >= 2 and fields[0].startswith("0/") and fields[1].isdigit():
            result[fields[0][2:]] = int(fields[1])
    return result


class RootHelper:
    """Checking root operations over the configured image."""
    def __init__(self, config: Config, config_path: Path = CONFIG_PATH,
                 run: Runner = _run) -> None:
        self.config, self.config_path, self.run = config, config_path, run

    def _verify_mount(self) -> None:
        cfg = self.config
        if cfg.fs_uuid is None:
            raise ScratchError("configuration has no fs_uuid; run init --apply first")
        if cfg.mount.is_symlink() or not cfg.mount.is_dir():
            raise ScratchError(f"mount {cfg.mount} is missing")
        fd = os.open(cfg.mount, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
        os.close(fd)
        fstype = parse_mountinfo(
            Path("/proc/self/mountinfo").read_text(encoding="utf-8"), cfg.mount)
        if fstype != "btrfs":
            raise ScratchError(
                f"{cfg.mount} is not a btrfs mount (got {fstype!r}); refusing "
                "to write under a mount point")
        shown = self.run(btrfs_argv("filesystem_show", str(cfg.mount)))
        match = re.search(r"uuid:\s*(\S+)", shown)
        if match is None or match.group(1) != cfg.fs_uuid:
            raise ScratchError("mounted filesystem UUID does not match configuration")

    def _qgroups(self) -> dict[str, int]:
        by_rootid = parse_qgroups(self.run(btrfs_argv("qgroup_show", str(self.config.mount))))
        result: dict[str, int] = {}
        for child in self.config.mount.iterdir():
            if child.is_dir() and not child.is_symlink():
                rootid = self.run(btrfs_argv("rootid", str(child))).strip()
                if rootid in by_rootid:
                    result[child.name] = by_rootid[rootid]
        return result

    def _subvolume(self, name: str) -> Path:
        shell = self.config.mount / validate_name(name)
        if shell.is_symlink() or not shell.is_dir() or shell.stat().st_ino != 256:
            raise ScratchError(f"{name} is not a btrfs subvolume root")
        return shell

    def create(self, value: object, now: int) -> dict[str, object]:
        """Create one reservation after re-validation."""
        if not isinstance(value, dict) or not isinstance(value.get("name"), str):
            raise ScratchError("create needs a reservation object")
        r = reservation_from_json(value, str(value["name"]))
        if r.uid != self.config.uid or r.warnings or r.renewals:
            raise ScratchError("new reservation uid or history does not match configuration")
        if abs(r.created_at - now) > 600:
            raise ScratchError("new reservation creation time is not close to the helper clock")
        self._verify_mount()
        check_admission(self.config, read_entries(self.config.mount, self._qgroups()), r)
        shell = self.config.mount / r.name
        if shell.exists() or shell.is_symlink():
            raise ScratchError(f"reservation {r.name} already exists")
        self.run(btrfs_argv("subvolume_create", str(shell)))
        try:
            self.run(btrfs_argv("qgroup_limit", str(r.quota_bytes), str(shell)))
            write_metadata(shell, r)
            work = shell / "work"
            work.mkdir(mode=0o700)
            os.chown(work, self.config.uid, pwd.getpwuid(self.config.uid).pw_gid)
            os.chmod(work, 0o700)
            os.chmod(shell, 0o755)
        except BaseException as exc:
            try:
                self.run(btrfs_argv("subvolume_delete", str(shell)))
            except ScratchError as rollback:
                raise ScratchError(
                    f"create {r.name} failed ({exc}) and rollback failed "
                    f"({rollback}); entry left reported, not hidden") from exc
            raise
        return {"reservation": r.to_json()}

    def renew(self, req: Mapping[str, object], now: int) -> dict[str, object]:
        """Renew one reservation after re-validation."""
        self._verify_mount()
        name = _str(req, "name")
        self._subvolume(name)
        ttl = req.get("ttl_seconds")
        if not isinstance(ttl, int) or isinstance(ttl, bool):
            raise ScratchError("ttl_seconds must be an integer")
        reason = req.get("reason")
        if reason is not None and not isinstance(reason, str):
            raise ScratchError("reason must be a string or null")
        updated = renew_reservation(
            self.config, valid_entry(self.config.mount, name, _str(req, "uuid")),
            now, ttl, reason)
        write_metadata(self.config.mount / name, updated)
        return {"reservation": updated.to_json()}

    def stamp(self, req: Mapping[str, object], now: int) -> dict[str, object]:
        """Stamp delivered warnings after re-validation."""
        self._verify_mount()
        name = _str(req, "name")
        self._subvolume(name)
        thresholds = req.get("thresholds")
        if not isinstance(thresholds, list) or not thresholds or not all(
                isinstance(t, int) and not isinstance(t, bool) for t in thresholds):
            raise ScratchError("thresholds must be a non-empty integer list")
        updated = stamp_warnings(
            valid_entry(self.config.mount, name, _str(req, "uuid")),
            [int(t) for t in thresholds], now, _str(req, "to"), _str(req, "via"))
        # Re-validate the stamped record before it becomes authority.
        reservation_from_json(updated.to_json(), name)
        write_metadata(self.config.mount / name, updated)
        return {"reservation": updated.to_json()}

    def delete(self, req: Mapping[str, object], now: int) -> dict[str, object]:
        """Delete one reservation after re-validation."""
        self._verify_mount()
        name = _str(req, "name")
        shell = self._subvolume(name)
        r = valid_entry(self.config.mount, name, _str(req, "uuid"))
        if req.get("expired_only") is True and now < r.expires_at:
            raise ScratchError(f"reservation {name} has not expired by the helper clock")
        # One delete, no recursive flag: a nested subvolume refuses here and
        # is reported by the caller, never dismantled by guesswork.
        self.run(btrfs_argv("subvolume_delete", str(shell)))
        return {"deleted": name}

    def force_delete(self, req: Mapping[str, object]) -> dict[str, object]:
        """Force-delete one problem entry."""
        self._verify_mount()
        name = _str(req, "name")
        reason = _str(req, "reason")
        if not reason.strip():
            raise ScratchError("force-release needs a reason")
        entry = next((e for e in read_entries(self.config.mount, self._qgroups())
                      if e.name == name), None)
        if entry is None or entry.status in ("valid", "foreign"):
            raise ScratchError(f"force-release refuses {name}: "
                               f"{entry.status if entry else 'missing'}")
        self.run(btrfs_argv("subvolume_delete", str(self._subvolume(name))))
        return {"deleted": name, "status": entry.status}

    def init(self) -> dict[str, object]:
        """Provision a fresh dedicated image. No overwrite, no non-empty mount.

        Untested against a real kernel in this slice: the gated root tests in
        the user guide must run before enablement.
        """
        cfg = self.config
        if cfg.fs_uuid is not None or cfg.image.exists() or cfg.image.is_symlink():
            raise ScratchError("init refuses: image or fs_uuid already exists")
        if cfg.mount.exists() and (cfg.mount.is_symlink() or not cfg.mount.is_dir()
                                   or any(cfg.mount.iterdir())):
            raise ScratchError("init refuses: mount point is not an empty directory")
        if parse_mountinfo(Path("/proc/self/mountinfo").read_text(encoding="utf-8"),
                           cfg.mount) is not None:
            raise ScratchError("init refuses: mount point is already mounted")
        cfg.image.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(cfg.image, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.close(fd)
        mounted = False
        try:
            self.run(["chattr", "+C", str(cfg.image)])  # NOCOW before truncate
            with open(cfg.image, "r+b") as handle:
                handle.truncate(cfg.budget_bytes)
            self.run(["mkfs.btrfs", "-f", "-m", "single", "-d", "single",
                      "-L", "agent-scratch", str(cfg.image)])
            cfg.mount.mkdir(parents=True, exist_ok=True)
            self.run(["mount", "-o", "loop,compress=zstd:3,noatime",
                      str(cfg.image), str(cfg.mount)])
            mounted = True
            self.run(btrfs_argv(
                "quota_simple" if cfg.quota_mode == "simple" else "quota_full",
                str(cfg.mount)))
            os.chmod(cfg.mount, 0o755)
            shown = self.run(btrfs_argv("filesystem_show", str(cfg.mount)))
            match = re.search(r"uuid:\s*(\S+)", shown)
            if match is None:
                raise ScratchError("could not read the new filesystem UUID")
            raw = json.loads(self.config_path.read_text(encoding="utf-8"))
            if not isinstance(raw, dict):
                raise ScratchError("configuration is not an object")
            raw["fs_uuid"] = match.group(1)
            tmp = self.config_path.with_name(self.config_path.name + ".tmp")
            tmp.write_text(json.dumps(raw, indent=1, sort_keys=True) + "\n",
                           encoding="utf-8")
            os.chmod(tmp, 0o644)
            os.replace(tmp, self.config_path)
            return {"fs_uuid": match.group(1), "mount": str(cfg.mount)}
        except BaseException:
            if mounted:
                subprocess.run(["umount", str(cfg.mount)], check=False)
            cfg.image.unlink(missing_ok=True)
            raise

    def handle(self, req: Mapping[str, object], now: int) -> dict[str, object]:
        """Dispatch one validated helper request."""
        op = req.get("op")
        if op == "version":
            return {"version": HELPER_VERSION}
        if op == "init":
            return self.init()
        if op == "qgroups":
            self._verify_mount()
            return {"qgroup_bytes": self._qgroups()}
        if op == "create":
            return self.create(req.get("reservation"), now)
        if op == "renew":
            return self.renew(req, now)
        if op == "stamp_warning":
            return self.stamp(req, now)
        if op == "delete":
            return self.delete(req, now)
        if op == "force_delete":
            return self.force_delete(req)
        raise ScratchError(f"unknown helper operation {op!r}")


def run_helper() -> int:
    """Installed entry: root only, served SUDO_UID only, helper clock only."""
    try:
        if os.geteuid() != 0:
            raise ScratchError("agent-scratch helper must run as root")
        config = load_config(CONFIG_PATH, require_root=True)
        if os.environ.get("SUDO_UID") != str(config.uid):
            raise ScratchError("SUDO_UID is not the configured served uid")
        data = sys.stdin.read(64 * 1024 + 1)
        if len(data) > 64 * 1024:
            raise ScratchError("helper request exceeds 64KiB")
        request = json.loads(data)
        if not isinstance(request, dict):
            raise ScratchError("helper request must be an object")
        print(json.dumps(RootHelper(config).handle(request, int(time.time()))))
        return 0
    except (ScratchError, OSError, ValueError) as exc:
        print(f"agent-scratch-helper: {exc}", file=sys.stderr)
        return 1



def _str(req: Mapping[str, object], name: str) -> str:
    value = req.get(name)
    if not isinstance(value, str) or not value:
        raise ScratchError(f"request {name} must be a non-empty string")
    return value

