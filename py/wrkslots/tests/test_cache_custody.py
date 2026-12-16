"""Safe cache custody, centered on the stale-journal blocker.

The custody review's data-loss sequence drives the whole file: a
completed or interrupted transfer, then a slot recreated or changed
under the same journal, must refuse with the new contents intact. A
small stand-in binary covers the subprocess contract here, because
``rs/farmd/tests/cache_custody.rs`` drives the real farmd, and one
pinned tree vector ties the two hash implementations together.
"""

from __future__ import annotations

import fcntl
import json
import os
import stat
import sys
from pathlib import Path

import pytest

from wrkslots import cache_custody
from wrkslots.cache_custody import CacheCustodyError, transfer, tree_identity

MTIME = 1700000000123456789
VECTOR = "6cb6becf5490c1d7e5801a61155a901f87dadf4f6dfc33560b6c3c7b590c7cc7"


def build_vector(root: Path) -> None:
    """The shared vector tree; farmd's test builds the same bytes."""
    root.mkdir(parents=True)
    (root / "a.txt").write_bytes(b"warm\n")
    (root / "a.txt").chmod(0o644)
    (root / "bin").mkdir()
    (root / "bin" / "run").write_bytes(b"#!/bin/sh\nexit 0\n")
    (root / "bin" / "run").chmod(0o755)
    (root / "bin").chmod(0o755)
    (root / "empty").mkdir()
    (root / "empty").chmod(0o750)
    os.symlink("a.txt", root / "link")
    bad = os.fsencode(root) + b"/bad-\xff"
    with open(bad, "wb") as handle:
        handle.write(b"\x00\xff")
    os.chmod(bad, 0o600)
    root.chmod(0o755)
    for path in [
        os.fsencode(root / "a.txt"), os.fsencode(root / "bin" / "run"), bad,
        os.fsencode(root / "link"), os.fsencode(root / "bin"),
        os.fsencode(root / "empty"), os.fsencode(root),
    ]:
        os.utime(path, ns=(MTIME, MTIME), follow_symlinks=False)


def make_farmd(tmp_path: Path, body: str = "") -> Path:
    """An absolute stand-in that accepts like farmd, after ``body``."""
    script = tmp_path / "farmd-bin"
    script.write_text(
        f"#!{sys.executable}\n"
        "import json, pathlib, sys\n"
        "args = sys.argv[1:]\n"
        "assert args[0] == 'accept-cache', args\n"
        "opts = dict(zip(args[1::2], args[2::2]))\n"
        "pathlib.Path(opts['--journal'] + '.calls').open('a').write('x')\n"
        + body
        + "j = json.load(open(opts['--journal']))\n"
        "assert opts['--slot'] == j['slot'] and opts['--store'] == j['store']\n"
        "print(json.dumps({'schema': 'farmd/cache-custody-acceptance/v1',"
        " 'accepted': True, 'sha256': j['sha256'], 'bytes': j['bytes'],"
        " 'slot': j['slot'], 'store': j['store']}))\n"
    )
    script.chmod(0o755)
    return script


def setup_slot(tmp_path: Path) -> tuple[Path, Path, Path, Path]:
    slot, store, journal = tmp_path / "slot", tmp_path / "store", tmp_path / "j.json"
    build_vector(slot)
    store.mkdir()
    return slot, store, journal, make_farmd(tmp_path)


def calls(journal: Path) -> int:
    marker = Path(str(journal) + ".calls")
    return len(marker.read_text()) if marker.exists() else 0


def snapshot(root: Path) -> dict[str, tuple[object, ...]]:
    """Every path under a tree with its kind, mode, time and payload.

    The test's own walk, rather than the module's scan, so a refusal
    that quietly rewrote or dropped something can't hide behind the
    code under test. Special files record as a kind and are never
    opened, because opening a fifo would block.
    """
    result: dict[str, tuple[object, ...]] = {}
    paths = [root]
    for directory, dirnames, filenames in os.walk(root):
        paths += [Path(directory) / name for name in dirnames + filenames]
    for path in paths:
        found = os.lstat(path)
        rel = "." if path == root else str(path.relative_to(root))
        head = (stat.S_IMODE(found.st_mode), found.st_mtime_ns)
        if stat.S_ISLNK(found.st_mode):
            result[rel] = ("l", *head, os.readlink(path))
        elif stat.S_ISDIR(found.st_mode):
            result[rel] = ("d", *head)
        elif stat.S_ISREG(found.st_mode):
            result[rel] = ("f", *head, path.read_bytes())
        else:
            result[rel] = ("s", *head)
    return result


