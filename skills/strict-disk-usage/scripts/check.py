#!/usr/bin/env python3
"""Strict disk usage compliance for one host. Read-only and fast.

Usage: check.py --team NAME=PROJECT_ROOT [--team ...] [--io SECONDS]

Image paths come from each team's configuration and the containers
storage.conf, never from constants here. The configuration is judged
the way wrkslots reads it for the keys this checker uses: the
configured ``worktrees_dir`` and ``layout``, the machine identity
(``WRKSLOTS_MACHINE``, then ``machine``, where absent or ``auto``
means the short host name), the ``worktrees_image`` section in its
bind or direct layout, and the per-host override in
``.wrkslots.local.yml``, which may move only the machine and the
image's machine scope among these keys. An image scoped to other
machines, a direct layout, and a project under a symlinked root all
used to be judged wrong, because the checker hardcoded
``worktrees/slots`` and read the first image section it found.

--io stays opt-in because it sleeps. The report is JSON with per-team
gaps plus host gaps, and ``--json`` names that same document rather
than a second shape, because the callers that schedule this checker
already judge its JSON and a human default would break them silently.
A report the checker produced always exits 0, so callers must judge
the JSON rather than the exit code (#3330). That promise doesn't
cover a line the checker couldn't read or an answer it couldn't
write: a bad command line prints one JSON error document and exits
2, and anything it can't check -- a FIFO where a config belongs, a
missing systemctl, an unreadable cgroup -- becomes a named gap
instead of a traceback or a hang, since a checker that crashes looks
exactly like one nobody scheduled.
"""

from __future__ import annotations

import getpass
import json
import math
import os
import re
import select
import signal
import socket
import stat
import subprocess
import sys
import time
from pathlib import Path
from typing import TypedDict

HOME = Path.home()
PROC = Path("/proc")
SYS_BLOCK = Path("/sys/block")
CGROUP = Path("/sys/fs/cgroup/user.slice")
#: Configs, profiles and records are small documents. A bound keeps a
#: swapped-in log file from sizing this checker's memory, and a file
#: over it is a gap rather than a partial read.
MAX_DOCUMENT_BYTES = 1024 * 1024
MAX_MOUNTS_BYTES = 8 * 1024 * 1024
#: An I/O sample longer than an hour isn't a sample, and the schedulers
#: that run this checker time it out far sooner.
MAX_IO_SECONDS = 3600
LOCAL_OVERRIDE_MIN_VERSION = (0, 13, 0)
#: No judged number needs anywhere near this many digits. The bound
#: sits before every conversion, because Python's integer-string
#: limit turns a longer one -- five thousand zeros included -- into
#: a ValueError, and a crash is the one answer this checker may not
#: give. A longer number is a gap or a refused line instead.
MAX_NUMBER_DIGITS = 64
#: Flow values in judged keys are flat lists and shallow mappings;
#: wrkslots turns its own RecursionError into a refusal by name, and
#: an explicit bound does the same without depending on how deep
#: the caller's stack already is.
MAX_FLOW_DEPTH = 32
_MACHINE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")


class Mount(TypedDict):
    source: str
    fstype: str
    options: str


class ConfigError(ValueError):
    """A document this checker needs couldn't be judged as written."""


class Interrupted(Exception):
    def __init__(self, signum: int) -> None:
        super().__init__(signum)
        self.signum = signum


def _shown(text: str) -> str:
    """``text`` with each lone surrogate in literal ``\\udcXX`` spelling.

    Names from the operating system arrive surrogateescaped when they
    aren't UTF-8, and a strict JSON caller can't read that back.
    """
    return "".join(
        f"\\u{ord(char):04x}" if 0xD800 <= ord(char) <= 0xDFFF else char
        for char in text
    )


def _shown_deep(value: object) -> object:
    if isinstance(value, str):
        return _shown(value)
    if isinstance(value, dict):
        return {_shown(str(k)): _shown_deep(v) for k, v in value.items()}
    if isinstance(value, list):
        return [_shown_deep(v) for v in value]
    return value


# --- bounded, regular-file reads -------------------------------------------


def _read_regular(path: Path, *, follow: bool = True,
                  limit: int = MAX_DOCUMENT_BYTES) -> bytes:
    """One regular file's bytes, or ConfigError naming why not.

    ``O_NONBLOCK`` keeps a FIFO from hanging the check, the open inode
    itself must be regular, and the read stops one byte past the bound
    so an oversized file refuses instead of truncating into a document
    nobody wrote.
    """
    if not follow and path.is_symlink():
        raise ConfigError(f"{path} must not be a symlink, so wrkslots refuses it")
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK
    if not follow and hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    try:
        descriptor = os.open(path, flags)
    except OSError as error:
        raise ConfigError(f"{path} couldn't be read: {error.strerror or error}") from error
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise ConfigError(f"{path} isn't a regular file")
        chunks: list[bytes] = []
        total = 0
        while total <= limit:
            chunk = os.read(descriptor, min(64 * 1024, limit + 1 - total))
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
        if total > limit:
            raise ConfigError(f"{path} is over {limit} bytes, so it isn't the document it claims to be")
        return b"".join(chunks)
    except ConfigError:
        raise
    except OSError as error:
        raise ConfigError(f"{path} couldn't be read: {error.strerror or error}") from error
    finally:
        os.close(descriptor)


def _read_text(path: Path, *, follow: bool = True) -> str:
    data = _read_regular(path, follow=follow)
    try:
        return data.decode("utf-8")
    except UnicodeError as error:
        raise ConfigError(f"{path} isn't UTF-8: {error}") from error


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    value: dict[str, object] = {}
    for key, item in pairs:
        if key in value:
            raise ConfigError(f"duplicate key {key!r}")
        value[key] = item
    return value


def _loads_json(text: str, path: Path) -> object:
    def refuse_constant(token: str) -> object:
        raise ConfigError(f"{path} carries the non-JSON literal {token}")

    try:
        value: object = json.loads(
            text, object_pairs_hook=_unique_object, parse_constant=refuse_constant
        )
    except ConfigError as error:
        raise ConfigError(f"{path}: {error}") from error
    except (ValueError, RecursionError) as error:
        raise ConfigError(f"{path} isn't readable JSON: {error}") from error
    return value


# --- mounts -----------------------------------------------------------------


def _unescape_mount(text: str) -> str:
    return (text.replace("\\040", " ").replace("\\011", "\t")
            .replace("\\012", "\n").replace("\\134", "\\"))


def mounts() -> dict[str, Mount]:
    rows: dict[str, Mount] = {}
    try:
        text = _read_regular(PROC / "mounts", limit=MAX_MOUNTS_BYTES).decode(
            "utf-8", errors="surrogateescape")
    except ConfigError:
        return {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) > 3:
            # A later row is the mount on top, so it replaces the one
            # underneath rather than letting a hidden image count.
            rows[_unescape_mount(parts[1])] = {
                "source": _unescape_mount(parts[0]), "fstype": parts[2],
                "options": parts[3],
            }
    return rows


def under(path: str, roots: list[str]) -> bool:
    return any(path == root or path.startswith(root.rstrip("/") + "/") for root in roots if root)


def longest_mount(path: str, mnt: dict[str, Mount]) -> str | None:
    hits = [key for key in mnt if path == key or path.startswith(key.rstrip("/") + "/")]
    return max(hits, key=len) if hits else None


def _is_loop(mount: Mount) -> bool:
    return re.fullmatch(r"/dev/loop[0-9]+", mount["source"]) is not None


def _is_image_mount(mount: Mount) -> bool:
    # A kernel loop or fuse2fs serving an ext4 image. Eden's FUSE mount
    # isn't an image, and neither is a tmpfs or a bind of home.
    return _is_loop(mount) or mount["fstype"] == "fuse.fuse2fs"


def on_image(path: str, mnt: dict[str, Mount]) -> bool:
    key = longest_mount(os.path.realpath(os.path.expanduser(path)), mnt)
    return bool(key and _is_image_mount(mnt[key]))


def _loop_backing(source: str) -> str | None:
    name = source.rsplit("/", 1)[-1]
    try:
        return _read_text(SYS_BLOCK / name / "loop/backing_file").strip() or None
    except ConfigError:
        return None

