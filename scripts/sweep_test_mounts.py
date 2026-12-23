#!/usr/bin/env python3
"""Find, and with --apply release, loop mounts and loop devices that dead tests left behind.

The slot-image tests mount ext4 images on loop devices under a temporary directory. A test
killed outright (a cancelled or timed-out validation step) never reaches its teardown, so the
mounts stay, pytest cannot delete its temporary tree through them, and a deleted backing file
keeps its blocks until the loop device is detached (#1064 test-temp-and-mount-leaks).

An entry is released only when every proof holds, and each is printed:

- its mount point lies inside a test's temporary root: a directory directly under a temporary
  directory (``$TMPDIR`` or /tmp, and /var/tmp) whose name a test runner gives it --
  ``tmpXXXXXXXX`` (Python's default), ``pytest-of-<user>``, ``agent-utils-pytest-*`` --
  and the mount point is a slot-image fixture path below that root
  (``.../worktrees/...``). A root can be seen through several bind mounts, so every view the
  device was actually observed at has to pass its own proofs rather than inheriting the
  chosen view's age and process scan;
- its loop device's backing file is deleted, or its path carries the root's name. That name
  is all the kernel's spelling proves, since it spells backing files relative to their file
  system, and the proof says so instead of claiming inode identity;
- no readable working directory, root, executable, open file or mapping names any observed
  view of the root. Other users' processes, unix-socket holders and a process that merely
  keeps the mount in its namespace aren't visible to that scan, and the proof doesn't claim
  they are;
- every observed view of the root is a readable directory that hasn't been modified for
  --min-age minutes, or pytest has renamed it to ``pytest-of-<user>/garbage-<uuid>`` (it
  does that only to delete a finished session, and its repeated deletion attempts keep
  touching the tree).

Anything else on a loop device under a temporary directory is listed as left alone, with the
reason; loop devices outside a temporary directory aren't considered at all. A dry run is the
default, and --dry-run spells it out: it prints the plan and changes nothing. --apply releases
each verified device on its own: it proves the device again from the live tables immediately
before touching it (tests start all the time), skips it, logged, when a proof no longer holds
or the device isn't the one the plan showed, and then re-reads the tables immediately before
every single command. Each command needs the full identity the recheck proved -- this point
carrying only mounts from this device, with this backing file, and no mount the plan didn't
list; the detach needs no mount of the device anywhere -- because a swap during one sudo
child, which has no timeout, would otherwise hand the next command a foreign mount or a
reused loop number. A check-to-exec race remains, since umount takes a path, but it spans the
exec rather than a child. Sudo, umount and losetup all resolve to an absolute path before
anything is touched -- an absolute PATH entry, with /usr/sbin and /sbin standing behind it for
the two privileged helpers, since the platform default PATH has no sbin in it and losetup
commonly lives only there -- children inherit no stream at all, and a stacked duplicate gets
one umount per copy. A release counts only once the tables say that identity went, whatever
sudo exited with, while a device that was already gone is a logged skip rather than a release
this sweep didn't do. --log is opened before anything is touched, an intent line with the
proofs goes in before each child and its outcome after, and a planned copy this sweep didn't
unmount, because somebody else had already removed it or a foreign mount had taken its place,
is named there with what stands at the point now; the first release that fails stops the run,
and a refusal partway through still names the log and what already happened.

The text plan is the shape operators already read. --json prints one
``sweep-test-mounts/v1`` document instead -- every temporary-directory device with its proofs
or its refusal, the counts, the log lines an apply wrote and the error that stopped it, if one
did -- and a refusal before anything ran answers one ``sweep-test-mounts-error/v1`` document
carrying the same words stderr got, usage errors included. Children never inherit a stream,
so stdout is that one document whatever sudo says, and a control character in a kernel path
or a child's words is escaped wherever it's shown, so it can't forge a plan or log line.
A sweep refuses to run in a wrkslots box, because /sys/block names the host's loop devices
while the mount table there describes the box's own mounts, and a host mount could look
unmounted; run it outside the box. Exit 0 means the plan held or every verified device was
released or skipped on a fresh proof, exit 1 means the sweep couldn't finish (a release failed,
a table or the log couldn't be read or written, a program is missing, or this is a box), and exit 2
is a bad line or output that can't be written. An interrupt exits 130, and it says whether a
child had started: where one had, the open log holds its intent line, but the root half of a
sudo may have kept going, so read the log and the live tables before you retry.

Examples:
    python3 scripts/sweep_test_mounts.py
    python3 scripts/sweep_test_mounts.py --dry-run --json
    python3 scripts/sweep_test_mounts.py --apply --min-age 120
    python3 scripts/sweep_test_mounts.py --self-test
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import math
import os
import re
import stat
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import BinaryIO, NoReturn, TextIO

DEFAULT_LOG = Path("~/.local/state/agent-utils/sweep-test-mounts.log")
DEFAULT_MIN_AGE_MINUTES = 60.0
MAX_REFUSAL = 500
_DETAIL = 200
_RETAINED = 8192


class _Refusal(Exception):
    """A refusal after the parser finished: one message, one exit."""

    def __init__(self, message: str, exit_code: int = 1) -> None:
        super().__init__(message)
        self.exit_code = exit_code

#: Names a test runner gives the temporary roots it creates.
TEST_ROOT_NAMES = (
    re.compile(r"tmp[a-z0-9_]{8}"),
    re.compile(r"pytest-of-[A-Za-z0-9_.-]+"),
    re.compile(r"agent-utils-pytest-\d+-\d+-[a-z0-9_]{8}"),
)
PYTEST_USER_ROOT = TEST_ROOT_NAMES[1]
PYTEST_SESSION = re.compile(r"pytest-\d+|garbage-[0-9a-f-]+")
PYTEST_GARBAGE = re.compile(r"pytest-of-[^/]+/garbage-[0-9a-f-]+")


@dataclass
class Device:
    """One attached loop device and where it is mounted."""

    name: str
    backing: str
    mount_points: list[str] = field(default_factory=list)


@dataclass(frozen=True)
class _Mount:
    """One mountinfo line: where something is mounted, and from what.

    The source is the point. A path alone can't say whose mount is
    there, and release used to ask only about paths, which is how a
    foreign mount that arrived during one sudo child could be
    unmounted by the next.
    """

    point: str
    source: str


@dataclass
class Verdict:
    """Whether a device may be released, and why."""

    device: Device
    root: str | None
    proofs: list[str]
    refusal: str | None
    roots: list[str] = field(default_factory=list)

    @property
    def verified(self) -> bool:
        return self.refusal is None


# The spellings _shown itself produces, plus any other escape of the
# same shape: literal text wearing one gets its backslash escaped, so
# it never publishes as the character it names.
_ESCAPE_SHAPED = re.compile(r"\\(?:u[0-9a-f]{4}|U[0-9a-f]{8})")


def _shown(text: str) -> str:
    """``text`` with each unprintable character as a literal escape.

    Arguments, kernel paths and child output reach here. A byte that
    isn't UTF-8 arrives surrogateescaped, which no strict JSON caller
    can read back, and mountinfo's octal escapes come back as real
    controls, so a mount point holding a newline used to forge a
    RELEASE line in the plan and split one log line into three.
    Everything ``isprintable`` rejects is escaped -- C0, DEL and C1,
    the line and paragraph separators, bidi controls, lone surrogates
    -- rather than a list that could miss the next one. Literal text
    that already spells an escape gets its backslash escaped in
    turn, so a raw character and the characters naming it never
    publish as one path. Showing isn't idempotent, so a string is
    shown once, at the publishing edge.
    """
    if all(char.isprintable() for char in text) \
            and not _ESCAPE_SHAPED.search(text):
        return text
    shown: list[str] = []
    for index, char in enumerate(text):
        if not char.isprintable():
            code = ord(char)
            shown.append(f"\\u{code:04x}" if code <= 0xFFFF
                         else f"\\U{code:08x}")
        elif char == "\\" and _ESCAPE_SHAPED.match(text, index):
            shown.append("\\u005c")
        else:
            shown.append(char)
    return "".join(shown)


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace keeps a word that isn't UTF-8 in the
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
    _stderr(f"sweep-test-mounts: cannot write {what} to stdout: "
            f"{_os_error(failure)}\n")
    return False


def _refusal_text(message: str) -> str:
    """A refusal as every stream carries it: shown once, then bounded,
    so a very long path or a child's own words can't size it."""
    shown = _shown(message)
    return shown if len(shown) <= MAX_REFUSAL else shown[:MAX_REFUSAL - 3] + "..."


def _error(shown: str, exit_code: int) -> bool:
    document = {"schema": "sweep-test-mounts-error/v1", "message": shown,
                "exit_code": exit_code}
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool, exit_code: int = 1) -> int:
    text = _refusal_text(message)
    landed = _error(text, exit_code) if as_json else True
    _stderr(f"sweep-test-mounts: {text}\n")
    # Output that can't be written is 2 whatever the verdict was: a
    # document nobody got hasn't earned any other exit.
    return exit_code if landed else 2


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--log=--json`` stays a log and ``--json=1`` stays a usage error.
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
        # Argparse sets its namespace as it walks the line, and it only
        # refuses unknown words at the end while a bad value goes where
        # it stands, so reading the namespace here would let an
        # abbreviation earn a document depending on where the bad word
        # sat. The exact scan covers a line the parser refused; a line
        # it parsed keeps the flag it parsed through args.json.
        if _json_in_argv(self.words):
            _error(message, 2)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def temp_directories() -> list[str]:
    """The temporary directories to search, each with its real path."""

    found: list[str] = []
    for candidate in (tempfile.gettempdir(), "/tmp", "/var/tmp"):
        for path in (candidate, os.path.realpath(candidate)):
            if path not in found and os.path.isdir(path):
                found.append(path)
    if not found:
        # No temporary directory isn't a clean host either: every
        # device would fall outside a list nobody could build.
        raise _Refusal("no temporary directory exists to search "
                       "($TMPDIR, /tmp and /var/tmp are all missing), "
                       "so no device can be judged")
    return found


def _parse_mountinfo(mountinfo: str) -> list[_Mount]:
    """Every mountinfo line, or a refusal naming the one that isn't one.

    A line the parser couldn't make sense of used to be skipped,
    which turned a mounted device into an unmounted one -- exactly
    the reading a detach must never be given. The kernel's shape is
    fixed (ids, major:minor, root, point, options, optional fields,
    ``-``, fstype, source, super options), so anything else means
    this table can't be trusted, empty included.
    """
    lines = mountinfo.splitlines()
    if not lines:
        raise _Refusal("the mountinfo table is empty, so it can't "
                       "prove anything is unmounted")
    mounts: list[_Mount] = []
    for number, line in enumerate(lines, 1):
        fields = line.split()
        separator = fields.index("-") if "-" in fields else -1
        if separator < 6 or len(fields) != separator + 4 \
                or not fields[0].isdigit() or not fields[1].isdigit() \
                or not re.fullmatch(r"\d+:\d+", fields[2]) \
                or not fields[3].startswith("/") \
                or not fields[4].startswith("/"):
            raise _Refusal(
                f"cannot parse mountinfo line {number}: {line[:200]}; "
                "a table with a line nobody can read can't prove a "
                "device is unmounted")
        mounts.append(_Mount(_unescape(fields[4]),
                             _unescape(fields[separator + 2])))
    return mounts


def _loop_tables(mountinfo: str, sys_block: Path = Path("/sys/block")
                 ) -> tuple[dict[str, Device], list[_Mount]]:
    """Attached loop devices, and every mount whether its device is or not.

    Release needs the second half: a mount whose loop number has no
    backing file is a disagreement to stop on, not an absence, and a
    foreign mount standing on a planned point is visible only here.
    """
    devices: dict[str, Device] = {}
    try:
        entries = list(sys_block.iterdir())
    except OSError as exc:
        # No table isn't an empty one: a sweep that can't list the loop
        # devices hasn't found a clean host, and it shouldn't say so.
        raise _Refusal(
            f"cannot list {sys_block}: {_os_error(exc)}") from exc
    if not entries:
        raise _Refusal(f"{sys_block} is empty, so it can't prove no "
                       "loop device is attached")
    for name in sorted(entry.name for entry in entries
                       if entry.name.startswith("loop")):
        path = sys_block / name / "loop" / "backing_file"
        try:
            raw = path.read_bytes()
        except FileNotFoundError:
            continue  # detached between the listing and the read
        except OSError as exc:
            # Only a missing file means detached. A mode-000 backing
            # file or one that's a directory used to read as no
            # device at all, and the sweep called that host clean.
            raise _Refusal(
                f"cannot read {path} (the backing file for "
                f"/dev/{name}): {_os_error(exc)}") from exc
        # Only the kernel's own newline comes off, and a byte that
        # isn't UTF-8 stays a raw byte rather than a traceback.
        backing = raw.decode("utf-8", "surrogateescape").removesuffix("\n")
        if not backing:
            raise _Refusal(f"the backing file for /dev/{name} is "
                           "empty, so the device can't be identified")
        devices[f"/dev/{name}"] = Device(f"/dev/{name}", backing)
    mounts = _parse_mountinfo(mountinfo)
    for mount in mounts:
        if mount.source in devices:
            devices[mount.source].mount_points.append(mount.point)
    return devices, mounts


def loop_devices(mountinfo: str, sys_block: Path = Path("/sys/block")) -> dict[str, Device]:
    """Attached loop devices with their backing files and mount points."""

    return _loop_tables(mountinfo, sys_block)[0]


def _unescape(path: str) -> str:
    """A mountinfo path: octal escapes are bytes, not characters, so an
    escaped UTF-8 name comes back as itself and a raw byte stays raw."""
    raw = re.sub(rb"\\([0-7]{3})",
                 lambda match: bytes([int(match.group(1), 8)]),
                 path.encode("utf-8", "surrogateescape"))
    return raw.decode("utf-8", "surrogateescape")

def test_root(path: str, temp_dirs: Sequence[str]) -> str | None:
    """The test root `path` lies in, or None when it lies in none."""

    for temp in temp_dirs:
        prefix = temp.rstrip("/") + "/"
        if path.startswith(prefix):
            parts = path[len(prefix):].split("/")
            if not any(pattern.fullmatch(parts[0]) for pattern in TEST_ROOT_NAMES):
                continue
            if PYTEST_USER_ROOT.fullmatch(parts[0]):
                # pytest-of-<user> holds every session's directory; the root of one run is the
                # session (pytest-<n>) or the garbage-<uuid> name pytest renames it to.
                if len(parts) < 2 or not PYTEST_SESSION.fullmatch(parts[1]):
                    return None
                return prefix + "/".join(parts[:2])
            return prefix + parts[0]
    return None


def split_root(root: str, temp_dirs: Sequence[str]) -> tuple[int, str]:
    """The index of the temporary directory `root` lies in, and its name below it.

    The name is one component (``tmpabcdefgh``) or, under ``pytest-of-<user>``, two.
    """

    for index, temp in enumerate(temp_dirs):
        prefix = temp.rstrip("/") + "/"
        if root.startswith(prefix):
            return index, root[len(prefix):]
    raise ValueError(f"{root} is not under a temporary directory")


def device_roots(device: Device, temp_dirs: Sequence[str]) -> list[str] | None:
    """Every view of the one test root a device was observed at, or None.

    The same root is often seen through several bind mounts of one
    temporary directory (/tmp, /var/tmp and the volume behind them,
    which may be anywhere). So a root is named by its mount points
    under the temporary directories, and every other mount point must
    be the same path below a directory of the same name. That suffix
    rule is a name match, though, not an identity: a backup directory
    of the same name matches it, and a predictable pytest name can
    sit under two temporary directories as two different sessions.
    The views are therefore all returned, chosen one first, because
    each has to pass its own age and process proofs. Asking only the
    chosen view let a process standing in the bind view hide, since
    the kernel's busy check doesn't cover a cwd inside the root but
    outside the mount.
    """

    places = device.mount_points or [device.backing.removesuffix(" (deleted)")]
    inside = [(place, test_root(place, temp_dirs)) for place in places]
    roots = {root for _, root in inside if root is not None}
    if len({split_root(root, temp_dirs)[1] for root in roots}) != 1:
        return None
    observed = sorted(roots,
                      key=lambda r: (split_root(r, temp_dirs)[0], r))
    name = split_root(observed[0], temp_dirs)[1]
    below = {place[len(found):] for place, found in inside
             if found is not None}
    for place, found in inside:
        if found is not None:
            continue
        candidates = {place[:len(place) - len(rest)] if rest else place
                      for rest in below
                      if place.endswith("/" + name + rest)}
        if len(candidates) != 1:
            return None  # another place, or a view nobody can pin down
        view = candidates.pop()
        if view not in observed:
            observed.append(view)
    return observed


def device_root(device: Device, temp_dirs: Sequence[str]) -> str | None:
    """The chosen view of a device's test root; see ``device_roots``."""

    roots = device_roots(device, temp_dirs)
    return roots[0] if roots else None


