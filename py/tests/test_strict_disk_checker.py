"""Strict disk checker false-health regressions."""

from __future__ import annotations

import importlib.util
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]


def _checker() -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        "strict_disk_check", ROOT / "skills/strict-disk-usage/scripts/check.py"
    )
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_comments_missing_profiles_and_sibling_prefixes(tmp_path: Path) -> None:
    check = _checker()
    root = tmp_path / "team"
    root.mkdir()
    (root / ".wrkslots.yml").write_text("# build_cache_root: /mnt/cache\n", encoding="utf-8")
    sibling = str(tmp_path / "team-old/worktrees/.slots-image")
    mnt = {sibling: {"source": "/dev/loop7", "fstype": "btrfs", "options": "rw"}}
    report = check.team("team", str(root), mnt)
    assert any("build_cache_root unset" in gap for gap in report["gaps"])
    assert any("profiles.json" in gap for gap in report["gaps"])
    assert report["checks"]["image_mounted_at"] == []
    assert check.home_device()
