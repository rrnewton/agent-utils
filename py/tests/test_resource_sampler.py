"""Slice 0 resource sampler (#2998): fixture sysfs/cgroup trees, no host."""
from __future__ import annotations

import importlib.util
import json
import os
import re
import resource
import shutil
import signal
import subprocess
import sys
from pathlib import Path
from types import ModuleType
from typing import cast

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


def _strict(text: str) -> dict[str, object]:
    """JSON as a strict caller reads it: Python alone accepts Infinity
    and hands a lone surrogate escape back as a character."""
    def refuse(name: str) -> object:
        raise AssertionError(f"non-JSON constant {name}")
    document: object = json.loads(text, parse_constant=refuse)
    stack: list[object] = [document]
    while stack:
        value = stack.pop()
        if isinstance(value, str):
            assert not any(0xD800 <= ord(c) <= 0xDFFF for c in value), value
        elif isinstance(value, dict):
            stack += [x for pair in value.items() for x in pair]
        elif isinstance(value, list):
            stack += value
    assert isinstance(document, dict)
    return cast("dict[str, object]", document)


def _cli(tmp_path: Path, *extra: str,
         cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    root = _fixture(tmp_path) if not (tmp_path / "meminfo").exists() else tmp_path
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--cache-root", f"build-cache={root}/cache",
         "--meminfo", str(root / "meminfo"), *extra],
        capture_output=True, text=True, cwd=cwd)


def test_json_answers_a_refusal_and_samples_do_not_move(tmp_path: Path) -> None:
    plain = _cli(tmp_path)
    assert plain.returncode == 0 and plain.stderr == ""
    named = _cli(tmp_path, "--json")
    assert named.returncode == 0 and named.stderr == ""
    before, after = _strict(plain.stdout), _strict(named.stdout)
    assert after["schema"] == 1 and after["kind"] == "resource-sample"
    # The record was already versioned JSONL, so --json adds no field
    # to it: only when the sample was taken, and the host under it, move.
    for record in (before, after):
        for key in ("sampled_at", "sampled_at_unix"):
            record.pop(key)
        cast("list[dict[str, object]]", record["caches"])[0].pop("statvfs")
    assert after == before
    for args in (("--bogus",), ("--lane-kind", "lane=(unclosed"),
                 ("--cache-root", "no-equals"), ("--samples", "-1")):
        done = _cli(tmp_path, *args, "--json")
        assert done.returncode == 2, (args, done.stdout, done.stderr)
        document = _strict(done.stdout)
        assert document["schema"] == "resource-sampler-error/v1"
        assert document["exit_code"] == 2
        assert str(document["message"]) in done.stderr
        assert "usage:" in done.stderr
    # A line the parser parsed keeps the flag it parsed, abbreviation
    # included, even when a later check is the one that refuses.
    done = _cli(tmp_path, "--lane-kind", "lane=(unclosed", "--jso")
    assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"
    # Spellings that don't ask for JSON don't earn a document.
    for args in (("--bogus",), ("--bogus", "--json=1"), ("--", "--json")):
        done = _cli(tmp_path, *args)
        assert done.returncode == 2 and done.stdout == "", args
    # An inline path that spells the flag stays a path.
    done = _cli(tmp_path, "--output=--json", cwd=tmp_path)
    assert done.returncode == 0 and done.stdout == ""
    assert _strict((tmp_path / "--json").read_text())["kind"] == "resource-sample"


def test_a_path_somebody_named_must_not_be_empty(tmp_path: Path) -> None:
    """--output= used to drop the write somebody asked for and sample
    to stdout at exit 0, while the kernel paths became '.' and landed
    as missing sources in a sample that claimed to have run."""
    done = _cli(tmp_path, "--output=", "--meminfo=", "--mountinfo=",
                "--sysfs-btrfs=", "--json")
    assert done.returncode == 2, done.stdout + done.stderr
    message = str(_strict(done.stdout)["message"])
    for flag in ("--output", "--meminfo", "--mountinfo", "--sysfs-btrfs"):
        assert flag in message, message
    assert message in done.stderr and "Traceback" not in done.stderr
    plain = _cli(tmp_path, "--output=")
    assert plain.returncode == 2 and plain.stdout == ""
    assert "--output must not be empty" in plain.stderr
    # A source or a kind with an empty half was already a usage error,
    # and it answers a --json caller now too.
    for args in (("--cache-root", "x="), ("--cache-root", "=/x"),
                 ("--lane-kind", "x=")):
        done = _cli(tmp_path, *args, "--json")
        assert done.returncode == 2, args
        assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"


