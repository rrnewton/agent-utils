"""Gated root proof for agent-scratch, on a fresh disposable image only.

With no arguments this prints the checklist and does nothing. ``--run``
additionally needs root, ``--disposable``, a terminal with the typed
mount path, a small configured budget, and an empty mount. It then makes
four proof reservations through the helper itself and deletes every one:
kernel behaviour directory tests cannot claim. Sudoers, password, and
boot-mount items stay manual checklist lines, because automating a
password prompt would prove the opposite of the gate.
"""

from __future__ import annotations

import argparse
import errno
import os
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from pathlib import Path

from agent_scratch.core import (
    CONFIG_PATH,
    DAY,
    GIB,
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
    "init: from a terminal, agent-scratch init --apply asks for the typed "
    "mount path and then the sudo password, and provisions only a fresh image",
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
    "mount is btrfs with nosuid and nodev, configuration chain root-owned",
    "served uid refuses writes to the image root and reservation shell, "
    "and writes in work/",
    "a 64MiB qgroup quota bounds random writes while a neighbour writes",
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
        "  sudo env PYTHONPATH=/usr/local/lib/agent-scratch python3 -m",
        "    agent_scratch.root_proof --run --disposable",
        "It needs a terminal, the typed mount path, a budget of at most",
        "16GiB, and an empty mount. It is not a timer or test-suite step.",
    ]
    return "\n".join(lines) + "\n"


def _create(helper: RootHelper, config: Config, name: str, now: int) -> Reservation:
    """Create one proof reservation through the helper."""
    reservation = make_reservation(
        config, name, "root proof", "root-proof", "proof",
        "Disposable root-proof reservation.", DAY, 64 * 1024**2, now)
    helper.handle({"op": "create", "reservation": reservation.to_json()}, now)
    return reservation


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
        cwd="/", user=config.uid, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise ScratchError(f"served-uid write proof failed: {result.stderr.strip()}")
    print("PASS root and shell refuse served-uid writes; work/ accepts")


def _quota(config: Config) -> None:
    target = config.mount / "proof-a" / "work" / "random"
    try:
        with open(target, "wb") as handle:
            for _ in range(512):
                handle.write(os.urandom(1024**2))
                handle.flush()
                os.fsync(handle.fileno())
    except OSError as exc:
        if exc.errno not in (errno.ENOSPC, errno.EDQUOT):
            raise
    else:
        raise ScratchError("proof failed: 512MiB fitted a 64MiB quota")
    (config.mount / "proof-b" / "work" / "neighbour").write_bytes(
        os.urandom(1024**2))
    print("PASS qgroup quota bounds random writes; neighbour still writes")


def _run(config: Config, config_path: Path) -> None:
    rows = parse_mountinfo_rows(
        Path("/proc/self/mountinfo").read_text(encoding="utf-8"))
    row = next((r for r in reversed(rows)
                if r.mountpoint == str(config.mount)), None)
    if row is None or row.fstype != "btrfs" \
            or not {"nosuid", "nodev"} <= set(row.options.split(",")):
        raise ScratchError("proof mount is not btrfs with nosuid,nodev")
    print("PASS mount is btrfs with nosuid,nodev")
    helper = RootHelper(config, config_path)
    now = int(time.time())
    proof_a = _create(helper, config, "proof-a", now)
    proof_b = _create(helper, config, "proof-b", now)
    proof_c = _create(helper, config, "proof-c", now)
    _uid_writes(config, config.mount / "proof-a")
    _quota(config)
    helper.handle({"op": "delete", "name": "proof-a", "uuid": proof_a.uuid,
                   "expired_only": False}, now)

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
        subprocess.run(["btrfs", "subvolume", "create", str(nested)],
                       check=True, capture_output=True, text=True)
    (config.mount / "proof-b" / "work" / "nested" / "inner" / "x").write_text(
        "x", encoding="utf-8")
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
            or '"force_delete"' not in audit.read_text(encoding="utf-8"):
        raise ScratchError("proof failed: root lock or audit log missing")
    print("PASS root lock and audit log beside the configuration")
    if any(config.mount.iterdir()):
        raise ScratchError("proof failed: mount is not empty at the end")
    print("PASS mount empty again; manual checklist items remain")


def main(argv: Sequence[str] | None = None) -> int:
    """Print the checklist, or run it behind every gate."""
    parser = argparse.ArgumentParser(
        prog="agent-scratch-root-proof",
        description="Gated root proof checklist for agent-scratch. "
        "Default prints the checklist and does nothing.")
    parser.add_argument("--run", action="store_true",
                        help="run the automated proofs (root, disposable, "
                        "terminal, typed mount path, empty small image)")
    parser.add_argument("--disposable", action="store_true",
                        help="the configured image is fresh and disposable")
    parser.add_argument("--config", type=Path, default=CONFIG_PATH,
                        help="root-owned configuration (default: "
                        "/etc/agent-scratch/config.json)")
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
        config = load_config(args.config, require_root=True)
        if config.fs_uuid is None or not 256 * 1024**2 <= config.budget_bytes <= 16 * GIB:
            raise ScratchError(
                "root proof needs a provisioned image with a budget of "
                "256MiB to 16GiB")
        if not config.mount.is_dir() or any(config.mount.iterdir()):
            raise ScratchError("root proof needs an empty mount")
        if input(f"Type {config.mount} to run the root proof: ") \
                != str(config.mount):
            raise ScratchError("typed mount path did not match; nothing was done")
        _run(config, args.config)
        return 0
    except (ScratchError, OSError, subprocess.SubprocessError) as exc:
        print(f"agent-scratch-root-proof: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