def root_views(root: str, temp_dirs: Sequence[str]) -> list[str]:
    """Paths a view may also be reached at.

    A view under a temporary directory may be reached under each of
    the others, observed there or not. A view outside them -- the
    volume behind a bind mount, say -- is known only where the mount
    table showed it, so it stands on its own.
    """

    try:
        name = split_root(root, temp_dirs)[1]
    except ValueError:
        return [root]
    return [temp.rstrip("/") + "/" + name for temp in temp_dirs]

def referencing_processes(
    roots: Iterable[str], temp_dirs: Sequence[str], proc: Path = Path("/proc")
) -> dict[str, list[int]]:
    """For each root, the processes whose cwd, root, files or maps use it in any of its views."""

    wanted = {root: {view + "/" for path in root_views(root, temp_dirs)
                     for view in (path, os.path.realpath(path))}
              for root in roots}
    found: dict[str, list[int]] = {root: [] for root in wanted}
    if not wanted:
        return found
    try:
        entries = [entry for entry in proc.iterdir()
                   if entry.name.isdigit()]
    except OSError as exc:
        raise _Refusal(f"cannot list {proc}: {_os_error(exc)}") from exc
    if not entries:
        raise _Refusal(f"{proc} lists no process, so it can't prove "
                       "no process is using a root")
    for entry in entries:
        paths: list[str] = []
        for link in ("cwd", "root", "exe"):
            try:
                paths.append(os.readlink(entry / link))
            except OSError:
                pass
        try:
            for fd in (entry / "fd").iterdir():
                try:
                    paths.append(os.readlink(fd))
                except OSError:
                    pass
        except OSError:
            pass
        try:
            for line in (entry / "maps").read_text(errors="surrogateescape").splitlines():
                parts = line.split(None, 5)
                if len(parts) == 6:
                    paths.append(parts[5])
        except OSError:
            pass
        # A deleted cwd or file still names where the process stands.
        paths = [path.removesuffix(" (deleted)") for path in paths]
        for root, prefixes in wanted.items():
            if any((path + "/").startswith(prefix) for path in paths for prefix in prefixes):
                found[root].append(int(entry.name))
    return found


