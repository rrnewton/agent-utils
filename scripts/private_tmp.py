"""One private temp root per run, outside the host temp dir (`#2383 private-run-tmpdir`).

Validation steps inherit the caller's `TMPDIR`, which is usually unset, so before this every
test and gate-script temp site wrote to the host's `/tmp`. A step that dagrun stops at its
timeout is killed with `cgroup.kill` (SIGKILL), so in-test cleanup cannot be relied on, and
leftovers piled up there (#2382).

`activate()` gives a run one private directory and points `TMPDIR`, `TMP` and `TEMP` at it
(Python reads TMPDIR, TEMP, TMP; Node TMPDIR, TMP, TEMP; Rust's `std::env::temp_dir` TMPDIR),
for this process and every child. The root is removed when the run ends, passed or failed;
validate and gate.py turn SIGTERM into an ordinary exit, so that path removes it too. A root
that a SIGKILL left behind is removed by a later run once it is this user's, untouched for
`STALE_SECONDS`, and its PID is gone (the #941 rules).

Where the root lives:

- Under `$AGENT_UTILS_TMP_BASE`, default `~/.aut`. It is on disk, not tmpfs (tmpfs pages count
  against step memory caps, #447), outside any Git working tree, and not in a synced path.
- SHORT: a Unix socket path is limited to 108 bytes and tests bind sockets under `TMPDIR`. The
  agentctl headless control socket alone is `TMPDIR` plus about 63 bytes, so a root longer than
  about 44 characters breaks those tests (#447, #869). A root is named by its run's PID alone
  (`~/.aut/1234567`, 25 characters here), with one letter added when a dead run's root still
  holds that name, and a root longer than `LONG_ROOT_WARNING` characters is reported.

A root an outer run already made (gate.py around validate, `with-private-tmp` around anything)
is passed down in `AGENT_UTILS_RUN_TMP` and reused, never nested; only the run that made it
removes it. `AGENT_UTILS_PRIVATE_TMP=0` turns the whole mechanism off for one run.

Removal never goes through a mount point: when `/proc/self/mountinfo` lists any mount at or
under the root, the root is kept and the mounts are reported (a test that leaked a bind mount
must not have its source deleted through it). A table that can't be read or judged keeps
every root for the same reason, because "no mounts" is the one answer it never proved.

The two bases may not overlap, on any path: the command line, the library sweeps gate and
validate call directly, and root creation all make the same comparison, because a directory
judged by both sets of rules is how a locked host-temp root dies by the 24-hour rule. A base
also has to stand where other users can neither write in it nor rename it out from under its
check, which the defaults (`~/.aut`, and `/tmp` with its sticky bit) already are.

The one scoped exception (interim, until #2415 wrkslots-tests-temp-independent): the wrkslots
test steps listed in `HOST_TEMP_STEPS` run under `with-private-tmp --host-temp`, which gives
them a fresh root at `/tmp/aut-<uid>/<n>` instead. Their tests model wrkslots' ownerless
validation exclusion, which needs a root-owned sticky parent on the same filesystem as the
fenced path, and the fixtures name `/tmp` itself as that parent. They also walk Git and config
markers up from their temp root inside a user namespace (the standalone wrkslots scenario's
config discovery included, #2811), where an automounted home parent refuses the lookup. Neither
holds for a root under the home directory on every host. Such a root:

- has an owner record `<n>.owner` beside it (pid, process start time, PID namespace), written
  and locked before the root exists and held locked for the run. `sweep_host_temp` removes a
  root only when that lock is free and the recorded process is gone, never by name alone, and
  logs the bytes it removed. It runs at every host-temp activation, at gate start, and from the
  daily tick (`python3 scripts/private_tmp.py sweep`, which still applies in that bare
  form; `--dry-run` shows the scope first and `--json` names the report, and a sweep
  that couldn't prove or remove something exits 1);
- is bounded: the wrapper measures it every `HOST_TEMP_POLL_SECONDS` and stops the command
  with a named refusal (exit `OVER_LIMIT_EXIT`) once it passes `HOST_TEMP_LIMIT_BYTES`, so a
  step can never fill the host temp dir;
- is allowed only for those steps: a validation-graph contract test fails the gate when any
  other step asks for it.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import fcntl
import json
import os
import re
import shutil
import stat
import string
import sys
import tempfile
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from pathlib import Path
from typing import NoReturn, TextIO

BASE_ENV = "AGENT_UTILS_TMP_BASE"
HOST_BASE_ENV = "AGENT_UTILS_HOST_TMP_BASE"
MARKER_ENV = "AGENT_UTILS_RUN_TMP"
SWITCH_ENV = "AGENT_UTILS_PRIVATE_TMP"
TEMP_VARIABLES = ("TMPDIR", "TMP", "TEMP")
STALE_SECONDS = 24 * 3600
LONG_ROOT_WARNING = 30
"""Characters; above this, socket-binding tests (agentctl headless needs <= about 44) lose their margin."""
MOUNTINFO = Path("/proc/self/mountinfo")
#: A root is named for a real pid, so 0 and leading zeros name no root a run made. ASCII
#: digits only: `\d` also matches other scripts' decimal digits, which the writer never spells.
_ROOT_NAME = re.compile(r"^([1-9][0-9]*)[a-z]?$")
#: What the writer records for a namespace: the `/proc/self/ns/pid` link, exactly.
_PID_NAMESPACE = re.compile(r"^pid:\[[0-9]+\]$")
#: A judged directory, by device, inode and change time. The change time keeps an inode
#: that was freed and reused from passing as the same directory; it stops being checkable
#: once the removal itself starts changing the tree, so later checks use the first two.
_Identity = tuple[int, int, int]

#: The scoped exception's parent (see the module docstring). Literally `/tmp`, not
#: `tempfile.gettempdir()`: the wrkslots fixtures name `/tmp` as their trusted sticky parent, so
#: the roots must sit on its filesystem whatever TMPDIR says.
HOST_TEMP = Path("/tmp")
#: The only steps that may run under `with-private-tmp --host-temp` (fnmatch patterns over step
#: tags). `python.wrkslots.host-*` is admitted ahead of #2065's host-visible wrkslots shards.
#: Interim: #2415 makes these tests independent of the temp location and removes this list.
HOST_TEMP_STEPS = (
    "python-lifecycle.*",
    "python.wrkslots.shard-*",
    "python.wrkslots.host-*",
    "rust.wrkslots.test",
    "repository.check.wrkslots-debug-test",
    "packages.standalone.wrkslots",
)
HOST_TEMP_LIMIT_BYTES = 5_000_000_000
"""Disk bytes a host-temp root may hold before its command is stopped (#2383, liaison 1081)."""
HOST_TEMP_POLL_SECONDS = 10.0
STOP_GRACE_SECONDS = 30.0
"""After the size refusal's SIGTERM, how long the command gets before SIGKILL."""
OVER_LIMIT_EXIT = 73
"""The wrapper's exit status when it refuses: no usable host-temp root, or a root over its bound."""
OWNER_SUFFIX = ".owner"
_MAX_RECORD_BYTES = 4096
_MAX_REFUSAL = 500


class HostTempUnavailable(OSError):
    """No host-temp root could be made (`activate(host_temp=True)`); the wrkslots steps that
    need one cannot run anywhere else, so their wrapper refuses."""


class MountUnderRoot(RuntimeError):
    """A root still has a mount at or under it, so it was kept."""

    def __init__(self, root: Path, mounts: list[Path]) -> None:
        self.root = root
        self.mounts = mounts
        shown = ", ".join(str(mount) for mount in mounts)
        super().__init__(f"kept {root}: mount(s) under it: {shown}")


class MountInfoUnavailable(OSError):
    """The mount table couldn't be read or judged, so removal proved nothing."""


class _RootChanged(OSError):
    """The path no longer names the directory that was judged, so it stays."""


@dataclasses.dataclass
class _Entry:
    """One root (or an owner record with no root) and what the sweep did with it.

    `problem` is the exit-1 half of the contract: a root the sweep
    couldn't prove, read or remove. A live or fresh root is kept
    without being a problem, because keeping it is the sweep working.
    """

    path: Path
    outcome: str  # swept, would_sweep, kept or failed
    reason: str
    size: int | None = None
    pid: int | None = None
    problem: bool = False
    record_only: bool = False


@dataclasses.dataclass
class _BaseReport:
    kind: str  # host-temp or private
    base: Path
    entries: list[_Entry] = dataclasses.field(default_factory=list)
    absent: bool = False
    problem: str | None = None

    @property
    def swept(self) -> list[_Entry]:
        return [entry for entry in self.entries if entry.outcome == "swept"]

    @property
    def problems(self) -> int:
        return (1 if self.problem else 0) + sum(entry.problem for entry in self.entries)


def enabled(environ: Mapping[str, str] = os.environ) -> bool:
    """False only when `AGENT_UTILS_PRIVATE_TMP=0` opts this run out."""
    return environ.get(SWITCH_ENV, "1").strip() != "0"


def _configured_base(configured: str) -> Path:
    """A configured base with its `~` expanded, or OSError when the user it names has no
    home -- an OSError, because that's what every caller already treats as no root."""
    try:
        return Path(configured).expanduser()
    except RuntimeError as error:
        raise OSError(f"the configured base {configured!r}: {error}") from error


def base_dir(environ: Mapping[str, str] = os.environ) -> Path:
    """Where roots are made: `$AGENT_UTILS_TMP_BASE` (a `~` expands), else `~/.aut`."""
    configured = environ.get(BASE_ENV, "").strip()
    return _configured_base(configured) if configured else Path.home() / ".aut"


def inherited_root(environ: Mapping[str, str] = os.environ) -> Path | None:
    """The root an outer run passed down, if it is still a real directory of this user's."""
    value = environ.get(MARKER_ENV, "").strip()
    if not value:
        return None
    path = Path(value)
    try:
        info = path.lstat()
    except OSError:
        return None
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        return None
    return path


#: #2494: the directory, inside a run's private root, holding `python3` -> the running interpreter.
DIRECT_PYTHON_DIR = "direct-python"


def direct_python_environment(
    environ: Mapping[str, str], interpreter: str | None = None
) -> dict[str, str]:
    """`environ` with `python3` resolving to this interpreter itself for every child (#2494).

    On some hosts `python3` is a launcher: it runs the interpreter as its child and stays that
    child's parent for the whole run, forwarding signals to it. Such a parent was seen to hang
    after its child exited (its own signal forwarding is not async-signal-safe), at zero CPU and
    with SIGTERM blocked, which holds a validation step until the step's wall timeout. With this
    run's link first on PATH, a child that starts `python3 ...`, or a `#!/usr/bin/env python3`
    script, starts the interpreter directly: no such parent lives through a step.

    The interpreter is resolved once, generically: the real path of `interpreter`, else of this
    process's own `sys.executable`. The link lives in the run's private root (`MARKER_ENV`), so it
    goes when the root does. Every other variable in `environ` is kept as it is.

    A copy of `environ`, unchanged, when no private root is active, when `python3` on PATH already
    resolves to this interpreter (there python3 is the interpreter itself), or when the link
    cannot be made. An outer run's link is found as `python3` and reused, never stacked.
    """
    env = dict(environ)
    root = inherited_root(env)
    if root is None:
        return env
    real = os.path.realpath(interpreter if interpreter is not None else sys.executable)
    if not real or not os.access(real, os.X_OK):
        return env
    found = shutil.which("python3", path=env.get("PATH", os.defpath))
    if found is not None and os.path.realpath(found) == real:
        return env
    directory = root / DIRECT_PYTHON_DIR
    link = directory / "python3"
    try:
        directory.mkdir(mode=0o700, exist_ok=True)
        if not (link.is_symlink() and os.readlink(link) == real):
            staged = directory / f".python3.{os.getpid()}"
            with contextlib.suppress(FileNotFoundError):
                staged.unlink()
            os.symlink(real, staged)
            os.replace(staged, link)
    except OSError:
        return env
    env["PATH"] = os.pathsep.join([str(directory), env.get("PATH", os.defpath)])
    return env


def _unescape_mountinfo(field: str) -> str:
    """Undo mountinfo's octal escapes (`\\040` for a space and so on).

    The escapes are bytes, not characters: a mount point whose name
    isn't UTF-8 has to come back as the path the kernel named, or
    the guard compares it against a path nobody has.
    """
    raw = re.sub(rb"\\([0-7]{3})",
                 lambda match: bytes([int(match.group(1), 8) & 0xFF]),
                 field.encode("utf-8", "surrogateescape"))
    return raw.decode("utf-8", "surrogateescape")


def _mount_points(mountinfo: Path) -> list[str]:
    """Every mount point the table names, or MountInfoUnavailable.

    A table that can't be read, an empty table, and a line that can't
    be judged all refuse: answering "no mounts" for any of them is
    how a sweep deletes through a bind mount it never saw. A line is
    judged by the kernel's own shape -- numeric ids, a major:minor
    device, an absolute root and mount point, then the ` - `
    separator with the filesystem type, source and options after it.
    The optional fields before the separator are the kernel's to grow,
    so their number isn't fixed here. Fields split on the one space
    the kernel writes, never on whitespace in general, because a
    mount point may carry whitespace the kernel didn't escape.
    """
    try:
        text = mountinfo.read_bytes().decode("utf-8", "surrogateescape")
    except OSError as error:
        raise MountInfoUnavailable(
            f"cannot read the mount table {mountinfo}: {error}") from error

    def refuse(line: str) -> NoReturn:
        raise MountInfoUnavailable(
            f"cannot judge a line of the mount table {mountinfo}: {line[:120]!r}")

    # On the newline alone: splitlines also breaks at a carriage
    # return or a line separator, and the kernel doesn't escape
    # either in a mount point, so it would cut one mount in half.
    lines = text.split("\n")
    if lines and not lines[-1]:
        lines.pop()
    if not lines:
        raise MountInfoUnavailable(
            f"the mount table {mountinfo} is empty, so it proves no mount absent")
    points: list[str] = []
    for line in lines:
        fields = line.split(" ")
        if len(fields) < 10 or not all(fields):
            refuse(line)
        separator = fields.index("-") if "-" in fields else -1
        if (not fields[0].isascii() or not fields[0].isdigit()
                or not fields[1].isascii() or not fields[1].isdigit()
                or re.fullmatch(r"[0-9]+:[0-9]+", fields[2]) is None
                or not fields[3].startswith("/") or not fields[4].startswith("/")
                or separator < 6 or len(fields) - separator < 4):
            refuse(line)
        points.append(_unescape_mountinfo(fields[4]))
    return points


def mounts_under(root: Path, mountinfo: Path = MOUNTINFO) -> list[Path]:
    """Every mount point at or under `root` (by the given path and by its resolved path).

    Raises MountInfoUnavailable when the table can't be judged.
    """
    points = _mount_points(mountinfo)
    prefixes = {str(root).rstrip("/")}
    with contextlib.suppress(OSError):
        prefixes.add(str(root.resolve()).rstrip("/"))
    return [Path(point) for point in points
            if any(point == prefix or point.startswith(prefix + "/") for prefix in prefixes)]


def _restore_owner_access(path: Path) -> None:
    """Make a test-written tree removable without following its symlinks."""
    if path.is_symlink() or not path.exists():
        return
    path.chmod(path.stat().st_mode | stat.S_IRWXU)
    if path.is_dir():
        for child in path.iterdir():
            _restore_owner_access(child)


def _identity(info: os.stat_result) -> _Identity:
    return (info.st_dev, info.st_ino, info.st_ctime_ns)


def _same_root(path: Path, identity: _Identity, *, exact: bool = True) -> bool:
    """Whether `path` is still the directory that was judged.

    Exact means device, inode and change time, which holds until the
    removal itself starts changing the tree -- deleting entries and
    restoring access both move the change time of our own root, so
    the checks after that point use the device and inode alone.
    """
    try:
        info = path.lstat()
    except OSError:
        return False
    if not stat.S_ISDIR(info.st_mode):
        return False
    return _identity(info) == identity if exact else _identity(info)[:2] == identity[:2]


def remove_root(root: Path, mountinfo: Path = MOUNTINFO, *,
                identity: _Identity | None = None) -> None:
    """Remove a root, including parts a test made read-only; refuse (MountUnderRoot) when any
    mount is at or under it, without removing anything. A table that can't be judged
    raises MountInfoUnavailable, anything that isn't a real directory is refused
    rather than handed to rmtree, and so is a path that stops naming the directory
    that was judged -- by device, inode and change time after the mount table, and by
    device and inode before the access-restoring retry, since our own removal moves
    the change time. Path-based removal can't close the last instant before `rmtree`
    opens the path; this shrinks the window to that instant. `identity` carries a
    caller's earlier judgment of the same directory in, so the proof doesn't restart
    here."""
    try:
        info = root.lstat()
    except FileNotFoundError:
        if identity is not None:
            raise _RootChanged(f"{root} changed while it was being judged") from None
        return
    if not stat.S_ISDIR(info.st_mode):
        if identity is not None:
            raise _RootChanged(f"{root} changed while it was being judged")
        raise OSError(f"{root} is not a real directory; refusing to remove it")
    judged = _identity(info) if identity is None else identity
    if _identity(info) != judged:
        raise _RootChanged(f"{root} changed while it was being judged")
    mounts = mounts_under(root, mountinfo)
    if mounts:
        raise MountUnderRoot(root, mounts)
    if not _same_root(root, judged):
        raise _RootChanged(f"{root} changed while it was being judged")
    try:
        shutil.rmtree(root)
    except OSError:
        if not _same_root(root, judged, exact=False):
            raise _RootChanged(f"{root} changed while it was being judged") from None
        _restore_owner_access(root)
        if not _same_root(root, judged, exact=False):
            raise _RootChanged(f"{root} changed while it was being judged") from None
        shutil.rmtree(root)


def _bases_problem(host_base: Path, home_base: Path) -> str | None:
    """Why these two bases may not both be used, or None.

    One comparison, shared by the command line, the library sweeps
    gate and validate call directly, and root creation: judged both
    ways, a locked host-temp root named for a pid this namespace
    can't see dies by the 24-hour rule, and that was true of the
    production callers for as long as the refusal lived in the
    command line alone. A base that can't be named -- an unknown
    user in a `~`, a link loop -- is a problem too, never a pass.
    """
    try:
        resolved = [base.resolve() for base in (host_base, home_base)]
    except (OSError, RuntimeError) as error:
        return f"cannot name the sweep bases: {error}"
    if resolved[0] == resolved[1] or resolved[0] in resolved[1].parents \
            or resolved[1] in resolved[0].parents:
        return f"the host-temp base {host_base} and the private base {home_base} overlap"
    return None


def _configured_bases_problem(kind: str, base: Path) -> str | None:
    """`_bases_problem` for one base against the other base as configured."""
    try:
        if kind == "host-temp":
            return _bases_problem(base, base_dir())
        return _bases_problem(host_temp_base(), base)
    except (OSError, RuntimeError) as error:
        return f"cannot name the sweep bases: {error}"


def _boundary_problem(base: Path) -> str | None:
    """Why the directories above `base` don't hold it in place, or None.

    The base's own mode isn't the whole boundary: a custom base under
    a directory other users can write in can be renamed out from
    under its check, and so can one under a directory another user
    owns, sticky bit or not, because a directory's owner may always
    remove what's in it. Every existing ancestor of the resolved
    base therefore has to be this user's or root's, and writable by
    other users only with the sticky bit set -- which is what the
    defaults already are (`~/.aut`, and `/tmp` with its sticky bit).
    Ancestors that don't stand yet are this run's to create, and the
    check runs again once they do. Access lists aren't judged, here
    or for the base itself; the mode is the boundary this module can
    see.
    """
    try:
        resolved = base.resolve()
    except (OSError, RuntimeError) as error:
        return f"cannot name the base {base}: {error}"
    for ancestor in resolved.parents:
        try:
            info = ancestor.stat()
        except FileNotFoundError:
            continue
        except OSError as error:
            return f"cannot judge {ancestor}, above {base}: {error}"
        if not stat.S_ISDIR(info.st_mode):
            return f"{ancestor}, above {base}, is not a directory"
        if info.st_uid not in (0, os.getuid()):
            return (f"{ancestor}, above {base}, belongs to uid {info.st_uid}, "
                    "who can rename the base out from under its check")
        if stat.S_IMODE(info.st_mode) & 0o022 and not info.st_mode & stat.S_ISVTX:
            return (f"{ancestor}, above {base}, is writable by other users without "
                    "the sticky bit, so the base can be renamed out from under its check")
    return None


def _list_base(report: _BaseReport) -> list[Path] | None:
    """The base's entries, or None with the report saying why not.

    An absent base is an ordinary empty answer. Anything else the
    sweep can't trust -- a base overlapping the other configured
    base, a symlink or a file where the base should be, another
    user's directory, a directory other users can write in or can
    rename the base out of, a base that can't be listed -- is a
    problem, never a clean host: the private base used to take a
    symlink's word for where deleting was allowed, and an unreadable
    base swept nothing at exit 0. The overlap check lives here, so
    the library sweeps gate and validate call get it too; the
    command line makes the same comparison first only to give it
    exit 2 before touching anything.
    """
    base = report.base
    if (overlap := _configured_bases_problem(report.kind, base)) is not None:
        report.problem = f"{overlap}; not sweeping it"
        return None
    try:
        info = base.lstat()
    except FileNotFoundError:
        report.absent = True
        return None
    except OSError as error:
        report.problem = f"cannot read the {report.kind} base {base}: {error}; not sweeping it"
        return None
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        report.problem = f"{base} is not this user's directory; not sweeping it"
        return None
    if stat.S_IMODE(info.st_mode) & 0o022:
        report.problem = f"{base} is writable by other users; not sweeping it"
        return None
    if (boundary := _boundary_problem(base)) is not None:
        report.problem = f"{boundary}; not sweeping it"
        return None
    try:
        return sorted(base.iterdir())
    except OSError as error:
        report.problem = f"cannot list the {report.kind} base {base}: {error}; not sweeping it"
        return None


def _root_problem(info: os.stat_result) -> str | None:
    """Why an entry shaped like a root isn't one this sweep may remove."""
    if not stat.S_ISDIR(info.st_mode):
        return "not a real directory (a symlink or a file)"
    if info.st_uid != os.getuid():
        return f"belongs to uid {info.st_uid}, not {os.getuid()}"
    # A test may chmod its own root, so its mode isn't judged: the
    # base other users can't write in or rename, and the record they
    # can't forge, are the integrity boundaries here.
    return None


def _sweep_stale(base: Path, *, now: float | None = None, mountinfo: Path = MOUNTINFO,
                 dry_run: bool = False) -> _BaseReport:
    report = _BaseReport(kind="private", base=base)
    entries = _list_base(report)
    if entries is None:
        return report
    moment = time.time() if now is None else now
    for path in entries:
        match = _ROOT_NAME.match(path.name)
        if match is None:
            continue
        pid = int(match.group(1))
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue  # another sweep took it between the listing and here
        except OSError as error:
            report.entries.append(_Entry(path, "kept", f"cannot read it: {error}",
                                         pid=pid, problem=True))
            continue
        if (why := _root_problem(info)) is not None:
            report.entries.append(_Entry(path, "kept", why, pid=pid, problem=True))
        elif moment - info.st_mtime < STALE_SECONDS:
            report.entries.append(_Entry(path, "kept", "touched within 24 hours", pid=pid))
        elif Path("/proc", str(pid)).exists():
            report.entries.append(_Entry(path, "kept", f"pid {pid} still runs", pid=pid))
        else:
            report.entries.append(_remove_judged(
                path, _identity(info), mountinfo, dry_run=dry_run, pid=pid,
                reason="untouched for 24 hours and its pid is gone",
                still_gone=lambda: not Path("/proc", str(pid)).exists()))
    return report


def _remove_judged(path: Path, identity: _Identity, mountinfo: Path, *,
                   dry_run: bool, pid: int, reason: str,
                   still_gone: Callable[[], bool] | None = None) -> _Entry:
    """Measure a judged root and, unless this is a dry run, remove that same directory.

    The mount table is judged even for a dry run, so the plan doesn't
    promise a removal the apply would refuse. Between judging and
    removing, measuring a large tree takes real time, so the
    directory has to still be the one that was judged -- and its pid
    still gone, for a private root -- or it stays. The identity goes
    into `remove_root` as well, because the proof doesn't end here:
    the removal reads the mount table again, and a root swapped
    during that second read is a replacement, not the root judged.
    """
    try:
        mounts = mounts_under(path, mountinfo)
    except MountInfoUnavailable as error:
        return _Entry(path, "kept", str(error), pid=pid, problem=True)
    if mounts:
        return _Entry(path, "kept", str(MountUnderRoot(path, mounts)), pid=pid, problem=True)
    size = tree_bytes(path)
    if not _same_root(path, identity):
        return _Entry(path, "kept", "changed while it was being judged", pid=pid, problem=True)
    if still_gone is not None and not still_gone():
        return _Entry(path, "kept", f"pid {pid} runs again", pid=pid)
    if dry_run:
        return _Entry(path, "would_sweep", reason, size=size, pid=pid)
    try:
        remove_root(path, mountinfo, identity=identity)
    except _RootChanged:
        return _Entry(path, "kept", "changed while it was being judged", pid=pid, problem=True)
    except (MountUnderRoot, OSError) as error:
        return _Entry(path, "failed", str(error), size=size, pid=pid, problem=True)
    if path.exists() or path.is_symlink():
        return _Entry(path, "failed", "removal reported success and the root is still there",
                      size=size, pid=pid, problem=True)
    return _Entry(path, "swept", reason, size=size, pid=pid)


def sweep_stale(base: Path, *, now: float | None = None, mountinfo: Path = MOUNTINFO) -> list[Path]:
    """Remove roots under `base` that killed runs left behind; returns what was removed.

    A root is stale once it is this user's, has stood untouched for `STALE_SECONDS`, and the
    process its name records is gone. A live run's root is never touched, whatever its age,
    and a root with a mount under it is kept and reported. A base that can't be trusted or
    read is reported and left alone -- a base overlapping the configured host-temp base
    included, on this library path as much as on the command line -- and so is every root
    when the mount table can't be judged.
    """
    report = _sweep_stale(base, now=now, mountinfo=mountinfo)
    _log_stale(report)
    return [entry.path for entry in report.swept]


def _log_stale(report: _BaseReport) -> None:
    # Through _stderr, never a bare print: stderr is best-effort, and
    # a closed pipe there mustn't eat the report or move the exit
    # after the deleting is already done.
    if report.problem:
        _stderr(f"private tmp: {report.problem}\n")
    for entry in report.entries:
        if entry.problem:
            _stderr(f"private tmp: could not remove stale root {entry.path}: {entry.reason}\n")

def make_root(base: Path) -> Path:
    """A fresh root `<base>/<pid>` (or `<pid><letter>` when a dead run's root holds that name),
    mode 0700; the base is made 0700 when missing. A base that already stands has to
    be the directory the sweep would trust, or runs would keep making roots in a
    place nothing will ever clean -- overlapping the configured host-temp base and
    standing under a directory other users can rename it out of included, judged
    before anything is created and again once the base stands."""
    for problem in (_configured_bases_problem("private", base), _boundary_problem(base)):
        if problem is not None:
            raise OSError(f"{problem}; refusing to use it")
    # Each missing directory is made 0700 itself: mkdir(parents=True)
    # gives the mode to the last one alone, so a umask of 0 would
    # leave the run's own parents writable by other users.
    missing: list[Path] = []
    cursor = base
    while not cursor.exists() and not cursor.is_symlink() and cursor.parent != cursor:
        missing.append(cursor)
        cursor = cursor.parent
    for directory in reversed(missing):
        with contextlib.suppress(FileExistsError):
            directory.mkdir(mode=0o700)
    info = base.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid():
        raise OSError(f"{base} is not this user's directory; refusing to use it")
    if stat.S_IMODE(info.st_mode) & 0o022:
        raise OSError(f"{base} is writable by other users; refusing to use it")
    if (boundary := _boundary_problem(base)) is not None:
        raise OSError(f"{boundary}; refusing to use it")
    pid = os.getpid()
    for suffix in ("", *string.ascii_lowercase):
        root = base / f"{pid}{suffix}"
        try:
            root.mkdir(mode=0o700)
        except FileExistsError:
            continue
        if len(str(root)) > LONG_ROOT_WARNING:
            _stderr(
                f"private tmp: warning: root {root} is {len(str(root))} characters; tests that "
                f"bind Unix sockets under TMPDIR need it short (agentctl headless: <= about 44). "
                f"Set {BASE_ENV} to a shorter directory on disk.\n")
        return root
    raise FileExistsError(f"private tmp: no free root name under {base}")


def tree_bytes(root: Path) -> int:
    """Disk bytes allocated under `root` (sparse files count what they use), without following
    symlinks or descending into another filesystem; 0 when it is gone."""
    try:
        top = root.lstat()
    except OSError:
        return 0
    total = top.st_blocks * 512
    pending = [root] if stat.S_ISDIR(top.st_mode) else []
    while pending:
        try:
            entries = list(os.scandir(pending.pop()))
        except OSError:
            continue
        for entry in entries:
            try:
                info = entry.stat(follow_symlinks=False)
            except OSError:
                continue
            total += info.st_blocks * 512
            if stat.S_ISDIR(info.st_mode) and info.st_dev == top.st_dev:
                pending.append(Path(entry.path))
    return total


def host_temp_base(environ: Mapping[str, str] = os.environ) -> Path:
    """This user's base for host-temp roots: `/tmp/aut-<uid>`, or `$AGENT_UTILS_HOST_TMP_BASE`
    (for tests, which must not touch the real one; no validation step may set it). A `~`
    in the configured base expands, as it does for the private base."""
    configured = environ.get(HOST_BASE_ENV, "").strip()
    return _configured_base(configured) if configured else HOST_TEMP / f"aut-{os.getuid()}"


def _private_base(base: Path) -> None:
    """Make the host-temp `base` (mode 0700) or accept it only as a real directory of this
    user's; raise OSError for anything else, a base overlapping the configured private
    base and one standing under a directory other users can rename it out of included,
    judged before anything is created or chmodded and again once it stands. In a shared
    sticky directory nobody else can rename or remove a directory of ours once it is
    checked, so the check holds for the run."""
    for problem in (_configured_bases_problem("host-temp", base), _boundary_problem(base)):
        if problem is not None:
            raise OSError(f"{problem}; refusing to use it")
    with contextlib.suppress(FileExistsError):
        base.mkdir(mode=0o700)
    info = base.lstat()
    if not stat.S_ISDIR(info.st_mode):
        raise OSError(f"{base} is not a real directory (a symlink or a file); refusing to use it")
    if info.st_uid != os.getuid():
        raise OSError(f"{base} belongs to uid {info.st_uid}, not {os.getuid()}; refusing to use it")
    if stat.S_IMODE(info.st_mode) != 0o700:
        os.chmod(base, 0o700)
    if (boundary := _boundary_problem(base)) is not None:
        raise OSError(f"{boundary}; refusing to use it")


def process_start(pid: int) -> int | None:
    """A process's start time in clock ticks since boot (/proc/<pid>/stat field 22), or None
    when no such process is visible."""
    try:
        text = Path(f"/proc/{pid}/stat").read_text(errors="replace")
    except OSError:
        return None
    try:
        return int(text[text.rindex(")") + 2:].split()[19])
    except (ValueError, IndexError):
        return None


def _pid_namespace() -> str:
    try:
        return os.readlink("/proc/self/ns/pid")
    except OSError:
        return ""


def make_host_temp_root(base: Path) -> tuple[Path, int]:
    """A fresh root `<base>/<n>` (mode 0700) and the descriptor that holds its owner record
    locked. The record is created, locked and written BEFORE the root exists, so a sweep never
    sees a root of a live run without a held record. Stale roots are swept first."""
    _private_base(base)
    sweep_host_temp(base)
    pid = os.getpid()
    owner = {"pid": pid, "start": process_start(pid), "pid_namespace": _pid_namespace()}
    for suffix in ("", *string.ascii_lowercase):
        name = f"{pid}{suffix}"
        record = base / f"{name}{OWNER_SUFFIX}"
        try:
            descriptor = os.open(
                record, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600
            )
        except FileExistsError:
            continue
        fcntl.flock(descriptor, fcntl.LOCK_EX)
        os.write(descriptor, json.dumps(owner).encode())
        root = base / name
        try:
            root.mkdir(mode=0o700)
        except FileExistsError:
            # A root with no record holds the name: leave it (the sweep reports it).
            os.unlink(record)
            os.close(descriptor)
            continue
        except OSError:
            os.unlink(record)
            os.close(descriptor)
            raise
        return root, descriptor
    raise FileExistsError(f"private tmp: no free root name under {base}")


def release_host_temp_root(root: Path, descriptor: int, *, keep: bool = False) -> None:
    """End a host-temp run: remove its root (unless `keep`, or a mount is under it: both are
    reported), then its owner record, then drop the lock. A kept root stays until a later sweep."""
    removed = False
    if keep:
        _stderr(f"private tmp: kept {root} after a failed run (removed by the next sweep)\n")
    else:
        try:
            remove_root(root)
            removed = True
        except (MountUnderRoot, OSError) as error:
            _stderr(f"private tmp: {error}\n")
    if removed:
        with contextlib.suppress(OSError):
            root.with_name(root.name + OWNER_SUFFIX).unlink()
    os.close(descriptor)


def _parse_owner(descriptor: int, named_pid: int) -> tuple[int, int | None, str]:
    """The (pid, start, pid namespace) an owner record proves, or ValueError.

    Judged strictly, because this record is the whole proof that a
    directory may go, and held to the one shape the writer writes:
    the root is `<pid>[a-z]`, and the record carries that pid, its
    start (possibly null) and the pid namespace. The old reader
    coerced whatever it found -- a boolean pid became pid 1, a
    string pid and start were accepted, a negative pid was "gone",
    a duplicated `pid` key let the last value override the live
    process the record was written for -- and even a strict reader
    that never tied the record to its root let a record naming some
    dead pid prove a live root over.
    """
    info = os.fstat(descriptor)
    if not stat.S_ISREG(info.st_mode):
        raise ValueError("not a regular file")
    if info.st_uid != os.getuid():
        raise ValueError(f"belongs to uid {info.st_uid}, not {os.getuid()}")
    if stat.S_IMODE(info.st_mode) & 0o022:
        raise ValueError("writable by other users")
    if info.st_size > _MAX_RECORD_BYTES:
        raise ValueError(f"{info.st_size} bytes, past the {_MAX_RECORD_BYTES} a record takes")
    raw = os.read(descriptor, _MAX_RECORD_BYTES + 1)
    if len(raw) > _MAX_RECORD_BYTES:
        raise ValueError("grew while it was being read")

    def one_value(pairs: list[tuple[str, object]]) -> dict[str, object]:
        owner: dict[str, object] = {}
        for key, value in pairs:
            if key in owner:
                raise ValueError(f"the {key!r} key appears twice")
            owner[key] = value
        return owner

    def no_constant(value: str) -> object:
        raise ValueError(f"{value} isn't a value a record may carry")

    try:
        owner = json.loads(raw.decode("utf-8"), object_pairs_hook=one_value,
                           parse_constant=no_constant)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(str(error)) from error
    if not isinstance(owner, dict):
        raise ValueError("not a JSON object")
    if not {"pid", "start", "pid_namespace"} <= owner.keys():
        raise ValueError("pid, start or pid_namespace is missing")
    pid, start, namespace = owner["pid"], owner["start"], owner["pid_namespace"]
    if type(pid) is not int or pid <= 0:
        raise ValueError("pid isn't a positive integer")
    if pid != named_pid:
        raise ValueError(f"names pid {pid}, not the {named_pid} its root is named for")
    if start is not None and (type(start) is not int or start <= 0):
        raise ValueError("start isn't a positive integer or null")
    if not isinstance(namespace, str) or (namespace and not _PID_NAMESPACE.match(namespace)):
        raise ValueError("pid_namespace isn't a namespace the writer records")
    return pid, start, namespace


def _owner_verdict(pid: int, start: int | None, owner_namespace: str,
                   namespace: str, record: Path) -> _Entry | None:
    """A kept entry when the recorded process is live or can't be proved gone, else None.

    Another namespace's record is judged by its lock alone, but an
    empty namespace on either side isn't another namespace: it's a
    namespace nobody proved, so the root stays. In this namespace an
    existing pid whose start time can't be compared -- the record
    has none, or /proc won't answer -- proves nothing either; the old
    reader deleted a live run's root whenever its record carried a
    null start. A differing positive start is genuinely how pid
    reuse looks, and that root goes.
    """
    root = record.with_name(record.name[: -len(OWNER_SUFFIX)])
    if not owner_namespace or not namespace:
        return _Entry(root, "kept", "its pid namespace can't be proved",
                      pid=pid, problem=True)
    if owner_namespace != namespace:
        return None
    current = process_start(pid)
    if start is not None and current == start:
        return _Entry(root, "kept", f"{record} is unlocked but pid {pid} still runs", pid=pid)
    if Path("/proc", str(pid)).exists() and (start is None or current is None):
        return _Entry(root, "kept",
                      f"pid {pid} exists but its start time can't be proved",
                      pid=pid, problem=True)
    return None


def _unlink_record(record: Path, descriptor: int) -> None:
    """Remove the owner record this descriptor holds locked, and no replacement for it.

    The lock is on the recording inode, but the unlink is by path, so
    the path has to still name that inode or the record stays.
    """
    held = os.fstat(descriptor)
    try:
        info = record.lstat()
    except OSError as error:
        raise OSError(f"{record} changed while it was being judged: {error}") from error
    if (info.st_dev, info.st_ino) != (held.st_dev, held.st_ino) or not stat.S_ISREG(info.st_mode):
        raise OSError(f"{record} changed while it was being judged")
    os.unlink(record)


def _sweep_host_temp(base: Path, *, mountinfo: Path = MOUNTINFO,
                     dry_run: bool = False) -> _BaseReport:
    report = _BaseReport(kind="host-temp", base=base)
    entries = _list_base(report)
    if entries is None:
        return report
    namespace = _pid_namespace()
    names = {path.name for path in entries}
    for record in entries:
        if not record.name.endswith(OWNER_SUFFIX):
            continue
        name = record.name[: -len(OWNER_SUFFIX)]
        match = _ROOT_NAME.match(name)
        if match is None:
            continue
        root = base / name
        try:
            # O_NONBLOCK, because the record-shape check can only run
            # on a descriptor the open returned: opening a FIFO for
            # reading blocks until a writer appears, so one stray
            # FIFO wedged every sweep path -- the gate and host-temp
            # activation included -- rather than refusing it.
            descriptor = os.open(
                record, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
        except FileNotFoundError:
            continue
        except OSError as error:
            report.entries.append(_Entry(
                root, "kept", f"unreadable owner record {record}: {error}", problem=True))
            continue
        held = True
        try:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                report.entries.append(_Entry(root, "kept", "its run holds the owner lock"))
                continue
            except OSError as error:
                report.entries.append(_Entry(
                    root, "kept", f"cannot lock the owner record {record}: {error}",
                    problem=True))
                continue
            try:
                pid, start, owner_namespace = _parse_owner(descriptor, int(match.group(1)))
            except (OSError, ValueError) as error:
                report.entries.append(_Entry(
                    root, "kept", f"unreadable owner record {record}: {error}", problem=True))
                continue
            if (kept := _owner_verdict(pid, start, owner_namespace, namespace, record)):
                report.entries.append(kept)
                continue
            try:
                info = root.lstat()
            except FileNotFoundError:
                # The run is over and its root is already gone; the
                # record itself is the leftover, named as one.
                entry = _Entry(root, "would_sweep" if dry_run else "swept",
                               "owner record with no root; its run is over",
                               size=0, pid=pid, record_only=True)
                if not dry_run:
                    try:
                        _unlink_record(record, descriptor)
                    except OSError as error:
                        entry.outcome, entry.problem = "failed", True
                        entry.reason = f"owner record couldn't be removed: {error}"
                report.entries.append(entry)
                continue
            except OSError as error:
                report.entries.append(_Entry(root, "kept", f"cannot read it: {error}",
                                             pid=pid, problem=True))
                continue
            if (why := _root_problem(info)) is not None:
                report.entries.append(_Entry(root, "kept", why, pid=pid, problem=True))
                continue
            if dry_run:
                # Checking the lock needs a moment under it; scanning
                # a large tree under it is more than "touches nothing"
                # suggests, and a concurrent real sweep would see a
                # live run where there isn't one. The record is read
                # and judged by now, so the lock goes before measuring.
                os.close(descriptor)
                held = False
            entry = _remove_judged(root, _identity(info), mountinfo,
                                   dry_run=dry_run, pid=pid, reason="its run is over")
            if entry.outcome == "swept":
                try:
                    assert held  # an apply holds the lock through removal
                    _unlink_record(record, descriptor)
                except OSError as error:
                    entry.problem = True
                    entry.reason = f"root removed, but its owner record couldn't be: {error}"
            report.entries.append(entry)
        finally:
            if held:
                os.close(descriptor)
    for path in entries:
        match = _ROOT_NAME.match(path.name)
        if match is not None and f"{path.name}{OWNER_SUFFIX}" not in names:
            report.entries.append(_Entry(
                path, "kept", "has no owner record; remove it by hand",
                pid=int(match.group(1)), problem=True))
    report.entries.sort(key=lambda entry: entry.path.name)
    return report


def _log_host_temp(report: _BaseReport) -> None:
    """The stderr log gate start has always written, from the report, through _stderr:
    a closed pipe there is best-effort, not a lost report (see _log_stale)."""
    if report.problem:
        _stderr(f"private tmp: {report.problem}\n")
    for entry in report.entries:
        if entry.outcome == "swept" and not entry.record_only:
            _stderr(f"private tmp: swept {entry.path} ({entry.size or 0} bytes; "
                    f"its run, pid {entry.pid}, is over)\n")
            if entry.problem:
                _stderr(f"private tmp: {entry.path}: {entry.reason}\n")
        elif entry.outcome == "swept":
            _stderr(f"private tmp: swept the owner record for {entry.path} "
                    f"(its run, pid {entry.pid}, is over)\n")
        elif entry.outcome == "failed":
            _stderr(f"private tmp: could not sweep {entry.path}: {entry.reason}\n")
        elif entry.reason.startswith("has no owner record"):
            _stderr(f"private tmp: {entry.path} has no owner record; kept (remove it by hand)\n")
        elif entry.problem or "is unlocked but" in entry.reason:
            _stderr(f"private tmp: {entry.reason}; kept\n")
    swept = [entry for entry in report.swept if not entry.record_only]
    if swept:
        total = sum(entry.size or 0 for entry in swept)
        _stderr(f"private tmp: swept {len(swept)} root(s) under {report.base}, {total} bytes\n")


def sweep_host_temp(base: Path | None = None, *, mountinfo: Path = MOUNTINFO) -> list[tuple[Path, int]]:
    """Remove host-temp roots whose run is over; return (root, bytes) for each one removed.

    A root goes only when its owner record's lock is free AND the recorded process is gone:
    no process with that pid, or one with a different start time (a reused pid). A record from
    another PID namespace is judged by its lock alone, which no namespace can fake, while an
    empty namespace on either side proves nothing. A record that cannot be read or proved --
    a FIFO where a record should be, a record naming a pid other than its root's -- a root
    with no record at all, anything that isn't a real directory of this user's, and a base
    overlapping the configured private base are reported and kept. Never by name alone. Each
    removal and the total are logged with their bytes.
    """
    report = _sweep_host_temp(host_temp_base() if base is None else base, mountinfo=mountinfo)
    _log_host_temp(report)
    return [(entry.path, entry.size or 0) for entry in report.swept if not entry.record_only]

def environment(root: Path) -> dict[str, str]:
    """The variables that point a child at `root`."""
    return {**{name: str(root) for name in TEMP_VARIABLES}, MARKER_ENV: str(root)}


@dataclasses.dataclass
class Run:
    """One activation: its root (None when the run opted out), whether this run made it, and
    whether it failed. `failed` starts True so an exception counts as a failure; a caller that
    finishes normally sets it from its own verdict."""

    root: Path | None
    owned: bool
    failed: bool = True


@contextlib.contextmanager
def activate(*, keep_on_failure: bool = False, host_temp: bool = False) -> Iterator[Run]:
    """Point this process (and every child it starts) at a private root for the block.

    An inherited root is reused and left for its maker to remove; a root made here is removed
    when the block ends, unless the run failed and `keep_on_failure` is set (then it is kept and
    named). The previous values of the variables, and `tempfile`'s cached directory, are restored.

    `host_temp` (only `with-private-tmp --host-temp`, only for `HOST_TEMP_STEPS`) always makes a
    fresh root under `host_temp_base()` with a locked owner record, even inside an outer run;
    it raises HostTempUnavailable when no such root can be made, because those steps cannot
    run elsewhere.
    """
    if not enabled():
        yield Run(root=None, owned=False)
        return
    lock: int | None = None
    root: Path | None
    if host_temp:
        try:
            host = host_temp_base()
            root, lock = make_host_temp_root(host)
        except OSError as error:
            raise HostTempUnavailable(f"no host-temp root: {error}") from error
        owned = True
    else:
        root = inherited_root()
        owned = root is None
    if root is None:
        try:
            base = base_dir()
            sweep_stale(base)
            root = make_root(base)
        except OSError as error:
            # Never fail a run over its scratch location; say loudly that it is not private.
            _stderr(f"private tmp: warning: no private root ({error}); "
                    "this run uses the inherited TMPDIR\n")
            yield Run(root=None, owned=False)
            return
    run = Run(root=root, owned=owned)
    saved = {name: os.environ.get(name) for name in (*TEMP_VARIABLES, MARKER_ENV)}
    saved_tempdir = tempfile.tempdir
    os.environ.update(environment(root))
    tempfile.tempdir = None
    try:
        yield run
    finally:
        for name, value in saved.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value
        tempfile.tempdir = saved_tempdir
        if lock is not None:
            release_host_temp_root(root, lock, keep=run.failed and keep_on_failure)
        elif owned:
            if run.failed and keep_on_failure:
                _stderr(f"private tmp: kept {root} after a failed run\n")
            else:
                try:
                    remove_root(root)
                except (MountUnderRoot, OSError) as error:
                    _stderr(f"private tmp: {error}\n")


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")


def _shown(text: str) -> str:
    """`text` with each lone surrogate as literal `\\udcXX` spelling.

    A base or root whose name isn't UTF-8 arrives surrogateescaped,
    which no strict JSON caller can read back. Literal text that
    already spells one of this helper's escapes gets its backslash
    escaped in turn, so a raw byte and the six characters naming it
    never publish as one path. Showing isn't idempotent, so a string
    is shown once, at the publishing edge.
    """
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if 0xD800 <= ord(char) <= 0xDFFF:
            shown.append(f"\\u{ord(char):04x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _write(fd: int, text: str) -> OSError | None:
    """All of `text` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a name that isn't UTF-8 in the
    literal spelling _shown puts in the document.
    """
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _os_error(exc: OSError) -> str:
    if exc.errno is not None and exc.strerror:
        return f"[Errno {exc.errno}] {exc.strerror}"
    return exc.strerror or str(exc)


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an
    exit the product already earned, in either direction."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"private tmp: cannot write {what} to stdout: {_os_error(failure)}\n")
    return False


def _refusal_text(message: str) -> str:
    shown = _shown(message)
    return shown if len(shown) <= _MAX_REFUSAL else shown[:_MAX_REFUSAL - 3] + "..."


def _error(shown: str, exit_code: int) -> bool:
    document = {"schema": "private-tmp-error/v1", "message": shown, "exit_code": exit_code}
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool, exit_code: int = 2) -> int:
    text = _refusal_text(message)
    landed = _error(text, exit_code) if as_json else True
    _stderr(f"private tmp: {text}\n")
    return exit_code if landed else 2


def _json_in_argv(argv: Sequence[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact `--json` counts, and only before `--`, so a word
    after `--` stays a word and `--json=1` stays a usage error.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        message = _refusal_text(message)
        # The exact scan covers a line the parser refused; a line it
        # parsed keeps the flag it parsed through args.json, which is
        # how an abbreviated --jso keeps its document.
        if _json_in_argv(self.words):
            _error(message, 2)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def _parser(words: list[str]) -> argparse.ArgumentParser:
    _Parser.words = words
    parser = _Parser(
        prog="private_tmp.py",
        description="One private temp root per validation run, and the sweep that "
                    "removes the roots killed runs left behind.")
    commands = parser.add_subparsers(dest="command", required=True, parser_class=_Parser)
    sweep = commands.add_parser(
        "sweep",
        help="remove private roots whose run is over, from both bases",
        description=(
            "Remove the roots killed runs left behind, from both bases. Host-temp roots "
            f"(under ${HOST_BASE_ENV}, default /tmp/aut-<uid>) go only when their owner "
            "record's lock is free and the recorded process is gone. Private roots "
            f"(under ${BASE_ENV}, default ~/.aut) go only when they are this user's, "
            "untouched for 24 hours, and the pid they are named for is gone. The two "
            "bases may not overlap, here or on the library paths gate and validate call, "
            "and each has to stand where other users can neither write in it nor rename "
            "it away. A root with a mount at or under it always stays, and so does every "
            "root when the mount table can't be judged. A bare `sweep` applies, because "
            "the daily tick already spells it that way; --dry-run shows the scope first "
            "and touches nothing, the owner lock it checks included: it lets that go "
            "before it measures a tree."),
        epilog=(
            "Exits: exit 0 means the sweep finished, with live and fresh roots kept as "
            "they should be. exit 1 means it couldn't finish -- a base that can't be "
            "trusted or read, a record or root that can't be proved, a mount, or a "
            "removal that failed. exit 2 is a bad line, bases that overlap, or output "
            "that can't be written on stdout; the stderr log is best-effort and never "
            "moves the exit. An interrupt exits 130; roots already removed stay "
            "removed, so run --dry-run before you retry. Bytes are the allocated bytes the sweep could "
            "measure before removing.\n\n"
            "Examples:\n"
            "  python3 scripts/private_tmp.py sweep --dry-run\n"
            "  python3 scripts/private_tmp.py sweep --dry-run --json\n"
            "  python3 scripts/private_tmp.py sweep            # the daily tick's form\n"),
        formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = sweep.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true",
                      help="show what would go and what would stay, and remove nothing")
    mode.add_argument("--apply", action="store_true",
                      help="remove the proved roots (the default, spelled out)")
    sweep.add_argument("--json", action="store_true",
                       help="print one private-tmp-sweep/v1 document on stdout, and "
                            "nothing else there; refusals get a document too")
    return parser


def _document(reports: Sequence[_BaseReport], *, dry_run: bool) -> dict[str, object]:
    return {
        "schema": "private-tmp-sweep/v1",
        "dry_run": dry_run,
        "ok": not any(report.problems for report in reports),
        "problems": sum(report.problems for report in reports),
        "bases": [{
            "kind": report.kind,
            "base": _shown(str(report.base)),
            "absent": report.absent,
            "problem": _shown(report.problem) if report.problem else None,
            "roots": [{
                "path": _shown(str(entry.path)),
                "outcome": entry.outcome,
                "reason": _shown(entry.reason),
                "bytes": entry.size,
                "pid": entry.pid,
                "problem": entry.problem,
                "record_only": entry.record_only,
            } for entry in report.entries],
        } for report in reports],
    }


def _text(reports: Sequence[_BaseReport], *, dry_run: bool) -> str:
    host, private = reports
    lines: list[str] = []
    for report in reports:
        if dry_run and report.problem:
            lines.append(f"kept {report.base}: {report.problem}")
        for entry in report.entries:
            if entry.outcome == "would_sweep" and entry.record_only:
                lines.append(f"would sweep the owner record for {entry.path}")
            elif entry.outcome == "would_sweep":
                lines.append(f"would sweep {entry.path} ({entry.size or 0} bytes)")
            elif entry.outcome == "swept" and entry.record_only:
                lines.append(f"swept the owner record for {entry.path}")
            elif entry.outcome == "swept" and report.kind == "host-temp":
                lines.append(f"swept {entry.path} ({entry.size or 0} bytes)")
            elif entry.outcome == "swept":
                lines.append(f"swept {entry.path}")
            elif dry_run and entry.problem:
                lines.append(f"kept {entry.path}: {entry.reason}")

    def roots(report: _BaseReport) -> list[_Entry]:
        wanted = "would_sweep" if dry_run else "swept"
        return [e for e in report.entries if e.outcome == wanted and not e.record_only]

    host_roots, private_roots = roots(host), roots(private)
    records = [e for e in host.entries
               if e.record_only and e.outcome in ("swept", "would_sweep")]
    if dry_run:
        summary = (f"private tmp sweep (dry run): {len(host_roots)} host-temp root(s) would go, "
                   f"{sum(e.size or 0 for e in host_roots)} bytes, under {host.base}; "
                   f"{len(private_roots)} stale root(s) would go under {private.base}")
    else:
        summary = (f"private tmp sweep: {len(host_roots)} host-temp root(s), "
                   f"{sum(e.size or 0 for e in host_roots)} bytes, under {host.base}; "
                   f"{len(private_roots)} stale root(s) under {private.base}")
    if records:
        summary += f"; {len(records)} owner record(s) with no root"
    if problems := sum(report.problems for report in reports):
        summary += f"; {problems} problem(s)"
    return "\n".join([*lines, summary]) + "\n"


def main(argv: list[str]) -> int:
    """`python3 scripts/private_tmp.py sweep`: the daily tick's sweep of both bases.

    The bare form still applies and still prints one line per root
    removed and a total line, because the tick already spells it that
    way. `--dry-run` shows the scope first, `--json` names the same
    report as one document, and a sweep that couldn't prove or remove
    something exits 1 instead of reading as a clean host.
    """
    args = _parser(argv).parse_args(argv)
    try:
        host_base, home_base = host_temp_base(), base_dir()
    except (OSError, RuntimeError) as error:
        return _fail(f"cannot name the sweep bases: {error}", args.json)
    if (problem := _bases_problem(host_base, home_base)) is not None:
        # The library sweeps refuse this too; making the comparison
        # here first is what gives the command line exit 2 and a
        # document before anything is touched.
        return _fail(f"{problem}; refusing to sweep either", args.json)
    try:
        reports = [_sweep_host_temp(host_base, dry_run=args.dry_run),
                   _sweep_stale(home_base, dry_run=args.dry_run)]
        if not args.dry_run:
            _log_host_temp(reports[0])
            _log_stale(reports[1])
        rendered = (json.dumps(_document(reports, dry_run=args.dry_run),
                               sort_keys=True, allow_nan=False) + "\n" if args.json
                    else _text(reports, dry_run=args.dry_run))
    except KeyboardInterrupt:
        # The logging and rendering are inside the handler as well:
        # an interrupt there is the same output phase, and it used
        # to escape with no document after the deleting was done.
        return _fail("interrupted; roots already removed stay removed, so run "
                     "--dry-run before you retry", args.json, 130)
    try:
        landed = _stdout(rendered, "the sweep document" if args.json else "the sweep report")
    except KeyboardInterrupt:
        # Stdout may already hold part of the report, so no second
        # document follows it; the exit still says interrupted.
        _stderr("private tmp: interrupted while writing the report; roots already "
                "removed stay removed, so run --dry-run before you retry\n")
        return 130
    if not landed:
        return 2
    return 1 if any(report.problems for report in reports) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
