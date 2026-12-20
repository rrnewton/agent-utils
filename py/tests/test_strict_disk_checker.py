"""Strict disk checker false-health regressions."""

from __future__ import annotations

import importlib.util
from pathlib import Path
from types import ModuleType

import pytest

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


def test_strings_cant_configure(tmp_path: Path) -> None:
    check = _checker(); root = tmp_path / "team"; root.mkdir()
    (root / ".wrkslots.yml").write_text(
        'note: "worktrees_image path: /x build_cache_root: /y"\n', encoding="utf-8")
    (root / ".agentctl").mkdir()
    (root / ".agentctl/profiles.json").write_text(
        '{"profiles":{"a":"nope","b":{"write_sandbox":"false"}}}', encoding="utf-8")
    report = check.team("team", str(root), {})
    assert report["status"] == "partial"
    assert any("isn't a mapping" in g for g in report["gaps"])
    assert report["checks"]["lane_profiles"]["boxed"] == 0


def test_headless_coordinator_identity_must_be_live_and_running(tmp_path: Path) -> None:
    import copy
    import json

    check = _checker()
    root = tmp_path / "team"
    proc = tmp_path / "proc"
    harness = root / ".agentctl/agents/top"
    harness.mkdir(parents=True)
    (root / ".agentctl/coordinator.json").write_text('{"name":"top"}', encoding="utf-8")
    (proc / "sys/kernel/random").mkdir(parents=True)
    (proc / "sys/kernel/random/boot_id").write_text("boot-1\n", encoding="utf-8")
    (proc / "4242").mkdir()
    # Fields after the parenthesised command: state, ppid, then starttime
    # is field 22 overall, which is index 19 of this remainder.
    (proc / "4242/stat").write_text(
        "4242 (muse) S 1 " + " ".join(["0"] * 17) + " 98765 0\n", encoding="utf-8"
    )
    record: dict[str, object] = {
        "name": "top",
        "cwd": str(root),
        "lifecycle": "running",
        # The live headless shape has no custom_process_identity at all.
        "harness_identity": {
            "pid": 4242,
            "starttime_ticks": 98765,
            "boot_id": "boot-1",
        },
    }

    def proved(value: dict[str, object]) -> int:
        (harness / "agent.json").write_text(json.dumps(value), encoding="utf-8")
        return int(check.proved_top_coordinator_pid({"team": str(root)}, "top", str(root.resolve()), proc))

    assert proved(record) == 4242
    for change in ("stopped", "wrong-starttime", "wrong-boot", "pid-only"):
        bad = copy.deepcopy(record)
        identity = bad["harness_identity"]
        assert isinstance(identity, dict)
        if change == "stopped":
            bad["lifecycle"] = "stopped"
        elif change == "wrong-starttime":
            identity["starttime_ticks"] = 1
        elif change == "wrong-boot":
            identity["boot_id"] = "boot-0"
        else:
            bad["harness_identity"] = {"pid": 4242}
        assert proved(bad) == 0, change


def test_farmd_images_are_judged_on_their_own_mount(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    state = tmp_path / ".local/state/farmd"
    (state / "images").mkdir(parents=True)
    (state / "old-images-note").write_text("moved\n", encoding="utf-8")
    monkeypatch.setattr(check, "HOME", tmp_path)
    monkeypatch.setattr(check, "unit", lambda _name: {"persistent": True})
    mounted = {
        str(tmp_path.resolve()): {"source": "/dev/md0", "fstype": "btrfs", "options": "rw"},
        str((state / "images").resolve()): {
            "source": "/dev/loop9", "fstype": "xfs", "options": "rw"
        },
    }
    assert check.stores(mounted)["farmd"]["images_in_home"] == []
    # The same directory without its loop mount still gaps.
    assert check.stores({str(tmp_path.resolve()): mounted[str(tmp_path.resolve())]})[
        "farmd"
    ]["images_in_home"] == ["images"]