def classify(
    devices: Mapping[str, Device],
    temp_dirs: Sequence[str],
    users: Mapping[str, list[int]],
    ages: Mapping[str, float | None],
    min_age_seconds: float,
    root_problems: Mapping[str, str] | None = None,
) -> list[Verdict]:
    """A verdict for each device mounted or backed under a temporary directory.

    An age of None means the root is gone, which is a proof for an
    unmounted device and a disagreement for a mounted one. A root
    that couldn't be read at all arrives in ``root_problems`` instead,
    because the two used to be the same None and neither was mentioned
    in the proofs. Every observed view needs its own process scan and
    its own age: a missing measurement refuses, and so does a fresh
    or unreadable second view, however old the chosen one is.
    """

    if not temp_dirs:
        raise _Refusal("no temporary directory was given, so no "
                       "device can be judged")
    verdicts: list[Verdict] = []
    for device in devices.values():
        places = [*device.mount_points, device.backing.removesuffix(" (deleted)")]
        if not any(place.startswith(tuple(t.rstrip("/") + "/" for t in temp_dirs)) for place in places):
            continue  # not a temporary-directory device at all: never considered
        proofs: list[str] = []
        refusal = None
        observed = device_roots(device, temp_dirs) or []
        root = observed[0] if observed else None
        if root is None:
            refusal = "not inside a test's temporary root (by its name)"
        elif device.mount_points and not all(
                "/worktrees/" in (_below_root(point, observed) or "")
                for point in device.mount_points):
            # Below the root, not anywhere in the path: a TMPDIR of
            # /tmp/worktrees used to make any mount under it a
            # slot-image fixture by its prefix alone.
            refusal = "mount point is not a slot-image fixture path"
        else:
            name = split_root(root, temp_dirs)[1]
            proofs.append(
                f"inside test root {root}" if len(observed) == 1 else
                f"inside test root {root} (observed views: "
                f"{', '.join(observed)})")
            deleted = device.backing.endswith(" (deleted)")
            if deleted:
                proofs.append(f"backing file deleted: {device.backing}")
            elif f"/{name}/" in device.backing:
                proofs.append("backing file path carries the root's "
                              f"name (not inode identity): {device.backing}")
            else:
                refusal = f"backing file {device.backing} is neither deleted nor carrying the root's name"
            if refusal is None:
                refusal, proof = _root_proofs(
                    device, observed, name, users, ages,
                    min_age_seconds, root_problems or {})
                proofs.extend(proof)
        verdicts.append(Verdict(device, root, proofs, refusal, observed))
    return verdicts


def _below_root(point: str, observed: Sequence[str]) -> str | None:
    """``point`` below the longest observed view it stands in."""

    views = [view for view in observed
             if point == view or point.startswith(view + "/")]
    if not views:
        return None
    return point[len(max(views, key=len)):]