def test_an_interval_must_be_a_cadence_a_caller_can_read(tmp_path: Path) -> None:
    """NaN and infinity aren't <= 0, so both reached the record as JSON
    no strict caller can read; NaN then made every deadline comparison
    false and the sampler spun, while infinity raised in the sleep."""
    for value in ("nan", "inf", "-inf", "0", "-1"):
        done = _cli(tmp_path, f"--interval-seconds={value}", "--json")
        assert done.returncode == 2, (value, done.stdout[:200])
        assert "positive finite" in str(_strict(done.stdout)["message"])
    huge = _cli(tmp_path, "--interval-seconds", "1e308")
    assert huge.returncode == 0
    assert _strict(huge.stdout)["cadence_seconds"] == 1e308
    # A cadence Python won't sleep in one go is slept in bounded
    # pieces rather than raising OverflowError after the first sample.
    slept: list[float] = []
    clock = [0.0]
    class FakeTime:
        @staticmethod
        def monotonic() -> float:
            return clock[0]
        @staticmethod
        def sleep(seconds: float) -> None:
            slept.append(seconds)
            clock[0] += seconds if len(slept) < 3 else 1e308
    original = rs.__dict__["time"]
    rs.__dict__["time"] = FakeTime
    try:
        rs._wait_until(1e308)
    finally:
        rs.__dict__["time"] = original
    assert slept and max(slept) <= 3600.0


def test_a_home_that_does_not_exist_refuses_by_name(tmp_path: Path) -> None:
    """expanduser raises RuntimeError, which wasn't in any catch: a
    source or an output under a missing home traced back at exit 1,
    and the kernel paths weren't expanded at all."""
    for args in (("--cache-root", "d=~nosuchuser999/x"),
                 ("--output", "~nosuchuser999/x.jsonl"),
                 ("--meminfo", "~nosuchuser999/meminfo"),
                 ("--mountinfo", "~nosuchuser999/mountinfo"),
                 ("--sysfs-btrfs", "~nosuchuser999/sysfs")):
        done = _cli(tmp_path, *args, "--json")
        assert done.returncode == 2, (args, done.stderr)
        assert "cannot be expanded" in str(_strict(done.stdout)["message"])
        assert "Traceback" not in done.stderr
    # The kernel paths expand now, the way sources always did.
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cache-root", f"c={tmp_path}/cache",
         "--meminfo", "~/definitely-not-here-meminfo-999"],
        capture_output=True, text=True)
    missing = cast("list[dict[str, object]]", _strict(done.stdout)["missing"])
    assert done.returncode == 0
    assert any(str(m["path"]).startswith(str(Path.home())) for m in missing)


def test_output_that_cannot_be_written_is_not_a_sample(tmp_path: Path) -> None:
    """Every write went out unchecked. A directory or a parent that's a
    file traced back at exit 1, a full stdout did the same after
    sampling, --output /dev/full died in the close, and the help
    exited 0 for text nobody got."""
    if not Path("/dev/full").exists():
        pytest.skip("no /dev/full")
    root = _fixture(tmp_path)
    base = [sys.executable, str(SCRIPT), "--cache-root", f"c={root}/cache",
            "--meminfo", str(root / "meminfo")]
    for extra in (["--output", str(root)],
                  ["--output", str(root / "meminfo" / "x.jsonl")],
                  ["--output", "/dev/full"]):
        done = subprocess.run([*base, *extra, "--json"],
                              capture_output=True, text=True)
        assert done.returncode == 2, (extra, done.stdout, done.stderr)
        document = _strict(done.stdout)
        assert document["schema"] == "resource-sampler-error/v1"
        assert str(document["message"]) in done.stderr
        assert "Traceback" not in done.stderr
    for label, args in (("sample", base), ("json sample", [*base, "--json"]),
                        ("help", [sys.executable, str(SCRIPT), "--help"]),
                        ("usage", [*base, "--bogus", "--json"])):
        with open("/dev/full", "wb") as full:
            done = subprocess.run(args, stdout=full, stderr=subprocess.PIPE,
                                  text=True)
        assert done.returncode == 2, (label, done.stderr)
        assert "cannot write" in done.stderr and "Traceback" not in done.stderr
        read_end, write_end = os.pipe()
        os.close(read_end)
        try:
            done = subprocess.run(args, stdout=write_end,
                                  stderr=subprocess.PIPE, text=True)
        finally:
            os.close(write_end)
        assert done.returncode == 2, (label, done.stderr)
        assert "cannot write" in done.stderr
    # A closed stdout is the same refusal, not a help sent to stderr.
    for args in (base, [sys.executable, str(SCRIPT), "--help"]):
        done = subprocess.run(args, stderr=subprocess.PIPE, text=True,
                              preexec_fn=lambda: os.close(1))
        assert done.returncode == 2 and "cannot write" in done.stderr
    # The refusal still reaches stderr in its ordinary form.
    with open("/dev/full", "wb") as full:
        done = subprocess.run([*base, "--bogus", "--json"], stdout=full,
                              stderr=subprocess.PIPE, text=True)
    assert "usage:" in done.stderr and "unrecognized" in done.stderr
    # Stderr failing doesn't move an exit the product already earned.
    with open("/dev/full", "wb") as full:
        done = subprocess.run([*base, "--bogus", "--json"],
                              stdout=subprocess.PIPE, stderr=full, text=True)
        assert done.returncode == 2
        assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"
        done = subprocess.run(base, stdout=subprocess.PIPE, stderr=full,
                              text=True)
        assert done.returncode == 0 and _strict(done.stdout)["sequence"] == 1


