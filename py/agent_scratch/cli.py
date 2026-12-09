"""Command line for agent-scratch: TTL reservations in a dedicated image."""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
from collections.abc import Sequence
from importlib.resources import files
from pathlib import Path

from agent_scratch import __version__
from agent_scratch.backends import HelperBackend
from agent_scratch.core import (
    CONFIG_PATH,
    CONFIG_SCHEMA,
    GIB,
    HELPER_PATH,
    Config,
    ScratchError,
    Service,
    load_config,
    parse_quota,
    parse_ttl,
    validate_config_paths,
)


def build_parser() -> argparse.ArgumentParser:
    """Build the argument parser."""
    p = argparse.ArgumentParser(
        prog="agent-scratch",
        description="TTL scratch reservations: one btrfs subvolume each, in a "
        "dedicated image with a root-owned top level, qgroup quotas, warnings "
        "before expiry, and a reaper that never auto-deletes problem entries. "
        "An accident boundary for cooperative agents, not containment.",
        epilog="Examples:\n"
        "  agent-scratch quickstart\n"
        "  agent-scratch init --print-install\n"
        "  agent-scratch create build-a --purpose 'build cache' --owner agent-a "
        "--lane lane-a --readme 'Disposable cache for one build.'\n"
        "  agent-scratch list --format json\n"
        "  agent-scratch renew build-a --ttl 3d\n"
        "  agent-scratch reap            # dry run\n"
        "  agent-scratch reap --apply\n\n"
        "Exit codes: 0 clean, 1 refusal or reap problems/deferrals, 2 usage.",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--version", action="version", version=f"%(prog)s {__version__}",
                   help="show the version and exit")
    p.add_argument("--userguide", action="store_true",
                   help="print the complete embedded operator guide and exit")
    sub = p.add_subparsers(dest="command")

    def fmt(parser: argparse.ArgumentParser) -> None:
        parser.add_argument("--format", choices=("human", "json"), default="human",
                            help="report format (default: human; json is stable)")

    sub.add_parser("quickstart", help="print the one-screen introduction")
    sub.add_parser("userguide", help="print the complete operator guide")
    init = sub.add_parser(
        "init", help="print the human install plan, or provision with --apply",
        description="Default prints the root-helper, sudoers, configuration, "
        "and timer text a human installs; it installs nothing. --apply asks "
        "the installed helper, on its passworded pinned-argument path, to "
        "provision the fresh image named by the root-owned configuration. "
        "It needs a terminal and the typed mount path, and refuses without "
        "that helper.")
    init.add_argument("--print-install", action="store_true",
                      help="print the install plan (the default)")
    init.add_argument("--apply", action="store_true",
                      help="provision through the installed root helper "
                      "(terminal, typed mount path, sudo password)")
    init.add_argument("--image", type=Path, default=Path("/var/lib/agent-scratch/scratch.btrfs"),
                      help="image file outside system trees (default: "
                      "/var/lib/agent-scratch/scratch.btrfs)")
    init.add_argument("--mount", type=Path, default=Path("/mnt/agent-scratch"),
                      help="one direct child of /mnt (default: /mnt/agent-scratch)")
    init.add_argument("--size", default="256GiB",
                      help="image size and admission budget (default: 256GiB)")
    init.add_argument("--state-dir", type=Path,
                      default=Path.home() / ".local/state/agent-scratch",
                      help="lock, audit, and first-seen state (default: ~/.local/state/agent-scratch)")
    init.add_argument("--coordinator", help="fallback agent name for warnings")
    fmt(init)

    create = sub.add_parser("create", help="create a reservation")
    create.add_argument("name", help="lowercase slug, 1-48 characters")
    create.add_argument("--purpose", required=True, help="one line, at most 160 characters")
    create.add_argument("--owner", required=True, help="owning agent name to warn")
    create.add_argument("--lane", required=True, help="lane label, for the cumulative lane cap")
    create.add_argument("--readme", required=True, help="one paragraph, at most 2000 characters")
    create.add_argument("--ttl", default="3d", help="per grant, 4h to 30d (default: 3d)")
    create.add_argument("--quota", default="16GiB",
                        help="qgroup limit, 64MiB to 128GiB (default: 16GiB)")
    fmt(create)

    listing = sub.add_parser("list", help="show every top-level entry, valid or not")
    fmt(listing)

    renew = sub.add_parser("renew", help="set expiry to now plus a TTL")
    renew.add_argument("name", help="reservation name")
    renew.add_argument("--ttl", default="3d", help="per grant, 4h to 30d (default: 3d)")
    renew.add_argument("--reason", help="one line, recorded in metadata and audit")
    fmt(renew)

    release = sub.add_parser("release", help="delete one reservation (dry by default)")
    release.add_argument("name", help="reservation name; no pattern and no bulk form")
    release.add_argument("--yes", action="store_true", help="actually delete")
    release.add_argument("--force", action="store_true",
                         help="human-only problem-entry release; needs --reason, "
                         "--yes, a terminal, the typed name, and the sudo password")
    release.add_argument("--reason", help="reason, required with --force")
    fmt(release)

    reap = sub.add_parser("reap", help="warn, defer, and delete expired (dry by default)")
    reap.add_argument("--apply", action="store_true",
                      help="send due warnings and delete due reservations")
    fmt(reap)
    return p