def _root_proofs(device: Device, observed: list[str], name: str,
                 users: Mapping[str, list[int]],
                 ages: Mapping[str, float | None],
                 min_age_seconds: float,
                 problems: Mapping[str, str]
                 ) -> tuple[str | None, list[str]]:
    """The process and age proofs, judged for every view in ``observed``."""

    def named(view: str, what: str) -> str:
        return what if len(observed) == 1 else f"{what}: {view}"

    for view in observed:
        if view not in users:
            return named(view, "process references for the root "
                               "weren't measured"), []
    holders = sorted({pid for view in observed for pid in users[view]})
    if holders:
        return f"in use by process(es) {holders}", []
    for view in observed:
        if view in problems:
            return (f"root can't be read: {problems[view]}"
                    if len(observed) == 1 else
                    f"root can't be read at {view}: {problems[view]}"), []
        if view not in ages:
            return named(view, "root age wasn't measured"), []
        age = ages[view]
        if age is not None and not math.isfinite(age):
            return named(view, "root age isn't a finite number"), []
    scan = ("no readable cwd, root, exe, file or mapping names the "
            "root's observed views")
    gone = [view for view in observed if ages[view] is None]
    if gone and device.mount_points:
        return named(gone[0], "test root is gone while the device is "
                              "still mounted (the table and the file "
                              "system disagree)"), []
    if PYTEST_GARBAGE.fullmatch(name):
        # pytest renames a session to garbage-<uuid> only to delete it, and retries
        # that deletion at every later start, so the root's age says nothing here.
        proof = [scan, "pytest renamed the session to garbage-* for deletion"]
        if gone:
            proof.append("test root is gone")
        return None, proof
    if gone:
        return None, [scan, "test root is gone"]
    fresh = [(view, age) for view in observed
             if (age := ages[view]) is not None and age < min_age_seconds]
    if fresh:
        view, age = min(fresh, key=lambda item: item[1])
        what = ("root" if len(observed) == 1
                else f"observed view {view}")
        return (f"{what} modified {age / 60:.0f} min ago "
                f"(under {min_age_seconds / 60:.0f})"), []
    youngest = min(age for view in observed
                   if (age := ages[view]) is not None)
    return None, [scan,
                  f"root untouched for {youngest / 3600:.1f} h"
                  if len(observed) == 1 else
                  "every observed view untouched for at least "
                  f"{youngest / 3600:.1f} h"]

@dataclass
class _Done:
    code: int | None  # None: the child couldn't start at all
    detail: str


#: Where the privileged helpers commonly live, behind the caller's
#: PATH rather than instead of it.
_SYSTEM_SBIN = ("/usr/sbin", "/sbin")
_PRIVILEGED_HELPERS = ("umount", "losetup")


def _program(name: str) -> str | None:
    """``name`` by absolute path, or None.

    An empty or relative entry names wherever the caller stands, and a
    bare "sudo" happily runs a planted binary there (probed with PATH
    empty and with a leading empty entry), which isn't a program this
    script should unmount anything with. An unset PATH takes the
    default ``shutil.which`` would use, ``confstr(CS_PATH)`` and then
    ``os.defpath``, so a timer that doesn't set PATH still finds the
    system sudo.

    The two privileged helpers also get ``/usr/sbin`` and ``/sbin``,
    after the absolute PATH entries. The platform default here is
    ``/bin:/usr/bin`` and cron's PATH is much the same, while losetup
    commonly lives only in sbin, so resolving it through the caller's
    PATH alone refused every caller whose PATH lacks sbin -- the very
    timer the paragraph above promises to support. A bare losetup under
    sudo would usually have found it through ``secure_path`` before,
    so this keeps the class of callers that could apply while still
    proving exactly what runs as root. Sudo itself gets no fallback,
    which means a PATH set empty still refuses the apply overall. The
    rule closes the current-directory plant and no more than that: a
    writable absolute entry ahead of the system directories can still
    supply a program, so what's proved is the absolute path that runs,
    not that it's the system's.
    """
    raw = os.environ.get("PATH")
    if raw is None:
        try:
            raw = os.confstr("CS_PATH") or os.defpath
        except (AttributeError, OSError, ValueError):
            raw = os.defpath
    entries = raw.split(os.pathsep)
    if name in _PRIVILEGED_HELPERS:
        entries += [directory for directory in _SYSTEM_SBIN
                    if directory not in entries]
    for entry in entries:
        if not entry or not Path(entry).is_absolute():
            continue
        candidate = Path(entry) / name
        try:
            found = candidate.stat()
        except OSError:
            continue
        if stat.S_ISREG(found.st_mode) and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


@dataclass(frozen=True)
class _Programs:
    """The three programs an apply runs, each by absolute path."""

    sudo: str
    umount: str
    losetup: str


def _programs() -> _Programs:
    """Sudo, umount and losetup, resolved before anything is touched.

    An absolute sudo handed the bare word ``umount`` hasn't proved
    what runs as root: with no ``secure_path`` in sudoers, sudo
    searches the caller's PATH, empty entry and all, and this code
    can't read the policy to find out which world it's in.
    """
    found = {name: _program(name)
             for name in ("sudo", "umount", "losetup")}
    missing = [name for name, path in found.items() if path is None]
    if missing:
        raise _Refusal(
            "no absolute PATH entry supplies "
            f"{', '.join(missing)} (umount and losetup were also "
            "looked for in /usr/sbin and /sbin), so no device was "
            "touched; an empty or relative entry would name wherever "
            "you happen to stand")
    sudo, umount, losetup = found["sudo"], found["umount"], found["losetup"]
    assert sudo is not None and umount is not None and losetup is not None
    return _Programs(sudo, umount, losetup)


def _drain(stream: BinaryIO, kept: list[bytes]) -> None:
    total = 0
    try:
        while chunk := stream.read(65536):
            if total < _RETAINED:
                kept.append(chunk[:_RETAINED - total])
                total += len(kept[-1])
    except (OSError, ValueError):
        pass


def _run_command(command: list[str]) -> _Done:
    """One child, drained as bytes with only its opening kept.

    The child never inherits a stream, so stdout stays the one
    document a caller parses whatever sudo says, and a child that
    spews can't size this process or the log line it lands in.
    """
    try:
        # stdin too: a child that reads a terminal, with no timeout
        # over it, can hold the sweep for as long as it likes.
        process = subprocess.Popen(command, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE)
    except OSError as exc:
        return _Done(None, _os_error(exc))
    assert process.stdout is not None and process.stderr is not None
    out: list[bytes] = []
    err: list[bytes] = []
    threads = [threading.Thread(target=_drain, args=(process.stdout, out),
                                daemon=True),
               threading.Thread(target=_drain, args=(process.stderr, err),
                                daemon=True)]
    for thread in threads:
        thread.start()
    try:
        code = process.wait()
    except KeyboardInterrupt:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
        raise
    for thread in threads:
        thread.join(timeout=5)
    text = b"".join(err).decode("utf-8", "surrogateescape")
    if not text.strip():
        text = b"".join(out).decode("utf-8", "surrogateescape")
    return _Done(code, " ".join(text.split())[:_DETAIL])


