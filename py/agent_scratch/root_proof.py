"""Gated root proof for agent-scratch, on a fresh disposable image only.

With no arguments this prints the checklist and does nothing. ``--run``
additionally needs root, ``--disposable``, a terminal with the typed
mount path, the pinned proof configuration, and a small configured
budget. The installed helper always serves only the production config,
so no sudoers line serves the proof: the human's own root process is
the authority here. With ``fs_uuid`` null it first provisions the fresh
disposable image through the same helper init as production, then a
provisioned image must have an empty mount. It then makes proof
reservations through the helper itself and deletes every one: kernel
behaviour directory tests cannot claim. Every quota write, nested
subvolume, snapshot, and reflink runs as the served uid, never as root.
Only simple quotas are selectable, so the proof runs the one configured
mode; full qgroups are not an option to prove or select. Sudoers,
password, production init, and boot-mount items stay manual checklist
lines, because automating a password prompt would prove the opposite
of the gate.
"""

from __future__ import annotations

import argparse
import errno
import json
import os
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from pathlib import Path

from agent_scratch.core import (
    CONFIG_PATH,
    DAY,
    GIB,
    PROOF_CONFIG_PATH,
    PYTHON_PATH,
    Config,
    Reservation,
    ScratchError,
    check_file_ancestry,
    load_config,
    make_reservation,
    parse_mountinfo_rows,
)
from agent_scratch.helper import RootHelper

MANUAL = (
    "init: from a terminal, production agent-scratch init --apply asks for "
    "the typed mount path and then the sudo password, and provisions only "
    "a fresh image (the disposable init below is automated, its sudo "
    "password path is not)",
    "sudoers: ordinary helper with no argument needs no password and "
    "refuses force and init; helper force prompts every time "
    "(timestamp_timeout=0) and serves force_delete and init only",
    "sudoers: visudo accepts both lines, and helper with any other "
    "argument refuses",
    "cli: force-release and init --apply refuse without a terminal and "
    "with wrong typed text",
    "boot: the human mount unit or fstab entry uses "
    "loop,compress=zstd:3,noatime,nosuid,nodev, and an unmounted or "
    "wrong-UUID mount refuses ordinary calls",
    "timer: only after this proof, a dry reap is inspected before the "
    "hourly timer is enabled",
)

AUTOMATED = (
    "a fresh disposable image provisioned through helper init from the "
    "pinned proof config, or an empty provisioned one",
    "mount is btrfs with nosuid and nodev, configuration chain root-owned",
    "configured simple quota mode only; full qgroups are not selectable",
    "served uid refuses writes to the image root and reservation shell, "
    "and writes in work/",
    "served uid: a 64MiB quota stops 128MiB of random writes with "
    "ENOSPC or EDQUOT while a neighbour still writes",
    "served uid: 128MiB in a nested subvolume stops at the same 64MiB "
    "quota with ENOSPC or EDQUOT",
    "served uid: snapshot plus original combined past 64MiB fails, "
    "although each side alone stays within it",
    "served uid: reflinking an 80MiB neighbour file into a 64MiB "
    "reservation fails, or is charged past the quota and blocks writes",
    "an open file blocks helper delete; closing it clears the block",
    "nested subvolumes delete confined, deepest first, with the shell",
    "an expired unwarned reservation refuses expired delete, defers 24h "
    "after the missed-warning stamp, then deletes",
    "a problem entry refuses ordinary force mode and deletes in force mode",
    "root lock and audit log beside the configuration record mutations",
    "the mount is empty again at the end",
)


def checklist() -> str:
    """Return the root proof checklist; run nothing."""
    lines = ["agent-scratch gated root proof", "", "Automated with --run:"]
    lines += [f"  [ ] {item}" for item in AUTOMATED]
    lines += ["", "Manual, by the human installing it:"]
    lines += [f"  [ ] {item}" for item in MANUAL]
    lines += [
        "",
        "Run the automated half only on a fresh disposable image:",
        f"  sudo env PYTHONPATH=/usr/local/lib/agent-scratch {PYTHON_PATH} -m",
        "    agent_scratch.root_proof --run --disposable",
        f"    --config {PROOF_CONFIG_PATH}",
        "The pinned interpreter, never bare python3, and no -I, or",
        "PYTHONPATH is ignored. It needs a terminal, the typed mount",
        "path, a budget of 1GiB to 16GiB (headroom, so ENOSPC cannot be",
        "a full image in disguise), and an empty or unprovisioned mount.",
        "It is not a timer or test-suite step.",
    ]
    return "\n".join(lines) + "\n"


