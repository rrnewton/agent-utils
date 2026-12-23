#!/usr/bin/env python3
"""Per-owner sparse ext4 images with fail-closed mount identity (#3111).

Use the fuse2fs built by ``rs/farmd/build-fuse2fs.sh``. Admission is a
check, not a reservation, so callers serialize it with allocation.

``mount`` creates the image where none stands -- sparse, mode 0600,
formatted by mkfs.ext4, published by rename and never reformatted where
one exists -- then proves the mount before work can use it: a changed
device, this image in the mount table, sized capacity and a truncation
probe, detaching again wherever a proof fails. ``doctor`` is the row on
its own, ``admit`` checks image space and a host disk floor together,
and ``unmount`` refuses anything that isn't this image and verifies the
image is gone afterwards. There's no plain-directory fallback.

The bare row and the legacy refusal are the shapes callers already read,
so neither moves, and a default unmount stays silent. ``--json`` names
the answer ``host-image/v1``, with the same row beside the command, and
it answers every refusal with one ``host-image-error/v1`` document
carrying the same words stderr got. Children never inherit a stream:
fuse2fs, mkfs.ext4 and fusermount are drained as bytes with only their
opening kept, because all three chat on stdout and a caller parsing it
shouldn't have to find the document behind their chatter.

The whole line is judged before anything writes, runs or locks. A flag
the command doesn't take, an empty name, a byte count no file system
carries, a corrupt or wrong-sized image, a mount point or ancestor
that isn't a directory, a lock that isn't a regular file and an image
still in use all refuse with the tree exactly as it stood and the fuse
binary never started, and the same checks run again under the lock,
where cooperating operations can't move the world between the two
reads. Only absolute PATH entries can supply fusermount, since an
empty or relative one names wherever the caller happened to stand,
with the platform default standing in only where PATH is unset.

Mount and unmount refuse a coordinator box by name. A child started
there mounts in the box's own namespace, while the proof reads the
host's table through the user manager and that table caches while
nothing in slotimage changes it -- and this script runs fuse2fs and
fusermount itself, so nothing ever forgot it. Routing the children
the way slotimage does is bigger work for #3111 host-storage-images;
doctor and admit stay available there, judging a fresh table.
"""
from __future__ import annotations

import argparse
import dataclasses
import fcntl
import json
import os
import re
import signal
import stat
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path
from typing import NoReturn, TextIO

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "py"))
from wrkslots import slotimage  # noqa: E402

MIN_BYTES = 64 * 1024 * 1024
# A file size, a request and a floor are all off_t-shaped; Python parses
# a 4,000-digit spelling happily, and truncate used to raise over one.
MAX_BYTES = (1 << 63) - 1
MAX_REFUSAL = 500
VERSION_TIMEOUT_SECONDS = 10.0
FUSERMOUNT_TIMEOUT_SECONDS = 10.0
MOUNT_TIMEOUT_SECONDS = 30.0
MKFS_TIMEOUT_SECONDS = 120.0
_DETAIL = 200
_RETAINED = 8192
_COMMAND_FLAGS: dict[str, tuple[str, ...]] = {
    "mount": ("size_bytes", "fuse2fs"),
    "doctor": (),
    "admit": ("request_bytes", "host_floor_bytes"),
    "unmount": (),
}
_FLAG_SPELLINGS = (
    ("size_bytes", "--size-bytes"),
    ("fuse2fs", "--fuse2fs"),
    ("request_bytes", "--request-bytes"),
    ("host_floor_bytes", "--host-floor-bytes"),
)


class _Refusal(Exception):
    """A refusal after the parser finished: one message, one exit."""

    def __init__(self, message: str, exit_code: int = 3) -> None:
        super().__init__(message)
        self.exit_code = exit_code


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Arguments, paths and child output reach here, and a byte that isn't
    UTF-8 arrives surrogateescaped, which no strict JSON caller can read
    back. Literal text that already spells one of this helper's escapes
    gets its backslash escaped in turn, so a raw byte and the six
    characters naming it never publish as one owner or one path. Showing
    isn't idempotent, so a string is shown once, at the publishing edge.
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


