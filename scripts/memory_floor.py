#!/usr/bin/env python3
"""Shared host memory floor: the single source both teams read (#2062).

File contract (the whole contract; reimplementing it needs only this):

  Path: ~/.local/etc/host-limits/memory-floor.toml
        (override $MEMORY_FLOOR_CONFIG; per-host, never synced)
  Keys (TOML, all optional; an absent key takes the default):
    version = 1
    heavy_min_gib = 64            # heavy floor is at least this
    heavy_percent_of_total = 10   # ... and at least this % of MemTotal
    light_floor_gib = 16
    poll_s = 5
  The file holds ONLY host floors. It never holds a job's need: each
  caller passes its own need, and admission is

      MemAvailable - need >= floor(class)

  with floor(heavy) = max(heavy_min_gib, heavy_percent_of_total% of
  MemTotal) and floor(light) = light_floor_gib, all from the live
  /proc/meminfo (override $MEMORY_FLOOR_MEMINFO, or --meminfo).

A missing file means the defaults above (the agreed contract: both
teams get the same floors out of the box, and an operator places the
file only to change them). A file that exists but is malformed, and a
meminfo that cannot be parsed, refuse with exit 2 (fail closed),
never a silent admit.

Usage (the tiny shared reader either team can call):
  memory_floor.py check --class heavy --need-gib 32 [--meminfo PATH]
      prints one JSON line {mem_available_gib, mem_total_gib,
      floor_gib, need_gib, class, admit, margin_gib, source};
      exit 0 admit, 78 not yet, 2 malformed config or meminfo.
  memory_floor.py wait (same flags) polls poll_s until admitted,
      printing each changed verdict, then exits 0.

The verdict line above is the contract other programs already parse,
so it doesn't move. ``--json`` names that line -- it adds
``memory-floor-verdict/v1`` and the command -- and it's the spelling
that also answers a refusal, with one ``memory-floor-error/v1``
document carrying the same words stderr got. ``wait`` streams, so
each changed verdict is a line of its own and a refusal is the last
line. A path somebody named must not be empty, either: ``--config=``
isn't the host file, and ``--meminfo=`` isn't /proc. ``poll_s`` is
clamped where the file is read, to 0.1 through 60 seconds with 0
still taking the default, because the gate sleeps on the value this
module returns and neither wait can use an interval Python won't
sleep or one that isn't pacing at all. Output that can't be written
exits 2, whatever the verdict was.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn, TextIO

if sys.version_info >= (3, 11):
    import tomllib
else:  # Python 3.10: the tomli package provides the same API
    import tomli as tomllib

DEFAULT_CONFIG = Path("~/.local/etc/host-limits/memory-floor.toml")
DEFAULT_MEMINFO = Path("/proc/meminfo")

HEAVY_MIN_GIB = 64.0
HEAVY_PERCENT_OF_TOTAL = 10.0
LIGHT_FLOOR_GIB = 16.0
POLL_S = 5.0
# The ceiling sits well under the gate's 300-second error persistence,
# so a gate that loses its floor wakes to notice rather than sleeping
# far past the point where it should have refused. The floor keeps a
# wait paced on a hot machine.
POLL_MIN_S = 0.1
POLL_MAX_S = 60.0

_ALLOWED_KEYS = {"version", "heavy_min_gib", "heavy_percent_of_total",
                 "light_floor_gib", "poll_s"}
_CLASSES = ("heavy", "light")


class MemoryFloorError(Exception):
    """The floor config or meminfo exists but cannot be used as written."""


def _brief(value: object) -> str:
    """A value for an error message, capped: a corrupt file doesn't
    get to choose how long the refusal is."""
    try:
        shown = repr(value)
    except RecursionError:
        return "<nested too deeply>"
    return shown if len(shown) <= 80 else shown[:77] + "..."


@dataclass(frozen=True)
class FloorConfig:
    heavy_min_gib: float = HEAVY_MIN_GIB
    heavy_percent_of_total: float = HEAVY_PERCENT_OF_TOTAL
    light_floor_gib: float = LIGHT_FLOOR_GIB
    poll_s: float = POLL_S
    source: str = "defaults"

    def floor_gib(self, cls: str, mem_total_gib: float) -> float:
        if cls == "heavy":
            return max(self.heavy_min_gib,
                       self.heavy_percent_of_total / 100.0 * mem_total_gib)
        if cls == "light":
            return self.light_floor_gib
        raise MemoryFloorError(f"unknown memory class {cls!r} (heavy or light)")


def _path(explicit: str | None, env: str, default: Path, flag: str) -> Path:
    # Only an explicit empty refuses. An empty environment variable
    # still reads as unset, the way the other reader of this contract
    # has it, because timers export blanks they never meant.
    if explicit == "":
        raise MemoryFloorError(f"{flag} must not be empty")
    from_env = os.environ.get(env)
    chosen: str | Path = explicit or from_env or default
    label = flag if explicit else f"${env}" if from_env else flag
    try:
        return Path(chosen).expanduser()
    except RuntimeError as exc:
        # A user who doesn't exist: expanduser can't determine a home.
        raise MemoryFloorError(
            f"{label} path {_brief(str(chosen))} cannot be expanded: {exc}") from exc


def config_path(explicit: str | None = None) -> Path:
    return _path(explicit, "MEMORY_FLOOR_CONFIG", DEFAULT_CONFIG, "--config")


def meminfo_path(explicit: str | None = None) -> Path:
    return _path(explicit, "MEMORY_FLOOR_MEMINFO", DEFAULT_MEMINFO, "--meminfo")


def load_config(explicit: str | None = None) -> FloorConfig:
    """The host floor: the file's values, or the defaults when absent.

    A present-but-malformed file raises MemoryFloorError: a floor an
    operator tried to set must never silently vanish.
    """
    path = config_path(explicit)
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return FloorConfig(source=f"defaults (no floor file at {path})")
    except (OSError, UnicodeError) as exc:
        raise MemoryFloorError(f"memory floor config {path} is unreadable: {exc}") from exc
    try:
        raw = tomllib.loads(text)
    except (ValueError, RecursionError) as exc:
        # TOMLDecodeError, the plain ValueError tomllib lets through
        # for an integer past the conversion limit, and nesting deep
        # enough to exhaust the parser's own recursion, on any key.
        raise MemoryFloorError(f"memory floor config {path} is not TOML: "
                                   f"{str(exc)[:200]}") from exc
    unknown = set(raw) - _ALLOWED_KEYS
    if unknown:
        raise MemoryFloorError(
            f"memory floor config {path} may only set {sorted(_ALLOWED_KEYS)}; "
            f"got {_brief(sorted(unknown))}")
    version = raw.get("version", 1)
    if version != 1:
        raise MemoryFloorError(f"memory floor config {path}: version must be 1, "
                                   f"not {_brief(version)}")

    def _num(key: str, default: float) -> float:
        value = raw.get(key, default)
        # Non-finite values refuse: nan compares false against every
        # floor and would silently weaken it, inf would block forever.
        converted: float | None = None
        if not isinstance(value, bool) and isinstance(value, (int, float)):
            try:
                converted = float(value)  # isfinite raises on a huge int
            except OverflowError:
                converted = None
        if converted is None or not math.isfinite(converted) or converted < 0:
            raise MemoryFloorError(
                f"memory floor config {path}: {key} must be a finite, "
                f"non-negative number, not {_brief(value)}")
        return converted

    heavy_min = _num("heavy_min_gib", HEAVY_MIN_GIB)
    heavy_percent = _num("heavy_percent_of_total", HEAVY_PERCENT_OF_TOTAL)
    light = _num("light_floor_gib", LIGHT_FLOOR_GIB)
    poll = _num("poll_s", POLL_S)
    # Clamped, not refused: 0 already takes the default, and a check
    # shouldn't fail over an interval it never uses. The bound belongs
    # here rather than in either wait, because the gate caches this
    # value at startup and sleeps on it itself.
    return FloorConfig(
        heavy_min_gib=heavy_min,
        heavy_percent_of_total=heavy_percent,
        light_floor_gib=light,
        poll_s=POLL_S if poll == 0 else min(max(poll, POLL_MIN_S), POLL_MAX_S),
        source=str(path),
    )


def parse_meminfo(text: str) -> tuple[float, float]:
    """(MemAvailable GiB, MemTotal GiB) from /proc/meminfo text."""
    found: dict[str, float] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[0] in ("MemTotal:", "MemAvailable:"):
            try:
                kib = float(parts[1])
            except ValueError:
                continue
            if not math.isfinite(kib) or kib < 0:
                # No token in the message: a corrupt file can make it
                # as long as it likes.
                raise MemoryFloorError(f"meminfo {parts[0]} is not a finite, "
                                       "non-negative number")
            found[parts[0]] = kib / (1024.0 * 1024.0)  # kB -> GiB
    if "MemTotal:" not in found or "MemAvailable:" not in found:
        raise MemoryFloorError("meminfo lacks MemTotal or MemAvailable")
    return found["MemAvailable:"], found["MemTotal:"]


def read_meminfo(explicit: str | None = None) -> tuple[float, float]:
    path = meminfo_path(explicit)
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as exc:
        raise MemoryFloorError(f"meminfo {path} is unreadable: {exc}") from exc
    try:
        return parse_meminfo(text)
    except MemoryFloorError as exc:
        raise MemoryFloorError(f"meminfo {path}: {exc}") from exc


def check(cls: str, need_gib: float, config: FloorConfig | None = None,
          meminfo: str | None = None) -> dict[str, object]:
    """One admission verdict; `config=None` loads the host file."""
    if cls not in _CLASSES:
        raise MemoryFloorError(f"unknown memory class {cls!r} (heavy or light)")
    if not math.isfinite(need_gib) or need_gib < 0:
        raise MemoryFloorError(f"need must be a finite, non-negative number, not {need_gib}")
    cfg = load_config() if config is None else config
    available, total = read_meminfo(meminfo)
    floor = cfg.floor_gib(cls, total)
    margin = (available - need_gib) - floor
    if not (math.isfinite(floor) and math.isfinite(margin)):
        # Finite inputs can still overflow here, and Infinity isn't
        # JSON. Refusing fails closed, the way a malformed floor does.
        raise MemoryFloorError(
            "the floor and the need are too large to compare against "
            f"{total:g} GiB of memory")
    return {"class": cls, "need_gib": need_gib, "floor_gib": round(floor, 3),
            "mem_available_gib": round(available, 3),
            "mem_total_gib": round(total, 3), "admit": margin >= 0,
            # A need larger than MemTotal - floor can never be admitted;
            # callers must not wait forever on it (they admit with a
            # logged warning instead).
            "never_admissible": need_gib > total - floor,
            "margin_gib": round(margin, 3), "source": cfg.source}


def _shown(text: str) -> str:
    """``text`` with each lone surrogate as literal ``\\udcXX`` spelling.

    Only text from the operating system reaches here, and a name or an
    argument that isn't UTF-8 arrives surrogateescaped, which no
    strict JSON caller can read back. Valid text is unchanged.
    """
    return "".join(f"\\u{ord(c):04x}" if 0xD800 <= ord(c) <= 0xDFFF else c
                   for c in text)


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.

    A descriptor rather than sys.stdout, because a closed one leaves
    sys.stdout as None and argparse then sends the help to stderr at
    exit 0. Backslashreplace is the handler Python gives stderr, so a
    word that isn't UTF-8 keeps the literal \\udcXX spelling argparse
    used to write -- the one ``_shown`` puts in the document, where
    surrogateescape would put the raw byte back instead. Nothing the
    tool prints gives anything up for it, since documents have already
    been through ``_shown`` and the helps are ASCII.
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


def _stderr(text: str) -> None:
    """Best effort: a stderr that can't be written doesn't move an
    exit the product already earned, in either direction."""
    _write(2, text)


def _stdout(text: str, what: str) -> bool:
    """The product, checked. A full disk or a broken pipe means the
    caller didn't get an answer, so the exit that answer carried
    can't stand; the reason goes where it can still be written."""
    failure = _write(1, text)
    if failure is None:
        return True
    _stderr(f"memory-floor: cannot write {what} to stdout: {failure}\n")
    return False