def _missing_copies(name: str, point: str, count: int, when: str,
                    mounts: Sequence[_Mount]) -> str:
    """The log line for planned copies this sweep didn't unmount.

    Detaching our own device once it's still itself and mounted
    nowhere touches nothing foreign, so the judgement didn't need
    changing. The record did: the plan showed two points, the log
    explained one, and an operator couldn't tell whether the missing
    point went cleanly or was still mounted under a stranger.
    """
    counts = Counter(mount.source for mount in mounts
                     if mount.point == point)
    standing = (", ".join(f"{counts[source]} mount(s) from {source}"
                           for source in sorted(counts))
                or "no mount")
    return (f"{count} planned copy(ies) of {name} at {point} weren't "
            f"unmounted by this sweep, because they were already gone "
            f"{when}; {point} now carries {standing}")


def release(
    verdict: Verdict,
    run: Callable[[list[str]], _Done],
    log: Callable[[str], None],
    tables: Callable[[], tuple[Mapping[str, Device], Sequence[_Mount]]],
    programs: _Programs,
) -> str:
    """Unmount each copy of a verified device, then detach it.

    Returns ``released``, ``gone`` where somebody else had already
    removed the device before this sweep touched it, or ``failed``.
    The tables are re-read immediately before every command, and the
    command needs the full identity: the same backing file, no mount
    the plan didn't list (copies counted), only this device's mounts
    standing on the point, and for the detach no mount of the device
    anywhere. Identity used to end at the recheck, after which the
    code asked only whether a path was mounted and whether a loop
    number existed, so a swap during the first sudo child -- a window
    as long as that child, which has no timeout -- handed the next
    command a foreign mount or a reused number and counted it clean.
    A check-to-exec race remains, because umount takes a path.

    An exit code still isn't proof in either direction. After a
    command the tables have to say that identity went: one copy fewer
    at the point, or the device gone. Copies are accounted for one by
    one, too, since a umount can only have taken one of them. A copy
    that's already gone when the tables are re-read gets a log line
    naming the point and what stands there now, whether a foreign
    mount replaced it, somebody simply removed it, it vanished during
    our own child beside the copy that command took, or the whole
    device went before its turn. A point this sweep did unmount gets
    no such line.
    """
    name = verdict.device.name
    backing = verdict.device.backing
    planned = Counter(verdict.device.mount_points)
    # Copies no command or log line has accounted for yet, per point.
    owed = dict(planned)
    points = sorted(planned, key=lambda item: (-len(item), item))
    proof = "; ".join(verdict.proofs)
    acted = False

    def command(what: str, argv: list[str]) -> _Done:
        # Intent first. An interrupt during the child used to leave
        # the log empty while the message called it the record, and
        # a log that can't take the intent now stops the sweep before
        # the child runs rather than after.
        log(f"intent: {what} -- {proof}")
        done = run(argv)
        outcome = ("couldn't start" if done.code is None
                   else f"exit {done.code}")
        child = f"; child: {done.detail}" if done.detail else ""
        log(f"{what} {outcome} -- {proof}{child}")
        return done

    def current() -> tuple[Device | None, Counter[str], list[_Mount]]:
        devices, mounts = tables()
        mine = Counter(mount.point for mount in mounts
                       if mount.source == name)
        return devices.get(name), mine, list(mounts)

    def changed(reason: str) -> str:
        log(f"identity changed for {name}: {reason}; this sweep "
            "touches it no further")
        return "failed"

    def judge(device: Device | None, mine: Counter[str]) -> str | None:
        """Why the tables no longer show the planned device, if they don't."""
        if device is None:
            return (f"it has no backing file but is still mounted at "
                    f"{', '.join(sorted(mine))}" if mine else None)
        if device.backing != backing:
            # Reuse is only one of the things this can mean, and the
            # code hasn't proved it: a file deleted during a child
            # gains the kernel's " (deleted)" spelling, and a renamed
            # one changes path. Stopping is right either way, since
            # the next run re-proves a deleted backing file cleanly.
            return (f"its backing file is now {device.backing}, so "
                    "identity isn't proven -- the file may have been "
                    "deleted or renamed, or the loop number reused")
        extra = mine - planned
        if extra:
            return ("it is mounted where the verified verdict didn't "
                    "show it: "
                    + ", ".join(sorted(extra.elements())))
        return None

    def device_gone(mounts: Sequence[_Mount]) -> str:
        # Every copy still owed, at points this loop may not even have
        # reached: a device the kernel autocleared, or somebody else
        # removed whole, doesn't swallow the rest of the plan.
        for point in points:
            if owed[point]:
                log(_missing_copies(name, point, owed[point],
                                    "when the tables were re-read",
                                    mounts))
                owed[point] = 0
        return "released" if acted else "gone"

    for point in points:
        while True:
            device, mine, mounts = current()
            if (reason := judge(device, mine)) is not None:
                return changed(reason)
            if device is None:
                return device_gone(mounts)
            if mine[point] < owed[point]:
                log(_missing_copies(
                    name, point, owed[point] - mine[point],
                    "when the tables were re-read", mounts))
            # A copy that came back after an earlier reading is owed
            # again, which keeps owed from ever going negative here.
            owed[point] = mine[point]
            if not mine[point]:
                break  # somebody already removed every copy here
            foreign = sorted({mount.source for mount in mounts
                              if mount.point == point
                              and mount.source != name})
            if foreign:
                # umount takes the topmost mount, and the table order
                # doesn't say which that is, so any other device on
                # the point stops this rather than guessing.
                return changed(f"{point} also carries a mount from "
                               f"{', '.join(foreign)}")
            before = mine[point]
            command(f"umount {point} ({name})",
                    [programs.sudo, "-n", programs.umount, point])
            acted = True
            # One command, one copy. Anything else the next reading
            # can't find wasn't taken by this sweep, and the top of
            # the loop says so.
            owed[point] = before - 1
            device, mine, _ = current()
            if (reason := judge(device, mine)) is not None:
                return changed(reason)
            if mine[point] >= before:
                log(f"umount {point} left {mine[point]} copy(ies) of "
                    f"{name} standing there")
                return "failed"
    device, mine, mounts = current()
    if (reason := judge(device, mine)) is not None:
        return changed(reason)
    if device is None:
        return device_gone(mounts)
    if mine:
        return changed("it is still mounted at "
                       + ", ".join(sorted(mine.elements()))
                       + ", so it isn't detached")
    command(f"losetup -d {name}",
            [programs.sudo, "-n", programs.losetup, "-d", name])
    device, mine, _ = current()
    if (reason := judge(device, mine)) is not None:
        return changed(reason)
    if device is not None:
        log(f"{name} is still attached after losetup -d")
        return "failed"
    return "released"


def _read_mountinfo(path: Path = Path("/proc/self/mountinfo")) -> str:
    try:
        return path.read_bytes().decode("utf-8", "surrogateescape")
    except OSError as exc:
        raise _Refusal(
            f"cannot read {path} (the mountinfo table): "
            f"{_os_error(exc)}") from exc


def _live_tables() -> tuple[dict[str, Device], list[_Mount]]:
    """The live loop devices and mounts, read as one snapshot."""

    return _loop_tables(_read_mountinfo())