def crash_into_fence(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> tuple[Path, Path, Path, Path, Path]:
    """A transfer that crashed between the fenced journal and deletion."""
    slot, store, journal, farmd = setup_slot(tmp_path)
    real_delete = cache_custody._delete_tree

    def crash(root: Path) -> None:
        raise OSError("power went away")

    monkeypatch.setattr(cache_custody, "_delete_tree", crash)
    with pytest.raises(CacheCustodyError, match="retry finishes"):
        transfer(slot, store, journal, farmd)
    monkeypatch.setattr(cache_custody, "_delete_tree", real_delete)
    assert json.loads(journal.read_text())["state"] == "fenced"
    fence = tmp_path / ".slot.cache-custody-fence"
    assert fence.is_dir() and not slot.exists()
    return slot, store, journal, farmd, fence


def test_tree_identity_is_the_shared_vector(tmp_path: Path) -> None:
    build_vector(tmp_path / "slot")
    assert tree_identity(tmp_path / "slot") == (VECTOR, 24)
    # An empty directory and an executable bit are identity, not noise.
    (tmp_path / "slot" / "another-empty").mkdir()
    assert tree_identity(tmp_path / "slot")[0] != VECTOR


def test_happy_transfer_and_idempotent_done(tmp_path: Path) -> None:
    slot, store, journal, farmd = setup_slot(tmp_path)
    out = transfer(slot, store, journal, farmd)
    assert out.state == "done" and out.sha256 == VECTOR and out.bytes == 24
    assert out.destination == store.resolve() / "objects" / VECTOR
    assert not slot.exists()
    assert tree_identity(out.destination) == (VECTOR, 24)
    assert (out.destination / "link").is_symlink()
    assert os.access(out.destination / "bin" / "run", os.X_OK)
    assert json.loads(journal.read_text())["state"] == "done"
    again = transfer(slot, store, journal, farmd)
    assert again == out and calls(journal) == 1


def test_stale_journal_over_a_recreated_slot_deletes_nothing(tmp_path: Path) -> None:
    """The review's exact sequence: done, recreated, retried."""
    slot, store, journal, farmd = setup_slot(tmp_path)
    out = transfer(slot, store, journal, farmd)
    slot.mkdir()
    (slot / "new-work").write_bytes(b"nobody copied this")
    before = journal.read_bytes()
    with pytest.raises(CacheCustodyError, match="stale cache custody journal"):
        transfer(slot, store, journal, farmd)
    assert (slot / "new-work").read_bytes() == b"nobody copied this"
    assert journal.read_bytes() == before
    assert tree_identity(out.destination) == (VECTOR, 24)
    assert calls(journal) == 1  # farmd never got a say


def test_stale_journal_over_a_changed_slot_deletes_nothing(tmp_path: Path) -> None:
    slot, store, journal, _ = setup_slot(tmp_path)
    refusing = make_farmd(tmp_path, "sys.exit(3)\n")
    with pytest.raises(CacheCustodyError, match="didn't prove"):
        transfer(slot, store, journal, refusing)
    assert json.loads(journal.read_text())["state"] == "staged"
    # The old destination still hashes to the old journal, which is
    # precisely why destination hashing can't authorise deletion.
    (slot / "a.txt").write_bytes(b"changed after the interruption\n")
    farmd = make_farmd(tmp_path)
    with pytest.raises(CacheCustodyError, match="stale cache custody journal"):
        transfer(slot, store, journal, farmd)
    assert (slot / "a.txt").read_bytes() == b"changed after the interruption\n"
    assert calls(journal) == 1


def test_slot_changed_during_acceptance_stays_intact(tmp_path: Path) -> None:
    slot, store, journal, _ = setup_slot(tmp_path)
    racing = make_farmd(
        tmp_path,
        "pathlib.Path(opts['--slot'], 'a.txt').write_bytes(b'raced\\n')\n",
    )
    with pytest.raises(CacheCustodyError, match="changed during acceptance"):
        transfer(slot, store, journal, racing)
    assert (slot / "a.txt").read_bytes() == b"raced\n"


def test_corrupt_destination_is_quarantined_and_repaired(tmp_path: Path) -> None:
    slot, store, journal, _ = setup_slot(tmp_path)
    refusing = make_farmd(tmp_path, "sys.exit(3)\n")
    with pytest.raises(CacheCustodyError):
        transfer(slot, store, journal, refusing)
    destination = store / "objects" / VECTOR
    (destination / "a.txt").write_bytes(b"torn")
    out = transfer(slot, store, journal, make_farmd(tmp_path))
    assert out.state == "done" and tree_identity(destination) == (VECTOR, 24)
    assert out.quarantined is not None
    assert (out.quarantined / "a.txt").read_bytes() == b"torn"


def test_fenced_crash_retries_from_the_proved_destination(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    slot, store, journal, farmd, fence = crash_into_fence(tmp_path, monkeypatch)
    # A half-deleted fence can't hash exactly to the journal, and it's
    # still finishable: deletion itself chmods the directories it
    # walks and moves their times as entries go, and the proved
    # destination already carries the real modes and times.
    fence.chmod(0o700)
    (fence / "bin").chmod(0o700)
    (fence / "a.txt").unlink()
    (fence / "link").unlink()
    (fence / "empty").rmdir()
    out = transfer(slot, store, journal, farmd)
    assert out.state == "done" and not fence.exists() and not slot.exists()
    assert tree_identity(out.destination) == (VECTOR, 24)


def test_fenced_retry_after_deletion_finished_records_done(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The crash landed after the deletion and before the done journal.
    slot, store, journal, farmd, fence = crash_into_fence(tmp_path, monkeypatch)
    cache_custody._delete_tree(fence)
    assert transfer(slot, store, journal, farmd).state == "done"


@pytest.mark.parametrize(
    "change",
    [
        "contents", "added-file", "added-directory", "symlink-target",
        "mode", "time", "kind", "special",
    ],
)
def test_fenced_retry_refuses_a_fence_that_isnt_a_remainder(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, change: str,
) -> None:
    """The review's probe: a fence changed after its proof keeps everything.

    Each change stands alone, because changing and adding in one tree
    would let whichever entry sorts first mask a check the other
    needed. The contents case keeps the size, mode and time the
    journal era had, so only hashing the bytes can catch it.
    """
    slot, store, journal, farmd, fence = crash_into_fence(tmp_path, monkeypatch)
    if change == "contents":
        (fence / "a.txt").write_bytes(b"cold\n")
        os.utime(fence / "a.txt", ns=(MTIME, MTIME))
    elif change == "added-file":
        (fence / "uncopied").write_bytes(b"nobody copied this")
    elif change == "added-directory":
        (fence / "uncopied").mkdir()
    elif change == "symlink-target":
        (fence / "link").unlink()
        os.symlink("bin/run", fence / "link")
        os.utime(fence / "link", ns=(MTIME, MTIME), follow_symlinks=False)
    elif change == "mode":
        (fence / "a.txt").chmod(0o600)
    elif change == "time":
        os.utime(fence / "a.txt", ns=(MTIME + 1, MTIME + 1))
    elif change == "kind":
        (fence / "a.txt").unlink()
        (fence / "a.txt").mkdir()
    else:
        os.mkfifo(fence / "pipe")
    before_fence = snapshot(fence)
    before_journal = journal.read_bytes()
    with pytest.raises(CacheCustodyError, match="isn't a remainder"):
        transfer(slot, store, journal, farmd)
    assert snapshot(fence) == before_fence  # nothing deleted or rewritten
    assert journal.read_bytes() == before_journal
    assert not slot.exists()
    assert tree_identity(store / "objects" / VECTOR) == (VECTOR, 24)
    assert calls(journal) == 1  # farmd never got a say in the retry


@pytest.mark.parametrize(
    "journal_bytes",
    [
        b'{"schema": "wrkslots/cache-custody/v1", "slot":',  # torn
        json.dumps({
            "schema": "wrkslots/cache-custody/v1", "slot": "/x", "store": "/y",
            "sha256": "../../etc", "bytes": 1, "state": "staged",
        }).encode(),
        json.dumps({
            "schema": "wrkslots/cache-custody/v1", "slot": "/x", "store": "/y",
            "sha256": "0" * 64, "bytes": 1, "state": "staged", "extra": 1,
        }).encode(),
        json.dumps({
            "schema": "wrkslots/cache-custody/v1", "slot": "/x", "store": "/y",
            "sha256": "0" * 64, "bytes": True, "state": "staged",
        }).encode(),
    ],
)
def test_torn_or_crafted_journal_refuses_with_the_slot_intact(
    tmp_path: Path, journal_bytes: bytes,
) -> None:
    slot, store, journal, farmd = setup_slot(tmp_path)
    journal.write_bytes(journal_bytes)
    with pytest.raises(CacheCustodyError):
        transfer(slot, store, journal, farmd)
    assert tree_identity(slot) == (VECTOR, 24)


def test_overlap_path_binary_and_busy_lock_refuse(tmp_path: Path) -> None:
    slot, store, journal, farmd = setup_slot(tmp_path)
    with pytest.raises(CacheCustodyError, match="overlaps"):
        transfer(slot, slot, journal, farmd)
    with pytest.raises(CacheCustodyError, match="overlaps"):
        transfer(slot, store, slot / "j.json", farmd)
    with pytest.raises(CacheCustodyError, match="absolute path"):
        transfer(slot, store, journal, Path("farmd"))
    assert tree_identity(slot) == (VECTOR, 24)
    lock = tmp_path / ".slot.cache-custody.lock"
    fd = os.open(lock, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with pytest.raises(CacheCustodyError, match="busy"):
            transfer(slot, store, journal, farmd)
    finally:
        os.close(fd)
    assert transfer(slot, store, journal, farmd).state == "done"


def test_farmd_wrong_answer_and_timeout_keep_the_slot(tmp_path: Path) -> None:
    slot, store, journal, _ = setup_slot(tmp_path)
    lying = make_farmd(tmp_path, "print('{\"accepted\": true}'); sys.exit(0)\n")
    with pytest.raises(CacheCustodyError, match="proved something else"):
        transfer(slot, store, journal, lying)
    slow = make_farmd(tmp_path, "import time; time.sleep(30)\n")
    with pytest.raises(CacheCustodyError, match="didn't answer"):
        transfer(slot, store, journal, slow, timeout_secs=0.2)
    assert tree_identity(slot) == (VECTOR, 24)


def test_symlink_targets_move_as_targets_and_fifos_refuse(tmp_path: Path) -> None:
    slot, store, journal, farmd = setup_slot(tmp_path)
    secret = tmp_path / "secret"
    secret.write_bytes(b"private")
    os.symlink(secret, slot / "outside")
    out = transfer(slot, store, journal, farmd)
    moved = out.destination / "outside"
    assert moved.is_symlink() and os.readlink(moved) == str(secret)
    # The secret's bytes never became a regular file in the store.
    assert secret.read_bytes() == b"private"

    other, other_store = tmp_path / "other", tmp_path / "store2"
    other.mkdir()
    other_store.mkdir()
    os.mkfifo(other / "pipe")
    with pytest.raises(CacheCustodyError, match="special file"):
        transfer(other, other_store, tmp_path / "j2.json", farmd)
    assert (other / "pipe").exists()


def test_unreadable_files_refuse_and_symlink_cycles_dont_recurse(tmp_path: Path) -> None:
    slot, store, journal, farmd = setup_slot(tmp_path)
    os.symlink("..", slot / "bin" / "cycle")
    assert tree_identity(slot)[1] == 24  # the cycle is one symlink entry
    if os.geteuid() == 0:
        pytest.skip("root can read a mode-000 file")
    (slot / "a.txt").chmod(0)
    try:
        with pytest.raises(CacheCustodyError, match="can't be read"):
            transfer(slot, store, journal, farmd)
    finally:
        (slot / "a.txt").chmod(0o644)
    assert not journal.exists()  # it refused before journalling anything
