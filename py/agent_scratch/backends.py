"""Backends: the checking root helper client, and a directory fake for tests.

Production code constructs only :class:`HelperBackend`; there is no flag,
environment variable, or configuration value that selects the directory
backend. Tests construct it directly.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from collections.abc import Callable, Sequence
from pathlib import Path

from agent_scratch.core import (
    HELPER_PATH,
    HELPER_VERSION,
    SUDO_PATH,
    Config,
    Entry,
    Reservation,
    ScratchError,
    check_admission,
    loads_json,
    missed_warning_deferral,
    parse_mountinfo,
    proc_in_use,
    read_entries,
    renew_reservation,
    reservation_from_json,
    stamp_warnings,
    validate_name,
    write_metadata,
)


def valid_entry(mount: Path, name: str, ident: str | None = None) -> Reservation:
    """Re-read one reservation and prove identity, for every mutation."""
    validate_name(name)
    shell = mount / name
    if shell.is_symlink() or not shell.is_dir() or shell.parent != mount:
        raise ScratchError(f"reservation {name} is not a direct child directory")
    for entry in read_entries(mount):
        if entry.name == name:
            if entry.status != "valid" or entry.reservation is None:
                raise ScratchError(f"reservation {name} is {entry.status}: {entry.reason}")
            if ident is not None and entry.reservation.uuid != ident:
                raise ScratchError(
                    f"reservation {name} UUID changed; refusing to act on a "
                    "different incarnation")
            return entry.reservation
    raise ScratchError(f"reservation {name} does not exist")


class DirectoryBackend:
    """A fake btrfs layer over a directory. Records calls in order."""

    def __init__(self, config: Config) -> None:
        self.config = config
        self.calls: list[str] = []
        self.qgroups: dict[str, int] = {}
        self.fail_at: str | None = None
        self.fail_rollback = False
        self.in_use: Callable[[Path], list[str]] = proc_in_use

    def entries(self) -> tuple[Entry, ...]:
        """Return every top-level entry."""
        return read_entries(self.config.mount, self.qgroups)

    def _step(self, step: str) -> None:
        self.calls.append(step)
        if self.fail_at == step:
            raise ScratchError(f"injected failure at {step}")

    def create(self, r: Reservation) -> None:
        """Create one reservation after re-validation."""
        check_admission(self.config, self.entries(), r)
        shell = self.config.mount / r.name
        try:
            self._step("subvolume_create")
            shell.mkdir()
            # Quota before any writable directory exists.
            self.calls.append(f"qgroup_limit work_exists={(shell / 'work').exists()}")
            if self.fail_at == "qgroup_limit":
                raise ScratchError("injected failure at qgroup_limit")
            self.qgroups[r.name] = 0
            self._step("metadata")
            write_metadata(shell, r)
            self._step("work")
            (shell / "work").mkdir(mode=0o700)
            os.chmod(shell / "work", 0o700)
        except BaseException:
            if shell.exists() and not self.fail_rollback:
                shutil.rmtree(shell, ignore_errors=True)
                self.qgroups.pop(r.name, None)
            raise

    def renew(self, name: str, ident: str, now: int, ttl: int,
              reason: str | None) -> Reservation:
        """Renew one reservation after re-validation."""
        updated = renew_reservation(
            self.config, valid_entry(self.config.mount, name, ident), now, ttl, reason)
        write_metadata(self.config.mount / name, updated)
        return updated

    def stamp(self, name: str, ident: str, thresholds: Sequence[int], now: int,
              to: str, via: str) -> Reservation:
        """Stamp delivered warnings after re-validation."""
        updated = stamp_warnings(
            valid_entry(self.config.mount, name, ident), thresholds, now, to, via,
            coordinator=self.config.coordinator)
        write_metadata(self.config.mount / name, updated)
        return updated

    def delete(self, name: str, ident: str, now: int, *, expired_only: bool) -> None:
        """Delete one reservation after re-validation."""
        r = valid_entry(self.config.mount, name, ident)
        if expired_only and now < r.expires_at:
            raise ScratchError(f"reservation {name} has not expired; refusing delete")
        if expired_only and (reason := missed_warning_deferral(r, now)):
            raise ScratchError(f"reservation {name}: {reason}")
        if evidence := self.in_use(self.config.mount / name):
            raise ScratchError(
                f"reservation {name} is in use ({'; '.join(evidence)})")
        self.calls.append(f"delete {name}")
        shutil.rmtree(self.config.mount / name)
        self.qgroups.pop(name, None)

    def force_delete(self, name: str, reason: str) -> None:
        """Force-delete one problem entry."""
        validate_name(name)
        shell = self.config.mount / name
        if shell.is_symlink() or not shell.is_dir():
            raise ScratchError(f"force-release target {name} is not a directory")
        entry = next((e for e in self.entries() if e.name == name), None)
        if entry is None or entry.status in ("valid", "foreign"):
            raise ScratchError(f"force-release refuses {name}: "
                               f"{entry.status if entry else 'missing'}")
        if evidence := self.in_use(shell):
            raise ScratchError(
                f"reservation {name} is in use ({'; '.join(evidence)})")
        self.calls.append(f"force_delete {name} {reason}")
        shutil.rmtree(shell)
        self.qgroups.pop(name, None)

    def init_image(self) -> dict[str, object]:
        """Provision the image, or refuse."""
        raise ScratchError("the directory backend cannot provision an image")


# A request and whether it takes the passworded pinned-argv path.
Runner = Callable[[dict[str, object], bool], dict[str, object]]


class HelperVersionError(ScratchError):
    """Installed helper and client disagree; never hidden as unknown bytes."""


class HelperBackend:
    """Mutations through one installed root helper, JSON on stdin, fixed argv.

    No operation takes a general path or command from the caller; paths come
    from the root-owned configuration both sides read. Ordinary operations
    use the no-argument NOPASSWD sudoers entry and ``sudo -n``. Force and
    init use the pinned ``force`` argument under PASSWD, without ``-n``, so
    sudo prompts on the terminal; no JSON field claims a human.
    """

    def __init__(self, config: Config, runner: Runner | None = None) -> None:
        self.config = config
        self._runner = runner or self._sudo
        self._checked = False

    def _sudo(self, request: dict[str, object],
              privileged: bool = False) -> dict[str, object]:
        if not HELPER_PATH.is_file() or not os.access(HELPER_PATH, os.X_OK):
            raise ScratchError(
                f"root helper {HELPER_PATH} is not installed; run "
                "agent-scratch init --print-install and have a human install it")
        # The request is JSON on stdin; a password prompt still reaches
        # the terminal because sudo opens it directly.
        argv = [str(SUDO_PATH), str(HELPER_PATH), "force"] if privileged \
            else [str(SUDO_PATH), "-n", str(HELPER_PATH)]
        result = subprocess.run(
            argv, input=json.dumps(request),
            capture_output=True, text=True, timeout=180, check=False)
        if result.returncode != 0:
            raise ScratchError(
                f"helper {request.get('op')} refused: "
                f"{(result.stderr or result.stdout).strip()}")
        try:
            value = loads_json(result.stdout)
        except ValueError as exc:
            raise ScratchError("helper returned non-JSON") from exc
        if not isinstance(value, dict):
            raise ScratchError("helper returned a non-object")
        return value

    def _call(self, request: dict[str, object], *,
              privileged: bool = False) -> dict[str, object]:
        if not self._checked and request.get("op") != "version":
            # The handshake always takes the ordinary path; the force
            # mode serves force_delete and init only.
            version = self._runner({"op": "version"}, False)
            if version.get("version") != HELPER_VERSION:
                raise HelperVersionError(
                    f"helper version {version.get('version')!r} != {HELPER_VERSION}; "
                    "have a human reinstall the root-owned copy")
            self._checked = True
        return self._runner(request, privileged)

    def entries(self) -> tuple[Entry, ...]:
        """Return every top-level entry."""
        if self.config.fs_uuid is not None and parse_mountinfo(
                Path("/proc/self/mountinfo").read_text(encoding="utf-8"),
                self.config.mount) != "btrfs":
            raise ScratchError(
                f"{self.config.mount} is not a btrfs mount; refusing an empty list")
        qgroups: dict[str, int] | None = None
        try:
            raw = self._call({"op": "qgroups"}).get("qgroup_bytes")
            if isinstance(raw, dict):
                qgroups = {str(k): int(v) for k, v in raw.items()
                           if isinstance(v, int) and not isinstance(v, bool)}
        except HelperVersionError:
            raise
        except ScratchError:
            qgroups = None  # bytes are unknown, never zero
        return read_entries(self.config.mount, qgroups)

    def create(self, r: Reservation) -> None:
        """Create one reservation after re-validation."""
        self._call({"op": "create", "reservation": r.to_json()})

    def _reservation(self, value: dict[str, object], name: str) -> Reservation:
        return reservation_from_json(value.get("reservation"), name)

    def renew(self, name: str, ident: str, now: int, ttl: int,
              reason: str | None) -> Reservation:
        """Renew one reservation; the helper clock decides, no client now."""
        return self._reservation(self._call({
            "op": "renew", "name": name, "uuid": ident,
            "ttl_seconds": ttl, "reason": reason}), name)

    def stamp(self, name: str, ident: str, thresholds: Sequence[int], now: int,
              to: str, via: str) -> Reservation:
        """Stamp delivered warnings; the helper clock decides."""
        return self._reservation(self._call({
            "op": "stamp_warning", "name": name, "uuid": ident,
            "thresholds": list(thresholds), "to": to, "via": via}), name)

    def delete(self, name: str, ident: str, now: int, *, expired_only: bool) -> None:
        """Delete one reservation; the helper clock decides."""
        self._call({"op": "delete", "name": name, "uuid": ident,
                    "expired_only": expired_only})

    def force_delete(self, name: str, reason: str) -> None:
        """Force-delete one problem entry, on the passworded path."""
        self._call({"op": "force_delete", "name": name, "reason": reason},
                   privileged=True)

    def init_image(self) -> dict[str, object]:
        """Provision the image, on the passworded path."""
        return self._call({"op": "init"}, privileged=True)