def _root_age(root: str, now: float) -> tuple[float | None, str | None]:
    """A root's age, None where it's gone, or why it couldn't be read.

    Only a missing path is gone. ``lstat`` answers happily for a
    mode-000 directory, a regular file and a symlink, so each used
    to age at two hours even though a file standing where the root
    was is the same disagreement as a root that's gone while
    mounted. The directory is opened, without following a link, and
    aged from that descriptor.
    """
    try:
        found = os.lstat(root)
    except FileNotFoundError:
        return None, None
    except OSError as exc:
        return None, _os_error(exc)
    if stat.S_ISLNK(found.st_mode):
        return None, "it is a symlink, not a test root directory"
    if not stat.S_ISDIR(found.st_mode):
        return None, "it is not a directory, so it isn't the test root"
    try:
        handle = os.open(root, os.O_RDONLY | os.O_DIRECTORY
                         | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError as exc:
        return None, _os_error(exc)
    try:
        aged = os.fstat(handle)
        if not os.access(root, os.R_OK | os.X_OK):
            return None, "it can't be read and entered by this user"
        return now - aged.st_mtime, None
    except OSError as exc:
        return None, _os_error(exc)
    finally:
        os.close(handle)

def _box_kind() -> str | None:
    """wrkslots' own answer for whether this process runs in a box."""
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "py"))
    from wrkslots import slotimage  # noqa: E402

    kind: str | None = slotimage.box_kind()
    return kind


def _survey(min_age_seconds: float, only: str | None = None
            ) -> tuple[list[Verdict], dict[str, Device]]:
    """Fresh verdicts, beside every device the tables actually showed.

    The snapshot isn't atomic -- mountinfo, then backing files, then
    ages, then /proc -- so a device can be a chimera of two moments.
    That's why release re-proves identity before each command rather
    than trusting this reading for longer than the plan.
    """
    temps = temp_directories()
    devices, _mounts = _live_tables()
    selected = devices if only is None else {
        only: devices[only]} if only in devices else {}
    roots = {root for device in selected.values()
             for root in (device_roots(device, temps) or [])}
    now = time.time()
    measured = {root: _root_age(root, now) for root in roots}
    verdicts = classify(
        selected, temps, referencing_processes(roots, temps),
        {root: age for root, (age, _) in measured.items()},
        min_age_seconds,
        {root: problem for root, (_, problem) in measured.items()
         if problem is not None}) if selected else []
    return verdicts, devices


def _current_verdicts(min_age_seconds: float,
                      only: str | None = None) -> list[Verdict] | None:
    """Fresh verdicts from the live tables, or None for a gone device."""
    verdicts, devices = _survey(min_age_seconds, only)
    return None if only is not None and only not in devices else verdicts


def recheck(name: str, min_age_seconds: float
            ) -> tuple[Verdict | None, str | None]:
    """A fresh verdict for one device, or why there isn't one.

    A gone device and a loop number reused for something outside a
    temporary directory used to be the same None, and the log called
    both "no longer attached". The skip was safe, but the line was
    false, and it hid exactly the reuse an operator wants named.
    """
    verdicts, devices = _survey(min_age_seconds, only=name)
    if name not in devices:
        return None, "no longer attached"
    if not verdicts:
        device = devices[name]
        where = ", ".join(device.mount_points) or "nowhere"
        return None, (f"still attached, but no longer a "
                      f"temporary-directory device (backing file "
                      f"{device.backing}, mounted at {where}), so the "
                      "loop number may have been reused")
    return verdicts[0], None

def _plan_lines(verdicts: Sequence[Verdict]) -> list[str]:
    lines: list[str] = []
    for verdict in verdicts:
        points = ", ".join(verdict.device.mount_points) or "not mounted"
        if verdict.verified:
            lines.append(f"RELEASE {verdict.device.name} ({points}): "
                         + "; ".join(verdict.proofs))
        else:
            lines.append(
                f"LEAVE   {verdict.device.name} ({points}): {verdict.refusal}")
    return lines


def _document(mode: str, min_age: float, verdicts: Sequence[Verdict],
              *, ok: bool, released: int = 0, skipped: int = 0,
              stopped_at: str | None = None, log: str | None = None,
              log_lines: Sequence[str] = (),
              error: str | None = None) -> str:
    document = {
        "schema": "sweep-test-mounts/v1",
        "mode": mode,
        "ok": ok,
        "min_age_minutes": min_age,
        "devices": [{
            "device": _shown(v.device.name),
            "backing": _shown(v.device.backing),
            "mount_points": [_shown(p) for p in v.device.mount_points],
            "root": _shown(v.root) if v.root is not None else None,
            "roots": [_shown(r) for r in v.roots],
            "verified": v.verified,
            "proofs": [_shown(p) for p in v.proofs],
            "refusal": _shown(v.refusal) if v.refusal is not None else None,
        } for v in verdicts],
        "verified": sum(1 for v in verdicts if v.verified),
        "released": released,
        "skipped": skipped,
        "stopped_at": stopped_at,
        "log": _shown(log) if log is not None else None,
        "log_lines": list(log_lines),
        # Shown once, here: the caller gives the raw words.
        "error": _refusal_text(error) if error is not None else None,
    }
    return json.dumps(document, sort_keys=True, allow_nan=False) + "\n"


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="sweep_test_mounts.py",
        description=__doc__.split("\n", 1)[0],
        epilog=__doc__.split("\n", 2)[2],
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.words = words
    parser.add_argument("--apply", action="store_true",
                        help="release every verified device, one at a time, "
                             "after proving it again immediately before "
                             "touching it (default: a dry run)")
    parser.add_argument("--dry-run", action="store_true",
                        help="print the plan and change nothing; this is "
                             "already the default, and it can't stand "
                             "beside --apply")
    parser.add_argument("--min-age", type=float, default=None,
                        help="minutes a test root must be untouched before "
                             "its device counts as dead, at least 0 "
                             f"(default {DEFAULT_MIN_AGE_MINUTES:g}); a "
                             "pytest garbage-* root doesn't need it")
    parser.add_argument("--log", default=None,
                        help="file --apply appends an intent line to "
                             "before each child and its outcome after, "
                             "with the proofs that justified it, opened "
                             "before anything is touched "
                             f"(default {DEFAULT_LOG})")
    parser.add_argument("--json", action="store_true",
                        help="print one sweep-test-mounts/v1 document "
                             "instead of the text plan, and answer a "
                             "refusal with one sweep-test-mounts-error/v1 "
                             "document carrying the same words stderr got")
    parser.add_argument("--self-test", action="store_true",
                        help="run the built-in checks over fake tables; "
                             "it takes no other flag but --json")
    args = parser.parse_args(words)
    as_json = bool(args.json)
    try:
        # The whole line first, before any table is read. NaN was the
        # sharp one here: no age is under NaN, so --min-age nan
        # verified a root modified a minute ago, and a negative age
        # did the same by arithmetic.
        if args.self_test and (args.apply or args.dry_run
                               or args.min_age is not None
                               or args.log is not None):
            raise _Refusal("--self-test takes no other flag but --json; "
                           "nothing it runs would read them", 2)
        if args.apply and args.dry_run:
            raise _Refusal("--apply and --dry-run are mutually exclusive", 2)
        if args.log is not None and not args.apply:
            raise _Refusal("--log belongs to --apply; a dry run writes "
                           "no log and wouldn't read it", 2)
        min_age = (DEFAULT_MIN_AGE_MINUTES if args.min_age is None
                   else float(args.min_age))
        if not math.isfinite(min_age) or min_age < 0 \
                or not math.isfinite(min_age * 60):
            raise _Refusal("--min-age must be a finite number of minutes, "
                           "at least 0, whose seconds are finite too", 2)
        if args.log is not None and (not args.log or "\0" in args.log):
            raise _Refusal("--log must not be empty or carry a NUL", 2)
        log_path = None
        if args.apply:
            # Expanded with the rest of the line, before any table is
            # read: ~nosuchuser99 raised RuntimeError out of
            # expanduser, and the interrupt handler expanding the
            # same word could raise while reporting an interrupt.
            word = args.log or str(DEFAULT_LOG)
            try:
                log_path = Path(word).expanduser()
            except (RuntimeError, OSError, ValueError) as exc:
                raise _Refusal(f"cannot expand --log {word}: {exc}",
                               2 if args.log is not None else 1) from exc
        if args.self_test:
            return _self_test(as_json)
        return _sweep(apply=bool(args.apply), min_age=min_age,
                      log_path=log_path, as_json=as_json)
    except _Refusal as exc:
        return _fail(str(exc), as_json, exc.exit_code)
    except KeyboardInterrupt:
        # _sweep answers an interrupt once a log is open, where it
        # knows what ran. Here nothing had been touched yet.
        return _fail("interrupted, so there's no verdict and no "
                     "device was touched", as_json, 130)