def _quoted(text: str) -> str:
    """``text`` in quotes for a reason, its raw bytes still raw, so the
    showing at the publishing edge remains the only one."""
    quoted: list[str] = []
    for char in text:
        if char in "\\'":
            quoted.append("\\" + char)
        elif char in "\n\r\t":
            quoted.append({"\n": "\\n", "\r": "\\r", "\t": "\\t"}[char])
        elif char.isprintable() or 0xD800 <= ord(char) <= 0xDFFF:
            quoted.append(char)
        elif ord(char) < 0x100:
            quoted.append(f"\\x{ord(char):02x}")
        elif ord(char) < 0x10000:
            quoted.append(f"\\u{ord(char):04x}")
        else:
            quoted.append(f"\\U{ord(char):08x}")
    return "'" + "".join(quoted) + "'"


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
    """Best effort: a stderr that can't be written doesn't move an exit
    the product already earned, in either direction."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"host-image: cannot write {what} to stdout: "
            f"{_os_error(failure)}\n")
    return False


def _refusal_text(message: str) -> str:
    """A refusal as every stream carries it: shown once, then bounded,
    so a very long path or a child's own words can't size it."""
    shown = _shown(message)
    return shown if len(shown) <= MAX_REFUSAL else shown[:MAX_REFUSAL - 3] + "..."


def _error(shown: str, exit_code: int) -> bool:
    document = {"schema": "host-image-error/v1", "message": shown,
                "exit_code": exit_code}
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool, exit_code: int = 3) -> int:
    text = _refusal_text(message)
    if as_json:
        written = _error(text, exit_code)
        _stderr(f"host-image: {text}\n")
    else:
        # The legacy refusal, byte for byte: a caller that never passes
        # the flag reads the document it always read, and nothing else.
        written = _stdout(json.dumps({"ok": False, "refusal": text}) + "\n",
                          "the refusal")
    return exit_code if written else 2


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--owner=--json`` stays an owner and ``--json=1`` stays a usage
    error.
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
        # Argparse sets the namespace as it walks the line, and it only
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


def _int_arg(value: str) -> int:
    try:
        return int(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"invalid int value: {_quoted(value)}") from None


@dataclasses.dataclass
class _Done:
    code: int | None  # None: the timeout ended it
    stdout: str
    stderr: str


def _end_group(child: subprocess.Popen[bytes]) -> None:
    try:
        if hasattr(os, "killpg"):
            os.killpg(child.pid, signal.SIGKILL)
        else:
            child.kill()
    except (ProcessLookupError, PermissionError, OSError):
        child.kill()


def _run_child(command: list[str], timeout: float) -> _Done:
    """One child, its streams drained as bytes, ended whole at ``timeout``.

    Only the opening of each stream is kept, so a chatty or corrupt child
    can't sit in memory or size a refusal, and a byte that isn't UTF-8
    arrives surrogateescaped rather than raising where text mode did. A
    raise from the spawn itself is the caller's to name.
    """
    child = subprocess.Popen(
        command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, bufsize=0,
        start_new_session=hasattr(os, "killpg"))
    kept: list[bytearray] = [bytearray(), bytearray()]

    def drain(stream: object, opening: bytearray) -> None:
        descriptor = stream.fileno()  # type: ignore[attr-defined]
        try:
            while True:
                data = os.read(descriptor, 65536)
                if not data:
                    return
                if len(opening) < _RETAINED:
                    opening.extend(data[:_RETAINED - len(opening)])
        except OSError:
            return

    threads = [threading.Thread(target=drain, args=(stream, opening),
                                daemon=True)
               for stream, opening in zip((child.stdout, child.stderr), kept,
                                          strict=True)
               if stream is not None]
    for thread in threads:
        thread.start()
    deadline = time.monotonic() + timeout
    timed_out = False
    try:
        while True:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                timed_out = child.poll() is None or any(
                    thread.is_alive() for thread in threads)
                break
            try:
                child.wait(timeout=min(remaining, 3600.0))
            except subprocess.TimeoutExpired:
                continue
            if not any(thread.is_alive() for thread in threads):
                break
            # The child is gone and something still holds a pipe. That
            # something gets the rest of the timeout, not forever.
            for thread in threads:
                thread.join(timeout=max(0.0, min(
                    deadline - time.monotonic(), 3600.0)))
            timed_out = any(thread.is_alive() for thread in threads)
            break
    except KeyboardInterrupt:
        _end_group(child)
        child.wait()
        raise
    if timed_out or child.poll() is None:
        _end_group(child)
    code = child.wait()
    for thread in threads:
        # A process that escaped the group can hold a pipe past every
        # bound here; the threads are daemons, so it can't hold us.
        thread.join(timeout=1.0)
    return _Done(None if timed_out else code,
                 bytes(kept[0]).decode("utf-8", "surrogateescape"),
                 bytes(kept[1]).decode("utf-8", "surrogateescape"))


def _child_words(done: _Done) -> str:
    """The child's own words for a refusal: stderr first, bounded, and
    on one line, since the refusal itself is one document."""
    words = " ".join((done.stderr.strip() or done.stdout.strip()).split())
    return f": {words[:_DETAIL]}" if words else ""


def _program(name: str) -> str | None:
    """``name`` from an absolute PATH entry, or None.

    An empty or relative entry names wherever the caller stands, and
    shutil.which happily returns a fusermount planted there, which isn't
    a program this script should detach a writer's image with. An unset
    PATH takes the default ``shutil.which`` would use, the way
    ``dagrun.pid_namespace`` settled it: ``confstr(CS_PATH)``, then
    ``os.defpath``, so a unit or a timer that doesn't set PATH still
    finds the system fusermount. A PATH set empty finds nothing.
    """
    raw = os.environ.get("PATH")
    if raw is None:
        try:
            raw = os.confstr("CS_PATH") or os.defpath
        except (AttributeError, OSError, ValueError):
            raw = os.defpath
    for entry in raw.split(os.pathsep):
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


@dataclasses.dataclass
class ImageRow:
    owner: str
    image: str
    mount: str
    present: bool = False
    physical_bound: bool = False
    mount_state: str = "absent"
    mount_detail: str = ""
    apparent_bytes: int = 0
    allocated_bytes: int = 0
    capacity_bytes: int = 0
    available_bytes: int = 0
    host_available_bytes: int | None = None
    host_ancestor: str = ""


def _stat(path: Path, what: str) -> os.stat_result | None:
    """A stat, None where nothing stands, and a refusal for the rest: an
    image nobody can read isn't an absent one, and exists() couldn't
    tell those apart."""
    try:
        return path.stat()
    except (FileNotFoundError, NotADirectoryError):
        return None
    except OSError as exc:
        raise _Refusal(f"cannot read {what} {path}: {_os_error(exc)}") from exc


def _mount_state(image: Path, mount: Path) -> tuple[str, str]:
    """The state from a table read fresh, never the cached host table.

    slotimage caches the host table it reads through the user manager
    in a coordinator box and forgets it only inside its own host
    operations, which this script never runs: its children are its own.
    Every read here therefore asks for a fresh table, which costs
    nothing outside such a box, where nothing caches in the first place.
    """
    try:
        return slotimage.mount_state(
            image, mount, slotimage.verification_table(fresh=True))
    except (OSError, slotimage.ImageError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        raise _Refusal(f"cannot read the mount state for {mount}: {reason}") from exc


def _check_not_coordinator_box(command: str) -> None:
    """Refuse mount and unmount in a coordinator box, before anything runs.

    A fresh table isn't sufficient there on its own: the child would
    still run in the box's own mount namespace while the table describes
    the host's, which is why slotimage routes its own mounts through the
    user manager. Refusing by name is the honest small answer, and
    routing these children the same way belongs to #3111
    host-storage-images. A slot box
    doesn't move, because its child and its table share one namespace
    and the proof can see what the child did.
    """
    if slotimage.box_kind() == "coordinator":
        raise _Refusal(
            f"{command} can't run in a coordinator box: its child would "
            "act in the box's own mount namespace while the proof reads "
            "the host's mount table, so run it outside the box; doctor "
            "and admit still read a fresh host table there")


def _fuse_servers(image: Path) -> list[int]:
    try:
        return slotimage.fuse_servers(image)
    except (OSError, slotimage.ImageError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        raise _Refusal(f"cannot read the fuse servers for {image}: {reason}") from exc


def _statvfs(path: Path, what: str) -> os.statvfs_result:
    try:
        return os.statvfs(path)
    except OSError as exc:
        raise _Refusal(f"cannot read {what} {path}: {_os_error(exc)}") from exc


def _device(path: Path) -> int:
    found = _stat(path, "the mount point")
    if found is None:
        raise _Refusal(f"the mount point went away: {path}")
    return found.st_dev


def probe_truncate(directory: Path) -> None:
    path = directory / f".host-image-trunc-{uuid.uuid4()}"
    created = False
    try:
        with open(path, "xb") as f:
            created = True
            f.write(bytes(i % 251 for i in range(100_000)))
            f.flush(); os.fsync(f.fileno())
        want = bytes(255 - i % 251 for i in range(1_000))
        with open(path, "wb") as f:
            f.write(want); f.flush(); os.fsync(f.fileno())
        if path.read_bytes() != want:
            raise RuntimeError("fuse filesystem ignores O_TRUNC")
    finally:
        if created:
            path.unlink(missing_ok=True)


def image_row(owner: str, image: Path, mount: Path) -> ImageRow:
    row = ImageRow(owner, str(image), str(mount))
    found = _stat(image, "the image")
    if found is not None:
        row.present = True
        row.apparent_bytes = found.st_size
        row.allocated_bytes = found.st_blocks * 512
        if _stat(mount, "the mount point") is not None:
            row.mount_state, row.mount_detail = _mount_state(image, mount)
            if row.mount_state == "fuse":
                vfs = _statvfs(mount, "the mounted image")
                row.capacity_bytes = vfs.f_blocks * vfs.f_frsize
                row.available_bytes = vfs.f_bavail * vfs.f_frsize
                row.physical_bound = 0 < row.capacity_bytes \
                    <= row.apparent_bytes + 1024 * 1024
    ancestor = image.parent
    while _stat(ancestor, "the image's ancestor") is None \
            and ancestor != ancestor.parent:
        ancestor = ancestor.parent
    if _stat(ancestor, "the image's ancestor") is not None:
        row.host_ancestor = str(ancestor)
        vfs = _statvfs(ancestor, "the image's ancestor")
        row.host_available_bytes = vfs.f_bavail * vfs.f_frsize
    return row


def _published(row: ImageRow) -> dict[str, object]:
    return {key: _shown(value) if isinstance(value, str) else value
            for key, value in dataclasses.asdict(row).items()}


def admit(row: ImageRow, request: int, floor: int) -> str | None:
    if request <= 0 or floor < 0:
        return "request must be positive and floor non-negative"
    if not row.physical_bound:
        return "storage isn't this image mounted as a physical bound"
    if request > row.available_bytes:
        return "request exceeds image available bytes"
    if row.host_available_bytes is None or row.host_available_bytes - request < floor:
        return "request would cross the host disk floor"
    return None


def ext4_magic(image: Path) -> bool:
    try:
        with open(image, "rb") as f:
            f.seek(1080)
            return f.read(2) == b"\x53\xef"
    except OSError as exc:
        raise _Refusal(f"cannot read the image {image}: {_os_error(exc)}") from exc


def _lock_path(image: Path) -> Path:
    return image.with_suffix(image.suffix + ".lock")


def _check_lock(image: Path) -> None:
    """The lock, where one stands, has to be a regular file: opening a
    directory traced back, and opening a symlink locked whatever it
    pointed at and created it where it was missing."""
    path = _lock_path(image)
    try:
        found = path.lstat()
    except (FileNotFoundError, NotADirectoryError):
        return
    except OSError as exc:
        raise _Refusal(f"cannot read the image lock {path}: {_os_error(exc)}") from exc
    if not stat.S_ISREG(found.st_mode):
        raise _Refusal(f"the image lock isn't a regular file: {path}")


def _take_lock(image: Path) -> int:
    _check_lock(image)
    path = _lock_path(image)
    try:
        fd = os.open(path, os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0),
                     0o600)
    except OSError as exc:
        raise _Refusal(f"cannot open the image lock {path}: {_os_error(exc)}") from exc
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError as exc:
        os.close(fd)
        raise _Refusal("another host-image operation holds this image") from exc
    except OSError as exc:
        os.close(fd)
        raise _Refusal(f"cannot lock {path}: {_os_error(exc)}") from exc
    return fd


def _fusermount() -> str:
    found = _program("fusermount3") or _program("fusermount")
    if found is None:
        raise _Refusal("no fusermount on an absolute PATH entry")
    return found


def _standing(path: Path, what: str) -> os.stat_result | None:
    """An lstat, None where nothing stands, and a refusal for the rest.

    Lstat rather than stat, because a link standing where a directory
    has to isn't an absence: a dangling one stats as missing, so a walk
    that believed the stat would step over it and let the mkdir find it
    after the fuse binary ran.
    """
    try:
        return path.lstat()
    except (FileNotFoundError, NotADirectoryError):
        return None
    except OSError as exc:
        raise _Refusal(f"cannot read {what} {path}: {_os_error(exc)}") from exc


def _is_directory(path: Path, what: str, found: os.stat_result) -> bool:
    if stat.S_ISLNK(found.st_mode):
        followed = _stat(path, what)
        return followed is not None and stat.S_ISDIR(followed.st_mode)
    return stat.S_ISDIR(found.st_mode)


def _check_ancestors(start: Path, whose: str) -> None:
    """The nearest path standing at or above ``start`` has to be a
    directory, for the image and the mount point alike.

    A path under a file looks absent, because the stat of it answers
    NotADirectoryError, so judging the path alone passed a mount whose
    ancestor was a file and left the refusal to the mkdir -- after
    ``fuse2fs -V`` had run and the image parent and lock existed. The
    walk upward is what finds that file.
    """
    ancestor = start
    while True:
        found = _standing(ancestor, f"{whose} ancestor")
        if found is not None or ancestor == ancestor.parent:
            break
        ancestor = ancestor.parent
    if found is not None and not _is_directory(ancestor, f"{whose} ancestor", found):
        raise _Refusal(f"{whose} ancestor isn't a directory: {ancestor}")


def _check_mountable(image: Path, mount: Path, size: int) -> bool:
    """Everything a mount can judge without writing; True where the image
    already stands. It runs before the fuse binary starts and again under
    the lock, so neither a corrupt image nor a cooperating operation that
    moved first costs a directory."""
    _check_ancestors(image.parent, "the image's")
    found = _standing(mount, "the mount point")
    if found is not None:
        if not _is_directory(mount, "the mount point", found):
            raise _Refusal(f"the mount point isn't a directory: {mount}")
    else:
        _check_ancestors(mount.parent, "the mount point's")
    _check_lock(image)
    existing = _stat(image, "the image")
    if existing is not None:
        if not stat.S_ISREG(existing.st_mode):
            raise _Refusal(f"the existing image isn't a regular file: {image}")
        if not ext4_magic(image):
            raise _Refusal("existing image has no ext4 magic; "
                           "refusing to reformat it")
        if existing.st_size != size:
            raise _Refusal("existing image size differs; migration owns resizing")
    state, detail = _mount_state(image, mount)
    if state != "absent":
        raise _Refusal(f"image or mount is already in use: {state}: {detail}")
    servers = _fuse_servers(image)
    if servers:
        raise _Refusal("image or mount is already in use: fuse2fs "
                       f"({', '.join(map(str, servers))}) still serves it")
    return existing is not None


def _checked_fuse(value: str | None) -> Path:
    message = ("fuse2fs must name the absolute pinned executable from "
               "rs/farmd/build-fuse2fs.sh; no PATH fallback")
    if value is None:
        raise _Refusal(message)
    fuse = _path("--fuse2fs", value)
    if not Path(value).expanduser().is_absolute():
        raise _Refusal(message)
    found = _stat(fuse, "fuse2fs")
    if found is None or not stat.S_ISREG(found.st_mode) \
            or not os.access(fuse, os.X_OK):
        raise _Refusal(message)
    return fuse


def _checked_version(fuse: Path) -> None:
    """The pinned version, read the way fuse2fs prints it: its own line
    starts a line on stderr, libfuse's lines stand on stdout, and prose
    carrying the words or a run that failed proves nothing."""
    message = "fuse2fs must be 1.47.4 or newer from rs/farmd/build-fuse2fs.sh"
    try:
        done = _run_child([str(fuse), "-V"], VERSION_TIMEOUT_SECONDS)
    except OSError as exc:
        raise _Refusal(f"{message}: cannot run it: {_os_error(exc)}") from exc
    if done.code is None:
        raise _Refusal(f"{message}: -V timed out")
    if done.code != 0:
        raise _Refusal(f"{message}: -V exited {done.code}{_child_words(done)}")
    pattern = re.compile(r"^fuse2fs (\d{1,9})\.(\d{1,9})\.(\d{1,9})\b", re.M)
    match = pattern.search(done.stderr) or pattern.search(done.stdout)
    if match is None or tuple(map(int, match.groups())) < (1, 47, 4):
        raise _Refusal(message)


def _mkfs() -> str:
    pinned = Path("/usr/sbin/mkfs.ext4")
    try:
        found = pinned.stat()
    except OSError:
        found = None
    if found is not None and stat.S_ISREG(found.st_mode) \
            and os.access(pinned, os.X_OK):
        return str(pinned)
    found_program = _program("mkfs.ext4")
    if found_program is None:
        raise _Refusal("no mkfs.ext4 to format a new image with")
    return found_program


def _create_image(image: Path, size: int, mkfs: str) -> None:
    tmp = image.with_name(image.name + f".tmp-{uuid.uuid4()}")
    try:
        with open(tmp, "xb") as f:
            f.truncate(size)
        os.chmod(tmp, 0o600)
        try:
            done = _run_child([mkfs, "-q", "-F", "-m", "0", str(tmp)],
                              MKFS_TIMEOUT_SECONDS)
        except OSError as exc:
            raise _Refusal(f"mkfs.ext4 couldn't format the image: "
                           f"{_os_error(exc)}") from exc
        if done.code is None:
            raise _Refusal("mkfs.ext4 timed out; no image was published")
        if done.code != 0:
            raise _Refusal(f"mkfs.ext4 couldn't format the image "
                           f"(exit {done.code}){_child_words(done)}")
        os.replace(tmp, image)
    except _Refusal:
        raise
    except (OSError, OverflowError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        raise _Refusal(f"cannot create the image {image}: {reason}") from exc
    finally:
        try:
            tmp.unlink(missing_ok=True)
        except OSError:
            pass


def _detach(image: Path, mount: Path, fusermount: str) -> str:
    """Detach a mount whose proof failed; the suffix says where it stands."""
    try:
        if _mount_state(image, mount)[0] != "fuse":
            return ""
        done = _run_child([fusermount, "-uz", str(mount)],
                          FUSERMOUNT_TIMEOUT_SECONDS)
        ok = done.code == 0 and _mount_state(image, mount)[0] != "fuse"
    except (_Refusal, OSError):
        ok = False
    return "" if ok else "; mount wouldn't detach, left for the operator"


def _mkdir(path: Path, what: str) -> None:
    try:
        path.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise _Refusal(f"cannot create {what} {path}: {_os_error(exc)}") from exc


def _mount(owner: str, image: Path, mount: Path, size: int,
           fuse_value: str | None) -> ImageRow:
    _check_not_coordinator_box("mount")
    fusermount = _fusermount()
    fuse = _checked_fuse(fuse_value)
    existing = _check_mountable(image, mount, size)
    _checked_version(fuse)
    mkfs = None if existing else _mkfs()
    _mkdir(image.parent, "the image's parent")
    fd = _take_lock(image)
    try:
        existing = _check_mountable(image, mount, size)
        if not existing and mkfs is None:
            mkfs = _mkfs()
        _mkdir(mount, "the mount point")
        if not existing:
            assert mkfs is not None
            _create_image(image, size, mkfs)
        before = _device(mount)
        failure: str | None = None
        row: ImageRow | None = None
        try:
            try:
                done = _run_child([str(fuse), "-o", "rw,fakeroot",
                                   str(image), str(mount)],
                                  MOUNT_TIMEOUT_SECONDS)
            except OSError as exc:
                failure = f"cannot run fuse2fs: {_os_error(exc)}"
            else:
                if done.code is None:
                    failure = "fuse2fs timed out" + _child_words(done)
                elif done.code != 0:
                    failure = (f"fuse2fs mount refused (exit {done.code})"
                               + _child_words(done))
                elif _device(mount) == before:
                    failure = "mount tool mounted nothing" + _child_words(done)
                else:
                    row = image_row(owner, image, mount)
                    if not row.physical_bound:
                        failure = ("mount identity isn't this image: "
                                   f"{row.mount_state}: {row.mount_detail}")
                    else:
                        try:
                            probe_truncate(mount)
                        except (OSError, RuntimeError) as exc:
                            failure = str(exc)
        except KeyboardInterrupt:
            _detach(image, mount, fusermount)
            raise
        except _Refusal as exc:
            failure = str(exc)
        if failure is not None:
            raise _Refusal(failure + _detach(image, mount, fusermount))
        assert row is not None
        return row
    finally:
        os.close(fd)


def _unmount(owner: str, image: Path, mount: Path, as_json: bool) -> ImageRow | None:
    _check_not_coordinator_box("unmount")
    fusermount = _fusermount()
    parent = _stat(image.parent, "the image's parent")
    if parent is None:
        raise _Refusal(f"image parent doesn't exist: {image.parent}")
    if not stat.S_ISDIR(parent.st_mode):
        raise _Refusal(f"the image's parent isn't a directory: {image.parent}")
    _check_lock(image)
    state, detail = _mount_state(image, mount)
    if state != "fuse":
        raise _Refusal(f"refusing unmount: {state}: {detail}")
    fd = _take_lock(image)
    try:
        state, detail = _mount_state(image, mount)
        if state != "fuse":
            raise _Refusal(f"refusing unmount: {state}: {detail}")
        try:
            done = _run_child([fusermount, "-u", str(mount)],
                              FUSERMOUNT_TIMEOUT_SECONDS)
        except OSError as exc:
            raise _Refusal(f"cannot run fusermount: {_os_error(exc)}") from exc
        if done.code is None:
            raise _Refusal("fusermount timed out; writers keep the mount")
        if done.code != 0:
            raise _Refusal("mount is busy or wouldn't detach; writers keep it"
                           + _child_words(done))
        state, detail = _mount_state(image, mount)
        if state != "absent":
            raise _Refusal(f"fusermount said success, but this image is "
                           f"still mounted: {state}: {detail}")
        if not as_json:
            return None
        try:
            return image_row(owner, image, mount)
        except _Refusal as exc:
            raise _Refusal(f"the unmount succeeded, but the row can't be "
                           f"read: {exc}", 2) from exc
    finally:
        os.close(fd)


def _path(flag: str, value: str) -> Path:
    try:
        expanded = Path(value).expanduser()
    except RuntimeError as exc:
        raise _Refusal(f"{flag} path {value} cannot be expanded: {exc}") from exc
    try:
        return expanded.resolve()
    except (OSError, RuntimeError, ValueError) as exc:
        reason = _os_error(exc) if isinstance(exc, OSError) else str(exc)
        raise _Refusal(f"{flag} path {value} cannot be resolved: {reason}") from exc


def _bytes(flag: str, value: int) -> int:
    if value > MAX_BYTES:
        raise _Refusal(f"{flag} must not exceed {MAX_BYTES} bytes")
    return value


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="host_image.py",
        description="Per-owner sparse ext4 images with fail-closed mount\n"
                    "identity (#3111). Use the fuse2fs built by\n"
                    "rs/farmd/build-fuse2fs.sh. mount creates the image\n"
                    "where none stands and proves the mount before work\n"
                    "can use it, doctor is the row on its own, admit checks\n"
                    "image space and a host disk floor together, and\n"
                    "unmount refuses anything that isn't this image.\n"
                    "Admission is a check, never a reservation, so callers\n"
                    "serialize it with allocation.",
        epilog="The bare row, the legacy refusal and a silent default\n"
               "unmount are the shapes callers already read. --json names\n"
               "the answer host-image/v1 beside the same row, unmount\n"
               "included, and answers every refusal with one\n"
               "host-image-error/v1 document carrying the same words\n"
               "stderr got; children never inherit a stream, so stdout\n"
               "is one document whatever fuse2fs or mkfs.ext4 says.\n"
               "Mount and unmount refuse a coordinator box by name,\n"
               "because the child would act in the box's own mount\n"
               "namespace while the proof reads the host's table; run\n"
               "them outside the box. Doctor and admit still work there,\n"
               "judging a host table read fresh each time.\n"
               "Exit 0 means the command did what it said, exit 2 is a\n"
               "line the parser couldn't parse or output that can't be\n"
               "written, and exit 3 is a refusal, a flag the command\n"
               "doesn't take included. An interrupt ends the child and\n"
               "exits 130; run doctor before you retry.\n\n"
               "Examples:\n"
               "  host_image.py doctor --owner lane --image I --mount M\n"
               "  host_image.py mount --owner lane --image I --mount M \\\n"
               "      --size-bytes 68719476736 --fuse2fs /pinned/fuse2fs\n"
               "  host_image.py admit --owner lane --image I --mount M \\\n"
               "      --request-bytes 1073741824 --json\n",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    parser.add_argument("command", choices=("mount", "doctor", "admit", "unmount"),
                        help="mount proves and mounts the image, doctor reads "
                             "the row, admit checks a request against the "
                             "image and the host floor, unmount detaches "
                             "this image and verifies it's gone")
    parser.add_argument("--owner", required=True,
                        help="whose image this is; it's carried in the row "
                             "and must not be empty")
    parser.add_argument("--image", required=True,
                        help="the sparse ext4 image file; a home expands "
                             "and the path must not be empty")
    parser.add_argument("--mount", required=True,
                        help="the mount point, created by mount where none "
                             "stands; it must not overlap the image or "
                             "its lock")
    parser.add_argument("--size-bytes", type=_int_arg, default=None,
                        help=f"mount only: the image's apparent size in "
                             f"bytes, at least {MIN_BYTES} and exactly an "
                             f"existing image's size, since migration owns "
                             f"resizing")
    parser.add_argument("--fuse2fs", default=None,
                        help="mount only: the absolute pinned fuse2fs from "
                             "rs/farmd/build-fuse2fs.sh, 1.47.4 or newer; "
                             "there's no PATH fallback")
    parser.add_argument("--request-bytes", type=_int_arg, default=None,
                        help="admit only: the bytes the caller wants to "
                             "write, a positive count")
    parser.add_argument("--host-floor-bytes", type=_int_arg, default=None,
                        help="admit only: the host bytes that must stay "
                             "free afterwards (default 0)")
    parser.add_argument("--json", action="store_true",
                        help="name the answer host-image/v1, unmount "
                             "included, and answer a refusal with one "
                             "host-image-error/v1 document carrying the "
                             "same words stderr got")
    args = parser.parse_args(words)
    try:
        command = str(args.command)
        taken = _COMMAND_FLAGS[command]
        dropped = [spelling for dest, spelling in _FLAG_SPELLINGS
                   if getattr(args, dest) is not None and dest not in taken]
        if dropped:
            raise _Refusal(f"{command} doesn't take "
                           f"{', '.join(dropped)}; nothing here reads it")
        for flag, value in (("--owner", args.owner), ("--image", args.image),
                            ("--mount", args.mount),
                            ("--fuse2fs", args.fuse2fs)):
            if value == "":
                raise _Refusal(f"{flag} must not be empty")
        image, mount = _path("--image", args.image), _path("--mount", args.mount)
        if image == mount or image.is_relative_to(mount) \
                or mount.is_relative_to(image):
            raise _Refusal("image and mount paths overlap")
        lock = _lock_path(image)
        if mount == lock or mount.is_relative_to(lock):
            raise _Refusal("the mount path overlaps the image lock")
        row: ImageRow | None
        if command == "doctor":
            row = image_row(args.owner, image, mount)
        elif command == "admit":
            if args.request_bytes is None:
                raise _Refusal("admit needs --request-bytes")
            request = _bytes("--request-bytes", int(args.request_bytes))
            floor = _bytes("--host-floor-bytes",
                           int(args.host_floor_bytes or 0))
            if request <= 0 or floor < 0:
                raise _Refusal("request must be positive and floor non-negative")
            row = image_row(args.owner, image, mount)
            why = admit(row, request, floor)
            if why is not None:
                raise _Refusal(why)
        elif command == "mount":
            if args.size_bytes is None:
                raise _Refusal("mount needs --size-bytes")
            size = _bytes("--size-bytes", int(args.size_bytes))
            if size < MIN_BYTES:
                raise _Refusal(f"image under the {MIN_BYTES}-byte minimum")
            row = _mount(args.owner, image, mount, size, args.fuse2fs)
        else:
            row = _unmount(args.owner, image, mount, bool(args.json))
    except _Refusal as exc:
        return _fail(str(exc), args.json, exc.exit_code)
    except KeyboardInterrupt:
        return _fail("interrupted, so there's no verdict; a child was "
                     "ended where one was running, and the mount state "
                     "wants a doctor before you retry", args.json, 130)
    if row is None:
        return 0
    if args.json:
        document: dict[str, object] = {
            "schema": "host-image/v1", "ok": True, "command": command,
            "row": _published(row)}
        text = json.dumps(document, sort_keys=True, allow_nan=False) + "\n"
    else:
        text = json.dumps(_published(row), sort_keys=True,
                          allow_nan=False) + "\n"
    return 0 if _stdout(text, "the row") else 2


if __name__ == "__main__":
    raise SystemExit(main())