MIB = 1024**2
QUOTA_MIB = 64
_UID_ENV = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "HOME": "/"}


def _create(helper: RootHelper, config: Config, name: str, now: int,
            quota_mib: int = QUOTA_MIB) -> Reservation:
    """Create one proof reservation through the helper."""
    reservation = make_reservation(
        config, name, "root proof", "root-proof", "proof",
        "Disposable root-proof reservation.", DAY, quota_mib * MIB, now)
    helper.handle({"op": "create", "reservation": reservation.to_json()}, now)
    return reservation


def _delete(helper: RootHelper, reservation: Reservation, now: int) -> None:
    helper.handle({"op": "delete", "name": reservation.name,
                   "uuid": reservation.uuid, "expired_only": False}, now)


def _expect_refusal(label: str, call: Callable[[], object]) -> None:
    try:
        call()
    except ScratchError as exc:
        print(f"PASS {label}: {exc}")
        return
    raise ScratchError(f"proof failed: {label} was not refused")


def _uid_writes(config: Config, shell: Path) -> None:
    code = (
        "import pathlib,sys\n"
        "root,shell,work=map(pathlib.Path,sys.argv[1:])\n"
        "for p in (root/'proof-x',shell/'proof-x'):\n"
        "    try:\n"
        "        p.write_text('x')\n"
        "    except PermissionError:\n"
        "        pass\n"
        "    else:\n"
        "        raise SystemExit(f'write accepted: {p}')\n"
        "(work/'ok').write_text('ok')\n")
    result = subprocess.run(
        [sys.executable, "-I", "-c", code, str(config.mount), str(shell),
         str(shell / "work")],
        cwd="/", user=config.uid, env=_UID_ENV, capture_output=True,
        text=True, check=False)
    if result.returncode != 0:
        raise ScratchError(f"served-uid write proof failed: {result.stderr.strip()}")
    print("PASS root and shell refuse served-uid writes; work/ accepts")


_WRITE_CODE = (
    "import json,os,sys\n"
    "path,count=sys.argv[1],int(sys.argv[2])\n"
    "written,error=0,None\n"
    "fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,0o600)\n"
    "try:\n"
    "    for _ in range(count):\n"
    "        view=memoryview(os.urandom(1024**2))\n"
    "        while view:\n"
    "            view=view[os.write(fd,view):]\n"
    "        os.fsync(fd)\n"
    "        written+=1\n"
    "except OSError as exc:\n"
    "    error=exc.errno\n"
    "finally:\n"
    "    os.close(fd)\n"
    "print(json.dumps({'written_mib':written,'errno':error}))\n")
_REFLINK_CODE = (
    "import fcntl,json,os,sys\n"
    "src=os.open(sys.argv[1],os.O_RDONLY|os.O_CLOEXEC)\n"
    "dst=os.open(sys.argv[2],os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_CLOEXEC,0o600)\n"
    "error=None\n"
    "try:\n"
    "    fcntl.ioctl(dst,0x40049409,src)  # FICLONE\n"
    "except OSError as exc:\n"
    "    error=exc.errno\n"
    "finally:\n"
    "    os.close(dst);os.close(src)\n"
    "print(json.dumps({'errno':error}))\n")


