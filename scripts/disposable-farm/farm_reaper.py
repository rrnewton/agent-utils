#!/usr/bin/env python3
"""Reap finished disposable farm folders down to their receipts.

A farm run folder (``farm-<label>-<sha8>`` under the scratch root) is
finished only when its runner wrote ``DONE``. The reaper deletes exactly
the disposable parts -- ``tree/`` and ``tree.tar.gz`` -- and keeps every
receipt in place: ``summary.txt``, ``logs/``, evidence, step logs, the
runner scripts, ``DONE``, and any harvest. Thinning trees by hand is what
this replaces; one host accumulated 74 GB of finished trees in two days
because cleanup depended on each lane remembering.

Harvest first, always
---------------------
Deletion is the last step, and anything going wrong earlier keeps the
folder whole. The reaper snapshots the folder's identity, runs the
folder's own ``harvest.py`` when it has one, and refuses unless the
script succeeds and actually rewrites a non-empty ``harvest.tar.gz``. An
existing harvest is never trusted as current, since a rerun after the
first harvest is exactly what the grace period exists to allow, and a
harvest older than the receipts with no script to refresh it keeps the
folder. The reaper then checks that nothing moved, saves a bundle of
every ref, a bundle per initialized submodule, and a dirty tracked diff
beside the receipts, hashes every kept regular file into
``PRESERVED.sha256``, and appends ``RETENTION.txt`` before it deletes
anything, so a crash during the deletion still leaves the record. The
bundle matters because a resolvable ``HEAD`` doesn't prove anyone else
has the commit. Farm folders often hold tips that were farmed before
anyone pushed them, and the tarball goes in the same pass, so the bundle
plus the diff is what makes the receipt reproducible.

Safety, rechecked after the harvest and again before the deletion:

- Every command a decision rests on has to succeed. A failed ``git
  status`` isn't a clean tree, a down user bus isn't a quiet host, and
  the mount and loop-device lists refuse by name when they can't be
  read.
- The identity doesn't move. ``DONE``, the tarball, and each checkout's
  head, tree, status, binary diff, and submodules have to read exactly
  as they did before the harvest. The receipts are snapshotted before
  any of that work and can't change afterwards either, apart from the
  harvest output the reaper itself rewrites -- ``harvest/`` and
  ``harvest.tar.gz``, since a real harvest rebuilds the directory
  whole before it tars it -- because fast controls that leave the
  commit alone move receipts and nothing else. That output returns
  for the preservation check, when nobody should be rewriting it. A
  rerun that starts during a long harvest keeps its folder whole.
- ``DONE`` present and no ``KEEP-TREE`` marker.
- No running systemd user unit naming the folder (an exited
  ``RemainAfterExit`` unit is fine) and no process outside the reaper's
  own ancestor chain with the folder in its command line or working
  directory. A process holding an open file in the tree from another
  directory stays invisible to both checks, which is a real blind spot
  rather than a reason to scan every descriptor on the host.
- No live mount touching the folder. The root is resolved once, and the
  reaper judges mounts from ``/proc/mounts`` and the loop-device list
  before it stats, walks, or sizes anything, so a hung FUSE mount is
  refused unread instead of hanging the reaper. A mountpoint at or
  inside the folder, a folder sitting inside an Eden checkout, a tree
  on a different filesystem, and a loop-device source inside the folder
  are each refused by name.
- ``tree/`` is a plain directory and ``tree.tar.gz`` a plain file, not
  symlinks; deletion stays on one filesystem.

An untracked file, a submodule that's dirty, moved, or holding files
without a checkout, or a tree that isn't a git checkout with a
resolvable ``HEAD`` keeps the folder whole. The reaper looks at each
initialized submodule itself, because a superproject configured with
``ignore = all`` says nothing about them. Ignored files are the
exception, and they're disposable by definition: build output goes with
the tree, which is mostly the point, but anything only an ignored file
holds goes too.

Automatic reaping after terminal
--------------------------------
The runner can't reap itself inline, because its own unit and working
directory still name the folder, and a rerun or control often reuses the
same tree shortly after ``DONE``. ``stage_template.py`` beside this
file stamps the runner, ships this script into the folder root beside
``harvest.py``, and puts the proven trap in both wrappers, immediately
after ``B=``::

    trap '[ -e "$B/DONE" ] && python3 "$B/farm_reaper.py" --root "$(dirname "$B")" --detach "$(basename "$B")" || true' EXIT

The ``--root`` matters, since the default root would judge a
same-named folder instead of a nested one. Copy-forward generators
edited this line away, which is why the template owns it now.

``--detach`` still starts a collected transient user unit that waits out a
grace period (one hour by default, measured from the newest receipt, so
a rerun that writes fresh markers earns a fresh hour) and then reaps
only when every blocker is gone. Touching ``KEEP-TREE`` in the folder,
or setting ``FARM_KEEP_TREE=1`` for the runner, keeps a tree whole for a
planned control or an inspection. A crash before ``DONE`` also keeps
everything, since that folder is the diagnosis. The detached reaper
gives up after a bounded wait, writes ``REAPER-FAILED`` naming what
was still standing, and the next manual sweep finds the folder again.
Only the markers themselves end that wait early. A process blocker
quotes a command line, and the shell that launches controls guards
on ``KEEP-TREE`` and then sleeps, so reading marker names out of
blocker text turned that shell into a keep and left two real farms
with neither marker nor reaper. Arming can't fail silently
either, even though the trap ends in ``|| true``. A reap unit that's
still loaded may be a waiter that saw ``KEEP-TREE`` and is on its way
out, or a live one that isn't polling at all, since fast controls can
finish inside its harvest and remove their own keep there. So
``--detach`` retries while a collected unit clears, then accepts a
collision only when the unit's argv is the waiter it launches itself,
``--waiter-loop`` included, for this root and this folder. That flag
matters because a waiter armed before the loop existed carries an
otherwise identical command, and no file refreshed on disk changes
the code it already loaded. A folder that changed, went live or
hasn't served its grace since the wait sends that process back to
waiting on a fresh bound, and a folder waiting can't fix gets
``REAPER-FAILED`` naming the reason, because a journal nobody can
read isn't a record. A folder that moves under every attempt gets the
marker too, rather than a unit that waits forever. Controls that
arrive between the last recheck and the deletion itself stay a real
window, since closing it would take a lock the controls also hold, so
this doesn't promise more than the loop gives.
Nothing here touches the standing farmd worker, whose own retention
already prunes its finished attempts.

Dry run by default. ``--apply`` deletes, ``--only NAME ...`` restricts
the run to named folders and exits 2 when any of them is kept, while a
whole-root sweep exits 0 and reports what it kept, since live runs in a
sweep are routine rather than a failure. A root the reaper can't judge
at all -- an Eden checkout, or a mount list it can't read -- exits 2
before anything under it is listed, unless a named waiter is being
asked to out-wait exactly that, in which case it polls without
listing or statting the root.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from functools import lru_cache
from pathlib import Path
from typing import NamedTuple

ROOT = Path.home() / "agent_scratch"
DISPOSABLE = ("tree", "tree.tar.gz")
# What the reaper itself writes. Its own output can't make a harvest look
# stale, and writing it can't count as the folder moving under the reap.
GENERATED = {"PRESERVED.sha256", "RETENTION.txt", "reap-tree-dirty.diff",
             "reap-head.bundle", "reap-submodule-bundles", "REAPER-FAILED"}
# What harvest.py may rewrite when the reaper runs it. Every real
# custom harvest deletes harvest/ whole, writes an invocation record
# that differs on every run, copies the receipts in and only then
# tars it, so the directory is harvest output just as much as the
# tarball beside it. Anything else a harvest writes still reads as
# the folder moving, because that's the check fast controls need.
HARVEST_OUTPUT = {"harvest", "harvest.tar.gz"}
RUNNING = {"running", "activating", "deactivating", "reloading",
           "start-pre", "start-post", "mounted"}
NAME = re.compile(r"farm-[A-Za-z0-9][A-Za-z0-9._-]*\Z")
# The two blockers that are markers rather than live things. Callers
# judge them by identity, never by searching blocker text: a process
# blocker quotes a command line, and the shell that launches controls
# has KEEP-TREE in its own guard, inside the quoted stretch, for the
# three seconds it sleeps after starting the unit.
KEEP_BLOCKER = "KEEP-TREE marker present"
NO_DONE_BLOCKER = "no DONE (not terminal)"
MARKER_BLOCKERS = {KEEP_BLOCKER, NO_DONE_BLOCKER}
HARVEST_TIMEOUT = 1800.0
# How many reap attempts a waiter makes when the folder keeps
# changing under it. Controls arriving during a harvest earn a
# fresh grace each time, but a harvest that moves the folder on every
# run is broken, and REAPER-FAILED ends that by name instead of
# leaving a unit waiting forever.
REWAIT_ATTEMPTS = 8


class _Refusal(RuntimeError):
    """A reason to keep a folder whole, named for the operator."""


class _HostListUnavailable(RuntimeError):
    """A host list couldn't be read, so its check proves nothing."""