def test_an_output_that_fills_mid_stream_ends_with_the_refusal(
        tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    base = [sys.executable, str(SCRIPT), "--cache-root", f"c={root}/cache",
            "--meminfo", str(root / "meminfo")]
    one = root / "one.jsonl"
    assert subprocess.run([*base, "--output", str(one)]).returncode == 0
    limit = one.stat().st_size + 10
    def cap() -> None:
        signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
        resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))
    done = subprocess.run(
        [*base, "--output", str(root / "two.jsonl"), "--samples", "2",
         "--interval-seconds", "0.01", "--json"],
        capture_output=True, text=True, preexec_fn=cap)
    assert done.returncode == 2, (done.stdout, done.stderr)
    assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"
    assert "Traceback" not in done.stderr
    # The first sample landed whole before the stream ran out.
    first = (root / "two.jsonl").read_text().splitlines()[0]
    assert _strict(first)["sequence"] == 1


def test_a_name_that_is_not_utf8_stays_strict_json(tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    raw_cgroup = os.fsencode(root) + b"/cg-\xff"
    os.makedirs(raw_cgroup, exist_ok=True)
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--cgroup-root", b"u=" + raw_cgroup,
         b"--cache-root", b"\xff=" + os.fsencode(root / "cache"),
         b"--meminfo", os.fsencode(root / "meminfo")],
        capture_output=True)
    assert done.returncode == 0, done.stderr
    record = _strict(done.stdout.decode("utf-8"))
    caches = cast("list[dict[str, object]]", record["caches"])
    assert caches[0]["label"] == "\\udcff"
    roots = cast("list[dict[str, object]]", record["cgroup_roots"])
    assert str(roots[0]["path"]).endswith("cg-\\udcff")
    # A bad word that isn't UTF-8 keeps one spelling in the document
    # and on stderr, with no raw byte on either stream.
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--cache-root", b"c=" + os.fsencode(root / "cache"),
         b"--json", b"--\xff"], capture_output=True)
    assert done.returncode == 2
    message = str(_strict(done.stdout.decode("utf-8"))["message"])
    assert "\\udcff" in message and message.encode() in done.stderr
    assert b"\xff" not in done.stderr


def test_a_mount_point_that_is_not_utf8_still_matches(tmp_path: Path) -> None:
    """Mountinfo was read with replacement and its octal escapes became
    Latin-1 characters, so a mount point with a raw byte could never
    equal the path the caller named and the filesystem went missing."""
    root = _fixture(tmp_path)
    mount = os.fsencode(root) + b"/mount-\xff"
    os.makedirs(mount, exist_ok=True)
    (root / "mountinfo").write_bytes(
        b"36 25 0:32 / " + mount + b" rw - btrfs /dev/loop7 "
        b"rw,subvolid=5,subvol=/caf\\303\\251\n")
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--btrfs-mount", b"lanes=" + mount,
         b"--meminfo", os.fsencode(root / "meminfo"),
         b"--mountinfo", os.fsencode(root / "mountinfo"),
         b"--sysfs-btrfs", os.fsencode(root / "sysfs")],
        capture_output=True)
    assert done.returncode == 0, done.stderr
    record = _strict(done.stdout.decode("utf-8"))
    denominators = cast("dict[str, object]", record["denominators"])
    assert denominators["btrfs_mounts_found"] == 1, record["missing"]
    btrfs = cast("list[dict[str, object]]", record["btrfs"])
    assert str(btrfs[0]["mount"]).endswith("mount-\\udcff")
    qgroups = cast("list[dict[str, object]]", btrfs[0]["qgroups"])
    # Octal escapes are bytes: a UTF-8 name comes back as itself.
    assert {q["subvolume"] for q in qgroups} >= {"/café"}
    # An escape no kernel writes stays the literal text it was.
    assert rs.parse_mountinfo(
        "1 1 0:1 / /a\\777b rw - ext4 /dev/x rw\n")[0].mount_point == "/a\\777b"


