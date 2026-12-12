"""Slice 0 resource sampler (#2998): fixture sysfs/cgroup trees, no host."""
from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import sys
from pathlib import Path
from types import ModuleType

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts" / "resource_sampler.py"


def _load() -> ModuleType:
    spec = importlib.util.spec_from_file_location("resource_sampler", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


rs = _load()


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def _cgroup(path: Path, current: int = 1000, peak: int | None = 4000,
            memory_max: str = "max") -> None:
    _write(path / "memory.current", f"{current}\n")
    if peak is not None:
        _write(path / "memory.peak", f"{peak}\n")
    _write(path / "memory.max", f"{memory_max}\n")
    _write(path / "cpu.stat",
           "usage_usec 300\nuser_usec 200\nsystem_usec 100\nthrottled_usec 0\n")
    _write(path / "memory.events", "low 0\nmax 2\noom 1\noom_kill 1\n")


def _fixture(tmp_path: Path) -> Path:
    """One btrfs image (mounted lane + unmounted qgroup), cgroups, cache."""
    mount = tmp_path / "image-mount"
    mount.mkdir()
    sysfs = tmp_path / "sysfs" / "fsid-1"
    (sysfs / "devices" / "loop7").mkdir(parents=True)
    (tmp_path / "sysfs" / "features").mkdir()
    _write(sysfs / "qgroups" / "enabled", "1\n")
    _write(sysfs / "qgroups" / "inconsistent", "0\n")
    for qgroup, referenced, limit in (("0_5", 10, 0), ("0_256", 5000, 9000),
                                      ("0_257", 700, 0)):
        for key, value in (("referenced", referenced), ("exclusive", referenced - 1),
                           ("max_referenced", limit), ("max_exclusive", 0),
                           ("limit_flags", 1 if limit else 0)):
            _write(sysfs / "qgroups" / qgroup / key, f"{value}\n")
    _write(tmp_path / "mountinfo",
           f"36 25 0:32 / {mount} rw shared:1 - btrfs /dev/loop7 "
           "rw,subvolid=5,subvol=/\n"
           f"37 36 0:32 /lane-a {tmp_path}/lane-a rw - btrfs /dev/loop7 "
           "rw,subvolid=256,subvol=/lane-a\n"
           f"38 25 0:33 / {tmp_path}/other rw - ext4 /dev/loop8 rw\n")
    _write(tmp_path / "meminfo",
           "MemTotal:       16384 kB\nMemFree: 1 kB\nMemAvailable:    8192 kB\n")
    _cgroup(tmp_path / "cg", current=9000, peak=12000)
    _cgroup(tmp_path / "cg" / "app.slice", current=5000, peak=6000)
    _cgroup(tmp_path / "cg" / "app.slice" / "lane-a.scope",
            current=3000, peak=4500, memory_max="8000")
    _cgroup(tmp_path / "cg" / "helper.service")  # walked, not a slice/scope
    cache = tmp_path / "cache"
    _write(cache / "a.bin", "x" * 100)
    os.link(cache / "a.bin", cache / "hardlink.bin")
    _write(cache / "sub" / "b.bin", "y" * 50)
    _write(tmp_path / "outside.bin", "z" * 9999)
    (cache / "link.bin").symlink_to(tmp_path / "outside.bin")
    return tmp_path


def _config(root: Path, **overrides: object) -> object:
    values: dict[str, object] = {
        "btrfs_mounts": (rs.Source("lanes", root / "image-mount"),),
        "cgroup_roots": (rs.Source("user", root / "cg"),),
        "cache_roots": (rs.Source("build-cache", root / "cache"),),
        "lane_kinds": (("lane", re.compile("lane-")),),
        "meminfo": root / "meminfo", "mountinfo": root / "mountinfo",
        "sysfs_btrfs": root / "sysfs",
    }
    values.update(overrides)
    return rs.Config(**values)


def test_sample_parses_every_source_with_denominators(tmp_path: Path) -> None:
    sample = rs.Sampler(_config(_fixture(tmp_path))).sample(now=1_700_000_000.0)
    assert sample["schema"] == 1 and sample["sequence"] == 1
    assert sample["sampled_at"] == "2023-11-14T22:13:20Z"
    assert sample["cadence_seconds"] == 60.0
    assert "lower bound" in sample["limits"]["qgroup_referenced"]
    assert sample["limits"]["disappearance_tracking"] == "no_previous_sample"
    assert sample["host"] == {"mem_total_bytes": 16384 * 1024,
                               "mem_available_bytes": 8192 * 1024}
    assert sample["missing"] == []
    denominators = sample["denominators"]
    assert denominators["btrfs_mounts_configured"] == 1
    assert denominators["btrfs_mounts_found"] == 1
    assert denominators["btrfs_mounts_missing"] == 0
    assert denominators["qgroups_found"] == 3
    assert denominators["cgroups_found"] == 3
    assert denominators["cache_roots_found"] == 1
    assert denominators["missing_named"] == 0

    (image,) = sample["btrfs"]
    assert image["fsid"] == "fsid-1" and image["quota_enabled"] is True
    assert image["quota_inconsistent"] is False
    assert image["statvfs"]["total_bytes"] > 0
    qgroups = {q["id"]: q for q in image["qgroups"]}
    assert qgroups["0/256"] == {
        "id": "0/256", "level": 0, "subvolume_id": 256, "subvolume": "/lane-a",
        "lane_kind": "lane", "referenced_bytes": 5000, "exclusive_bytes": 4999,
        "limit_flags": 1, "max_referenced_bytes": 9000, "max_exclusive_bytes": None}
    # Unmounted: bytes still counted, name and kind never guessed.
    assert qgroups["0/257"]["subvolume"] is None
    assert qgroups["0/257"]["lane_kind"] == "unclassified"
    assert qgroups["0/257"]["max_referenced_bytes"] is None  # sysfs 0 = no limit

    cgroups = {c["path"]: c for c in sample["cgroups"]}
    assert set(cgroups) == {".", "app.slice", "app.slice/lane-a.scope"}
    lane = cgroups["app.slice/lane-a.scope"]
    assert lane["lane_kind"] == "lane"
    assert lane["memory_current_bytes"] == 3000
    assert lane["memory_peak_bytes"] == 4500
    assert lane["memory_max_bytes"] == 8000
    assert lane["cpu_usage_usec"] == 300 and lane["memory_events_oom_kill"] == 1
    assert cgroups["."]["memory_max_bytes"] is None  # 'max'

    (cache,) = sample["caches"]
    assert cache["apparent_bytes"] == 150  # hardlink once, symlink not followed
    assert cache["files"] == 2 and cache["truncated"] is False
    assert cache["statvfs"]["total_bytes"] > 0
    json.dumps(sample)  # the whole record is JSON, no Path or set leaks


def test_missing_sources_are_named_never_a_crash_or_a_zero(tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    (root / "cg" / "app.slice" / "lane-a.scope" / "memory.peak").unlink()
    config = _config(
        root,
        btrfs_mounts=(rs.Source("lanes", root / "image-mount"),
                      rs.Source("gone", root / "not-mounted")),
        cgroup_roots=(rs.Source("user", root / "cg"),
                      rs.Source("absent", root / "no-cg")),
        cache_roots=(rs.Source("absent-cache", root / "no-cache"),),
        meminfo=root / "no-meminfo")
    sample = rs.Sampler(config).sample()
    denominators = sample["denominators"]
    assert denominators["btrfs_mounts_missing"] == 1
    assert denominators["cgroup_roots_missing"] == 1
    assert denominators["cache_roots_missing"] == 1
    assert denominators["missing_named"] == len(sample["missing"]) >= 5
    named = {(m["source"], m["label"]) for m in sample["missing"]}
    assert ("btrfs-mount", "gone") in named
    assert ("cgroup-root", "absent") in named
    assert ("cache-root", "absent-cache") in named
    assert ("meminfo", "host") in named
    assert sample["host"] == {"mem_total_bytes": None, "mem_available_bytes": None}
    lane = next(c for c in sample["cgroups"] if c["path"].endswith("lane-a.scope"))
    assert lane["memory_peak_bytes"] is None  # missing peak, never zero
    assert any(m["path"].endswith("lane-a.scope/memory.peak")
               for m in sample["missing"])
    assert len(sample["btrfs"]) == 1  # the live sources still landed


def test_disappeared_scope_records_missing_final_peak_by_name(
        tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    sampler = rs.Sampler(_config(root))
    assert sampler.sample()["disappeared_cgroups"] == []
    shutil.rmtree(root / "cg" / "app.slice" / "lane-a.scope")
    second = sampler.sample()
    assert second["limits"]["disappearance_tracking"] == "tracked"
    assert second["denominators"]["cgroups_disappeared"] == 1
    (gone,) = second["disappeared_cgroups"]
    assert gone == {"root": "user", "path": "app.slice/lane-a.scope",
                    "lane_kind": "lane", "last_memory_peak_bytes": 4500,
                    "last_memory_current_bytes": 3000, "final_peak": "missing"}
    # Named once, not on every later sample.
    assert sampler.sample()["disappeared_cgroups"] == []


def test_bounded_walks_truncate_by_name(tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    for index in range(10):
        _write(root / "cache" / f"extra-{index}.bin", "x")
    sample = rs.Sampler(_config(root, max_cache_entries=3,
                                 max_cgroup_dirs=2)).sample()
    (cache,) = sample["caches"]
    assert cache["truncated"] is True and cache["entries"] == 3
    assert sample["cgroup_roots"][0]["truncated"] is True
    reasons = " ".join(m["reason"] for m in sample["missing"])
    assert "lower bound" in reasons and "not sampled" in reasons


def test_cli_interval_mode_appends_jsonl(tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    output = root / "state" / "samples.jsonl"
    argv = ["--btrfs-mount", f"lanes={root}/image-mount",
            "--cgroup-root", f"user={root}/cg",
            "--cache-root", f"build-cache={root}/cache",
            "--lane-kind", "lane=lane-",
            "--meminfo", str(root / "meminfo"),
            "--mountinfo", str(root / "mountinfo"),
            "--sysfs-btrfs", str(root / "sysfs"),
            "--output", str(output),
            "--interval-seconds", "0.01", "--samples", "2"]
    assert rs.main(argv) == 0
    assert rs.main([*argv[:-1], "1"]) == 0  # appends, never truncates
    lines = [json.loads(line) for line in output.read_text().splitlines()]
    assert [line["sequence"] for line in lines] == [1, 2, 1]
    assert all(line["kind"] == "resource-sample" for line in lines)
    assert all(line["cadence_seconds"] == 0.01 for line in lines)
    assert lines[1]["limits"]["disappearance_tracking"] == "tracked"


@pytest.mark.parametrize("argv", [
    [],
    ["--cache-root", "no-equals"],
    ["--cache-root", "a=/x", "--cache-root", "a=/y"],
    ["--cache-root", "a=/x", "--lane-kind", "lane=(unclosed"],
    ["--cache-root", "a=/x", "--interval-seconds", "0"],
    ["--cache-root", "a=/x", "--max-cache-entries", "0"],
])
def test_malformed_command_line_refuses(argv: list[str]) -> None:
    with pytest.raises(SystemExit) as excinfo:
        rs.main(argv)
    assert excinfo.value.code == 2