# --- the configuration keys this checker judges -----------------------------
#
# wrkslots has its own strict YAML subset, and this script can't import
# it: the skill travels without the package, and a scheduler points the
# checker at teams whose checkout may not carry it either. So the parser
# below reads the keys the checker judges and fails closed on a form it
# can't read exactly, while other sections keep whatever shape wrkslots
# allows them. Comments and strings can't configure anything, a
# duplicate key refuses as it does for wrkslots, and a value of the
# wrong type is a gap rather than a guess.


class _Line:
    def __init__(self, indent: int, text: str, number: int) -> None:
        self.indent, self.text, self.number = indent, text, number


def _strip_comment(line: str) -> str:
    quote = ""
    index = 0
    while index < len(line):
        char = line[index]
        if quote == '"':
            if char == "\\":
                index += 1
            elif char == '"':
                quote = ""
        elif quote == "'":
            if char == "'":
                if line[index + 1:index + 2] == "'":
                    index += 1
                else:
                    quote = ""
        elif char in "\"'":
            quote = char
        elif char == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index].rstrip()
        index += 1
    return line.rstrip()


def _yaml_lines(text: str, path: Path) -> list[_Line]:
    rows: list[_Line] = []
    seen_marker = False
    for number, raw in enumerate(text.replace("\r\n", "\n").replace("\r", "\n").splitlines(), 1):
        line = _strip_comment(raw)
        if not line.strip():
            continue
        leading = line[:len(line) - len(line.lstrip())]
        if "\t" in leading:
            raise ConfigError(f"{path}:{number}: tab indentation, which wrkslots refuses")
        if line.strip() == "---" and not rows and not seen_marker:
            seen_marker = True
            continue
        if line.strip() in ("---", "...") or line.lstrip().startswith("%"):
            raise ConfigError(f"{path}:{number}: a document marker or directive this checker can't judge")
        rows.append(_Line(len(leading), line.strip(), number))
    return rows


def _key_of(text: str, path: Path, number: int) -> tuple[str, str | None]:
    if text[:1] in "\"'":
        quote = text[0]
        index = 1
        while index < len(text):
            if quote == '"' and text[index] == "\\":
                index += 2
                continue
            if text[index] == quote:
                if quote == "'" and text[index + 1:index + 2] == "'":
                    index += 2
                    continue
                break
            index += 1
        rest = text[index + 1:]
        if not rest.startswith(":") or (len(rest) > 1 and not rest[1].isspace()):
            raise ConfigError(f"{path}:{number}: expected a mapping key")
        key = _scalar(text[:index + 1], path, number)
        if not isinstance(key, str):
            raise ConfigError(f"{path}:{number}: a mapping key must be a string")
        return key, rest[1:].strip() or None
    match = re.match(r"([A-Za-z_][A-Za-z0-9_.-]*):(?:\s+(.*))?$", text)
    if not match:
        raise ConfigError(f"{path}:{number}: expected a mapping key, got {text[:60]!r}")
    return match.group(1), match.group(2)


def _split_mapping(rows: list[_Line], indent: int, path: Path,
                   what: str) -> dict[str, tuple[str | None, list[_Line], int]]:
    """Keys at one indent, each with its inline value and its block.

    A block sequence may sit at its key's own indent, so sequence rows
    belong to the key above them; anything else at a shallower indent
    ends the mapping and is the caller's business.
    """
    entries: dict[str, tuple[str | None, list[_Line], int]] = {}
    index = 0
    while index < len(rows):
        row = rows[index]
        if row.indent != indent or row.text == "-" or row.text.startswith("- "):
            raise ConfigError(
                f"{path}:{row.number}: {what} isn't a mapping at one indentation")
        key, inline = _key_of(row.text, path, row.number)
        if key in entries:
            raise ConfigError(f"{path}:{row.number}: duplicate key {key!r} in {what}")
        index += 1
        block: list[_Line] = []
        while index < len(rows) and (
                rows[index].indent > indent
                or (rows[index].indent == indent
                    and (rows[index].text == "-" or rows[index].text.startswith("- ")))):
            block.append(rows[index])
            index += 1
        if inline is not None and block:
            raise ConfigError(
                f"{path}:{row.number}: {key} carries a value and a block, which wrkslots refuses")
        entries[key] = (inline, block, row.number)
    return entries


_DECIMAL = re.compile(r"^[-+]?[0-9]+$")
_HEX = re.compile(r"^0x[0-9a-fA-F]+$")
_OCTAL = re.compile(r"^0o[0-7]+$")
_FLOAT = re.compile(r"^[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?$")
_INF = re.compile(r"^[-+]?\.(inf|Inf|INF)$")
_NAN = re.compile(r"^\.(nan|NaN|NAN)$")


def _bounded_int(digits: str, base: int = 10) -> int | None:
    """One integer, or None when it carries too many digits to read."""
    if len(digits.lstrip("+-")) > MAX_NUMBER_DIGITS:
        return None
    return int(digits, base)


def _scalar(text: str, path: Path, number: int, depth: int = 0) -> object:
    text = text.strip()
    if text in ("", "null", "Null", "NULL", "~"):
        return None
    if text[:1] in "[{":
        if depth >= MAX_FLOW_DEPTH:
            raise ConfigError(f"{path}:{number}: a flow value is nested too deeply")
        value, rest = _flow(text, path, number, depth)
        if rest.strip():
            raise ConfigError(f"{path}:{number}: trailing words after a flow value")
        return value
    if text[:1] == '"':
        try:
            quoted: object = json.loads(text)
        except ValueError as error:
            raise ConfigError(f"{path}:{number}: a quoted string wrkslots refuses: {error}") from error
        if not isinstance(quoted, str):
            raise ConfigError(f"{path}:{number}: expected a quoted string")
        return quoted
    if text[:1] == "'":
        if len(text) < 2 or not text.endswith("'") or text[1:-1].count("'") % 2:
            raise ConfigError(f"{path}:{number}: an unterminated single-quoted string")
        return text[1:-1].replace("''", "'")
    if text[:1] in "&*!|>%@`?:,[]{}#" or ": " in text or text.endswith(":"):
        raise ConfigError(f"{path}:{number}: a plain value this checker can't judge: {text[:60]!r}")
    if text in ("true", "True", "TRUE"):
        return True
    if text in ("false", "False", "FALSE"):
        return False
    # Decimal, hex and octal the way wrkslots' reader takes them, so
    # 0755 is the integer 755: Python's base-0 parser refuses a
    # leading zero, and that ValueError used to take down every
    # team's report with it.
    integer: int | None = None
    if _DECIMAL.match(text):
        integer = _bounded_int(text)
    elif _HEX.match(text):
        integer = _bounded_int(text[2:], 16)
    elif _OCTAL.match(text):
        integer = _bounded_int(text[2:], 8)
    else:
        if _FLOAT.match(text) and any(char in text for char in ".eE"):
            return float(text)
        if _INF.match(text):
            return -math.inf if text.startswith("-") else math.inf
        if _NAN.match(text):
            return math.nan
        return text
    if integer is None:
        raise ConfigError(
            f"{path}:{number}: a number with more than {MAX_NUMBER_DIGITS} "
            "digits isn't one this checker can judge")
    return integer


def _flow(text: str, path: Path, number: int, depth: int = 0) -> tuple[object, str]:
    """One flow list or mapping, with the words after it."""
    opener, closer = text[0], "]" if text[0] == "[" else "}"
    items: list[str] = []
    current, quote, nested, index = "", "", 0, 1
    while index < len(text):
        char = text[index]
        if quote == '"':
            current += char
            if char == "\\" and index + 1 < len(text):
                current += text[index + 1]
                index += 1
            elif char == '"':
                quote = ""
        elif quote == "'":
            current += char
            if char == "'":
                if text[index + 1:index + 2] == "'":
                    current += "'"
                    index += 1
                else:
                    quote = ""
        elif char in "\"'":
            quote = char
            current += char
        elif char in "[{":
            nested += 1
            current += char
        elif char in "]}":
            if nested == 0:
                if char != closer:
                    raise ConfigError(f"{path}:{number}: a flow value closes with {char!r}")
                if current.strip() or items:
                    items.append(current)
                rest = text[index + 1:]
                break
            nested -= 1
            current += char
        elif char == "," and nested == 0:
            items.append(current)
            current = ""
        else:
            current += char
        index += 1
    else:
        raise ConfigError(f"{path}:{number}: an unterminated flow value")
    # An empty entry doesn't vanish. wrkslots refuses [host-a,,], a
    # trailing comma and {machines:} alike, and reading the first as
    # [host-a] judged a scope nobody had written.
    if any(not item.strip() for item in items):
        raise ConfigError(f"{path}:{number}: an empty entry in a flow value")
    if opener == "[":
        return [_scalar(item, path, number, depth + 1) for item in items], rest
    mapping: dict[str, object] = {}
    for item in items:
        key, inline = _key_of(item.strip(), path, number)
        if inline is None:
            raise ConfigError(f"{path}:{number}: an empty entry in a flow value")
        if key in mapping:
            raise ConfigError(f"{path}:{number}: duplicate key {key!r}")
        mapping[key] = _scalar(inline, path, number, depth + 1)
    return mapping, rest


