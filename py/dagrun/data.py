"""Measure the outputs a step declares, for its profile row.

One contract in both editions, because a cell whose meaning changes with the
edition is not history anyone can price from:

* Containment applies to every file measured, not just the declared path.
  The declared path is resolved and must sit strictly inside the run's
  working directory, so a missing output, ``.`` itself, an escape through
  ``..`` and a symlink out all drop out. Directory symlinks found during
  the walk are never followed, which also ends symlink cycles; a file
  symlink counts only when its target resolves inside the root too.
* The walk is bounded. It is iterative, it gives up past
  :data:`MAX_OUTPUT_ENTRIES` entries, and hashing runs under a timeout.
  Any error — an unreadable directory, a file that vanishes mid-walk, the
  entry cap — drops that output whole rather than recording a confident
  undercount or a zero. An existing empty directory is a real zero.
* Exactly one measured file gets a BLAKE3 digest from ``b3sum`` when that
  program is on PATH, exits zero in time, and prints a digest. Anything
  else leaves ``blake3`` null; the digest is never invented.
* The cell is compact JSON with sorted keys and unicode left alone, in
  declared order. No measured outputs means a blank cell, never ``[]``.

Declared inputs have no consumer yet: the loader and serializer carry
them, and nothing reads them. Sizes are recorded here, not learned from.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
from pathlib import Path

from dagrun.model import Step

__all__ = ["B3SUM_TIMEOUT_S", "MAX_OUTPUT_ENTRIES", "measure_outputs"]

#: Entries one output's walk may see before it gives up on that output.
MAX_OUTPUT_ENTRIES = 100_000

#: Seconds one ``b3sum`` may take. The step has already finished, so
#: hashing must not be the thing a gate hangs on.
B3SUM_TIMEOUT_S = 30.0

_DIGEST = re.compile(r"[0-9a-f]{64}")


def measure_outputs(step: Step, root: Path) -> str:
    """The ``data_outputs`` cell for ``step``, measured under ``root``."""
    return _measure_outputs(
        step,
        root,
        b3sum=shutil.which("b3sum"),
        max_entries=MAX_OUTPUT_ENTRIES,
        hash_timeout_s=B3SUM_TIMEOUT_S,
    )


def _measure_outputs(
    step: Step,
    root: Path,
    *,
    b3sum: str | None,
    max_entries: int,
    hash_timeout_s: float,
) -> str:
    try:
        resolved_root = root.resolve(strict=True)
    except (OSError, RuntimeError):
        return ""
    rows: list[dict[str, object]] = []
    for item in step.outputs:
        if not item.path:
            continue
        files = _measured_files(resolved_root, item.path, max_entries)
        if files is None:
            continue
        digest = (
            _blake3(files[0][0], b3sum, hash_timeout_s)
            if len(files) == 1 and b3sum is not None
            else None
        )
        rows.append(
            {"blake3": digest, "bytes": sum(size for _path, size in files), "name": item.name}
        )
    if not rows:
        return ""
    return json.dumps(rows, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def _contained(root: Path, candidate: Path) -> Path | None:
    """``candidate`` resolved, when it sits strictly inside ``root``."""
    try:
        resolved = candidate.resolve(strict=True)
    except (OSError, RuntimeError):
        return None
    return resolved if root in resolved.parents else None


def _measured_files(root: Path, declared: str, max_entries: int) -> list[tuple[Path, int]] | None:
    """Every regular file one output measures, or ``None`` to drop it whole."""
    target = _contained(root, root / declared)
    if target is None:
        return None
    try:
        target_stat = target.lstat()
    except OSError:
        return None
    mode = target_stat.st_mode
    if stat.S_ISREG(mode):
        return [(target, target_stat.st_size)]
    if not stat.S_ISDIR(mode):
        return None
    files: list[tuple[Path, int]] = []
    entries = 0
    stack = [target]
    while stack:
        directory = stack.pop()
        try:
            with os.scandir(directory) as scan:
                children = list(scan)
        except OSError:
            return None
        for child in children:
            entries += 1
            if entries > max_entries:
                return None
            path = Path(child.path)
            try:
                child_stat = child.stat(follow_symlinks=False)
            except OSError:
                return None
            child_mode = child_stat.st_mode
            if stat.S_ISDIR(child_mode):
                stack.append(path)
            elif stat.S_ISREG(child_mode):
                files.append((path, child_stat.st_size))
            elif stat.S_ISLNK(child_mode):
                # Never descend through a link. A contained regular file is
                # the one thing a link may contribute; a directory, a
                # broken or looping link, and an escape contribute nothing.
                resolved = _contained(root, path)
                if resolved is None:
                    continue
                try:
                    resolved_stat = resolved.lstat()
                except OSError:
                    return None
                if stat.S_ISREG(resolved_stat.st_mode):
                    files.append((resolved, resolved_stat.st_size))
            # Sockets, fifos and devices are not data a transfer carries.
    return files


def _blake3(path: Path, program: str, timeout_s: float) -> str | None:
    """One file's digest from ``b3sum``, or ``None`` for every failure."""
    try:
        result = subprocess.run(
            [program, "--no-names", str(path)],
            capture_output=True,
            text=True,
            timeout=timeout_s,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    digest = result.stdout.strip()
    if result.returncode != 0 or _DIGEST.fullmatch(digest) is None:
        return None
    return digest
