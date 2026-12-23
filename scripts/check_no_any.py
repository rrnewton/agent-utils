#!/usr/bin/env python3
"""Reject use of ``typing.Any`` in repository Python source.

Mypy strict mode deliberately permits dynamic library boundaries to be pinned immediately to
``object`` (for example ``raw: object = json.loads(text)``). This companion check ensures nobody
sidesteps that narrowing discipline by importing or referring to ``Any`` in annotations or code.
Comments and documentation may still explain the rule.

Each PATH is a Python file or a directory searched recursively for them, skipping
caches, virtual environments and build output. A path that doesn't exist, isn't
Python, or holds no Python file is a usage error rather than a clean check of
nothing, because a typo used to pass with zero files read (#3367 check-cli-help).

Usage:
    python3 scripts/check_no_any.py [PATH ...]

Exit codes: 0 no file uses `typing.Any`, 1 a file uses it or can't be read or
parsed, 2 a bad command line.
"""

from __future__ import annotations

import argparse
import ast
import sys
from collections.abc import Iterable, Sequence
from pathlib import Path


_IGNORED_DIRS = frozenset(
    {
        ".git",
        ".mypy_cache",
        ".pytest_cache",
        ".venv",
        "__pycache__",
        "build",
        "dist",
        "node_modules",
        "venv",
    }
)


def _python_files(paths: Iterable[Path]) -> list[Path]:
    files: set[Path] = set()
    for path in paths:
        if path.is_dir():
            files.update(
                item
                for item in path.rglob("*.py")
                if item.is_file() and not _IGNORED_DIRS.intersection(item.parts)
            )
        elif path.suffix == ".py" and path.is_file():
            files.add(path)
    return sorted(files)


def _violations(path: Path) -> list[str]:
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError, UnicodeDecodeError) as exc:
        # A file nobody could parse hasn't passed, and the person debugging the
        # check needs its name rather than a traceback out of the checker.
        return [f"{path}: can't read or parse it: {exc}"]
    result: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module in ("typing", "typing_extensions"):
            for alias in node.names:
                if alias.name == "Any":
                    result.append(f"{path}:{node.lineno}: importing typing.Any is forbidden")
        elif isinstance(node, ast.Name) and node.id == "Any":
            result.append(f"{path}:{node.lineno}: typing.Any reference is forbidden")
        elif isinstance(node, ast.Attribute) and node.attr == "Any":
            result.append(f"{path}:{node.lineno}: .Any reference is forbidden")
    return sorted(set(result))


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "paths",
        nargs="*",
        type=Path,
        metavar="PATH",
        help="Python files and directories to search (default: py scripts cross, "
        "relative to the current directory)",
    )
    args = parser.parse_args(argv)
    roots = args.paths or [Path("py"), Path("scripts"), Path("cross")]
    files: list[Path] = []
    for root in roots:
        if not root.exists():
            parser.error(f"{root}: no such file or directory")
        if root.is_file() and root.suffix != ".py":
            parser.error(f"{root}: not a Python file")
        if not root.is_dir() and not root.is_file():
            parser.error(f"{root}: not a file or a directory")
        found = _python_files([root])
        if not found:
            parser.error(f"{root}: holds no Python files outside the ignored directories")
        files.extend(found)
    files = sorted(set(files))
    failures = [message for path in files for message in _violations(path)]
    if failures:
        print("check-no-any: FAIL", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    print(f"check-no-any: ok — {len(files)} Python files contain no typing.Any")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