def _block_sequence(rows: list[_Line], path: Path, what: str) -> list[object]:
    values: list[object] = []
    indent = rows[0].indent if rows else 0
    for row in rows:
        if row.indent != indent or not row.text.startswith("- "):
            raise ConfigError(f"{path}:{row.number}: {what} isn't a list of plain names")
        values.append(_scalar(row.text[2:], path, row.number))
    return values


def _entry_value(entry: tuple[str | None, list[_Line], int], path: Path,
                 what: str) -> object:
    inline, block, number = entry
    if inline is not None:
        return _scalar(inline, path, number)
    if not block:
        return None
    if block[0].text == "-" or block[0].text.startswith("- "):
        return _block_sequence(block, path, what)
    raise ConfigError(f"{path}:{number}: {what} must be one value, not a block")


class _Config:
    def __init__(self, worktrees: Path, layout: str, machine: str,
                 image: dict[str, object] | None, build_cache: str | None,
                 isolation: str = "userns") -> None:
        self.worktrees, self.layout, self.machine = worktrees, layout, machine
        self.image, self.build_cache = image, build_cache
        self.isolation = isolation


def _image_section(entry: tuple[str | None, list[_Line], int] | None,
                   path: Path) -> dict[str, object] | None:
    if entry is None:
        return None
    inline, block, number = entry
    if inline is not None:
        value = _scalar(inline, path, number)
        if value is None:
            return None
        if not isinstance(value, dict):
            raise ConfigError(f"{path}:{number}: worktrees_image must be a mapping")
        return value
    if not block:
        return None
    section: dict[str, object] = {}
    for key, child in _split_mapping(block, block[0].indent, path, "worktrees_image").items():
        # Only the keys this checker judges get read; an Eden backing
        # map or a quota keeps whatever shape wrkslots validated.
        if key in ("path", "machines", "mount_at", "size_bytes", "fs", "mount", "quota_mode"):
            section[key] = _entry_value(child, path, f"worktrees_image.{key}")
        else:
            section[key] = True
    return section


def _document(path: Path, *, follow: bool = True) -> dict[str, object]:
    """The relevant keys of one configuration file, as written.

    A document that opens with ``{`` is JSON, exactly as wrkslots reads
    it. Other sections aren't returned, though their key names are,
    because the local override's allowlist judges names rather than
    values this checker doesn't use.
    """
    text = _read_text(path, follow=follow)
    if text.startswith("\ufeff"):
        text = text[1:]  # wrkslots strips a byte order mark
    if text.lstrip().startswith("{"):
        value = _loads_json(text, path)
        if not isinstance(value, dict):
            raise ConfigError(f"{path} must be a mapping")
        return value
    rows = _yaml_lines(text, path)
    if not rows:
        raise ConfigError(f"{path} is empty, so it isn't a mapping")
    entries = _split_mapping(rows, 0, path, "the configuration")
    document: dict[str, object] = {}
    for key, entry in entries.items():
        if key == "worktrees_image":
            document[key] = _image_section(entry, path)
        elif key == "sandbox" and entry[0] is not None:
            document[key] = _scalar(entry[0], path, entry[2])
        elif key == "sandbox" and entry[1]:
            # Names only, for the override allowlist below, but a null
            # stays a null: the override's intermediates have to be
            # mappings, and absent and null aren't the same answer.
            sandbox: dict[str, object] = {}
            for name, child in _split_mapping(
                    entry[1], entry[1][0].indent, path, "sandbox").items():
                if name == "limits" and child[1]:
                    sandbox[name] = {n: True for n in _split_mapping(
                        child[1], child[1][0].indent, path, "sandbox.limits")}
                elif child[0] is not None:
                    sandbox[name] = _scalar(child[0], path, child[2])
                elif child[1]:
                    sandbox[name] = {}
                else:
                    sandbox[name] = None
            document[key] = sandbox
        elif key == "sandbox":
            document[key] = None  # a bare key is null, not absent
        elif key in ("machine", "worktrees_dir", "layout", "build_cache_root",
                     "min_wrkslots_version", "eden_host_cap", "eden_mount_root"):
            document[key] = _entry_value(entry, path, key)
        else:
            document[key] = True
    return document


def _as_string(value: object, what: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ConfigError(f"{what} must be a non-empty string")
    return value


def _apply_local(root: Path, document: dict[str, object]) -> dict[str, object]:
    """Merge ``.wrkslots.local.yml`` the way wrkslots does, or refuse.

    The override may move only its allowlisted host keys, the tracked
    file must name a version floor that reads it, and the file itself
    must be a regular file rather than a symlink. Whether Git tracks
    it isn't judged here, as the help says: the semantics are easy to
    copy wrong -- no repository, a broken marker above the root,
    staged versus committed -- and a wrong copy manufactures gaps on
    healthy teams.
    """
    local = root / ".wrkslots.local.yml"
    if not local.exists() and not local.is_symlink():
        return document
    required = document.get("min_wrkslots_version")
    match = re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)",
                         required) if isinstance(required, str) else None
    parts = [_bounded_int(part) for part in match.groups()] if match else []
    if (len(parts) != 3 or any(part is None for part in parts)
            or tuple(part for part in parts if part is not None) < LOCAL_OVERRIDE_MIN_VERSION):
        raise ConfigError(
            f"{local} needs min_wrkslots_version 0.13.0 or later in .wrkslots.yml, "
            "so wrkslots refuses this configuration rather than ignoring the override")
    override = _document(local, follow=False)

    def intermediate(over: dict[str, object], current: dict[str, object],
                     key: str, dotted: str) -> dict[str, object] | None:
        # Every mapping on the way to an allowlisted key has to be a
        # mapping, on both sides of the merge. sandbox: null, a bare
        # worktrees_image: and sandbox: {limits: null} all used to
        # merge silently, because absent and null read as one answer;
        # an allowlisted leaf itself may still be null.
        if key not in over:
            return None
        value = over[key]
        if not isinstance(value, dict):
            raise ConfigError(f"{local}: {dotted} must be a mapping")
        if key in current and not isinstance(current[key], dict):
            raise ConfigError(
                f"configuration.{dotted} must be a mapping to apply {local}")
        return value

    allowed = {"eden_host_cap", "eden_mount_root", "machine", "sandbox", "worktrees_image"}
    unknown = sorted(set(override) - allowed)
    sandbox = intermediate(override, document, "sandbox", "sandbox")
    if sandbox is not None:
        unknown += [f"sandbox.{n}" for n in sorted(set(sandbox) - {"limits"})]
        tracked = document.get("sandbox")
        limits = intermediate(sandbox, tracked if isinstance(tracked, dict) else {},
                              "limits", "sandbox.limits")
        if limits is not None:
            unknown += [f"sandbox.limits.{n}"
                        for n in sorted(set(limits) - {"slot_cpu_quotas"})]
    image = intermediate(override, document, "worktrees_image", "worktrees_image")
    if image is not None:
        unknown += [f"worktrees_image.{n}" for n in sorted(set(image) - {"machines"})]
    if unknown:
        raise ConfigError(
            f"{local} may not set {', '.join(sorted(unknown))}, so wrkslots refuses "
            "this configuration")
    merged = dict(document)
    for key in ("machine", "eden_host_cap", "eden_mount_root"):
        if key in override:
            merged[key] = override[key]
    if isinstance(image, dict) and "machines" in image:
        current = merged.get("worktrees_image")
        section = dict(current) if isinstance(current, dict) else {}
        section["machines"] = image["machines"]
        merged["worktrees_image"] = section
    return merged