def test_a_corrupt_file_does_not_choose_the_record_length(tmp_path: Path) -> None:
    root = _fixture(tmp_path)
    (root / "cg" / "memory.current").write_text("x" * 100_000)
    (root / "cg" / "memory.max").write_text("y" * 100_000)
    (root / "meminfo").write_text("MemTotal: " + "z" * 100_000 + "\n")
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cgroup-root", f"u={root}/cg",
         "--meminfo", str(root / "meminfo")], capture_output=True, text=True)
    assert done.returncode == 0 and len(done.stdout) < 20_000
    missing = cast("list[dict[str, object]]", _strict(done.stdout)["missing"])
    assert missing and all(len(str(m["reason"])) < 250 for m in missing)


def test_help_states_the_documents_and_the_exits(tmp_path: Path) -> None:
    done = subprocess.run([sys.executable, str(SCRIPT), "--help"],
                          capture_output=True, text=True)
    assert done.returncode == 0 and done.stderr == ""
    for wanted in ("resource-sampler-error/v1", "Exit 0", "exit 2",
                   "must not be empty", "positive finite", "lower bound",
                   "Examples:", "--samples 0"):
        assert wanted in done.stdout, wanted


def _rows(record: dict[str, object], key: str) -> list[dict[str, object]]:
    return cast("list[dict[str, object]]", record[key])


def test_an_abbreviation_counts_only_once_the_parse_finished(
        tmp_path: Path) -> None:
    """Argparse sets the namespace as it walks the line, so trusting it
    during the parse let --jso earn a document on a line the parser
    refused -- and whether it did depended on where the bad word sat,
    since unknown words are only refused at the end while a bad value
    is refused where it stands."""
    for args in (("--jso", "--bogus"), ("--bogus", "--jso"),
                 ("--jso", "--samples", "x"), ("--samples", "x", "--jso"),
                 ("--jso", "--m"), ("--jso", "extra"), ("extra", "--jso"),
                 ("--jso", "--output"), ("--j", "--bogus"), ("--jso=1",)):
        done = _cli(tmp_path, *args)
        assert done.returncode == 2 and done.stdout == "", args
        assert "usage:" in done.stderr
    # The exact flag still earns one wherever it stands, because the
    # scan is what covers a line the parser refused outright.
    done = _cli(tmp_path, "--bogus", "--json")
    assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"
    # A finished parse keeps the flag it parsed, abbreviation included,
    # for every later check: the parser's own and the plain refusals.
    for args in (("--lane-kind", "lane=(unclosed", "--jso"),
                 ("--jso", "--output="),
                 ("--interval-seconds=nan", "--jso"),
                 ("--samples", "-1", "--jso"),
                 ("--cache-root", "build-cache=/y", "--jso"),
                 ("--output", "~nosuchuser999/x", "--jso")):
        done = _cli(tmp_path, *args)
        assert done.returncode == 2, (args, done.stderr)
        document = _strict(done.stdout)
        assert document["schema"] == "resource-sampler-error/v1", args
        assert str(document["message"]) in done.stderr
    done = subprocess.run([sys.executable, str(SCRIPT), "--jso"],
                          capture_output=True, text=True)
    assert done.returncode == 2
    assert _strict(done.stdout)["schema"] == "resource-sampler-error/v1"
    # A regex nested past the recursion limit raises RecursionError
    # rather than re.error; it's still a bad line, with the same bounded
    # document and no traceback on stderr.
    done = _cli(tmp_path, "--lane-kind", "k=" + "(" * 10_000, "--json")
    assert done.returncode == 2 and "Traceback" not in done.stderr
    assert len(done.stdout) < 1000 and len(done.stderr) < 2000
    assert "nested too deeply" in str(_strict(done.stdout)["message"])


