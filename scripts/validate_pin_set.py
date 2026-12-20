"""The validate pin set as a pure hash over a tree (#3183).

This is only the hash from the #3149 design. It doesn't read a checkout,
build a snapshot, or know whether anyone holds the result, because the
sampler, wrapper, and provisioner all need the same answer from the
bundle's tree and none of them should trust a lane's working copy.

Chromium revisions arrive as arguments, and each one is exactly the
base ``revision`` string of the ``chromium`` entry in that Playwright's
``browsers.json``: the npm package the timeline pin selects, and the
Python package inside the image. Platform overrides and the
headless-shell entry don't belong here, because platform lives in the
channel index. That also means a sampler needs an image identity
before it can compute a routing hint at all.
"""
from __future__ import annotations

import hashlib
import re
from collections.abc import Mapping

SCHEMA = "agent-utils-validate-pin-set/v2"
_FILES = (
    ("rs-cargo-lock", "rs/Cargo.lock"),
    ("vibe-talk-cargo-lock", "vibe-talk/Cargo.lock"),
    ("timeline-package", "py/tests/js/browser/package.json"),
    ("contract-package", "vibe-talk/contract/package.json"),
    ("contract-lock", "vibe-talk/contract/package-lock.json"),
    ("python-tools", "validation/python-tools.txt"),
)
_NODE_SCRIPT = "scripts/provision-node22"
_REVISION = re.compile(r"[1-9][0-9]{0,9}")


class Refusal(ValueError):
    """A tree whose pin set can't be named exactly."""


def _field(out: bytearray, value: bytes) -> None:
    out += len(value).to_bytes(8, "big")
    out += value


def _node_pin(script: bytes) -> bytes:
    try:
        text = script.decode("utf-8", errors="strict")
    except UnicodeDecodeError as error:
        raise Refusal("node-pin:encoding") from error
    values = []
    remainder = "\n".join(
        line for line in text.splitlines() if not line.lstrip().startswith("#"))
    for name, pattern in (
            ("NODE_VERSION", r"(?m)^NODE_VERSION=([0-9]+\.[0-9]+\.[0-9]+)$"),
            ("SHA256_LINUX_X64", r"(?m)^SHA256_LINUX_X64=([0-9a-f]{64})$"),
            ("SHA256_LINUX_ARM64", r"(?m)^SHA256_LINUX_ARM64=([0-9a-f]{64})$")):
        found = re.findall(pattern, text)
        # Command position in Bash is a grammar, so this doesn't enumerate
        # it. Outside the canonical line and full-line comments, every
        # occurrence must be a read; case arms, second assignments,
        # comments and strings naming NAME=, and bare mutators all refuse.
        rest = re.sub(pattern, "", remainder, count=1) if len(found) == 1 else remainder
        rest = re.sub(rf"\$(?:\{{[# !]*)?{name}\b(?![:+]?=)", "", rest)
        if len(found) != 1 or re.search(rf"\b{name}\b", rest):
            raise Refusal(f"node-pin:{name}")
        values.append(found[0])
    out = bytearray()
    for value in values:
        _field(out, value.encode())
    return bytes(out)


def pin_set(tree: Mapping[str, bytes], *, chromium_npm: str,
            chromium_python: str) -> dict[str, object]:
    """Hash one tree's pins, refusing anything missing or ambiguous."""
    pins: list[tuple[str, bytes]] = []
    for name, path in (*_FILES, ("node", _NODE_SCRIPT)):
        content = tree.get(path)
        if not isinstance(content, bytes) or not content:
            raise Refusal(f"missing-pin:{path}")
        pins.append((name, _node_pin(content) if name == "node" else content))
    for name, revision in (("chromium-npm", chromium_npm),
                           ("chromium-python", chromium_python)):
        if not isinstance(revision, str) or not _REVISION.fullmatch(revision):
            raise Refusal(f"missing-pin:{name}")
        pins.append((name, revision.encode()))
    out = bytearray(SCHEMA.encode())
    out.append(0)
    out += len(pins).to_bytes(8, "big")
    records = []
    for name, content in pins:
        digest = hashlib.sha256(content).digest()
        _field(out, name.encode())
        out += digest
        records.append({"name": name, "sha256": digest.hex()})
    return {"schema": SCHEMA, "pin_set_sha256": hashlib.sha256(bytes(out)).hexdigest(),
            "pins": records}
