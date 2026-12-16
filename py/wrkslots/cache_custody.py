"""Journaled slot-cache custody transfer (#3114 distributed-dag-partitioning).

This is the safe custody core the custody review asked for, and it is
deliberately not wired to reclaim or to a live Kache store. A caller
names an explicit custody store that exists for this purpose, stops
whatever builds in the slot first, and gets one proved outcome: the
exact tree that was in the slot now lives under
``<store>/objects/<sha256>``, or a named refusal with the slot left
where it was. Nothing here serves the copied tree, points a build at
it, or claims it's warm; that wiring belongs with the caller that can
show a real warm build.

The central rule is that a journal never authorises deleting whatever
happens to sit under a slot name. Every attempt that finds a journal
re-hashes the current slot and compares it with the journal before it
touches the destination or runs farmd, so a stale journal over a
recreated or changed slot refuses with everything intact. The
destination matching the journal proves nothing on its own, because
the old destination always would.

Deletion goes through a fence. After farmd has proved the slot and the
destination against the journal, the transfer re-hashes the slot,
renames it atomically to a sibling fence, hashes the fenced tree
again, and only then deletes it. A crash therefore leaves a state a
retry can finish from the proved destination, rather than a
half-deleted slot that looks exactly like a recreated one. The retry
doesn't trust the fence on the journal's old hash, though: it proves
the destination again, then proves the fence is a remainder of that
destination, so a fence that gained or changed contents after its
proof refuses with everything preserved.

The focused tests live beside this module in
`the wrkslots package`, and the tree identity is
pinned to one shared vector there and in farmd's integration test, so
the two editions can't drift quietly.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import math
import os
import re
import secrets
import stat
import subprocess
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Protocol

#: Journal schema name; farmd refuses anything else.
JOURNAL_SCHEMA = "wrkslots/cache-custody/v1"
#: farmd acceptance schema name; this module refuses anything else.
ACCEPTANCE_SCHEMA = "farmd/cache-custody-acceptance/v1"
#: Tree-identity domain separator, shared byte for byte with farmd.
_TREE_DOMAIN = b"farmd/cache-custody-tree/v1\0"
_HASH_RE = re.compile(r"[0-9a-f]{64}")
_JOURNAL_CAP = 64 * 1024
_STATES = ("staged", "accepted", "fenced", "done")


class CacheCustodyError(ValueError):
    """A custody transfer refused, with the slot or fence preserved."""


@dataclass(frozen=True)
class CacheCustody:
    """One proved (or already proved) custody transfer."""

    slot: Path
    store: Path
    sha256: str
    bytes: int
    state: str
    destination: Path
    quarantined: Path | None = None


@dataclass(frozen=True)
class _Journal:
    slot: str
    store: str
    sha256: str
    bytes: int
    state: str


@dataclass(frozen=True)
class _Entry:
    rel: bytes
    kind: bytes  # b"d", b"f" or b"l"
    mode: int
    mtime_ns: int
    size: int = 0
    target: bytes = b""
    content_sha256: str = ""
    dev: int = 0
    ino: int = 0


@dataclass(frozen=True)
class _Tree:
    sha256: str
    bytes: int
    root_mode: int
    root_mtime_ns: int
    entries: tuple[_Entry, ...]


def tree_identity(root: Path) -> tuple[str, int]:
    """The exact identity of a tree: ``(sha256, regular-file bytes)``.

    Paths (raw bytes, so a non-UTF-8 name keeps its name), kinds,
    modes, modification times, lengths, file contents and symlink
    targets all enter the hash with explicit lengths. Empty
    directories and executable bits count, symlinks hash as symlinks
    and are never followed, and unreadable entries or special files
    raise instead of vanishing. Ownership, extended attributes and
    hard-link identity aren't part of it.
    """
    tree = _scan(root)
    return tree.sha256, tree.bytes


def _scan(root: Path) -> _Tree:
    root_b = os.fsencode(root)
    try:
        root_stat = os.lstat(root_b)
    except OSError as exc:
        raise CacheCustodyError(f"cache tree {root} can't be read: {exc}") from exc
    if not stat.S_ISDIR(root_stat.st_mode):
        raise CacheCustodyError(f"cache tree {root} isn't a directory (symlinks included)")
    entries: list[_Entry] = []
    stack: list[tuple[bytes, bytes]] = [(root_b, b"")]
    while stack:
        directory, rel = stack.pop()
        try:
            with os.scandir(directory) as scan:
                children = sorted(scan, key=lambda child: child.name)
        except OSError as exc:
            raise CacheCustodyError(
                f"cache tree {root} can't be listed at {os.fsdecode(directory)}: {exc}"
            ) from exc
        for child in children:
            name = child.name  # scandir(bytes) gives raw name bytes
            child_rel = name if not rel else rel + b"/" + name
            child_path = directory + b"/" + name
            try:
                found = os.lstat(child_path)
            except OSError as exc:
                raise CacheCustodyError(f"cache tree {root} changed during the scan: {exc}") from exc
            mode = stat.S_IMODE(found.st_mode)
            if stat.S_ISDIR(found.st_mode):
                entries.append(_Entry(child_rel, b"d", mode, found.st_mtime_ns,
                                      dev=found.st_dev, ino=found.st_ino))
                stack.append((child_path, child_rel))
            elif stat.S_ISREG(found.st_mode):
                entries.append(_Entry(child_rel, b"f", mode, found.st_mtime_ns,
                                      size=found.st_size, dev=found.st_dev, ino=found.st_ino))
            elif stat.S_ISLNK(found.st_mode):
                try:
                    target = os.readlink(child_path)
                except OSError as exc:
                    raise CacheCustodyError(f"cache tree {root} changed during the scan: {exc}") from exc
                entries.append(_Entry(child_rel, b"l", mode, found.st_mtime_ns,
                                      target=target, dev=found.st_dev, ino=found.st_ino))
            else:
                raise CacheCustodyError(
                    f"cache tree {root} holds a special file at {os.fsdecode(child_rel)}; "
                    "only directories, regular files and symlinks can move"
                )
    entries.sort(key=lambda entry: entry.rel)
    digest = hashlib.sha256()
    digest.update(_TREE_DOMAIN)
    digest.update(b"root")
    digest.update(stat.S_IMODE(root_stat.st_mode).to_bytes(4, "big"))
    digest.update(root_stat.st_mtime_ns.to_bytes(8, "big", signed=True))
    total = 0
    hashed: list[_Entry] = []
    for entry in entries:
        digest.update(len(entry.rel).to_bytes(8, "big"))
        digest.update(entry.rel)
        digest.update(entry.kind)
        digest.update(entry.mode.to_bytes(4, "big"))
        digest.update(entry.mtime_ns.to_bytes(8, "big", signed=True))
        if entry.kind == b"l":
            digest.update(len(entry.target).to_bytes(8, "big"))
            digest.update(entry.target)
        elif entry.kind == b"f":
            digest.update(entry.size.to_bytes(8, "big"))
            total += entry.size
            entry = replace(
                entry, content_sha256=_hash_file(root, root_b, entry, digest),
            )
        hashed.append(entry)
    entries = hashed
    return _Tree(
        sha256=digest.hexdigest(),
        bytes=total,
        root_mode=stat.S_IMODE(root_stat.st_mode),
        root_mtime_ns=root_stat.st_mtime_ns,
        entries=tuple(entries),
    )


class _Digest(Protocol):
    def update(self, data: bytes, /) -> None: ...


def _hash_file(root: Path, root_b: bytes, entry: _Entry, digest: _Digest) -> str:
    """Hash one file into the tree digest, and return its own content hash."""
    path = root_b + b"/" + entry.rel
    read = 0
    content = hashlib.sha256()
    try:
        with open(path, "rb") as handle:
            while chunk := handle.read(128 * 1024):
                digest.update(chunk)
                content.update(chunk)
                read += len(chunk)
        after = os.lstat(path)
    except OSError as exc:
        raise CacheCustodyError(
            f"cache tree {root} file {os.fsdecode(entry.rel)} can't be read: {exc}"
        ) from exc
    if (
        read != entry.size
        or after.st_size != entry.size
        or after.st_mtime_ns != entry.mtime_ns
        or stat.S_IMODE(after.st_mode) != entry.mode
        or (after.st_dev, after.st_ino) != (entry.dev, entry.ino)
    ):
        raise CacheCustodyError(
            f"cache tree {root} file {os.fsdecode(entry.rel)} changed while it was hashed; "
            "stop the slot's builds and retry"
        )
    return content.hexdigest()


def _fsync_dir(path: Path) -> None:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


@contextmanager
def _locked(path: Path, what: str) -> Iterator[None]:
    """One non-blocking exclusive lock, so a second transfer says busy.

    Waiting would hide which transfer owns the slot, and custody is
    rare enough that the caller can retry on the named refusal.
    """
    try:
        fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    except OSError as exc:
        raise CacheCustodyError(f"cache custody {what} lock {path} can't open: {exc}") from exc
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise CacheCustodyError(
                f"cache custody is busy: another transfer holds the {what} lock {path}"
            ) from exc
        yield
    finally:
        os.close(fd)


def _write_journal(path: Path, journal: _Journal) -> None:
    """Write the journal atomically and durably, never in place."""
    data = json.dumps(
        {
            "schema": JOURNAL_SCHEMA,
            "slot": journal.slot,
            "store": journal.store,
            "sha256": journal.sha256,
            "bytes": journal.bytes,
            "state": journal.state,
        },
        sort_keys=True,
    ).encode() + b"\n"
    tmp = path.with_name(f".{path.name}.tmp-{os.getpid()}-{secrets.token_hex(8)}")
    try:
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            os.write(fd, data)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, path)
        _fsync_dir(path.parent)
    except OSError as exc:
        tmp.unlink(missing_ok=True)
        raise CacheCustodyError(f"cache custody journal {path} can't be written: {exc}") from exc


def _read_journal(path: Path) -> _Journal:
    """Read a journal strictly; torn or crafted state refuses by name."""
    try:
        found = os.lstat(path)
        if not stat.S_ISREG(found.st_mode) or found.st_size > _JOURNAL_CAP:
            raise CacheCustodyError(f"cache custody journal {path} isn't a small regular file")
        raw = path.read_bytes()
    except OSError as exc:
        raise CacheCustodyError(f"cache custody journal {path} can't be read: {exc}") from exc
    try:
        data = json.loads(raw.decode())
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise CacheCustodyError(
            f"cache custody journal {path} is torn or corrupt ({exc}); "
            "nothing was touched, and it needs an operator's eye"
        ) from exc
    if not isinstance(data, dict) or set(data) != {
        "schema", "slot", "store", "sha256", "bytes", "state",
    }:
        raise CacheCustodyError(f"cache custody journal {path} hasn't the v1 shape")
    if data["schema"] != JOURNAL_SCHEMA or data["state"] not in _STATES:
        raise CacheCustodyError(f"cache custody journal {path} names an unknown schema or state")
    if not isinstance(data["sha256"], str) or not _HASH_RE.fullmatch(data["sha256"]):
        # The hash becomes a path component, so a crafted value has to
        # refuse here rather than steer the copy outside the store.
        raise CacheCustodyError(f"cache custody journal {path} hash isn't 64 lowercase hex")
    if type(data["bytes"]) is not int or data["bytes"] < 0:
        raise CacheCustodyError(f"cache custody journal {path} bytes isn't a non-negative integer")
    for key in ("slot", "store"):
        if not isinstance(data[key], str) or not Path(data[key]).is_absolute():
            raise CacheCustodyError(f"cache custody journal {path} {key} isn't an absolute path")
    return _Journal(
        slot=data["slot"], store=data["store"], sha256=data["sha256"],
        bytes=data["bytes"], state=data["state"],
    )


def _copy_tree(source: Path, tree: _Tree, staging: Path) -> None:
    """Copy exactly the scanned entries, then prove the staging tree.

    Modes and times come from the scan, symlink targets move as
    targets (never as the contents they point at), and directories
    take their real mode only after their children exist, so a
    read-only directory still copies.
    """
    source_b, staging_b = os.fsencode(source), os.fsencode(staging)
    try:
        os.mkdir(staging_b, 0o700)
        for entry in tree.entries:
            dest = staging_b + b"/" + entry.rel
            if entry.kind == b"d":
                os.mkdir(dest, 0o700)
            elif entry.kind == b"l":
                os.symlink(entry.target, dest)
                os.utime(dest, ns=(entry.mtime_ns, entry.mtime_ns), follow_symlinks=False)
            else:
                with open(source_b + b"/" + entry.rel, "rb") as src:
                    fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                    with os.fdopen(fd, "wb") as out:
                        while chunk := src.read(128 * 1024):
                            out.write(chunk)
                os.chmod(dest, entry.mode)
                os.utime(dest, ns=(entry.mtime_ns, entry.mtime_ns))
        for entry in reversed(tree.entries):
            if entry.kind == b"d":
                dest = staging_b + b"/" + entry.rel
                os.chmod(dest, entry.mode)
                os.utime(dest, ns=(entry.mtime_ns, entry.mtime_ns))
        os.chmod(staging_b, tree.root_mode)
        os.utime(staging_b, ns=(tree.root_mtime_ns, tree.root_mtime_ns))
    except OSError as exc:
        raise CacheCustodyError(f"cache tree {source} can't be copied: {exc}") from exc
    copied = _scan(staging)
    if (copied.sha256, copied.bytes) != (tree.sha256, tree.bytes):
        raise CacheCustodyError(
            f"the staged copy of {source} doesn't match the slot it came from; "
            "the slot may still be building, and nothing was deleted"
        )
    # Durability before publication: file contents, then the
    # directories that name them.
    for entry in tree.entries:
        if entry.kind == b"f":
            fd = os.open(staging_b + b"/" + entry.rel, os.O_RDONLY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
    for entry in reversed(tree.entries):
        if entry.kind == b"d":
            _fsync_dir(Path(os.fsdecode(staging_b + b"/" + entry.rel)))
    _fsync_dir(staging)


def _delete_tree(root: Path) -> None:
    """Delete a fenced tree without following anything in it."""
    root_b = os.fsencode(root)
    directories: list[bytes] = []
    stack = [root_b]
    while stack:
        directory = stack.pop()
        directories.append(directory)
        os.chmod(directory, 0o700)
        with os.scandir(directory) as scan:
            children = list(scan)
        for child in children:
            name = child.name
            path = directory + b"/" + name
            if stat.S_ISDIR(os.lstat(path).st_mode):
                stack.append(path)
            else:
                os.unlink(path)
    for directory in reversed(directories):
        os.rmdir(directory)


def _overlaps(left: Path, right: Path) -> bool:
    return left == right or left in right.parents or right in left.parents


def _canonical(value: Path, what: str) -> Path:
    try:
        str(value).encode()
    except UnicodeEncodeError as exc:
        raise CacheCustodyError(f"cache custody {what} path isn't UTF-8: {value!r}") from exc
    return value.resolve(strict=False)


def _check_farmd(farmd: Path) -> None:
    """The accepting binary is named outright, never found on PATH.

    Any stray executable called ``farmd`` earlier on PATH would
    otherwise count as acceptance, and acceptance is the proof this
    transfer deletes on.
    """
    if not farmd.is_absolute():
        raise CacheCustodyError(
            f"farmd must be an absolute path, not {farmd!r} found on PATH"
        )
    if not farmd.is_file() or not os.access(farmd, os.X_OK):
        raise CacheCustodyError(f"farmd {farmd} isn't an executable file")


def _accept(
    farmd: Path, journal: Path, record: _Journal, slot: Path, store: Path,
    timeout_secs: float,
) -> None:
    """Ask farmd to prove the slot and destination, and read its answer.

    Exit zero from whatever ran isn't acceptance: the answer has to
    carry the acceptance schema and the exact hash, bytes, slot and
    store this transfer pinned.
    """
    argv = [
        str(farmd), "accept-cache",
        "--journal", str(journal), "--slot", str(slot), "--store", str(store),
    ]
    try:
        proc = subprocess.run(
            argv, capture_output=True, timeout=timeout_secs, check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise CacheCustodyError(
            f"farmd accept-cache didn't answer within {timeout_secs} seconds; "
            "the slot is intact"
        ) from exc
    except OSError as exc:
        raise CacheCustodyError(f"farmd accept-cache can't run: {exc}") from exc
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).decode(errors="replace").strip()[:512]
        raise CacheCustodyError(
            f"farmd didn't prove acceptance (exit {proc.returncode}): {detail}"
        )
    if len(proc.stdout) > _JOURNAL_CAP:
        raise CacheCustodyError("farmd accept-cache answered with more than an acceptance")
    try:
        data = json.loads(proc.stdout.decode())
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise CacheCustodyError(f"farmd accept-cache didn't answer in JSON: {exc}") from exc
    want = {
        "schema": ACCEPTANCE_SCHEMA,
        "accepted": True,
        "sha256": record.sha256,
        "bytes": record.bytes,
        "slot": record.slot,
        "store": record.store,
    }
    if data != want:
        raise CacheCustodyError(
            f"farmd accept-cache proved something else ({data!r}); the slot is intact"
        )


def _destination_tree(destination: Path, record: _Journal) -> _Tree | None:
    if not os.path.lexists(destination):
        return None
    try:
        tree = _scan(destination)
    except CacheCustodyError:
        return None
    return tree if (tree.sha256, tree.bytes) == (record.sha256, record.bytes) else None


def _proved_destination(destination: Path, record: _Journal) -> bool:
    return _destination_tree(destination, record) is not None


def _prove_fence_remainder(fence: Path, destination: _Tree) -> None:
    """Prove a fence holds only what the proved destination already holds.

    A half-deleted fence can't hash exactly to the journal, so exact
    equality is the wrong test here, and blind deletion trusts the
    fence on yesterday's hash. Every remaining file and symlink has
    to match its destination counterpart in kind, mode, time, and
    contents or target, and no extra path may appear anywhere.
    Directory modes and times are the one exception: deletion itself
    chmods the directories it walks and moves their times as entries
    go, while the destination already carries the real ones.
    """
    refusal = (
        f"the fenced cache {fence} isn't a remainder of the proved destination; "
        "it changed after its proof, so it's preserved for an operator"
    )
    try:
        fenced = _scan(fence)
    except CacheCustodyError as exc:
        raise CacheCustodyError(f"{refusal} ({exc})") from exc
    proved = {entry.rel: entry for entry in destination.entries}
    for entry in fenced.entries:
        counterpart = proved.get(entry.rel)
        if counterpart is None or counterpart.kind != entry.kind:
            raise CacheCustodyError(refusal)
        if entry.kind == b"d":
            continue
        if (entry.mode, entry.mtime_ns, entry.size, entry.target, entry.content_sha256) != (
            counterpart.mode, counterpart.mtime_ns, counterpart.size,
            counterpart.target, counterpart.content_sha256,
        ):
            raise CacheCustodyError(refusal)


def _ensure_destination(
    source: Path, tree: _Tree, objects: Path, record: _Journal,
) -> Path | None:
    """Publish the proved tree, repairing a destination that fails it.

    A torn or tampered copy used to wedge a cache permanently, since
    an existing destination skipped the copy. Under the store lock a
    destination that doesn't match its own content address moves to a
    named quarantine beside it, and the transfer copies fresh; the
    bad bytes stay for an operator rather than being quietly deleted.
    Returns the quarantine path, when one was made.
    """
    destination = objects / record.sha256
    if _proved_destination(destination, record):
        return None
    quarantined: Path | None = None
    if os.path.lexists(destination):
        quarantined = objects / f".corrupt-{record.sha256}-{os.getpid()}-{secrets.token_hex(8)}"
        if os.path.lexists(quarantined):
            raise CacheCustodyError(f"cache custody quarantine {quarantined} already exists")
        os.rename(destination, quarantined)
        _fsync_dir(objects)
    staging = objects / f".staging-{record.sha256}-{os.getpid()}-{secrets.token_hex(8)}"
    if os.path.lexists(staging):
        raise CacheCustodyError(f"cache custody staging {staging} already exists")
    try:
        _copy_tree(source, tree, staging)
        os.rename(staging, destination)
        _fsync_dir(objects)
    except BaseException:
        if os.path.lexists(staging):
            _delete_tree(staging)
        raise
    if not _proved_destination(destination, record):
        raise CacheCustodyError(f"the published cache {destination} doesn't prove; nothing was deleted")
    return quarantined


def transfer(
    slot: Path, store: Path, journal: Path, farmd: Path,
    *, timeout_secs: float = 3600.0,
) -> CacheCustody:
    """Move one slot cache into custody, or refuse with it intact.

    ``store`` is an explicit custody store that already exists; it
    isn't a live Kache store, and this function won't resolve one.
    ``farmd`` is the absolute path of the binary that must prove the
    acceptance. The caller stops the slot's builds first: the locks
    serialise transfers, but they can't stop a compiler holding files
    open, so a slot that keeps changing keeps refusing.

    A retry with the same journal finishes an interrupted transfer
    when the current slot still hashes to the journal, and refuses as
    stale when it doesn't. Changed or recreated work takes a new
    journal, which is exactly the decision an operator should see.
    """
    if not math.isfinite(timeout_secs) or timeout_secs <= 0:
        raise CacheCustodyError("cache custody timeout must be positive and finite")
    _check_farmd(farmd)
    for value, what in ((slot, "slot"), (journal, "journal")):
        if os.path.lexists(value) and value.is_symlink():
            raise CacheCustodyError(f"cache custody {what} {value} is a symlink")
    slot = _canonical(slot, "slot")
    store = _canonical(store, "store")
    journal = _canonical(journal, "journal")
    if slot.parent == slot or not slot.name:
        raise CacheCustodyError("cache custody slot can't be the filesystem root")
    if not store.is_dir():
        raise CacheCustodyError(f"cache custody store {store} doesn't exist")
    fence = slot.parent / f".{slot.name}.cache-custody-fence"
    slot_lock = slot.parent / f".{slot.name}.cache-custody.lock"
    journal_lock = journal.with_name(journal.name + ".lock")
    named = [
        ("slot", slot), ("store", store), ("journal", journal),
        ("fence", fence), ("slot lock", slot_lock), ("journal lock", journal_lock),
    ]
    for index, (left_name, left) in enumerate(named):
        for right_name, right in named[index + 1:]:
            if _overlaps(left, right):
                raise CacheCustodyError(
                    f"cache custody {left_name} {left} overlaps the {right_name} {right}"
                )
    try:
        journal.parent.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise CacheCustodyError(f"cache custody journal directory can't be made: {exc}") from exc
    # One lock order everywhere: slot, then journal, then store.
    with _locked(slot_lock, "slot"), _locked(journal_lock, "journal"), _locked(
        store / ".cache-custody.lock", "store",
    ):
        objects = store / "objects"
        if os.path.lexists(objects) and (objects.is_symlink() or not objects.is_dir()):
            raise CacheCustodyError(f"cache custody objects {objects} isn't a directory")
        objects.mkdir(exist_ok=True)
        return _transfer_locked(slot, store, journal, fence, objects, farmd, timeout_secs)


def _result(record: _Journal, objects: Path, quarantined: Path | None = None) -> CacheCustody:
    return CacheCustody(
        slot=Path(record.slot), store=Path(record.store), sha256=record.sha256,
        bytes=record.bytes, state=record.state,
        destination=objects / record.sha256, quarantined=quarantined,
    )


def _finish_fence(
    record: _Journal, journal: Path, fence: Path, objects: Path,
    quarantined: Path | None = None,
) -> CacheCustody:
    """Delete a proved fence and record done; a crash retries here.

    The proof happens here rather than in each caller, so no path
    reaches the deletion on an old hash: the destination has to
    prove again now, and the fence has to be a remainder of it.
    """
    if os.path.lexists(fence):
        destination = _destination_tree(objects / record.sha256, record)
        if destination is None:
            raise CacheCustodyError(
                f"the fenced cache is preserved, because {objects / record.sha256} "
                "doesn't prove"
            )
        _prove_fence_remainder(fence, destination)
        try:
            _delete_tree(fence)
        except OSError as exc:
            raise CacheCustodyError(
                f"the fenced cache {fence} couldn't be deleted ({exc}); "
                "the destination is proved and a retry finishes it"
            ) from exc
        _fsync_dir(fence.parent)
    record = replace(record, state="done")
    _write_journal(journal, record)
    return _result(record, objects, quarantined)


def _transfer_locked(
    slot: Path, store: Path, journal: Path, fence: Path, objects: Path,
    farmd: Path, timeout_secs: float,
) -> CacheCustody:
    known: _Tree | None = None
    if os.path.lexists(journal):
        record = _read_journal(journal)
        if record.slot != str(slot) or record.store != str(store):
            raise CacheCustodyError(
                f"stale cache custody journal {journal}: it names slot {record.slot} "
                f"and store {record.store}, not this transfer; nothing was touched"
            )
    else:
        if os.path.lexists(fence):
            raise CacheCustodyError(f"cache custody fence {fence} exists without its journal")
        known = _scan(slot)
        record = _Journal(str(slot), str(store), known.sha256, known.bytes, "staged")
        _write_journal(journal, record)

    destination = objects / record.sha256
    if record.state == "done":
        if os.path.lexists(slot) or os.path.lexists(fence):
            raise CacheCustodyError(
                f"stale cache custody journal {journal}: it already finished, and "
                f"{slot} exists again; the new cache takes a new journal"
            )
        if not _proved_destination(destination, record):
            raise CacheCustodyError(
                f"cache custody finished, but {destination} doesn't prove any more"
            )
        return _result(record, objects)
    if record.state == "fenced":
        if os.path.lexists(slot):
            raise CacheCustodyError(
                f"cache custody slot {slot} exists again while its fence is outstanding; "
                "both are preserved"
            )
        if not _proved_destination(destination, record):
            raise CacheCustodyError(
                f"the fenced cache is preserved, because {destination} doesn't prove"
            )
        return _finish_fence(record, journal, fence, objects)

    if not os.path.lexists(slot):
        # The one gap a crash can leave here is the atomic rename into
        # the fence, before the fenced journal landed.
        if record.state == "accepted" and os.path.lexists(fence):
            tree = _scan(fence)
            if (tree.sha256, tree.bytes) != (record.sha256, record.bytes):
                raise CacheCustodyError(
                    f"the fenced cache {fence} doesn't match its journal; it's preserved"
                )
            quarantined = _ensure_destination(fence, tree, objects, record)
            record = replace(record, state="fenced")
            _write_journal(journal, record)
            return _finish_fence(record, journal, fence, objects, quarantined)
        raise CacheCustodyError(
            f"cache custody slot {slot} is gone in state {record.state} without a fence"
        )
    if os.path.lexists(fence):
        raise CacheCustodyError(
            f"cache custody slot {slot} and fence {fence} both exist; both are preserved"
        )

    # The blocker the review named: prove the journal against the
    # slot that's here now, before the destination or farmd get a say.
    tree = known if known is not None else _scan(slot)
    if (tree.sha256, tree.bytes) != (record.sha256, record.bytes):
        raise CacheCustodyError(
            f"stale cache custody journal {journal}: the current slot {slot} hashes "
            f"to {tree.sha256} ({tree.bytes} bytes), and the journal names "
            f"{record.sha256} ({record.bytes} bytes); nothing was copied or deleted, "
            "and the changed cache takes a new journal"
        )
    quarantined = _ensure_destination(slot, tree, objects, record)
    _accept(farmd, journal, record, slot, store, timeout_secs)
    record = replace(record, state="accepted")
    _write_journal(journal, record)
    current = _scan(slot)
    if (current.sha256, current.bytes) != (record.sha256, record.bytes):
        raise CacheCustodyError(
            f"cache custody slot {slot} changed during acceptance; it's intact, "
            "and the changed cache takes a new journal"
        )
    os.rename(slot, fence)
    _fsync_dir(slot.parent)
    try:
        fenced = _scan(fence)
        proved = (fenced.sha256, fenced.bytes) == (record.sha256, record.bytes)
    except CacheCustodyError:
        proved = False
    if not proved:
        if not os.path.lexists(slot):
            os.rename(fence, slot)
            _fsync_dir(slot.parent)
            raise CacheCustodyError(
                f"cache custody slot {slot} changed as it was fenced, so it went back intact"
            )
        raise CacheCustodyError(
            f"the fenced cache {fence} changed and {slot} exists again; both are preserved"
        )
    record = replace(record, state="fenced")
    _write_journal(journal, record)
    return _finish_fence(record, journal, fence, objects, quarantined)