def test_a_corrupt_file_that_repeats_itself_names_one_hole_per_key(
        tmp_path: Path) -> None:
    """Bounding one reason didn't bound a file: a cpu.stat repeating a
    bad usage_usec line 7,000 times named 7,000 holes, and meminfo and
    memory.events did the same. Repetition is the natural shape of a
    corrupt file, so one note per wanted key per file is the bound."""
    root = _fixture(tmp_path)
    only = tmp_path / "only"
    _cgroup(only)
    (only / "cpu.stat").write_text(
        "usage_usec x\n" * 7000
        + "user_usec 5\n" + "user_usec x\n" * 100
        + "system_usec x\n" * 100 + "system_usec 7\n"
        + "throttled_usec 1 extra\n" * 100)
    (only / "memory.events").write_text("oom x\n" * 10_000
                                        + "oom_kill 1\nmax 2\n")
    (root / "meminfo").write_text("MemTotal: x\n" * 7000
                                  + "MemAvailable: 8192 kB\n")
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cgroup-root", f"u={only}",
         "--meminfo", str(root / "meminfo")], capture_output=True, text=True)
    assert done.returncode == 0 and len(done.stdout) < 20_000
    record = _strict(done.stdout)
    (cgroup,) = _rows(record, "cgroups")
    # A key that appears both valid and corrupt keeps its value and
    # still names the hole, whichever order the file put them in.
    assert cgroup["cpu_usage_usec"] is None
    assert cgroup["cpu_user_usec"] == 5 and cgroup["cpu_system_usec"] == 7
    assert cgroup["cpu_throttled_usec"] is None
    assert cgroup["memory_events_oom"] is None
    assert cgroup["memory_events_oom_kill"] == 1
    host = cast("dict[str, object]", record["host"])
    assert host == {"mem_total_bytes": None, "mem_available_bytes": 8192 * 1024}
    missing = _rows(record, "missing")
    assert len(missing) == 6, missing
    for key in ("usage_usec", "user_usec", "system_usec", "throttled_usec",
                "MemTotal"):
        assert sum(key in str(m["reason"]) for m in missing) == 1, key
    # A bad line that mentions another key doesn't suppress that key's
    # absence: the old scan searched reason text for the name.
    (root / "meminfo").write_text("MemTotal: MemAvailable\n")
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cgroup-root", f"u={only}",
         "--meminfo", str(root / "meminfo")], capture_output=True, text=True)
    named = [m for m in _rows(_strict(done.stdout), "missing")
             if m["source"] == "meminfo"]
    assert len(named) == 2, named
    assert any(str(m["reason"]) == "no MemAvailable line" for m in named)


