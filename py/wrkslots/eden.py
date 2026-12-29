"""Eden checkout support for wrkslots (#1204 wrkslots-eden-checkouts).

An Eden checkout is a second checkout kind beside git worktrees. This
module holds the pure, fake-friendly logic: host-wide cap accounting,
redirection and usage parsing, Sapling salvage commands, and the
remove verification. Process execution is injected as a runner so
unit tests never touch a real daemon; ``cli.py`` supplies the real
runner. Nothing here creates or removes a checkout by itself.
"""

from __future__ import annotations

import bz2
import errno
import hashlib
import inspect
import io
import itertools
import json
import os
import re
import shlex
import socket
import stat
import subprocess
import sys
import time
import zlib
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol

#: Per-host cap on OUTER Eden checkouts (#1566). Checkouts inside the
#: worktrees image are bounded by the image's disk and are reported
#: separately, never counted here.
HOST_CAP = 3

#: Name of the daemon state dir wrkslots gives each Eden slot
#: (``<slot>/.eden-state``). Only state dirs with this name are
#: instances wrkslots manages, and only those are ever queried by the
#: host cap census (#2313).
MANAGED_STATE_DIR_NAME = ".eden-state"

#: The census never invokes eden against the user's default instance
#: and never reads its files (the owner's rule: agents never touch
#: it, #2313). It doesn't need to: the kernel mount table lists a FUSE
#: checkout whatever daemon serves it, so unmanaged clones count as
#: measured rather than as an assumed reserve.

#: Fixed markers stored in the git-shaped fields of an Eden row. The
#: live Eden facts (state dir, revision, targets) are always queried
#: from the daemon, never trusted from these markers.
EDEN_BRANCH = "eden"
EDEN_REMOTE = "eden"
EDEN_LANDED_REF = "refs/remotes/eden/main"

#: Runner: argv -> (return code, stdout, stderr).
Runner = Callable[[Sequence[str]], tuple[int, str, str]]

#: Parent content can be binary, so it never travels through the
#: text runner.  A streaming bytes call (#3187): the caller names the size it
#: already knows before anything spawns, the runner hands stdout to
#: the sink in chunks and never past that size, and the count it
#: returns reads one past the size when the command produced more.
BytesRunner = Callable[
    [Sequence[str], int, Callable[[bytes], None]], tuple[int, int, str]
]


class EdenError(RuntimeError):
    """An Eden operation could not be completed safely."""


class UnqueryableEdenError(EdenError):
    """The daemon's answer cannot be trusted, so it must not be started blindly.

    Raised when ``eden info`` cannot be run, times out, returns output
    that does not parse, or answers for a different mount: in every such
    case the daemon's state is unknown rather than down.
    """


class EdenDaemonDownError(EdenError):
    """``eden info`` ran but the daemon does not answer, so it may be started."""


#: Per-call budgets for the restart verb (#1977): a hung FUSE query must
#: refuse its own slot, never stall the remaining slots.
INFO_TIMEOUT_SECONDS = 15.0
START_TIMEOUT_SECONDS = 60.0

#: Budgets for the daemon-requiring probe (#2758): the socket connect
#: itself is short, the manager queries are short, and the host mount
#: read runs inside a transient service the manager itself times out.
SOCKET_TIMEOUT_SECONDS = 5.0
MANAGER_SHOW_TIMEOUT_SECONDS = 10.0
MANAGER_PROBE_TIMEOUT_SECONDS = 20.0
MANAGER_PROBE_RUNTIME_SECONDS = 15


@dataclass(frozen=True)
class Redirection:
    """One redirected path of an Eden checkout."""

    repo_path: str
    kind: str
    target: str


@dataclass(frozen=True)
class CheckoutInfo:
    """Facts ``eden info`` reports for one mount."""

    mount: str
    state_dir: str
    backing_repo: str
    revision: str
    # ``working_copy_parent`` is Sapling's ``.``, while
    # ``checked_out_revision`` (``revision``) can lag it after a
    # commit. Older daemons may not report the parent at all.
    working_copy_parent: str | None = None

    @property
    def current_revision(self) -> str:
        """The revision Sapling's ``.`` must equal."""

        return self.working_copy_parent or self.revision


def config_dirs_from_cmdlines(cmdlines: Sequence[str]) -> tuple[str, ...]:
    """Eden state dirs named by running daemons' ``--edenDir`` flags."""

    found: list[str] = []
    for line in cmdlines:
        parts = line.split()
        for index, part in enumerate(parts):
            if part == "--edenDir" and index + 1 < len(parts):
                value = parts[index + 1]
                if value not in found:
                    found.append(value)
            elif part.startswith("--edenDir="):
                value = part.partition("=")[2]
                if value and value not in found:
                    found.append(value)
    return tuple(sorted(found))


def discover_config_dirs(
    cmdlines: Sequence[str], known: Sequence[str]
) -> tuple[str, ...]:
    """Every Eden state dir to count: daemon-reported plus known ones."""

    merged = list(config_dirs_from_cmdlines(cmdlines))
    for value in known:
        if value not in merged:
            merged.append(value)
    return tuple(sorted(merged))


def is_managed_state_dir(config_dir: str) -> bool:
    """Whether ``config_dir`` is a wrkslots slot's own daemon state dir (#2313).

    Judged by name alone, with no filesystem access, so deciding never
    touches an instance wrkslots does not manage.
    """

    return os.path.basename(os.path.normpath(config_dir)) == MANAGED_STATE_DIR_NAME


