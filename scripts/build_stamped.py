#!/usr/bin/env python3
"""Build Rust tools and stamp each binary with the commit it was built from.

Usage: build_stamped.py PACKAGE [PACKAGE ...] [--debug] [--target-dir DIR]

This is the checkout build for anything whose `--version` or identity checks need an
exact commit, merge-queue donors most of all (#3199 head-provenance-stamping). The
build scripts don't read Git, because a script that watches HEAD makes every commit a
rebuild of its package and everything above it. Instead this script runs Cargo first,
so Cargo judges freshness for itself, and then leaves a hash-bound stamp beside each
binary it produced. The binary reads that stamp at runtime.

Running Cargo here rather than stamping whatever is lying in the target directory is
the safety property: nobody can put a newer commit on a stale binary by forgetting to
rebuild. The script also snapshots HEAD and the package's inputs around the build and
refuses to stamp if either moved, since a build that raced an edit doesn't have one
honest revision. Copy the `.provenance` file beside the binary when the binary travels;
without it the binary says `unknown`, and a donor refuses to start.

The tracked launcher (`rs/bin/<tool>`) does the same job for the tools it serves, so
this script is mainly for the rest and for builds that leave the checkout.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INPUTS = Path("rs/build-stamp/inputs.tsv")
COMMIT = re.compile(r"[0-9a-f]{40}\Z")


class Refusal(Exception):
    """A build that can't be stamped honestly."""


def read_inputs(root: Path) -> dict[str, tuple[list[str], list[str]]]:
    """The shared table: package -> (binaries, input paths)."""
    table: dict[str, tuple[list[str], list[str]]] = {}
    for line in (root / INPUTS).read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        package, binaries, paths = line.split("\t")
        if package in table:
            raise Refusal(f"{INPUTS} names {package} twice")
        table[package] = (binaries.split(","), paths.split())
    return table


def git(root: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True, check=False
    )
    if result.returncode:
        raise Refusal(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


def head_commit(root: Path) -> str | None:
    """The commit HEAD names, or ``None`` when Git or a commit isn't there.

    An extracted archive and a repository with no commits both answer
    ``None``. Callers that only carry a stamp as provenance leave their
    binaries unstamped there, while a build whose binary must name its
    commit refuses instead.
    """
    try:
        result = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--verify", "HEAD^{commit}"],
            capture_output=True, text=True, check=False,
        )
    except OSError:
        return None
    head = result.stdout.strip()
    return head if result.returncode == 0 and COMMIT.match(head) else None


def snapshot(root: Path, paths: list[str]) -> tuple[str, bool, str]:
    """HEAD, whether the inputs are dirty, and a hash of their exact bytes.

    The hash covers tracked and non-ignored untracked files under the inputs, so an
    edit that keeps the same `git status` shape still moves the snapshot.
    """
    head = git(root, "rev-parse", "--verify", "HEAD^{commit}").strip()
    if not COMMIT.match(head):
        raise Refusal(f"HEAD is not a commit this script can stamp: {head!r}")
    dirty = bool(
        git(root, "status", "--porcelain", "--untracked-files=all", "--", *paths).strip()
    )
    listed = git(
        root, "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *paths
    )
    digest = hashlib.sha256()
    for name in sorted(name for name in listed.split("\0") if name):
        path = root / name
        digest.update(name.encode())
        digest.update(b"\0")
        # A tracked file deleted from the worktree is dirt, not an error here; its
        # absence is part of the snapshot, and Cargo will have its own opinion.
        digest.update(os.readlink(path).encode() if path.is_symlink() else path.read_bytes() if path.is_file() else b"")
        digest.update(b"\0")
    return head, dirty, digest.hexdigest()


def stamp(binary: Path, head: str, dirty: bool) -> Path:
    """Write the hash-bound stamp beside `binary`, atomically."""
    target = binary.with_name(binary.name + ".provenance")
    temporary = target.with_name(f".{target.name}.{os.getpid()}.tmp")
    temporary.write_text(
        f"binary_sha256={hashlib.sha256(binary.read_bytes()).hexdigest()}\n"
        f"git_head={head}\n"
        f"dirty={'1' if dirty else '0'}\n"
    )
    temporary.replace(target)
    return target