def test_kernel_integers_must_be_unsigned_64_bit(tmp_path: Path) -> None:
    """These are unsigned kernel values, and none was judged as one:
    4,000 digits parse under Python's conversion limit and landed in
    the record whole, while a negative counter landed with no hole at
    all. A range check is the honest bound, in every file at once."""
    root = _fixture(tmp_path)
    only = tmp_path / "only"
    _cgroup(only)
    biggest = (1 << 64) - 1
    (only / "memory.current").write_text("9" * 4000 + "\n")
    (only / "memory.peak").write_text("-5\n")
    (only / "memory.max").write_text(f"{biggest + 1}\n")
    (only / "cpu.stat").write_text(
        f"usage_usec -1\nuser_usec {'7' * 4000}\n"
        f"system_usec {biggest}\nthrottled_usec {'0' * 5000}\n")
    (only / "memory.events").write_text("oom +1\noom_kill 1_0\nmax 2\n")
    (root / "meminfo").write_text(f"MemTotal: {'9' * 4000} kB\n"
                                  "MemAvailable: -1 kB\n")
    sysfs = root / "sysfs" / "fsid-1"
    (sysfs / "qgroups" / "enabled").write_text("-1\n")
    (sysfs / "qgroups" / "inconsistent").write_text("9" * 4000 + "\n")
    qgroup = sysfs / "qgroups" / "0_256"
    (qgroup / "referenced").write_text("9" * 4000 + "\n")
    (qgroup / "exclusive").write_text("-1\n")
    (qgroup / "max_referenced").write_text(f"{biggest + 1}\n")
    (qgroup / "limit_flags").write_text(f"{biggest}\n")
    # A sysfs name no kernel writes: the ids are kernel integers too.
    for key in ("referenced", "exclusive", "max_referenced",
                "max_exclusive", "limit_flags"):
        _write(sysfs / "qgroups" / f"0_{'9' * 100}" / key, "1\n")
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cgroup-root", f"u={only}",
         "--btrfs-mount", f"lanes={root}/image-mount",
         "--meminfo", str(root / "meminfo"),
         "--mountinfo", str(root / "mountinfo"),
         "--sysfs-btrfs", str(root / "sysfs")],
        capture_output=True, text=True)
    assert done.returncode == 0 and len(done.stdout) < 20_000, done.stderr
    record = _strict(done.stdout)
    (cgroup,) = _rows(record, "cgroups")
    assert cgroup["memory_current_bytes"] is None
    assert cgroup["memory_peak_bytes"] is None
    assert cgroup["memory_max_bytes"] is None
    assert cgroup["cpu_usage_usec"] is None and cgroup["cpu_user_usec"] is None
    # The ends of the range are real counters, and leading zeros past
    # Python's digit limit don't turn a zero into a hole.
    assert cgroup["cpu_system_usec"] == biggest
    assert cgroup["cpu_throttled_usec"] == 0
    assert cgroup["memory_events_oom"] is None
    assert cgroup["memory_events_oom_kill"] is None
    assert record["host"] == {"mem_total_bytes": None,
                              "mem_available_bytes": None}
    (image,) = _rows(record, "btrfs")
    assert image["quota_enabled"] is None and image["quota_inconsistent"] is None
    qgroups = {q["id"]: q for q in _rows(image, "qgroups")}
    assert set(qgroups) == {"0/5", "0/256", "0/257"}
    assert qgroups["0/256"]["referenced_bytes"] is None
    assert qgroups["0/256"]["exclusive_bytes"] is None
    assert qgroups["0/256"]["max_referenced_bytes"] is None
    assert qgroups["0/256"]["limit_flags"] == biggest
    reasons = [str(m["reason"]) for m in _rows(record, "missing")]
    assert all(len(reason) < 250 for reason in reasons)
    assert any("not a kernel qgroup id" in reason for reason in reasons)
    assert sum("unsigned 64-bit" in reason for reason in reasons) >= 10
    # meminfo is judged in the bytes the record carries, so a kB value
    # inside the range whose bytes leave it is a hole too.
    (root / "meminfo").write_text(
        f"MemTotal: {biggest // 1024 + 1} kB\nMemAvailable: 8192 kB\n")
    done = subprocess.run(
        [sys.executable, str(SCRIPT), "--cgroup-root", f"u={only}",
         "--meminfo", str(root / "meminfo")], capture_output=True, text=True)
    assert _strict(done.stdout)["host"] == {
        "mem_total_bytes": None, "mem_available_bytes": 8192 * 1024}


