"""The shared link matrix: one table of routed links both lifecycle editions must judge the same way (#3472).

`rs/wrkslotsd/src/routed_link_matrix.json` lists links and markers (nested and flat slots, fenced
slots, populated submodules, dangling and foreign links, corrupt markers of every kind, a parent that
leaves the checkout, a checkout name that is not UTF-8) with whether each is an exact routed link. The
Rust edition's unit tests read the same file, so a disagreement between the editions fails one of the
two suites. Each case is built on disk as the file's own `doc` field says.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

from wrkslots import targetroute

MATRIX_PATH = Path(__file__).resolve().parents[3] / "rs" / "wrkslotsd" / "src" / "routed_link_matrix.json"
PROJECT_SLUG = "project-1"
CASE_KEYS = {
    "name", "layout", "fenced", "route", "link", "store_exists", "marker", "marker_text", "marker_hex",
    "parent_escape", "submodule", "checkout_name_hex", "expect",
}
LINKS = {"store", "other-route", "foreign", "copied-store", "relative-store", "store-slash", "ancestor-store"}
MARKERS = {
    "absent", "ok", "wrong-checkout", "text", "non-utf8", "nan", "overflow", "surrogate", "array", "no-checkout", "checkout-number",
}


def _no_duplicates(pairs: list[tuple[str, object]]) -> dict[str, object]:
    keys = [key for key, _value in pairs]
    assert len(keys) == len(set(keys)), f"duplicate keys in the matrix: {keys}"
    return dict(pairs)


def _no_constants(name: str) -> object:
    raise AssertionError(f"the matrix must be strict JSON, found the constant {name}")


def load_matrix() -> list[dict[str, object]]:
    document = json.loads(
        MATRIX_PATH.read_text(encoding="utf-8"), object_pairs_hook=_no_duplicates, parse_constant=_no_constants
    )
    assert isinstance(document, dict) and isinstance(document["doc"], str)
    cases = document["cases"]
    assert isinstance(cases, list)
    loaded: list[dict[str, object]] = []
    for case in cases:
        assert isinstance(case, dict)
        loaded.append({str(key): value for key, value in case.items()})
    return loaded


CASES = load_matrix()


def text_of(case: dict[str, object], key: str, default: str = "") -> str:
    value = case.get(key, default)
    assert isinstance(value, str), (case["name"], key)
    return value


def flag(case: dict[str, object], key: str) -> bool:
    value = case.get(key, False)
    assert isinstance(value, bool), (case["name"], key)
    return value


def build(case: dict[str, object], root: Path) -> tuple[Path, Path, Path]:
    """The case on disk: returns the link's physical path, the slots directory and the cache base."""

    slots, base = root / "slots", root / "targets"
    slot = slots / "slot01"
    nested = text_of(case, "layout") == "nested"
    name_hex = text_of(case, "checkout_name_hex")
    name = os.fsdecode(bytes.fromhex(name_hex)) if name_hex else "product"
    checkout = slot / name if nested else slot
    (checkout / ".git").mkdir(parents=True)
    route = text_of(case, "route", "rs/target")
    if flag(case, "submodule"):
        (checkout / "ext" / "minibeads").mkdir(parents=True)
        (checkout / "ext" / "minibeads" / ".git").write_text("gitdir: ../../.git/modules/minibeads\n", encoding="utf-8")
    logical = targetroute.derive_plan(checkout, base=base, project_slug=PROJECT_SLUG, slots=slots)

    keyed = not name_hex  # a checkout whose name is not UTF-8 has no tree key at all
    store = logical.store(route) if keyed else base / "no-key" / route
    kind = text_of(case, "link")
    target: str
    if kind == "store":
        target = str(store)
    elif kind == "other-route":
        target = str(logical.store("vibe-talk/target") if keyed else base / "other")
    elif kind == "foreign":
        target = str(base / "elsewhere" / "x")
    elif kind == "copied-store":
        target = str(store) + ".copy"
    elif kind == "relative-store":
        target = ""  # filled in once the link's directory exists
    elif kind == "store-slash":
        target = str(store) + "/"
    elif kind == "ancestor-store":
        ancestor = targetroute.derive_plan(checkout / "ext", base=base, project_slug=PROJECT_SLUG, slots=slots)
        target = str(ancestor.store("minibeads/target"))
    else:
        raise AssertionError(f"unknown link kind {kind!r} in {case['name']}")

    link = checkout / route
    if flag(case, "parent_escape"):
        outside = root / "outside"
        (outside / Path(route).parent.name).mkdir(parents=True)
        (checkout / Path(route).parts[0]).symlink_to(outside / Path(route).parts[0])
    else:
        link.parent.mkdir(parents=True, exist_ok=True)
    if kind == "relative-store":
        target = os.path.relpath(store, link.parent)
    link.symlink_to(target)

    marker = text_of(case, "marker")
    if flag(case, "store_exists"):
        store.mkdir(parents=True, exist_ok=True)
    elif marker != "absent" and keyed:
        logical.tree_root.mkdir(parents=True, exist_ok=True)
    if marker != "absent" and keyed:
        path = logical.tree_root / targetroute.MARKER
        owner = str(logical.checkout)
        if marker == "ok":
            path.write_text(json.dumps({"schema": 2, "checkout": owner, "routes": [route]}), encoding="utf-8")
        elif marker == "wrong-checkout":
            path.write_text(json.dumps({"schema": 2, "checkout": owner + "-other", "routes": [route]}), encoding="utf-8")
        elif marker == "text":
            path.write_text(text_of(case, "marker_text"), encoding="utf-8")
        elif marker == "non-utf8":
            path.write_bytes(bytes.fromhex(text_of(case, "marker_hex")))
        elif marker == "nan":
            path.write_text(f'{{"schema": 2, "checkout": {json.dumps(owner)}, "routes": [], "x": NaN}}', encoding="utf-8")
        elif marker == "overflow":
            path.write_text(f'{{"schema": 2, "checkout": {json.dumps(owner)}, "routes": [], "x": 1e999}}', encoding="utf-8")
        elif marker == "surrogate":
            path.write_text(f'{{"schema": 2, "checkout": {json.dumps(owner)}, "routes": [], "x": "\\ud800"}}', encoding="utf-8")
        elif marker == "array":
            path.write_text('["checkout", "x"]', encoding="utf-8")
        elif marker == "no-checkout":
            path.write_text(json.dumps({"schema": 2, "routes": [route]}), encoding="utf-8")
        elif marker == "checkout-number":
            path.write_text(json.dumps({"checkout": 7, "routes": []}), encoding="utf-8")
        else:
            raise AssertionError(f"unknown marker kind {marker!r} in {case['name']}")

    if flag(case, "fenced"):
        fenced = slots / f".slot01.fenced.1.{'a' * 32}"
        slot.rename(fenced)
        link = fenced / link.relative_to(slot)
    return link, slots, base


def test_the_matrix_is_strict_json_with_unique_names_and_known_fields() -> None:
    names = [str(case["name"]) for case in CASES]
    assert len(names) == len(set(names)) and len(CASES) >= 20
    for case in CASES:
        assert set(case) <= CASE_KEYS, (case["name"], set(case) - CASE_KEYS)
        assert text_of(case, "layout") in ("nested", "flat") and isinstance(case["expect"], bool), case["name"]
        assert text_of(case, "link") in LINKS and text_of(case, "marker") in MARKERS, case["name"]
        assert isinstance(case["store_exists"], bool), case["name"]


@pytest.mark.parametrize("case", CASES, ids=[str(case["name"]) for case in CASES])
def test_python_judges_the_link_as_the_matrix_says(case: dict[str, object], tmp_path: Path) -> None:
    link, slots, base = build(case, tmp_path)
    exact = targetroute.routed_link_in(link, base=base, project_slug=PROJECT_SLUG, slots=slots)
    assert exact is case["expect"], case["name"]