def _sweep(*, apply: bool, min_age: float, log_path: Path | None,
           as_json: bool) -> int:
    kind = _box_kind()
    if kind is not None:
        raise _Refusal(
            f"a sweep can't run in a {kind} box: /sys/block names the "
            "host's loop devices while /proc/self/mountinfo describes "
            "the box's own mounts, so a host mount could look "
            "unmounted; run it outside the box")
    verdicts = _current_verdicts(min_age * 60)
    assert verdicts is not None
    verified = [verdict for verdict in verdicts if verdict.verified]
    if not apply:
        if as_json:
            landed = _stdout(_document("dry-run", min_age, verdicts, ok=True),
                             "the plan")
        else:
            lines = [*(_shown(line) for line in _plan_lines(verdicts)),
                     f"sweep-test-mounts: dry run: {len(verified)} device(s) "
                     "would be released; nothing was changed "
                     "(--apply releases them)"]
            landed = _stdout("\n".join(lines) + "\n", "the plan")
        return 0 if landed else 2
    assert log_path is not None
    if not as_json:
        # An operator who can't be shown the plan doesn't get an apply
        # either, and this is the last point where nothing has run.
        plan = "".join(_shown(line) + "\n" for line in _plan_lines(verdicts))
        if plan and not _stdout(plan, "the plan"):
            return 2
    if not verified:
        # Nothing to release needs no program and no log, and a log
        # that's a directory shouldn't fail a sweep with no work.
        if as_json:
            landed = _stdout(_document("apply", min_age, verdicts,
                                       ok=True), "the sweep document")
        else:
            landed = _stdout("sweep-test-mounts: released 0 of 0 "
                             "device(s), skipped 0; no log was "
                             "written\n", "the summary")
        return 0 if landed else 2
    programs = _programs()
    try:
        log_path.parent.mkdir(parents=True, exist_ok=True)
        handle = log_path.open("a", encoding="utf-8")
    except OSError as exc:
        raise _Refusal(
            f"cannot open the log {log_path}: {_os_error(exc)}; "
            "no device was touched") from exc
    log_lines: list[str] = []
    started = False  # an intent line landed, so a child may have run

    def log(message: str) -> None:
        nonlocal started
        stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        line = _shown(f"{stamp} {message}")
        try:
            handle.write(line + "\n")
            handle.flush()
        except OSError as exc:
            detail = ("the child it was about to record didn't run"
                      if message.startswith("intent:") else
                      "the action it records may already have run")
            raise _Refusal(
                f"cannot write the log {log_path}: {_os_error(exc)}; "
                f"{detail}, and no further device is touched") from exc
        log_lines.append(line)
        if message.startswith("intent:"):
            started = True
        if not as_json and not _stdout(line + "\n", "a log line"):
            raise _Refusal("the plan's progress can't be written, so no "
                           "further device is touched", 2)

    released = skipped = 0
    stopped_at: str | None = None
    error: str | None = None
    error_code = 1
    current: str | None = None
    try:
        for verdict in verified:
            current = verdict.device.name
            # Tests start all the time, and a loop number can be reused:
            # prove each device again, and require the device the plan
            # showed, immediately before touching it. Release then
            # keeps proving identity before every command.
            fresh, why = recheck(current, min_age * 60)
            if fresh is None or not fresh.verified:
                reason = why if fresh is None else fresh.refusal
                log(f"skip {current} -- proof no longer holds: {reason}")
                skipped += 1
                continue
            if fresh.device.backing != verdict.device.backing \
                    or fresh.root != verdict.root \
                    or Counter(fresh.device.mount_points) \
                    - Counter(verdict.device.mount_points):
                log(f"skip {current} -- the device changed since the "
                    "plan, so this sweep never showed it")
                skipped += 1
                continue
            # A subset isn't a change, but it is a gap in the record:
            # the recheck's verdict no longer carries those copies, so
            # release can't account for them, and commanding them
            # anyway would use proofs the recheck never made. One
            # fresh look says what stands at each such point now.
            missing = (Counter(verdict.device.mount_points)
                       - Counter(fresh.device.mount_points))
            if missing:
                _devices, now_mounted = _live_tables()
                for point in sorted(missing,
                                    key=lambda item: (-len(item), item)):
                    log(_missing_copies(current, point, missing[point],
                                        "at the recheck", now_mounted))
            outcome = release(fresh, _run_command, log, _live_tables,
                              programs)
            if outcome == "gone":
                log(f"skip {current} -- already gone before this "
                    "sweep touched it, so it released nothing")
                skipped += 1
                continue
            if outcome != "released":
                log(f"stop: releasing {current} failed; no further "
                    "device is touched")
                stopped_at = current
                break
            released += 1
    except _Refusal as exc:
        # A table that stops being readable partway through used to
        # produce only an error document, with no count of what was
        # already released and no mention of the log recording it.
        error, error_code, stopped_at = str(exc), exc.exit_code, current
    except KeyboardInterrupt:
        # An interrupt in a recheck ran no child at all, where the old
        # wording pointed at an intent line before each child over a
        # file that may not hold a line from this run.
        record = (
            f"{log_path} holds an intent line before each child this "
            "run started and its outcome after each that finished, but "
            "a root child may have kept running after the interrupt"
            if started else
            f"{log_path} holds no intent line from this run, because "
            "no child had started")
        raise _Refusal(
            f"interrupted, so there's no verdict; released {released}, "
            f"skipped {skipped}; {record}, so read it and the live "
            "tables before you retry", 130)
    finally:
        try:
            handle.close()
        except OSError:
            pass  # every line flushed as it was written; see log()
    if error is not None:
        # Progress first, so bounding a long refusal can't cut the
        # counts or the log path off the end of it.
        error = (f"released {released}, skipped {skipped}"
                 + (f", stopped at {stopped_at}" if stopped_at else "")
                 + f"; log {log_path}: {error}")
        _stderr(f"sweep-test-mounts: {_refusal_text(error)}\n")
    if as_json:
        landed = _stdout(_document(
            "apply", min_age, verdicts,
            ok=stopped_at is None and error is None,
            released=released, skipped=skipped, stopped_at=stopped_at,
            log=str(log_path), log_lines=log_lines, error=error),
            "the sweep document")
        if not landed:
            return 2
    else:
        shown_log = _shown(str(log_path))
        summary = (
            f"sweep-test-mounts: released {released}, skipped {skipped}, "
            f"stopped at {stopped_at}; log {shown_log}\n"
            if stopped_at is not None else
            f"sweep-test-mounts: released {released} of {len(verified)} "
            f"device(s), skipped {skipped}; log {shown_log}\n")
        if not _stdout(summary, "the summary"):
            return 2
    if error is not None:
        return error_code
    return 1 if stopped_at is not None else 0