def _configuration(root: Path) -> _Config:
    # wrkslots refuses a symlink for both configuration files.
    document = _apply_local(root, _document(root / ".wrkslots.yml", follow=False))
    raw_worktrees = _as_string(document.get("worktrees_dir"), "worktrees_dir")
    candidate = Path(raw_worktrees)
    if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
        raise ConfigError("worktrees_dir must be a relative path inside the project root")
    lexical = Path(os.path.normpath(str(candidate)))
    if lexical == Path("."):
        raise ConfigError("worktrees_dir must not be the project root")
    layout = document.get("layout", "nested")
    if layout not in ("nested", "flat"):
        raise ConfigError(f"layout must be 'nested' or 'flat', not {layout!r}")
    if os.environ.get("WRKSLOTS_MACHINE"):
        machine = os.environ["WRKSLOTS_MACHINE"]
    elif document.get("machine") is None:
        machine = socket.gethostname().split(".", 1)[0]
    else:
        configured = _as_string(document["machine"], "machine")
        machine = socket.gethostname().split(".", 1)[0] if configured == "auto" else configured
    if not _MACHINE_NAME.fullmatch(machine):
        raise ConfigError(
            f"machine {machine!r} isn't a name wrkslots accepts; use 1-64 "
            "letters, digits, '.', '_' or '-', starting with a letter or digit")
    image = document.get("worktrees_image")
    if image is not None and not isinstance(image, dict):
        raise ConfigError("worktrees_image must be a mapping")
    cache = document.get("build_cache_root")
    if cache is not None and not isinstance(cache, str):
        raise ConfigError("build_cache_root must be a string")
    # The configured isolation decides what a write_sandbox profile
    # actually gets (#3490), so the checker reads the isolation the
    # way wrkslots reads it -- userns when nothing says otherwise, and
    # a gap for a word wrkslots wouldn't accept -- without judging
    # the rest of the section, as everywhere else here.
    sandbox = document.get("sandbox")
    if sandbox is not None and not isinstance(sandbox, dict):
        raise ConfigError("sandbox must be a mapping")
    isolation = sandbox.get("isolation", "userns") if isinstance(sandbox, dict) else "userns"
    if isolation not in ("userns", "cgroup", "root"):
        raise ConfigError(
            f"sandbox.isolation must be 'userns', 'cgroup' or 'root', not {isolation!r}")
    return _Config(root / lexical, str(layout), machine,
                   image if isinstance(image, dict) else None,
                   cache if isinstance(cache, str) else None,
                   str(isolation))


def _control_dir(config: _Config) -> Path:
    if config.worktrees.name == "slots":
        return config.worktrees.parent
    return config.worktrees if config.layout == "nested" else config.worktrees.parent


def _expand_cache(value: str, root: Path) -> Path | None:
    if value == "none":
        return None
    if value == "~" or value.startswith("~/"):
        value = str(HOME) + value[1:]
    for name, replacement in (("USER", getpass.getuser()), ("HOME", str(HOME))):
        value = value.replace("${" + name + "}", replacement)
        value = re.sub(r"\$" + name + r"(?![A-Za-z0-9_])",
                       replacement.replace("\\", "\\\\"), value)
    expanded = Path(value)
    return expanded if expanded.is_absolute() else root / expanded


def _directory_problem(root: Path, path: Path, label: str) -> str | None:
    """Why one configured directory isn't a directory here, or None.

    wrkslots won't load a missing or symlinked worktrees or control
    directory, and it refuses a symlink at any component of the path
    below the root, so the checker walks the same components. This
    is a gap beside the mount proof rather than a refusal of the
    whole configuration, since the report can still say what the
    image and the cache are doing; what it must not do is list
    through the symlink, or read a missing slots directory as a
    team with no slots and nothing wrong.
    """
    current = root
    for part in path.relative_to(root).parts:
        current = current / part
        try:
            info = current.lstat()
        except FileNotFoundError:
            return f"{label} is missing: {path}"
        except OSError as error:
            return (f"{label} couldn't be inspected: {current}: "
                    f"{error.strerror or error}")
        if stat.S_ISLNK(info.st_mode):
            if current == path:
                return f"{label} is a symlink, which wrkslots refuses: {path}"
            return f"{label} crosses a symlink, which wrkslots refuses: {current}"
        if not stat.S_ISDIR(info.st_mode):
            return f"{label} isn't a directory: {current}"
    return None

# --- one team ----------------------------------------------------------------


def _profile_view(harness: object, mode: object, explicit: object,
                  configured: str) -> str:
    """What agentctl gives one write_sandbox profile (#3490).

    The table mirrors agentctl's resolver, because a checker that
    counts the flag alone calls a limits-only lane boxed. A
    configured cgroup coerces to userns where that view stands
    and refuses where it doesn't, a spelled cgroup is the named
    exception, and a view the harness can't enter refuses by
    name. Eden isn't judged here: only the slot manager knows
    whether a slot holds one, and agentctl refuses that coercion
    at launch.
    """
    # The profile loader comes first: a profile nobody can start
    # isn't boxed, however its flag reads. Headless profiles exist
    # only for codex, agy and muse -- a headless Claude or Pi lane
    # comes from --mode on an interactive profile, which this
    # checker judges as declared -- and write_sandbox doesn't
    # apply to agentcloud at all.
    if harness not in ("codex", "claude", "muse", "agy", "pi", "agentcloud"):
        return "refused"
    if mode not in ("interactive", "headless"):
        return "refused"
    if mode == "headless" and harness not in ("codex", "agy", "muse"):
        return "refused"
    if harness == "agentcloud":
        return "refused"
    if explicit is not None and explicit not in ("userns", "cgroup", "root"):
        return "refused"
    effective = explicit if isinstance(explicit, str) else configured
    headless = mode == "headless"
    if effective == "cgroup":
        if explicit == "cgroup":
            return "exception"
        if harness == "muse" or (harness == "agy" and not headless):
            return "boxed"
        return "refused"
    if effective == "userns":
        return "refused" if harness in ("claude", "codex", "pi") else "boxed"
    # Root: a pane relays claude, codex and muse, and an opt-in
    # launch of another harness coerces to userns unless root was
    # spelled or the harness is Pi. Headless, only Muse coerces.
    if headless:
        return "boxed" if harness == "muse" and explicit != "root" else "refused"
    if harness in ("claude", "codex", "muse"):
        return "boxed"
    return "refused" if explicit == "root" or harness == "pi" else "boxed"


def _profiles(root: Path, gaps: list[str],
              configured: str | None) -> dict[str, object]:
    path = root / ".agentctl/profiles.json"
    boxed = unboxed = headless = exceptions = refused = 0
    if not path.exists() and not path.is_symlink():
        gaps.append("no .agentctl/profiles.json, so no lane profile can be boxed")
    else:
        try:
            loaded = _loads_json(_read_text(path), path)
            profiles = loaded.get("profiles", {}) if isinstance(loaded, dict) else {}
            if not isinstance(profiles, dict) or not profiles:
                gaps.append("profiles.json names no profiles")
                profiles = {}
            for name, value in profiles.items():
                if not isinstance(value, dict):
                    gaps.append(f"profile {name} isn't a mapping")
                    continue
                if value.get("role") == "coordinator":
                    continue
                if value.get("mode") == "headless":
                    headless += 1
                if value.get("write_sandbox") is not True:
                    unboxed += 1
                elif configured is None:
                    refused += 1
                    gaps.append(
                        f"profile {name} asks for write_sandbox, but the wrkslots "
                        "configuration couldn't be judged, so nobody can say "
                        "whether it gets a view")
                else:
                    view = _profile_view(value.get("harness"), value.get("mode"),
                                         value.get("slot_isolation"), configured)
                    if view == "boxed":
                        boxed += 1
                    elif view == "exception":
                        exceptions += 1
                        gaps.append(
                            f"profile {name} spells cgroup beside write_sandbox, "
                            "so it's a named limits-only exception rather than "
                            "a boxed lane")
                    else:
                        refused += 1
                        gaps.append(
                            f"profile {name} asks for write_sandbox, but agentctl "
                            f"refuses that launch on a {configured} project "
                            "(#3490 writable-set-confinement); the launch needs "
                            "a view that stands or a spelled cgroup exception")
            if profiles and not (boxed or unboxed or exceptions or refused):
                gaps.append("profiles.json names no lane profiles, so no lane can be boxed")
        except ConfigError as error:
            gaps.append(f"profiles unreadable: {error}")
    if unboxed:
        gaps.append(f"{unboxed} lane profiles without write_sandbox")
    return {"boxed": boxed, "unboxed": unboxed, "headless": headless,
            "cgroup_exceptions": exceptions, "refused": refused}