def _size(text: str) -> int:
    match = re.fullmatch(r"([1-9][0-9]*)(GiB|TiB)", text)
    if match is None:
        raise ScratchError(f"invalid size {text!r}: an integer plus GiB or TiB")
    return int(match.group(1)) * (GIB if match.group(2) == "GiB" else 1024 * GIB)


def install_plan(image: Path, mount: Path, size: int, state_dir: Path,
                 coordinator: str | None, uid: int) -> str:
    """Return the human install text; install nothing."""
    validate_config_paths(image, mount)
    config = {
        "schema": CONFIG_SCHEMA, "image": str(image), "mount": str(mount),
        "fs_uuid": None, "budget_bytes": size, "uid": uid,
        "state_dir": str(state_dir), "coordinator": coordinator,
        "lane_quota_bytes": 128 * GIB, "max_lifetime_seconds": 90 * 86_400,
        "quota_mode": "simple",
    }
    return f"""Human install steps. This tool installs none of them.

1. Install a root-owned copy of the package and helper. A checkout copy must
   never be the sudoers target. The helper refuses code whose file or
   parent chain is not root-owned and free of group/other write:
     install -d -o root -g root -m 0755 /usr/local/lib/agent-scratch
     cp -r py/agent_scratch /usr/local/lib/agent-scratch/
     find /usr/local/lib/agent-scratch -name __pycache__ -type d -exec rm -rf {{}} +
     chown -R root:root /usr/local/lib/agent-scratch
     chmod -R go-w /usr/local/lib/agent-scratch
     install -d -o root -g root -m 0755 /etc/agent-scratch {image.parent}
   {HELPER_PATH} (root:root 0755):
     #!/usr/bin/python3 -I
     import sys
     sys.path.insert(0, "/usr/local/lib/agent-scratch")
     from agent_scratch.helper import run_helper
     raise SystemExit(run_helper())

2. Configuration {CONFIG_PATH} (root:root 0644; every parent root-owned
   too). The mount is one direct child of /mnt and the image is outside
   system trees. Edit uid, coordinator, and caps before installing:
{json.dumps(config, indent=1)}

3. Sudoers, validated with visudo, naming only the installed helper. The
   no-argument entry is NOPASSWD and the helper refuses force and init
   there; the pinned force argument is PASSWD and serves those two only.
   timestamp_timeout=0 means the password is asked every time:
     Defaults!/usr/local/libexec/agent-scratch-helper !requiretty, timestamp_timeout=0
     #{uid} ALL=(root) NOPASSWD: {HELPER_PATH} ""
     #{uid} ALL=(root) PASSWD: {HELPER_PATH} force

4. Provision at a terminal (typed mount path, then the sudo password),
   then inspect a dry run before any timer. First run the gated root
   proof in the user guide on a fresh disposable image:
     agent-scratch init --apply
     agent-scratch list
     agent-scratch reap

5. Timer units a human enables. The image must be mounted at boot by a
   human-owned mount unit or fstab entry first, with
   loop,compress=zstd:3,noatime,nosuid,nodev; nothing here mounts it on
   ordinary calls.
   agent-scratch-reap.service:
     [Unit]
     Description=Reap expired scratch reservations
     [Service]
     Type=oneshot
     ExecStart=/usr/local/bin/agent-scratch reap --apply --format json
   agent-scratch-reap.timer:
     [Unit]
     Description=Hourly scratch reaper
     [Timer]
     OnCalendar=hourly
     Persistent=true
     [Install]
     WantedBy=timers.target
"""


