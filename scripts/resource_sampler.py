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
the rest of the sample still lands. Only a malformed command line (bad
``LABEL=PATH``, duplicate label, bad regex, non-positive bound, no source
at all) refuses, with exit 2, before any sampling.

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
one-shot, so the lower-bound warning always names its number. Each JSONL
line is flushed and fsynced before the next interval.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import stat
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Union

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
UNCLASSIFIED = "unclassified"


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
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        _missing(missing, source, label, path, exc.strerror or type(exc).__name__)
        return None


def _read_int(path: Path, missing: list[JsonValue], source: str,
              label: str) -> int | None:
    text = _read_text(path, missing, source, label)
    if text is None:
        return None
    try:
        return int(text.strip())
    except ValueError:
        _missing(missing, source, label, path, f"not an integer: {text.strip()!r}")
        return None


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
    for line in text.splitlines():
        key, _, rest = line.partition(":")
        if key in wanted:
            fields = rest.split()
            try:
                # meminfo is in kB (1024 bytes) whatever the label's case.
                host[wanted[key]] = int(fields[0]) * 1024
            except (IndexError, ValueError):
                _missing(missing, "meminfo", "host", config.meminfo,
                         f"unparsable {key}: {line.strip()!r}")
    for key, name in wanted.items():
        if host[name] is None and not any(
                isinstance(m, dict) and key in str(m.get("reason", "")) for m in missing):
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
    return re.sub(r"\\([0-7]{3})",
                  lambda m: chr(int(m.group(1), 8)), field_text)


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
                 f"{device_name!r}, expected exactly one")
        return None
    sysfs = filesystems[0]
    # Subvolume names mountinfo already proves, by subvolume id. A subvolume
    # mounted at several points still has one subvol= name; disagreement
    # (binds of subdirectories carry the same subvol=, so this is rare)
    # leaves the qgroup unnamed rather than picking a winner.
    names_by_id: dict[int, set[str]] = {}
    for row in mounts:
        if row.device_id != mount.device_id or row.fs_type != "btrfs":
            continue
        try:
            subvol_id = int(row.super_options["subvolid"])
        except (KeyError, ValueError):
            continue
        if row.super_options.get("subvol"):
            names_by_id.setdefault(subvol_id, set()).add(row.super_options["subvol"])
    record: JsonObject = {
        "label": source.label, "mount": str(source.path), "fsid": sysfs.name,
        "device": mount.source, "quota_enabled": None, "quota_inconsistent": None,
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
        level, subvol_id = int(match.group(1)), int(match.group(2))
        candidates = names_by_id.get(subvol_id, set()) if level == 0 else set()
        subvolume = next(iter(candidates)) if len(candidates) == 1 else None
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
    """Selected ``key value`` lines of a cgroup stat file; absent keys null."""
    values: dict[str, int | None] = {key: None for key in keys}
    text = _read_text(path, missing, source, label)
    if text is None:
        return values
    for line in text.splitlines():
        fields = line.split()
        if len(fields) == 2 and fields[0] in values:
            try:
                values[fields[0]] = int(fields[1])
            except ValueError:
                _missing(missing, source, label, path,
                         f"not an integer: {line.strip()!r}")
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
        try:
            record["memory_max_bytes"] = int(memory_max.strip())
        except ValueError:
            _missing(missing, "cgroup", label, path / "memory.max",
                     f"not an integer or 'max': {memory_max.strip()!r}")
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


def _sources(parser: argparse.ArgumentParser, flag: str,
             values: list[str]) -> tuple[Source, ...]:
    sources, seen = [], set()
    for value in values:
        label, separator, path = value.partition("=")
        if not separator or not label or not path:
            parser.error(f"{flag} takes LABEL=PATH, got {value!r}")
        if label in seen:
            parser.error(f"{flag} label {label!r} given twice")
        seen.add(label)
        sources.append(Source(label, Path(path).expanduser()))
    return tuple(sources)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="resource_sampler.py",
        description="Read-only btrfs qgroup, cgroup, cache, and host-memory "
                    "sampler (#2998 slice 0); see the module docstring for the "
                    "record shape and its stated limits.")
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
    parser.add_argument("--output", metavar="PATH",
                        help="append JSONL here (parent created, each line "
                             "fsynced); default stdout")
    parser.add_argument("--interval-seconds", type=float,
                        default=DEFAULT_INTERVAL_SECONDS,
                        help=f"cadence between samples, recorded in each "
                             f"(default {DEFAULT_INTERVAL_SECONDS:g})")
    parser.add_argument("--samples", type=int, default=1,
                        help="samples to take; 1 one-shot (default), 0 until stopped")
    parser.add_argument("--max-cgroup-dirs", type=int, default=DEFAULT_MAX_CGROUP_DIRS,
                        help=f"cgroup dirs visited per root (default {DEFAULT_MAX_CGROUP_DIRS})")
    parser.add_argument("--max-cache-entries", type=int,
                        default=DEFAULT_MAX_CACHE_ENTRIES,
                        help=f"cache entries per root (default {DEFAULT_MAX_CACHE_ENTRIES})")
    parser.add_argument("--max-depth", type=int, default=DEFAULT_MAX_DEPTH,
                        help=f"walk depth bound (default {DEFAULT_MAX_DEPTH})")
    parser.add_argument("--meminfo", type=Path, default=Path("/proc/meminfo"),
                        help="meminfo path (default /proc/meminfo)")
    parser.add_argument("--mountinfo", type=Path, default=Path("/proc/self/mountinfo"),
                        help="mountinfo path (default /proc/self/mountinfo)")
    parser.add_argument("--sysfs-btrfs", type=Path, default=Path("/sys/fs/btrfs"),
                        help="btrfs sysfs root (default /sys/fs/btrfs)")
    args = parser.parse_args(argv)
    kinds: list[tuple[str, re.Pattern[str]]] = []
    for value in args.lane_kind:
        kind, separator, pattern = value.partition("=")
        if not separator or not kind or not pattern:
            parser.error(f"--lane-kind takes KIND=REGEX, got {value!r}")
        try:
            kinds.append((kind, re.compile(pattern)))
        except re.error as exc:
            parser.error(f"--lane-kind {kind!r}: bad regex: {exc}")
    config = Config(
        btrfs_mounts=_sources(parser, "--btrfs-mount", args.btrfs_mount),
        cgroup_roots=_sources(parser, "--cgroup-root", args.cgroup_root),
        cache_roots=_sources(parser, "--cache-root", args.cache_root),
        lane_kinds=tuple(kinds), interval_seconds=args.interval_seconds,
        max_cgroup_dirs=args.max_cgroup_dirs,
        max_cache_entries=args.max_cache_entries, max_depth=args.max_depth,
        meminfo=args.meminfo, mountinfo=args.mountinfo, sysfs_btrfs=args.sysfs_btrfs)
    if not (config.btrfs_mounts or config.cgroup_roots or config.cache_roots):
        parser.error("name at least one --btrfs-mount, --cgroup-root, or --cache-root")
    if config.interval_seconds <= 0 or args.samples < 0 or min(
            config.max_cgroup_dirs, config.max_cache_entries, config.max_depth) <= 0:
        parser.error("interval and bounds must be positive, --samples non-negative")
    sampler = Sampler(config)
    out = sys.stdout
    if args.output:
        output = Path(args.output).expanduser()
        output.parent.mkdir(parents=True, exist_ok=True)
        out = output.open("a", encoding="utf-8")
    try:
        taken = 0
        deadline = time.monotonic()
        while args.samples == 0 or taken < args.samples:
            out.write(json.dumps(sampler.sample(), sort_keys=True) + "\n")
            out.flush()
            if out is not sys.stdout:
                os.fsync(out.fileno())
            taken += 1
            if args.samples and taken >= args.samples:
                break
            deadline += config.interval_seconds
            if deadline <= time.monotonic():  # an overrun skips, never bursts
                deadline = time.monotonic()
            time.sleep(max(0.0, deadline - time.monotonic()))
    except KeyboardInterrupt:
        pass
    finally:
        if out is not sys.stdout:
            out.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