def package_snapshot(root: Path, package: str) -> tuple[str, bool, str] | None:
    """One package's snapshot from the shared table, or ``None`` without a HEAD.

    An unknown package still refuses, because that's a caller naming a
    package the table can't describe rather than a checkout that simply
    has no commit to stamp.
    """
    table = read_inputs(root)
    if package not in table:
        raise Refusal(
            f"no input table entry for {package}; "
            f"known packages: {', '.join(sorted(table))}"
        )
    if head_commit(root) is None:
        return None
    return snapshot(root, table[package][1])


def stamp_after_build(
    root: Path, package: str, binaries: Sequence[Path], before: tuple[str, bool, str]
) -> list[Path]:
    """Stamp binaries this checkout has just earned, if nothing moved meanwhile.

    The caller must have just had Cargo build these binaries, or have
    proven them against the checkout's current inputs some other way (a
    content-keyed cache entry whose key names the current Git objects and
    whose bytes hash as recorded, say). This helper can't tell a stale
    binary from a fresh one on its own. What it does prove is that HEAD
    and the package's inputs are exactly what ``before`` saw, so the
    commit and dirty flag it writes describe the whole window. A moved
    snapshot removes every stamp beside these binaries and refuses,
    since a build that raced an edit has no single honest revision and
    an older stamp must not survive to be believed.
    """
    for binary in binaries:
        binary.with_name(binary.name + ".provenance").unlink(missing_ok=True)
    after = package_snapshot(root, package)
    if after is None or after != before:
        raise Refusal(
            "HEAD or the build's inputs moved during the build, so it has no single "
            "honest revision; nothing stamped, run the build again"
        )
    for binary in binaries:
        if not binary.is_file():
            raise Refusal(f"the build produced no {binary} to stamp")
    head, dirty, _digest = after
    return [stamp(binary, head, dirty) for binary in binaries]


def build(root: Path, packages: list[str], debug: bool, target_dir: Path) -> list[Path]:
    table = read_inputs(root)
    unknown = [package for package in packages if package not in table]
    if unknown:
        raise Refusal(
            f"no input table entry for {', '.join(unknown)}; "
            f"known packages: {', '.join(sorted(table))}"
        )
    paths = sorted({path for package in packages for path in table[package][1]})
    profile = "debug" if debug else "release"
    binaries = [
        target_dir / profile / name
        for package in packages
        for name in table[package][0]
    ]
    # An old stamp must not survive a build that fails or races an edit.
    for binary in binaries:
        binary.with_name(binary.name + ".provenance").unlink(missing_ok=True)
    before = snapshot(root, paths)
    command = [
        os.environ.get("CARGO", "cargo"), "build", "--locked",
        "--manifest-path", str(root / "rs/Cargo.toml"),
        "--target-dir", str(target_dir), "--bins",
    ]
    if not debug:
        command.append("--release")
    for package in packages:
        command += ["--package", package]
    result = subprocess.run(command, cwd=root, check=False)
    if result.returncode:
        raise Refusal(f"cargo build failed with status {result.returncode}; nothing stamped")
    after = snapshot(root, paths)
    if after != before:
        raise Refusal(
            "HEAD or the build's inputs moved during the build, so it has no single "
            "honest revision; nothing stamped, run the build again"
        )
    head, _dirty, _digest = after
    stamped = []
    for package in packages:
        # Dirtiness is per package: a dirty sibling doesn't taint this binary.
        _head, dirty, _digest = snapshot(root, table[package][1])
        for name in table[package][0]:
            binary = target_dir / profile / name
            if not binary.is_file():
                raise Refusal(f"Cargo succeeded but produced no {binary}")
            stamped.append(stamp(binary, head, dirty))
    return stamped


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("packages", nargs="+", metavar="PACKAGE")
    parser.add_argument("--debug", action="store_true", help="build the debug profile")
    parser.add_argument("--target-dir", type=Path, help="default: rs/target")
    parser.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    args = parser.parse_args()
    root = args.root.resolve()
    target_dir = args.target_dir or root / "rs/target"
    if not target_dir.is_absolute():
        target_dir = (Path.cwd() / target_dir).resolve()
    try:
        stamped = build(root, args.packages, args.debug, target_dir)
    except (Refusal, OSError) as error:
        print(f"build-stamped: {error}", file=sys.stderr)
        return 1
    for path in stamped:
        binary = path.with_name(path.name.removesuffix(".provenance"))
        fields = dict(line.split("=", 1) for line in path.read_text().splitlines())
        dirty = " (dirty)" if fields["dirty"] == "1" else ""
        print(f"{binary} commit {fields['git_head']}{dirty}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
