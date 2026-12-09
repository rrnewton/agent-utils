"""The checking root helper. Installed root-owned; never run from a checkout.

Two fixed argv modes, one JSON request on stdin, no general path or
command operation. No argument is the ordinary NOPASSWD mode and refuses
force and init; the pinned ``force`` argument is the PASSWD mode and
serves force_delete and init only. Paths, budget, caps, and the one
served uid come only from the root-owned configuration. The installed
entry reads only the production configuration; the disposable proof
constructs ``RootHelper`` in the human's own root process instead, so no
sudoers line serves a second config. The invoking user is ``SUDO_UID``.
The helper's own clock decides expiry and stamps, so a caller cannot
tell it the future.

Every mutation holds a root flock beside the configuration and writes a
root audit log there, attempt and outcome. Delete re-reads metadata,
checks name, UUID, and subvolume root, enforces the missed-warning
deferral from the stamps for expired deletes, proves the shell is not
in use in /proc, and deletes nested subvolumes confined, deepest first.
"""

from __future__ import annotations

import fcntl
import json
import os
import pwd
import re
import stat
import subprocess
import sys
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from typing import Concatenate, ParamSpec

from agent_scratch.backends import valid_entry
from agent_scratch.core import (
    CONFIG_PATH,
    HELPER_VERSION,
    MAX_NESTED_SUBVOLUMES,
    Config,
    ScratchError,
    check_admission,
    check_directory_chain,
    check_file_ancestry,
    config_to_json,
    load_config,
    loads_json,
    missed_warning_deferral,
    parse_mountinfo,
    proc_in_use,
    read_entries,
    renew_reservation,
    reservation_from_json,
    stamp_warnings,
    validate_name,
    write_atomic,
    write_metadata,
)

Runner = Callable[[Sequence[str]], str]