def _emit(value: object, fmt: str) -> None:
    if fmt == "json":
        print(json.dumps(value, indent=1, sort_keys=True))
        return
    rows = value if isinstance(value, list) else [value]
    for row in rows:
        if isinstance(row, dict):
            print(" ".join(f"{k}={v}" for k, v in row.items() if v is not None))
        else:
            print(row)


def _service() -> Service:
    config: Config = load_config()
    return Service(config, HelperBackend(config))


def _human_gate(expected: str, action: str) -> None:
    """Terminal plus typed text, before the passworded helper path."""
    if not (sys.stdin.isatty() and sys.stdout.isatty()):
        raise ScratchError(f"{action} is human-only: it needs a terminal")
    if input(f"Type {expected} to {action}: ") != expected:
        raise ScratchError("typed text did not match; nothing was done")


def main(argv: Sequence[str] | None = None, service: Service | None = None,
         now: int | None = None) -> int:
    """Run the command line."""
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.userguide or args.command == "userguide":
        sys.stdout.write((files("agent_scratch") / "USER_GUIDE.md").read_text(encoding="utf-8"))
        return 0
    if args.command == "quickstart":
        sys.stdout.write((files("agent_scratch") / "QUICKSTART.md").read_text(encoding="utf-8"))
        return 0
    if args.command is None:
        parser.print_help()
        return 0
    moment = int(time.time()) if now is None else now
    try:
        if args.command == "init" and not args.apply:
            print(install_plan(args.image, args.mount, _size(args.size),
                               args.state_dir, args.coordinator, os.getuid()))
            print("Nothing was installed or provisioned.")
            return 0
        svc = service or _service()
        if args.command == "init":
            _human_gate(str(svc.config.mount), "provision it")
            _emit(svc.backend.init_image(), args.format)
        elif args.command == "create":
            _emit(svc.create(args.name, args.purpose, args.owner, args.lane,
                             args.readme, parse_ttl(args.ttl),
                             parse_quota(args.quota), moment), args.format)
        elif args.command == "list":
            _emit(svc.list_rows(moment), args.format)
        elif args.command == "renew":
            _emit(svc.renew(args.name, parse_ttl(args.ttl), args.reason, moment),
                  args.format)
        elif args.command == "release":
            if args.force:
                if not args.yes or not args.reason:
                    raise ScratchError("--force needs --yes and --reason")
                _human_gate(args.name, "force-release it")
                _emit(svc.force_release(args.name, args.reason, moment), args.format)
            else:
                _emit(svc.release(args.name, moment, yes=args.yes), args.format)
        elif args.command == "reap":
            rows, clean = svc.reap(moment, apply=args.apply)
            _emit(rows, args.format)
            return 0 if clean else 1
        return 0
    except ScratchError as exc:
        print(f"agent-scratch: {exc}", file=sys.stderr)
        return 1