def test_an_implausibly_long_mountinfo_field_is_a_named_hole(
        tmp_path: Path) -> None:
    """Fields the record carries weren't bounded at all, so a
    100,000-character subvol= sized the record and a long device beside
    it doubled that. Truncating quietly would be worse -- a shortened
    subvolume can classify under the wrong lane kind -- so the qgroup
    goes unnamed and the device null, each with its hole named, while
    the bytes beside them still land."""
    root = _fixture(tmp_path)
    mount = root / "image-mount"

    def run(text: str) -> tuple[dict[str, object], int]:
        (root / "mountinfo").write_text(text)
        done = subprocess.run(
            [sys.executable, str(SCRIPT), "--btrfs-mount", f"l={mount}",
             "--meminfo", str(root / "meminfo"),
             "--mountinfo", str(root / "mountinfo"),
             "--sysfs-btrfs", str(root / "sysfs")],
            capture_output=True, text=True)
        assert done.returncode == 0, done.stderr
        return _strict(done.stdout), len(done.stdout)

    record, size = run(
        f"36 25 0:32 / {mount} rw - btrfs {'x' * 100_000}/loop7 "
        f"rw,subvolid=5,subvol=/{'s' * 100_000}\n")
    assert size < 20_000
    (image,) = _rows(record, "btrfs")
    assert image["device"] is None
    qgroups = {q["id"]: q for q in _rows(image, "qgroups")}
    assert qgroups["0/5"]["subvolume"] is None
    assert qgroups["0/5"]["referenced_bytes"] == 10  # the bytes still land
    holes = [m for m in _rows(record, "missing")
             if "implausibly long" in str(m["reason"])]
    assert len(holes) == 2, holes
    # A long device no sysfs names can't size its refusal either.
    record, size = run(
        f"36 25 0:32 / {mount} rw - btrfs /dev/{'x' * 100_000} "
        "rw,subvolid=5,subvol=/\n")
    assert size < 20_000 and record["btrfs"] == []
    assert all(len(str(m["reason"])) < 250 for m in _rows(record, "missing"))
    # Repetition and ids nobody sampled don't multiply the hole: one
    # per qgroup it leaves unnamed. A name mountinfo disagrees about,
    # one side implausible included, stays unnamed rather than picking
    # a winner, an ordinary backslash subvolume doesn't move, and a
    # device at the bound is carried whole.
    device = "x" * (4096 - len("/loop7")) + "/loop7"
    record, _ = run(
        f"36 25 0:32 / {mount} rw - btrfs {device} rw,subvolid=5,subvol=/\n"
        f"37 36 0:32 /lane-a {root}/lane-a rw - btrfs /dev/loop7 "
        "rw,subvolid=256,subvol=/lane-a\n"
        + "".join(
            f"4{index} 36 0:32 /x {root}/x rw - btrfs /dev/loop7 "
            f"rw,subvolid=256,subvol=/{'s' * 5000}{index}\n"
            for index in range(3))
        + f"50 36 0:32 /y {root}/y rw - btrfs /dev/loop7 "
          f"rw,subvolid=999,subvol=/{'s' * 5000}\n"
        + f"51 36 0:32 /z {root}/z rw - btrfs /dev/loop7 "
          "rw,subvolid=257,subvol=/a\\134b\n")
    (image,) = _rows(record, "btrfs")
    assert image["device"] == device
    qgroups = {q["id"]: q for q in _rows(image, "qgroups")}
    assert qgroups["0/256"]["subvolume"] is None
    assert qgroups["0/257"]["subvolume"] == "/a\\b"
    assert sum("implausibly long" in str(m["reason"])
               for m in _rows(record, "missing")) == 1
    # The bound itself: 4096 characters is a path, 4097 is a hole.
    record, _ = run(
        f"36 25 0:32 / {mount} rw - btrfs /dev/loop7 rw,subvolid=5,subvol=/\n"
        f"37 36 0:32 /a {root}/a rw - btrfs /dev/loop7 "
        f"rw,subvolid=256,subvol=/{'s' * 4095}\n"
        f"38 36 0:32 /b {root}/b rw - btrfs /dev/loop7 "
        f"rw,subvolid=257,subvol=/{'t' * 4096}\n")
    (image,) = _rows(record, "btrfs")
    qgroups = {q["id"]: q for q in _rows(image, "qgroups")}
    assert qgroups["0/256"]["subvolume"] == "/" + "s" * 4095
    assert qgroups["0/257"]["subvolume"] is None


def test_a_long_output_path_does_not_size_its_refusal(
        tmp_path: Path, capfd: pytest.CaptureFixture[str]) -> None:
    """Only the parser's refusal got the bound, so an output under a
    100,000-character component refused at exit 2 in a 200 KB document,
    the path carried once by the message and again inside the OSError.
    The bound sits before the document and stderr split now, so the open,
    the write, the fsync and the close all keep one length."""
    root = _fixture(tmp_path)
    base = [sys.executable, str(SCRIPT), "--cache-root", f"c={root}/cache",
            "--meminfo", str(root / "meminfo")]
    deep = root
    for _ in range(12):
        deep = deep / ("d" * 200)
    deep.mkdir(parents=True)
    (deep / "full").symlink_to("/dev/full")
    (deep / "null").symlink_to("/dev/null")
    for target in ("/" + "x" * 100_000 + "/out.jsonl", str(deep),
                   str(deep / "full"), str(deep / "null")):
        done = subprocess.run([*base, "--output", target, "--json"],
                              capture_output=True, text=True)
        assert done.returncode == 2, target[-20:]
        assert len(done.stdout) < 1000 and len(done.stderr) < 1000, target[-20:]
        message = str(_strict(done.stdout)["message"])
        assert len(message) <= 500 and message in done.stderr
        assert "Traceback" not in done.stderr
    plain = subprocess.run([*base, "--output", "/" + "x" * 100_000],
                           capture_output=True, text=True)
    assert plain.returncode == 2 and plain.stdout == ""
    assert len(plain.stderr) < 1000
    # Raw bytes expand when shown, so the cut comes after the showing.
    raw = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--cache-root", b"c=" + os.fsencode(root / "cache"),
         b"--meminfo", os.fsencode(root / "meminfo"),
         b"--output", b"/" + b"\xff" * 10_000 + b"/out", b"--json"],
        capture_output=True)
    assert raw.returncode == 2 and b"\xff" not in raw.stdout + raw.stderr
    assert len(str(_strict(raw.stdout.decode("utf-8"))["message"])) <= 500
    assert len(raw.stderr) < 1000
    # The close refusal travels the same path, which a subprocess can't
    # arrange without patching os.close under the script.
    assert rs._fail("cannot close " + "x" * 100_000, True) == 2
    captured = capfd.readouterr()
    assert len(str(_strict(captured.out)["message"])) <= 500
    assert len(captured.err) < 1000