def btrfs_argv(op: str, *args: str) -> list[str]:
    """Pure argv construction, unit-tested as data; no shell anywhere."""
    table = {
        "subvolume_create": ["btrfs", "subvolume", "create"],
        "subvolume_delete": ["btrfs", "subvolume", "delete"],
        "subvolume_list": ["btrfs", "subvolume", "list"],
        "qgroup_limit": ["btrfs", "qgroup", "limit"],
        "qgroup_show": ["btrfs", "qgroup", "show", "-re", "--raw"],
        "rootid": ["btrfs", "inspect-internal", "rootid"],
        "filesystem_show": ["btrfs", "filesystem", "show"],
        "quota_simple": ["btrfs", "quota", "enable", "--simple"],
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


def parse_subvolume_list(text: str) -> tuple[str, ...]:
    """Paths relative to the top level; one unparsable line refuses all.

    A subvolume name with a newline cannot be represented in this output,
    so refusing is the confined answer, never a guessed delete.
    """
    paths: list[str] = []
    for line in text.splitlines():
        if not line:
            continue
        match = re.fullmatch(
            r"ID [0-9]+ gen [0-9]+ top level [0-9]+ path (.+)", line)
        if match is None:
            raise ScratchError(f"unparsable btrfs subvolume list line {line!r}")
        paths.append(match.group(1).removeprefix("<FS_TREE>/"))
    return tuple(paths)


_P = ParamSpec("_P")


def _mutating(fn: Callable[Concatenate[RootHelper, _P], dict[str, object]]) \
        -> Callable[Concatenate[RootHelper, _P], dict[str, object]]:
    def wrapper(self: RootHelper, /, *args: _P.args,
                **kwargs: _P.kwargs) -> dict[str, object]:
        with self._locked():
            return fn(self, *args, **kwargs)
    return wrapper


# Exact request fields per operation. A client clock, a claimed human,
# or any other extra field is an unknown field and refuses.
_REQUEST_FIELDS = {
    "version": {"op"},
    "qgroups": {"op"},
    "init": {"op"},
    "create": {"op", "reservation"},
    "renew": {"op", "name", "uuid", "ttl_seconds", "reason"},
    "stamp_warning": {"op", "name", "uuid", "thresholds", "to", "via"},
    "delete": {"op", "name", "uuid", "expired_only"},
    "force_delete": {"op", "name", "reason"},
}
_PRIVILEGED = frozenset({"force_delete", "init"})


class RootHelper:
    """Checking root operations over the configured image."""
    def __init__(self, config: Config, config_path: Path = CONFIG_PATH,
                 run: Runner = _run, proc: Path = Path("/proc"),
                 chain_owner: int = 0) -> None:
        self.config, self.config_path, self.run = config, config_path, run
        self.proc, self.chain_owner = proc, chain_owner
        self._lock_depth = 0

    def _check_chain(self, directory: Path, *,
                     allow_missing: bool = False) -> None:
        check_directory_chain(directory, owner=self.chain_owner,
                              allow_missing=allow_missing)

    @contextmanager
    def _locked(self) -> Iterator[None]:
        """One root flock beside the configuration, for every mutation."""
        if self._lock_depth:
            self._lock_depth += 1
            try:
                yield
            finally:
                self._lock_depth -= 1
            return
        path = self.config_path.parent / "mutation.lock"
        fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW
                     | os.O_CLOEXEC, 0o600)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid():
                raise ScratchError(f"mutation lock {path} is not an owned plain file")
            os.fchmod(fd, 0o600)
            fcntl.flock(fd, fcntl.LOCK_EX)
            self._lock_depth = 1
            yield
        finally:
            self._lock_depth = 0
            os.close(fd)

    def _audit(self, row: Mapping[str, object]) -> None:
        """Append one root audit row beside the configuration, fsynced."""
        path = self.config_path.parent / "audit.jsonl"
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND
                     | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid():
                raise ScratchError(f"audit log {path} is not an owned plain file")
            os.fchmod(fd, 0o600)
            os.write(fd, (json.dumps(dict(row), sort_keys=True) + "\n")
                     .encode("utf-8"))
            os.fsync(fd)
        finally:
            os.close(fd)

    def _refuse_in_use(self, shell: Path) -> None:
        evidence = proc_in_use(shell, self.proc, strict=True)
        if evidence:
            raise ScratchError(
                f"reservation {shell.name} is in use ({'; '.join(evidence)})")

    def _filesystem_bytes(self) -> int:
        info = os.statvfs(self.config.mount)
        return info.f_blocks * info.f_frsize

    def _verify_mount(self) -> None:
        cfg = self.config
        if cfg.fs_uuid is None:
            raise ScratchError("configuration has no fs_uuid; run init --apply first")
        self._check_chain(cfg.mount.parent)
        if cfg.mount.is_symlink() or not cfg.mount.is_dir():
            raise ScratchError(f"mount {cfg.mount} is missing")
        fd = os.open(cfg.mount, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
        os.close(fd)
        fstype = parse_mountinfo(
            (self.proc / "self" / "mountinfo").read_text(encoding="utf-8"),
            cfg.mount)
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

    @staticmethod
    def _is_subvolume_root(path: Path) -> bool:
        try:
            info = path.lstat()
        except OSError:
            return False
        return stat.S_ISDIR(info.st_mode) and info.st_ino == 256

    def _subvolume(self, name: str) -> Path:
        shell = self.config.mount / validate_name(name)
        if not self._is_subvolume_root(shell):
            raise ScratchError(f"{name} is not a btrfs subvolume root")
        return shell

    def _confined(self, parts: Sequence[str]) -> Path:
        """One listed subvolume, proven under the mount with no link."""
        current = self.config.mount
        for part in parts:
            current = current / part
            info = current.lstat()
            if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
                raise ScratchError(
                    f"nested subvolume path {current} crosses a link or "
                    "non-directory; refusing the whole delete")
        if not self._is_subvolume_root(current):
            raise ScratchError(f"nested path {current} is not a subvolume root")
        return current

    def _delete_confined(self, shell: Path) -> None:
        """Delete nested subvolumes confined and deepest first, then shell.

        The btrfs list is the census. Entries outside this shell are not
        this reservation's; an entry spelled under it with ``..``, an
        empty component, a link in the chain, or no subvolume root
        refuses the whole delete before anything is removed.
        """
        listed = parse_subvolume_list(
            self.run(btrfs_argv("subvolume_list", str(self.config.mount))))
        nested: list[tuple[str, ...]] = []
        for raw in listed:
            if raw == shell.name or not raw.startswith(shell.name + "/"):
                continue
            parts = tuple(raw.split("/"))
            if any(part in ("", ".", "..") for part in parts):
                raise ScratchError(
                    f"nested subvolume {raw!r} is not confined to {shell.name}")
            nested.append(parts)
        if len(nested) != len(set(nested)):
            raise ScratchError("btrfs subvolume list repeats a nested path")
        if len(nested) > MAX_NESTED_SUBVOLUMES:
            raise ScratchError(
                f"more than {MAX_NESTED_SUBVOLUMES} nested subvolumes; "
                "a human must inspect this reservation first")
        ordered = sorted(nested, key=lambda p: (-len(p), p))
        targets = [self._confined(parts) for parts in ordered]
        for parts, target in zip(ordered, targets, strict=True):
            self._confined(parts)  # prove it again at the moment of use
            self.run(btrfs_argv("subvolume_delete", str(target)))
        # Enumeration and nested deletes can take a while, so scan in use
        # again immediately before the final shell delete. This narrows,
        # and does not close, the window the user guide names.
        self._refuse_in_use(shell)
        self.run(btrfs_argv("subvolume_delete", str(shell)))

    @_mutating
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
        # Admission fits the smaller of the configured budget and the
        # filesystem statvfs actually reports, never the spelling alone.
        budget = min(self.config.budget_bytes, self._filesystem_bytes())
        if budget <= 0:
            raise ScratchError("scratch filesystem reports no size; refusing creation")
        check_admission(replace(self.config, budget_bytes=budget),
                        read_entries(self.config.mount, self._qgroups()), r)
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

    @_mutating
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

    @_mutating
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
            [int(t) for t in thresholds], now, _str(req, "to"), _str(req, "via"),
            coordinator=self.config.coordinator)
        write_metadata(self.config.mount / name, updated)
        return {"reservation": updated.to_json()}

    @_mutating
    def delete(self, req: Mapping[str, object], now: int) -> dict[str, object]:
        """Delete one reservation after re-validation."""
        self._verify_mount()
        name = _str(req, "name")
        shell = self._subvolume(name)
        r = valid_entry(self.config.mount, name, _str(req, "uuid"))
        expired_only = req.get("expired_only")
        if not isinstance(expired_only, bool):
            raise ScratchError("expired_only must be a boolean")
        if expired_only and now < r.expires_at:
            raise ScratchError(f"reservation {name} has not expired by the helper clock")
        if expired_only and (reason := missed_warning_deferral(r, now)):
            raise ScratchError(f"reservation {name}: {reason}")
        # In use blocks every delete, expired or ordinary release alike:
        # the client scan is advice, this root scan is the authority.
        self._refuse_in_use(shell)
        self._delete_confined(shell)
        return {"deleted": name}

    @_mutating
    def force_delete(self, req: Mapping[str, object]) -> dict[str, object]:
        """Force-delete one problem entry."""
        self._verify_mount()
        name = _str(req, "name")
        reason = _str(req, "reason")
        if not reason.strip():
            raise ScratchError("force-release needs a reason")
        if len(reason) > 500 or "\n" in reason or "\r" in reason:
            raise ScratchError("force-release reason must be one line of at most 500 characters")
        entry = next((e for e in read_entries(self.config.mount, self._qgroups())
                      if e.name == name), None)
        if entry is None or entry.status in ("valid", "foreign"):
            raise ScratchError(f"force-release refuses {name}: "
                               f"{entry.status if entry else 'missing'}")
        shell = self._subvolume(name)
        self._refuse_in_use(shell)
        self._delete_confined(shell)
        return {"deleted": name, "status": entry.status}

    @_mutating
    def init(self) -> dict[str, object]:
        """Provision a fresh dedicated image. No overwrite, no non-empty mount.

        Untested against a real kernel in this slice: the gated root proof
        script in the user guide must run before enablement. The mount
        spelling is one direct child of /mnt and the image is outside
        system trees (both proven when configuration was parsed); here
        both parent chains must be root-owned, with no link.
        """
        cfg = self.config
        if cfg.quota_mode != "simple":
            raise ScratchError("init refuses: quota_mode must be simple")
        if cfg.fs_uuid is not None or cfg.image.exists() or cfg.image.is_symlink():
            raise ScratchError("init refuses: image or fs_uuid already exists")
        self._check_chain(cfg.image.parent, allow_missing=True)
        self._check_chain(cfg.mount.parent)
        if self.config_path.is_symlink() or not self.config_path.is_file():
            raise ScratchError("init refuses: configuration is not a plain file")
        if cfg.mount.exists() and (cfg.mount.is_symlink() or not cfg.mount.is_dir()
                                   or any(cfg.mount.iterdir())):
            raise ScratchError("init refuses: mount point is not an empty directory")
        if parse_mountinfo(
                (self.proc / "self" / "mountinfo").read_text(encoding="utf-8"),
                cfg.mount) is not None:
            raise ScratchError("init refuses: mount point is already mounted")
        cfg.image.parent.mkdir(parents=True, exist_ok=True)
        self._check_chain(cfg.image.parent)
        fd = os.open(cfg.image, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.close(fd)
        mounted = False
        try:
            self.run(["chattr", "+C", str(cfg.image)])  # NOCOW before truncate
            with open(cfg.image, "r+b") as handle:
                handle.truncate(cfg.budget_bytes)
            # Label from the validated mount slug, so the disposable
            # proof image is not spelled as production.
            self.run(["mkfs.btrfs", "-f", "-m", "single", "-d", "single",
                      "-L", cfg.mount.name, str(cfg.image)])
            cfg.mount.mkdir(parents=True, exist_ok=True)
            self._check_chain(cfg.mount.parent)
            if cfg.mount.is_symlink() or not cfg.mount.is_dir():
                raise ScratchError("init refuses: mount point is not a plain directory")
            self.run(["mount", "-o",
                      "loop,compress=zstd:3,noatime,nosuid,nodev",
                      str(cfg.image), str(cfg.mount)])
            mounted = True
            self.run(btrfs_argv("quota_simple", str(cfg.mount)))
            os.chmod(cfg.mount, 0o755)
            shown = self.run(btrfs_argv("filesystem_show", str(cfg.mount)))
            match = re.search(r"uuid:\s*(\S+)", shown)
            if match is None:
                raise ScratchError("could not read the new filesystem UUID")
            # Canonical rewrite of the parsed configuration, from an
            # O_EXCL temporary, refusing a symlink at the target.
            updated = replace(cfg, fs_uuid=match.group(1))
            write_atomic(self.config_path,
                         json.dumps(config_to_json(updated), indent=1,
                                    sort_keys=True) + "\n", 0o644)
            return {"fs_uuid": match.group(1), "mount": str(cfg.mount)}
        except BaseException:
            if mounted:
                subprocess.run(["umount", str(cfg.mount)], check=False)
            cfg.image.unlink(missing_ok=True)
            raise

    def _audit_row(self, req: Mapping[str, object], now: int, mode: str,
                   op: str) -> dict[str, object]:
        """One audit attempt row, bounded to named scalar fields."""
        row: dict[str, object] = {
            "event": "helper_request" if op in ("version", "qgroups")
            else "helper_mutation",
            "phase": "attempt", "at": now, "op": op,
            "uid": self.config.uid, "mode": mode}
        for key in ("name", "uuid", "expired_only"):
            if key in req and isinstance(req[key], (str, bool)):
                row[key] = req[key]
        if isinstance(req.get("reason"), str):
            row["reason"] = str(req["reason"])[:500]
        reservation = req.get("reservation")
        if isinstance(reservation, dict) \
                and isinstance(reservation.get("name"), str):
            row["name"] = str(reservation["name"])[:48]
        return row

    def handle(self, req: Mapping[str, object], now: int,
               mode: str = "ordinary") -> dict[str, object]:
        """Dispatch one validated request in its authorisation mode."""
        if mode not in ("ordinary", "force"):
            raise ScratchError(f"unknown helper mode {mode!r}")
        op = req.get("op")
        if not isinstance(op, str) or op not in _REQUEST_FIELDS:
            raise ScratchError(f"unknown helper operation {op!r}")
        if set(req) != _REQUEST_FIELDS[op]:
            raise ScratchError(
                f"helper {op} fields must be exactly "
                f"{sorted(_REQUEST_FIELDS[op])}, got {sorted(req)}")
        if (mode == "ordinary" and op in _PRIVILEGED) \
                or (mode == "force" and op not in _PRIVILEGED):
            # A mode refusal is audited like a refused mutation, attempt
            # and outcome under the lock, not a silent raise. Unknown
            # operations and wrong fields above still refuse unaudited:
            # they have no validated operation to name.
            error = ScratchError(
                f"helper {op} needs the passworded force mode; the "
                "no-argument mode refuses it" if mode == "ordinary" else
                "helper force mode serves force_delete and init only")
            with self._locked():
                row = self._audit_row(req, now, mode, op)
                self._audit(row)
                self._audit({**row, "phase": "refused",
                             "error": str(error)[:500]})
            raise error
        if op == "version":
            return {"version": HELPER_VERSION}
        if op == "qgroups":
            self._verify_mount()
            return {"qgroup_bytes": self._qgroups()}
        with self._locked():
            row = self._audit_row(req, now, mode, op)
            self._audit(row)
            try:
                if op == "init":
                    result = self.init()
                elif op == "create":
                    result = self.create(req.get("reservation"), now)
                elif op == "renew":
                    result = self.renew(req, now)
                elif op == "stamp_warning":
                    result = self.stamp(req, now)
                elif op == "delete":
                    result = self.delete(req, now)
                else:
                    result = self.force_delete(req)
            except BaseException as exc:
                self._audit({**row, "phase": "refused", "error": str(exc)[:500]})
                raise
            self._audit({**row, "phase": "ok",
                         **{k: result[k] for k in
                            ("deleted", "status", "fs_uuid") if k in result}})
            return result


def helper_mode(argv: Sequence[str]) -> str:
    """Fixed argv: no argument is ordinary, ``force`` is passworded."""
    if not argv:
        return "ordinary"
    if list(argv) == ["force"]:
        return "force"
    raise ScratchError("helper takes no argument, or the pinned force argument")


def run_helper() -> int:
    """Installed entry: root only, served SUDO_UID only, helper clock only."""
    try:
        mode = helper_mode(sys.argv[1:])
        if os.geteuid() != 0:
            raise ScratchError("agent-scratch helper must run as root")
        # Ancestry self-check: the running code and the invoked helper
        # must be plain root-owned files under root-owned chains, so a
        # checkout or user-writable copy can never be the root copy.
        check_file_ancestry(Path(__file__).resolve())
        if sys.argv[0]:
            check_file_ancestry(Path(sys.argv[0]).resolve())
        os.chdir("/")  # the helper's own cwd is never in-use evidence
        config = load_config(CONFIG_PATH, require_root=True)
        if os.environ.get("SUDO_UID") != str(config.uid):
            raise ScratchError("SUDO_UID is not the configured served uid")
        data = sys.stdin.read(64 * 1024 + 1)
        if len(data) > 64 * 1024:
            raise ScratchError("helper request exceeds 64KiB")
        request = loads_json(data)
        if not isinstance(request, dict):
            raise ScratchError("helper request must be an object")
        print(json.dumps(RootHelper(config).handle(
            request, int(time.time()), mode)))
        return 0
    except (ScratchError, OSError, ValueError) as exc:
        print(f"agent-scratch-helper: {exc}", file=sys.stderr)
        return 1



def _str(req: Mapping[str, object], name: str) -> str:
    value = req.get(name)
    if not isinstance(value, str) or not value:
        raise ScratchError(f"request {name} must be a non-empty string")
    return value

