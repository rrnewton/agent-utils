#!/usr/bin/env python3
"""The pinned inputs of the pytest/Sapling farm image (#3188).

One parser and one verifier, shared by the operator's build script on
the host and the install step inside the build, so the two can't
disagree about what was checked. The manifest names every fetched
byte by the hash its publisher published; nothing here fetches
anything, because where wheels and a Sapling release may come from is
an operator's decision about their own network route, not a detail a
build script should settle.
"""

from __future__ import annotations

import hashlib
import json
import pathlib
import re
import sys
from dataclasses import dataclass
from typing import cast

SCHEMA = "farmd/pytest-sapling-image-inputs/v1"
_HEX64 = re.compile(r"[0-9a-f]{64}")


@dataclass(frozen=True)
class Input:
    name: str
    version: str
    filename: str
    size: int
    sha256: str
    url: str
    source: str
    role: str


@dataclass(frozen=True)
class Manifest:
    base_image: str
    base_os: str
    base_python: str
    base_git: str
    base_git_package: str
    base_git_note: str
    inputs: tuple[Input, ...]

    def one(self, name: str) -> Input:
        found = [i for i in self.inputs if i.name == name]
        if len(found) != 1:
            raise SystemExit(f"inputs: {name} appears {len(found)} times, want once")
        return found[0]


def _obj(value: object, what: str) -> dict[str, object]:
    if not isinstance(value, dict):
        raise SystemExit(f"inputs: {what} isn't an object")
    return cast("dict[str, object]", value)


def _str(obj: dict[str, object], key: str, what: str) -> str:
    value = obj.get(key)
    if not isinstance(value, str) or not value:
        raise SystemExit(f"inputs: {what}.{key} isn't a non-empty string")
    return value


def _keys(obj: dict[str, object], want: set[str], what: str) -> None:
    if set(obj) != want:
        raise SystemExit(f"inputs: {what} holds {sorted(obj)}, want exactly {sorted(want)}")


def load(path: pathlib.Path) -> Manifest:
    """Parse the manifest strictly: a field nobody reads is a pin
    nobody enforces, so unknown keys refuse beside missing ones, in
    the base block as firmly as in an input row. The descriptive
    base fields ride in the parsed manifest for the same reason."""
    doc = _obj(json.loads(path.read_text()), "manifest")
    if set(doc) != {"schema", "base", "inputs"} or doc.get("schema") != SCHEMA:
        raise SystemExit(f"inputs: want schema {SCHEMA} beside base and inputs, nothing else")
    base = _obj(doc["base"], "base")
    _keys(base, {"image", "os", "python", "git"}, "base")
    image = _str(base, "image", "base")
    name, sep, digest = image.partition("@sha256:")
    if not sep or not name or ":" in name.rsplit("/", 1)[-1] or not _HEX64.fullmatch(digest):
        raise SystemExit(f"inputs: base {image!r} isn't digest-pinned without a tag")
    git = _obj(base.get("git"), "base.git")
    _keys(git, {"version", "package", "note"}, "base.git")
    rows = doc["inputs"]
    if not isinstance(rows, list) or not rows:
        raise SystemExit("inputs: no inputs named")
    inputs: list[Input] = []
    for row in cast("list[object]", rows):
        item = _obj(row, "input")
        _keys(item, {"name", "version", "filename", "size", "sha256", "url", "source", "role"}, "input")
        size = item["size"]
        if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
            raise SystemExit("inputs: size isn't a positive integer")
        got = Input(
            name=_str(item, "name", "input"),
            version=_str(item, "version", "input"),
            filename=_str(item, "filename", "input"),
            size=size,
            sha256=_str(item, "sha256", "input"),
            url=_str(item, "url", "input"),
            source=_str(item, "source", "input"),
            role=_str(item, "role", "input"),
        )
        if pathlib.Path(got.filename).name != got.filename or got.filename.startswith("."):
            raise SystemExit(f"inputs: {got.filename!r} isn't a plain filename")
        if not _HEX64.fullmatch(got.sha256):
            raise SystemExit(f"inputs: {got.name} sha256 isn't 64 lowercase hex")
        if got.role not in ("runtime", "build-bootstrap"):
            raise SystemExit(f"inputs: {got.name} role {got.role!r} isn't named")
        if not got.url.startswith("https://"):
            raise SystemExit(f"inputs: {got.name} url isn't https")
        inputs.append(got)
    for field, seen in (
        ("name", [i.name for i in inputs]),
        ("filename", [i.filename for i in inputs]),
    ):
        if len(set(seen)) != len(seen):
            raise SystemExit(f"inputs: a {field} repeats")
    manifest = Manifest(
        base_image=image,
        base_os=_str(base, "os", "base"),
        base_python=_str(base, "python", "base"),
        base_git=_str(git, "version", "base.git"),
        base_git_package=_str(git, "package", "base.git"),
        base_git_note=_str(git, "note", "base.git"),
        inputs=tuple(inputs),
    )
    # The recipe's own shape, so a manifest edit can't quietly drop
    # the runner's toolchain or smuggle a second installer in.
    if [i.name for i in inputs if i.role == "build-bootstrap"] != ["pip"]:
        raise SystemExit("inputs: pip is the one build bootstrap")
    for name in ("pytest", "sapling"):
        manifest.one(name)
    return manifest


def verify(manifest: Manifest, directory: pathlib.Path) -> list[str]:
    """Check every named file in `directory`, and refuse extra ones.

    Extra bytes matter as much as wrong ones here: the install step
    resolves pytest's closure from this directory with `--no-index`,
    so an unlisted wheel sitting beside the pinned ones is a package
    the manifest never agreed to.
    """
    if not directory.is_dir():
        raise SystemExit(
            f"inputs: {directory} isn't a directory; fetch the manifest's "
            "urls through your own sanctioned route first (see README.md)"
        )
    present = sorted(p.name for p in directory.iterdir())
    want = sorted(i.filename for i in manifest.inputs)
    if present != want:
        raise SystemExit(
            f"inputs: {directory} holds {present}, want exactly {want}"
        )
    lines: list[str] = []
    for item in manifest.inputs:
        path = directory / item.filename
        if path.is_symlink() or not path.is_file():
            raise SystemExit(f"inputs: {item.filename} isn't a regular file")
        digest = hashlib.sha256()
        with path.open("rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                digest.update(chunk)
        if path.stat().st_size != item.size or digest.hexdigest() != item.sha256:
            raise SystemExit(
                f"inputs: {item.filename} is {path.stat().st_size} bytes "
                f"sha256 {digest.hexdigest()}, want {item.size} and "
                f"{item.sha256}; refusing bytes the publisher didn't name"
            )
        lines.append(f"OK {item.name} {item.version} {item.size} {item.sha256}")
    return lines


def main(argv: list[str]) -> int:
    here = pathlib.Path(__file__).resolve().parent
    directory = pathlib.Path(argv[1]) if len(argv) > 1 else here / "inputs"
    manifest = load(here / "inputs.json")
    print(f"base {manifest.base_image}")
    for line in verify(manifest, directory):
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