def _uid_child(config: Config, code: str, *args: str) -> dict[str, object]:
    """Run one small child as the served uid and read its JSON verdict."""
    result = subprocess.run(
        [sys.executable, "-I", "-c", code, *args], cwd="/", user=config.uid,
        env=_UID_ENV, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise ScratchError(
            f"served-uid proof child failed: {result.stderr.strip()}")
    value = json.loads(result.stdout)
    if not isinstance(value, dict):
        raise ScratchError("served-uid proof child returned no verdict")
    return value


def _uid_write(config: Config, path: Path, mib: int) -> tuple[int, int | None]:
    """Write random MiB as the served uid; completed MiB and errno."""
    value = _uid_child(config, _WRITE_CODE, str(path), str(mib))
    written, error = value.get("written_mib"), value.get("errno")
    if not isinstance(written, int) or not (error is None
                                            or isinstance(error, int)):
        raise ScratchError(f"served-uid write verdict is malformed: {value!r}")
    return written, error


def _must_write(config: Config, path: Path, mib: int, label: str) -> None:
    written, error = _uid_write(config, path, mib)
    if error is not None or written != mib:
        raise ScratchError(
            f"proof failed: {label} wrote {written}/{mib}MiB errno={error}")


def _must_hit_quota(config: Config, path: Path, mib: int, label: str) -> int:
    """Require ENOSPC or EDQUOT before all MiB fit; never a silent pass."""
    written, error = _uid_write(config, path, mib)
    if error not in (errno.ENOSPC, errno.EDQUOT) or written >= mib:
        raise ScratchError(
            f"proof failed: {label} wrote {written}/{mib}MiB "
            f"errno={error}; quota not shown to bound it")
    return written


def _uid_btrfs(config: Config, *args: str) -> None:
    """One btrfs subvolume operation as the served uid, or proof failure."""
    binary = shutil.which("btrfs", path=_UID_ENV["PATH"]) or "btrfs"
    result = subprocess.run(
        [binary, *args], cwd="/", user=config.uid, env=_UID_ENV,
        capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise ScratchError(
            f"proof failed: served-uid btrfs {' '.join(args)}: "
            f"{(result.stderr or result.stdout).strip()}")


def _quota(config: Config) -> None:
    stopped = _must_hit_quota(
        config, config.mount / "proof-a" / "work" / "random", 128,
        "128MiB plain writes against a 64MiB quota")
    _must_write(config, config.mount / "proof-b" / "work" / "neighbour", 1,
                "neighbour write after plain quota")
    print(f"PASS plain quota stops served-uid writes at {stopped}MiB; "
          "neighbour still writes")


def _nested_case(helper: RootHelper, config: Config, now: int) -> None:
    """128MiB in a served-uid nested subvolume against a 64MiB quota."""
    own = _create(helper, config, "proof-nested", now)
    nested = config.mount / own.name / "work" / "nested"
    _uid_btrfs(config, "subvolume", "create", str(nested))
    stopped = _must_hit_quota(
        config, nested / "random", 128,
        "128MiB nested-subvolume writes against a 64MiB quota")
    _must_write(config, config.mount / "proof-b" / "work" / "neighbour-n", 1,
                "neighbour write after nested quota")
    _delete(helper, own, now)
    print(f"PASS nested quota stops served-uid writes at {stopped}MiB")


def _snapshot_case(helper: RootHelper, config: Config, now: int) -> None:
    """Snapshot plus original past quota, each side alone within it.

    40MiB of original data, a served-uid snapshot into the neighbour,
    then 20MiB of new snapshot data: 60MiB unique. Twenty more MiB in
    the original is 60MiB for the original alone, but 80MiB combined,
    so a bound combined quota stops it with ENOSPC or EDQUOT. The
    snapshot lands in a carrier reservation, deleted confined after.
    """
    own = _create(helper, config, "proof-snapshot", now)
    carrier = _create(helper, config, "proof-carrier", now)
    work = config.mount / own.name / "work"
    _must_write(config, work / "data", 40, "snapshot original data")
    snapshot = config.mount / carrier.name / "work" / "proof-snap"
    _uid_btrfs(config, "subvolume", "snapshot",
               str(config.mount / own.name), str(snapshot))
    _must_write(config, snapshot / "work" / "extra", 20, "snapshot new data")
    stopped = _must_hit_quota(
        config, work / "more", 20,
        "snapshot plus original combined past a 64MiB quota")
    # Witness in proof-c, not the snapshot carrier: a correct charge
    # could legitimately leave the carrier near its own quota.
    _must_write(config, config.mount / "proof-c" / "work" / "neighbour-s", 1,
                "neighbour write after snapshot quota")
    _delete(helper, own, now)
    _delete(helper, carrier, now)
    print(f"PASS snapshot combined quota stops writes at {stopped}/20MiB")


def _reflink_case(helper: RootHelper, config: Config, now: int) -> None:
    """An 80MiB neighbour reflink into 64MiB: fail, or charge and block."""
    source = _create(helper, config, "proof-reflink-src", now, quota_mib=96)
    target = _create(helper, config, "proof-reflink", now)
    blob = config.mount / source.name / "work" / "blob"
    _must_write(config, blob, 80, "reflink source data")
    error = _uid_child(config, _REFLINK_CODE, str(blob),
                       str(config.mount / target.name / "work" / "clone")) \
        .get("errno")
    if error in (errno.ENOSPC, errno.EDQUOT):
        print(f"PASS reflink past quota fails errno={error}")
    elif error is None:
        qgroups = helper.handle({"op": "qgroups"}, now).get("qgroup_bytes")
        charged = qgroups.get(target.name) if isinstance(qgroups, dict) else None
        if not isinstance(charged, int) or charged <= QUOTA_MIB * MIB:
            raise ScratchError(
                f"proof failed: 80MiB reflink entered a 64MiB reservation "
                f"charged {charged!r} bytes; quota not shown to bound it")
        _must_hit_quota(config, config.mount / target.name / "work" / "more",
                        8, "write after charged reflink past quota")
        print(f"PASS reflink charged {charged} bytes past quota and blocks")
    else:
        raise ScratchError(f"proof failed: reflink errno={error}")
    _delete(helper, target, now)
    _delete(helper, source, now)


def _run(config: Config, config_path: Path) -> None:
    rows = parse_mountinfo_rows(
        Path("/proc/self/mountinfo").read_text(encoding="utf-8"))
    row = next((r for r in reversed(rows)
                if r.mountpoint == str(config.mount)), None)
    if row is None or row.fstype != "btrfs" \
            or not {"nosuid", "nodev"} <= set(row.options.split(",")):
        raise ScratchError("proof mount is not btrfs with nosuid,nodev")
    print("PASS mount is btrfs with nosuid,nodev")
    if config.quota_mode != "simple":
        raise ScratchError("root proof configured quota_mode is not simple")
    print("PASS configured simple quota mode")
    helper = RootHelper(config, config_path)
    now = int(time.time())
    proof_a = _create(helper, config, "proof-a", now)
    proof_b = _create(helper, config, "proof-b", now)
    proof_c = _create(helper, config, "proof-c", now)
    _uid_writes(config, config.mount / "proof-a")
    _quota(config)
    _delete(helper, proof_a, now)
    _nested_case(helper, config, now)
    _snapshot_case(helper, config, now)
    _reflink_case(helper, config, now)

    held = open(config.mount / "proof-b" / "work" / "held", "w",
                encoding="utf-8")
    try:
        _expect_refusal("open file blocks delete", lambda: helper.handle(
            {"op": "delete", "name": "proof-b", "uuid": proof_b.uuid,
             "expired_only": False}, now))
    finally:
        held.close()
    for nested in (config.mount / "proof-b" / "work" / "nested",
                   config.mount / "proof-b" / "work" / "nested" / "inner"):
        _uid_btrfs(config, "subvolume", "create", str(nested))
    _must_write(
        config, config.mount / "proof-b" / "work" / "nested" / "inner" / "x",
        1, "nested inner write")
    helper.handle({"op": "delete", "name": "proof-b", "uuid": proof_b.uuid,
                   "expired_only": False}, now)
    print("PASS nested subvolumes deleted confined with the shell")

    expiry = proof_c.expires_at
    _expect_refusal("expired unwarned delete", lambda: helper.handle(
        {"op": "delete", "name": "proof-c", "uuid": proof_c.uuid,
         "expired_only": True}, expiry))
    helper.handle({"op": "stamp_warning", "name": "proof-c",
                   "uuid": proof_c.uuid, "thresholds": [0],
                   "to": proof_c.owner, "via": "owner"}, expiry)
    _expect_refusal("missed-warning deferral", lambda: helper.handle(
        {"op": "delete", "name": "proof-c", "uuid": proof_c.uuid,
         "expired_only": True}, expiry + DAY // 2))
    helper.handle({"op": "delete", "name": "proof-c", "uuid": proof_c.uuid,
                   "expired_only": True}, expiry + DAY)
    print("PASS missed-warning deferral is 24h from the stamp")

    _create(helper, config, "proof-d", now)
    (config.mount / "proof-d" / "work").rmdir()
    _expect_refusal("ordinary mode force", lambda: helper.handle(
        {"op": "force_delete", "name": "proof-d", "reason": "root proof"},
        now, "ordinary"))
    helper.handle({"op": "force_delete", "name": "proof-d",
                   "reason": "root proof"}, now, "force")
    print("PASS problem entry deletes in force mode only")
    audit = config_path.parent / "audit.jsonl"
    if not (config_path.parent / "mutation.lock").is_file() \
            or audit.stat().st_mode & 0o777 != 0o600 \
            or '"force_delete"' not in audit.read_text(encoding="utf-8") \
            or '"refused"' not in audit.read_text(encoding="utf-8"):
        raise ScratchError("proof failed: root lock or audit log missing")
    print("PASS root lock and audit log beside the configuration")
    if any(config.mount.iterdir()):
        raise ScratchError("proof failed: mount is not empty at the end")
    print("PASS mount empty again; manual checklist items remain")


def _proof_config(path: Path) -> Config:
    """Load the one disposable config --run may serve, or refuse.

    The pin is the safeguard a general ``--config`` would not be: a
    root process here must never provision or delete from the production
    configuration, or from a proof config copied from it.
    """
    if path != PROOF_CONFIG_PATH:
        raise ScratchError(
            f"root proof --run serves only {PROOF_CONFIG_PATH}, not {path}")
    config = load_config(path, require_root=True)
    if not GIB <= config.budget_bytes <= 16 * GIB:
        raise ScratchError(
            "root proof needs a disposable budget of 1GiB to 16GiB")
    if CONFIG_PATH.exists() or CONFIG_PATH.is_symlink():
        production = load_config(CONFIG_PATH, require_root=True)
        if config.image == production.image \
                or config.mount == production.mount:
            raise ScratchError(
                "proof configuration names the production image or mount")
    return config


def _provision(config: Config, path: Path) -> Config:
    """Provision a fresh disposable image through helper init, once."""
    if config.fs_uuid is not None:
        return config
    # Same checking init, flock, and root audit as production; the human
    # typed the mount path before this and is already root, so no
    # sudoers line or password is invented for the proof config.
    RootHelper(config, path).handle(
        {"op": "init"}, int(time.time()), "force")
    print("PASS disposable image provisioned through helper init")
    reloaded = load_config(path, require_root=True)
    if reloaded.fs_uuid is None or reloaded.image != config.image \
            or reloaded.mount != config.mount:
        raise ScratchError("helper init did not record the disposable image")
    return reloaded


def _main(argv: Sequence[str] | None = None) -> int:
    """Print the checklist, or run it behind every gate.

    Private on purpose: ``python3 -m agent_scratch.root_proof`` is the
    only surface, not a declared console entry point.
    """
    parser = argparse.ArgumentParser(
        prog="agent-scratch-root-proof",
        description="Gated root proof checklist for agent-scratch. "
        "Default prints the checklist and does nothing.")
    parser.add_argument("--run", action="store_true",
                        help="run the automated proofs (root, disposable, "
                        "terminal, typed mount path, pinned proof config, "
                        "fresh or empty small image)")
    parser.add_argument("--disposable", action="store_true",
                        help="the configured image is fresh and disposable")
    parser.add_argument("--config", type=Path, default=PROOF_CONFIG_PATH,
                        help="pinned disposable configuration; --run "
                        "refuses any other path (default: "
                        "/etc/agent-scratch-proof/config.json)")
    args = parser.parse_args(argv)
    if not args.run:
        sys.stdout.write(checklist())
        return 0
    try:
        if os.geteuid() != 0:
            raise ScratchError("root proof must run as root")
        if not args.disposable:
            raise ScratchError("root proof needs --disposable")
        check_file_ancestry(Path(__file__).resolve())
        if not (sys.stdin.isatty() and sys.stdout.isatty()):
            raise ScratchError("root proof needs a terminal")
        config = _proof_config(args.config)
        if config.fs_uuid is not None and (
                not config.mount.is_dir() or any(config.mount.iterdir())):
            raise ScratchError("root proof needs an empty mount")
        if input(f"Type {config.mount} to run the root proof: ") \
                != str(config.mount):
            raise ScratchError("typed mount path did not match; nothing was done")
        config = _provision(config, args.config)
        if not config.mount.is_dir() or any(config.mount.iterdir()):
            raise ScratchError("root proof needs an empty mount")
        _run(config, args.config)
        return 0
    except (ScratchError, OSError, subprocess.SubprocessError) as exc:
        print(f"agent-scratch-root-proof: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(_main())
