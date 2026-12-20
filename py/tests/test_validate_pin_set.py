"""The pin-set hash (#3183), from tree fixtures only."""
from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import validate_pin_set as pins  # noqa: E402


def _tree() -> dict[str, bytes]:
    root = Path(__file__).resolve().parents[2]
    paths = [path for _name, path in pins._FILES] + [pins._NODE_SCRIPT]
    return {path: (root / path).read_bytes() for path in paths}


def _hash(tree: dict[str, bytes] | None = None, **changes: str) -> dict[str, object]:
    values = {"chromium_npm": "1148", "chromium_python": "1148", **changes}
    return pins.pin_set(_tree() if tree is None else tree, **values)


def test_the_real_tree_hashes_deterministically() -> None:
    first, second = _hash(), _hash(dict(reversed(list(_tree().items()))))
    assert first == second
    records = first["pins"]
    assert isinstance(records, list)
    assert [item["name"] for item in records] == [
        "rs-cargo-lock", "vibe-talk-cargo-lock", "timeline-package",
        "contract-package", "contract-lock", "python-tools", "node",
        "chromium-npm", "chromium-python"]


def test_every_pin_moves_the_hash_and_unrelated_files_do_not() -> None:
    base = _hash()["pin_set_sha256"]
    for path in _tree():
        tree = _tree()
        tree[path] = tree[path] + b"\n# moved\n" if "node22" not in path else tree[path].replace(
            b"NODE_VERSION=", b"NODE_VERSION=9", 1)
        assert _hash(tree)["pin_set_sha256"] != base, path
    assert _hash(chromium_npm="1149")["pin_set_sha256"] != base
    assert _hash(chromium_python="1149")["pin_set_sha256"] != base
    tree = {**_tree(), "scripts/gate.py": b"unrelated", "validation.dag.yaml": b"graph"}
    assert _hash(tree)["pin_set_sha256"] == base


def test_missing_and_ambiguous_pins_refuse() -> None:
    for path in _tree():
        tree = _tree()
        del tree[path]
        with pytest.raises(pins.Refusal, match="missing-pin"):
            _hash(tree)
    tree = _tree()
    tree[pins._NODE_SCRIPT] += b"\nNODE_VERSION=1.2.3\n"
    with pytest.raises(pins.Refusal, match="node-pin:NODE_VERSION"):
        _hash(tree)
    tree = _tree()
    tree[pins._NODE_SCRIPT] = tree[pins._NODE_SCRIPT].replace(b"SHA256_LINUX_X64=", b"X=", 1)
    with pytest.raises(pins.Refusal, match="node-pin:SHA256_LINUX_X64"):
        _hash(tree)
    for revision in ("", "has space", "../x", "x" * 129):
        with pytest.raises(pins.Refusal, match="missing-pin:chromium-npm"):
            _hash(chromium_npm=revision)


GOLDEN = {'schema': 'agent-utils-validate-pin-set/v2', 'pin_set_sha256': 'dae0b33083ef8f0bf827b44443a7cc96eb10f2cb406969063adfc26cf910caa9', 'pins': [{'name': 'rs-cargo-lock', 'sha256': '87d58e41981bb3837a10567b5c8fcb218e30a0b07b42e90889fb9e044c650d4e'}, {'name': 'vibe-talk-cargo-lock', 'sha256': 'd9c594aebae6c2cd2803bd0eb436afa69c993c25737772663558cc895961ce64'}, {'name': 'timeline-package', 'sha256': 'f48b67e5d7a6c997785ce6d6d946b59338233f39949e1924a6b01309dcac585b'}, {'name': 'contract-package', 'sha256': '078d8703442d5de37ce99661588bb9b3ed0abfc76152a5d1408a9b34cf4db5a5'}, {'name': 'contract-lock', 'sha256': '74561504b80cadbb21beb217cfa8cb01dbbb544a4880482c2fa95311ce685550'}, {'name': 'python-tools', 'sha256': '49a065a7edd62f7488a7b8bc98a4d7a0fcfcebfab1a5750251421123266c8503'}, {'name': 'node', 'sha256': '2cdf0903a2d4e8f6a5b74d01d3f59b34782f1ddf0b8c6252ffb2d0e571271f02'}, {'name': 'chromium-npm', 'sha256': '542cacae1d41132ac9e10320dc19210336f60ee3b2d5bb64838eff7556132823'}, {'name': 'chromium-python', 'sha256': '15197cf7214b58e67cae565e573ffd9aa44bcb81f8ee5d7185dfe8da0a16ef43'}]}