def test_shown_names_do_not_collide(tmp_path: Path) -> None:
    """A raw byte and the six literal characters that spell its escape
    showed identically, so two caches published one label and a cgroup
    tree published one path twice. Escape-shaped text is shown with its
    backslash escaped; an ordinary backslash isn't touched, because
    doubling each one would move valid subvolume names."""
    raw = "\udcff"
    named = [raw, "\\udcff", "\\\\udcff", "\\" + raw, "\\u005c",
             "\\u005cudcff", "\\u005c" + raw, "\udcfe", "\\udcfe",
             "\ud800", "\\ud800", "\\udfff", "a" + raw + "b", "a\\udcffb"]
    assert len(set(named)) == len(named)
    assert len({rs._shown(name) for name in named}) == len(named)
    assert rs._shown(raw) == "\\udcff"
    assert rs._shown("\\udcff") == "\\u005cudcff"
    for ordinary in ("/lane\\a", "\\777", "\\ud", "\\u12", "\\uDCFF",
                     "\\u005C", "C:\\users\\lane", "café", "\U0001f600"):
        assert rs._shown(ordinary) == ordinary
    root = _fixture(tmp_path)
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--cache-root", b"\xff=" + os.fsencode(root / "cache"),
         b"--cache-root", b"\\udcff=" + os.fsencode(root / "cache"),
         b"--meminfo", os.fsencode(root / "meminfo")], capture_output=True)
    assert done.returncode == 0, done.stderr
    labels = [c["label"] for c in _rows(_strict(done.stdout.decode("utf-8")),
                                        "caches")]
    assert labels == ["\\udcff", "\\u005cudcff"]
    tree = os.fsencode(tmp_path) + b"/cg-collision"
    for name in (b"s-\xff.scope", b"s-\\udcff.scope"):
        os.makedirs(tree + b"/" + name)
    done = subprocess.run(
        [os.fsencode(sys.executable), os.fsencode(SCRIPT),
         b"--cgroup-root", b"u=" + tree,
         b"--meminfo", os.fsencode(root / "meminfo")], capture_output=True)
    assert done.returncode == 0, done.stderr
    record = _strict(done.stdout.decode("utf-8"))
    paths = [str(c["path"]) for c in _rows(record, "cgroups")]
    assert len(paths) == 3 and len(set(paths)) == 3, paths
    assert "s-\\udcff.scope" in paths
    assert "s-\\u005cudcff.scope" in paths
    # Showing isn't idempotent, so nothing may escape a name on the way
    # to the edge that publishes it: repr of a bad word and the filename
    # inside an OSError both used to, and one raw-byte output path read
    # two ways in a single refusal.
    os.makedirs(os.fsencode(tmp_path) + b"/dir-\xff", exist_ok=True)
    for args, wanted in (([b"--samples", b"\xff"], "'\\udcff'"),
                         ([b"--cache-root", b"\xff"], "got '\\udcff'"),
                         ([b"--output", os.fsencode(tmp_path) + b"/dir-\xff"],
                          "dir-\\udcff: [Errno 21] Is a directory")):
        done = subprocess.run(
            [os.fsencode(sys.executable), os.fsencode(SCRIPT),
             b"--cache-root", b"c=" + os.fsencode(root / "cache"),
             b"--meminfo", os.fsencode(root / "meminfo"), *args, b"--json"],
            capture_output=True)
        assert done.returncode == 2, args
        message = str(_strict(done.stdout.decode("utf-8"))["message"])
        assert wanted in message and "\\u005c" not in message, message
