"""Command line for agent-scratch: TTL reservations in a dedicated image."""

from __future__ import annotations

def _build_commit(env: str) -> str:
    import os as _os, re as _re, subprocess as _sp, sys as _sys
    if not any(len(a.split("=")[0])>2 and "--version".startswith(a.split("=")[0]) for a in _sys.argv[1:]): return "unknown"  # incl. argparse abbreviations (--vers)
    value = _os.environ.get(env, "")
    if _re.fullmatch(r"[0-9a-f]{40}", value): return value
    try:
        d = str(__import__("pathlib").Path(__file__).parent)
        if _sp.run(["git","-C",d,"ls-files","--error-unmatch",__import__("pathlib").Path(__file__).name],capture_output=True,timeout=2).returncode: return "unknown"
        out=_sp.run(["git","-C",d,"rev-parse","HEAD"],capture_output=True,text=True,timeout=2)
        return out.stdout.strip() if _re.fullmatch(r"[0-9a-f]{40}", out.stdout.strip()) else "unknown"
    except Exception: return "unknown"

import argparse
import json
import os
import pwd
import re
import sys
import time
from collections.abc import Sequence
from importlib.resources import files
from pathlib import Path

from agent_scratch import __version__
from agent_scratch.backends import HelperBackend
from agent_scratch.core import (
    CLI_PATH,
    CONFIG_PATH,
    CONFIG_SCHEMA,
    GIB,
    HELPER_PATH,
    PROOF_CONFIG_PATH,
    PYTHON_PATH,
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
    p.add_argument("--version", action="version", version=f"%(prog)s {__version__}\ncommit {_build_commit('AGENT_SCRATCH_SOURCE_COMMIT')}",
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
    init.add_argument("--python", type=Path, default=PYTHON_PATH,
                      help="Python 3.10-or-later interpreter pinned in the "
                      "installed helper and CLI shebangs and the root-proof "
                      "command (default: /usr/local/bin/python3; bare "
                      "python3 may be older)")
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
                 coordinator: str | None, uid: int, *,
                 python: Path | None = None, user: str | None = None,
                 home: Path | None = None) -> str:
    """Return the human install text; install nothing."""
    validate_config_paths(image, mount)
    python = PYTHON_PATH if python is None else python
    if user is None or home is None:
        try:
            entry = pwd.getpwuid(uid)
        except KeyError:
            raise ScratchError(
                f"uid {uid} has no password entry; the reap unit needs its "
                "user name and home") from None
        user = entry.pw_name if user is None else user
        home = Path(entry.pw_dir) if home is None else home
    # These values land unquoted in shebangs and unit lines.
    for label, value in (("python", str(python)), ("home", str(home)),
                         ("image", str(image)), ("mount", str(mount))):
        if not re.fullmatch(r"/[A-Za-z0-9_./+@-]+", value):
            raise ScratchError(f"install {label} {value!r} must be a plain "
                               "absolute path with no space or unit specifier")
    if not re.fullmatch(r"[a-z_][a-z0-9_.-]*", user):
        raise ScratchError(f"install user {user!r} is not a plain user name")
    config = {
        "schema": CONFIG_SCHEMA, "image": str(image), "mount": str(mount),
        "fs_uuid": None, "budget_bytes": size, "uid": uid,
        "state_dir": str(state_dir), "coordinator": coordinator,
        "lane_quota_bytes": 128 * GIB, "max_lifetime_seconds": 90 * 86_400,
        "quota_mode": "simple",
    }
    # The disposable proof image beside the production one. Its config
    # path is pinned in the proof; no sudoers line serves it.
    proof_mount = mount.parent / f"{mount.name}-proof"
    proof_image = image.parent.with_name(
        f"{image.parent.name}-proof") / image.name
    validate_config_paths(proof_image, proof_mount)
    proof = {
        **config, "image": str(proof_image), "mount": str(proof_mount),
        "budget_bytes": 4 * GIB, "coordinator": None,
        "state_dir": f"{state_dir}-proof", "lane_quota_bytes": 4 * GIB,
    }
    return f"""Human install steps. This tool installs none of them.

1. Install a root-owned copy of the package, helper, and CLI. A checkout
   copy must never be the sudoers target. The helper refuses code whose
   file or parent chain is not root-owned and free of group/other write.
   The package needs Python 3.10 or later, so every shebang pins
   {python} by full path, never bare python3. Stop unless this exits 0:
     {python} -c 'import sys; raise SystemExit(sys.version_info < (3, 10))'
     install -d -o root -g root -m 0755 /usr/local/lib/agent-scratch \\
       /usr/local/libexec /etc/agent-scratch {image.parent} \\
       /etc/agent-scratch-proof {proof_image.parent}
     cp -rL py/agent_scratch /usr/local/lib/agent-scratch/
     find /usr/local/lib/agent-scratch -name __pycache__ -type d -exec rm -rf {{}} +
     test -z "$(find /usr/local/lib/agent-scratch -type l -print -quit)"
     chown -R root:root /usr/local/lib/agent-scratch
     chmod -R go-w /usr/local/lib/agent-scratch
   cp -rL, not cp -r: the documents are links out of the package, and the
   test stops the install if any link survives in the installed tree.
   {HELPER_PATH} (root:root 0755):
     #!{python} -I
     import sys
     if sys.version_info < (3, 10):
         raise SystemExit("agent-scratch requires Python 3.10 or later")
     sys.path.insert(0, "/usr/local/lib/agent-scratch")
     from agent_scratch.helper import run_helper
     raise SystemExit(run_helper())
   {CLI_PATH} (root:root 0755):
     #!{python} -I
     import sys
     if sys.version_info < (3, 10):
         raise SystemExit("agent-scratch requires Python 3.10 or later")
     sys.path.insert(0, "/usr/local/lib/agent-scratch")
     from agent_scratch.cli import main
     raise SystemExit(main())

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

4. Disposable proof configuration {PROOF_CONFIG_PATH} (root:root 0644),
   then the gated root proof, before production is provisioned:
{json.dumps(proof, indent=1)}
   Run it by hand as root at a terminal. No sudoers line serves the proof
   config: the human's own root shell is the authority, and --run refuses
   any config but the pinned proof path above, or one naming the
   production image or mount. No -I here, or PYTHONPATH is ignored:
     sudo env PYTHONPATH=/usr/local/lib/agent-scratch {python} \\
       -m agent_scratch.root_proof --run --disposable \\
       --config {PROOF_CONFIG_PATH}
   With fs_uuid null it provisions the fresh 4GiB image through the same
   helper init as production (typed mount path first), writes the UUID
   into the proof config, then runs every case and leaves the mount
   empty. On any failure stop, keep the output, image, and configs, and
   do not provision production or enable a timer. It does not prove the
   sudoers lines, a password prompt, or a boot mount.

5. Provision production at a terminal (typed mount path, then the sudo
   password), then inspect a dry run before any timer:
     {CLI_PATH} init --apply
     {CLI_PATH} list
     {CLI_PATH} reap

6. Units a human installs in /etc/systemd/system (root:root 0644) and
   enables. Nothing here mounts the image on ordinary calls: the
   pinned mount service does at boot, and the reaper requires it, so a
   Persistent timer catch-up cannot race the mount. The guarded
   ExecStart succeeds as active when the init mount is already active;
   ExecStop unmounts. User= is load-bearing: without it the system
   unit runs as root, sudo sets SUDO_UID=0, and the helper refuses
   every reap. HOME and a PATH naming the served user's own bin
   directories let the reaper find agentctl for warnings:
   agent-scratch-mount.service:
     [Unit]
     Description=Agent scratch mount
     After=local-fs.target
     [Service]
     Type=oneshot
     RemainAfterExit=yes
     ExecStart=/bin/sh -c '/usr/bin/mountpoint -q {mount} || /usr/bin/mount -o loop,compress=zstd:3,noatime,nosuid,nodev {image} {mount}'
     ExecStop=/usr/bin/umount {mount}
     [Install]
     WantedBy=multi-user.target
   agent-scratch-reap.service:
     [Unit]
     Description=Reap expired scratch reservations
     After=agent-scratch-mount.service
     Requires=agent-scratch-mount.service
     [Service]
     Type=oneshot
     User={user}
     Environment=HOME={home}
     Environment=PATH={home}/.local/bin:{home}/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
     ExecStart={CLI_PATH} reap --apply --format json
   agent-scratch-reap.timer:
     [Unit]
     Description=Hourly scratch reaper
     [Timer]
     OnCalendar=hourly
     Persistent=true
     [Install]
     WantedBy=timers.target
   Then, in order: systemctl daemon-reload; systemd-analyze verify
   agent-scratch-mount.service agent-scratch-reap.service
   agent-scratch-reap.timer; systemctl enable --now
   agent-scratch-mount.service (a no-op while the init mount is
   active); one applied systemctl start agent-scratch-reap.service,
   inspected; only then systemctl enable --now
   agent-scratch-reap.timer.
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
                               args.state_dir, args.coordinator, os.getuid(),
                               python=args.python))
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