def _synthetic() -> dict[str, bytes]:
    return {
        "rs/Cargo.lock": b"rs lock\n",
        "vibe-talk/Cargo.lock": b"vt lock\n",
        "py/tests/js/browser/package.json": b'{"@playwright/test":"1.61.0"}\n',
        "vibe-talk/contract/package.json": b'{"contract":true}\n',
        "vibe-talk/contract/package-lock.json": b'{"lock":1}\n',
        "validation/python-tools.txt": b"mypy==1.18.2\n",
        "scripts/provision-node22": (
            b"#!/bin/sh\nNODE_VERSION=22.1.2\n"
            b"SHA256_LINUX_X64=" + b"a" * 64 + b"\n"
            b"SHA256_LINUX_ARM64=" + b"b" * 64 + b"\n"),
    }


def test_golden_canonical_bytes() -> None:
    got = pins.pin_set(_synthetic(), chromium_npm="1148", chromium_python="1200")
    assert got == GOLDEN


@pytest.mark.parametrize("line", [
    "NODE_VERSION=99.0.0 ", 'NODE_VERSION="99.0.0"', "export NODE_VERSION=99.0.0",
    "  NODE_VERSION=99.0.0", "NODE_VERSION=99.0.0 # moved", "NODE_VERSION+=9",
    'SHA256_LINUX_X64="' + "0" * 64 + '"', "SHA256_LINUX_X64=" + "A" * 64,
    "true; NODE_VERSION=99.0.0",
])
def test_second_node_assignment_any_spelling_refuses(line: str) -> None:
    tree = _synthetic()
    tree[pins._NODE_SCRIPT] += (line + "\n").encode()
    with pytest.raises(pins.Refusal, match="node-pin"):
        pins.pin_set(tree, chromium_npm="1148", chromium_python="1200")


def test_revision_form_swaps_and_edges() -> None:
    base = pins.pin_set(_synthetic(), chromium_npm="1148", chromium_python="1200")
    swapped = pins.pin_set(_synthetic(), chromium_npm="1200", chromium_python="1148")
    assert swapped["pin_set_sha256"] != base["pin_set_sha256"]
    tree = _synthetic()
    tree["rs/Cargo.lock"], tree["vibe-talk/Cargo.lock"] = (
        tree["vibe-talk/Cargo.lock"], tree["rs/Cargo.lock"])
    assert pins.pin_set(tree, chromium_npm="1148",
                        chromium_python="1200")["pin_set_sha256"] != base["pin_set_sha256"]
    for field in (b"a" * 64, b"b" * 64):
        tree = _synthetic()
        tree[pins._NODE_SCRIPT] = tree[pins._NODE_SCRIPT].replace(field, b"c" * 64)
        assert pins.pin_set(tree, chromium_npm="1148",
                            chromium_python="1200")["pin_set_sha256"] != base["pin_set_sha256"]
    for revision in ("01148", "1148.0", "v1148", "chromium-1148", "131.0.6778.33"):
        with pytest.raises(pins.Refusal):
            pins.pin_set(_synthetic(), chromium_npm=revision, chromium_python="1200")
    tree = _synthetic(); tree["rs/Cargo.lock"] = b""
    with pytest.raises(pins.Refusal, match="missing-pin"):
        pins.pin_set(tree, chromium_npm="1148", chromium_python="1200")
    tree = _synthetic(); tree[pins._NODE_SCRIPT] += b"\xff"
    with pytest.raises(pins.Refusal, match="node-pin:encoding"):
        pins.pin_set(tree, chromium_npm="1148", chromium_python="1200")
    with pytest.raises(pins.Refusal, match="missing-pin:chromium-python"):
        pins.pin_set(_synthetic(), chromium_npm="1148", chromium_python="bogus!")


@pytest.mark.parametrize("line", [
    'case x in x) NODE_VERSION=99.0.0 ;; esac',
    'arch=x64 NODE_VERSION=99.0.0',
    'else NODE_VERSION=99.0.0', 'declare NODE_VERSION=99.0.0',
    'NODE_VERSION[0]=99.0.0', 'for NODE_VERSION in 99.0.0; do :; done',
    'read NODE_VERSION', 'unset NODE_VERSION', 'printf -v NODE_VERSION 99',
    'echo "NODE_VERSION=99.0.0"', 'true # NODE_VERSION=99.0.0',
])
def test_node_mutators_anywhere_refuse(line: str) -> None:
    tree = _synthetic()
    tree[pins._NODE_SCRIPT] += (line + "\n").encode()
    with pytest.raises(pins.Refusal, match="node-pin"):
        pins.pin_set(tree, chromium_npm="1148", chromium_python="1200")


def test_real_case_arm_override_refuses() -> None:
    tree = _tree()
    tree[pins._NODE_SCRIPT] = tree[pins._NODE_SCRIPT].replace(
        b"Linux-x86_64) arch=x64", b"Linux-x86_64) NODE_VERSION=99.0.0 arch=x64")
    with pytest.raises(pins.Refusal, match="node-pin:NODE_VERSION"):
        _hash(tree)