def team(name: str, root_text: str, mnt: dict[str, Mount]) -> dict[str, object]:
    # The real root, always: a relative or symlinked spelling names the
    # same project, and the mount table only ever carries real paths.
    root = Path(os.path.realpath(os.path.expanduser(root_text)))
    gaps: list[str] = []
    checks: dict[str, object] = {}
    if not (root / ".wrkslots.yml").exists() and not (root / ".wrkslots.yml").is_symlink():
        return {"team": name, "status": "not started",
                "gaps": ["no .wrkslots.yml"], "checks": checks}
    try:
        config = _configuration(root)
    except ConfigError as error:
        checks["lane_profiles"] = _profiles(root, gaps, None)
        gaps.append(f"wrkslots configuration couldn't be judged: {error}")
        return {"team": name, "status": "partial", "gaps": gaps, "checks": checks}
    checks["lane_profiles"] = _profiles(root, gaps, config.isolation)
    checks["sandbox_isolation"] = config.isolation
    checks["machine"] = config.machine
    checks["worktrees_dir"] = str(config.worktrees)
    checks["layout"] = config.layout
    slots_problem = _directory_problem(root, config.worktrees, "the slots directory")
    control = _control_dir(config)
    problems = [slots_problem]
    if control != config.worktrees:
        problems.append(_directory_problem(root, control, "the control directory"))
    gaps.extend(problem for problem in problems if problem is not None)

    image_path: str | None = None
    mount_point: Path | None = None
    image_source: str | None = None
    direct = False
    section = config.image
    if section is not None:
        try:
            unknown = sorted(set(section) - {
                "path", "size_bytes", "fs", "mount", "slot_quota_bytes", "machines",
                "mount_at", "quota_mode", "eden_backing_repo"})
            if unknown:
                raise ConfigError(f"worktrees_image has unknown keys: {', '.join(unknown)}")
            size = section.get("size_bytes")
            if not isinstance(size, int) or isinstance(size, bool) or size < 1024 ** 3:
                raise ConfigError(
                    "worktrees_image.size_bytes must be an integer of at least 1 GiB")
            if section.get("fs", "btrfs") != "btrfs":
                raise ConfigError("worktrees_image.fs must be 'btrfs'")
            if section.get("mount", "kernel") not in ("kernel", "auto"):
                raise ConfigError("worktrees_image.mount must be 'kernel' or 'auto'")
            if section.get("quota_mode", "simple") not in ("simple", "full"):
                raise ConfigError("worktrees_image.quota_mode must be 'simple' or 'full'")
            machines = section.get("machines")
            if machines is not None and (
                    not isinstance(machines, list) or not machines
                    or any(not isinstance(n, str) or not n.strip() for n in machines)
                    or len(set(machines)) != len(machines)):
                raise ConfigError(
                    "worktrees_image.machines must be a non-empty list of unique "
                    "machine names, so a malformed scope never reads as everywhere")
            mount_at = section.get("mount_at", "binds")
            if mount_at not in ("binds", "worktrees_dir"):
                raise ConfigError(f"worktrees_image.mount_at must be 'binds' or "
                                  f"'worktrees_dir', not {mount_at!r}")
            raw_path = _as_string(section.get("path"), "worktrees_image.path")
            candidate = Path(raw_path)
            if candidate.is_absolute() or ".." in candidate.parts or not candidate.parts:
                raise ConfigError(
                    "worktrees_image.path must be a project-relative path without '..'")
            # Judged on real paths, before the machine scope, exactly
            # as wrkslots judges it: an image reached through a
            # symlink into the slots, or scoped to another machine,
            # is still a configuration wrkslots won't load here.
            real_image = os.path.realpath(root / candidate)
            real_slots = os.path.realpath(config.worktrees)
            if real_image == real_slots or real_image.startswith(real_slots + "/"):
                raise ConfigError(
                    "worktrees_image.path must live outside the slots directory "
                    "it mounts")
            if machines is not None and config.machine not in machines:
                gaps.append(f"worktrees_image scoped away from {config.machine}: "
                            f"{', '.join(str(n) for n in machines)}")
                section = None
            else:
                image_path = candidate.as_posix()
                direct = mount_at == "worktrees_dir"
                checks["mount_at"] = mount_at
                mount_point = (config.worktrees if direct
                               else _control_dir(config) / ".slots-image")
        except ConfigError as error:
            gaps.append(f"wrkslots configuration couldn't be judged: {error}")
            section = None
    checks["worktrees_image"] = image_path
    mounted: list[str] = []
    if image_path is not None and mount_point is not None:
        checks["image_mount_point"] = str(mount_point)
        row = mnt.get(str(mount_point))
        if row is None:
            gaps.append("worktrees image configured but not mounted")
        elif not _is_loop(row) or row["fstype"] != "btrfs":
            gaps.append(f"worktrees image mount point holds {row['source']} "
                        f"({row['fstype']}), not the btrfs image")
        else:
            mounted = [str(mount_point)]
            image_source = row["source"]
            backing = _loop_backing(row["source"])
            checks["image_backing_file"] = backing
            if backing is None:
                gaps.append("worktrees image backing file couldn't be proved from "
                            "the loop device")
            elif os.path.realpath(backing) != os.path.realpath(root / image_path):
                gaps.append(f"worktrees image mount is backed by {backing}, "
                            f"not {root / image_path}")
    elif section is None and config.image is None:
        gaps.append("no worktrees_image section")
    checks["image_mounted_at"] = mounted

    if config.build_cache is None:
        checks["build_cache_root"] = None
        gaps.append("build_cache_root unset, so lanes fall back to agent_scratch")
    else:
        cache = _expand_cache(config.build_cache, root)
        checks["build_cache_root"] = str(cache) if cache else None
        if cache is None:
            gaps.append("build_cache_root is 'none', so lanes have no build cache image")
        elif not on_image(str(cache), mnt):
            gaps.append(f"build cache {cache} is not on a mounted image")

    plain: list[str] = []
    linked: list[str] = []
    uninspected: list[str] = []
    slots = config.worktrees
    entries: list[Path] = []
    if slots_problem is None:
        try:
            entries = sorted(slots.iterdir())
        except OSError as error:
            gaps.append(f"slots directory couldn't be listed: {error.strerror or error}")
    for entry in entries:
        if entry.name.startswith("."):
            continue
        try:
            info = entry.lstat()
        except OSError:
            # A directory nobody can look inside, or an entry that
            # went away between the listing and here: either way the
            # checker didn't prove a slot, so it says so.
            uninspected.append(entry.name)
            continue
        if stat.S_ISLNK(info.st_mode):
            # A symlinked slot's writes land wherever the link points,
            # not in the image the mount table proves. A plain
            # directory inside a direct image at least spends the
            # image's bytes, which is where that reasoning stops, and
            # a dangling link or a link to a file is no slot either.
            linked.append(entry.name)
            continue
        if not stat.S_ISDIR(info.st_mode):
            continue
        row = mnt.get(str(entry))
        if direct and image_source is not None:
            # Slot subvolumes are the image's top-level entries, so a
            # healthy slot carries no mount of its own. A mount over
            # one is something else sitting on the image.
            if row is not None:
                plain.append(entry.name)
        elif image_source is not None:
            if row is None or row["source"] != image_source or row["fstype"] != "btrfs":
                plain.append(entry.name)
        elif row is None or not _is_image_mount(row):
            plain.append(entry.name)
    checks["slots_not_image_mounts"] = sorted(plain + linked + uninspected)
    if plain and direct and image_source is not None:
        gaps.append(f"{len(plain)} slots carry a mount over the direct image")
    elif plain:
        gaps.append(f"{len(plain)} slots aren't image mounts")
    if linked:
        gaps.append(f"{len(linked)} slots are symlinks rather than slot "
                    f"directories: {', '.join(linked)}")
    if uninspected:
        gaps.append(f"{len(uninspected)} slot entries couldn't be inspected, "
                    f"so they aren't proved slots: {', '.join(uninspected)}")
    return {"team": name, "status": "compliant" if not gaps else "partial",
            "gaps": gaps, "checks": checks}

