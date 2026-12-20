from __future__ import annotations

import importlib.util
import sys
from pathlib import Path
from typing import Protocol


class Cache(Protocol):
    root: Path
    cargo_rs: Path
    cargo_vibe_talk: Path
    minibeads: Path
    node: Path
    private_tmp: Path
    def environment(self) -> dict[str, str]: ...

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("gate_cache", ROOT / "scripts/gate_cache.py")
assert spec and spec.loader
gate_cache = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = gate_cache
spec.loader.exec_module(gate_cache)


def cache(tmp_path: Path, tree: str = "strict") -> Cache:
    value: Cache = gate_cache.resolve(
        build_cache_root=tmp_path / "build-out",
        project_slug="dev-agent-utils-823807aa",
        slot="storage030",
        checkout=tmp_path / "slot" / tree,
        minibeads_commit="abc123def4567890",
        node_manifest_sha256="f" * 64,
    )
    return value


def test_every_consumer_lands_below_the_slot_cache(tmp_path: Path) -> None:
    value = cache(tmp_path)
    slot = tmp_path / "build-out/dev-agent-utils-823807aa/storage030"
    for path in (
        value.cargo_rs, value.cargo_vibe_talk, value.minibeads,
        value.node, value.private_tmp,
    ):
        assert path.is_relative_to(slot)
        assert not path.is_relative_to(tmp_path / "slot")
    assert len({value.cargo_rs, value.cargo_vibe_talk, value.minibeads, value.node}) == 4


def test_nested_trees_share_slot_but_not_targets(tmp_path: Path) -> None:
    first, second = cache(tmp_path, "strict"), cache(tmp_path, "installer")
    assert first.root.parent == second.root.parent
    assert first.cargo_rs != second.cargo_rs
    assert first.minibeads.name == second.minibeads.name == "minibeads-abc123def456"


def test_environment_names_each_contract(tmp_path: Path) -> None:
    value = cache(tmp_path)
    env = value.environment()
    assert env["CARGO_TARGET_DIR"].endswith("/cargo-rs")
    assert env["AGENT_UTILS_VIBE_TARGET_DIR"].endswith("/cargo-vibe-talk")
    assert env["AGENT_UTILS_MINIBEADS_TARGET_DIR"].endswith("minibeads-abc123def456")
    assert env["AGENT_UTILS_NODE_MODULES"].endswith("node-" + "f" * 16)
    assert env["TMPDIR"] == env["TMP"] == env["TEMP"]


def test_unmounted_configured_cache_refuses(tmp_path: Path) -> None:
    import pytest

    value = cache(tmp_path)
    with pytest.raises(ValueError, match="refusing to fall back"):
        gate_cache.require_usable(value, mounted_roots={tmp_path / "elsewhere"})
    assert gate_cache.require_usable(
        value, mounted_roots={tmp_path / "build-out"}
    ) is value
