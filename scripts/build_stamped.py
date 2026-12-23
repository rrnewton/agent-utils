#!/usr/bin/env python3
"""Build Rust tools and stamp each binary with the commit it was built from.

Usage: build_stamped.py PACKAGE [PACKAGE ...] [--debug] [--target-dir DIR] [--json]

This is the checkout build for anything whose `--version` or identity checks need an
exact commit, merge-queue donors most of all (#3199 head-provenance-stamping). The
build scripts don't read Git, because a script that watches HEAD makes every commit a
rebuild of its package and everything above it. Instead this script runs Cargo first,
so Cargo judges freshness for itself, and then leaves a hash-bound stamp beside each
binary it produced. The binary reads that stamp at runtime.

Running Cargo here rather than stamping whatever is lying in the target directory is
the safety property: nobody can put a newer commit on a stale binary by forgetting to
rebuild. The script also snapshots HEAD and each package's inputs around the build and
refuses to stamp if either moved, since a build that raced an edit the snapshots can
see doesn't have one honest revision. An edit that's reverted between two snapshots
isn't one they can see, so don't build a donor somebody else is editing and expect
this to catch it. Copy the `.provenance` file beside the binary when the binary travels;
without it the binary says `unknown`, and a donor refuses to start.

The tracked launcher (`rs/bin/<tool>`) does the same job for the tools it serves, so
this script is mainly for the rest and for builds that leave the checkout.
"""
from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import re
import secrets
import stat
import subprocess
import sys
import tempfile
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn, TextIO

ROOT = Path(__file__).resolve().parent.parent
INPUTS = Path("rs/build-stamp/inputs.tsv")
COMMIT = re.compile(r"[0-9a-f]{40}\Z")
PROG = "build-stamped"
_MAX_REFUSAL = 2000
_ESCAPE_SHAPED = re.compile(r"\\u(?:d[89a-f][0-9a-f]{2}|005c)")
_PACKAGE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]*\Z")
_BINARY = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\Z")
_COMPONENT = re.compile(r"[A-Za-z0-9._-]+\Z")
# Cargo settings an inherited environment may not decide for this build.
# The target pair would send the binaries somewhere else, and an explicit
# --target-dir answers that question; where the binaries actually landed
# comes from Cargo's own artifact messages, because a config file in the
# caller's Cargo home can still set build.target and no environment the
# script clears can stop it. A source commit or fingerprint is a revision
# a release build named deliberately, and the reader prefers an embedded
# one over the stamp, so this build blanks the names below rather than
# letting one of them contradict the stamp it is about to write. For
# those names blanking takes both spellings. A build script reads
# a `_SOURCE_` name and hands the binary a `_BUILD_` one, but Cargo
# passes the inherited environment to rustc,
# so the internal name a binary reads with `option_env!` is just as
# settable from outside as the documented one -- blanking only the
# documented half left a foreign commit in the binary beside a correct
# stamp. The owned names stay set, and empty, since an unforced [env]
# entry in a Cargo home config only fills in a name the environment
# doesn't carry at all. A forced entry still wins even for an owned
# name, and a name this script hasn't listed carries no such promise:
# `_toolchain_environment` says exactly what happens to one. Every
# reader this script can build takes an empty or malformed embedded
# value as absence, which is what makes setting an owned name safe.
# A census test holds this list against three literal shapes in Rust
# files in the package directories under `rs/`, `rs/target` aside --
# `option_env!("NAME")`, `cargo:rustc-env=NAME` and a build script's `SOURCE` constants --
# because a hard-coded list is how the next package copying that
# pattern, farmd's direct `_SOURCE_` pair included, falls out of it.
# That scan isn't a proof about anything outside those three shapes,
# or about Rust outside `rs/`. The issue gives examples of what
# escapes it; review owns the rest, those examples included.
_CARGO_ENV_DROPPED = ("CARGO_BUILD_TARGET", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")
_PROVENANCE_PREFIXES = (
    "AGENTCTL", "AGENT_TEAMS", "AGENT_USAGE", "CHANGE_CLASSIFIER", "DAGRUN",
    "DIRSIZE", "FARMD", "GH_PACED", "HERDR_RUN", "LOCAL_CI_HUB",
    "MERGE_QUEUE", "PLANNER", "TICK_HUB", "WRKSLOTS", "WRKVIZ",
)
_PROVENANCE_SUFFIXES = (
    "_SOURCE_COMMIT", "_SOURCE_DIRTY", "_SOURCE_FP",
    "_BUILD_COMMIT", "_BUILD_DIRTY",
    "_BUILD_SOURCE_COMMIT", "_BUILD_SOURCE_DIRTY", "_BUILD_SOURCE_FP",
)
_PROVENANCE_ENV = tuple(
    f"{prefix}{suffix}"
    for prefix in _PROVENANCE_PREFIXES
    for suffix in _PROVENANCE_SUFFIXES
)
# The repository, index and config pointers the launcher drops before it
# asks Git anything. A hook or a wrapper may carry them for another tree,
# and a stamp that names that tree's commit while Cargo built this one's
# files is exactly the false revision the snapshot exists to prevent.
_GIT_ENV_DROPPED = (
    "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_NAMESPACE",
    "GIT_PREFIX", "GIT_CEILING_DIRECTORIES", "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM",
)

class Refusal(Exception):
    """A build that can't be stamped honestly."""


# --- words for the caller -------------------------------------------------
#
# These mirror the other repository command lines: a raw byte keeps a
# spelling a strict JSON caller can read back, a refusal quotes the path
# it names so an escape in a file name doesn't reach the terminal as one,
# and stdout is a descriptor, because a closed one leaves sys.stdout as
# None and argparse then sends the help to stderr at exit 0.


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as its literal ``\\udcXX`` spelling."""
    if not any(0xD800 <= ord(c) <= 0xDFFF for c in text) and not _ESCAPE_SHAPED.search(text):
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
    """``text`` in quotes for a refusal, its raw bytes still raw."""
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
    """All of ``text`` to a descriptor, or the failure that stopped it."""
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
    """Best effort: a stderr that can't be written doesn't move an exit."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"{PROG}: cannot write {what} to stdout: {_os_error(failure)}\n")
    return False


def _shown_value(value: object) -> object:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, list):
        return [_shown_value(item) for item in value]
    if isinstance(value, dict):
        return {_shown(str(key)): _shown_value(item) for key, item in value.items()}
    return value


def _emit(document: dict[str, object], what: str, *, already_shown: bool = False) -> bool:
    shown = document if already_shown else _shown_value(document)
    return _stdout(json.dumps(shown, sort_keys=True, allow_nan=False) + "\n", what)


def _refusal_text(message: str) -> str:
    shown = _shown(message)
    return shown if len(shown) <= _MAX_REFUSAL else shown[: _MAX_REFUSAL - 3] + "..."


def _error_document(message: str, exit_code: int) -> bool:
    return _emit(
        {"schema": "build-stamped-error/v1", "message": message, "exit_code": exit_code},
        "the error document",
        already_shown=True,
    )


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``, so
    ``--json=1`` stays a usage error in the ordinary shape.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


def _writable(fd: int) -> bool:
    """Whether a descriptor is open for writing, judged by its own flags.

    A closed descriptor, a read-only one and access mode 3 all answer
    no here, rather than after a whole Cargo build has run.
    """
    try:
        flags = fcntl.fcntl(fd, fcntl.F_GETFL)
    except OSError:
        return False
    return flags & os.O_ACCMODE in (os.O_WRONLY, os.O_RDWR)


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        try:
            written = _stdout(self.format_help(), "the help")
        except KeyboardInterrupt:
            try:
                _stderr(f"{PROG}: interrupted while writing the help, so no build ran\n")
            except KeyboardInterrupt:
                pass
            raise SystemExit(130) from None
        if not written:
            raise SystemExit(2)

    def error(self, message: str, as_json: bool | None = None) -> NoReturn:
        message = _refusal_text(message)
        interrupted = False
        if _json_in_argv(self.words) if as_json is None else as_json:
            try:
                _error_document(message, 2)
            except KeyboardInterrupt:
                interrupted = True
        try:
            _stderr(self.format_usage())
            _stderr(f"{self.prog}: error: {message}\n")
            if interrupted:
                _stderr(f"{PROG}: interrupted while writing the error document\n")
        except KeyboardInterrupt:
            raise SystemExit(130) from None
        raise SystemExit(130 if interrupted else 2)