# --- the host -----------------------------------------------------------------


def _run(argv: list[str], timeout: int = 15) -> subprocess.CompletedProcess[str] | str:
    """One bounded host probe, or the words for why it couldn't run."""
    try:
        return subprocess.run(argv, capture_output=True, text=True,
                              errors="surrogateescape", check=False, timeout=timeout)
    except subprocess.TimeoutExpired:
        return f"{argv[0]} didn't answer within {timeout} seconds"
    except OSError as error:
        return f"{argv[0]} couldn't run: {error.strerror or error}"


def unit(name: str) -> dict[str, object]:
    run = _run(["systemctl", "--user", "show", name,
                "-p", "LoadState,ActiveState,UnitFileState,FragmentPath"])
    if isinstance(run, str):
        return {"error": run, "persistent": False}
    if run.returncode:
        return {"error": f"systemctl exited {run.returncode}", "persistent": False}
    values: dict[str, object] = {k: v for k, v in (
        line.split("=", 1) for line in run.stdout.splitlines() if "=" in line)}
    fragment = str(values.get("FragmentPath", ""))
    values["persistent"] = bool(fragment) and "/transient/" not in fragment
    return values


def agents(mnt: dict[str, Mount], slots_by_team: dict[str, str],
           roots: dict[str, str]) -> list[dict[str, object]]:
    designated = ["/proc", "/sys", "/dev", "/run", "/usr", "/lib", "/etc", "/tmp",
                  str(HOME / ".local/share/muse"), str(HOME / ".cache/dotslash")]
    rows: list[dict[str, object]] = []
    try:
        processes = list(PROC.iterdir())
    except OSError:
        return rows
    for process in processes:
        if not re.fullmatch(r"[0-9]+", process.name):
            continue
        try:
            cmd = (process / "cmdline").read_bytes().decode(errors="ignore")
            if not any(key in cmd for key in ("muse.real", "claude_code/native", "/codex")):
                continue
            cwd = os.readlink(process / "cwd")
            outside: list[str] = []
            for fd in (process / "fd").iterdir():
                try:
                    target = os.readlink(fd)
                except OSError:
                    continue
                if target.startswith("/") and not under(target, designated) \
                        and not on_image(target, mnt):
                    outside.append(target)
        except OSError:
            continue
        # The longest root wins, so a team nested inside another one's
        # root keeps its own agents whatever order the line named.
        team_name = max(
            (name for name, root in roots.items()
             if cwd == root or cwd.startswith(root.rstrip("/") + "/")),
            key=lambda name: len(roots[name]), default="unattributed")
        slots = slots_by_team.get(team_name, "")
        rows.append({"pid": int(process.name), "cwd": cwd, "team": team_name,
                     "cwd_in_slot": bool(slots) and cwd.startswith(slots.rstrip("/") + "/"),
                     "open_outside_designated": sorted(set(outside))[:12]})
    return rows


def _storage_graphroot(conf: Path) -> tuple[str | None, str | None]:
    """(graphroot, error) from storage.conf's [storage] section."""
    if not conf.exists() and not conf.is_symlink():
        return None, None
    try:
        text = _read_text(conf)
    except ConfigError as error:
        return None, str(error)
    section = ""
    graph: str | None = None
    for number, raw in enumerate(text.splitlines(), 1):
        line = _strip_comment(raw).strip()
        if not line:
            continue
        if line.startswith("["):
            if not re.fullmatch(r"\[[A-Za-z0-9_.-]+\]", line):
                return None, f"{conf}:{number}: a section this checker can't judge"
            section = line[1:-1]
            continue
        match = re.match(r"graphroot\s*=\s*(.+)$", line)
        if match and section in ("", "storage"):
            if graph is not None:
                return None, f"{conf}:{number}: graphroot is set twice"
            try:
                value = _scalar(match.group(1), conf, number)
            except ConfigError as error:
                return None, str(error)
            if not isinstance(value, str) or not value:
                return None, f"{conf}:{number}: graphroot must be a non-empty string"
            graph = value
    return graph, None


def stores(mnt: dict[str, Mount]) -> dict[str, object]:
    graph, error = _storage_graphroot(HOME / ".config/containers/storage.conf")
    state = HOME / ".local/state/farmd"
    images: list[str] = []
    state_error: str | None = None
    try:
        entries = list(state.iterdir()) if state.exists() else []
    except OSError as failure:
        entries = []
        state_error = f"farmd state couldn't be listed: {failure.strerror or failure}"
    # Each directory is judged on its own mount, and only directories
    # count. A loop mounted at state/images is compliant even though
    # state itself sits on home, while an old-images note isn't a store.
    images = [q.name for q in entries
              if q.is_dir() and "images" in q.name and not on_image(str(q), mnt)]
    return {
        "podman": {"graphroot": graph, "error": error,
                   "on_mounted_image": bool(graph and on_image(graph, mnt)),
                   "default_store_still_present": (HOME / ".local/share/containers/storage").exists()},
        "farmd": {"state": str(state) if state.exists() else None,
                  "images_in_home": images, "error": state_error,
                  "worker": unit("farmd-worker.service"),
                  "tunnel": unit("farmd-tunnel.service")},
    }


def services() -> dict[str, dict[str, object]]:
    run = _run(["systemctl", "--user", "list-units", "--all", "--no-legend"], timeout=30)
    if isinstance(run, str):
        return {"systemctl": {"error": run, "persistent": False}}
    if run.returncode:
        return {"systemctl": {"error": f"list-units exited {run.returncode}",
                              "persistent": False}}
    names = [word for line in run.stdout.splitlines() for word in line.split()
             if word.endswith(".service")
             and re.search(r"(storage-|wrkslots-image|agent-watch|agentctl-watch|agentctl-slack|farmd-)", word)]
    return {name: unit(name) for name in sorted(set(names))}


def home_device() -> str | None:
    try:
        info = os.stat("/data" if Path("/data").exists() else HOME)
    except OSError:
        return None
    return f"{os.major(info.st_dev)}:{os.minor(info.st_dev)}"


def io_sample(seconds: int) -> dict[str, object]:
    """Cgroup writes by slice, with the home device read from the host.

    Loop writes also land on the underlying device, so devices can't
    separate them; cgroups can, and parents matter because children
    often lack the io controller. Deleted scopes vanish between samples
    unless a watcher keeps last-seen counters (#3330), and a counter
    that goes backwards or a stat file nobody could read makes the
    sample incomplete rather than quiet.
    """
    device = home_device()
    problems: list[str] = []

    def read() -> dict[str, dict[str, dict[str, str]]]:
        rows: dict[str, dict[str, dict[str, str]]] = {}
        if not CGROUP.is_dir():
            problems.append(f"{CGROUP} isn't there")
            return rows
        try:
            paths = list(CGROUP.rglob("io.stat"))
        except OSError as error:
            problems.append(f"cgroup counters couldn't be listed: {error.strerror or error}")
            return rows
        for path in paths:
            try:
                text = _read_text(path)
            except ConfigError:
                problems.append(f"{path} couldn't be read")
                continue
            values: dict[str, dict[str, str]] = {}
            for line in text.splitlines():
                parts = line.split()
                if parts:
                    values[parts[0]] = dict(item.split("=", 1) for item in parts[1:]
                                             if "=" in item)
            rows[str(path.parent)] = values
        return rows

    before = read()
    time.sleep(seconds)
    after = read()
    rows: dict[str, dict[str, object]] = {}
    for key in sorted(set(before) | set(after)):
        loop = home = 0
        complete = True
        for dev in set(before.get(key, {})) | set(after.get(key, {})):
            try:
                start = int(before.get(key, {}).get(dev, {}).get("wbytes", 0))
                end = int(after.get(key, {}).get(dev, {}).get("wbytes", start))
            except ValueError:
                problems.append(f"{key} carries a write counter this checker can't read")
                complete = False
                continue
            if end < start:
                problems.append(f"{key} write counter went backwards, so its writes are unknown")
                complete = False
                continue
            if dev.startswith("7:"):
                loop += end - start
            elif dev == device:
                home += end - start
        if complete and (loop or home):
            rows[key] = {"loop_write_gb": round(loop / 1e9, 3),
                         "home_write_gb": round(home / 1e9, 3),
                         "deleted": key not in after}
    leaves = {key: value for key, value in rows.items()
              if not any(other != key and other.startswith(key + "/") for other in rows)}

    def total(key: str) -> float:
        result = 0.0
        for row in leaves.values():
            amount = row[key]
            if isinstance(amount, float):
                result += amount
        return result

    home_rate = total("home_write_gb") / max(seconds, 1)
    loop_rate = total("loop_write_gb") / max(seconds, 1)
    unique = sorted(set(problems))
    return {"cgroups": leaves, "home_device": device,
            "home_gb_per_s": round(home_rate, 4), "loop_gb_per_s": round(loop_rate, 4),
            "incomplete": unique[:6],
            "warning": "sustained direct home writes above 20 MB/s; something may build outside an image"
            if home_rate > .02 and home_rate > loop_rate else None}