def run(*a: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(a, capture_output=True, text=True)
    except OSError as e:  # a missing tool is a failed command, not a crash
        return subprocess.CompletedProcess(a, 127, "", str(e))


def run_bytes(*a: str) -> subprocess.CompletedProcess[bytes]:
    try:
        return subprocess.run(a, capture_output=True)
    except OSError as e:
        return subprocess.CompletedProcess(a, 127, b"", str(e).encode())


def _unescape(field: str) -> str:
    return re.sub(r"\\([0-7]{3})",
                  lambda m: chr(int(m.group(1), 8)), field)


def mounts(path: Path = Path("/proc/mounts")) -> list[tuple[str, str, str]]:
    """(source, mountpoint, fstype) from the kernel's own list."""
    try:
        text = path.read_text()
    except OSError as e:
        raise _HostListUnavailable(
            f"the mount list {path} can't be read ({e}); mounts can't be "
            "judged") from e
    rows = []
    for line in text.splitlines():
        p = line.split()
        if len(p) >= 3:
            rows.append((_unescape(p[0]), _unescape(p[1]), p[2]))
    return rows


def loop_sources() -> list[str]:
    r = run("losetup", "-a")
    if r.returncode != 0:
        raise _HostListUnavailable(
            f"losetup -a failed rc={r.returncode} "
            f"{r.stderr.strip()[:200]}; loop devices can't be judged")
    srcs = []
    for line in r.stdout.splitlines():
        if "(" in line and line.rstrip().endswith(")"):
            srcs.append(line[line.index("(") + 1:line.rindex(")")])
    return srcs


def units() -> dict[str, dict[str, str]]:
    out: dict[str, dict[str, str]] = {}
    r = run("systemctl", "--user", "list-units", "--all", "--no-pager",
            "--plain", "--no-legend")
    if r.returncode != 0:
        # Processes would often catch the same run, but often isn't a
        # safety argument, so a down user bus refuses by name.
        raise _HostListUnavailable(
            f"systemctl --user list-units failed rc={r.returncode} "
            f"{r.stderr.strip()[:200]}; running units can't be judged")
    for line in r.stdout.splitlines():
        p = line.split()
        if len(p) >= 4:
            out[p[0]] = {"active": p[2], "sub": p[3], "desc": " ".join(p[4:])}
    return out


def _ancestors() -> set[int]:
    """This process and its parents.

    The shell that launched the reaper may well name the folder in its
    own command line, and so does the detached reaper itself; neither
    is evidence that the run is live.
    """
    pids, pid = set(), os.getpid()
    while pid > 1 and pid not in pids:
        pids.add(pid)
        try:
            stat_text = Path(f"/proc/{pid}/stat").read_text()
        except OSError:
            break
        pid = int(stat_text[stat_text.rindex(")") + 2:].split()[1])
    return pids


def farm_procs() -> dict[int, tuple[str, str]]:
    out = {}
    skip = _ancestors()
    try:
        entries = list(Path("/proc").iterdir())
    except OSError as e:
        raise _HostListUnavailable(
            f"/proc can't be listed ({e}); processes can't be judged") from e
    for d in entries:
        if not d.name.isdigit() or int(d.name) in skip:
            continue
        try:
            cmd = (d / "cmdline").read_bytes().replace(b"\0", b" ") \
                .decode("utf-8", "replace").strip()
            cwd = os.readlink(d / "cwd")
        except OSError:
            continue  # gone already, or another user's process
        if "farm-" in cmd or "farm-" in cwd:
            out[int(d.name)] = (cmd, cwd)
    return out


def _inside(path: str, parent: str) -> bool:
    return path == parent or path.startswith(parent.rstrip("/") + "/")


def _names(d: Path, text: str) -> bool:
    """Does text name this folder, as a path rather than a prefix?

    A sibling like ``farm-x-1234-auto-reap.sh`` or ``farm-x-12345/``
    must not count, so the name can't be followed by anything that
    would make it a longer name. Quoting and punctuation still name
    the folder, though: ``bash '.../farm-x-1234'`` and ``--dir=...,x``
    are how processes actually carry paths. The name has to sit in a
    path, because a bare ``--only farm-x-1234`` is another reaper.
    """
    if _inside(text, str(d)):
        return True
    return re.search(r"/" + re.escape(d.name) +
                     r"(?![A-Za-z0-9_-]|\.[A-Za-z0-9])", text) is not None


@lru_cache(maxsize=None)
def _resolved_root(root: str) -> Path:
    return Path(root).resolve()


def _folder_path(d: Path) -> Path:
    """The folder as the kernel names it, without touching the folder.

    Mounts are canonical paths, so comparing the text a caller passed
    lets a root symlinked into an Eden checkout through unread. The
    root resolves once; resolving the folder itself would stat the very
    mount this exists to refuse.
    """
    return _resolved_root(str(d.parent)) / d.name


def _is_eden(source: str, fstype: str) -> bool:
    return source.startswith("edenfs") or "eden" in fstype


def _mount_rows() -> tuple[list[tuple[str, str, str]], list[str], list[str]]:
    why: list[str] = []
    try:
        rows = mounts()
    except _HostListUnavailable as e:
        rows, why = [], [str(e)]
    try:
        loops = loop_sources()
    except _HostListUnavailable as e:
        loops, why = [], [*why, str(e)]
    return rows, loops, why


def _mount_blockers(d: Path) -> list[str]:
    """Mount reasons to keep the folder, from the kernel's lists alone."""
    rows, loops, why = _mount_rows()
    here = str(_folder_path(d))
    for src, point, fstype in rows:
        eden = _is_eden(src, fstype)
        if _inside(point, here):
            why.append(f"{'Eden ' if eden else ''}mountpoint {point} "
                       f"({fstype}, {src}) is at or inside the folder")
        elif eden and _inside(here, point):
            why.append(f"folder sits inside Eden mount {point} ({fstype})")
    for s in loops:
        if _inside(s, here) or _names(d, s):
            why.append(f"loop-device source {s} lives in the folder")
    return why


def _root_blockers(root: Path) -> list[str]:
    """Why nothing under this root can be judged, before it's listed.

    A normal mountpoint as the root is fine, and a checkout mounted
    inside one folder is that folder's problem. A root inside Eden, or
    a mount list nobody can read, isn't something a sweep can stat its
    way out of.
    """
    rows, _loops, why = _mount_rows()
    for src, point, fstype in rows:
        if _is_eden(src, fstype) and _inside(str(root), point):
            why.append(f"root {root} sits inside Eden mount {point} "
                       f"({fstype})")
    return why


def blockers(d: Path) -> list[str]:
    """Reasons this folder must be kept whole right now.

    Mounts return first and on their own. Checking KEEP-TREE, DONE, or
    the tree afterwards would stat a folder the reaper just promised to
    refuse unread, and a hung FUSE mount doesn't care which stat it was.
    """
    why = _mount_blockers(d)
    if why:
        return why
    here = str(_folder_path(d))
    if (d / "KEEP-TREE").exists():
        why.append(KEEP_BLOCKER)
    if not (d / "DONE").is_file():
        why.append(NO_DONE_BLOCKER)
    try:
        unit_rows = units()
    except _HostListUnavailable as e:
        unit_rows, why = {}, [*why, str(e)]
    for unit, info in unit_rows.items():
        named = unit.startswith(d.name + ".") or unit.startswith(d.name + "-") \
            or _names(d, info["desc"])
        if named and info["sub"] in RUNNING:
            why.append(f"unit {unit} is {info['active']}/{info['sub']}")
    try:
        procs = farm_procs()
    except _HostListUnavailable as e:
        procs, why = {}, [*why, str(e)]
    for pid, (cmd, cwd) in procs.items():
        if _names(d, cmd) or _inside(cwd, here):
            why.append(f"process {pid} names the folder "
                       f"({cmd[:120] or cwd})")
            break
    tree, tar = d / "tree", d / "tree.tar.gz"
    if tree.is_symlink():
        why.append("tree is a symlink")
    elif tree.is_dir() and tree.stat().st_dev != d.stat().st_dev:
        why.append("tree is on a different filesystem than the folder "
                   "(a live mount the mount list didn't name)")
    if tar.is_symlink():
        why.append("tree.tar.gz is a symlink")
    return why


def du(p: Path) -> int:
    r = run("nice", "-n", "19", "du", "-sbx", "--", str(p))
    parts = r.stdout.split()
    if r.returncode != 0 or not parts or not parts[0].isdigit():
        raise _Refusal(f"du {p.name} failed rc={r.returncode} "
                       f"{r.stderr.strip()[:200]}; its size can't be judged")
    return int(parts[0])


def _receipts(d: Path) -> list[Path]:
    """Kept files and symlinks, without ever entering the tree."""
    found: list[Path] = []

    def walk(here: Path) -> None:
        for e in sorted(here.iterdir()):
            if here == d and e.name in DISPOSABLE:
                continue
            if e.is_symlink() or e.is_file():
                found.append(e)
            elif e.is_dir():
                walk(e)

    walk(d)
    return found


def _stat_key(st: os.stat_result) -> tuple[int, int, int, int, int]:
    return (st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_mode)


def _receipt_fingerprint(
        d: Path, harvest: bool = True) -> tuple[tuple[object, ...], ...]:
    """Every receipt the run owns, so a rerun's fresh marker shows.

    The reaper's own output is left out, since writing a bundle between
    the two looks isn't the folder moving. The snapshot taken before
    the harvest leaves the harvest output out as well -- ``harvest/``
    and ``harvest.tar.gz``, because a real harvest rebuilds the
    directory whole before it tars it, and leaving only the tarball
    out made every such folder unreapable. The later snapshot puts
    both back, so a harvest that moves during preservation, when
    nobody should be rewriting it, still shows.
    """
    rows = []
    for p in _receipts(d):
        rel = p.relative_to(d)
        if rel.parts[0] in GENERATED or \
                (not harvest and rel.parts[0] in HARVEST_OUTPUT):
            continue
        rows.append((str(rel), *_stat_key(p.lstat()),
                     os.readlink(p) if p.is_symlink() else ""))
    return tuple(rows)


def preserve_hashes(d: Path) -> tuple[int, list[str]]:
    lines, links = [], []
    for p in _receipts(d):
        rel = p.relative_to(d)
        if rel.name in ("PRESERVED.sha256", "RETENTION.txt") and len(rel.parts) == 1:
            continue
        if p.is_symlink():
            links.append(f"{rel} -> {os.readlink(p)}")
        else:
            digest = hashlib.sha256()
            with p.open("rb") as f:  # a harvest shouldn't cost its size in RAM
                while chunk := f.read(1024 * 1024):
                    digest.update(chunk)
            lines.append(f"{digest.hexdigest()}  {rel}")
    out = d / "PRESERVED.sha256"
    if out.is_symlink():
        out.unlink()
    out.write_text("\n".join(lines) + "\n")
    return len(lines), links


class _Repo(NamedTuple):
    rel: str  # "." for the tree, else the submodule's path inside it
    head: str
    tree: str
    status: bytes
    raw: bytes
    diff: bytes
    gitlinks: tuple[tuple[str, str], ...]  # (path, commit) in HEAD


class _Identity(NamedTuple):
    done: tuple[tuple[int, ...], bytes]
    tar: tuple[int, ...] | None
    repos: tuple[_Repo, ...]
    uninitialized: tuple[str, ...]


def _git(tree: Path, label: str, *args: str) -> bytes:
    """One git call a decision rests on, as bytes, refusing on failure.

    A corrupt index makes ``git status`` exit 128 with nothing on
    stdout, which reads exactly like a clean tree to a caller that
    doesn't look. Bytes because a tracked file needn't be UTF-8, and
    its diff shouldn't crash the reaper on the way to the receipts.
    """
    r = run_bytes("git", "-C", str(tree), *args)
    if r.returncode != 0:
        raise _Refusal(
            f"git {' '.join(args)} failed rc={r.returncode} for {label}: "
            f"{r.stderr.decode('utf-8', 'replace').strip()[:200]}; "
            "the tree can't be judged")
    return r.stdout


def _sha(tree: Path, label: str, what: str) -> str:
    text = _git(tree, label, "rev-parse", what).decode("ascii", "replace").strip()
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", text):
        raise _Refusal(f"git rev-parse {what} for {label} answered "
                       f"{text[:80]!r}; the tree can't be judged")
    return text


def _gitlinks(listing: bytes) -> tuple[tuple[str, str], ...]:
    found = []
    for entry in listing.split(b"\0"):
        if not entry:
            continue
        meta, _, path = entry.partition(b"\t")
        parts = meta.split()
        if len(parts) == 3 and parts[0] == b"160000":
            found.append((os.fsdecode(path), parts[2].decode("ascii", "replace")))
    return tuple(found)


def _repo_identity(tree: Path, rel: str, repos: list[_Repo],
                   uninitialized: list[str]) -> None:
    label = "tree" if rel == "." else f"submodule {rel}"
    try:
        head = _sha(tree, label, "HEAD")
    except _Refusal as e:
        if rel != ".":
            raise
        raise _Refusal("tree is not a git checkout with a resolvable HEAD; "
                       f"it may be the only copy of its work ({e})") from e
    repo = _Repo(
        rel=rel, head=head, tree=_sha(tree, label, "HEAD^{tree}"),
        status=_git(tree, label, "status", "--porcelain"),
        raw=_git(tree, label, "diff", "--raw", "HEAD"),
        diff=_git(tree, label, "diff", "--binary", "HEAD"),
        gitlinks=_gitlinks(_git(tree, label, "ls-tree", "-r", "-z", "HEAD")))
    if _git(tree, label, "rev-parse", "--is-shallow-repository").strip() == b"true":
        # A shallow bundle claims a complete history and then won't
        # clone, since the parents past the boundary aren't anywhere in it.
        raise _Refusal(f"{label} is a shallow checkout; a bundle of it "
                       "wouldn't clone, so the commit isn't preserved")
    if b"extensions.partialclone=" in _git(tree, label, "config", "--list"):
        raise _Refusal(f"{label} is a partial clone; missing objects "
                       "aren't in that tree to bundle")
    for entry in _git(tree, label, "ls-files", "-v", "-z").split(b"\0"):
        if len(entry) > 2 and (entry[:1] == b"S" or entry[:1].islower()) \
                and (tree / os.fsdecode(entry[2:])).exists():
            raise _Refusal(f"{label} holds assume-unchanged or "
                           "skip-worktree files; status and the diff are "
                           "silent about edits to them")
    common = Path(os.fsdecode(
        _git(tree, label, "rev-parse", "--git-common-dir").strip()))
    lfs = (common if common.is_absolute() else tree / common) / "lfs" / "objects"
    if lfs.is_dir() and any(p.is_file() for p in lfs.rglob("*")):
        raise _Refusal(f"{label} holds LFS objects, which a git bundle "
                       "doesn't carry")
    if rel == ".":
        lines = repo.status.splitlines()
        untracked = [x for x in lines if x.startswith(b"??")]
        if untracked:
            shown = [x.decode("utf-8", "replace") for x in untracked[:8]]
            raise _Refusal(f"untracked files in tree: {shown}")
        if any(b"U" in x[:2] or x[:2] in (b"AA", b"DD") for x in lines):
            raise _Refusal("tree holds an unmerged conflict; its stages "
                           "aren't in a diff or a bundle of refs")
        if b"160000" in repo.raw:
            raise _Refusal("a submodule differs from HEAD; its contents "
                           "aren't in the tree diff")
    elif repo.status.strip():
        # Asked directly, because `ignore = all` leaves the superproject
        # silent about a submodule that's dirty or holding new files.
        raise _Refusal(f"submodule {rel} is dirty or holds untracked "
                       "files; only that checkout has them")
    repos.append(repo)
    for path, commit in repo.gitlinks:
        sub_rel = path if rel == "." else f"{rel}/{path}"
        sub = tree / path
        if sub.is_symlink():
            raise _Refusal(f"submodule {sub_rel} is a symlink")
        if not sub.exists() or (sub.is_dir() and not any(sub.iterdir())):
            uninitialized.append(sub_rel)  # the gitlink rides in the bundle
            continue
        if not (sub / ".git").exists():
            raise _Refusal(f"submodule {sub_rel} holds files but no git "
                           "checkout; only that folder has them")
        first = len(repos)
        _repo_identity(sub, sub_rel, repos, uninitialized)
        if repos[first].head != commit:
            raise _Refusal(f"submodule {sub_rel} HEAD {repos[first].head} "
                           f"differs from the gitlink {commit}")


def _identity(d: Path) -> _Identity:
    """What the folder is right now, compared across every long step.

    Status alone isn't enough: a file that was already dirty and gets
    edited again reads the same, so the binary diff is part of the
    identity, and DONE carries its bytes and its times because a rerun
    rewriting the same marker is still a rerun.
    """
    done = d / "DONE"
    try:
        done_key = (_stat_key(done.lstat()), done.read_bytes())
    except OSError as e:
        raise _Refusal(f"DONE can't be read ({e})") from e
    try:
        tar_key: tuple[int, ...] | None = _stat_key((d / "tree.tar.gz").lstat())
    except FileNotFoundError:
        tar_key = None
    repos: list[_Repo] = []
    uninitialized: list[str] = []
    _repo_identity(d / "tree", ".", repos, uninitialized)
    return _Identity(done=done_key, tar=tar_key, repos=tuple(repos),
                     uninitialized=tuple(uninitialized))


def _changed(before: _Identity, after: _Identity, when: str) -> str | None:
    if before == after:
        return None
    parts = []
    if before.done != after.done:
        parts.append("DONE")
    if before.tar != after.tar:
        parts.append("tree.tar.gz")
    old = {r.rel: r for r in before.repos}
    new = {r.rel: r for r in after.repos}
    for rel in sorted(old.keys() | new.keys()):
        if old.get(rel) != new.get(rel):
            parts.append("tree" if rel == "." else f"submodule {rel}")
    if before.uninitialized != after.uninitialized:
        parts.append("which submodules are initialized")
    return (f"the folder changed {when} ({', '.join(parts)}); a rerun may "
            "own it now, so it stays whole")


def _harvest_blocker(d: Path) -> str | None:
    """A harvest nobody can refresh, judged against the receipts."""
    harvest = d / "harvest.tar.gz"
    if (d / "harvest.py").is_file() or not harvest.is_file():
        return None  # a script always reruns; no harvest is the receipts' job
    if harvest.stat().st_size == 0:
        return "harvest.tar.gz is empty; nothing was harvested"
    candidates = [p for p in _receipts(d)
                  if p != harvest and not p.is_symlink()
                  and p.relative_to(d).parts[0] not in GENERATED
                  and p.relative_to(d).parts[0] not in HARVEST_OUTPUT]
    if (d / "tree.tar.gz").is_file():
        candidates.append(d / "tree.tar.gz")
    if not candidates:
        return None
    newest = max(candidates, key=lambda p: p.stat().st_mtime_ns)
    if harvest.stat().st_mtime_ns < newest.stat().st_mtime_ns:
        return (f"harvest.tar.gz is older than {newest.relative_to(d)} and "
                "the folder has no harvest.py to refresh it")
    return None


def _refresh_harvest(d: Path, actions: list[str]) -> str | None:
    """Run the folder's harvest, every time, and make it prove it wrote.

    The grace hour exists because reruns reuse trees, so a tarball from
    the first harvest can't be assumed to describe the receipts beside
    it now. A script that exits quietly without rewriting anything has
    refreshed nothing, and falling back to the stale tarball is the
    failure this replaces.
    """
    harvest, script = d / "harvest.tar.gz", d / "harvest.py"
    if not script.is_file():
        actions.append("harvest.tar.gz is newer than the receipts and the "
                       "folder has no harvest.py" if harvest.is_file() else
                       "no harvest.py in the folder; the receipts in place "
                       "are the preservation")
        return None
    was = _stat_key(harvest.lstat()) if harvest.exists() or \
        harvest.is_symlink() else None
    try:
        r = subprocess.run([sys.executable, str(script)], cwd=d,
                           capture_output=True, text=True,
                           timeout=HARVEST_TIMEOUT)
        said = (r.stdout + r.stderr).strip().replace("\n", "; ")[:300]
        actions.append(f"{'refreshed' if was else 'ran'} own harvest.py "
                       f"rc={r.returncode}: {said}")
        ok = r.returncode == 0
    except subprocess.TimeoutExpired:
        actions.append(f"harvest.py timed out after {int(HARVEST_TIMEOUT)}s")
        ok = False
    except OSError as e:
        actions.append(f"harvest.py couldn't start ({e})")
        ok = False
    if not ok or not harvest.is_file() or harvest.stat().st_size == 0:
        return "harvest.py failed or left no harvest; nothing deleted"
    if was is not None and _stat_key(harvest.lstat()) == was:
        return ("harvest.py didn't rewrite harvest.tar.gz, so the tarball "
                "may describe an earlier run; nothing deleted")
    return None


def _bundle(tree: Path, dest: Path, shown: str, head: str, label: str) -> str:
    """Every ref of one checkout, verified before it takes its place.

    ``HEAD --all --reflog`` rather than ``HEAD`` alone, because a side
    branch, a stash, and a commit somebody reset away are work that
    exists only in that tree too. The bundle
    lands by rename from a temporary name, so a failure leaves no
    half-written file where a later reader would trust it.
    """
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_name(f".{dest.name}.tmp{os.getpid()}")
    tmp.unlink(missing_ok=True)
    try:
        _git(tree, label, "bundle", "create", str(tmp), "HEAD", "--all", "--reflog")
        _git(tree, label, "bundle", "verify", str(tmp))
        heads = _git(tree, label, "bundle", "list-heads", str(tmp)) \
            .decode("utf-8", "replace")
        if [head, "HEAD"] not in [x.split() for x in heads.splitlines()]:
            raise _Refusal(f"the bundle for {label} doesn't name HEAD "
                           f"{head}; the commit isn't preserved")
        if tmp.stat().st_size == 0:
            raise _Refusal(f"the bundle for {label} is empty")
        os.replace(tmp, dest)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise
    return (f"kept {shown} (git bundle create HEAD --all --reflog, verified, "
            f"{dest.stat().st_size} bytes)")


def _preserve_tree(d: Path, identity: _Identity, actions: list[str]) -> None:
    main = identity.repos[0]
    diff_path = d / "reap-tree-dirty.diff"
    if main.status.strip():
        if not main.diff:
            raise _Refusal("the tree is dirty but git diff --binary HEAD is "
                           "empty; the change can't be saved")
        if diff_path.is_symlink():
            diff_path.unlink()
        diff_path.write_bytes(b"# status at reap:\n" + main.status + b"\n" +
                              main.diff)
        actions.append("saved reap-tree-dirty.diff (git diff --binary HEAD)")
    elif diff_path.exists() or diff_path.is_symlink():
        diff_path.unlink()  # a refused reap's diff doesn't describe this tree
        actions.append("removed a stale reap-tree-dirty.diff; the tree is clean")
    actions.append(_bundle(d / "tree", d / "reap-head.bundle",
                           "reap-head.bundle", main.head, "tree"))
    bundles = d / "reap-submodule-bundles"
    if bundles.is_symlink():
        bundles.unlink()
    elif bundles.exists():
        shutil.rmtree(bundles)
    for repo in identity.repos[1:]:
        dest = bundles / f"{repo.rel}.bundle"
        actions.append(_bundle(d / "tree" / repo.rel, dest,
                               str(dest.relative_to(d)), repo.head,
                               f"submodule {repo.rel}"))
    for rel in identity.uninitialized:
        actions.append(f"submodule {rel} isn't initialized; its gitlink "
                       "rides in reap-head.bundle")


def _kept(d: Path, why: list[str], actions: list[str] | None = None,
          rewait: bool = False) -> dict[str, object]:
    row: dict[str, object] = {"name": d.name, "kept": why}
    if actions:
        row["actions"] = actions
    if rewait:
        # Waiting is what this folder needs, not a person: something
        # arrived, is live, or hasn't served its grace yet. The waiter
        # loop consumes the flag; a sweep simply reports it.
        row["rewait"] = True
    return row


def _moved_since(d: Path,
                 receipts: tuple[tuple[object, ...], ...] | None) -> bool:
    """Did a receipt arrive after the snapshot, whoever brought it?

    A mount that arrived meanwhile stays unread and counts as moved,
    since the wait knows how to poll through one.
    """
    if receipts is None:
        return False
    if _mount_blockers(d):
        return True
    try:
        return _receipt_fingerprint(d, harvest=False) != receipts
    except OSError:
        return True


def _grace_blocker(d: Path, grace: float) -> str | None:
    """Grace judged inside the reap, on the run's own receipts.

    The reaper's output and the harvest it rewrites don't count here,
    or every reap would refuse itself. What does count is what the
    wait measures, so controls that finished in the gap between the
    wait and this snapshot still earn their hour.
    """
    if not grace:
        return None
    age = time.time() - newest_receipt_mtime(d, own=False)
    if age >= grace:
        return None
    return (f"grace not elapsed (receipts {int(age)}s old, "
            f"want {int(grace)}s)")


def _still_the_same(d: Path, before: _Identity, when: str) -> list[str]:
    """Blockers first, since a mount that arrived meanwhile stays unread."""
    why = blockers(d)
    if why:
        return why
    try:
        after = _identity(d)
    except _Refusal as e:
        return [f"the folder changed {when}, or can't be judged any "
                f"more: {e}; it stays whole"]
    changed = _changed(before, after, when)
    return [changed] if changed else []


def reap(d: Path, apply: bool, grace: float = 0.0) -> dict[str, object]:
    why = blockers(d)
    if why:
        return _kept(d, why, rewait=True)
    tree, tar = d / "tree", d / "tree.tar.gz"
    if not tree.is_dir() and not tar.exists():
        return _kept(d, ["already reaped (no tree or tree.tar.gz)"])
    if not tree.is_dir():
        return _kept(d, ["tree/ is gone but tree.tar.gz remains; its "
                         "identity can't be judged, so a person decides"])
    actions: list[str] = []
    receipts: tuple[tuple[object, ...], ...] | None = None
    try:
        # The receipts come first, before the identity, the sizing and
        # the harvest, because every one of those can take minutes on
        # a hot host. Fast controls that finish inside any of them
        # remove their own keep and leave no unit or process behind,
        # so a snapshot taken after the harvest made their receipts
        # the baseline and deleted the tree seconds later, grace
        # unserved. Grace is judged against the same moment, for the
        # controls that finished in the gap before this snapshot.
        receipts = _receipt_fingerprint(d, harvest=False)
        if blocker := _grace_blocker(d, grace):
            return _kept(d, [blocker], rewait=True)
        before = _identity(d)
        if (d / "RETENTION.txt").is_symlink():
            raise _Refusal("RETENTION.txt is a symlink; the record wouldn't "
                           "stay with the receipts")
        blocker = _harvest_blocker(d)
        if blocker:
            return _kept(d, [blocker], rewait=_moved_since(d, receipts))
        sizes = {n: du(d / n) for n in DISPOSABLE if (d / n).exists()}
        if apply:
            blocker = _refresh_harvest(d, actions)
            if blocker:
                return _kept(d, [blocker], actions,
                             rewait=_moved_since(d, receipts))
            # The world may have moved while the harvest ran; judge again,
            # identity and receipts included, because a finished rerun
            # leaves no unit or process behind to notice it by. The
            # identity alone isn't enough: controls that leave the
            # commit alone move neither DONE nor the tree.
            why = _still_the_same(d, before, "during the harvest")
            if why:
                return _kept(d, why, actions, rewait=True)
            preserved = _receipt_fingerprint(d)
            if tuple(r for r in preserved
                     if str(r[0]).split("/", 1)[0]
                     not in HARVEST_OUTPUT) != receipts:
                return _kept(d, ["a receipt changed after the reap began, "
                                 "during the identity, the sizing or the "
                                 "harvest; a rerun may own the folder now, "
                                 "so it stays whole"], actions, rewait=True)
            _preserve_tree(d, before, actions)
            hashed, links = preserve_hashes(d)
            why = _still_the_same(d, before, "while it was being preserved")
            if why:
                return _kept(d, why, actions, rewait=True)
            if _receipt_fingerprint(d) != preserved:
                return _kept(d, ["a receipt changed while the folder was "
                                 "being preserved; a rerun may own it now, "
                                 "so it stays whole"], actions, rewait=True)
            _write_retention(d, sizes, hashed, links, before, actions)
            r = run("nice", "-n", "19", "ionice", "-c", "3", "rm", "-rf",
                    "--one-file-system", "--", str(tree))
            if r.returncode != 0 or tree.exists():
                _append_retention(d, f"deletion failed: rm tree "
                                  f"rc={r.returncode} {r.stderr[:200]}\n\n")
                return _kept(d, [f"rm tree rc={r.returncode} {r.stderr[:200]}"],
                             actions)
            try:
                tar.unlink(missing_ok=True)
            except OSError as e:
                _append_retention(d, f"tree/ deleted, but tree.tar.gz "
                                  f"couldn't be ({e})\n\n")
                return _kept(d, [f"tree/ deleted, but tree.tar.gz remains ({e})"],
                             actions)
            _append_retention(
                d, f"completed={time.strftime('%Y-%m-%dT%H:%M:%S%z')} "
                   "deleted tree/ and tree.tar.gz only\n\n")
    except (_Refusal, OSError) as e:
        # A refusal judged against a folder that has since moved may
        # not be a refusal at all, since controls mid-flight hold
        # untracked files and half-written receipts of their own.
        return _kept(d, [str(e)], actions, rewait=_moved_since(d, receipts))
    main = before.repos[0]
    return {"name": d.name, "reaped_bytes": sum(sizes.values()), "sizes": sizes,
            "head": main.head, "tree": main.tree,
            "dirty": main.status.decode("utf-8", "replace").strip().splitlines(),
            "actions": actions, "applied": apply}


def _append_retention(d: Path, text: str) -> None:
    with (d / "RETENTION.txt").open("a") as f:
        f.write(text)
        f.flush()
        os.fsync(f.fileno())


def _write_retention(d: Path, sizes: dict[str, int], hashed: int,
                     links: list[str], identity: _Identity,
                     actions: list[str]) -> None:
    """The record, before the deletion it justifies.

    Written after, it would leave a crash in between with nothing
    saying why the tree went. The completion line follows the deletion,
    so the two together also say how far a failed reap got.
    """
    main = identity.repos[0]
    _append_retention(
        d,
        f"reaping={time.strftime('%Y-%m-%dT%H:%M:%S%z')} "
        f"host={os.uname().nodename}\n"
        f"scope: deleting tree/ and tree.tar.gz only ({sizes}); ignored "
        f"files go with the tree, since ignored means disposable\n"
        f"kept: every receipt in place ({hashed} files hashed in "
        f"PRESERVED.sha256), reap-head.bundle for every ref, a bundle per "
        f"initialized submodule, and any dirty tracked diff\n"
        + "".join(f"kept symlink, not hashed: {x}\n" for x in links)
        + "why-safe: DONE present, no running unit or process naming the "
          "folder, no mount, Eden checkout or loop source touching it, and "
          "every command those checks rest on succeeded; the harvest was "
          "refreshed or proven newer than the receipts, and DONE, the "
          "tarball, each checkout and the receipts read unchanged before "
          "the harvest, after it, and immediately before deleting; "
          f"head={main.head} tree={main.tree}\n"
        + "".join(a + "\n" for a in actions))


def newest_receipt_mtime(d: Path, own: bool = True) -> float:
    """Newest receipt write, so a rerun's fresh markers restart grace.

    Top-level files plus ``logs/`` only; the tree itself is disposable,
    and walking it is exactly what this script exists to avoid. Links
    count by their own times, since following one could lead anywhere.
    The wait counts the reaper's own files too, which can only make
    it wait longer; the reap's own grace check leaves them out, since
    a harvest it just rewrote isn't the run asking for another hour.
    """
    def times(here: Path, top: bool = False) -> list[float]:
        found = []
        for e in here.iterdir():
            if top and not own and (e.name in GENERATED
                                    or e.name in HARVEST_OUTPUT):
                continue
            st = e.lstat()
            if stat.S_ISREG(st.st_mode) or stat.S_ISLNK(st.st_mode):
                found.append(st.st_mtime)
        return found

    found = times(d, top=True)
    logs = d / "logs"
    if logs.is_dir() and not logs.is_symlink():
        found += times(logs)
    return max(found, default=0.0)


def wait_terminal(d: Path, grace: float, bound: float,
                  poll: float = 30.0) -> list[str]:
    """Wait until the folder is reapable and grace has passed.

    Returns the blockers still standing when the bound runs out, or an
    empty list when the folder is ready. ``KEEP-TREE`` and a missing
    ``DONE`` end the wait at once, since neither is something to
    out-wait; a live unit is, because a rerun finishing is the point.
    Receipts are only read once nothing blocks, so waiting out a mount
    never stats the mount.
    """
    start = time.monotonic()
    while True:
        why = blockers(d)
        if MARKER_BLOCKERS & set(why):
            # blockers() samples the markers before it scans units
            # and processes, and controls can remove the keep while
            # that scan is still running on a hot host. A stale
            # sample mustn't end the wait, because --detach can't
            # tell this waiter from a live one when it collides
            # with it. Rechecking the markers themselves is cheap
            # and safe here, since a mount blocker returns on its
            # own and never reaches this line.
            if (d / "KEEP-TREE").exists() \
                    or not (d / "DONE").is_file():
                return why
            if time.monotonic() - start >= bound:
                # The markers are gone, so the stale sample isn't a
                # record anyone can lean on. What comes back has to
                # make the caller leave REAPER-FAILED instead.
                return [w for w in why if w not in MARKER_BLOCKERS] or \
                    ["the keep went away as the bound ran out, before "
                     "grace could be judged again"]
            continue
        if not why:
            age = time.time() - newest_receipt_mtime(d)
            if age >= grace:
                return []
            why = [f"grace not elapsed (receipts {int(age)}s old, "
                   f"want {int(grace)}s)"]
        if time.monotonic() - start >= bound:
            return why
        time.sleep(min(poll, max(0.05, bound - (time.monotonic() - start))))


def _unit_is_waiter(unit: str, name: str, root: Path) -> bool:
    """Is this loaded unit a live waiter for this folder?

    A name alone doesn't prove it, and neither does a command that
    merely names the script and the folder: a run with no wait in it
    passed that test, and so did a same-named folder under another
    root. The unit has to be up and not exited, and its argv has to
    be the one ``detach`` itself launches -- applying, waiting a
    real bound, for this root and this folder -- before a collision
    counts as a reaper already armed. What makes the collision safe
    is the waiter loop, which polls again whenever the folder
    changes under its reap and leaves a marker when it can't, so
    ``--waiter-loop`` is part of that argv rather than a comment
    about it. A waiter armed before the loop existed carries an
    otherwise identical command, and refreshing the folder's reaper
    on disk doesn't change the code that process already loaded.
    """
    r = run("systemctl", "--user", "show", unit,
            "--property=LoadState,ActiveState,SubState,ExecStart")
    if r.returncode != 0:
        return False
    props: dict[str, str] = {}
    for line in r.stdout.splitlines():
        key, found, value = line.partition("=")
        if found:
            props[key] = value
    if props.get("ActiveState") not in ("active", "activating",
                                        "reloading") \
            or props.get("SubState") in ("exited", "dead", "failed"):
        return False
    argv = props.get("ExecStart", "")
    if shown := re.search(r"argv\[\]=(.*?) ;", argv):
        argv = shown.group(1)
    number = r"[0-9]+(?:\.[0-9]*)?(?:[eE][+-]?[0-9]+)?"
    m = re.search(
        r"(?:^|[\s/])farm_reaper\.py --apply --root " + re.escape(str(root)) +
        r" --grace-seconds " + number +
        r" --wait-terminal (" + number + r") --waiter-loop --only "
        + re.escape(name) +
        r"(?=$|[\s;])", argv)
    return m is not None and float(m.group(1)) > 0


def _arming_failed(name: str, root: Path, why: str) -> None:
    """Leave the reason in the folder, not only on a swallowed stderr."""
    text = (f"no reaper is armed for {name} at "
            f"{time.strftime('%Y-%m-%dT%H:%M:%S%z')}: {why}\n"
            "the tree stays whole until a manual sweep or another "
            "script exit arms one\n")
    try:
        if (root / name).is_dir() and not (root / name).is_symlink():
            (root / name / "REAPER-FAILED").write_text(text)
    except OSError as e:
        text += f"(REAPER-FAILED couldn't be written either: {e})\n"
    print("farm-reaper: " + text.strip())


def _clear_arming_failed(name: str, root: Path) -> None:
    try:
        (root / name / "REAPER-FAILED").unlink()
    except OSError:
        pass


def _wait_and_reap(d: Path, root: Path, apply: bool, grace: float,
                   bound: float) -> dict[str, object]:
    """Wait, reap, and wait again when the folder changed under the reap.

    This loop is what a loaded unit's name couldn't prove. The
    detached process spends its last phase outside the wait entirely,
    in a harvest that may run for minutes, and fast controls finishing
    there remove their own keep before anyone rechecks. Their trap
    collides with this unit and returns success, so this process owns
    the outcome either way: a folder that changed, went live or hasn't
    served its grace gets a fresh bound and another wait, and a folder
    that waiting can't fix gets ``REAPER-FAILED`` naming the reason. A
    marker is its own record, a mount mustn't be written to, and an
    already reaped folder needs nobody, so those three get no file.
    The window between the last recheck and the deletion itself stays,
    since closing it would take a lock the controls also hold; the
    docs promise no more than this loop gives.
    """
    row: dict[str, object] = {}
    for _attempt in range(REWAIT_ATTEMPTS):
        # The wait judges mounts before it stats anything, so a
        # transient one is polled through rather than ending the
        # detached reaper on its first look. What a folder is gets
        # checked only once the wait comes back clean.
        why = wait_terminal(d, grace, bound)
        if why:
            row = {"name": d.name, "kept": why}
            if apply and not MARKER_BLOCKERS & set(why) \
                    and not _mount_blockers(d):
                # The bound ran out on grace or a live blocker, a
                # polling waiter near its bound included.
                _arming_failed(d.name, root,
                               "the waiter's bound ran out with "
                               + "; ".join(why))
            return row
        if d.is_symlink() or not d.is_dir():
            return {"name": d.name,
                    "kept": ["not a top-level farm-* directory"]}
        row = reap(d, apply, grace)
        if not row.pop("rewait", False):
            kept = row.get("kept")
            if apply and isinstance(kept, list) and kept \
                    and not _mount_blockers(d) \
                    and ((d / "tree").exists()
                         or (d / "tree.tar.gz").exists()):
                _arming_failed(d.name, root,
                               "the waiter kept the folder: "
                               + "; ".join(str(x) for x in kept))
            return row
    kept = row.get("kept")
    if apply and not _mount_blockers(d):
        _arming_failed(
            d.name, root,
            f"the folder changed or went live under {REWAIT_ATTEMPTS} "
            "reap attempts, so the waiter stopped rather than waiting "
            "forever; last word was "
            + ("; ".join(str(x) for x in kept)
               if isinstance(kept, list) else "a changed folder"))
    return row


def detach(name: str, root: Path, grace: float) -> int:
    if os.environ.get("FARM_KEEP_TREE", "") not in ("", "0"):
        print(f"farm-reaper: FARM_KEEP_TREE set; not arming a reaper for {name}")
        return 0
    cmd = ["systemd-run", "--user", "--collect", f"--unit=reap-{name}",
           "--description=farm reaper", "--nice=19", sys.executable,
           str(Path(__file__).resolve()), "--apply", "--root", str(root),
           "--grace-seconds", str(grace),
           "--wait-terminal", str(grace + 6 * 3600), "--waiter-loop",
           "--only", name]
    # Controls rearm into a unit that's often still loaded, and the
    # two ways that happens need opposite answers. A waiter that saw
    # the controls' KEEP-TREE ended its wait and is being collected,
    # so a plain collision followed by || true left nobody behind.
    # The other waiter may not be polling at all, since it can be
    # inside its reap while fast controls finish; its loop is what
    # sends it back to waiting when the receipts have moved, and a
    # marker is what it leaves when waiting can't fix the folder.
    # Retrying separates a collected unit from that live one, and the
    # argv check says the live one really is this folder's waiter.
    r = run(*cmd)
    why = (r.stdout + r.stderr).strip()
    for delay in (0.1, 0.3, 0.7, 1.5):
        if r.returncode == 0 or "already" not in why:
            break
        time.sleep(delay)
        r = run(*cmd)
        why = (r.stdout + r.stderr).strip()
    if r.returncode == 0:
        _clear_arming_failed(name, root)
        if why:
            print(why)
        return 0
    unit = f"reap-{name}.service"
    if "already" in why and _unit_is_waiter(unit, name, root):
        _clear_arming_failed(name, root)
        print(f"farm-reaper: {unit} is already armed for {name}; "
              "that waiter waits again if the folder changed under "
              "its reap, and leaves REAPER-FAILED when waiting can't "
              "fix it, so no second waiter is needed")
        return 0
    _arming_failed(name, root,
                   why or f"systemd-run failed rc={r.returncode}")
    return r.returncode or 2


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--apply", action="store_true",
                    help="delete (default: dry run)")
    ap.add_argument("--only", nargs="+", metavar="NAME",
                    help="restrict to these folders; exit 2 if one is kept")
    ap.add_argument("--root", default=str(ROOT))
    ap.add_argument("--detach", metavar="NAME",
                    help="arm a detached reaper for one folder and exit")
    ap.add_argument("--grace-seconds", type=float, default=None,
                    help="receipt age required before reaping "
                         "(default 3600 detached, 0 manual)")
    ap.add_argument("--wait-terminal", type=float, default=0.0, metavar="SECONDS",
                    help="wait this long for blockers and grace to clear")
    ap.add_argument("--waiter-loop", action="store_true",
                    help="the detached waiter's own marker: this process "
                         "waits again when the folder changes under its "
                         "reap, which is what --detach checks before it "
                         "believes a collision")
    args = ap.parse_args(argv)
    root = _resolved_root(str(Path(args.root)))
    if args.detach:
        if not NAME.match(args.detach):
            print(f"farm-reaper: {args.detach!r} is not a farm-* folder name")
            return 2
        return detach(args.detach, root,
                      3600.0 if args.grace_seconds is None else args.grace_seconds)
    # Before the root is listed, sized, or statted: a sweep can't learn
    # the names under a hung mount, and it shouldn't try.
    why = _root_blockers(root)
    # A named waiter exists to out-wait a mount that's tearing down
    # or a host list that failed once, and it already has its names,
    # so it doesn't need to list or stat the root to begin polling.
    # A sweep still refuses here, since listing is how it learns any.
    waiting = bool(args.wait_terminal and args.only)
    if why and not waiting:
        print("farm-reaper: " + "; ".join(why))
        return 2
    if not why and not root.is_dir():
        print(f"farm-reaper: {root} isn't a directory")
        return 2
    grace = 0.0 if args.grace_seconds is None else args.grace_seconds
    # Names only: even is_dir here would stat a folder that's a
    # mountpoint, before its mount blockers had their say.
    names: list[str] = args.only or sorted(
        p.name for p in root.glob("farm-*"))
    free = "unjudged" if why else str(shutil.disk_usage(root).free)
    print(f"host={os.uname().nodename} apply={args.apply} "
          f"free_before={free}", flush=True)
    rows: list[dict[str, object]] = []
    for name in names:
        d = root / name
        if not NAME.match(name):
            row: dict[str, object] = {"name": name,
                                      "kept": ["not a top-level farm-* directory"]}
        elif (mount_why := _mount_blockers(d)) and not args.wait_terminal:
            # Before is_dir, which would follow a link into the mount.
            row = {"name": name, "kept": mount_why}
        elif args.wait_terminal:
            row = _wait_and_reap(d, root, args.apply, grace,
                                 args.wait_terminal)
        elif d.is_symlink() or not d.is_dir():
            if not args.only and not d.is_symlink():
                continue  # a sweep doesn't report every farm-*.log beside them
            row = {"name": name, "kept": ["not a top-level farm-* directory"]}
        elif grace and (why := blockers(d)):
            row = {"name": name, "kept": why}
        elif grace and time.time() - newest_receipt_mtime(d) < grace:
            row = {"name": name, "kept": ["grace not elapsed"]}
        else:
            row = reap(d, args.apply, grace)
        rows.append(row)
        print(json.dumps(row), flush=True)
    total = sum(v for r in rows
                if isinstance((v := r.get("reaped_bytes")), int))
    print(f"TOTAL reaped_folders={sum('reaped_bytes' in r for r in rows)} "
          f"kept={sum('kept' in r for r in rows)} bytes={total} "
          f"GB={total / 1e9:.2f} GiB={total / 2 ** 30:.2f}")
    print("free_after=" + (free if free == "unjudged"
                           else str(shutil.disk_usage(root).free)))
    return 2 if args.only and any("kept" in r for r in rows) else 0


if __name__ == "__main__":
    raise SystemExit(main())