class _Once(argparse.Action):
    """A scalar option somebody may name once.

    Argparse would otherwise let the last ``--target-dir`` win in
    silence, which is how stamps land in a directory nobody meant.
    """

    def __call__(
        self,
        parser: argparse.ArgumentParser,
        namespace: argparse.Namespace,
        values: object,
        option_string: str | None = None,
    ) -> None:
        if getattr(namespace, self.dest, None) is not None:
            parser.error(
                f"{self.option_strings[0]} may be named once; "
                "a line that contradicts itself does no work"
            )
        setattr(namespace, self.dest, values)


class _OnceFlag(argparse.Action):
    """A flag somebody may name once, for the same reason."""

    def __init__(self, option_strings: list[str], dest: str, **kwargs: object) -> None:
        super().__init__(
            option_strings=option_strings, dest=dest, nargs=0, default=False, **kwargs  # type: ignore[arg-type]
        )

    def __call__(
        self,
        parser: argparse.ArgumentParser,
        namespace: argparse.Namespace,
        values: object,
        option_string: str | None = None,
    ) -> None:
        if getattr(namespace, self.dest, False):
            parser.error(
                f"{self.option_strings[0]} may be named once; "
                "a line that contradicts itself does no work"
            )
        setattr(namespace, self.dest, True)


# --- the shared input table ----------------------------------------------


def _read_regular(path: Path, what: str) -> bytes:
    """One regular file's bytes, judged on the descriptor that was opened.

    The open doesn't block, so a FIFO can't hang the build the way a
    plain read did. A symlink to a regular file is the file like any
    other, because checkouts link shared files on purpose.
    """
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError as exc:
        raise Refusal(f"cannot read {what} {_quoted(str(path))}: {_os_error(exc)}") from exc
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            raise Refusal(f"{what} {_quoted(str(path))} is not a regular file")
        chunks: list[bytes] = []
        while True:
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            chunks.append(chunk)
    except OSError as exc:
        raise Refusal(f"cannot read {what} {_quoted(str(path))}: {_os_error(exc)}") from exc
    finally:
        os.close(fd)
    return b"".join(chunks)


def read_inputs(root: Path) -> dict[str, tuple[list[str], list[str]]]:
    """The shared table: package -> (binaries, input paths).

    The table is judged whole, because the bash launcher reads the same
    file and the two can't disagree about a row. A last row without its
    newline is the sharp case: the launcher's read loop drops it, so a
    hand build and a launcher build would stamp different inputs.
    Paths stay checkout-relative plain names, since the launcher
    word-splits them and Git would read a leading colon or a glob as
    pathspec magic rather than a path. One binary name belongs to one
    package, because two packages writing one name in a profile
    directory would stamp each other's bytes.
    """
    raw = _read_regular(root / INPUTS, "the input table")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise Refusal(f"{INPUTS} is not UTF-8: {exc}") from exc
    if "\r" in text:
        raise Refusal(f"{INPUTS} carries a carriage return; the launcher reads it as part of a path")
    if text and not text.endswith("\n"):
        raise Refusal(
            f"{INPUTS} doesn't end with a newline, so the launcher's read loop "
            "would drop its last row"
        )
    table: dict[str, tuple[list[str], list[str]]] = {}
    owners: dict[str, str] = {}
    for number, line in enumerate(text.split("\n"), 1):
        if not line or line.startswith("#"):
            continue
        where = f"{INPUTS} line {number}"
        fields = line.split("\t")
        if len(fields) != 3:
            raise Refusal(f"{where} has {len(fields)} tab-separated fields, not three")
        package, binaries_text, paths_text = fields
        if not _PACKAGE.match(package):
            raise Refusal(f"{where} names a package {_quoted(package)} Cargo can't have")
        if package in table:
            raise Refusal(f"{INPUTS} names {package} twice")
        binaries = binaries_text.split(",")
        if not binaries_text or any(not _BINARY.match(name) for name in binaries):
            raise Refusal(f"{where} lists a binary name that isn't a plain file name")
        if any(name.endswith(".provenance") for name in binaries):
            raise Refusal(f"{where} lists a binary ending in .provenance, where a stamp lives")
        if len(set(binaries)) != len(binaries):
            raise Refusal(f"{where} lists one binary twice")
        for name in binaries:
            if name in owners:
                raise Refusal(
                    f"{INPUTS} gives binary {name} to both {owners[name]} and {package}"
                )
            owners[name] = package
        paths = paths_text.split(" ")
        if not paths_text or any(not path for path in paths):
            raise Refusal(f"{where} lists its inputs with an empty path between spaces")
        for path in paths:
            parts = path.split("/")
            if any(part in ("", ".", "..") or not _COMPONENT.match(part) for part in parts):
                raise Refusal(
                    f"{where} lists input {_quoted(path)}, which isn't a plain "
                    "checkout-relative path"
                )
        if len(set(paths)) != len(paths):
            raise Refusal(f"{where} lists one input twice")
        table[package] = (binaries, paths)
    if not table:
        raise Refusal(f"{INPUTS} names no package at all")
    return table


# --- snapshots ------------------------------------------------------------


def _git_environment(source: dict[str, str] | None = None) -> dict[str, str]:
    """The caller's environment without another tree's Git pointers.

    Every Git call in this module takes this, the helpers other runners
    import included, since they inherit the same exposure through a
    snapshot. ``GIT_OPTIONAL_LOCKS=0`` keeps a status from refreshing
    the index while a snapshot is reading it.

    A present-but-empty ``HOME`` or ``TMPDIR`` goes too, because empty
    is absence rather than a choice, and it isn't absence to either
    program. Rust's ``std::env::temp_dir()`` returns the empty path
    for an empty ``TMPDIR``, so a tool that joins a filename onto it
    writes in the caller's current directory. An empty
    ``XDG_CONFIG_HOME`` goes with them, since empty-is-absence is the
    rule here even where Git already reads it as unset.

    A relative value of any of the three freezes to where the caller
    stands, with ``_absolute_from_caller``, instead of passing
    through. Git honours ``-C`` before it looks for configuration,
    so a relative ``HOME`` or ``XDG_CONFIG_HOME`` left alone would
    name a directory inside the checkout for the outer tree and a
    different one again for a submodule in the same snapshot, with
    the second one read from inside the tree under inspection. Cargo
    already froze the homes it lists to the caller, because it runs
    from the filesystem root, so passing Git the spelling would
    leave the two programs this script spawns disagreeing about what
    the caller named. Dropping and freezing here covers the build,
    the snapshots and the imported helpers at the one choke point
    they share, and ``_toolchain_environment`` builds on this
    environment, so Cargo inherits absolute paths and its
    ``_HOME_ENV`` pass changes nothing for ``HOME`` or ``TMPDIR``.

    ``PATH`` itself isn't frozen for Git, since a relative entry is
    where the caller meant it for finding Git. Only a child Git
    spawns from configuration, an fsmonitor say, would resolve one
    against the checkout, and that's a trusted-configuration
    residual rather than a directory this script names.
    """
    environment = dict(os.environ if source is None else source)
    for name in list(environment):
        if name in _GIT_ENV_DROPPED or name.startswith(
            ("GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_")
        ):
            del environment[name]
    for name in ("HOME", "TMPDIR", "XDG_CONFIG_HOME"):
        value = environment.get(name)
        if value == "":
            del environment[name]
        elif value is not None:
            environment[name] = _absolute_from_caller(value)
    environment["GIT_OPTIONAL_LOCKS"] = "0"
    return environment


def _run_git(root: Path, *args: str) -> subprocess.CompletedProcess[bytes]:
    # A Git that can't start is a refusal here, rather than a bare
    # errno at the top. The snapshots taken after a build sit inside
    # guards that clear around a refusal -- the CLI's, the helper's
    # own and the publish's -- so EMFILE after a build's worth of
    # Cargo processes doesn't leave a sibling planted during the
    # build standing and unmentioned. The final snapshot stops
    # calling that "cannot land the stamps" for the same reason. A
    # Git missing before a build still refuses by name while the
    # old stamps stand, since nothing has earned losing them yet.
    try:
        return subprocess.run(
            ["git", "-C", str(root), "--literal-pathspecs", *args],
            capture_output=True,
            check=False,
            env=_git_environment(),
        )
    except OSError as exc:
        raise Refusal(f"cannot run Git: {_os_error(exc)}") from exc


def _git_bytes(root: Path, *args: str) -> bytes:
    result = _run_git(root, *args)
    if result.returncode:
        detail = os.fsdecode(result.stderr).strip()
        raise Refusal(f"git {' '.join(args)} failed: {detail}")
    return result.stdout