def proved_top_coordinator_pid(
    roots: dict[str, str], name: str, cwd: str, proc: Path = Path("/proc")
) -> int:
    """The live pid only when designation, record, and process all agree.

    A headless coordinator carries harness_identity alone, while a relayed
    one carries custom_process_identity, so either may prove it. Pid alone
    proves nothing: the record must be running, and the process must match
    the recorded boot and kernel start time or a reused pid would inherit
    the exemption.
    """
    if not name or "/" in name or ".." in name or not cwd:
        return 0
    try:
        current_boot = (proc / "sys/kernel/random/boot_id").read_text(encoding="utf-8").strip()
    except OSError:
        return 0
    for root in roots.values():
        try:
            designation = _loads_json(
                _read_text(Path(root) / ".agentctl/coordinator.json"),
                Path(root) / ".agentctl/coordinator.json")
            record_path = Path(root) / ".agentctl/agents" / name / "agent.json"
            record = _loads_json(_read_text(record_path), record_path)
        except ConfigError:
            continue
        if not isinstance(designation, dict) or not isinstance(record, dict):
            continue
        if designation.get("name") != name or record.get("name") != name:
            continue
        if record.get("lifecycle") != "running":
            continue
        if os.path.realpath(str(record.get("cwd", ""))) != cwd:
            continue
        for key in ("harness_identity", "custom_process_identity"):
            identity = record.get(key)
            if not isinstance(identity, dict):
                continue
            pid = identity.get("pid")
            ticks = identity.get("starttime_ticks")
            if (not isinstance(pid, int) or isinstance(pid, bool) or pid <= 1
                    or not isinstance(ticks, int) or isinstance(ticks, bool)
                    or identity.get("boot_id") != current_boot):
                continue
            try:
                stat_text = (proc / str(pid) / "stat").read_text(encoding="utf-8")
                live_ticks = int(stat_text.rsplit(") ", 1)[1].split()[19])
            except (OSError, ValueError, IndexError):
                continue
            if live_ticks == ticks:
                return pid
    return 0


# --- the command line ----------------------------------------------------------

HELP = """\
usage: check.py --team NAME=PROJECT_ROOT [--team NAME=PROJECT_ROOT ...]
                [--io SECONDS] [--top-coordinator NAME=CWD] [--json]

Report one host's strict disk usage compliance as JSON, without changing
anything. Each team reads compliant, partial with named gaps, or not
started, and host gaps cover the podman store, farmd images, transient
services, Eden checkouts, and team agents working outside slots or
holding files outside designated areas. Anything the checker can't
check becomes a named gap, never a quiet pass.

The checker judges each configuration the way wrkslots reads it for the
keys it uses: worktrees_dir and layout, the machine identity
(WRKSLOTS_MACHINE, then machine, where absent or auto means the short
host name), the worktrees_image section in its bind or direct layout
with the loop backing proved, build_cache_root relative to the project
with ~, $HOME and $USER expanded and none meaning no cache, and the
.wrkslots.local.yml override, which may move only its allowlisted host
keys. Neither configuration file may be a symlink, the image has to
live outside the slots it mounts, and a missing or symlinked slots or
control directory -- or a slot that's a symlink -- is a named gap.
Whether Git tracks that override isn't judged here.

options:
  --team NAME=PROJECT_ROOT
      A team to judge. Repeat it per team; at least one is required,
      names and real roots must be unique, and a relative or symlinked
      root names the same project as its real path. unattributed is
      reserved for agents outside every team, so it can't name one.
      A root without .wrkslots.yml reports not started rather than
      refusing.
  --io SECONDS
      Also sample cgroup write counters for this many seconds (plain
      decimal, 0 to 3600, in at most 64 digits; default 0, which
      doesn't sample). It sleeps, so scheduling callers leave it off.
      Deleted cgroup scopes still vanish between the two samples, and
      direct home writes include
      loop writeback, so the warning says look rather than act.
  --top-coordinator NAME=CWD
      The one temporary exception: a coordinator isn't a slot lane.
      The exemption applies only when the agentctl designation, the
      agent record, and the live process all agree on name, working
      directory, boot, and kernel start time, so a reused pid can't
      inherit it.
  --json
      The report, named explicitly. JSON is also the default and the
      only shape, because the callers that schedule this checker judge
      its JSON; one document goes to stdout and nothing else does.
  -h, --help
      This help. The whole line is judged first, so help can't hide a
      bad option beside it.

exit codes:
  0    a report, however many gaps it names -- judge the JSON, since
       this checker reports rather than enforces
  2    a command line the checker couldn't read (one JSON error
       document on stdout, the same words on stderr), or an answer it
       couldn't write
  130  SIGINT, 143 SIGTERM, including while a document is blocked on
       a full stdout pipe; partial bytes may already be in the pipe

examples:
  python3 scripts/check.py --team team-a=$HOME/work/team-a
  python3 scripts/check.py --team team-a=$HOME/work/team-a \\
      --team team-b=$HOME/work/team-b --io 30
"""

_VALUE_OPTIONS = ("--team", "--io", "--top-coordinator")
_FLAG_OPTIONS = ("--json", "--help", "-h")


class _Options:
    def __init__(self) -> None:
        self.teams: list[tuple[str, str]] = []
        self.io_seconds = 0
        self.top_coordinator = ""
        self.help = False


def _parse(argv: list[str]) -> _Options:
    """The whole line, judged before any host probe runs.

    Only exact spellings count, because an abbreviation a later option
    makes ambiguous shouldn't change what a scheduled check does. A
    repeated scalar refuses rather than letting the last one win, and a
    value is the next word whatever it looks like, so ``--team --json``
    refuses by shape instead of swallowing the flag.
    """
    options = _Options()
    seen: set[str] = set()
    index = 0
    while index < len(argv):
        word = argv[index]
        name, equals, inline = word.partition("=")
        if name in _VALUE_OPTIONS:
            if name != "--team" and name in seen:
                raise ConfigError(f"{name} is given twice")
            seen.add(name)
            if equals:
                value = inline
            elif index + 1 < len(argv):
                index += 1
                value = argv[index]
            else:
                raise ConfigError(f"{name} needs a value")
            if name == "--team":
                team_name, split, root = value.partition("=")
                if not split or not team_name or not root:
                    raise ConfigError(f"--team needs NAME=PROJECT_ROOT, got {value!r}")
                if team_name == "unattributed":
                    # That name is the report's own word for an agent
                    # outside every team, and the host gaps filter it
                    # out, so a team carrying it would silence its
                    # outside-slot and open-files gaps and collapse
                    # into the sentinel's by_team row.
                    raise ConfigError(
                        "unattributed is reserved for agents outside every "
                        "team, so it can't name a team")
                options.teams.append((team_name, root))
            elif name == "--io":
                seconds = _bounded_int(value) if re.fullmatch(r"[0-9]+", value) else None
                if seconds is None or seconds > MAX_IO_SECONDS:
                    raise ConfigError(
                        f"--io needs plain decimal seconds from 0 to {MAX_IO_SECONDS}, "
                        f"in at most {MAX_NUMBER_DIGITS} digits, got {value[:80]!r}")
                options.io_seconds = seconds
            else:
                exempt_name, split, cwd = value.partition("=")
                if not split or not exempt_name or not cwd:
                    raise ConfigError(f"--top-coordinator needs NAME=CWD, got {value!r}")
                options.top_coordinator = value
        elif word in _FLAG_OPTIONS:
            canonical = "--help" if word in ("--help", "-h") else word
            if canonical in seen:
                raise ConfigError(f"{canonical} is given twice")
            seen.add(canonical)
            if canonical == "--help":
                options.help = True
        elif name in _FLAG_OPTIONS:
            raise ConfigError(f"{name} takes no value")
        else:
            raise ConfigError(f"unknown argument {word!r}; --help names the whole line")
        index += 1
    names = [name for name, _ in options.teams]
    if len(set(names)) != len(names):
        raise ConfigError("a team name is given twice, so its agents couldn't be attributed")
    roots = [os.path.realpath(os.path.expanduser(root)) for _, root in options.teams]
    if len(set(roots)) != len(roots):
        raise ConfigError("two teams name one project root, so its agents couldn't be attributed")
    if not options.teams and not options.help:
        raise ConfigError("at least one --team NAME=PROJECT_ROOT is required")
    return options


