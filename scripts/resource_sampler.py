#!/usr/bin/env python3
"""Read-only resource sampler: measured peaks before any profile sizes (#2998).

Slice 0 of ``ai_docs/plans/2026-12-12-deterministic-resource-provisioning.md``
needs numbers, not a scheduler: what lanes actually use on disk and in
memory, per lane kind, with denominators, so owner-set profile and pool
sizes can be derived from observed usage plus a stated margin. This tool
only measures. It never sudoes, never creates, caps, moves, or deletes
anything it measures, and its sole write is the JSONL output the caller
names (or stdout).

Sources, all named by the caller -- no host path is hard-coded, only the
kernel interfaces ``/proc/meminfo``, ``/proc/self/mountinfo``, and
``/sys/fs/btrfs``, each overridable for tests:

* ``--btrfs-mount LABEL=PATH`` (repeatable): an exact btrfs mount point.
  The mount's device from mountinfo selects its filesystem under the btrfs
  sysfs root, where qgroups are world-readable: ``referenced``,
  ``exclusive``, ``max_referenced``/``max_exclusive`` (0 in sysfs, meaning
  no limit, is reported as null), and ``limit_flags`` per qgroup, plus
  quota ``enabled``/``inconsistent`` and ``statvfs``. A qgroup is named
  with its subvolume when mountinfo shows that subvolume mounted on the
  same device; an unmounted qgroup keeps ``subvolume: null`` rather than
  a guessed name.
* ``--cgroup-root LABEL=PATH`` (repeatable): the root itself plus every
  ``*.slice``/``*.scope`` below it, from a bounded walk:
  ``memory.current``, ``memory.peak``, ``memory.max`` (``max`` is null),
  ``memory.events`` oom counters, and ``cpu.stat`` usage/user/system.
* ``--cache-root LABEL=PATH`` (repeatable): bounded, symlink-free walk
  reporting allocated (``st_blocks``) and apparent bytes, hardlinked
  files counted once, with entry/error counts and a truncation flag.
* Host ``MemTotal``/``MemAvailable`` from meminfo, in every sample.

``--lane-kind KIND=REGEX`` (repeatable, first match wins) classifies a
qgroup's subvolume, a cgroup's relative path, and a cache label, so the
record is per lane kind without this tool knowing any host's naming;
anything unmatched is ``unclassified``, never dropped.

The sampler's limits are part of every record, because a sampled maximum
read without them is a false peak:

* Qgroup ``referenced`` is a current counter with no kernel peak. At the
  default 60-second cadence a sampled disk maximum is a lower bound that
  misses peaks shorter than the cadence; profiles are sized from it plus
  a stated margin and every observed quota refusal, never from the
  sample alone.
* Cgroup ``memory.peak`` is a real kernel peak, but only while the scope
  exists. The plan reads it at scope stop, before teardown, with this
  sampler as backup. In interval mode a scope present in one sample and
  gone in the next is recorded by name under ``disappeared_cgroups`` with
  its last seen peak and ``final_peak: "missing"`` -- never a zero, and
  never silently absent. A one-shot run has no previous sample and says
  so (``disappearance_tracking: "no_previous_sample"``).
* Cache allocated bytes double-count shared (reflinked) extents and a
  truncated walk is a lower bound; both are stated in the record.

A missing or unreadable source never crashes a sample: it is named in
``missing`` with its reason, counted in ``denominators`` (configured,
found, and missing per source kind, plus qgroups and cgroups found), and
the rest of the sample still lands. A corrupt file doesn't choose how
long its record is, either: one hole per wanted key however often the
file repeats itself, kernel integers judged as the unsigned 64-bit
values they are, and an implausibly long mountinfo device or subvolume
a named hole rather than a quietly shortened name. A name that isn't
UTF-8 is shown byte-escaped, escape-shaped literal text included, so
two names never publish as one and the record stays JSON a strict
caller can read while matching keeps the raw spelling. A malformed
command line (bad ``LABEL=PATH``, duplicate label, bad regex, a bound
that isn't positive, an interval that isn't a positive finite
cadence, no source at all)
refuses, with exit 2, before any sampling. So do a path somebody named
empty -- ``--output=`` isn't stdout, and ``--meminfo=`` isn't the
current directory wearing a missing source's clothes -- a home that
doesn't exist behind any path, and output that can't be written,
whatever the sample would have said.

The samples were already versioned JSONL, so ``--json`` doesn't move
them: no field joins the record and a caller that never passes the flag
reads exactly what it read before. What the flag adds is the unhappy
path. A refusal answers one ``resource-sampler-error/v1`` document on
stdout carrying the same words stderr got, usage errors included, and
an output file that fills mid-stream ends the run with that document
rather than a traceback a timer can't tell from a crash. Only the exact
``--json`` before ``--`` earns a document for a line the parser itself
refuses, so ``--output=--json`` stays a path; a line the parser parsed
keeps the flag it parsed, abbreviation included, even when a later check
is the one that refuses. A refused word doesn't size the refusal either,
an output path included, since the bound sits before the document and
stderr split.

Usage -- one sample to stdout, or a timer's worth appended to JSONL::

    python3 scripts/resource_sampler.py \\
        --btrfs-mount lanes=/path/to/image-mount \\
        --cgroup-root user=/sys/fs/cgroup/user.slice/user-1000.slice \\
        --cache-root build-cache=/path/to/cache \\
        --lane-kind lane='^/lane-' --lane-kind coordinator=coordinator

    python3 scripts/resource_sampler.py <same sources> \\
        --output ~/.local/state/resource-sampler/samples.jsonl \\
        --interval-seconds 60 --samples 0     # 0: until stopped

``--samples`` defaults to 1 (one-shot, for a user timer to invoke);
``--interval-seconds`` defaults to 60 and is recorded as the cadence even
one-shot, so the lower-bound warning always names its number. Each line an output file takes is fsynced before the next interval;
stdout is written through its descriptor, so a pipe sees each sample
as it lands. Exit 0 means every sample asked for was written (or the
run was interrupted), and exit 2 is the only refusal.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import stat
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import NoReturn, TextIO, Union

JsonValue = Union[
    None, bool, int, float, str, list["JsonValue"], dict[str, "JsonValue"]
]
JsonObject = dict[str, JsonValue]

SCHEMA = 1
DEFAULT_INTERVAL_SECONDS = 60.0
DEFAULT_MAX_CGROUP_DIRS = 5000
DEFAULT_MAX_CACHE_ENTRIES = 100_000
DEFAULT_MAX_DEPTH = 64
MAX_ERROR_EXAMPLES = 20
MAX_KERNEL_INT = (1 << 64) - 1
# A mountinfo path past this isn't a path a caller could name; carrying
# it would let one corrupt row size the record, and shortening it could
# classify a subvolume under the wrong lane kind.
MAX_MOUNTINFO_FIELD = 4096
MAX_REFUSAL = 500
UNCLASSIFIED = "unclassified"


def _brief(text: str) -> str:
    """A corrupt file's words, short enough that it can't size a record."""
    return text if len(text) <= 80 else text[:77] + "..."


# The spellings _shown itself produces: a lone surrogate's escape, and
# the escaped backslash it puts in front of escape-shaped literal text.
_ESCAPE_SHAPED = re.compile(r"\\u(?:005c|d[89a-f][0-9a-f]{2})")


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Only names from the operating system and arguments reach here, and
    one that isn't UTF-8 arrives surrogateescaped, which no strict JSON
    caller can read back. Literal text that already spells one of this
    helper's escapes gets its backslash escaped in turn, so a raw byte
    and the six characters naming it never publish as one label or one
    path -- a caller keying by either would lose a record. An ordinary
    backslash isn't touched, because doubling each one would move valid
    subvolume names, and matching keeps the raw spelling throughout.
    Showing isn't idempotent, so a string is shown once, at the edge
    that publishes it.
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


def _kernel_int(text: str) -> int | None:
    """An unsigned 64-bit kernel integer, or None for anything else.

    The kernel writes plain decimal, so a sign, an underscore or another
    script's digits are corruption rather than a counter, and so are a
    negative and the 4,000 digits Python parses happily under its
    conversion limit. Leading zeros come off first, which keeps that
    limit out of it too: a long spelling of a small counter still runs.
    """
    if not text.isascii() or not text.isdigit():
        return None
    digits = text.lstrip("0") or "0"
    if len(digits) > 20:
        return None
    value = int(digits)
    return value if value <= MAX_KERNEL_INT else None


def _quoted(text: str) -> str:
    """``text`` in quotes for a reason, its raw bytes still raw.

    ``repr`` already escapes a lone surrogate, so showing its result
    would escape that spelling in turn and a raw byte would read as the
    literal text naming it. Controls and backslashes are escaped here,
    the way a quoted word wants, and the showing at the publishing edge
    remains the only one.
    """
    quoted: list[str] = []
    for char in text:
        if char in "\\\\'":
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


def _shown_value(value: JsonValue) -> JsonValue:
    """A record with every string shown, wherever the walk put it."""
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, list):
        return [_shown_value(item) for item in value]
    if isinstance(value, dict):
        return {_shown(key): _shown_value(item) for key, item in value.items()}
    return value


class _Refusal(Exception):
    """A refusal after the parser finished: one message, exit 2."""


@dataclass(frozen=True)
class Source:
    label: str
    path: Path


@dataclass(frozen=True)
class Config:
    btrfs_mounts: tuple[Source, ...] = ()
    cgroup_roots: tuple[Source, ...] = ()
    cache_roots: tuple[Source, ...] = ()
    lane_kinds: tuple[tuple[str, re.Pattern[str]], ...] = ()
    interval_seconds: float = DEFAULT_INTERVAL_SECONDS
    max_cgroup_dirs: int = DEFAULT_MAX_CGROUP_DIRS
    max_cache_entries: int = DEFAULT_MAX_CACHE_ENTRIES
    max_depth: int = DEFAULT_MAX_DEPTH
    meminfo: Path = Path("/proc/meminfo")
    mountinfo: Path = Path("/proc/self/mountinfo")
    sysfs_btrfs: Path = Path("/sys/fs/btrfs")

    def lane_kind(self, name: str | None) -> str:
        if name is not None:
            for kind, pattern in self.lane_kinds:
                if pattern.search(name):
                    return kind
        return UNCLASSIFIED


def _missing(missing: list[JsonValue], source: str, label: str, path: Path | str,
             reason: str) -> None:
    missing.append({"source": source, "label": label, "path": str(path),
                    "reason": reason})


def _read_text(path: Path, missing: list[JsonValue], source: str,
               label: str) -> str | None:
    try:
        return path.read_text(encoding="utf-8", errors="surrogateescape")
    except OSError as exc:
        _missing(missing, source, label, path, exc.strerror or type(exc).__name__)
        return None


def _read_int(path: Path, missing: list[JsonValue], source: str,
              label: str) -> int | None:
    text = _read_text(path, missing, source, label)
    if text is None:
        return None
    value = _kernel_int(text.strip())
    if value is None:
        _missing(missing, source, label, path,
                 f"not an unsigned 64-bit integer: {_quoted(_brief(text.strip()))}")
    return value


def _statvfs(path: Path, missing: list[JsonValue], source: str,
             label: str) -> JsonValue:
    try:
        info = os.statvfs(path)
    except OSError as exc:
        _missing(missing, source, label, path,
                 f"statvfs: {exc.strerror or type(exc).__name__}")
        return None
    return {
        "total_bytes": info.f_blocks * info.f_frsize,
        "free_bytes": info.f_bfree * info.f_frsize,
        "available_bytes": info.f_bavail * info.f_frsize,
        "files_total": info.f_files,
        "files_free": info.f_ffree,
    }


def _host_memory(config: Config, missing: list[JsonValue]) -> JsonObject:
    wanted = {"MemTotal": "mem_total_bytes", "MemAvailable": "mem_available_bytes"}
    host: JsonObject = {name: None for name in wanted.values()}
    text = _read_text(config.meminfo, missing, "meminfo", "host")
    if text is None:
        return host
    # One hole per wanted key however often the file repeats a bad line,
    # and a key seen valid and corrupt keeps its value beside the hole.
    # What was seen is tracked here rather than searched for in the
    # reasons, where a bad MemTotal mentioning MemAvailable used to
    # suppress that key's absence.
    seen: set[str] = set()
    named: set[str] = set()
    for line in text.splitlines():
        key, _, rest = line.partition(":")
        if key not in wanted:
            continue
        seen.add(key)
        fields = rest.split()
        # meminfo is in kB (1024 bytes) whatever the label's case, and
        # the range judges the bytes the record carries.
        kilobytes = _kernel_int(fields[0]) if fields else None
        if kilobytes is None or kilobytes > MAX_KERNEL_INT // 1024:
            if key not in named:
                named.add(key)
                _missing(missing, "meminfo", "host", config.meminfo,
                         f"unparsable {key}: {_quoted(_brief(line.strip()))}")
        else:
            host[wanted[key]] = kilobytes * 1024
    for key in wanted:
        if key not in seen:
            _missing(missing, "meminfo", "host", config.meminfo, f"no {key} line")
    return host


@dataclass(frozen=True)
class Mount:
    device_id: str  # major:minor, shared by every mount of one filesystem
    root: str
    mount_point: str
    fs_type: str
    source: str
    super_options: dict[str, str]


def _unescape_mountinfo(field_text: str) -> str:
    """A mountinfo field as the kernel meant it: its octal escapes are
    bytes, not characters. Decoding each one as a Latin-1 character
    meant a mount point with a raw byte could never equal the path the
    caller named, and a UTF-8 name came back mangled. An escape past a
    byte, which no kernel writes, stays the literal text it was."""
    def byte(match: re.Match[bytes]) -> bytes:
        value = int(match.group(1), 8)
        return bytes([value]) if value <= 255 else match.group(0)
    return os.fsdecode(re.sub(rb"\\([0-7]{3})", byte, os.fsencode(field_text)))


def parse_mountinfo(text: str) -> list[Mount]:
    mounts: list[Mount] = []
    for line in text.splitlines():
        left, separator, right = line.partition(" - ")
        head, tail = left.split(), right.split()
        if not separator or len(head) < 5 or len(tail) < 3:
            continue
        options: dict[str, str] = {}
        for option in tail[2].split(","):
            key, _, value = option.partition("=")
            options[key] = _unescape_mountinfo(value)
        mounts.append(Mount(
            device_id=head[2], root=_unescape_mountinfo(head[3]),
            mount_point=_unescape_mountinfo(head[4]), fs_type=tail[0],
            source=_unescape_mountinfo(tail[1]), super_options=options))
    return mounts


def _sysfs_filesystems(config: Config, device_name: str) -> list[Path]:
    """Btrfs sysfs dirs whose ``devices/`` names this block device."""
    try:
        entries = sorted(config.sysfs_btrfs.iterdir())
    except OSError:
        return []
    found = []
    for entry in entries:
        if entry.name == "features":
            continue
        try:
            devices = {child.name for child in (entry / "devices").iterdir()}
        except OSError:
            continue
        if device_name in devices:
            found.append(entry)
    return found


def _sample_btrfs(config: Config, source: Source, mounts: list[Mount] | None,
                  missing: list[JsonValue]) -> JsonObject | None:
    if mounts is None:
        _missing(missing, "btrfs-mount", source.label, source.path,
                 "mountinfo unreadable")
        return None
    names = {str(source.path), os.path.realpath(source.path)}
    rows = [m for m in mounts if m.mount_point in names and m.fs_type == "btrfs"]
    if not rows:
        _missing(missing, "btrfs-mount", source.label, source.path,
                 "not an exact btrfs mount point in mountinfo")
        return None
    mount = rows[-1]  # a stacked mount's topmost row is the visible one
    device_name = Path(mount.source).name
    filesystems = _sysfs_filesystems(config, device_name)
    if len(filesystems) != 1:
        _missing(missing, "btrfs-mount", source.label, source.path,
                 f"{len(filesystems)} btrfs sysfs filesystems name device "
                 f"{_quoted(_brief(device_name))}, expected exactly one")
        return None
    sysfs = filesystems[0]
    # Subvolume names mountinfo already proves, by subvolume id. A subvolume
    # mounted at several points still has one subvol= name; disagreement
    # (binds of subdirectories carry the same subvol=, so this is rare)
    # leaves the qgroup unnamed rather than picking a winner, and an
    # implausibly long name disagrees like any other: shortening it could
    # classify the qgroup under the wrong lane kind, so it isn't carried
    # at all, only remembered so the qgroup it leaves unnamed can name
    # the hole once however many rows repeat it.
    names_by_id: dict[int, set[str]] = {}
    long_name_ids: set[int] = set()
    for row in mounts:
        if row.device_id != mount.device_id or row.fs_type != "btrfs":
            continue
        subvol_id = _kernel_int(row.super_options.get("subvolid", ""))
        name = row.super_options.get("subvol")
        if subvol_id is None or not name:
            continue
        if len(name) > MAX_MOUNTINFO_FIELD:
            long_name_ids.add(subvol_id)
        else:
            names_by_id.setdefault(subvol_id, set()).add(name)
    # The device is identity too, so a corrupt row doesn't get a shortened
    # one either. Its name already selected the sysfs filesystem above, and
    # the qgroup bytes beside the hole still land.
    device: str | None = mount.source
    if len(mount.source) > MAX_MOUNTINFO_FIELD:
        device = None
        _missing(missing, "btrfs-mount", source.label, source.path,
                 "mountinfo device is implausibly long "
                 f"(over {MAX_MOUNTINFO_FIELD} characters)")
    record: JsonObject = {
        "label": source.label, "mount": str(source.path), "fsid": sysfs.name,
        "device": device, "quota_enabled": None, "quota_inconsistent": None,
        "qgroups": [], "statvfs": _statvfs(source.path, missing, "btrfs-mount",
                                           source.label),
    }
    qgroups_dir = sysfs / "qgroups"
    try:
        entries = sorted(qgroups_dir.iterdir())
    except OSError as exc:
        _missing(missing, "btrfs-qgroups", source.label, qgroups_dir,
                 exc.strerror or type(exc).__name__)
        return record
    for key, field_name in (("enabled", "quota_enabled"),
                            ("inconsistent", "quota_inconsistent")):
        value = _read_int(qgroups_dir / key, missing, "btrfs-qgroups", source.label)
        record[field_name] = None if value is None else bool(value)
    qgroups: list[JsonValue] = []
    for entry in entries:
        match = re.fullmatch(r"(\d+)_(\d+)", entry.name)
        if match is None or not entry.is_dir():
            continue
        level = _kernel_int(match.group(1))
        subvol_id = _kernel_int(match.group(2))
        if level is None or subvol_id is None:
            _missing(missing, "btrfs-qgroup", source.label, entry,
                     "not a kernel qgroup id")
            continue
        candidates = names_by_id.get(subvol_id, set()) if level == 0 else set()
        subvolume = next(iter(candidates)) if len(candidates) == 1 else None
        if level == 0 and subvol_id in long_name_ids:
            subvolume = None
            _missing(missing, "btrfs-qgroup", source.label, entry,
                     "mountinfo subvolume name is implausibly long "
                     f"(over {MAX_MOUNTINFO_FIELD} characters); "
                     "qgroup left unnamed")
        qgroup: JsonObject = {
            "id": f"{level}/{subvol_id}", "level": level,
            "subvolume_id": subvol_id, "subvolume": subvolume,
            "lane_kind": config.lane_kind(subvolume),
        }
        for key in ("referenced", "exclusive", "limit_flags"):
            name = key if key == "limit_flags" else f"{key}_bytes"
            qgroup[name] = _read_int(entry / key, missing, "btrfs-qgroup",
                                     source.label)
        for key in ("max_referenced", "max_exclusive"):
            value = _read_int(entry / key, missing, "btrfs-qgroup", source.label)
            qgroup[f"{key}_bytes"] = None if value in (None, 0) else value
        qgroups.append(qgroup)
    record["qgroups"] = qgroups
    return record


def _keyed_ints(path: Path, keys: tuple[str, ...], missing: list[JsonValue],
                source: str, label: str) -> dict[str, int | None]:
    """Selected ``key value`` lines of a cgroup stat file; absent keys null.

    One hole per wanted key, however often the file repeats itself: the
    denominator already says the source has a hole, and the next several
    thousand copies don't add information, they only size the record. A
    key seen valid and corrupt keeps its value beside the hole, in
    either order, and a present line with the wrong shape counts as
    corrupt rather than as an absent key.
    """
    values: dict[str, int | None] = {key: None for key in keys}
    text = _read_text(path, missing, source, label)
    if text is None:
        return values
    named: set[str] = set()
    for line in text.splitlines():
        fields = line.split()
        if not fields or fields[0] not in values:
            continue
        key = fields[0]
        value = _kernel_int(fields[1]) if len(fields) == 2 else None
        if value is not None:
            values[key] = value
        elif key not in named:
            named.add(key)
            shape = ("not an unsigned 64-bit integer" if len(fields) == 2
                     else f"malformed {key} line")
            _missing(missing, source, label, path,
                     f"{shape}: {_quoted(_brief(line.strip()))}")
    return values


def _sample_cgroup(config: Config, root: Source, path: Path,
                   missing: list[JsonValue]) -> JsonObject:
    relative = "." if path == root.path else str(path.relative_to(root.path))
    label = f"{root.label}:{relative}"
    record: JsonObject = {
        "root": root.label, "path": relative,
        "lane_kind": config.lane_kind(relative),
        "memory_current_bytes": _read_int(path / "memory.current", missing,
                                          "cgroup", label),
        # A scope that vanishes between the walk and this read, or a kernel
        # without the file, is a named missing peak -- never a zero.
        "memory_peak_bytes": _read_int(path / "memory.peak", missing,
                                       "cgroup", label),
        "memory_max_bytes": None,
    }
    memory_max = _read_text(path / "memory.max", missing, "cgroup", label)
    if memory_max is not None and memory_max.strip() != "max":
        value = _kernel_int(memory_max.strip())
        if value is None:
            _missing(missing, "cgroup", label, path / "memory.max",
                     "not 'max' or an unsigned 64-bit integer: "
                     f"{_quoted(_brief(memory_max.strip()))}")
        else:
            record["memory_max_bytes"] = value
    cpu = _keyed_ints(path / "cpu.stat",
                      ("usage_usec", "user_usec", "system_usec", "throttled_usec"),
                      missing, "cgroup", label)
    record.update({f"cpu_{key}": value for key, value in cpu.items()})
    events = _keyed_ints(path / "memory.events", ("oom", "oom_kill", "max"),
                         missing, "cgroup", label)
    record.update({f"memory_events_{key}": value for key, value in events.items()})
    return record


def _sample_cgroup_root(config: Config, root: Source,
                        missing: list[JsonValue]) -> tuple[JsonObject, list[JsonObject]]:
    """(root summary, cgroup records); the root plus slices/scopes below it."""
    summary: JsonObject = {"label": root.label, "path": str(root.path),
                           "found": False, "dirs_visited": 0, "truncated": False}
    if not root.path.is_dir():
        _missing(missing, "cgroup-root", root.label, root.path,
                 "not a directory")
        return summary, []
    summary["found"] = True
    records: list[JsonObject] = []
    visited = 0
    stack: list[tuple[Path, int]] = [(root.path, 0)]
    while stack:
        path, depth = stack.pop()
        if visited >= config.max_cgroup_dirs:
            summary["truncated"] = True
            _missing(missing, "cgroup-root", root.label, root.path,
                     f"walk truncated at {config.max_cgroup_dirs} dirs; "
                     "cgroups below the bound were not sampled")
            break
        visited += 1
        if path == root.path or path.name.endswith((".slice", ".scope")):
            records.append(_sample_cgroup(config, root, path, missing))
        if depth >= config.max_depth:
            continue
        try:
            children = sorted((c for c in path.iterdir()
                               if c.is_dir() and not c.is_symlink()),
                              key=lambda c: c.name, reverse=True)
        except OSError as exc:
            # A scope torn down mid-walk is ordinary, and still named.
            _missing(missing, "cgroup-root", root.label, path,
                     exc.strerror or type(exc).__name__)
            continue
        stack.extend((child, depth + 1) for child in children)
    summary["dirs_visited"] = visited
    records.sort(key=lambda r: str(r["path"]))
    return summary, records


def _sample_cache(config: Config, source: Source,
                  missing: list[JsonValue]) -> JsonObject | None:
    if not source.path.is_dir():
        _missing(missing, "cache-root", source.label, source.path,
                 "not a directory")
        return None
    allocated = apparent = files = dirs = errors = entries = 0
    truncated = False
    examples: list[JsonValue] = []
    seen_hardlinks: set[tuple[int, int]] = set()

    def note_error(path: Path, exc: OSError) -> None:
        nonlocal errors
        errors += 1
        if len(examples) < MAX_ERROR_EXAMPLES:
            examples.append(f"{path}: {exc.strerror or type(exc).__name__}")

    stack: list[tuple[Path, int]] = [(source.path, 0)]
    while stack and not truncated:
        path, depth = stack.pop()
        try:
            info = path.lstat()
        except OSError as exc:
            note_error(path, exc)
            continue
        dirs += 1
        allocated += info.st_blocks * 512
        try:
            with os.scandir(path) as scan:
                children = sorted(scan, key=lambda c: c.name)
        except OSError as exc:
            note_error(path, exc)
            continue
        if depth >= config.max_depth and children:
            truncated = True
            break
        subdirs: list[Path] = []
        for child in children:
            if entries >= config.max_cache_entries:
                truncated = True
                break
            entries += 1
            try:
                child_info = child.stat(follow_symlinks=False)
            except OSError as exc:
                note_error(Path(child.path), exc)
                continue
            if stat.S_ISDIR(child_info.st_mode):
                subdirs.append(Path(child.path))
            elif stat.S_ISREG(child_info.st_mode):
                if child_info.st_nlink > 1:
                    identity = (child_info.st_dev, child_info.st_ino)
                    if identity in seen_hardlinks:
                        continue
                    seen_hardlinks.add(identity)
                files += 1
                allocated += child_info.st_blocks * 512
                apparent += child_info.st_size
            # Symlinks and special files are counted as entries, never
            # followed and never charged for their target's bytes.
        stack.extend((child, depth + 1) for child in reversed(subdirs))
    if truncated:
        _missing(missing, "cache-root", source.label, source.path,
                 f"walk truncated (bound {config.max_cache_entries} entries, "
                 f"depth {config.max_depth}); bytes are a lower bound")
    return {
        "label": source.label, "path": str(source.path),
        "lane_kind": config.lane_kind(source.label),
        "allocated_bytes": allocated, "apparent_bytes": apparent,
        "files": files, "dirs": dirs, "entries": entries, "errors": errors,
        "error_examples": examples, "truncated": truncated,
        "statvfs": _statvfs(source.path, missing, "cache-root", source.label),
    }


@dataclass
class Sampler:
    """Samples in sequence, so disappeared scopes can be named.

    The only state is the previous sample's cgroup identities and peaks;
    nothing is read back from disk, so a restarted sampler says
    ``no_previous_sample`` instead of pretending continuity.
    """

    config: Config
    sequence: int = 0
    _previous: dict[tuple[str, str], JsonObject] | None = field(default=None)

    def sample(self, now: float | None = None) -> JsonObject:
        config = self.config
        missing: list[JsonValue] = []
        stamp = time.time() if now is None else now
        host = _host_memory(config, missing)
        mountinfo_text = (_read_text(config.mountinfo, missing, "mountinfo", "host")
                          if config.btrfs_mounts else None)
        mounts = None if mountinfo_text is None else parse_mountinfo(mountinfo_text)
        btrfs = [r for r in (_sample_btrfs(config, s, mounts, missing)
                             for s in config.btrfs_mounts) if r is not None]
        cgroup_roots: list[JsonObject] = []
        cgroups: list[JsonObject] = []
        for root in config.cgroup_roots:
            summary, records = _sample_cgroup_root(config, root, missing)
            cgroup_roots.append(summary)
            cgroups.extend(records)
        caches = [r for r in (_sample_cache(config, s, missing)
                              for s in config.cache_roots) if r is not None]
        current = {(str(r["root"]), str(r["path"])): r for r in cgroups}
        disappeared: list[JsonValue] = []
        if self._previous is not None:
            for key in sorted(self._previous.keys() - current.keys()):
                last = self._previous[key]
                disappeared.append({
                    "root": key[0], "path": key[1],
                    "lane_kind": last["lane_kind"],
                    "last_memory_peak_bytes": last["memory_peak_bytes"],
                    "last_memory_current_bytes": last["memory_current_bytes"],
                    # The final peak died with the scope; the last seen peak
                    # is a lower bound, and the missing final is named.
                    "final_peak": "missing",
                })
        tracking = "no_previous_sample" if self._previous is None else "tracked"
        self._previous = current
        self.sequence += 1
        qgroups_found = sum(len(r["qgroups"]) for r in btrfs
                            if isinstance(r["qgroups"], list))
        return {
            "schema": SCHEMA, "kind": "resource-sample",
            "sampled_at": datetime.fromtimestamp(stamp, timezone.utc)
                          .isoformat().replace("+00:00", "Z"),
            "sampled_at_unix": stamp, "sequence": self.sequence,
            "cadence_seconds": config.interval_seconds,
            "limits": {
                "qgroup_referenced": "current counter, no kernel peak; a sampled "
                    "maximum is a lower bound that misses peaks shorter than "
                    "cadence_seconds",
                "cgroup_memory_peak": "kernel peak, readable only while the scope "
                    "exists; read at scope stop, this sampler is the backup",
                "disappearance_tracking": tracking,
                "cache_allocated_bytes": "st_blocks; shared extents are counted "
                    "per file and a truncated walk is a lower bound",
                "max_cgroup_dirs": config.max_cgroup_dirs,
                "max_cache_entries": config.max_cache_entries,
                "max_depth": config.max_depth,
            },
            "denominators": {
                "btrfs_mounts_configured": len(config.btrfs_mounts),
                "btrfs_mounts_found": len(btrfs),
                "btrfs_mounts_missing": len(config.btrfs_mounts) - len(btrfs),
                "qgroups_found": qgroups_found,
                "cgroup_roots_configured": len(config.cgroup_roots),
                "cgroup_roots_found": sum(1 for r in cgroup_roots if r["found"]),
                "cgroup_roots_missing": sum(1 for r in cgroup_roots if not r["found"]),
                "cgroups_found": len(cgroups),
                "cgroups_disappeared": len(disappeared),
                "cache_roots_configured": len(config.cache_roots),
                "cache_roots_found": len(caches),
                "cache_roots_missing": len(config.cache_roots) - len(caches),
                "missing_named": len(missing),
            },
            "missing": missing,
            "host": host,
            "btrfs": [r for r in btrfs],
            "cgroup_roots": [r for r in cgroup_roots],
            "cgroups": [r for r in cgroups],
            "disappeared_cgroups": disappeared,
            "caches": [r for r in caches],
        }



def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace is the handler Python gives stderr, so a
    word that isn't UTF-8 keeps the literal \\udcXX spelling _shown puts
    in the document, where surrogateescape would put the raw byte back.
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
    """An ``OSError`` without its filename.

    The message naming the path already carries it raw, while the
    exception's own spelling is a ``repr``, so including both showed
    one raw-byte path two ways in a single refusal.
    """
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
    _stderr(f"resource-sampler: cannot write {what} to stdout: "
            f"{_os_error(failure)}\n")
    return False


def _refusal_text(message: str) -> str:
    """A refusal as both streams carry it: shown once, then bounded.

    A caller can name a very long word, and an output refusal carries
    its path once in the message and again inside the ``OSError``, so
    the cut belongs before the document and stderr split rather than in
    one caller's hands. It also belongs after the showing, since a raw
    byte expands to six characters and showing isn't idempotent.
    """
    shown = _shown(message)
    return shown if len(shown) <= MAX_REFUSAL else shown[:MAX_REFUSAL - 3] + "..."


def _error(shown: str) -> bool:
    document = {"schema": "resource-sampler-error/v1",
                "message": shown, "exit_code": 2}
    return _stdout(json.dumps(document, sort_keys=True, allow_nan=False) + "\n",
                   "the error document")


def _fail(message: str, as_json: bool) -> int:
    text = _refusal_text(message)
    if as_json:
        _error(text)
    _stderr(f"resource-sampler: {text}\n")
    return 2


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``. Argparse
    never swallows a bare ``--json`` as another flag's value, so the flag
    behind a bad word still counts, while ``--output=--json`` is an
    inline path and ``--json=1`` stays a usage error.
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
    namespace: argparse.Namespace | None = None
    parsed = False

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        # Argparse echoes the word it refused, and a caller can name a
        # very long one; the refusal keeps one length either way.
        message = _refusal_text(message)
        # Argparse sets the namespace as it walks the line, and it only
        # refuses unknown words at the end while a bad value goes where
        # it stands, so the namespace mid-parse would let an abbreviation
        # earn a document depending on where the bad word sat. Only a
        # finished parse keeps the flag it parsed, abbreviation included,
        # which is what a later check refuses; the exact scan covers a
        # line the parser itself refused.
        as_json = (bool(getattr(self.namespace, "json", False)) if self.parsed
                   else _json_in_argv(self.words))
        if as_json:
            _error(message)
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def _int_arg(value: str) -> int:
    try:
        return int(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"invalid int value: {_quoted(value)}") from None


def _float_arg(value: str) -> float:
    try:
        return float(value)
    except ValueError:
        raise argparse.ArgumentTypeError(
            f"invalid float value: {_quoted(value)}") from None


def _expanded(flag: str, value: str) -> Path:
    try:
        return Path(value).expanduser()
    except RuntimeError as exc:
        raise _Refusal(f"{flag} path {_brief(value)} cannot be expanded: {exc}") from exc


def _wait_until(deadline: float) -> None:
    """Sleep to ``deadline`` in pieces Python will sleep.

    A finite cadence isn't necessarily a sleepable one: 1e308 seconds
    raises OverflowError in one go, after the first sample has already
    landed, which is a refusal arriving as a crash.
    """
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(remaining, 3600.0))


def _sources(parser: argparse.ArgumentParser, flag: str,
             values: list[str]) -> tuple[Source, ...]:
    sources, seen = [], set()
    for value in values:
        label, separator, path = value.partition("=")
        if not separator or not label or not path:
            parser.error(f"{flag} takes LABEL=PATH, got {_quoted(_brief(value))}")
        if label in seen:
            parser.error(f"{flag} label {_quoted(_brief(label))} given twice")
        seen.add(label)
        sources.append(Source(label, _expanded(flag, path)))
    return tuple(sources)


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="resource_sampler.py",
        description="Read-only btrfs qgroup, cgroup, cache, and host-memory "
                    "sampler (#2998 slice 0). It only measures: every source "
                    "is named by the caller, a missing one is named in the "
                    "record rather than crashing the sample, and the limits "
                    "that make a sampled maximum a lower bound travel with "
                    "every record.",
        epilog="Samples are versioned JSONL, one line each, and --json "
               "doesn't move them; it answers a refusal with one "
               "resource-sampler-error/v1 document on stdout carrying the "
               "same words stderr got. A path somebody named must not be "
               "empty, --interval-seconds must be a positive finite "
               "cadence, and output that can't be written refuses rather "
               "than tracing back. Exit 0 means every sample asked for "
               "was written, or the run was interrupted; a malformed "
               "command line and an unwritable output are exit 2, and "
               "there's no third code.\n\n"
               "Examples:\n"
               "  resource_sampler.py --cgroup-root user=/sys/fs/cgroup "
               "--cache-root build=/path/to/cache\n"
               "  resource_sampler.py <same sources> --output "
               "~/.local/state/resource-sampler/samples.jsonl "
               "--interval-seconds 60 --samples 0\n",
        formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.words = words
    namespace = argparse.Namespace()
    parser.namespace = namespace
    parser.add_argument("--btrfs-mount", action="append", default=[],
                        metavar="LABEL=PATH",
                        help="exact btrfs mount point; qgroups read unprivileged "
                             "from sysfs (repeatable)")
    parser.add_argument("--cgroup-root", action="append", default=[],
                        metavar="LABEL=PATH",
                        help="cgroup v2 root; it and every .slice/.scope below "
                             "it are sampled (repeatable)")
    parser.add_argument("--cache-root", action="append", default=[],
                        metavar="LABEL=PATH",
                        help="cache directory, bounded symlink-free walk "
                             "(repeatable)")
    parser.add_argument("--lane-kind", action="append", default=[],
                        metavar="KIND=REGEX",
                        help="classify subvolume/cgroup-path/cache-label, first "
                             "match wins; unmatched is 'unclassified' (repeatable)")
    parser.add_argument("--output", metavar="PATH", default=None,
                        help="append JSONL here (parent created, each line "
                             "fsynced); default stdout. It must not be empty")
    parser.add_argument("--interval-seconds", type=_float_arg,
                        default=DEFAULT_INTERVAL_SECONDS,
                        help=f"cadence between samples, recorded in each; a "
                             f"positive finite number (default "
                             f"{DEFAULT_INTERVAL_SECONDS:g})")
    parser.add_argument("--samples", type=_int_arg, default=1,
                        help="samples to take; 1 one-shot (default), 0 until stopped")
    parser.add_argument("--max-cgroup-dirs", type=_int_arg, default=DEFAULT_MAX_CGROUP_DIRS,
                        help=f"cgroup dirs visited per root (default {DEFAULT_MAX_CGROUP_DIRS})")
    parser.add_argument("--max-cache-entries", type=_int_arg,
                        default=DEFAULT_MAX_CACHE_ENTRIES,
                        help=f"cache entries per root (default {DEFAULT_MAX_CACHE_ENTRIES})")
    parser.add_argument("--max-depth", type=_int_arg, default=DEFAULT_MAX_DEPTH,
                        help=f"walk depth bound (default {DEFAULT_MAX_DEPTH})")
    parser.add_argument("--meminfo", default="/proc/meminfo",
                        help="meminfo path (default /proc/meminfo)")
    parser.add_argument("--mountinfo", default="/proc/self/mountinfo",
                        help="mountinfo path (default /proc/self/mountinfo)")
    parser.add_argument("--sysfs-btrfs", default="/sys/fs/btrfs",
                        help="btrfs sysfs root (default /sys/fs/btrfs)")
    parser.add_argument("--json", action="store_true",
                        help="answer a refusal with one "
                             "resource-sampler-error/v1 document on stdout, "
                             "carrying the same words stderr got. Samples "
                             "are already versioned JSONL and don't move")
    args = parser.parse_args(words, namespace)
    parser.parsed = True
    empty = [flag for flag, value in (("--output", args.output),
                                      ("--meminfo", args.meminfo),
                                      ("--mountinfo", args.mountinfo),
                                      ("--sysfs-btrfs", args.sysfs_btrfs))
             if value == ""]
    if empty:
        return _fail(f"{' and '.join(empty)} must not be empty", args.json)
    try:
        kinds: list[tuple[str, re.Pattern[str]]] = []
        for value in args.lane_kind:
            kind, separator, pattern = value.partition("=")
            if not separator or not kind or not pattern:
                parser.error(f"--lane-kind takes KIND=REGEX, got {_quoted(_brief(value))}")
            try:
                kinds.append((kind, re.compile(pattern)))
            except re.error as exc:
                parser.error(f"--lane-kind {_quoted(_brief(kind))}: bad regex: {exc}")
            except RecursionError:
                # A pattern nested past the interpreter's recursion limit
                # raises this rather than re.error, and a malformed line
                # still owes a bounded refusal, not a traceback.
                parser.error(f"--lane-kind {_quoted(_brief(kind))}: bad regex: "
                             "nested too deeply")
        config = Config(
            btrfs_mounts=_sources(parser, "--btrfs-mount", args.btrfs_mount),
            cgroup_roots=_sources(parser, "--cgroup-root", args.cgroup_root),
            cache_roots=_sources(parser, "--cache-root", args.cache_root),
            lane_kinds=tuple(kinds), interval_seconds=args.interval_seconds,
            max_cgroup_dirs=args.max_cgroup_dirs,
            max_cache_entries=args.max_cache_entries, max_depth=args.max_depth,
            meminfo=_expanded("--meminfo", args.meminfo),
            mountinfo=_expanded("--mountinfo", args.mountinfo),
            sysfs_btrfs=_expanded("--sysfs-btrfs", args.sysfs_btrfs))
        # Expanded here rather than at the open, so a missing home
        # refuses before any sampling, the way a source's does.
        output = None if args.output is None else _expanded("--output", args.output)
    except _Refusal as exc:
        return _fail(str(exc), args.json)
    if not (config.btrfs_mounts or config.cgroup_roots or config.cache_roots):
        parser.error("name at least one --btrfs-mount, --cgroup-root, or --cache-root")
    if not math.isfinite(config.interval_seconds) or config.interval_seconds <= 0:
        # NaN and infinity aren't <= 0, so both used to reach the record
        # as JSON no strict caller can read, and then NaN spun the loop
        # while infinity raised in the sleep.
        parser.error("--interval-seconds must be a positive finite number")
    if args.samples < 0 or min(
            config.max_cgroup_dirs, config.max_cache_entries, config.max_depth) <= 0:
        parser.error("bounds must be positive, --samples non-negative")
    sampler = Sampler(config)
    fd = 1
    if output is not None:
        try:
            output.parent.mkdir(parents=True, exist_ok=True)
            fd = os.open(output, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o666)
        except OSError as exc:
            return _fail(f"cannot open output {output}: {_os_error(exc)}",
                         args.json)
    failure: str | None = None
    try:
        taken = 0
        deadline = time.monotonic()
        while args.samples == 0 or taken < args.samples:
            line = json.dumps(_shown_value(sampler.sample()), sort_keys=True,
                              allow_nan=False) + "\n"
            where = "stdout" if output is None else str(output)
            written = _write(fd, line)
            if written is not None:
                failure = (f"cannot write the sample to {where}: "
                           f"{_os_error(written)}")
                break
            if output is not None:
                try:
                    os.fsync(fd)
                except OSError as exc:
                    failure = f"cannot fsync {where}: {_os_error(exc)}"
                    break
            taken += 1
            if args.samples and taken >= args.samples:
                break
            deadline += config.interval_seconds
            if deadline <= time.monotonic():  # an overrun skips, never bursts
                deadline = time.monotonic()
            _wait_until(deadline)
    except KeyboardInterrupt:
        pass
    if output is not None:
        try:
            os.close(fd)
        except OSError as exc:
            failure = failure or f"cannot close {output}: {_os_error(exc)}"
    if failure is not None:
        if output is None:
            # The sample's own stream is the one that failed, so there
            # is nowhere a document could go; the reason still can.
            _stderr(f"resource-sampler: {_refusal_text(failure)}\n")
            return 2
        return _fail(failure, args.json)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