def git(root: Path, *args: str) -> str:
    return os.fsdecode(_git_bytes(root, *args))


def head_commit(root: Path) -> str | None:
    """The commit HEAD names, or ``None`` when Git or a commit isn't there.

    An extracted archive and a repository with no commits both answer
    ``None``. Callers that only carry a stamp as provenance leave their
    binaries unstamped there, while a build whose binary must name its
    commit refuses instead.
    """
    try:
        result = _run_git(root, "rev-parse", "--verify", "HEAD^{commit}")
    except Refusal:
        # Only a Git that couldn't start refuses here, and that
        # isn't a failure for a caller asking whether a commit
        # exists at all.
        return None
    head = os.fsdecode(result.stdout).strip()
    return head if result.returncode == 0 and COMMIT.match(head) else None


def _feed(digest: hashlib._Hash, data: bytes) -> None:
    """One length-prefixed piece, so two trees can't spell one stream.

    The old hash joined names and bytes with NULs, and file bytes can
    carry NULs of their own: one file could spell the stream another
    pair spells, which is a snapshot that can't tell its inputs apart.
    """
    digest.update(len(data).to_bytes(8, "big"))
    digest.update(data)


def _file_digest(path: Path) -> bytes | None:
    """A regular file's SHA-256, read from a descriptor that can't block."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except OSError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return None
        digest = hashlib.sha256()
        while True:
            chunk = os.read(fd, 1 << 20)
            if not chunk:
                break
            digest.update(chunk)
        return digest.digest()
    except OSError:
        return None
    finally:
        os.close(fd)


def _uninitialised_state(path: Path) -> tuple[bool, bytes]:
    """An uninitialised gitlink: empty, or a hash of what's standing there.

    The walk doesn't follow a symlinked directory and doesn't read a
    FIFO, for the reasons the tree snapshot doesn't, and a file or a
    directory it can't read refuses rather than hashing as a word that
    can't move.
    """
    try:
        entries = sorted(os.scandir(path), key=lambda entry: os.fsencode(entry.name))
    except OSError as exc:
        raise Refusal(
            f"cannot read the uninitialised submodule at {_quoted(str(path))}: "
            f"{_os_error(exc)}"
        ) from exc
    if not entries:
        return False, b"uninitialised"
    digest = hashlib.sha256()
    todo: list[tuple[bytes, Path]] = [
        (os.fsencode(entry.name), Path(entry.path)) for entry in reversed(entries)
    ]
    while todo:
        name, current = todo.pop()
        _feed(digest, name)
        try:
            found = current.lstat()
        except OSError:
            _feed(digest, b"missing")
            continue
        mode = stat.S_IMODE(found.st_mode)
        if stat.S_ISLNK(found.st_mode):
            _feed(digest, b"symlink")
            try:
                _feed(digest, os.fsencode(os.readlink(current)))
            except OSError as exc:
                raise Refusal(
                    f"cannot read the link at {_quoted(str(current))}: {_os_error(exc)}"
                ) from exc
        elif stat.S_ISREG(found.st_mode):
            _feed(digest, f"file {mode:o}".encode())
            content = _file_digest(current)
            if content is None:
                raise Refusal(
                    f"cannot read the build input {_quoted(str(current))}, so no "
                    "snapshot can say whether it moved during the build"
                )
            _feed(digest, content)
        elif stat.S_ISDIR(found.st_mode):
            _feed(digest, b"directory")
            try:
                inside = sorted(
                    os.scandir(current), key=lambda entry: os.fsencode(entry.name)
                )
            except OSError as exc:
                raise Refusal(
                    f"cannot read the uninitialised submodule at "
                    f"{_quoted(str(current))}: {_os_error(exc)}"
                ) from exc
            todo.extend(
                (name + b"/" + os.fsencode(entry.name), Path(entry.path))
                for entry in reversed(inside)
            )
        else:
            _feed(digest, f"other {stat.S_IFMT(found.st_mode):o} {mode:o}".encode())
    return True, b"uninitialised" + digest.digest()


def _gitlink_state(path: Path) -> tuple[bool, bytes]:
    """A submodule's dirtiness, and its HEAD beside a hash of its own files.

    Its status text isn't enough: a file that was already dirty can
    change completely while its status line stands still, so the files
    themselves are hashed the way the outer tree's are, index bits and
    nested submodules included. A path with no ``.git`` of its own is
    uninitialised, because asking Git there would walk up and report
    the parent checkout instead. An empty one adds exactly that, but a
    populated one is an ordinary state for a checkout to be in -- a
    clone nobody initialised, with a stray file where the submodule
    would be -- and Git status says nothing about it, so what's there
    is hashed and counts as dirty rather than standing still across a
    complete change.
    """
    if not os.path.lexists(path / ".git"):
        return _uninitialised_state(path)
    top = _run_git(path, "rev-parse", "--show-toplevel")
    shown = os.fsdecode(top.stdout).strip()
    if top.returncode or os.path.realpath(shown) != os.path.realpath(path):
        raise Refusal(
            f"{_quoted(str(path))} carries a .git that doesn't name it as a "
            "checkout of its own, so no snapshot can say what it holds"
        )
    head = git(path, "rev-parse", "--verify", "HEAD^{commit}").strip()
    if not COMMIT.match(head):
        raise Refusal(f"the submodule at {_quoted(str(path))} has no commit to stamp")
    dirty, digest = _tree_state(path, None)
    return dirty, head.encode() + digest


def _tree_state(root: Path, paths: list[str] | None) -> tuple[bool, bytes]:
    """Whether ``paths`` (or the whole tree) are dirty, and their exact hash.

    Dirtiness doesn't trust ``git status`` alone. An input carrying
    assume-unchanged or skip-worktree is invisible to that status
    however its bytes change, as the launcher says before it rejects
    both bits, so a lowercase ``ls-files -v`` tag or an ``S`` counts as
    dirty here and the tag joins the hash. A submodule's own dirtiness
    counts too, for the same reason. Listed inputs have to name
    something: a path Git neither tracks nor sees -- one that never
    existed, an empty directory, ``.git/config`` -- would otherwise
    stamp as an input this snapshot never took, and an unreadable file
    refuses rather than hashing as a word that can't move. A tracked
    file deleted from the worktree still names its index entry, so
    ordinary dirt isn't refused by any of this.
    """
    wanted = list(paths) if paths is not None else ["."]
    dirty = bool(
        _git_bytes(root, "status", "--porcelain", "--untracked-files=all", "--", *wanted).strip()
    )
    index: dict[bytes, list[bytes]] = {}
    listed = _git_bytes(root, "ls-files", "-s", "-z", "--cached", "--", *wanted)
    for entry in listed.split(b"\0"):
        if not entry:
            continue
        meta, _, name = entry.partition(b"\t")
        index.setdefault(name, []).append(meta)
    tags: dict[bytes, bytes] = {}
    for entry in _git_bytes(root, "ls-files", "-v", "-z", "--cached", "--", *wanted).split(b"\0"):
        if len(entry) > 2:
            tags[entry[2:]] = entry[:1]
            if entry[:1].islower() or entry[:1] == b"S":
                dirty = True
    others = _git_bytes(
        root, "ls-files", "-z", "--others", "--exclude-standard", "--", *wanted
    )
    names = set(index) | {name for name in others.split(b"\0") if name}
    if paths is not None:
        for listed_path in paths:
            encoded = os.fsencode(listed_path)
            if not any(name == encoded or name.startswith(encoded + b"/") for name in names):
                raise Refusal(
                    f"the build input {_quoted(listed_path)} names nothing Git "
                    "tracks or sees in this checkout, so no snapshot can prove it"
                )
    digest = hashlib.sha256()
    for name in sorted(names):
        _feed(digest, name)
        _feed(digest, b"\n".join(sorted(index.get(name, []))))
        _feed(digest, tags.get(name, b""))
        path = root / os.fsdecode(name)
        try:
            found = path.lstat()
        except OSError:
            _feed(digest, b"missing")
            continue
        mode = stat.S_IMODE(found.st_mode)
        if stat.S_ISLNK(found.st_mode):
            _feed(digest, b"symlink")
            try:
                _feed(digest, os.fsencode(os.readlink(path)))
            except OSError as exc:
                raise Refusal(
                    f"cannot read the link at {_quoted(str(path))}: {_os_error(exc)}"
                ) from exc
        elif stat.S_ISREG(found.st_mode):
            _feed(digest, f"file {mode:o}".encode())
            content = _file_digest(path)
            if content is None:
                raise Refusal(
                    f"cannot read the build input {_quoted(str(path))}, so no "
                    "snapshot can say whether it moved during the build"
                )
            _feed(digest, content)
        elif stat.S_ISDIR(found.st_mode):
            _feed(digest, b"directory")
            sub_dirty, sub_state = _gitlink_state(path)
            dirty = dirty or sub_dirty
            _feed(digest, sub_state)
        else:
            # A FIFO or a device under the inputs isn't read, because
            # reading one is how a snapshot hangs; its kind is enough.
            _feed(digest, f"other {stat.S_IFMT(found.st_mode):o} {mode:o}".encode())
    return dirty, digest.digest()


def snapshot(root: Path, paths: list[str]) -> tuple[str, bool, str]:
    """HEAD, whether the inputs are dirty, and a hash of their exact state.

    The hash covers tracked and non-ignored untracked files under the
    inputs, so an edit that keeps the same `git status` shape still
    moves the snapshot. It also covers what the old hash couldn't see:
    the index entry and its bits beside each name, so staging an edit
    or marking one assume-unchanged moves it even when the worktree
    bytes stand still; the kind and mode of each path, so a symlink, a
    deleted file, an empty file and a chmod don't spell one another; a
    submodule's HEAD and its own files; and the input table itself,
    since a table edited mid-build describes inputs this snapshot never
    took. Ignored files stay outside it, because Git already calls them
    nobody's inputs. Names travel as bytes, so an input that isn't
    UTF-8 is hashed rather than crashing the build.
    """
    head = git(root, "rev-parse", "--verify", "HEAD^{commit}").strip()
    if not COMMIT.match(head):
        raise Refusal(f"HEAD is not a commit this script can stamp: {head!r}")
    dirty, tree = _tree_state(root, paths)
    digest = hashlib.sha256()
    _feed(digest, b"input table")
    table = _file_digest(root / INPUTS)
    if table is None:
        raise Refusal(f"cannot read the input table {_quoted(str(root / INPUTS))}")
    _feed(digest, table)
    _feed(digest, tree)
    return head, dirty, digest.hexdigest()


# --- stamps ---------------------------------------------------------------


def _stamp_path(binary: Path) -> Path:
    return binary.with_name(binary.name + ".provenance")


@dataclass
class _Stamp:
    binary: Path
    target: Path
    sha256: str = ""
    staged: Path | None = None
    # Chosen before anything is staged, because a signal can land
    # inside mkstemp or just after it returns, before the name it made
    # reaches this record. The token in the staging name is what lets
    # cleanup find that file in the directory anyway.
    token: str = field(default_factory=lambda: secrets.token_hex(8))

    @property
    def staging_prefix(self) -> str:
        return f".{self.target.name}.{self.token}."


def _staging_left(item: _Stamp) -> list[Path]:
    try:
        entries = list(os.scandir(item.target.parent))
    except OSError:
        return []
    return [
        Path(entry.path)
        for entry in entries
        if entry.name.startswith(item.staging_prefix) and entry.name.endswith(".tmp")
    ]


def _clear_stamps(stamps: Sequence[_Stamp]) -> list[Path]:
    """Remove every stamp and staging file; answer what wouldn't go.

    Staging files are found by this run's token in the directory as
    well as by the name the record remembers, since a signal inside
    mkstemp leaves a file nobody recorded. A directory where a stamp
    belongs won't unlink, and saying so is the honest half of a
    cleanup: the caller names what remains instead of claiming
    nothing does. A stamp under a plain file simply isn't there.
    """
    left: list[Path] = []
    for item in stamps:
        paths = [item.target, *_staging_left(item)]
        if item.staged is not None and item.staged not in paths:
            paths.append(item.staged)
        for path in paths:
            try:
                path.unlink()
            except (FileNotFoundError, NotADirectoryError):
                pass
            except OSError:
                if path not in left:
                    left.append(path)
        item.staged = None
    return left


def _left_note(left: Sequence[Path]) -> str:
    if not left:
        return ""
    names = ", ".join(_quoted(str(path)) for path in left)
    return f"; these stamp files wouldn't remove and stay: {names}"


def _judge_binary(binary: Path) -> str:
    """A binary's SHA-256, when it's one executable file this run can stamp.

    A symlink refuses, because the reader hashes the executable it
    runs and a stamp beside a link would describe whatever the link
    happens to name later, and a file nobody can execute isn't the
    binary Cargo or a cache just produced either. Cargo, the adapter
    cache and the test runner all arrive with executable regular files.
    """
    try:
        found = binary.lstat()
    except OSError as exc:
        raise Refusal(f"there's no binary at {_quoted(str(binary))} to stamp: {_os_error(exc)}") from exc
    if not stat.S_ISREG(found.st_mode):
        raise Refusal(
            f"{_quoted(str(binary))} isn't a regular file, so no stamp can "
            "describe the bytes a runner would execute"
        )
    if not stat.S_IMODE(found.st_mode) & 0o111:
        raise Refusal(
            f"{_quoted(str(binary))} isn't executable, so it isn't a binary "
            "this build produced"
        )
    digest = _file_digest(binary)
    if digest is None:
        raise Refusal(f"cannot read {_quoted(str(binary))} to hash it for its stamp")
    return digest.hex()


def _stage(item: _Stamp, head: str, dirty: bool) -> None:
    """Write one stamp complete beside its binary, not yet published.

    The staging name comes from mkstemp rather than the process id,
    because a predictable name is one a symlink can be planted on,
    and the old write followed that link out of the target directory.
    This run's token rides in the prefix so cleanup can find the file
    even when a signal kept its name from being recorded.
    """
    text = (
        f"binary_sha256={item.sha256}\n"
        f"git_head={head}\n"
        f"dirty={'1' if dirty else '0'}\n"
    ).encode()
    fd, name = tempfile.mkstemp(
        dir=item.target.parent, prefix=item.staging_prefix, suffix=".tmp"
    )
    item.staged = Path(name)
    try:
        os.fchmod(fd, 0o644)
        view = memoryview(text)
        while view:
            view = view[os.write(fd, view) :]
    finally:
        os.close(fd)


def stamp(binary: Path, head: str, dirty: bool) -> Path:
    """Write the hash-bound stamp beside `binary`, atomically."""
    item = _Stamp(binary=binary, target=_stamp_path(binary), sha256=_judge_binary(binary))
    try:
        _stage(item, head, dirty)
        assert item.staged is not None
        item.staged.replace(item.target)
        item.staged = None
    except BaseException as exc:
        left = _clear_stamps([item])
        if isinstance(exc, OSError):
            raise Refusal(
                f"cannot stamp {_quoted(str(binary))}: {_os_error(exc)}{_left_note(left)}"
            ) from exc
        raise
    return item.target


def _publish(
    groups: Sequence[tuple[bool, list[_Stamp]]],
    head: str,
    verify: Callable[[], str | None],
    proved: Callable[[], None] | None = None,
) -> None:
    """Stamp every binary or none of them, then prove the window held.

    Each binary is judged and hashed first and every stamp is staged
    complete before the first rename, so a missing binary in the last
    package can't leave the earlier packages stamped. Renames still
    aren't one atomic step, so a failure or an interrupt between them
    removes the stamps that landed; a crash between renames can leave
    a partial set, each stamp in it believed for its own binary, which
    the issue records instead of claiming a transaction the filesystem
    doesn't offer. The binaries are re-hashed before ``verify`` takes
    the final snapshot, and the snapshot comes last on purpose: an
    input edited during seconds of rehashing then still refuses, while
    a binary whose bytes move after its rehash is the half the reader's
    hash already refuses. ``proved`` runs as the last step, so a signal
    before it finds stamps cleanup may still remove and a signal after
    it finds stamps the report can honestly call proved.
    """
    stamps = [item for _dirty, items in groups for item in items]
    try:
        for item in stamps:
            item.sha256 = _judge_binary(item.binary)
        for dirty, items in groups:
            for item in items:
                _stage(item, head, dirty)
        for item in stamps:
            assert item.staged is not None
            item.staged.replace(item.target)
            item.staged = None
        for item in stamps:
            if _judge_binary(item.binary) != item.sha256:
                raise Refusal(
                    f"{_quoted(str(item.binary))} changed while its stamp was "
                    "landing, so the stamp wouldn't describe its bytes; "
                    "nothing stamped, run the build again"
                )
        problem = verify()
        if problem is not None:
            raise Refusal(problem)
    except BaseException as exc:
        left = _clear_stamps(stamps)
        if isinstance(exc, Refusal):
            if left:
                raise Refusal(f"{exc}{_left_note(left)}") from exc
        elif isinstance(exc, OSError):
            # A directory where a stamp belongs, a target that vanished,
            # a full disk: a named refusal, not a bare traceback out of
            # a helper whose callers handle Refusal.
            raise Refusal(
                f"cannot land the stamps: {_os_error(exc)}{_left_note(left)}"
            ) from exc
        raise
    if proved is not None:
        proved()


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


_MOVED = (
    "HEAD or the build's inputs moved during the build, so it has no single "
    "honest revision; nothing stamped, run the build again"
)


def stamp_after_build(
    root: Path, package: str, binaries: Sequence[Path], before: tuple[str, bool, str]
) -> list[Path]:
    """Stamp binaries this checkout has just earned, if nothing moved meanwhile.

    The caller must have just had Cargo build these binaries, or have
    proven them against the checkout's current inputs some other way (a
    content-keyed cache entry whose key names the current Git objects and
    whose bytes hash as recorded, say). This helper can't tell a stale
    binary from a fresh one on its own. What it does prove is that HEAD
    and the package's inputs are exactly what ``before`` saw, through a
    final check after the stamps land, so the commit and dirty flag it
    writes describe the whole window. A moved snapshot removes every
    stamp beside these binaries and refuses, since a build that raced
    an edit has no single honest revision and an older stamp must not
    survive to be believed. Anything else that keeps the helper from
    publishing does the same, so no caller has to remember the clear.
    """
    stamps = [_Stamp(binary=Path(b), target=_stamp_path(Path(b))) for b in binaries]
    try:
        # Two spellings of one binary are one binary: the real path
        # judges them, since stamping it twice would answer two paths
        # for one stamp.
        if len({os.path.realpath(item.target) for item in stamps}) != len(stamps):
            raise Refusal("one binary was named twice for stamping")
        if not stamps:
            raise Refusal(f"no binaries arrived to stamp for {package}")
        after = package_snapshot(root, package)
        if after is None or after != before:
            raise Refusal(_MOVED)
    except BaseException as exc:
        # The guard covers the whole pre-publish section, because a
        # refusal from the snapshot itself -- Git that couldn't start
        # one spawn past head_commit, an input that can't be read --
        # used to travel straight out with a hash-matching older stamp
        # still in place, and the duplicate check deserves no less.
        # _publish already clears on anything for the final snapshot,
        # so this keeps its shape: a refusal names anything that
        # wouldn't go, and an interrupt stays an interrupt.
        left = _clear_stamps(stamps)
        if isinstance(exc, Refusal) and left:
            raise Refusal(f"{exc}{_left_note(left)}") from exc
        raise
    head, dirty, _digest = after

    def verify() -> str | None:
        return None if package_snapshot(root, package) == before else _MOVED

    _publish([(dirty, stamps)], head, verify)
    return [item.target for item in stamps]


@dataclass
class _Run:
    """What the interrupt report needs, shared with the work itself."""

    as_json: bool = False
    document_started: bool = False
    # Every stamp this run may have touched, candidates included, so the
    # interrupt report can read the directory rather than a flag.
    stamps: list[_Stamp] = field(default_factory=list)
    # Set before the clearing starts, because anything after it may have
    # changed a stamp however early the signal lands.
    clear_started: bool = False
    # The stamps the final snapshot proved, set in one assignment after
    # that snapshot, or None while nothing has been proved.
    proved: list[_Stamp] | None = None
    # Where a stamp this run owns can stand, remembered so the run can
    # scan that directory again rather than trusting the scan it took
    # before Cargo ran.
    target_dir: Path | None = None
    profile: str = ""
    names: list[str] = field(default_factory=list)


@dataclass
class _Built:
    head: str
    profile: str
    packages: list[tuple[str, bool, list[_Stamp]]]


def _absolute_from_caller(value: str) -> str:
    """``value`` made absolute from where the caller stands.

    Only the directory resolves. The last name stays as the caller
    spelled it, because following that link turns a rustup proxy named
    cargo into rustup itself, which is a different program.
    """
    path = Path(value)
    if path.is_absolute():
        return value
    return str((Path.cwd() / path.parent).resolve() / path.name)


def _search_entries(environment: dict[str, str]) -> list[str]:
    """PATH with every entry frozen to the directory the caller meant."""
    raw = environment.get("PATH", os.defpath)
    entries: list[str] = []
    for entry in raw.split(os.pathsep):
        if not entry:
            entries.append(str(Path.cwd()))
        elif Path(entry).is_absolute():
            entries.append(entry)
        else:
            entries.append(str((Path.cwd() / entry).resolve()))
    return entries


def _command_path(named: str, label: str, entries: Sequence[str]) -> str:
    """One executable the caller named, absolute and judged where it stands."""
    if "/" in named:
        path = Path(_absolute_from_caller(named))
        if not path.is_file() or not os.access(path, os.X_OK):
            raise Refusal(f"{label} names {_quoted(named)}, which isn't an executable file")
        return str(path)
    for entry in entries:
        candidate = Path(entry) / named
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    raise Refusal(f"{label} names {_quoted(named)}, which isn't on PATH")


def _cargo_command(entries: Sequence[str] | None = None) -> str:
    """The Cargo this run will spawn, judged before anything is cleared.

    ``CARGO`` stays the caller's to name, as the test fixtures do, but
    an empty or missing one is a bad line rather than a build that has
    already taken the old stamps with it. A bare name is searched in
    the caller's PATH with its relative entries frozen first, since
    Cargo runs from the filesystem root below and a judge that says yes
    to ``./cargo`` there has promised a spawn that can't happen.
    """
    named = os.environ.get("CARGO", "cargo")
    if not named:
        raise Refusal("CARGO is empty, so there's no Cargo to build with")
    return _command_path(named, "CARGO", _search_entries(dict(os.environ)) if entries is None else entries)


# The compiler and its wrappers, in the plain and Cargo-config spellings.
# Cargo executes these itself, so a missing one refuses before the old
# stamps go, the way a missing Cargo does.
_COMPILER_ENV = (
    "RUSTC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
)
# Names that carry a directory rather than a program.
_HOME_ENV = ("CARGO_HOME", "RUSTUP_HOME", "HOME", "TMPDIR")
# Programs a build script may reach for. Their relative spellings freeze
# too, but nothing judges them here: this build may never need one, and
# some carry arguments a judge would only misread.
_LOOSE_COMMAND_ENV = ("RUSTDOC", "CARGO_BUILD_RUSTDOC", "CC", "CXX", "AR", "RANLIB")


def _toolchain_environment() -> tuple[str, dict[str, str]]:
    """Cargo, and the environment it may build this checkout with.

    Changing directory to the filesystem root is what keeps a consumer's
    Cargo config out, and it also strands everything the caller named
    relatively, so the compiler, its wrappers, the homes and PATH itself
    freeze to absolute paths first, the way the launcher freezes an
    explicit RUSTC. Empty values are absence rather than a choice. The
    Git pointers go, the inherited target settings go, and the
    provenance names this script owns are blanked, because this build
    names the revision itself and an embedded one can only contradict
    the stamp. For an owned name blanking takes the spelling a build
    script reads and the one the binary reads for itself. A name this
    script hasn't listed gets less than that, and it's worth saying
    plainly here, beside the sweep someone would extend: an inherited
    name carrying one of the known suffixes is blanked too, but an
    unlisted name isn't added, so an unforced `[env]` entry can fill
    in an absent one, and a novel suffix stands exactly as the caller
    set it. A census test holds the owned list against three literal
    shapes under `rs/`; review, not this function, owns a package
    that spells its provenance some other way. A config that forces
    even an owned name past the environment still wins. Outranking it
    from the command line would take a dotted `--config env.NAME.value`
    for every owned name, and Cargo won't merge that form with a plain
    string `[env]` entry, so a home the blanking handles gracefully
    would become a merge error instead; a `build.rustc` or a wrapper
    in that home can lie regardless, which is why a forced commit
    stays a trusted-toolchain residual while an unforced entry for an
    owned name doesn't.
    """
    environment = _git_environment()
    entries = _search_entries(environment)
    if "PATH" in environment:
        environment["PATH"] = os.pathsep.join(entries)
    cargo = _cargo_command(entries)
    environment["CARGO"] = cargo
    for name in _CARGO_ENV_DROPPED:
        environment.pop(name, None)
    for name in list(environment):
        if name.endswith(_PROVENANCE_SUFFIXES):
            environment[name] = ""
    for name in _PROVENANCE_ENV:
        environment[name] = ""
    for name in _COMPILER_ENV:
        value = environment.get(name)
        if value is None:
            continue
        if not value:
            del environment[name]
        else:
            environment[name] = _command_path(value, name, entries)
    for name in _HOME_ENV:
        value = environment.get(name)
        if value is None:
            continue
        if not value:
            del environment[name]
        elif value:
            environment[name] = _absolute_from_caller(value)
    for name, value in list(environment.items()):
        loose = name in _LOOSE_COMMAND_ENV or (
            name.startswith("CARGO_TARGET_") and name.endswith(("_LINKER", "_AR", "_RUNNER"))
        )
        if loose and value and "/" in value and " " not in value:
            environment[name] = _absolute_from_caller(value)
    return cargo, environment


def _check_target(root: Path, target_dir: Path, paths: Sequence[str]) -> None:
    """The target directory can't sit inside the inputs, or hold them.

    Cargo writes there throughout the build, so a target under an
    input makes every build race itself, and an input under the
    target is a directory Cargo may replace. The default ``rs/target``
    is neither, which is why this only bites a named directory.
    """
    target = target_dir.resolve()
    for path in paths:
        source = (root / path).resolve()
        if target == source or source in target.parents or target in source.parents:
            raise Refusal(
                f"the target directory {_quoted(str(target_dir))} overlaps the "
                f"build input {_quoted(path)}, so Cargo would write into what "
                "the snapshot is proving; name another directory"
            )
    if target == root.resolve():
        raise Refusal("the target directory is the checkout itself; name another directory")
    if os.path.lexists(target_dir) and not target_dir.is_dir():
        raise Refusal(
            f"the target directory {_quoted(str(target_dir))} isn't a directory; "
            "name another directory"
        )
    # Cargo writing inside .git would put build output where Git keeps
    # the checkout itself, and a linked worktree's Git directory isn't
    # even under the root, so Git names both places.
    git_dirs = [root.resolve() / ".git"]
    for args in (("rev-parse", "--absolute-git-dir"),
                 ("rev-parse", "--path-format=absolute", "--git-common-dir")):
        result = _run_git(root, *args)
        named = os.fsdecode(result.stdout).strip()
        if result.returncode == 0 and named:
            git_dirs.append(Path(named).resolve())
    if any(target == place or place in target.parents for place in git_dirs):
        raise Refusal(
            f"the target directory {_quoted(str(target_dir))} is inside this "
            "checkout's Git directory; name another directory"
        )


@dataclass(frozen=True)
class _Artifact:
    """One binary Cargo says it built, in the terms that identify it."""

    manifest_path: str
    name: str
    executable: str


def _run_cargo(command: list[str], environment: dict[str, str]) -> tuple[int, list[_Artifact]]:
    """Run Cargo and read its artifact messages, diagnostics to stderr.

    Cargo discovers configuration by walking up from its own working
    directory, not from --manifest-path, and this checkout is often
    nested in a consumer whose .cargo config asks for another linker
    or target. It runs from the filesystem root for exactly that
    reason, the way the launcher runs it, while its progress stays on
    stderr where Cargo always put it. Only the message stream moves:
    rendered compiler diagnostics join stderr, a line that isn't a
    message goes there verbatim, and stdout stays this script's own
    in either shape. An interrupt kills Cargo rather than leaving it
    building behind a report that says nothing was stamped, and so
    does an ``OSError`` reading its stdout, which answers as a named
    refusal rather than a bare errno. Cleanup isn't this function's:
    the caller owns the stamps, so a failure here reaches it as
    a refusal, a remaining ``OSError`` or the interrupt itself.
    """
    try:
        child = subprocess.Popen(
            command, cwd="/", env=environment, stdout=subprocess.PIPE
        )
    except OSError as exc:
        raise Refusal(f"cannot run Cargo {_quoted(command[0])}: {_os_error(exc)}") from exc
    artifacts: list[_Artifact] = []
    assert child.stdout is not None
    try:
        for raw in child.stdout:
            try:
                message: object = json.loads(raw.decode("utf-8", "surrogateescape"))
            except ValueError:
                _stderr(os.fsdecode(raw))
                continue
            if not isinstance(message, dict):
                _stderr(os.fsdecode(raw))
                continue
            if message.get("reason") == "compiler-message":
                compiler = message.get("message")
                if isinstance(compiler, dict) and isinstance(compiler.get("rendered"), str):
                    _stderr(compiler["rendered"])
                continue
            if message.get("reason") != "compiler-artifact":
                continue
            target = message.get("target")
            profile = message.get("profile")
            executable = message.get("executable")
            manifest = message.get("manifest_path")
            if not (
                isinstance(target, dict)
                and isinstance(profile, dict)
                and isinstance(executable, str)
                and isinstance(manifest, str)
                and isinstance(target.get("name"), str)
                and target.get("kind") == ["bin"]
                and profile.get("test") is False
            ):
                continue
            artifacts.append(
                _Artifact(manifest_path=manifest, name=target["name"], executable=executable)
            )
    except OSError as exc:
        child.kill()
        child.wait()
        raise Refusal(f"cannot read Cargo's output: {_os_error(exc)}") from exc
    except BaseException:
        child.kill()
        child.wait()
        raise
    return child.wait(), artifacts


def _candidate_stamps(target_dir: Path, profile: str, names: Sequence[str]) -> list[_Stamp]:
    """Every place a stamp this run owns can stand, as the directory is now.

    Cargo puts a profile directly under the target directory, or under
    a target triple when a config asks for one, and this run doesn't
    know which until Cargo answers. The old stamps in both shapes go
    before the build, so a failed or diverted build can't leave one
    standing beside a stale binary in the place nobody looked. Those
    two shapes, this profile and these names are the whole claim: the
    reader believes a hash-matching stamp anywhere, but a debug stamp,
    another package's stamp, one under ``deps/`` and one some earlier
    run left at a depth Cargo doesn't use aren't this run's to remove,
    and a reported binary is held to the same shapes so the run never
    publishes somewhere its own cleanup wouldn't look. The scan also
    ages, since another writer can plant a stamp while the snapshots
    hash the inputs and Cargo can create a triple mid-build, so every
    clear takes it again: before the old stamps go, when Cargo can't
    start or its output can't be read, after Cargo ends, before the
    publish and the final snapshot, and in the interrupt report.
    """
    places = [target_dir / profile]
    try:
        entries = sorted(os.scandir(target_dir), key=lambda entry: entry.name)
    except OSError:
        entries = []
    for entry in entries:
        try:
            if entry.is_dir():
                places.append(Path(entry.path) / profile)
        except OSError:
            continue
    stamps: list[_Stamp] = []
    seen: set[str] = set()
    for place in places:
        for name in names:
            binary = place / name
            # One stamp through a symlinked triple is one stamp. Two
            # records for it would let a cleanup of everything unproved
            # take the proved file with it.
            where = os.path.realpath(_stamp_path(binary))
            if where not in seen:
                seen.add(where)
                stamps.append(_Stamp(binary=binary, target=_stamp_path(binary)))
    return stamps


def _rescan(run: _Run) -> None:
    """Add the owned stamps the directory holds now to what the run tracks.

    A scan can't name a triple that didn't exist when it ran, whether
    a writer planted one during the snapshots or Cargo created one
    mid-build, and an interrupt discards the artifact list that would
    have named the second kind. Records the run already has keep
    their spelling and their staging token; only a place it hasn't seen
    joins, judged by real path the way ``_tracked`` judges one.
    """
    if run.target_dir is None:
        return
    known = {os.path.realpath(item.target) for item in run.stamps}
    for item in _candidate_stamps(run.target_dir, run.profile, run.names):
        if os.path.realpath(item.target) not in known:
            run.stamps.append(item)


def _clear_owned(run: _Run, keep: Sequence[_Stamp] = ()) -> list[Path]:
    """Re-scan, then remove every owned stamp except ``keep``.

    ``keep`` is judged by real path rather than by record, for the
    reason the candidate scan is: one stamp reached through an alias
    is still the stamp the final snapshot proved.
    """
    _rescan(run)
    kept = {os.path.realpath(item.target) for item in keep}
    return _clear_stamps(
        [item for item in run.stamps if os.path.realpath(item.target) not in kept]
    )


def _tracked(run: _Run, binary: Path) -> _Stamp:
    """The run's record for ``binary``, made now if it wasn't a candidate."""
    wanted = os.path.realpath(_stamp_path(binary))
    for item in run.stamps:
        if os.path.realpath(item.target) == wanted:
            item.binary = binary
            item.target = _stamp_path(binary)
            return item
    item = _Stamp(binary=binary, target=_stamp_path(binary))
    run.stamps.append(item)
    return item


def _reported_binaries(
    root: Path,
    target_dir: Path,
    profile: str,
    packages: Sequence[str],
    table: dict[str, tuple[list[str], list[str]]],
    artifacts: Sequence[_Artifact],
    run: _Run,
) -> list[tuple[str, list[_Stamp]]]:
    """The binaries Cargo reported, one for every name the table wants.

    This is what makes a diverted build stamp the fresh binary instead
    of a stale one: the script doesn't look anywhere at all, it asks.
    The case-timing runner already reads these messages before it
    calls the helper here. A name Cargo didn't report exactly once, a
    manifest that isn't this package's, and an executable outside the
    two places Cargo puts a profile all refuse, because each one means
    there's no binary this build can honestly name. The place is judged
    on the real path, so ``target/a/b/release/tool``, a binary directly
    in a target directory that happens to be named ``release`` and a
    triple that's a link out of the target aren't shapes this run owns,
    however they were spelled.
    """
    target = Path(os.path.realpath(target_dir))
    groups: list[tuple[str, list[_Stamp]]] = []
    for package in packages:
        manifest = os.path.realpath(root / "rs" / package / "Cargo.toml")
        items: list[_Stamp] = []
        for name in table[package][0]:
            found = [
                artifact
                for artifact in artifacts
                if artifact.name == name
                and os.path.realpath(artifact.manifest_path) == manifest
            ]
            if len(found) != 1:
                raise Refusal(
                    f"Cargo reported {len(found)} {name} binaries for {package}, "
                    "so there's no one binary this build can stamp; nothing stamped"
                )
            binary = Path(found[0].executable)
            place = Path(os.path.realpath(binary.parent))
            if (
                not binary.is_absolute()
                or binary.name != name
                or place != target / profile
                and not (place.name == profile and place.parent.parent == target)
            ):
                raise Refusal(
                    f"Cargo reported {_quoted(found[0].executable)} for {name}, "
                    f"which isn't a {profile} binary inside the target directory "
                    "this build named; nothing stamped"
                )
            items.append(_tracked(run, binary))
        groups.append((package, items))
    return groups


def _build(
    root: Path, packages: list[str], debug: bool, target_dir: Path, run: _Run
) -> _Built:
    if not packages:
        raise Refusal("no package was named to build")
    if len(set(packages)) != len(packages):
        raise Refusal("one package was named twice; a build stamps each binary once")
    table = read_inputs(root)
    unknown = [package for package in packages if package not in table]
    if unknown:
        raise Refusal(
            f"no input table entry for {', '.join(unknown)}; "
            f"known packages: {', '.join(sorted(table))}"
        )
    cargo, environment = _toolchain_environment()
    paths = sorted({path for package in packages for path in table[package][1]})
    _check_target(root, target_dir, paths)
    profile = "debug" if debug else "release"
    names = [name for package in packages for name in table[package][0]]
    run.target_dir, run.profile, run.names = target_dir, profile, names
    run.stamps = _candidate_stamps(target_dir, profile, names)
    # The snapshots come before the old stamps go, so a checkout Git
    # can't read refuses without taking provenance with it. Each
    # package keeps its own, because dirtiness is per package and a
    # later snapshot nobody compares is how an edit after the whole
    # check used to reach a stamp.
    before = {package: snapshot(root, table[package][1]) for package in packages}
    run.clear_started = True
    # Re-scan here too. The candidate scan is older than however long
    # hashing the inputs took, so a sibling planted during the
    # snapshots, in a triple that didn't exist at scan time, would
    # otherwise stay believable for the build -- or survive a clear
    # refusal unnamed beside the stamp that wouldn't go.
    left = _clear_owned(run)
    if left:
        raise Refusal(
            "an old stamp wouldn't remove, so nothing here can prove the "
            f"build replaces it{_left_note(left)}"
        )
    try:
        colour = os.isatty(2)
    except OSError:
        colour = False
    command = [
        cargo, "build", "--locked",
        "--manifest-path", str(root / "rs/Cargo.toml"),
        "--target-dir", str(target_dir), "--bins",
        "--message-format",
        "json-diagnostic-rendered-ansi" if colour else "json",
    ]
    if not debug:
        command.append("--release")
    for package in packages:
        command += ["--package", package]
    try:
        status, artifacts = _run_cargo(command, environment)
    except Refusal as exc:
        # Cargo couldn't start, or its stdout couldn't be read. The
        # second window is as long as a build, and neither ending is
        # a clear of its own, so a sibling planted after the pre-build
        # clear would stand unmentioned behind the exit-1 promise
        # unless this handler rescans the way a Cargo failure does.
        left = _clear_owned(run)
        raise Refusal(f"{exc}{_left_note(left)}") from exc
    except OSError as exc:
        # What's left here is waiting for the child itself. It gets
        # the same rescan, for the same reason.
        left = _clear_owned(run)
        raise Refusal(
            f"cannot finish running Cargo: {_os_error(exc)}{_left_note(left)}"
        ) from exc
    # The directory as it stands now, not as it stood before the build:
    # Cargo may have created a triple, and a build script, a concurrent
    # build or any other writer may have planted a stamp in one. A stamp
    # beside a reported binary is this run's to remove however the
    # build ended, including one at a depth the reported shapes refuse.
    _rescan(run)
    target = Path(os.path.realpath(target_dir))
    for artifact in artifacts:
        binary = Path(artifact.executable)
        if (
            artifact.name in names
            and binary.is_absolute()
            and (target in Path(os.path.realpath(binary.parent)).parents
                 or target == Path(os.path.realpath(binary.parent)))
        ):
            _tracked(run, binary)
    if status:
        left = _clear_owned(run)
        ending = f"was ended by signal {-status}" if status < 0 else f"failed with status {status}"
        raise Refusal(f"cargo build {ending}; nothing stamped{_left_note(left)}")
    try:
        groups = _reported_binaries(root, target_dir, profile, packages, table, artifacts, run)
        after = {package: snapshot(root, table[package][1]) for package in packages}
        if after != before:
            raise Refusal(_MOVED)
    except Refusal as exc:
        left = _clear_owned(run)
        raise Refusal(f"{exc}{_left_note(left)}") from exc
    head = before[packages[0]][0]
    built = [(package, before[package][1], items) for package, items in groups]
    proved_items = [item for _p, _d, items in built for item in items]
    # A sibling stamp planted during the build doesn't survive a
    # success either, and one that won't go stops the publish rather
    # than riding along beside the stamps this run proved.
    left = _clear_owned(run, proved_items)
    if left:
        rest = _clear_owned(run)
        raise Refusal(
            "a stamp this run owns wouldn't remove, so nothing here can "
            f"prove the build replaces it{_left_note(rest or left)}"
        )

    def verify() -> str | None:
        # Scan and clear before the snapshot, so the snapshot still
        # comes last and a stamp planted while the binaries re-hashed
        # doesn't survive. One planted during the snapshot itself is
        # the writer window the issue records.
        planted = _clear_owned(run, proved_items)
        if planted:
            return (
                "a stamp this run owns wouldn't remove, so the stamps "
                f"can't stand alone{_left_note(planted)}"
            )
        now = {package: snapshot(root, table[package][1]) for package in packages}
        return None if now == before else _MOVED

    def proved() -> None:
        run.proved = proved_items

    try:
        _publish([(dirty, items) for _p, dirty, items in built], head, verify, proved)
    except Refusal as exc:
        # The publish removed its own stamps; a sibling that arrived
        # while it worked is this run's as well, and the refusal names
        # anything that wouldn't go.
        left = [path for path in _clear_owned(run) if str(path) not in str(exc)]
        if left:
            raise Refusal(f"{exc}{_left_note(left)}") from exc
        raise
    return _Built(head=head, profile=profile, packages=built)


def build(root: Path, packages: list[str], debug: bool, target_dir: Path) -> list[Path]:
    """Build ``packages`` with Cargo and stamp every binary, or none."""
    root = root.resolve()
    if not target_dir.is_absolute():
        target_dir = (Path.cwd() / target_dir).resolve()
    built = _build(root, packages, debug, target_dir, _Run())
    return [item.target for _p, _d, items in built.packages for item in items]


_EXITS = (
    "Exit 0 means Cargo built every package and every binary carries a\n"
    "stamp for the commit and dirtiness the snapshots proved. A build that\n"
    "can't be stamped honestly is exit 1 -- Cargo failed, HEAD or an input\n"
    "moved, a binary is missing or isn't a regular file. On such a failure,\n"
    "once the snapshots pass, the stamps this run owns are removed, the old\n"
    "ones included, with any that wouldn't go named: that's the named\n"
    "binaries in this profile, in the two places Cargo puts them, scanned\n"
    "again before the old stamps go, when Cargo can't start or its\n"
    "output can't be read, and after Cargo ends, while another\n"
    "profile's, another package's and a stamp under deps/ aren't this run's\n"
    "to remove. A check that fails earlier keeps the old stamps. A bad\n"
    "command line is exit 2 and does no work, and a stdout that can't be\n"
    "written is exit 2 as well. An interrupt is 130: stamps this run hadn't\n"
    "proved are removed again, while an interrupt while the proved result\n"
    "is being printed leaves those stamps and says so. Cargo's own output\n"
    "goes to stderr either way, and with --json stdout carries one\n"
    "build-stamped/v1 document, or one build-stamped-error/v1 document\n"
    "carrying the same words stderr got; only the exact flag before --\n"
    "earns that document for a line the parser refuses itself."
)


def _formatter(prog: str) -> argparse.RawDescriptionHelpFormatter:
    return argparse.RawDescriptionHelpFormatter(prog, max_help_position=40, width=100)


def _report(run: _Run, message: str, exit_code: int) -> int:
    full = _refusal_text(f"{PROG}: {message}")
    _stderr(f"{full}\n")
    if run.as_json and not run.document_started:
        run.document_started = True
        if not _error_document(full, exit_code):
            # Output that can't be written owns an ordinary refusal, but
            # it doesn't rename an interrupt: 130 is what the caller did,
            # and stderr already carries the words.
            return 130 if exit_code == 130 else 2
    return exit_code


def _interrupt_state(run: _Run) -> str:
    """What the stamp directories actually hold, after an interrupt.

    A flag set once work finishes can't answer this, since the signal
    can land at the end of the clear or halfway through it, so the only
    flag consulted is the one set before any stamp could change. Past
    it, unproved stamps and staging files come out again here and the
    directory says what remains; proved ones stay, because the final
    snapshot already earned them and only the printing was interrupted.
    The directory is scanned again first either way, since the signal
    can land after Cargo created a triple and reported a binary there,
    which is exactly the list an interrupt discards.
    """
    if run.proved is not None:
        unproved = _left_note(_clear_owned(run, run.proved))
        here = [item.target for item in run.proved if os.path.lexists(item.target)]
        gone = [item.target for item in run.proved if not os.path.lexists(item.target)]
        if here and not gone:
            names = ", ".join(_quoted(str(path)) for path in here)
            return (
                "interrupted after the stamps were proved, while the result "
                f"was being printed; these proved stamps remain: {names}{unproved}"
            )
        if here:
            names = ", ".join(_quoted(str(path)) for path in here)
            missing = ", ".join(_quoted(str(path)) for path in gone)
            return (
                "interrupted after the stamps were proved; these proved "
                f"stamps remain: {names}; these no longer do: {missing}{unproved}"
            )
        return (
            "interrupted after the stamps were proved, and none of them "
            f"is in the directory any more{unproved}"
        )
    if not run.clear_started:
        return (
            "interrupted before any stamp could change, so nothing was "
            "built and no stamp changed"
        )
    left = _clear_owned(run)
    for item in run.stamps:
        for path in [item.target, *_staging_left(item)]:
            if os.path.lexists(path) and path not in left:
                left.append(path)
    if left:
        names = ", ".join(_quoted(str(path)) for path in left)
        return f"interrupted; these stamp files remain and weren't proven: {names}"
    return "interrupted; no stamp this run owns remains"


def main(argv: Sequence[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    run = _Run(as_json=_json_in_argv(words))
    try:
        return _main(words, run)
    except KeyboardInterrupt:
        try:
            return _report(run, _interrupt_state(run), 130)
        except KeyboardInterrupt:
            # A second signal while the first is being reported is a
            # stated residual: the exit stays honest, the words may not
            # have landed.
            return 130

def _main(words: list[str], run: _Run) -> int:
    parser = _Parser(
        prog=PROG,
        allow_abbrev=False,
        description=(
            "Build Rust packages with Cargo, so Cargo judges freshness for "
            "itself, and then leave a hash-bound provenance stamp beside "
            "each binary. HEAD and each package's inputs are snapshotted "
            "around the build, and a build that raced an edit the "
            "snapshots can see stamps nothing, since it has no single "
            "honest revision; an edit reverted between two snapshots "
            "isn't one they can see."
        ),
        epilog=_EXITS + "\n\nExamples:\n"
        "  python3 scripts/build_stamped.py merge-queue\n"
        "  python3 scripts/build_stamped.py dagrun tick-hub --debug\n"
        "  python3 scripts/build_stamped.py --json merge-queue "
        "--target-dir /somewhere/target\n\n"
        "CARGO names the Cargo to run. An inherited target setting and\n"
        "another tree's Git pointers don't reach it. The provenance names\n"
        "this script owns arrive blank in the spelling a build script\n"
        "reads and the one the binary reads for itself, but a forced [env]\n"
        "entry in the caller's Cargo home still wins, and a name this\n"
        "script hasn't listed carries no such promise. The binaries\n"
        "stamped are the ones Cargo reports building, wherever its\n"
        "configuration put them.\n"
        "There's no adv or -C here: one build in this checkout doesn't\n"
        "need a tier, and --target-dir is the one other place it can name.\n",
        formatter_class=_formatter,
    )
    parser.words = words
    parser.add_argument(
        "--json", action=_OnceFlag,
        help="print one build-stamped/v1 document naming the commit, "
             "each package's dirtiness and every binary's stamp; "
             "Cargo's own output goes to stderr",
    )
    parser.add_argument(
        "--debug", action=_OnceFlag, help="build the debug profile instead of release"
    )
    parser.add_argument(
        "--target-dir", action=_Once, metavar="DIR",
        help="where Cargo builds, resolved from where you stand "
             "(default: rs/target in this checkout); it can't overlap "
             "a build input",
    )
    parser.add_argument("--root", action=_Once, default=None, help=argparse.SUPPRESS)
    parser.add_argument(
        "packages", nargs="+", metavar="PACKAGE",
        help="packages from rs/build-stamp/inputs.tsv, each named once",
    )
    args = parser.parse_args(words)
    run.as_json = bool(args.json)
    packages = [str(p) for p in args.packages]
    if any(not p for p in packages):
        parser.error("a package name can't be empty; an empty line does no work",
                     as_json=run.as_json)
    if len(set(packages)) != len(packages):
        parser.error("one package was named twice; a line that contradicts "
                     "itself does no work", as_json=run.as_json)
    for label, value in (("--target-dir", args.target_dir), ("--root", args.root)):
        if value is not None and not str(value):
            parser.error(f"{label} must name a directory; an empty one does no work",
                         as_json=run.as_json)
    if not _writable(1):
        return _report(
            run, "stdout isn't open for writing, so no build ran", 2
        )
    root = Path(args.root).resolve() if args.root is not None else ROOT
    target_dir = Path(args.target_dir) if args.target_dir is not None else root / "rs/target"
    if not target_dir.is_absolute():
        target_dir = (Path.cwd() / target_dir).resolve()
    try:
        built = _build(root, packages, bool(args.debug), target_dir, run)
    except (Refusal, OSError) as exc:
        return _report(run, str(exc) if isinstance(exc, Refusal) else _os_error(exc), 1)
    if run.as_json:
        run.document_started = True
        document: dict[str, object] = {
            "schema": "build-stamped/v1",
            "commit": built.head,
            "profile": built.profile,
            "root": str(root),
            "target_dir": str(target_dir),
            "packages": [
                {
                    "package": package,
                    "dirty": dirty,
                    "binaries": [
                        {
                            "binary": str(item.binary),
                            "stamp": str(item.target),
                            "binary_sha256": item.sha256,
                        }
                        for item in items
                    ],
                }
                for package, dirty, items in built.packages
            ],
        }
        return 0 if _emit(document, "the build document") else 2
    lines = "".join(
        f"{item.binary} commit {built.head}{' (dirty)' if dirty else ''}\n"
        for _package, dirty, items in built.packages
        for item in items
    )
    run.document_started = True
    return 0 if _stdout(lines, "the stamped binaries") else 2


if __name__ == "__main__":
    raise SystemExit(main())