def _write(descriptor: int, data: bytes) -> OSError | None:
    while data:
        try:
            written = os.write(descriptor, data)
        except OSError as error:
            return error
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _note(message: str) -> None:
    """Best effort stderr that can't block an ending already decided."""
    data = (_shown(message) + "\n").encode("utf-8", "backslashreplace")
    try:
        _, writable, _ = select.select([], [2], [], 0)
    except (OSError, ValueError):
        return
    if writable:
        _write(2, data[:4096])


def _emit(text: str, what: str) -> bool:
    failure = _write(1, text.encode("utf-8", "backslashreplace"))
    if failure is None:
        return True
    _note(f"check.py: cannot write {what} to stdout: {failure}")
    return False


def _json_document(value: object) -> str:
    return json.dumps(_shown_deep(value), indent=1) + "\n"


def _report(options: _Options) -> dict[str, object]:
    mnt = mounts()
    store = stores(mnt)
    service = services()
    report: dict[str, object] = {"teams": [], "stores": store, "services": service}
    # Eden list can start a daemon, so only ask when one already runs.
    pgrep = _run(["pgrep", "-x", "edenfs"])
    if isinstance(pgrep, str) or pgrep.returncode not in (0, 1):
        report["eden_checkouts"] = "unknown"
    elif pgrep.returncode == 0:
        run = _run(["eden", "list"], timeout=30)
        report["eden_checkouts"] = (
            len(run.stdout.splitlines())
            if not isinstance(run, str) and run.returncode == 0 else "unknown")
    else:
        report["eden_checkouts"] = "daemon not running; not asked"
    teams: list[dict[str, object]] = []
    roots: dict[str, str] = {}
    slots_by_team: dict[str, str] = {}
    for name, root in options.teams:
        roots[name] = os.path.realpath(os.path.expanduser(root))
        row = team(name, root, mnt)
        teams.append(row)
        checks = row.get("checks")
        if isinstance(checks, dict) and isinstance(checks.get("worktrees_dir"), str):
            slots_by_team[name] = str(checks["worktrees_dir"])
    report["teams"] = teams
    fleet = agents(mnt, slots_by_team, roots)
    report["agents"] = {
        "by_team": {name: {"total": sum(1 for r in fleet if r["team"] == name),
                           "outside_slots": sum(1 for r in fleet
                                                if r["team"] == name and not r["cwd_in_slot"])}
                    for name in [*roots, "unattributed"]},
        "total": len(fleet),
        "outside_slots": [r for r in fleet if not r["cwd_in_slot"]],
        "with_open_files_outside": [r for r in fleet if r["open_outside_designated"]],
    }
    # Host violations feed gaps too. A report whose teams pass while the
    # podman store sits on home and bridges are transient isn't compliant.
    host_gaps: list[str] = []
    if not mnt:
        host_gaps.append("the mount table couldn't be read, so no image is proved")
    podman = store["podman"]
    if isinstance(podman, dict) and podman.get("error"):
        host_gaps.append(f"podman storage couldn't be judged: {podman['error']}")
    if isinstance(podman, dict) and podman.get("graphroot") and not podman.get("on_mounted_image"):
        host_gaps.append("podman graphroot isn't on a mounted image")
    if isinstance(podman, dict) and podman.get("default_store_still_present") and not podman.get("graphroot"):
        host_gaps.append("podman has no configured graphroot and its default store remains")
    transient = [name for name, value in service.items()
                 if value.get("ActiveState") == "active" and not value.get("persistent")]
    if transient:
        host_gaps.append(f"transient services won't survive reboot: {', '.join(transient[:6])}")
    if isinstance(report["eden_checkouts"], int) and report["eden_checkouts"] > 5:
        host_gaps.append(f"{report['eden_checkouts']} Eden checkouts on this host")
    exempt_name, _, exempt_cwd = options.top_coordinator.partition("=")
    exempt_cwd = os.path.realpath(os.path.expanduser(exempt_cwd)) if exempt_cwd else ""
    exempt_pid = proved_top_coordinator_pid(roots, exempt_name, exempt_cwd)

    def proved_coordinator(row: dict[str, object]) -> bool:
        if not exempt_pid or os.path.realpath(str(row["cwd"])) != exempt_cwd:
            return False
        pid = row["pid"]
        if not isinstance(pid, int):
            return False
        for _ in range(12):
            if pid == exempt_pid:
                return True
            try:
                stat_text = (PROC / str(pid) / "stat").read_text(encoding="utf-8")
                pid = int(stat_text.rsplit(") ", 1)[1].split()[1])
            except (OSError, ValueError, IndexError):
                return False
            if pid <= 1:
                return False
        return False

    outside = [r for r in fleet if not r["cwd_in_slot"] and r["team"] != "unattributed"
               and not proved_coordinator(r)]
    farmd = store["farmd"]
    if isinstance(farmd, dict) and farmd.get("error"):
        host_gaps.append(str(farmd["error"]))
    if isinstance(farmd, dict) and farmd.get("images_in_home"):
        host_gaps.append(f"farmd images in home: {farmd['images_in_home']}")
    opened = [r for r in fleet if r["team"] != "unattributed"
              and r["open_outside_designated"] and not proved_coordinator(r)]
    if opened:
        host_gaps.append(f"{len(opened)} team agents hold files outside designated areas (inferred)")
    farmd_units = farmd if isinstance(farmd, dict) else {}
    failed_units = [n for n, v in service.items() if "error" in v] + [
        n for n in ("worker", "tunnel")
        if isinstance(farmd_units.get(n), dict) and "error" in farmd_units[n]]
    if failed_units:
        host_gaps.append(f"systemctl couldn't check: {', '.join(failed_units[:6])}")
    if report["eden_checkouts"] == "unknown":
        host_gaps.append("Eden couldn't be checked")
    if outside:
        host_gaps.append(f"{len(outside)} team agents aren't working in slots")
    if options.io_seconds:
        sample = io_sample(options.io_seconds)
        report["io"] = sample
        if sample.get("incomplete"):
            incomplete = sample["incomplete"]
            assert isinstance(incomplete, list)
            host_gaps.append("the I/O sample is incomplete: "
                             + "; ".join(str(p) for p in incomplete))
    report["gaps"] = host_gaps
    return report


def _main(argv: list[str]) -> int:
    try:
        options = _parse(argv)
    except ConfigError as error:
        message = _shown(str(error))[:1000]
        _emit(_json_document({"schema": "strict-disk-error/v1", "errors": [message],
                         "exit_code": 2}), "the error document")
        _note(f"check.py: {message}")
        return 2
    if options.help:
        return 0 if _emit(HELP, "the help") else 2
    return 0 if _emit(_json_document(_report(options)), "the report") else 2


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)

    def interrupted(signum: int, _frame: object) -> None:
        raise Interrupted(signum)

    previous_term = signal.getsignal(signal.SIGTERM)
    previous_int = signal.getsignal(signal.SIGINT)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    try:
        # The refusal document sits inside this try as well as the
        # report, so a signal blocked on any final document earns the
        # same ending rather than a traceback from an except handler.
        return _main(words)
    except Interrupted as stop:
        _note(f"check.py: interrupted by signal {stop.signum}; no report stands")
        return 128 + stop.signum
    finally:
        signal.signal(signal.SIGTERM, previous_term)
        signal.signal(signal.SIGINT, previous_int)


if __name__ == "__main__":
    raise SystemExit(main())