def _emit(document: dict[str, object], what: str) -> bool:
    return _stdout(json.dumps({k: _shown(v) if isinstance(v, str) else v
                               for k, v in document.items()},
                              sort_keys=True, allow_nan=False) + "\n", what)


def _json_in_argv(argv: list[str]) -> bool:
    """Whether argv asks for JSON, for an error the parser raises itself.

    Only the exact ``--json`` counts, and only before ``--``.
    Argparse never swallows a bare ``--json`` as another flag's value,
    so the flag behind a bad word still counts, while
    ``--config=--json`` is an inline path and ``--json=1`` stays a
    usage error. An abbreviation still works on a line that parses.
    """
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


def _error(command: str | None, message: str) -> bool:
    return _emit({"schema": "memory-floor-error/v1", "command": command,
                  "message": message, "exit_code": 2}, "the error document")


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []
    namespace: argparse.Namespace | None = None

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        if _json_in_argv(self.words):
            # The parser's own state, not a scan: argparse parsed the
            # command in "--bogus check --json" and refused only the
            # extra word, where "bogus check --json" never named one,
            # and no plain scan of the words can tell those apart.
            parsed = getattr(self.namespace, "action", None)
            _error(parsed if parsed in ("check", "wait") else None, message)
        # Argparse's own refusal, in its ordinary form, whether or not
        # the document above reached the caller.
        _stderr(self.format_usage())
        _stderr(f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def _verdict(verdict: dict[str, object], command: str, as_json: bool) -> bool:
    if as_json:
        verdict = {"schema": "memory-floor-verdict/v1",
                   "command": command, **verdict}
    return _emit(verdict, "the verdict")


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    parser = _Parser(
        prog="memory_floor",
        description="Shared host memory-floor admission (#2062); see the file header "
                    "for the file contract both teams read.")
    parser.words = words
    namespace = argparse.Namespace()
    parser.namespace = namespace
    sub = parser.add_subparsers(dest="action", required=True,
                                parser_class=_Parser)
    for name, help_text, description_text in (
        ("check", "print one JSON verdict (exit 0 admit, 78 not yet)",
         "Print one JSON admission verdict for a --class job needing --need-gib "
         "against the shared host memory floor (MemAvailable - need >= floor, from "
         "--config/--meminfo or their defaults); exit 0 admit, 78 not yet, "
         "2 malformed config or meminfo, or output that can't be written."),
        ("wait", "poll until admitted, printing changed verdicts",
         "Poll the shared host memory-floor admission for a --class job needing "
         "--need-gib every poll_s (clamped to 0.1 through 60 seconds where the "
         "file is read, with 0 taking the default), printing each changed JSON "
         "verdict, and exit 0 once admitted; malformed config or meminfo, and "
         "output that can't be written, exit 2."),
    ):
        cmd = sub.add_parser(name, help=help_text, description=description_text)
        cmd.words = words
        cmd.namespace = namespace
        cmd.add_argument("--class", dest="cls", choices=_CLASSES, required=True,
                         help="heavy: a validation, full build or test run; "
                              "light: a single check or rerun step")
        cmd.add_argument("--need-gib", type=float, required=True,
                         help="this job's own need in GiB (its MemoryMax, its measured "
                              "peak, or a caller's estimate); admission is "
                              "MemAvailable - need >= floor")
        cmd.add_argument("--config", default=None,
                         help="floor file (default $MEMORY_FLOOR_CONFIG or "
                              "~/.local/etc/host-limits/memory-floor.toml)")
        cmd.add_argument("--meminfo", default=None,
                         help="meminfo file (default $MEMORY_FLOOR_MEMINFO or /proc/meminfo); "
                              "the test hook for a fake /proc/meminfo")
        cmd.add_argument("--json", action="store_true",
                         help="name the verdict memory-floor-verdict/v1, with the "
                              "command beside it, and answer a refusal with one "
                              "memory-floor-error/v1 document carrying the same "
                              "words stderr got; wait streams a line per changed "
                              "verdict and ends with the error document if it "
                              "loses its floor. Without it the verdict line is "
                              "the one callers already parse")
    args = parser.parse_args(words, namespace)
    empty = [flag for flag, value in (("--config", args.config),
                                      ("--meminfo", args.meminfo)) if value == ""]
    if empty:
        message = f"{' and '.join(empty)} must not be empty"
        if args.json:
            _error(args.action, message)
        _stderr(f"memory-floor: {message}\n")
        return 2
    try:
        cfg = load_config(args.config)
        if args.action == "check":
            verdict = check(args.cls, args.need_gib, cfg, args.meminfo)
            if not _verdict(verdict, args.action, args.json):
                return 2
            return 0 if verdict["admit"] else 78
        last: dict[str, object] | None = None
        while True:
            verdict = check(args.cls, args.need_gib, cfg, args.meminfo)
            # Reload the file each poll: an operator raising a floor
            # takes effect on waiters without anyone re-queueing.
            cfg = load_config(args.config)
            # The whole verdict: the header promises a line per changed
            # verdict, and MemTotal can move without the margin doing.
            if verdict != last:
                if not _verdict(verdict, args.action, args.json):
                    return 2
                last = verdict
            if verdict["admit"]:
                return 0
            time.sleep(cfg.poll_s)
    except MemoryFloorError as exc:
        if args.json:
            _error(args.action, str(exc))
        _stderr(f"memory-floor: {_shown(str(exc))}\n")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