def split_managed_config_dirs(
    config_dirs: Sequence[str],
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Split state dirs into (managed, unmanaged) (#2313).

    Unmanaged dirs (the user's default instance, or any instance another
    tool runs) are never queried; callers report them by path only.
    """

    managed: list[str] = []
    unmanaged: list[str] = []
    for config_dir in config_dirs:
        (managed if is_managed_state_dir(config_dir) else unmanaged).append(
            config_dir
        )
    return tuple(managed), tuple(unmanaged)


def parse_mount_list(stdout: str) -> tuple[str, ...]:
    """Mount paths from ``eden list`` output, one per line."""

    return tuple(
        line.strip() for line in stdout.splitlines() if line.strip()
    )


def checkouts_by_state_dir(
    runner: Runner, config_dirs: Sequence[str]
) -> tuple[tuple[str, str], ...]:
    """Every Eden mount of the managed state dirs, with the dir that lists it.

    Deduplicated by mount path; the first state dir that lists a mount
    owns it. Fail-closed: a state dir whose daemon cannot be queried
    raises, so an uncertain count never reads as room under the cap.
    Only wrkslots-managed state dirs may be queried (#2313): an
    unmanaged dir raises before any eden call, so the user's default
    instance is never invoked; callers filter with
    :func:`split_managed_config_dirs` first.
    """

    managed, unmanaged = split_managed_config_dirs(config_dirs)
    if unmanaged:
        raise EdenError(
            "refusing to query Eden state dirs wrkslots does not manage: "
            + ", ".join(unmanaged)
        )
    pairs: list[tuple[str, str]] = []
    seen: set[str] = set()
    for config_dir in managed:
        rc, stdout, stderr = runner(
            ["eden", "--config-dir", config_dir, "list"]
        )
        if rc != 0:
            raise EdenError(
                f"cannot list Eden checkouts in {config_dir}: "
                f"{stderr.strip() or stdout.strip() or 'eden list failed'}"
            )
        for listed in parse_mount_list(stdout):
            # A configured but unmounted checkout still counts, under
            # its own path rather than the rendered suffix.
            mount = listed.removesuffix(" (not mounted)")
            if mount not in seen:
                seen.add(mount)
                pairs.append((mount, config_dir))
    return tuple(pairs)


def not_mounted_mounts(stdout: str) -> tuple[str, ...]:
    """Mounts ``eden list`` reports as ``(not mounted)`` (#1805).

    Eden keeps a checkout in the list after removing it, rendered as
    ``<mount> (not mounted)``; such a checkout has no working copy left
    to probe, so salvage prechecks against it can only fail.
    """

    suffix = " (not mounted)"
    found: list[str] = []
    for line in stdout.splitlines():
        stripped = line.strip()
        if stripped.endswith(suffix):
            found.append(stripped[: -len(suffix)])
    return tuple(found)


def count_checkouts(runner: Runner, config_dirs: Sequence[str]) -> tuple[str, ...]:
    """All Eden mounts of the managed state dirs, deduplicated by mount path.

    Fail-closed and managed-only like :func:`checkouts_by_state_dir`.
    """

    return tuple(mount for mount, _state in checkouts_by_state_dir(runner, config_dirs))


@dataclass(frozen=True)
class HostMount:
    """One host mount-table row, reduced to what the census needs."""

    mount_point: str
    fstype: str
    source: str
    device: str = ""
    root: str = "/"


@dataclass(frozen=True)
class CensusCheckout:
    """One checkout the host cap census found, in either source."""

    mount: str
    aliases: tuple[str, ...] = ()
    state_dir: str | None = None


def mounted_eden_aliases(
    rows: Sequence[HostMount],
) -> tuple[tuple[str, ...], ...]:
    """Alias groups of the mounted Eden checkouts in a host mount table.

    The table is the only census source that sees unmanaged clones
    without invoking their daemon or reading its files (#2313). Bind
    and peer copies of one checkout share its superblock device, so
    they group together however many paths show them; stacked mounts
    at one point are different superblocks and stay separate. A bind
    of a subdirectory has a non-``/`` root and mints no checkout
    while the checkout itself is in the table; on its own, after the
    checkout was unmounted from under it, the bind still pins the
    superblock, so it counts that checkout once. A row with no
    device can't prove it copies another, so it counts alone, which
    is the conservative direction. Nothing here touches a mount:
    paths stay lexical, because stat-ing a wedged FUSE mount can hang.
    """

    eden_rows = [
        row
        for row in rows
        if row.source == "edenfs:" or row.fstype == "fuse.edenfs"
    ]
    whole_devices = {
        row.device for row in eden_rows if row.root == "/" and row.device
    }
    groups: dict[str, list[str]] = {}
    order: list[str] = []
    for row in eden_rows:
        if row.root != "/" and row.device in whole_devices:
            continue
        point = os.path.normpath(row.mount_point)
        key = row.device or f"point:{point}:{len(order)}"
        if key not in groups:
            groups[key] = []
            order.append(key)
        if point not in groups[key]:
            groups[key].append(point)
    return tuple(tuple(groups[key]) for key in order)


def _managed_mount_spelling(mount: str) -> str:
    """A managed mount under the spelling the host table uses for it.

    The kernel names a mount by its real path, while a slot daemon
    lists the path it was given, and the two differ wherever the
    mount root sits behind a symlinked home or project directory.
    Comparing them lexically would count every such slot twice. Only
    the parent resolves here: it's ordinary local storage, whereas
    resolving the mount point itself would stat the FUSE root, which
    can hang on a wedged daemon. A mount point that's itself a
    symlink therefore still counts twice, which refuses early rather
    than admitting late.
    """

    point = os.path.normpath(mount)
    parent, name = os.path.split(point)
    if not name:
        return point
    return os.path.join(os.path.realpath(parent or "/"), name)


def census_checkouts(
    rows: Sequence[HostMount], managed: Sequence[tuple[str, str]]
) -> tuple[CensusCheckout, ...]:
    """Every checkout on the host: mounted ones plus managed ones.

    ``managed`` is :func:`checkouts_by_state_dir` output. It still
    earns its place beside the table, because an NFS-protocol slot
    doesn't show as ``edenfs:`` and a managed checkout that's
    configured but unmounted shows nowhere in the table. A managed
    mount matching an alias joins that checkout and gives it its
    state dir, with its parent resolved first so a symlinked mount
    root doesn't count the slot twice. Two kinds of unmanaged
    checkout stay invisible either way: one that's configured but
    unmounted, and one mounted over NFS, whose table row carries no
    Eden marker. Seeing either would mean reading that instance's
    files or guessing at another tool's NFS mount.
    """

    checkouts = [
        CensusCheckout(mount=min(aliases, key=lambda p: (len(p), p)),
                       aliases=aliases)
        for aliases in mounted_eden_aliases(rows)
    ]
    for mount, state_dir in managed:
        point = _managed_mount_spelling(mount)
        for index, checkout in enumerate(checkouts):
            if checkout.state_dir is None and point in checkout.aliases:
                checkouts[index] = CensusCheckout(
                    mount=point, aliases=checkout.aliases,
                    state_dir=state_dir,
                )
                break
        else:
            checkouts.append(
                CensusCheckout(mount=point, aliases=(point,),
                               state_dir=state_dir)
            )
    return tuple(checkouts)


def partition_census(
    checkouts: Sequence[CensusCheckout], image_roots: Sequence[str]
) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """Split census checkouts into (outer, in-image) (#1566).

    A checkout's storage decides: a managed state dir inside an
    image root puts it in the image wherever it mounts, because
    ``create --eden`` mounts every slot outside the project while its
    daemon state stays in the slot (#1730), so a path-only test would
    count every new in-image checkout outer. Without that, every
    alias must lie in the image, so binding an outer ad-hoc checkout
    into an image root can't exempt it. Mount paths compare
    lexically and are never resolved here, since resolution stats the
    mount; roots and state dirs are local storage, so both their
    spellings count. Bind mounts are invisible to path resolution, so
    callers pass recorded bind targets as roots, and image content
    bound to an unrecorded host path counts outer, which is the
    conservative direction. Empty ``image_roots`` counts every
    checkout outer.
    """

    roots = tuple(
        spelling
        for root in image_roots
        for spelling in {os.path.normpath(root), os.path.realpath(root)}
    )
    outer: list[str] = []
    in_image: list[str] = []
    for checkout in checkouts:
        state = checkout.state_dir
        by_state = state is not None and any(
            is_inside(spelling, root)
            for spelling in {os.path.normpath(state), os.path.realpath(state)}
            for root in roots
        )
        aliases = checkout.aliases or (checkout.mount,)
        by_path = bool(roots) and all(
            any(is_inside(alias, root) for root in roots) for alias in aliases
        )
        (in_image if by_state or by_path else outer).append(checkout.mount)
    return tuple(outer), tuple(in_image)


def assert_under_cap(
    mounts: Sequence[str],
    cap: int = HOST_CAP,
    in_image: Sequence[str] = (),
) -> None:
    """Refuse when the host already holds ``cap`` OUTER checkouts.

    ``mounts`` is the measured outer list, unmanaged clones included;
    ``in_image`` mounts never count against the cap and are named in
    the refusal so flooding cannot hide behind them (#1566).
    """

    if len(mounts) >= cap:
        extra = (
            f"; in-image not counted: {len(in_image)}: " + ", ".join(in_image)
            if in_image
            else ""
        )
        raise EdenError(
            f"host Eden cap reached: {len(mounts)} outer checkout(s) "
            f"at cap {cap}: " + ", ".join(mounts) + extra
        )


def parse_info(stdout: str) -> CheckoutInfo:
    """Parse ``eden info <mount>`` JSON."""

    try:
        raw = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise EdenError(f"eden info returned invalid JSON: {exc}") from exc
    if not isinstance(raw, dict):
        raise EdenError("eden info returned a non-object JSON value")
    fields: dict[str, str] = {}
    for key in ("mount", "state_dir", "backing_repo", "checked_out_revision"):
        value = raw.get(key)
        if not isinstance(value, str) or not value:
            raise EdenError(f"eden info is missing {key}")
        fields[key] = value
    if not _NODE_RE.fullmatch(fields["checked_out_revision"]):
        raise EdenError("eden info has an invalid checked_out_revision")
    # Absent is an older daemon, and the checked-out revision is
    # all it can offer. A parent that's present but null or not a
    # node is a daemon wrkslots can't judge, so it refuses rather
    # than falling back to a revision that may lag the working copy.
    parent = raw.get("working_copy_parent")
    if "working_copy_parent" in raw and (
        not isinstance(parent, str) or not _NODE_RE.fullmatch(parent)
    ):
        raise EdenError("eden info has an invalid working_copy_parent")
    return CheckoutInfo(
        mount=fields["mount"],
        state_dir=fields["state_dir"],
        backing_repo=fields["backing_repo"],
        revision=fields["checked_out_revision"],
        working_copy_parent=parent,
    )


def parse_redirections(stdout: str) -> tuple[Redirection, ...]:
    """Parse ``eden redirect list --json`` output."""

    try:
        raw = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise EdenError(f"eden redirect list returned invalid JSON: {exc}") from exc
    if not isinstance(raw, list):
        raise EdenError("eden redirect list returned a non-list JSON value")
    result: list[Redirection] = []
    for item in raw:
        if not isinstance(item, dict):
            raise EdenError("eden redirect list entry is not an object")
        repo_path = item.get("repo_path")
        kind = item.get("type")
        target = item.get("target")
        if not all(isinstance(v, str) and v for v in (repo_path, kind, target)):
            raise EdenError("eden redirect list entry lacks repo_path/type/target")
        result.append(
            Redirection(repo_path=str(repo_path), kind=str(kind), target=str(target))
        )
    return tuple(result)


def parse_orphaned_bytes(stdout: str) -> int:
    """Orphaned-redirection bytes from ``eden du --json`` output."""

    try:
        raw = json.loads(stdout)
    except json.JSONDecodeError as exc:
        raise EdenError(f"eden du returned invalid JSON: {exc}") from exc
    if not isinstance(raw, dict):
        raise EdenError("eden du returned a non-object JSON value")
    value = raw.get("orphaned_redirections")
    if not isinstance(value, int) or isinstance(value, bool) or value < 0:
        raise EdenError("eden du lacks a valid orphaned_redirections count")
    return value


def salvage_needed(sl_status: str, current: str, recorded: str) -> bool:
    """Whether Sapling work must be preserved before removal."""

    return bool(sl_status.strip()) or current != recorded


@dataclass(frozen=True)
class StatusEntry:
    """One ``sl status --print0 --copies`` entry (#2824)."""

    status: str
    path: str
    copy_source: str | None = None


def parse_status_print0(text: str) -> tuple[StatusEntry, ...]:
    """Parse NUL-terminated status entries, with copy origins attached.

    Each record is ``<code> <path>``; a record of two spaces plus a
    path is the origin of the copied entry before it. Anything else
    refuses: a status line wrkslots cannot read must never be
    silently dropped from a salvage manifest.
    """

    entries: list[StatusEntry] = []
    for record in text.split("\x00"):
        if not record:
            continue
        if record.startswith("  "):
            if not entries:
                raise EdenError("sl status copy origin has no preceding entry")
            previous = entries[-1]
            entries[-1] = StatusEntry(
                status=previous.status, path=previous.path,
                copy_source=record[2:],
            )
            continue
        if len(record) < 3 or record[1] != " " or record[0] not in "MAR!?IC":
            raise EdenError(f"sl status entry is unreadable: {record!r}")
        entries.append(StatusEntry(status=record[0], path=record[2:]))
    return tuple(entries)


@dataclass(frozen=True)
class VersionedFile:
    """One ``sl files -v -0`` record: size, flag and path (#3187).

    The flag is ``x`` for executable, ``l`` for a symlink and a
    space otherwise. A path-scoped call is how removal learns a
    changed path's parent kind without listing the revision.
    """

    size: int
    flag: str
    path: str


# A hook announcement Sapling prints to stdout because ``-v`` is its
# global verbose flag, not a ``files`` option (#3494). A scratch
# Sapling 4.4.2 repository showed both spellings: a pyhook answers
# ``calling pyhook pre-files.check: <what it loaded>`` and an external
# hook ``running hook post-files: true``, each on its own line, the
# pre-hooks before the first record and the post-hooks after the last
# record's NUL. The hook's own text rides the same line, a base64
# pyhook included, so the line is matched whole rather than by naming
# what a hook may be.
_FILES_HOOK_LINE_RE = re.compile(
    r"(?:calling pyhook|running hook) (?:pre|post)-files(?:\.[^:\n]*)?: [^\n]*\n"
)


def parse_files_verbose_print0(text: str) -> tuple[VersionedFile, ...]:
    """Parse NUL-terminated ``sl files -v -0`` records (#3187).

    Anything unreadable refuses: a parent record wrkslots cannot
    read must never be guessed at, since the archive's kind and
    executable bit come from it. The one thing that isn't a record
    is Sapling's own hook announcement (#3494), and it's stripped
    only where Sapling puts it: whole lines before the first record
    and in what follows the last NUL. A path may hold a newline and
    then spell a hook line itself, so nothing inside a record is
    ever touched, and a hook that prints anything of its own still
    refuses beside the records it dirtied.
    """

    while (hook := _FILES_HOOK_LINE_RE.match(text)) is not None:
        text = text[hook.end():]
    if "\x00" in text:
        body, _, tail = text.rpartition("\x00")
        while (hook := _FILES_HOOK_LINE_RE.match(tail)) is not None:
            tail = tail[hook.end():]
        text = f"{body}\x00{tail}"
    found: list[VersionedFile] = []
    for record in text.split("\x00"):
        if not record:
            continue
        match = re.fullmatch(r" *([0-9]+) ([xl ]) (.+)", record, re.DOTALL)
        if match is None:
            raise EdenError(f"sl files -v record is unreadable: {record!r}")
        found.append(VersionedFile(
            size=int(match.group(1)), flag=match.group(2), path=match.group(3)
        ))
    return tuple(found)


def files_answer_refusal(
    rc: int, stderr: str, requested: Sequence[str],
    found: Sequence[VersionedFile], node: str,
) -> str | None:
    """Why one scoped ``sl files`` call didn't answer, or None (#3500).

    Sapling's exit code alone can't say this, which is exactly how
    a removal-only working copy could verify on a read that never
    landed: an absent path among present ones returns 0 with its
    complaint on stderr, the same paths all absent return 1, and a
    bad revision also returns 1 with a no-such-file line naming
    that other revision. The stderr is therefore judged beside
    the code, against the paths and the revision this call asked
    for. Every line has to be one requested path's no-such-file
    note at the requested revision, beside the one warning
    Sapling prints where a requested name itself looks like a
    glob -- ``a[1].txt`` or ``star*.txt``, present or absent --
    since that read answered perfectly and refusing it would fail
    a working copy for touching a bracketed filename. Every
    requested path has to come back as a record, as a directory
    holding records (a removed file can leave a directory of its
    name behind), or as one of those notes, and the code has to be
    the one Sapling gives for that shape, which the warning
    doesn't move. A tree fetch that can't reach the server leaves
    an abort or a silence, and neither stands in for a removal
    here.
    """

    want = list(dict.fromkeys(requested))
    returned = [record.path for record in found]
    if len(returned) != len(set(returned)):
        return "Sapling named a path twice"
    for path in returned:
        if not any(path == item or path.startswith(item + "/") for item in want):
            return f"Sapling returned {path}, which nobody requested"
    absent: list[str] = []
    warned: list[str] = []
    for line in stderr.splitlines():
        # Sapling's exact wording for a requested path, once: a
        # warning naming another path, a repeat, or any other
        # warning still refuses below.
        warning = next(
            (
                item for item in want
                if line == (
                    f"warning: possible glob in non-glob pattern "
                    f"'path:{item}', did you mean 'glob:path:{item}'?"
                )
            ),
            None,
        )
        if warning is not None and warning not in warned:
            warned.append(warning)
            continue
        match = next(
            (
                item for item in want
                if line.startswith(f"{item}: no such file in rev ")
                and len(line.rsplit(" ", 1)[1]) >= 6
                and node.startswith(line.rsplit(" ", 1)[1])
            ),
            None,
        )
        if match is None or match in absent:
            return f"Sapling's files read didn't answer cleanly: {line}"
        absent.append(match)
    for path in want:
        present = path in returned or any(
            item.startswith(path + "/") for item in returned
        )
        if present == (path in absent):
            return (
                f"Sapling's files read didn't answer for {path}"
                if not present else
                f"Sapling called {path} absent beside its own record"
            )
    if rc != (0 if returned else 1):
        return (
            f"Sapling's files read returned {rc} beside "
            f"{len(returned)} records"
            + (f": {stderr.strip()}" if stderr.strip() else "")
        )
    return None


def diff_changes_only_mode(text: str) -> bool:
    """Whether one scoped git diff changed a mode and nothing else (#3500).

    The exact three-line shape Sapling writes for a mode change,
    with no hunk behind it. That shape is a proof about content
    and mode, and it isn't a proof about the file node. A forced
    copy of an identical file beside a chmod writes a new file
    revision carrying copy metadata, yet Sapling still answers
    with these three lines, and the scoped diff and the patch show
    the copy nowhere. So this says the content stands with the
    parent under a new mode; it doesn't say the parent held this
    node, and the callers and the guide have to claim only that.
    A content change, a rename or copy into the path and a
    deletion each write a different shape, so none of them can
    borrow what this check grants.
    """

    lines = text.splitlines()
    if len(lines) != 3 or not lines[0].startswith("diff --git "):
        return False
    old = re.fullmatch(r"old mode ([0-7]{6})", lines[1])
    new = re.fullmatch(r"new mode ([0-7]{6})", lines[2])
    return old is not None and new is not None and old.group(1) != new.group(1)


def patch_changes_only_mode(patch: bytes, path: str) -> bool:
    """Whether an exported patch's section for ``path`` is mode-only (#3500).

    The section is found by the path itself rather than by parsing
    git's path grammar back apart, since the caller already knows
    which path it's asking about and a space in a name shouldn't
    make the answer a guess. It has to hold the two mode lines
    and then end, where a hunk or anything else Sapling writes for
    changed content keeps the section going. Like the scoped
    diff, this places the content and the mode rather than the
    file node, because a new revision carrying only copy metadata
    exports as the same three lines.

    A commit message can quote a section too, and that takes one
    more rule than reading the last exact header. The real section
    for a rename or a copy into the path is ``a/old b/path``, so it
    never displaces a quoted ``a/path b/path`` mode section in the
    message above it, and the quote would otherwise place a file
    the bundle lost. A later section whose destination is the path
    therefore refuses the patch as evidence, whatever it says. The
    source side can't carry that rule: a commit that chmods a file
    and copies it somewhere later in the alphabet writes the
    file's own mode section first and ``a/path b/z`` after it, and
    a quote above the real section is already settled by taking
    the last exact header.
    """

    lines = patch.decode("utf-8", "surrogateescape").splitlines()
    header = f"diff --git a/{path} b/{path}"
    # The last such header, since a commit message can quote one
    # and Sapling writes one section a path, after the message.
    for index in range(len(lines) - 1, -1, -1):
        line = lines[index]
        if line != header:
            continue
        # The destination ends a git header, which is what makes
        # this readable without parsing a spaced name back apart.
        # A destination that merely ends in `` b/<path>`` -- a
        # name holding that text -- refuses the patch too; the
        # scoped diff in the source is the answer for one.
        if any(
            later.startswith("diff --git a/")
            and later.endswith(f" b/{path}")
            for later in lines[index + 1:]
        ):
            return False
        rest = lines[index + 1:index + 4]
        return (
            len(rest) >= 2
            and diff_changes_only_mode("\n".join([header, *rest[:2]]))
            and (len(rest) == 2 or not rest[2] or rest[2].startswith("diff --git "))
        )
    return False


def _present_revset(nodes: Sequence[str]) -> str:
    return " + ".join(f"present({node})" for node in nodes)


def _run_log(
    runner: Runner, mount: str, revset: str, template: str, *, hidden: bool = False
) -> str:
    argv = ["sl", "-R", mount, "log"]
    if hidden:
        argv.append("--hidden")
    argv += ["-r", revset, "-T", template]
    rc, stdout, stderr = runner(argv)
    if rc != 0:
        raise EdenError(
            f"Sapling accounting failed (sl -R {mount} log -r {revset!r}): "
            f"{stderr.strip() or stdout.strip()}"
        )
    return stdout


def maximal_public_ancestors(
    runner: Runner, mount: str, nodes: Sequence[str]
) -> tuple[str, ...]:
    """The maximal public ancestors of ``nodes``: the bundle bases (#2824)."""

    if not nodes:
        return ()
    return _run_nodes(
        runner, mount,
        f"max(public() & ancestors({_present_revset(nodes)}))",
    )


def bundle_nodes(
    runner: Runner, mount: str, nodes: Sequence[str], bases: Sequence[str]
) -> tuple[str, ...]:
    """Nodes a bundle of ``nodes`` against ``bases`` carries (#2824).

    The ancestors of the salvaged nodes minus the ancestors of the
    bases, hidden nodes included, in revision order.
    """

    if not nodes:
        return ()
    revset = f"ancestors({_present_revset(nodes)})"
    if bases:
        revset += f" - ancestors({_present_revset(bases)})"
    text = _run_log(runner, mount, revset, "{rev} {node}\n", hidden=True)
    ordered: list[tuple[int, str]] = []
    for line in text.splitlines():
        rev_text, _space, node = line.partition(" ")
        if not _NODE_RE.fullmatch(node.strip()):
            continue
        try:
            ordered.append((int(rev_text), node.strip()))
        except ValueError:
            continue
    ordered.sort()
    return tuple(node for _rev, node in ordered)


@dataclass(frozen=True)
class DraftInfo:
    """Parents, phase, revision and subject of one draft (#2824)."""

    node: str
    parents: tuple[str, ...]
    phase: str
    rev: int
    subject: str


def draft_parents(
    runner: Runner, mount: str, nodes: Sequence[str]
) -> dict[str, DraftInfo]:
    """Parent/phase facts for ``nodes``, hidden drafts included (#2824)."""

    if not nodes:
        return {}
    text = _run_log(
        runner, mount, _present_revset(nodes),
        "{node} {rev} {phase} {p1node} {p2node} {desc|firstline}\n",
        hidden=True,
    )
    found: dict[str, DraftInfo] = {}
    for line in text.splitlines():
        parts = line.split(" ", 5)
        if len(parts) < 5 or not _NODE_RE.fullmatch(parts[0]):
            continue
        try:
            rev = int(parts[1])
        except ValueError:
            continue
        parents = tuple(
            parent for parent in parts[3:5] if parent != "0" * 40
        )
        found[parts[0]] = DraftInfo(
            node=parts[0], parents=parents, phase=parts[2], rev=rev,
            subject=parts[5] if len(parts) > 5 else "",
        )
    missing = [node for node in nodes if node not in found]
    if missing:
        raise EdenError(
            f"Sapling draft(s) not known to the store at {mount}: "
            + ", ".join(missing)
        )
    return found


def merge_draft_record(draft: DraftInfo) -> bytes:
    """The header record that stands for a merge's patch (#3187).

    Salvage doesn't export a merge, because ``sl export --git``
    diffs one against its first parent, so the patch carries the
    second branch plus however far the two bases drifted apart --
    885 MB and the whole call cap on the healthy host that found
    this. Verification never imported that patch either. It marks
    a merge bundle-only and only re-hashes the file, so a truthful
    record naming the node, its parents and the bundle as the
    carrier keeps the receipt's shape and keeps an older reader
    verifying at exactly the proof level it always had.
    """

    lines = [
        "wrkslots Eden salvage merge record",
        f"node: {draft.node}",
        "parents: " + " ".join(draft.parents),
        "carrier: drafts.bundle",
        "",
        "This draft is a merge, so salvage didn't export it. The",
        "bundle beside this record carries the commit, and the",
        "bundle proof is the proof this draft has.",
        "",
    ]
    return "\n".join(lines).encode()


def salvage_commands(
    mount: str,
    dest: Path,
    *,
    draft_nodes: Sequence[str] = (),
    merge_nodes: Sequence[str] = (),
    bases: Sequence[str] = (),
) -> tuple[tuple[tuple[str, ...], str | None], ...]:
    """Commands preserving Sapling work for dead-owner salvage (#2824).

    Each entry is ``(argv, output_file)``: when ``output_file`` is not
    None the caller writes the command's stdout to that file (``sl
    diff`` has no ``-o`` option); the other commands write their own
    files. The working-copy patch holds tracked changes; each
    salvaged non-merge draft gets its own export patch, while a
    merge keeps its place in the numbering and takes a header
    record instead (``merge_draft_record``, #3187), so the patch
    files still line up with the receipt's draft rows. The
    bundle carries the ancestors of the salvaged drafts down to
    their maximal public ancestors, exclusive -- the salvaged
    drafts plus any intermediate ancestors between them and those
    bases (``--base null`` when they have none) -- never the
    shared store's whole draft set. That last claim now holds for
    the set it's handed as well, which it didn't while the census
    adopted every unrecorded draft in the store.
    """

    commands: list[tuple[tuple[str, ...], str | None]] = [
        (("sl", "-R", mount, "diff", "--git"), str(dest / "working-copy.patch"))
    ]
    merges = set(merge_nodes)
    for index, node in enumerate(draft_nodes):
        if node in merges:
            continue
        patch = dest / "patches" / f"{index:03d}-{node}.patch"
        commands.append(
            (("sl", "-R", mount, "export", "--git", "-r", node, "-o", str(patch)), None)
        )
    if draft_nodes:
        bundle_argv: list[str] = ["sl", "-R", mount, "bundle"]
        for node in draft_nodes:
            bundle_argv += ["-r", node]
        if bases:
            for base in bases:
                bundle_argv += ["--base", base]
        else:
            bundle_argv += ["--base", "null"]
        bundle_argv.append(str(dest / "drafts.bundle"))
        commands.append((tuple(bundle_argv), None))
    return tuple(commands)

# --- The drafts bundle, read back from its own bytes (#3500) ---
#
# Verification used to seed a scratch with the public bases and
# their whole ancestry, then unbundle the drafts into it, which on
# a large lazy repository asks for tens of millions of public
# commits, their trees and their files to prove a handful of
# drafts. Fifteen real removals spent their whole pre-destructive
# pool on that seed while their drafts bundles took seconds, and a
# narrow pull into a fresh scratch transfers the same ancestry on
# a repository that isn't lazy, so neither route prices the proof
# by the slot's own work. The bundle itself does. A Sapling v2
# bundle carries every revision it claims as a delta against a
# revision it also carries (in practice, against nothing), and a
# revision's node is the SHA-1 of its parents and its text, so
# reading the parts and hashing what they reconstruct proves the
# archive's bytes without the checkout, the backing, a clone or
# the network. ``sl debugbundle`` wasn't enough for this: it lists
# the parts without hashing commit text, so a flipped content
# byte in an uncompressed bundle still listed cleanly in the
# probe behind this code, where unbundling and then reading the
# commit refused it on integrity. Hashing here keeps that refusal.
#
# The format is judged strictly and narrowly. This reads the
# bundles wrkslots itself writes -- ``sl bundle`` with its default
# compression, changegroup version 02 or 03, and a treegroup
# where the repository keeps tree manifests -- and anything else
# refuses by name rather than being guessed at, because a proof
# that skips a part it doesn't understand hasn't proved the
# bundle. Version 03 wasn't in the first reading, and the first
# live proof found the gap safely (#3500): the suitable slot's
# bundle and all 25 retained bundles beside it were version 03
# under bzip2, with one to three commits, no manifest or
# directory-manifest group in the changegroup, their trees in a
# treegroup, no storage flags, and every one of their 699
# revisions a delta against nothing that hashed to its node.
# Nothing was removed, since an unknown version refused exactly
# as it should. The version adds two flag bytes to each revision
# header and an empty chunk between the manifests and the files,
# and this reader takes those in the shape Sapling wrote them:
# a flag it doesn't understand and a directory manifest inside
# the changegroup both still refuse by name, because neither
# stood in a bundle this proof has met and the trees it does
# meet ride the treegroup.

_NULL_NODE = b"\x00" * 20


@dataclass(frozen=True)
class BundleCommit:
    """One commit a drafts bundle carries, hash already checked."""

    node: str
    parents: tuple[str, ...]
    manifest: str
    extras: tuple[str, ...]
    changed_paths: tuple[str, ...]

    @property
    def changed_files(self) -> int:
        """How many paths the commit's own text names as changed.

        This counts ``changed_paths``, so it isn't a diff against a
        parent. A merge may name none even though its manifest
        differs from both parents, and an empty commit names none
        too, so zero here doesn't mean the commit carries nothing.
        """

        return len(self.changed_paths)


@dataclass(frozen=True)
class BundleUnresolvedFile:
    """A changed file the bundle's own bytes can't place (#3500).

    The commit changed the path and its tree names this file
    revision, but no file group carries it and no carried parent
    explains it. A mode change against a public base looks exactly
    like this, because Sapling writes no file revision where only
    the executable bit moved, and the same bytes would stand for a
    content change whose file group went missing. The bytes can't
    tell those worlds apart, so the caller has to bring evidence
    from outside them or the bundle doesn't verify.
    """

    commit: str
    path: str
    node: str


@dataclass(frozen=True)
class BundleContents:
    """What a drafts bundle proved it carries (#3500)."""

    commits: Mapping[str, BundleCommit]
    file_revisions: int
    tree_revisions: int
    unresolved_files: tuple[BundleUnresolvedFile, ...] = ()


class _Readable(Protocol):
    def read(self, count: int = -1) -> bytes: ...


class _BundleReader:
    """Exact reads over a bundle's (possibly compressed) stream."""

    def __init__(self, stream: _Readable) -> None:
        self._stream = stream

    def read(self, count: int) -> bytes:
        if count < 0:
            raise EdenError("Sapling bundle names a negative length")
        chunks: list[bytes] = []
        left = count
        while left:
            chunk = self._stream.read(left)
            if not chunk:
                raise EdenError("Sapling bundle ends inside a part")
            chunks.append(chunk)
            left -= len(chunk)
        return b"".join(chunks)

    def u32(self) -> int:
        return int.from_bytes(self.read(4), "big")

    def u16(self) -> int:
        return int.from_bytes(self.read(2), "big")

    def rest(self) -> bytes:
        return self._stream.read()

    def refuse_rest(self, where: str) -> None:
        if self._stream.read(1):
            raise EdenError(f"Sapling bundle has bytes past {where}")


def _bundle_text(raw: bytes, where: str) -> str:
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise EdenError(f"Sapling bundle {where} isn't UTF-8") from exc


def _bundle_stream(path: Path) -> _BundleReader:
    """The part stream of a v2 bundle, decompression included.

    The whole stream is read and decompressed here, so the file
    handle closes whatever happens next and a compressed stream
    has to end where the bundle does. Sapling's ``GZ`` is a zlib
    stream rather than a gzip file, which is why this doesn't
    reach for ``gzip``: a bundle Sapling wrote with ``-t gzip-v2``
    refused against that reader (#3500 cold review). The payloads
    were already joined whole in memory, so reading the stream
    whole doesn't change what this proof costs by an order.
    """

    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"HG20":
        raise EdenError("Sapling bundle isn't a v2 bundle")
    reader = _BundleReader(io.BytesIO(data[4:]))
    params = _bundle_text(reader.read(reader.u32()), "stream params")
    settings: dict[str, str] = {}
    for item in params.split(";") if params else ():
        key, equals, value = item.partition("=")
        if not equals or not key or key in settings:
            raise EdenError(
                f"Sapling bundle stream params aren't understood: {params!r}"
            )
        settings[key] = value
    if set(settings) - {"Compression"}:
        raise EdenError(f"Sapling bundle stream params aren't understood: {params!r}")
    compression = settings.get("Compression", "")
    rest = reader.rest()
    if compression in ("", "UN"):
        return _BundleReader(io.BytesIO(rest))
    try:
        if compression == "BZ":
            bzip = bz2.BZ2Decompressor()
            stream, ended = bzip.decompress(rest), bzip.eof and not bzip.unused_data
        elif compression == "GZ":
            deflate = zlib.decompressobj()
            stream = deflate.decompress(rest) + deflate.flush()
            ended = deflate.eof and not deflate.unused_data
        else:
            raise EdenError(
                f"Sapling bundle compression {compression!r} isn't understood"
            )
    except (OSError, zlib.error, EOFError) as exc:
        raise EdenError(f"Sapling bundle stream doesn't decompress: {exc}") from exc
    if not ended:
        raise EdenError("Sapling bundle stream doesn't end where the bundle does")
    return _BundleReader(io.BytesIO(stream))


def _bundle_part(reader: _BundleReader) -> tuple[str, dict[str, str], bytes] | None:
    """One bundle part: its type, parameters and joined payload."""

    size = reader.u32()
    if size == 0:
        return None
    header = _BundleReader(io.BytesIO(reader.read(size)))
    kind = _bundle_text(header.read(header.read(1)[0]), "part type")
    header.read(4)  # the part id, which no proof here depends on
    counts = header.read(2)
    sizes = [(header.read(1)[0], header.read(1)[0]) for _ in range(sum(counts))]
    params: dict[str, str] = {}
    for key_size, value_size in sizes:
        key = _bundle_text(header.read(key_size), "part parameter")
        if not key or key in params:
            raise EdenError(f"Sapling bundle part {kind!r} repeats a parameter")
        params[key] = _bundle_text(header.read(value_size), "part parameter")
    header.refuse_rest(f"its {kind} part header")
    payload: list[bytes] = []
    while True:
        chunk = reader.u32()
        if chunk == 0:
            break
        payload.append(reader.read(chunk))
    return kind, params, b"".join(payload)


def _apply_delta(base: bytes, delta: bytes) -> bytes:
    """A Sapling mdiff delta applied to ``base``, bounds checked."""

    out = bytearray()
    at = 0
    last = 0
    while at < len(delta):
        if at + 12 > len(delta):
            raise EdenError("Sapling bundle delta ends inside a hunk header")
        start, end, length = (
            int.from_bytes(delta[at + offset:at + offset + 4], "big")
            for offset in (0, 4, 8)
        )
        at += 12
        if not last <= start <= end <= len(base) or at + length > len(delta):
            raise EdenError("Sapling bundle delta doesn't fit its base")
        out += base[last:start]
        out += delta[at:at + length]
        at += length
        last = end
    out += base[last:]
    return bytes(out)


def _revision_hash(p1: bytes, p2: bytes, text: bytes) -> bytes:
    return hashlib.sha1(min(p1, p2) + max(p1, p2) + text).digest()


def _checked_text(
    node: bytes, p1: bytes, p2: bytes, delta_base: bytes, delta: bytes,
    carried: Mapping[bytes, bytes], *, raw: bool = False,
) -> bytes:
    """A revision's text, refused unless it hashes to its node.

    A delta against a revision the bundle doesn't carry is the one
    shape this proof can't check from the archive alone, so it
    refuses by name instead of hashing a guess. Sapling writes
    the bundles probed for this code with no delta base at all,
    modified files and changed trees included.
    """

    if delta_base == _NULL_NODE:
        text = delta if raw else _apply_delta(b"", delta)
    elif delta_base in carried:
        text = _apply_delta(carried[delta_base], delta)
    else:
        raise EdenError(
            f"Sapling bundle revision {node.hex()} is a delta against "
            f"{delta_base.hex()}, which the bundle doesn't carry"
        )
    if _revision_hash(p1, p2, text) != node:
        raise EdenError(
            f"Sapling bundle revision {node.hex()} doesn't hash to its node"
        )
    return text


def _changegroup_revisions(
    reader: _BundleReader, version: str = "02",
) -> list[tuple[bytes, bytes, bytes, bytes]]:
    """One changegroup group, as (node, p1, p2, text) per revision.

    Version 03 puts two bytes of revlog storage flags between the
    five nodes and the delta. The flags say a revision is
    censored, is an ellipsis whose hash doesn't match its data,
    or holds a pointer to content stored elsewhere, so none of
    them is decoration a proof can step over: the text behind one
    isn't the revision's own bytes in the way this archive
    claims. Every retained version 03 revision probed for #3500
    carried zero, and a revision that doesn't refuses by name
    with its flags rather than hashing a pointer and calling the
    file proved.
    """

    header = 102 if version == "03" else 100
    revisions: list[tuple[bytes, bytes, bytes, bytes]] = []
    carried: dict[bytes, bytes] = {}
    while True:
        size = reader.u32()
        if size == 0:
            return revisions
        if size <= 4:
            raise EdenError("Sapling bundle revision is shorter than its length")
        body = reader.read(size - 4)
        if len(body) < header:
            raise EdenError("Sapling bundle revision is shorter than its header")
        node, p1, p2, delta_base, _link = (
            body[offset:offset + 20] for offset in (0, 20, 40, 60, 80)
        )
        if node in carried:
            raise EdenError(f"Sapling bundle carries revision {node.hex()} twice")
        flags = int.from_bytes(body[100:102], "big") if version == "03" else 0
        if flags:
            raise EdenError(
                f"Sapling bundle revision {node.hex()} carries storage "
                f"flags {flags}, which this reader doesn't understand"
            )
        text = _checked_text(node, p1, p2, delta_base, body[header:], carried)
        carried[node] = text
        revisions.append((node, p1, p2, text))


def _bundle_commit(node: bytes, p1: bytes, p2: bytes, text: bytes) -> BundleCommit:
    lines = text.split(b"\n")
    if len(lines) < 3 or not _NODE_RE.fullmatch(lines[0].decode("utf-8", "replace")):
        raise EdenError(f"Sapling bundle commit {node.hex()} has no manifest line")
    # The third line is "timestamp timezone" plus the extras, which
    # Sapling joins with NULs. A default branch writes no extra at
    # all, so what stands here is exactly what a patch can't carry
    # beyond the branch (#3372), read from the archive rather than
    # from a checkout that may be gone.
    _stamp, _space, rest = lines[2].partition(b" ")
    _zone, _space, extras = rest.partition(b" ")
    keys = tuple(
        item.split(b":", 1)[0].decode("utf-8", "replace")
        for item in extras.split(b"\x00") if item
    )
    changed = tuple(
        line.decode("utf-8", "surrogateescape")
        for line in itertools.takewhile(lambda line: line, lines[3:])
    )
    if len(changed) != len(set(changed)):
        raise EdenError(f"Sapling bundle commit {node.hex()} changed a path twice")
    return BundleCommit(
        node=node.hex(),
        parents=tuple(
            parent.hex() for parent in (p1, p2) if parent != _NULL_NODE
        ),
        manifest=lines[0].decode(),
        extras=keys,
        changed_paths=changed,
    )


#: One manifest entry: the revision it names and Sapling's flag
#: for it (nothing, ``x``, ``l``, ``t`` for a tree, ``m`` for a
#: submodule whose node belongs to another repository).
_ManifestEntry = tuple[bytes, str]


def _manifest_entries(
    text: bytes, *, flat: bool
) -> dict[str, _ManifestEntry]:
    """One manifest's entries, judged as strictly as its framing."""

    if text and not text.endswith(b"\n"):
        raise EdenError("Sapling bundle manifest doesn't end on an entry")
    entries: dict[str, _ManifestEntry] = {}
    for line in text.split(b"\n")[:-1] if text else ():
        name, nul, rest = line.partition(b"\x00")
        flag = rest[40:].decode("ascii", "replace")
        if (
            not nul or not name or b"\x00" in rest or len(rest) not in (40, 41)
            or flag not in ("", "x", "l", "t", "m") or (flat and flag == "t")
            or (not flat and b"/" in name)
        ):
            raise EdenError(f"Sapling bundle manifest entry is unreadable: {line!r}")
        try:
            node = bytes.fromhex(rest[:40].decode("ascii"))
        except (ValueError, UnicodeDecodeError) as exc:
            raise EdenError(
                f"Sapling bundle manifest entry is unreadable: {line!r}"
            ) from exc
        path = name.decode("utf-8", "surrogateescape")
        if path in entries:
            raise EdenError(f"Sapling bundle manifest names {path} twice")
        entries[path] = (node, flag)
    return entries


def _treegroup_revisions(
    payload: bytes,
) -> dict[tuple[str, bytes], dict[str, _ManifestEntry]]:
    """Tree entries by (directory, node), every hash checked.

    The directory rides in the key because a tree's node hashes
    its parents and its text alone, so the same node can stand in
    two directories -- a file that becomes a directory holding a
    familiar shape does exactly that -- and only the pair says
    which tree a manifest entry is asking for.
    """

    reader = _BundleReader(io.BytesIO(payload))
    trees: dict[tuple[str, bytes], dict[str, _ManifestEntry]] = {}
    carried: dict[bytes, bytes] = {}
    while True:
        path = reader.read(reader.u16()).decode("utf-8", "surrogateescape")
        history_count = reader.u32()
        if not path and history_count == 0:
            if reader.u32() != 0:
                raise EdenError("Sapling bundle treegroup doesn't end cleanly")
            reader.refuse_rest("its treegroup")
            return trees
        history: dict[bytes, tuple[bytes, bytes]] = {}
        for _ in range(history_count):
            node, p1, p2 = reader.read(20), reader.read(20), reader.read(20)
            reader.read(20)  # the commit that introduced the tree
            reader.read(reader.u16())  # a copy source, if one stands
            if node in history:
                raise EdenError(f"Sapling bundle carries tree {node.hex()} twice")
            history[node] = (p1, p2)
        data: set[bytes] = set()
        for _ in range(reader.u32()):
            node, delta_base = reader.read(20), reader.read(20)
            delta = reader.read(int.from_bytes(reader.read(8), "big"))
            if node not in history or node in data:
                raise EdenError(
                    f"Sapling bundle tree data {node.hex()} has no history"
                )
            data.add(node)
            p1, p2 = history[node]
            text = _checked_text(
                node, p1, p2, delta_base, delta, carried, raw=True
            )
            carried[node] = text
            entries = _manifest_entries(text, flat=False)
            # Sapling repeats a tree across groups where a merge
            # and the empty commit on it both ask for it, so an
            # identical repeat stands and a differing one -- which
            # one node can't honestly be -- refuses.
            if trees.setdefault((path, node), entries) != entries:
                raise EdenError(
                    f"Sapling bundle carries tree {node.hex()} two ways"
                )
        if set(history) != data:
            raise EdenError("Sapling bundle tree history has no data")


def _bundle_closure(
    commits: Mapping[str, BundleCommit],
    manifests: Mapping[bytes, dict[str, _ManifestEntry]],
    trees: Mapping[tuple[str, bytes], dict[str, _ManifestEntry]],
    files: Mapping[str, set[bytes]],
) -> tuple[BundleUnresolvedFile, ...]:
    """The revisions the drafts name, not only the ones carried (#3500).

    Hashing every revision a bundle carries doesn't prove it
    carries the revisions its commits name, and the cold review
    showed the difference is a real archive rather than a nicety:
    a bundle reframed with its file groups cut away read cleanly,
    Sapling unbundled it without a complaint, both drafts stood in
    ``draft()``, and reading either draft's file aborted. A merge's
    only carrier is this bundle, so what the guide and the
    receipt claim for it needs this check behind it.

    Two readings and one standing rule share the work, because
    none of them covers the others. A commit's changed paths index
    the content it introduced, so each one is walked through the
    trees the bundle carries (or the flat manifest) and a path
    that still stands has to name a carried file revision, where
    an absent one is a deletion and unchanged entries keep
    pointing at the bases as they should. That reading can't see
    a conflict-free merge, though, since the merge names no files
    while its root can name a tree neither parent held. Where
    every parent's manifest stands in the bundle, the commit's
    entries are therefore also compared with its parents': an
    entry no parent held has to be carried, and the walk goes
    deeper only where every parent's side of a directory stands
    here too, since a subtree that stands with a public base
    would otherwise make its untouched files look new.

    The standing rule is what the delta review found missing,
    because the ordinary merge falls between both readings. A
    merge with one public parent has no manifest here to compare
    against and names no files, so dropping its root segment read
    clean, Sapling unbundled the result into ``draft()``, and
    reading a file at the merge aborted; a merge-only bundle with
    its whole treegroup dropped verified with no trees at all, and
    that archive doesn't pay for a scratch, so nothing downstream
    would catch it either. A merge's root therefore has to stand
    in the bundle whether or not the merge changed a path. Tree
    nodes hash their parents, so the root isn't an untouched entry
    a base could answer for, and Sapling carries it for a
    duplicate merge of the same parents as readily as for a first
    one. An empty single-parent commit stays exempt, because it
    points at its parent's own manifest and an honest bundle of
    one on a public base carries no tree.

    What the changed paths can't place comes back unresolved
    rather than refused or waved through. A mode change against a
    public base carries no file revision, because only the
    executable bit moved, and its bytes are the bytes a missing
    file group would leave. The caller brings evidence from
    outside the bundle for exactly those paths, and that evidence
    places the content and the mode rather than the file node,
    which ``diff_changes_only_mode`` says plainly. Subtrees below
    a merge's root are the other named limit, and the bytes can't
    do better: where a parent stands with the bases, an absent
    subtree reads the same whether it's that parent's own, which
    a repository holding the bases can fetch and an honest
    merge-only bundle doesn't carry, or a new combination of both
    parents' changes in one directory, which a conflict-free
    merge makes without naming a file. Changed-path trees, merge
    roots and every entry the carried parents let this compare
    are proved here; that subtree isn't, and the guide and the
    receipt say so instead of claiming a closure down to the
    bases.
    """

    def root(commit: BundleCommit) -> tuple[bool, dict[str, _ManifestEntry]] | None:
        node = bytes.fromhex(commit.manifest)
        if node in manifests:
            return (True, manifests[node])
        if ("", node) in trees:
            return (False, trees[("", node)])
        return None

    roots = {node: root(commit) for node, commit in commits.items()}

    def state(
        owner: str, found: tuple[bool, dict[str, _ManifestEntry]] | None,
        path: str, *, strict: bool,
    ) -> tuple[str, bytes | None, str]:
        if found is None:
            return ("unknown", None, "")
        flat, entries = found
        if flat:
            entry = entries.get(path)
            return ("absent", None, "") if entry is None else ("file", *entry)
        parts = path.split("/")
        for index, part in enumerate(parts):
            entry = entries.get(part)
            if entry is None:
                return ("absent", None, "")
            node, flag = entry
            if index == len(parts) - 1:
                if flag == "t":
                    if strict and (path, node) not in trees:
                        raise EdenError(
                            f"Sapling bundle commit {owner} changed {path}, "
                            f"whose tree {node.hex()} the bundle doesn't carry"
                        )
                    return ("tree", node, flag)
                return ("file", node, flag)
            if flag != "t":
                return ("absent", None, "")  # a file stands where a directory was
            directory = "/".join(parts[:index + 1])
            below = trees.get((directory, node))
            if below is None:
                if strict:
                    raise EdenError(
                        f"Sapling bundle commit {owner} changed {path}, but "
                        f"the bundle doesn't carry its {directory} tree "
                        f"{node.hex()}"
                    )
                return ("unknown", None, "")
            entries = below
        return ("absent", None, "")

    unresolved: list[BundleUnresolvedFile] = []
    for commit in commits.values():
        # A commit that changed a file changed its tree, and a
        # merge's root stands with nobody else however few files
        # it names, so the bundle has to carry the manifest either
        # one names. An empty single-parent commit can point at
        # its parent's manifest, which stands with the bases where
        # the parent does.
        if (
            commit.changed_paths or len(commit.parents) > 1
        ) and roots[commit.node] is None:
            raise EdenError(
                f"Sapling bundle commit {commit.node} names manifest "
                f"{commit.manifest}, which the bundle doesn't carry"
            )
        for path in commit.changed_paths:
            kind, node, flag = state(
                commit.node, roots[commit.node], path, strict=True
            )
            if kind != "file" or flag == "m" or node in files.get(path, set()):
                continue
            assert node is not None
            parents = [
                state(parent, roots.get(parent), path, strict=False)
                for parent in commit.parents
            ]
            if any(item[0] == "file" and item[1] == node for item in parents):
                continue  # a carried parent held it; only its mode moved
            if parents and any(item[0] == "unknown" for item in parents):
                unresolved.append(BundleUnresolvedFile(
                    commit=commit.node, path=path, node=node.hex()
                ))
                continue
            raise EdenError(
                f"Sapling bundle commit {commit.node} changed {path}, whose "
                f"file revision {node.hex()} the bundle doesn't carry"
            )
    for commit in commits.values():
        found = roots[commit.node]
        if found is None or not commit.parents or any(
            roots.get(parent) is None for parent in commit.parents
        ):
            continue
        flat, entries = found
        parent_roots = [roots[parent] for parent in commit.parents]
        if any(item is None or item[0] != flat for item in parent_roots):
            continue
        sides = [item[1] for item in parent_roots if item is not None]

        def compare(
            directory: str, mine: dict[str, _ManifestEntry],
            theirs: list[dict[str, _ManifestEntry]],
        ) -> None:
            for name, (node, flag) in mine.items():
                theirs_here = [side.get(name) for side in theirs]
                if any(item is not None and item[0] == node for item in theirs_here):
                    continue
                path = f"{directory}/{name}" if directory else name
                if flag == "t":
                    below = trees.get((path, node))
                    if below is None:
                        raise EdenError(
                            f"Sapling bundle commit {commit.node} names "
                            f"{path} tree {node.hex()}, which no parent held "
                            "and the bundle doesn't carry"
                        )
                    children: list[dict[str, _ManifestEntry]] = []
                    for item in theirs_here:
                        if item is None or item[1] != "t":
                            children.append({})
                        elif (child := trees.get((path, item[0]))) is None:
                            break  # that side stands with a base; stop here
                        else:
                            children.append(child)
                    else:
                        compare(path, below, children)
                elif flag != "m" and node not in files.get(path, set()):
                    raise EdenError(
                        f"Sapling bundle commit {commit.node} names {path} "
                        f"file revision {node.hex()}, which no parent held "
                        "and the bundle doesn't carry"
                    )

        compare("", entries, sides)
    return tuple(unresolved)


def read_bundle_contents(
    path: Path, *, defer_unresolved_files: bool = False
) -> BundleContents:
    """Prove a drafts bundle from its own bytes (#3500).

    Every commit, flat manifest, file and tree revision the bundle
    carries is reconstructed and hashed to its node, and the
    changed-path trees and files, the merge roots and every entry
    its carried parents let it compare have to stand in it too
    (``_bundle_closure``, since a bundle with no file groups at
    all, or a merge with no root, unbundles happily without that
    check). The framing has to end exactly where the parts say it
    does, so a truncated or padded bundle refuses rather than
    proving the prefix that survived. What this deliberately
    doesn't claim is that the bases exist, or that a subtree below
    a merge's root stands with them: the bases are public nodes
    the backing and its upstream hold, the receipt names them as
    the bundle's prerequisite, and restoring the drafts needs a
    repository that holds them.

    A changed file only a base could explain refuses here, because
    the bytes alone haven't proved it. ``defer_unresolved_files``
    hands those paths to a caller that can bring evidence from
    outside the bundle, which is what verification does for a mode
    change against a public base, and that caller owes a refusal
    for every path its evidence doesn't place.
    """

    try:
        contents = _read_bundle_contents(path)
    except (OSError, EOFError) as exc:
        raise EdenError(f"Sapling bundle doesn't read as a bundle: {exc}") from exc
    if contents.unresolved_files and not defer_unresolved_files:
        first = contents.unresolved_files[0]
        raise EdenError(
            f"Sapling bundle commit {first.commit} changed {first.path}, "
            f"whose file revision {first.node} the bundle doesn't carry "
            "and no carried parent explains"
        )
    return contents


def _read_bundle_contents(path: Path) -> BundleContents:
    reader = _bundle_stream(path)
    commits: dict[str, BundleCommit] = {}
    manifests: dict[bytes, dict[str, _ManifestEntry]] = {}
    trees: dict[tuple[str, bytes], dict[str, _ManifestEntry]] = {}
    files: dict[str, set[bytes]] = {}
    seen: list[str] = []
    while (part := _bundle_part(reader)) is not None:
        kind, params, payload = part
        seen.append(kind)
        if kind == "CHANGEGROUP":
            if set(params) != {"version", "nbchanges"} or params["version"] not in (
                "02", "03"
            ):
                raise EdenError(
                    f"Sapling bundle changegroup {params} isn't understood"
                )
            version = params["version"]
            body = _BundleReader(io.BytesIO(payload))
            for node, p1, p2, text in _changegroup_revisions(body, version):
                commit = _bundle_commit(node, p1, p2, text)
                commits[commit.node] = commit
            if params["nbchanges"] != str(len(commits)):
                raise EdenError(
                    "Sapling bundle doesn't carry the commits its header names"
                )
            manifests = {
                node: _manifest_entries(text, flat=True)
                for node, _p1, _p2, text in _changegroup_revisions(body, version)
            }
            if version == "03" and body.u32():
                # Version 03 separates its manifests from its files
                # with an empty chunk, and a chunk standing here
                # instead opens directory manifests inside the
                # changegroup. Sapling in the repositories this
                # salvage meets puts its trees in the treegroup
                # part -- all 25 retained bundles had the empty
                # chunk and no directory group -- so this shape
                # refuses by name rather than being read as trees
                # nobody has watched Sapling write here. A bundle
                # missing the chunk lands here too, since its first
                # file group is what stands in the chunk's place.
                raise EdenError(
                    "Sapling bundle changegroup 03 carries directory "
                    "manifests inside the changegroup, which this reader "
                    "doesn't understand"
                )
            while True:
                size = body.u32()
                if size == 0:
                    break
                if size <= 4:
                    raise EdenError("Sapling bundle file group is truncated")
                name = body.read(size - 4).decode("utf-8", "surrogateescape")
                revisions = _changegroup_revisions(body, version)
                if not name or name in files or not revisions:
                    raise EdenError(
                        f"Sapling bundle file group for {name!r} isn't a "
                        "file group Sapling writes"
                    )
                files[name] = {node for node, _p1, _p2, _t in revisions}
            body.refuse_rest("its changegroup files")
        elif kind == "B2X:TREEGROUP2":
            # Sapling writes cache=False for the drafts wrkslots
            # bundles, and a cache treegroup means something else:
            # its trees aren't the drafts' own, so it refuses by
            # name beside every parameter this reader doesn't know.
            if params != {"version": "1", "cache": "False", "category": "manifests"}:
                raise EdenError(f"Sapling bundle treegroup {params} isn't understood")
            for key, entries in _treegroup_revisions(payload).items():
                if trees.setdefault(key, entries) != entries:
                    raise EdenError(
                        f"Sapling bundle carries tree {key[1].hex()} two ways"
                    )
        else:
            raise EdenError(f"Sapling bundle part {kind!r} isn't understood")
    reader.refuse_rest("its last part")
    if seen not in (["CHANGEGROUP"], ["CHANGEGROUP", "B2X:TREEGROUP2"]):
        raise EdenError(f"Sapling bundle parts {seen} aren't a drafts bundle")
    return BundleContents(
        commits=commits,
        file_revisions=sum(len(nodes) for nodes in files.values()),
        tree_revisions=len(trees),
        unresolved_files=_bundle_closure(commits, manifests, trees, files),
    )

def is_inside(path: str, root: str) -> bool:
    """Whether ``path`` is ``root`` or lives beneath it."""

    return path == root or path.startswith(root.rstrip("/") + "/")


#: Repository markers an ancestor carries when Sapling or Git
#: discovery from below it could resolve to that ancestor instead of
#: the Eden mount itself (#2975 G2).
_DISCOVERY_MARKERS = (".hg", ".eden", ".git")


def discovery_ancestors(
    mount: str, known_mounts: Sequence[str] = ()
) -> tuple[str, ...]:
    """Ancestors of ``mount`` discovery could escape to (#2975 G2).

    Every proper ancestor holding a repository marker (``.hg``,
    ``.eden`` or ``.git``, directory or file), plus every known Eden
    mount that is a proper ancestor, nearest first. The mount itself
    is never listed: its own ``.hg`` symlink is the checkout.
    """

    resolved_mount = Path(os.path.realpath(mount))
    known = {os.path.realpath(item) for item in known_mounts}
    found: list[str] = []
    for ancestor in resolved_mount.parents:
        text = str(ancestor)
        if text in known or any(
            (ancestor / marker).exists() or (ancestor / marker).is_symlink()
            for marker in _DISCOVERY_MARKERS
        ):
            found.append(text)
    return tuple(found)


def discovery_proof(
    mount: str, runner: Runner
) -> tuple[bool, str]:
    """Prove ``mount`` discovers as itself in both sl forms (#2975 G1).

    Runs ``sl -R <mount> root`` and the discovery form
    ``sl --cwd <mount> root`` through ``runner`` (the host-namespace
    runner at create time), canonicalizes both answers, and requires
    each to name the mount. Returns (proven, detail): on failure the
    detail names the form and the root it reported.
    """

    canonical = os.path.realpath(mount)
    for form, argv in (
        ("sl -R", ("sl", "-R", mount, "root")),
        ("sl --cwd", ("sl", "--cwd", mount, "root")),
    ):
        rc, stdout, stderr = runner(list(argv))
        if rc != 0:
            return False, (
                f"{form} root does not answer at {mount}: "
                f"{stderr.strip() or stdout.strip() or 'sl root failed'}"
            )
        reported = os.path.realpath(stdout.strip())
        if reported != canonical:
            return False, (
                f"{form} root at {mount} reports {reported!r}, "
                "not the mount itself"
            )
    return True, canonical


#: Sapling store features whose content is fetched on demand: a backing
#: carrying either is a lazy store, so later reads may go to its upstream.
LAZY_REQUIRES = frozenset({"lazychangelog", "remotefilelog"})


def backing_repo_problem(path: Path) -> str | None:
    """Why ``path`` is not a self-contained Sapling backing repo, or None.

    Filesystem-only (no sl/eden execution), so create can fail closed
    before writing anything and tests need no daemon.
    """

    if not path.exists():
        return f"eden backing repo not seeded: {path}"
    if path.is_symlink() or not path.is_dir():
        return f"eden backing repo is not a directory: {path}"
    if not (path / ".hg" / "requires").is_file() or not (path / ".hg" / "store").is_dir():
        return f"not a Sapling backing repo: {path} (no .hg/requires or .hg/store)"
    if (path / ".hg" / "sharedpath").exists():
        return f"eden backing repo is a shared clone, not a self-contained store: {path}"
    return None


def _hgrc_default_path(hgrc: Path) -> str | None:
    """The ``[paths] default`` value in an hgrc, tolerating %include lines."""

    try:
        lines = hgrc.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return None
    in_paths = False
    for raw in lines:
        line = raw.strip()
        if line.startswith("["):
            in_paths = line == "[paths]"
            continue
        if in_paths and "=" in line:
            key, _, value = line.partition("=")
            if key.strip() == "default":
                return value.strip() or None
    return None


def backing_facts(path: Path) -> dict[str, object]:
    """Observable backing facts for seed reports: laziness and upstream.

    A lazy store (either lazy feature in its requires files) still
    fetches commit/file content from its default path on demand,
    exactly like the host backing it was cloned from; reports must
    say so instead of implying the copy is complete.
    """

    requires: list[str] = []
    for name in (path / ".hg" / "requires", path / ".hg" / "store" / "requires"):
        try:
            requires.extend(
                line.strip()
                for line in name.read_text(
                    encoding="utf-8", errors="replace"
                ).splitlines()
                if line.strip()
            )
        except OSError:
            continue
    return {
        "requires": tuple(requires),
        "lazy": bool(LAZY_REQUIRES.intersection(requires)),
        "default_path": _hgrc_default_path(path / ".hg" / "hgrc"),
    }


def measure_tree(path: Path) -> tuple[int, int]:
    """(total bytes, file count) under ``path`` without following symlinks."""

    total = 0
    files = 0
    for directory, _subdirs, names in os.walk(path):
        for name in names:
            try:
                total += os.lstat(os.path.join(directory, name)).st_size
            except OSError:
                continue
            files += 1
    return total, files


def _set_hgrc_value(hgrc: Path, section: str, key: str, value: str) -> None:
    """Set ``key`` under ``[section]`` in an hgrc, preserving other lines."""

    try:
        lines = hgrc.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        lines = []
    out: list[str] = []
    in_section = False
    done = False
    header = f"[{section}]"
    for raw in lines:
        line = raw.strip()
        if line.startswith("["):
            if in_section and not done:
                out.append(f"{key} = {value}")
                done = True
            in_section = line == header
            out.append(raw)
            continue
        if in_section and "=" in line and line.partition("=")[0].strip() == key:
            if not done:
                out.append(f"{key} = {value}")
                done = True
            continue
        out.append(raw)
    if not done:
        if not in_section:
            out.append(header)
        out.append(f"{key} = {value}")
    hgrc.write_text("\n".join(out) + "\n", encoding="utf-8")


def _set_hgrc_default_path(hgrc: Path, value: str) -> None:
    """Set ``[paths] default`` in an hgrc, preserving every other line."""

    _set_hgrc_value(hgrc, "paths", "default", value)


def _is_remote_path(value: str) -> bool:
    """Whether a ``[paths] default`` names a remote, not a local path."""

    if value.startswith(("/", ".", "~")):
        return False
    return not Path(value).exists()


def seed_backing_repo(
    runner: Runner, source: Path, staging: Path, cachepath: Path
) -> None:
    """Lazily clone ``source``'s upstream into ``staging`` (#1804).

    A lazy no-update clone of the source's ``[paths] default`` (never a
    full local clone of the source), so the seeded backing is megabytes,
    not the whole store; its ``[remotefilelog] cachepath`` points at the
    in-image ``cachepath``, written only into the new clone's own hgrc.
    Refuses when the source records no default, or a local one: there
    is then nothing remote to be lazy against. Proves the clone stands
    alone (no shared store, its default is the upstream, never the
    source checkout, and a standalone log read). The caller owns the
    staging directory, the atomic rename into place, and reporting.
    """

    problem = backing_repo_problem(source)
    if problem is not None:
        raise EdenError(problem)
    source_default_obj = backing_facts(source)["default_path"]
    source_default = (
        source_default_obj if isinstance(source_default_obj, str) else None
    )
    if source_default is None:
        raise EdenError(
            f"backing source {source} records no [paths] default; a lazy "
            "seed needs a remote upstream to clone from (staging kept "
            "for inspection)"
        )
    if not _is_remote_path(source_default):
        raise EdenError(
            f"backing source {source} default path {source_default!r} is "
            "a local path, not a remote; a lazy seed clones the upstream, "
            "so name a remote there first (staging kept for inspection)"
        )
    rc, stdout, stderr = runner(
        ["sl", "clone", "-U", source_default, str(staging)]
    )
    if rc != 0:
        raise EdenError(
            f"sl clone of the backing repo failed: "
            f"{stderr.strip() or stdout.strip() or 'sl clone failed'}"
        )
    problem = backing_repo_problem(staging)
    if problem is not None:
        raise EdenError(problem)
    if backing_facts(staging)["default_path"] == str(source):
        _set_hgrc_default_path(staging / ".hg" / "hgrc", source_default)
    _set_hgrc_value(
        staging / ".hg" / "hgrc", "remotefilelog", "cachepath", str(cachepath)
    )
    # A no-update lazy clone's working-copy parent is the null
    # commit, so a default `sl log` prints nothing with exit 0; the
    # standalone proof names the public tip explicitly.
    rc, stdout, stderr = runner(
        ["sl", "-R", str(staging), "log", "-r", "last(public())", "-T", "{node}"]
    )
    if rc != 0 or not stdout.strip():
        raise EdenError(
            f"seeded backing at {staging} does not read standalone: "
            f"{stderr.strip() or stdout.strip() or 'sl log failed'}"
        )


def _runner_accepts_timeout(runner: Runner | BytesRunner) -> bool:
    """Whether ``runner`` can be called with a ``timeout`` keyword.

    Decided from the signature up front, never by trying the capped
    call and retrying uncapped on ``TypeError``: that retry would
    re-run the command with no cap at all.
    """

    try:
        parameters = inspect.signature(runner).parameters
    except (TypeError, ValueError):
        return False
    return "timeout" in parameters or any(
        parameter.kind is inspect.Parameter.VAR_KEYWORD
        for parameter in parameters.values()
    )


def _run_with_timeout(
    runner: Runner, argv: Sequence[str], timeout: float
) -> tuple[int, str, str]:
    """Run one Eden call under ``timeout`` seconds.

    Only a runner whose signature accepts a ``timeout`` keyword is
    called, and only in that capped shape. A runner that cannot take
    a timeout is refused with :class:`EdenError` before anything runs,
    so a call (above all an ``eden start``) never silently loses its
    cap. A timeout raised by the runner propagates as
    ``subprocess.TimeoutExpired`` for the caller to turn into that
    slot's refusal.
    """

    if not _runner_accepts_timeout(runner):
        raise EdenError(
            f"eden runner {runner!r} does not accept a timeout; refusing "
            f"to run {' '.join(argv)!r} without its {timeout:g}s cap"
        )
    return runner(argv, timeout=timeout)  # type: ignore[call-arg]


def eden_state_containment_problem(
    config_dir: str, slot_dir: str, slot_root: str | None
) -> str | None:
    """Why starting a daemon from ``config_dir`` would leave its slot, or None.

    ``<slot>/.eden-state`` is inspected with ``lstat`` and its realpath
    must stay inside our slot directory, so a state dir symlinked into
    another tree refuses instead of starting a daemon against it. For
    absolute mounts the caller also passes the project's slot root and
    the derived slot directory's realpath must stay inside it, so a
    symlinked slot cannot redirect the restart outside the project. A
    missing state dir is not a problem here; the caller skips it.
    """

    try:
        os.lstat(config_dir)
    except FileNotFoundError:
        return None
    except OSError as exc:
        return f"cannot inspect .eden-state at {config_dir}: {exc}"
    resolved_state = os.path.realpath(config_dir)
    resolved_slot = os.path.realpath(slot_dir)
    if not is_inside(resolved_state, resolved_slot):
        return (
            f".eden-state at {config_dir} resolves to {resolved_state}, "
            f"outside its slot directory {slot_dir}; refusing to start a "
            "daemon against another tree"
        )
    if slot_root is not None:
        resolved_root = os.path.realpath(slot_root)
        if not is_inside(resolved_slot, resolved_root):
            return (
                f"slot directory {slot_dir} resolves to {resolved_slot}, "
                f"outside the project slot root {slot_root}; refusing to "
                "start a daemon outside this project's slots"
            )
    return None


def socket_connect(path: str, timeout: float = SOCKET_TIMEOUT_SECONDS) -> bool:
    """Whether a daemon accepts connections on its Unix socket (#2758).

    A stale socket file left by a dead daemon refuses the connection,
    so existence is never treated as health; only a completed connect
    counts as live, and only a refused or missing socket counts as
    dead. Any other failure (a timeout on a full backlog, a
    permission error, an over-long path) is unqueryable: it proves
    nothing about the daemon, so it refuses rather than reading dead.
    No process is signalled: this is a plain socket connect.
    """

    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.settimeout(timeout)
        sock.connect(path)
    except OSError as exc:
        if exc.errno in (errno.ECONNREFUSED, errno.ENOENT):
            return False
        raise UnqueryableEdenError(
            f"cannot query Eden daemon socket {path}: {exc}"
        ) from exc
    finally:
        sock.close()
    return True


def _clipped_timeout(deadline: float | None, base: float, mount: str) -> float:
    """``base`` clipped to the per-slot budget left at ``deadline`` (#2758).

    Every subprocess and socket timeout in the restart path goes
    through here, so a slot's whole probe/start/re-probe sequence —
    not just each call — stays inside the caller's budget. Running
    out refuses this checkout with its own row.
    """

    if deadline is None:
        return base
    left = deadline - time.monotonic()
    if left <= 0:
        raise EdenError(
            f"per-slot Eden restart budget exhausted for {mount}; "
            "rerun the verb for this slot"
        )
    return min(base, left)


def _socket_path(
    runner: Runner, config_dir: str, mount: str, deadline: float | None = None
) -> str:
    """The daemon socket path from ``eden socket --no-check`` (#2758).

    ``--no-check`` prints the path whether or not the socket exists,
    so the connect itself decides dead versus live. A nonzero exit or
    an empty answer means the path could not even be named, which is
    unqueryable, never dead. A path escaping the slot's own config
    dir is unqueryable too: it would name another instance's daemon.
    """

    cap = _clipped_timeout(deadline, INFO_TIMEOUT_SECONDS, mount)
    try:
        rc, stdout, stderr = _run_with_timeout(
            runner,
            ["eden", "--config-dir", config_dir, "socket", "--no-check"],
            cap,
        )
    except OSError as exc:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: {exc}"
        ) from exc
    except subprocess.TimeoutExpired as exc:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: eden socket timed "
            f"out after {cap:g}s"
        ) from exc
    if rc != 0:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: eden socket failed: "
            f"{stderr.strip() or stdout.strip() or 'eden socket failed'}"
        )
    lines = [line.strip() for line in stdout.splitlines() if line.strip()]
    if not lines:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: eden socket named no path"
        )
    path = lines[0]
    if not is_inside(os.path.realpath(path), os.path.realpath(config_dir)):
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: eden socket reports "
            f"socket {path!r} outside its config dir {config_dir}; "
            "refusing to probe another instance's daemon"
        )
    return path


def _host_mount_ok(
    manager_runner: Runner | None,
    mount: str,
    probe_slice: str | None = None,
    deadline: float | None = None,
) -> bool:
    """Whether ``sl root`` answers for ``mount`` from the host namespace.

    Runs as a transient user *service* (never a scope: a scope would
    inherit the caller's private mount namespace, #2758) so the read
    judges the mount the host sees. The service is bounded by the
    manager itself (``RuntimeMaxSec``) as well as by the runner cap,
    so a hung FUSE read refuses this slot alone. ``probe_slice``
    (configuration ``eden_probe_slice``) places the service in that
    slice; absent means the manager's default slice.
    """

    if manager_runner is None:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: no user-manager "
            "runner; refusing to judge the mount from this namespace"
        )
    cap = _clipped_timeout(deadline, MANAGER_PROBE_TIMEOUT_SECONDS, mount)
    runtime = min(MANAGER_PROBE_RUNTIME_SECONDS, max(1, int(cap)))
    argv = [
        "systemd-run", "--user", "--wait", "--pipe", "--collect",
        f"--property=RuntimeMaxSec={runtime}s",
        "--property=TimeoutStopSec=5s",
    ]
    if probe_slice is not None:
        argv.append(f"--slice={probe_slice}")
    argv += ["--", "sl", "-R", mount, "root"]
    try:
        rc, stdout, stderr = _run_with_timeout(manager_runner, argv, cap)
    except OSError as exc:
        raise EdenError(
            f"user manager unreachable while probing mount {mount}: {exc}"
        ) from exc
    except subprocess.TimeoutExpired as exc:
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: host mount read "
            f"timed out after {cap:g}s"
        ) from exc
    if rc != 0 and (
        "Failed to connect to bus" in stderr or "No medium found" in stderr
    ):
        raise EdenError(
            f"user manager unreachable while probing mount {mount}: "
            f"{stderr.strip()}; run from the coordinator or through "
            "agentctl restore"
        )
    return rc == 0 and os.path.realpath(stdout.strip()) == os.path.realpath(mount)


def _show_unit(
    manager_runner: Runner,
    unit: str,
    mount: str,
    deadline: float | None = None,
) -> tuple[str, str]:
    """(ActiveState, LoadState) for one exact unit, or an unreachable error."""

    cap = _clipped_timeout(deadline, MANAGER_SHOW_TIMEOUT_SECONDS, mount)
    try:
        rc, stdout, stderr = _run_with_timeout(
            manager_runner,
            ["systemctl", "--user", "show", "-p", "ActiveState,LoadState", unit],
            cap,
        )
    except OSError as exc:
        raise EdenError(
            f"user manager unreachable while checking {unit} for {mount}: {exc}"
        ) from exc
    except subprocess.TimeoutExpired as exc:
        raise EdenError(
            f"user manager unreachable while checking {unit} for {mount}: "
            f"query timed out after {cap:g}s"
        ) from exc
    if rc != 0:
        raise EdenError(
            f"user manager unreachable while checking {unit} for {mount}: "
            f"{stderr.strip() or stdout.strip() or 'systemctl show failed'}; "
            "run from the coordinator or through agentctl restore"
        )
    fields: dict[str, str] = {}
    for line in stdout.splitlines():
        key, sep, value = line.partition("=")
        if sep:
            fields[key.strip()] = value.strip()
    return fields.get("ActiveState", ""), fields.get("LoadState", "")


def restart_slot_daemon(
    runner: Runner,
    config_dir: str,
    mount: str,
    *,
    dry_run: bool = False,
    manager_runner: Runner | None = None,
    connect: Callable[[str, float], bool] | None = None,
    hand_units: Sequence[str] = (),
    probe_slice: str | None = None,
    deadline: float | None = None,
) -> str:
    """Restart one slot's Eden daemon when it is dead (#1977, #2758).

    Returns ``already-healthy`` when the daemon is proven alive,
    ``restarted`` when our own start made it answer,
    ``started-elsewhere`` when our start failed but the re-probe
    answers (someone else started it), or, with ``dry_run``,
    ``would-restart`` for a dead daemon (no start is run).

    Health requires the daemon itself, never its on-disk config
    (#2758): the daemon socket (found with ``eden socket``) must
    accept a connection, ``eden info`` must still parse and name this
    mount (identity only; its answer alone proves nothing), and, on
    a real run, ``sl -R <mount> root`` must answer from the host
    namespace through a transient user-manager service. Only a
    daemon proven down that way is started, and only through the
    user manager (``systemctl --user start`` of the slot's own
    ``edenfs@`` unit), so the mount lands in the host namespace no
    matter which shell ran the verb; a hand-made unit already
    serving this state dir, an active unit whose daemon does not
    answer, a missing template unit, or an unreachable manager each
    refuse this slot. A dry run never contacts the manager. No
    checkout is created, so the host cap is untouched. Unqueryable
    answers refuse rather than start blindly, and every call is
    bounded so a timeout refuses this slot alone. When ``deadline``
    (a ``time.monotonic`` instant) is given, every subprocess and
    socket timeout is clipped to the time left, so the whole
    sequence stays inside the caller's per-slot budget; running out
    refuses this checkout with its own budget reason.
    """

    connect_fn = socket_connect if connect is None else connect

    def query_info() -> CheckoutInfo | None:
        cap = _clipped_timeout(deadline, INFO_TIMEOUT_SECONDS, mount)
        try:
            rc, stdout, stderr = _run_with_timeout(
                runner,
                ["eden", "--config-dir", config_dir, "info", mount],
                cap,
            )
        except OSError as exc:
            raise UnqueryableEdenError(
                f"cannot query Eden daemon for {mount}: {exc}"
            ) from exc
        except subprocess.TimeoutExpired as exc:
            raise UnqueryableEdenError(
                f"cannot query Eden daemon for {mount}: eden info timed "
                f"out after {cap:g}s"
            ) from exc
        if rc != 0:
            return None
        try:
            info = parse_info(stdout)
        except EdenError as exc:
            raise UnqueryableEdenError(
                f"cannot query Eden daemon for {mount}: {exc}"
            ) from exc
        if info.mount != mount:
            raise UnqueryableEdenError(
                f"eden info for {mount} reports mount {info.mount!r}; "
                "refusing to treat another checkout's daemon as this slot's"
            )
        return info

    def probe() -> bool:
        """Whether the daemon is proven alive (host view on real runs)."""

        path = _socket_path(runner, config_dir, mount, deadline)
        if not connect_fn(
            path, _clipped_timeout(deadline, SOCKET_TIMEOUT_SECONDS, mount)
        ):
            # Dead or absent socket: still classify the config answer,
            # so garbage config refuses instead of starting blindly.
            query_info()
            return False
        if query_info() is None:
            raise UnqueryableEdenError(
                f"cannot query Eden daemon for {mount}: daemon socket "
                "answers but eden info does not"
            )
        if dry_run:
            return True
        if _host_mount_ok(manager_runner, mount, probe_slice, deadline):
            return True
        raise EdenError(
            f"Eden daemon for {mount} answers but its mount does not "
            "read from the host namespace; refusing to restart a live "
            "daemon (a separate decision)"
        )

    if probe():
        return "already-healthy"
    if dry_run:
        return "would-restart"
    if manager_runner is None:
        raise UnqueryableEdenError(
            f"cannot restart Eden daemon for {mount}: no user-manager "
            "runner; refusing to start it in this namespace"
        )
    if re.search(r"[^A-Za-z0-9._/-]", config_dir):
        raise UnqueryableEdenError(
            f"cannot query Eden daemon for {mount}: config dir "
            f"{config_dir!r} has characters the daemon unit name "
            "cannot escape faithfully; refusing to name a unit for it"
        )
    unit = unit_name(config_dir)
    # Start only from a proven-idle manager state: any unit that
    # could be bringing a daemon up (activating, reloading,
    # deactivating, or an answer that does not parse) refuses by
    # name, so two daemons never race one state dir (#2758).
    for candidate in (unit, *hand_units):
        active_state, load_state = _show_unit(
            manager_runner, candidate, mount, deadline
        )
        if candidate == unit and load_state == "not-found":
            raise EdenError(
                f"cannot start Eden daemon for {mount}: unit {unit} is "
                "not installed on this host; install the EdenFS user "
                "units, then retry"
            )
        if candidate == unit and load_state != "loaded":
            raise EdenError(
                f"cannot start Eden daemon for {mount}: unit {unit} "
                f"has LoadState {load_state or 'unparsable'}; refusing "
                "to start it in that state"
            )
        if active_state not in ("inactive", "failed"):
            if candidate == unit and active_state == "active":
                raise EdenError(
                    f"Eden daemon unit {unit} for {mount} is active but "
                    "the daemon does not answer; refusing to restart a "
                    "live daemon (a separate decision)"
                )
            raise EdenError(
                f"Eden daemon for {mount} is already served by unit "
                f"{candidate} (state {active_state or 'unparsable'}); "
                "refusing to start a second daemon for the same "
                "state dir"
            )
    if deadline is not None:
        # Never issue a start the budget cannot also verify (#2758):
        # the start job would carry on in the manager while this
        # row reported a misleading refusal.
        left = deadline - time.monotonic()
        required = (
            START_TIMEOUT_SECONDS
            + INFO_TIMEOUT_SECONDS
            + SOCKET_TIMEOUT_SECONDS
            + INFO_TIMEOUT_SECONDS
            + MANAGER_PROBE_TIMEOUT_SECONDS
        )
        if left < required:
            raise EdenError(
                f"not enough per-slot budget left to start and verify "
                f"Eden daemon for {mount}: {left:.0f}s left, "
                f"{required:.0f}s needed; rerun the verb for this slot"
            )
    start_error: EdenError | None = None
    start_cap = _clipped_timeout(deadline, START_TIMEOUT_SECONDS, mount)
    try:
        rc, stdout, stderr = _run_with_timeout(
            manager_runner,
            ["systemctl", "--user", "start", unit],
            start_cap,
        )
    except OSError as exc:
        start_error = EdenError(
            f"user manager unreachable while starting {unit} for {mount}: {exc}"
        )
    except subprocess.TimeoutExpired:
        start_error = EdenError(
            f"starting Eden daemon for {mount} timed out after "
            f"{start_cap:g}s"
        )
    else:
        if rc == 0:
            try:
                healthy = probe()
            except EdenError as after:
                raise EdenError(
                    f"Eden daemon for {mount} did not answer after "
                    f"start: {after}"
                ) from after
            if not healthy:
                raise EdenError(
                    f"Eden daemon for {mount} did not answer after start"
                )
            return "restarted"
        start_error = EdenError(
            f"cannot start Eden daemon for {mount} through unit {unit}: "
            f"{stderr.strip() or stdout.strip() or 'systemctl start failed'}"
        )
    # The start failed, but another starter may have won meanwhile:
    # probe once more before refusing this slot. It answering now
    # is not our restart, so it is labelled accordingly.
    try:
        healthy = probe()
    except EdenError as after:
        raise EdenError(
            f"{start_error}; re-probe after the failed start: {after}"
        ) from after
    if not healthy:
        raise EdenError(
            f"{start_error}; re-probe after the failed start: daemon "
            "still does not answer"
        )
    return "started-elsewhere"


def provision_checkout(
    runner: Runner,
    config_dir: str,
    backing: str,
    mount: str,
    rev: str | None,
) -> tuple[CheckoutInfo, tuple[Redirection, ...]]:
    """Clone one checkout and prove its redirections stay in bounds.

    The caller owns the mount's parent directory and cleanup on
    failure; this only runs the daemon commands and verifies.
    """

    argv = ["eden", "--config-dir", config_dir, "clone", backing, mount]
    if rev is not None:
        argv += ["--rev", rev]
    rc, stdout, stderr = runner(argv)
    if rc != 0:
        raise EdenError(f"eden clone failed: {stderr.strip() or stdout.strip()}")
    rc, stdout, stderr = runner(
        ["eden", "--config-dir", config_dir, "info", mount]
    )
    if rc != 0:
        raise EdenError(f"eden info failed after clone: {stderr.strip()}")
    info = parse_info(stdout)
    rc, stdout, stderr = runner(
        ["eden", "--config-dir", config_dir, "redirect", "list",
         "--mount", mount, "--json"]
    )
    if rc != 0:
        raise EdenError(f"eden redirect list failed: {stderr.strip()}")
    return info, parse_redirections(stdout)


#: Local buck2 settings written into every Eden slot of a buck2
#: project (a checkout root holding .buckconfig). buck2's daemon
#: resource control otherwise spawns the daemon in its own
#: buck2.slice scope, outside the slot slice, so the slot's CPU and
#: memory caps do not hold for the daemon or its actions. With
#: resource control off the daemon inherits the caller's cgroup --
#: the slot slice -- and the slot caps govern the whole build.
#: buck2's per-action suspension is traded away; the slot slice's
#: MemoryMax/CPUQuota remain the bound. The file is the checkout's
#: own local settings (never checked in), so it survives daemon
#: restarts and dies with the slot.
SLOT_BUCK_SETTINGS = """\
# Written by wrkslots at slot creation: keep the buck2 daemon and
# its actions inside this slot's cgroup slice, where the slot's
# CPU and memory caps hold, instead of buck2's own buck2.slice.
[resource_control]
status = "off"
"""


#: Largest existing settings file the merge reads. Buck settings are
#: small hand-written files; anything past the cap is refused whole
#: rather than read truncated and rewritten shorter.
_BUCK_SETTINGS_MAX_BYTES = 1 << 20

_BUCK_SECTION_HEADER = re.compile(
    r"^\s*\[\[?\s*([^\]]+?)\s*\]\]?\s*(?:#.*)?$"
)
_BUCK_STATUS_VALUE = re.compile(
    r"^(\s*status\s*=\s*)(?:\"[^\"]*\"|'[^']*'|[^\s#]+)(\s*(?:#.*)?)(\r?\n)?$"
)


def _buck_resource_control_off(text: str, source: str) -> bool:
    """Whether one settings text parses with resource control off.

    Invalid TOML refuses: a pre-broken settings file is the owner's
    to fix, and rewriting it would hide the breakage while buck2
    still refuses to start.
    """

    # The TOML reader loads here, not at module scope, so the
    # command starts on Python 3.10 even where its declared
    # tomli dependency is absent.
    if sys.version_info >= (3, 11):
        import tomllib
    else:  # Python 3.10: the tomli package provides the same API
        try:
            import tomli as tomllib
        except ModuleNotFoundError as exc:
            raise EdenError(
                "reading buck settings on Python 3.10 requires tomli, but "
                "that package is not installed; repair this installation "
                "with: python3 -m pip install 'tomli>=2'"
            ) from exc
    try:
        parsed = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise EdenError(
            f"{source} is not valid TOML ({exc}); fix or remove it, "
            "then retry the create"
        ) from exc
    section = parsed.get("resource_control")
    return isinstance(section, dict) and section.get("status") == "off"


def _fsync_dir(directory: Path) -> None:
    fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _read_buck_settings(fd: int, source: str) -> str:
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode):
        raise EdenError(
            f"{source} is not a regular file; replace it with one, "
            "then retry the create"
        )
    if info.st_size > _BUCK_SETTINGS_MAX_BYTES:
        raise EdenError(
            f"{source} is {info.st_size} bytes, past the "
            f"{_BUCK_SETTINGS_MAX_BYTES}-byte merge limit; trim it "
            "or set [resource_control] status = \"off\" in it, then "
            "retry the create"
        )
    chunks: list[bytes] = []
    while chunk := os.read(fd, 64 * 1024):
        chunks.append(chunk)
    try:
        return b"".join(chunks).decode("utf-8")
    except UnicodeDecodeError as exc:
        raise EdenError(
            f"{source} is not valid UTF-8 TOML ({exc}); fix or "
            "remove it, then retry the create"
        ) from exc


def write_slot_buck_settings(mount: Path) -> bool:
    """Write the slot-local buck2 settings into one Eden checkout.

    Only a buck2 project root (one holding .buckconfig) gets the
    file; other checkouts are left byte-identical. An existing
    settings file keeps every other section and key: only the
    [resource_control] status is merged to "off", and the merged
    text must parse with that status before it replaces anything.
    A symlink at the settings path is never written through: the
    create proceeds only when the link target already parses with
    resource control off, and refuses otherwise, so the slot caps
    are never silently unenforced. Every write lands atomically
    (temp file + rename in the same directory). Returns whether
    enforcement is in place (written now, or already off).
    """

    if not (mount / ".buckconfig").is_file():
        return False
    target = mount / ".bucksettings.local.toml"
    if target.is_symlink():
        fd = os.open(target, os.O_RDONLY | os.O_NONBLOCK)
        try:
            existing = _read_buck_settings(fd, str(target))
        finally:
            os.close(fd)
        if _buck_resource_control_off(existing, str(target)):
            return True
        raise EdenError(
            f"{target} is a symlink whose target does not set "
            "[resource_control] status = \"off\"; replace the symlink "
            "with a regular file or set the status in its target, "
            "then retry the create"
        )
    if target.exists():
        fd = os.open(target, os.O_RDONLY | os.O_NOFOLLOW)
        try:
            existing = _read_buck_settings(fd, str(target))
        finally:
            os.close(fd)
        if _buck_resource_control_off(existing, str(target)):
            return True
        content = _merge_buck_resource_control_off(existing)
        try:
            verified = _buck_resource_control_off(content, str(target))
        except EdenError:
            verified = False
        if not verified:
            raise EdenError(
                f"merging [resource_control] status = \"off\" into "
                f"{target} did not verify; set it by hand, then "
                "retry the create"
            )
    else:
        content = SLOT_BUCK_SETTINGS
    tmp = mount / ".bucksettings.local.toml.wrkslots-tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    try:
        os.write(fd, content.encode("utf-8"))
        os.fsync(fd)
    finally:
        os.close(fd)
    os.replace(tmp, target)
    _fsync_dir(mount)
    return True


def _merge_buck_resource_control_off(existing: str) -> str:
    """Set [resource_control] status = "off" in one settings text.

    Section headers may carry surrounding space and a trailing
    comment; a replaced status keeps its trailing comment and only
    the value token changes.
    """

    lines = existing.splitlines(keepends=True)
    section: int | None = None
    for index, line in enumerate(lines):
        header = _BUCK_SECTION_HEADER.match(line.rstrip("\r\n"))
        if header is not None:
            if header.group(1).strip() == "resource_control" and "[[" not in line:
                section = index
            elif section is not None:
                break
            continue
        if section is not None:
            status = _BUCK_STATUS_VALUE.match(line)
            if status is not None:
                ending = status.group(3) or ""
                lines[index] = f'{status.group(1)}"off"{status.group(2)}{ending}'
                return "".join(lines)
    if section is None:
        text = existing
        if text and not text.endswith("\n"):
            text += "\n"
        return text + '[resource_control]\nstatus = "off"\n'
    if not lines[section].endswith("\n"):
        lines[section] += "\n"
    lines.insert(section + 1, 'status = "off"\n')
    return "".join(lines)


def remove_sequence(
    runner: Runner,
    config_dir: str,
    mount: str,
    targets: Sequence[str],
    orphaned_before: int,
    *,
    already_removed: bool = False,
    cleanup: Callable[[], tuple[str, ...]] | None = None,
) -> tuple[str, ...]:
    """Run Eden removal and return orphan problems (empty is clean).

    Stops the per-slot daemon after the mount is gone, runs the
    caller's own redirection cleanup, and only then judges what is
    still present (#3076): a snapshot taken before the sequence
    reports every target that existed then, whatever Eden or the
    cleanup did. ``targets`` are the derived paths that must be
    gone; storage the slot or cache teardown owns is not passed.
    ``already_removed`` is a mount the caller proved absent and
    unlisted, so there is no checkout for ``eden remove`` to take
    and the daemon stop and verification are the whole sequence.
    The caller owns subvolume deletion and must refuse while
    problems remain.
    """

    if not already_removed:
        rc, _out, stderr = runner(
            ["eden", "--config-dir", config_dir, "remove", "-y", mount]
        )
        if rc != 0:
            return (f"eden remove failed: {stderr.strip()}",)
    runner(["eden", "--config-dir", config_dir, "stop"])
    # Stop and disable this slot's OWN daemon unit and prove it gone
    # (#1702): `eden stop` alone leaves the systemd unit able to
    # restart the daemon, which the removal census then refuses.
    # The shared default daemon (no --config-dir) is never named.
    # `disable` passes --no-reload (#2694): a plain disable reloads
    # the user manager implicitly, which can lose other teams'
    # metered runs; --no-reload still removes the enablement
    # symlinks, and the is-active census below reads live state.
    unit = unit_name(config_dir)
    for verb in ("stop", "disable"):
        argv = ["systemctl", "--user", verb]
        if verb == "disable":
            argv.append("--no-reload")
        argv.append(unit)
        rc, _out, stderr = runner(argv)
        if rc != 0 and "not loaded" not in stderr:
            return (
                f"cannot {verb} the slot's daemon unit {unit}: "
                f"{stderr.strip()}; run {shlex.join(argv)}",
            )
    rc, stdout, _err = runner(["systemctl", "--user", "is-active", unit])
    if stdout.strip() == "active":
        return (
            f"daemon unit {unit} is still active after stop; "
            f"run {shlex.join(['systemctl', '--user', 'stop', unit])}",
        )
    if cleanup is not None:
        problems = cleanup()
        if problems:
            return problems
    rc, stdout, stderr = runner(["eden", "--config-dir", config_dir, "list"])
    if rc != 0:
        return (f"eden list failed after remove: {stderr.strip()}",)
    mounts_after = parse_mount_list(stdout)
    # Always the slot's own instance: without --config-dir eden resolves
    # through the user's default instance, which is never touched (#2313).
    rc, stdout, stderr = runner(
        ["eden", "--config-dir", config_dir, "du", "--json", mount]
    )
    orphaned_after = orphaned_before
    if rc == 0:
        try:
            orphaned_after = parse_orphaned_bytes(stdout)
        except EdenError:
            orphaned_after = orphaned_before
    return verify_removed(
        mounts_after,
        mount,
        targets,
        tuple(
            target
            for target in targets
            if Path(target).exists() or Path(target).is_symlink()
        ),
        orphaned_before,
        orphaned_after,
    )


def verify_removed(
    mounts_after: Sequence[str],
    mount: str,
    targets: Sequence[str],
    existing_paths: Sequence[str],
    orphaned_before: int,
    orphaned_after: int,
) -> tuple[str, ...]:
    """Orphan checks after ``eden remove``; empty means fully removed.

    ``eden remove`` leaves buck-out targets behind, so removal is
    only proven when the mount is unlisted, every recorded target
    path is gone, and orphaned-redirection bytes did not grow.
    """

    problems: list[str] = []
    if mount in mounts_after:
        problems.append(f"mount still listed by eden: {mount}")
    for target in targets:
        if target in existing_paths:
            problems.append(f"redirection target still present: {target}")
    if orphaned_after > orphaned_before:
        problems.append(
            f"orphaned redirections grew: {orphaned_before} -> {orphaned_after} bytes"
        )
    return tuple(problems)


def unit_name(config_dir: str) -> str:
    """The per-slot daemon unit: ``edenfs@<escaped state dir>.service`` (#1423).

    The escaping covers the characters Path-built config dirs can
    contain; a leading dot or a doubled slash is not escaped the way
    ``systemd-escape --path`` would, and neither is reachable from a
    config dir built from a slot path.
    """

    escaped = config_dir.lstrip("/").replace("-", "\\x2d").replace("/", "-")
    return f"edenfs@{escaped}.service"


#: Per-checkout Sapling draft ledger (#1925). The ledger lives in a
#: sidecar file under the slot's ``.eden-state`` (see cli.py), never in
#: a slot record, so an older wrkslots reader never parses it.
DRAFT_LEDGER_SCHEMA = 1
DRAFT_LEDGER_KIND = "wrkslots-eden-draft-ledger"

_NODE_RE = re.compile(r"^[0-9a-f]{40}$")


@dataclass(frozen=True)
class DraftLedger:
    """Draft nodes one Eden checkout has owned, per wrkslots' own record."""

    slot: str
    checkout: str
    generation: int | None
    nodes: tuple[str, ...]
    captured_at: str | None
    last_error: str | None
    #: Nodes an operator explicitly declared not this slot's, as
    #: (node, declared-by, declared-at); the audit record of a
    #: first-capture judgement (#1925 review, fix round 2).
    disowned: tuple[tuple[str, str, str], ...] = ()


def draft_ledger_payload(ledger: DraftLedger) -> dict[str, object]:
    """The canonical JSON object for one draft ledger sidecar."""

    return {
        "schema": DRAFT_LEDGER_SCHEMA,
        "kind": DRAFT_LEDGER_KIND,
        "slot": ledger.slot,
        "checkout": ledger.checkout,
        "generation": ledger.generation,
        "nodes": list(ledger.nodes),
        "captured_at": ledger.captured_at,
        "last_error": ledger.last_error,
        "disowned": [
            {"node": node, "by": by, "at": at}
            for node, by, at in ledger.disowned
        ],
    }


def draft_ledger_from_obj(raw: object, label: str) -> DraftLedger:
    """Validate one parsed draft ledger object; refuse any other shape."""

    if not isinstance(raw, dict):
        raise EdenError(f"{label} is not a JSON object")
    expected = {"schema", "kind", "slot", "checkout", "generation",
                "nodes", "captured_at", "last_error"}
    # Ledgers written before the disowned record existed are read
    # with an empty one; every other key stays exact.
    if set(raw) not in (expected, expected | {"disowned"}):
        raise EdenError(f"{label} has unexpected or missing keys")
    if raw["schema"] != DRAFT_LEDGER_SCHEMA or raw["kind"] != DRAFT_LEDGER_KIND:
        raise EdenError(f"{label} is not a schema {DRAFT_LEDGER_SCHEMA} draft ledger")
    slot, checkout = raw["slot"], raw["checkout"]
    if not isinstance(slot, str) or not slot or not isinstance(checkout, str) or not checkout:
        raise EdenError(f"{label} lacks a slot or checkout name")
    generation = raw["generation"]
    if generation is not None and (
        not isinstance(generation, int) or isinstance(generation, bool) or generation < 1
    ):
        raise EdenError(f"{label} has an invalid generation")
    nodes_raw = raw["nodes"]
    if not isinstance(nodes_raw, list) or any(
        not isinstance(node, str) or not _NODE_RE.fullmatch(node) for node in nodes_raw
    ):
        raise EdenError(f"{label} holds a node that is not a full Sapling commit id")
    if list(nodes_raw) != sorted(set(nodes_raw)):
        raise EdenError(f"{label} nodes are not sorted and deduplicated")
    captured_at, last_error = raw["captured_at"], raw["last_error"]
    if captured_at is not None and not isinstance(captured_at, str):
        raise EdenError(f"{label} has an invalid captured_at")
    if last_error is not None and not isinstance(last_error, str):
        raise EdenError(f"{label} has an invalid last_error")
    disowned: list[tuple[str, str, str]] = []
    disowned_raw = raw.get("disowned", [])
    if not isinstance(disowned_raw, list):
        raise EdenError(f"{label} has an invalid disowned record")
    for item in disowned_raw:
        if (
            not isinstance(item, dict) or set(item) != {"node", "by", "at"}
            or not isinstance(item["node"], str)
            or not _NODE_RE.fullmatch(item["node"])
            or not isinstance(item["by"], str) or not item["by"]
            or not isinstance(item["at"], str) or not item["at"]
        ):
            raise EdenError(f"{label} holds an invalid disowned entry")
        disowned.append((item["node"], item["by"], item["at"]))
    if disowned != sorted(disowned):
        raise EdenError(f"{label} disowned entries are not sorted")
    if {node for node, _by, _at in disowned} & set(nodes_raw):
        raise EdenError(f"{label} both owns and disowns a node")
    return DraftLedger(
        slot=slot, checkout=checkout, generation=generation,
        nodes=tuple(nodes_raw), captured_at=captured_at, last_error=last_error,
        disowned=tuple(disowned),
    )


def _run_nodes(runner: Runner, mount: str, revset: str) -> tuple[str, ...]:
    rc, stdout, stderr = runner(
        ["sl", "-R", mount, "log", "-r", revset, "-T", "{node}\n"]
    )
    if rc != 0:
        raise EdenError(
            f"Sapling accounting failed (sl -R {mount} log -r {revset!r}): "
            f"{stderr.strip() or stdout.strip()}"
        )
    nodes: list[str] = []
    seen: set[str] = set()
    for line in stdout.splitlines():
        node = line.strip()
        if node and node not in seen:
            seen.add(node)
            nodes.append(node)
    return tuple(nodes)


def draft_stack_nodes(runner: Runner, mount: str) -> tuple[str, ...]:
    """Draft ancestors of this mount's working-copy parent, only.

    This is the per-checkout attribution primitive (#1925): the
    working-copy parent is per mount even when the backing store is
    shared, so another checkout's drafts enter only when this
    checkout stacked or moved onto them.
    """

    return _run_nodes(runner, mount, "draft() & ::.")


def successor_nodes(
    runner: Runner, mount: str, nodes: Sequence[str]
) -> tuple[str, ...]:
    """Current successors of ``nodes`` (rewrites such as amend), inclusive.

    Children are deliberately not included: another checkout may
    stack a child on a recorded draft, and that child is not this
    checkout's work merely for descending from it.
    """

    if not nodes:
        return ()
    return _batched_revset_nodes(runner, mount, "successors", nodes)


def present_successor_nodes_batched(
    runner: Runner, mount: str, nodes: Sequence[str]
) -> tuple[str, ...]:
    """Successors of many nodes in chunked batched queries (S6).

    One Sapling call per 200 nodes, never one per node, so a
    polluted ledger cannot hold a lock for minutes.
    """

    found: list[str] = []
    ordered = sorted(set(nodes))
    for start in range(0, len(ordered), 200):
        chunk = ordered[start:start + 200]
        revset = "successors(" + " + ".join(
            f"present({node})" for node in chunk
        ) + ")"
        for node in _run_nodes(runner, mount, revset):
            if node not in found:
                found.append(node)
    return tuple(found)


def _node_chunks(nodes: Sequence[str]) -> tuple[tuple[str, ...], ...]:
    """``nodes`` in chunks of 200, unique in first-seen order (#3187).

    The chunking helpers above sort and deduplicate, which suits a
    set-valued revset. Classification can't borrow that: it owes
    its caller the ledger's own order, duplicates of a hidden node
    included, so the batched queries below ask about each node once
    and hand back a dict the caller walks its original sequence
    against. Empty input makes no chunk, because real Sapling
    rejects both ``-r ""`` and ``-r "present()"`` with a parse
    error rather than answering with nothing.
    """

    ordered = tuple(dict.fromkeys(nodes))
    return tuple(
        ordered[start:start + 200] for start in range(0, len(ordered), 200)
    )


def _successor_rows(
    runner: Runner, mount: str, nodes: Sequence[str], *,
    hidden: bool, required: bool,
) -> dict[str, tuple[str, ...]]:
    """Successor tokens by node, one Sapling call per chunk (#3187).

    The ``revset()`` template function evaluates the literal
    per-node ``successors(present(node))`` inside one process, so
    Sapling answers exactly the question the per-node call asked,
    for each node, and the grouping survives. That matters more
    than it looks: a union ``successors()`` plus ``predecessors()``
    to work out which ledger nodes came up empty would rest on an
    argument about mutation-graph transitivity, return nodes in
    revision order instead of ledger grouping, and answer
    differently with and without ``--hidden`` (probed on real
    Sapling). Only hashes travel here, so spaces and newlines are
    safe separators by construction. ``--hidden`` reaches into
    ``revset()`` too, which the same probe confirmed.

    A known node with no visible successor and an unknown node
    both fail to produce successors -- the first may or may not
    produce a row, since naming a hash explicitly seems to unhide
    it even without ``--hidden``, and nothing here depends on
    that. The caller sends both to the hidden queries, which is
    where unknown gets decided.

    ``required`` keeps a failure asymmetry the per-node code had
    on purpose. The visible query decides whether a draft is
    accounted, so its failure refuses. The hidden one only
    improves a name in a refusal, so a failed chunk contributes
    nothing and the other chunks still answer.
    """

    template = (
        "{node} {revset('successors(present(%s))', node) % '{node}|{rev} '}\n"
        if hidden
        else "{node} {revset('successors(present(%s))', node) % '{node} '}\n"
    )
    found: dict[str, tuple[str, ...]] = {}
    for chunk in _node_chunks(nodes):
        revset = _present_revset(chunk)
        argv = ["sl", "-R", mount, "log"]
        if hidden:
            argv.append("--hidden")
        argv += ["-r", revset, "-T", template]
        rc, stdout, stderr = runner(argv)
        if rc != 0:
            if required:
                raise EdenError(
                    f"Sapling accounting failed (sl -R {mount} log "
                    f"-r {revset!r}): {stderr.strip() or stdout.strip()}"
                )
            continue
        for line in stdout.splitlines():
            tokens = line.split()
            if not tokens or tokens[0] not in chunk or tokens[0] in found:
                continue
            found[tokens[0]] = tuple(dict.fromkeys(tokens[1:]))
    return found


def _json_rows(text: str) -> list[Mapping[str, object]] | None:
    """One JSON object per line, or None when a line isn't one.

    Sapling's ``|json`` filter escapes the text, so a description
    holding a forged JSON object, quotes, a tab or non-ASCII
    can't forge a row or be mangled by the text runner's decoding
    (probed on real Sapling). A line that still doesn't read is
    output wrkslots can't trust, and the caller decides whether
    that refuses or only loses an improved name.
    """

    rows: list[Mapping[str, object]] = []
    for line in text.splitlines():
        if not line.strip():
            continue
        try:
            row = json.loads(line)
        except ValueError:
            return None
        if not isinstance(row, dict):
            return None
        rows.append(row)
    return rows


def _hidden_subjects(
    runner: Runner, mount: str, nodes: Sequence[str], *, required: bool
) -> dict[str, str]:
    """Subjects of the known hidden nodes among ``nodes`` (#3187).

    An absent row means the store doesn't know the node, which is
    what makes an unknown ledger node refuse by name. ``present()``
    keeps the query from autopulling an unknown node from the
    store's default path (#1925 review, fix round 2). A failed
    query is not an unknown node, so the required reading refuses
    rather than drop a hidden draft on a transient Sapling error;
    the other reading names the newest hidden successor, and
    losing it only leaves the refusal naming the recorded node.
    """

    found: dict[str, str] = {}
    for chunk in _node_chunks(nodes):
        revset = _present_revset(chunk)
        rc, stdout, stderr = runner(
            ["sl", "-R", mount, "log", "--hidden", "-r", revset,
             "-T", "{dict(node=node, subject=desc|firstline)|json}\n"]
        )
        rows = _json_rows(stdout) if rc == 0 else None
        if rows is None:
            if required:
                raise EdenError(
                    f"Sapling hidden query failed (sl -R {mount} log "
                    f"--hidden -r {revset!r}): "
                    f"{stderr.strip() or stdout.strip()}"
                )
            continue
        for row in rows:
            node, subject = row.get("node"), row.get("subject")
            if (
                isinstance(node, str) and node in chunk
                and isinstance(subject, str) and node not in found
            ):
                found[node] = subject
    return found


def _latest_hidden_successors(
    runner: Runner, mount: str, nodes: Sequence[str]
) -> dict[str, tuple[str, str]]:
    """The newest hidden successor of each node that has one (#3187).

    When an amended successor is itself hidden, finish must name
    that successor (the current content), not the stale recorded
    predecessor (#1925 review, fix round 2). The newest is the
    maximum ``rev``, with ties going to the first Sapling named,
    and a node whose newest is itself has none. Malformed tokens
    are skipped and a failed chunk contributes nothing, exactly
    as the per-node call shrugged, because this only improves a
    name in a refusal the subject query already earned.
    """

    chosen: dict[str, str] = {}
    rows = _successor_rows(runner, mount, nodes, hidden=True, required=False)
    for node, tokens in rows.items():
        best: tuple[int, str] | None = None
        for token in tokens:
            parts = token.split("|")
            if len(parts) != 2 or not _NODE_RE.fullmatch(parts[0]):
                continue
            try:
                rev = int(parts[1])
            except ValueError:
                continue
            if best is None or rev > best[0]:
                best = (rev, parts[0])
        if best is not None and best[1] != node:
            chosen[node] = best[1]
    subjects = _hidden_subjects(
        runner, mount, tuple(chosen.values()), required=False
    )
    return {
        node: (latest, subjects[latest])
        for node, latest in chosen.items() if latest in subjects
    }


def draft_candidate_info(
    runner: Runner, mount: str, *, hidden: bool = False
) -> tuple[tuple[str, str, int, str], ...]:
    """Store drafts outside this mount's stack: (node, author, unix date, subject).

    These are the candidates a first capture must judge (#1925
    review D1): every draft in the shared store that is not an
    ancestor of this working copy's parent. With ``hidden`` the
    query also sees hidden drafts, so a draft the slot created and
    then hid is judged instead of silently passing (#2067).
    """

    argv = ["sl", "-R", mount, "log"]
    if hidden:
        argv.append("--hidden")
    argv += ["-r", "draft() - ::.", "-T",
             "{node}|{author}|{date|hgdate}|{desc|firstline}\n"]
    rc, stdout, stderr = runner(argv)
    if rc != 0:
        raise EdenError(
            f"Sapling accounting failed (sl -R {mount} log -r 'draft() - ::.'): "
            f"{stderr.strip() or stdout.strip()}"
        )
    found: list[tuple[str, str, int, str]] = []
    for line in stdout.splitlines():
        parts = line.split("|", 3)
        if len(parts) != 4 or not _NODE_RE.fullmatch(parts[0]):
            continue
        try:
            when = int(parts[2].split()[0])
        except (ValueError, IndexError):
            when = 0
        found.append((parts[0], parts[1], when, parts[3]))
    return tuple(found)


def _batched_revset_nodes(
    runner: Runner, mount: str, kind: str, nodes: Sequence[str]
) -> tuple[str, ...]:
    """Nodes of ``kind(nodes)`` with revsets chunked (review S7).

    Every hash is wrapped in ``present()`` (fifth review NB2): a
    node this store does not know (another backing repo, a pruned
    ledger entry) then yields nothing instead of aborting the
    whole query with "unknown revision". One argv string per
    chunk of 200 nodes stays far below the per-argument limit.
    """

    found: list[str] = []
    seen: set[str] = set()
    ordered = sorted(set(nodes))
    for start in range(0, len(ordered), 200):
        chunk = ordered[start:start + 200]
        revset = f"{kind}(" + " + ".join(
            f"present({node})" for node in chunk
        ) + ")"
        for node in _run_nodes(runner, mount, revset):
            if node not in seen:
                seen.add(node)
                found.append(node)
    return tuple(found)


def unjudged_candidates(
    runner: Runner, mount: str, *,
    own_nodes: Sequence[str], disowned: Sequence[str],
    sibling_nodes: Sequence[str] = (),
    sibling_slots: Mapping[str, str] | None = None,
) -> tuple[tuple[str, str, int, str, str | None], ...]:
    """Drafts in the store this slot must judge (#2067).

    Attribution, not authorship (third cold review): Sapling takes
    the commit author from SL_USER, HGUSER, -u or --config before
    ui.username, so no author reading can scope a slot's drafts.
    Each result is (node, author, unix date, subject, recorded_by):
    recorded_by names the sibling slot whose ledger records the
    node, else None.

    A sibling's recorded node is still listed (fourth review B1):
    polluted sibling ledgers could otherwise hide this slot's own
    moved-off draft and orphan it when the sibling rebuilds.
    Sibling nodes are never accounted and never fed to
    successors() or predecessors() as known (fifth review NB1:
    predecessors() includes its input, which hid them). Only own
    nodes and the stack close under successors(); disowned nodes
    account only themselves and their predecessors, so a foreign
    rewrite of a disowned draft lists again instead of passing
    silently (review S2). Anything unattributable must be judged;
    it never passes silently.

    Bounded Sapling calls, independent of the candidate count
    (chunked batched revsets). Any Sapling error raises, so
    finish refuses.
    """

    own = set(own_nodes)
    disowned_set = set(disowned)
    siblings = set(sibling_nodes)
    stack = set(draft_stack_nodes(runner, mount))
    accounted = own | stack
    if own:
        accounted.update(_batched_revset_nodes(
            runner, mount, "successors", tuple(own)
        ))
    if stack:
        accounted.update(_batched_revset_nodes(
            runner, mount, "successors", tuple(stack)
        ))
    attributed = own | disowned_set
    if attributed or stack:
        accounted.update(_batched_revset_nodes(
            runner, mount, "predecessors", tuple(attributed | stack)
        ))
    accounted |= disowned_set
    # siblings stay marks only; never accounted (fifth review NB1)
    found: list[tuple[str, str, int, str, str | None]] = []
    for node, node_author, when, subject in draft_candidate_info(
        runner, mount, hidden=True
    ):
        if node in accounted:
            continue
        recorded_by = (
            (sibling_slots or {}).get(node)
            if node in siblings else None
        )
        found.append((node, node_author, when, subject, recorded_by))
    return tuple(found)


_DIFFREV_RE = re.compile(r"Differential Revision:\s*(?:\S*/)?D(\d+)")


def _diffrev(message: str) -> str | None:
    match = _DIFFREV_RE.search(message)
    return match.group(1) if match else None


def classify_drafts(
    runner: Runner, mount: str, checkout_name: str, head: str,
    own_nodes: Sequence[str] | None = None,
    own_author: str | None = None,
) -> dict[str, object]:
    """Classify one Eden checkout's Sapling drafts (#1702, #1925).

    With ``own_nodes`` None the own set is this mount's draft stack
    (`draft() & ::.`): the drafts reachable from its working-copy
    parent, the only drafts a caller without a ledger can prove are
    this checkout's. The store-wide `draft()` reading is never used
    (#2067): on a shared backing store it counts every other
    checkout's drafts and refuses every finish. With ``own_nodes``
    given (the per-checkout ledger), only those nodes
    and their current successors are classified.  A draft is landed
    when its Differential Revision already appears in public
    history, or when the node itself is public (landed without a
    revision), open when it carries a Differential Revision not seen in
    the last 1000 public commits (weaker than current-node publication;
    local bookmarks are not evidence, #2072), unaccounted otherwise. A ledger node whose
    successors are gone is reported as hidden (and stays
    unaccounted) when the store still knows it hidden, and refuses
    as unknown otherwise. With ``own_author`` given, unaccounted
    nodes by another author are also listed as foreign ancestors.
    The caller's --validation text plays no part: only the `sl`
    evidence decides.
    """

    def run(argv: list[str]) -> str:
        rc, stdout, stderr = runner(argv)
        if rc != 0:
            raise EdenError(
                f"Sapling accounting failed ({' '.join(argv)}): "
                f"{stderr.strip() or stdout.strip()}"
            )
        return stdout

    hidden: list[tuple[str, str]] = []
    hidden_own: list[tuple[str, str, str]] = []
    if own_nodes is None:
        nodes = list(draft_stack_nodes(runner, mount))
    else:
        # One call per 200 ledger nodes rather than one per node
        # (#3187). ``revset()`` still evaluates a revset per node,
        # so this saves process startup rather than Sapling's own
        # work, and startup is the part worth saving: it measured
        # a 0.25s median for ``log`` on a warm five-commit scratch
        # repo, before Sapling did anything real. The queries answer by
        # node and the walk below keeps the ledger's order, so a
        # duplicated hidden node still lists twice and the visible
        # set still accumulates ledger node by ledger node.
        visible = _successor_rows(
            runner, mount, own_nodes, hidden=False, required=True
        )
        unanswered = tuple(
            node for node in dict.fromkeys(own_nodes) if not visible.get(node)
        )
        subjects = _hidden_subjects(runner, mount, unanswered, required=True)
        # An unknown node refuses in the ledger's own order, and
        # before the successor reading that would only improve a
        # hidden node's name.
        for ledger_node in own_nodes:
            if not visible.get(ledger_node) and ledger_node not in subjects:
                raise EdenError(
                    f"Sapling ledger node {ledger_node} is not known to the "
                    f"store at {mount}; it may have been pruned. Repair the "
                    "ledger with 'wrkslots capture-drafts <slot> --rebuild' "
                    "(which lists the store's candidates for explicit "
                    "inclusion) before finishing"
                )
        latest_by_node = _latest_hidden_successors(runner, mount, unanswered)
        nodes = []
        for ledger_node in own_nodes:
            successors = visible.get(ledger_node, ())
            if successors:
                for node in successors:
                    if node not in nodes:
                        nodes.append(node)
                continue
            latest = latest_by_node.get(ledger_node)
            hidden_node, hidden_subject = (
                latest if latest is not None
                else (ledger_node, subjects[ledger_node])
            )
            hidden.append((hidden_node, hidden_subject))
            hidden_own.append((ledger_node, hidden_node, hidden_subject))
    # Newest public commits first: `log -l` truncates in rev order
    # (oldest first), so a plain `public()` read misses every recent
    # landing on a large repo (#2067 cold review). The read stays
    # whole on purpose (#3187). It's already one call, and
    # narrowing it wouldn't stop Sapling reading a thousand commit
    # texts, which is where the time goes on a lazy checkout; it
    # would only shrink stdout. Anchoring to trailer lines would
    # change the result, since the pattern isn't anchored and a
    # prose mention counts today exactly like a trailer, while
    # extracting the matches in a template would put the same
    # regex in two engines with their own ideas about ``\s``. One
    # wart rides along, unfixed because the result must not change:
    # ``\s*`` crosses the newline between descriptions, so a
    # commit ending in ``Differential Revision:`` followed by one
    # whose subject starts ``D123`` invents a landed revision.
    public_text = run(
        ["sl", "-R", mount, "log", "-r", "last(public(), 1000)",
         "-T", "{desc}\n"]
    )
    landed_revs = {
        match.group(1) for match in _DIFFREV_RE.finditer(public_text)
    }
    # Descriptions and authors together, one JSON line per commit
    # (#3187): the author used to cost a second call for every
    # unaccounted node, and it travels free here.
    messages: dict[str, tuple[str, str]] = {}
    for chunk in _node_chunks(nodes):
        revset = _present_revset(chunk)
        text = run(
            ["sl", "-R", mount, "log", "-r", revset,
             "-T", "{dict(node, author, desc)|json}\n"]
        )
        rows = _json_rows(text)
        if rows is None:
            raise EdenError(
                f"Sapling accounting failed (sl -R {mount} log -r "
                f"{revset!r}): a description row is not JSON, so "
                "wrkslots can't tell which commit it belongs to"
            )
        for row in rows:
            row_node = row.get("node")
            author, desc = row.get("author"), row.get("desc")
            if (
                isinstance(row_node, str) and row_node in chunk
                and isinstance(author, str) and isinstance(desc, str)
                and row_node not in messages
            ):
                messages[row_node] = (desc, author.strip())
    for node in nodes:
        if node not in messages:
            # ``present()`` answers nothing for a node the store
            # lost between the successor reading and this one. The
            # per-node call errored there, and classifying a draft
            # nobody read as unaccounted with no subject would be
            # the quieter wrong answer.
            raise EdenError(
                f"Sapling description query returned no row for node "
                f"{node} at {mount}; refusing to classify a draft "
                "wrkslots couldn't read"
            )
    # The public phase only for the nodes the trailer didn't land,
    # which keeps today's short-circuit, and through ``public()``
    # rather than ``{phase}`` so Sapling answers the identical
    # question. One extra chunk call buys that.
    public_nodes: set[str] = set()
    if own_nodes is not None:
        pending = tuple(
            node for node in nodes
            if not (
                (rev := _diffrev(messages[node][0])) is not None
                and rev in landed_revs
            )
        )
        for chunk in _node_chunks(pending):
            public_nodes.update(_run_nodes(
                runner, mount,
                "public() & (" + _present_revset(chunk) + ")",
            ))
    landed: list[tuple[str, str]] = []
    opened: list[tuple[str, str]] = []
    unaccounted: list[tuple[str, str]] = list(hidden)
    foreign: list[tuple[str, str]] = []
    for node in nodes:
        message, author = messages[node]
        subject = message.splitlines()[0] if message.splitlines() else ""
        rev = _diffrev(message)
        if rev is not None and rev in landed_revs:
            landed.append((node, subject))
        elif own_nodes is not None and node in public_nodes:
            landed.append((node, subject))
        elif rev is not None:
            opened.append((node, subject))
        else:
            unaccounted.append((node, subject))
            if own_author is not None and author and author != own_author:
                foreign.append((node, subject))
    return {
        "checkout": checkout_name,
        "head": head,
        "landed": landed,
        "open": opened,
        "unaccounted": unaccounted,
        "hidden": hidden,
        "hidden_own": hidden_own,
        "foreign": foreign,
    }