def _self_test(as_json: bool = False) -> int:
    # /data/tmpvol isn't a temporary directory here, as it won't be on
    # a real host: it's the volume behind a bind mount, and putting it
    # in the list used to mask that the proofs never looked at it.
    temps = ["/tmp"]
    mounted_dead = "/tmp/tmpdeadroot/project/worktrees/slot01"
    devices = {
        "/dev/loop1": Device("/dev/loop1", "/tmpdeadroot/project/worktrees/slot-images/agent/slot01/slot.img (deleted)",
                             [mounted_dead, "/data/tmpvol/tmpdeadroot/project/worktrees/slot01"]),
        "/dev/loop2": Device("/dev/loop2", "/tmp/tmpliveroot/project/worktrees/slot-images/agent/slot01/slot.img",
                             ["/tmp/tmpliveroot/project/worktrees/slot01"]),
        "/dev/loop3": Device("/dev/loop3", "/tmp/probe894-abcdefgh/project/worktrees/slot-images/a/s/slot.img",
                             ["/tmp/probe894-abcdefgh/project/worktrees/s"]),
        "/dev/loop4": Device("/dev/loop4", "/home/user/work/worktrees/slot-images/agent/real/slot.img",
                             ["/home/user/work/worktrees/slots/real"]),
        "/dev/loop5": Device("/dev/loop5", "/tmp/tmpfreshroo/project/worktrees/slot-images/a/s/slot.img",
                             ["/tmp/tmpfreshroo/project/worktrees/s"]),
        "/dev/loop8": Device("/dev/loop8", "/pytest-of-u/garbage-1a2b/test_x0/project/worktrees/slot-images/a/s/slot.img (deleted)",
                             ["/tmp/pytest-of-u/garbage-1a2b/test_x0/project/worktrees/s",
                              "/data/tmpvol/pytest-of-u/garbage-1a2b/test_x0/project/worktrees/s"]),
        "/dev/loop6": Device("/dev/loop6", "/home/user/elsewhere.img",
                             ["/tmp/tmpforeign1/project/worktrees/s"]),
    }
    ages = {"/tmp/tmpdeadroot": 7200.0, "/data/tmpvol/tmpdeadroot": 7200.0,
            "/tmp/tmpliveroot": 7200.0, "/tmp/tmpfreshroo": 60.0,
            "/tmp/tmpforeign1": 7200.0, "/tmp/pytest-of-u/garbage-1a2b": 60.0,
            "/data/tmpvol/pytest-of-u/garbage-1a2b": 60.0}
    users: dict[str, list[int]] = {root: [] for root in ages}
    users["/tmp/tmpliveroot"] = [4242]
    assert test_root("/tmp/pytest-of-u/garbage-1a2b-3c/test_x0/project", temps) == "/tmp/pytest-of-u/garbage-1a2b-3c"
    assert test_root("/tmp/pytest-of-u/pytest-17/test_x0", temps) == "/tmp/pytest-of-u/pytest-17"
    assert test_root("/tmp/pytest-of-u/pytest-current/test_x0", temps) is None
    verdicts = {v.device.name: v for v in classify(devices, temps, users, ages, 3600.0)}
    assert "/dev/loop4" not in verdicts, "a device outside temporary directories was considered"
    assert verdicts["/dev/loop1"].verified, verdicts["/dev/loop1"]
    assert verdicts["/dev/loop8"].verified, verdicts["/dev/loop8"]
    assert any(proof.startswith("inside test root /tmp/pytest-of-u/garbage-1a2b")
               for proof in verdicts["/dev/loop8"].proofs)
    assert verdicts["/dev/loop1"].roots == ["/tmp/tmpdeadroot", "/data/tmpvol/tmpdeadroot"]
    assert "pytest renamed the session to garbage-* for deletion" in verdicts["/dev/loop8"].proofs
    assert "in use" in (verdicts["/dev/loop2"].refusal or ""), verdicts["/dev/loop2"]
    assert "not inside a test's temporary root" in (verdicts["/dev/loop3"].refusal or "")
    assert "min ago" in (verdicts["/dev/loop5"].refusal or ""), verdicts["/dev/loop5"]
    assert "neither deleted nor carrying" in (verdicts["/dev/loop6"].refusal or "")
    # Release acts on the verified device alone, one command per mount
    # copy, then detaches it. Every command is absolute, and an intent
    # line stands in the log before each child runs.
    commands: list[list[str]] = []
    attached = {"/dev/loop1": devices["/dev/loop1"]}
    mounts = [_Mount(point, "/dev/loop1")
              for point in devices["/dev/loop1"].mount_points]

    def run(command: list[str]) -> _Done:
        commands.append(command)
        if command[2].endswith("umount"):
            mounts.remove(_Mount(command[-1], "/dev/loop1"))
        else:
            attached.pop(command[-1])
        return _Done(0, "")

    logged: list[str] = []
    programs = _Programs("/usr/bin/sudo", "/usr/bin/umount",
                         "/usr/sbin/losetup")
    assert release(verdicts["/dev/loop1"], run, logged.append,
                   lambda: (dict(attached), list(mounts)),
                   programs) == "released"
    assert [command[2] for command in commands] == \
        ["/usr/bin/umount", "/usr/bin/umount", "/usr/sbin/losetup"], commands
    assert all(command[:2] == ["/usr/bin/sudo", "-n"] for command in commands)
    assert [line.startswith("intent:") for line in logged] == \
        [True, False, True, False, True, False], logged
    assert all("backing file deleted" in line for line in logged), logged
    # Real mountinfo lines: an escaped space, and the separator before the source.
    sys_block = Path(tempfile.mkdtemp(prefix="sweep-test-mounts-self-test-"))
    try:
        (sys_block / "loop7" / "loop").mkdir(parents=True)
        (sys_block / "loop7" / "loop" / "backing_file").write_text("/tmp/tmpabcdefgh/x.img\n")
        info = ("36 25 7:7 / /tmp/tmpabcdefgh/project/worktrees/a\\040b rw - ext4 /dev/loop7 rw\n"
                "37 25 8:1 / /home rw - ext4 /dev/sda1 rw\n")
        parsed = loop_devices(info, sys_block)
        assert parsed["/dev/loop7"].mount_points == ["/tmp/tmpabcdefgh/project/worktrees/a b"]
    finally:
        import shutil
        shutil.rmtree(sys_block)
    if as_json:
        document = {"schema": "sweep-test-mounts-self-test/v1", "ok": True}
        landed = _stdout(json.dumps(document, sort_keys=True) + "\n",
                         "the self-test document")
    else:
        landed = _stdout("sweep_test_mounts --self-test: PASSED\n",
                         "the self-test verdict")
    return 0 if landed else 2


if __name__ == "__main__":
    sys.exit(main())
