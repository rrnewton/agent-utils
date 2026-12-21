"""The farm reaper harvests first, keeps live and mounted folders whole,
and only ever deletes a finished folder's tree beside intact receipts."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import time
from pathlib import Path
from types import ModuleType

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
RECIPE = REPO_ROOT / "scripts" / "disposable-farm"
ENV = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t",
       "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(
        f"_{name}_under_test", RECIPE / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


@pytest.fixture
def fr(monkeypatch: pytest.MonkeyPatch) -> ModuleType:
    module = load("farm_reaper")
    # A quiet host by default; each test adds back the one hazard it judges.
    monkeypatch.setattr(module, "mounts", list)
    monkeypatch.setattr(module, "loop_sources", list)
    monkeypatch.setattr(module, "units", dict)
    monkeypatch.setattr(module, "farm_procs", dict)
    return module


def folder(tmp_path: Path, name: str = "farm-x-12345678", done: bool = True,
           git: bool = True) -> Path:
    d = tmp_path / name
    (d / "tree").mkdir(parents=True)
    (d / "logs").mkdir()
    (d / "tree" / "big.bin").write_bytes(b"x" * 4096)
    (d / "tree.tar.gz").write_bytes(b"tar")
    (d / "summary.txt").write_text("rc=0\n")
    (d / "logs" / "farm.log").write_text("pass\n")
    if done:
        (d / "DONE").write_text("0\n")
    if git:
        subprocess.run(["git", "init", "-q", str(d / "tree")], check=True, env=ENV)
        subprocess.run(["git", "-C", str(d / "tree"), "add", "-A"],
                       check=True, env=ENV)
        subprocess.run(["git", "-C", str(d / "tree"), "commit", "-qm", "x"],
                       check=True, env=ENV)
    return d


def test_finished_folder_loses_only_the_disposable_parts(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "bin").mkdir()
    (d / "bin" / "python3").symlink_to(sys.executable)
    row = fr.reap(d, apply=True)
    assert row["reaped_bytes"] > 4096 and row["head"]
    assert not (d / "tree").exists() and not (d / "tree.tar.gz").exists()
    assert (d / "summary.txt").read_text() == "rc=0\n"
    assert (d / "DONE").is_file() and (d / "logs" / "farm.log").is_file()
    retention = (d / "RETENTION.txt").read_text()
    assert "deleted tree/ and tree.tar.gz only" in retention
    assert str(row["head"]) in retention and "kept symlink" in retention
    for line in (d / "PRESERVED.sha256").read_text().splitlines():
        digest, rel = line.split("  ")
        assert hashlib.sha256((d / rel).read_bytes()).hexdigest() == digest


def test_dry_run_deletes_nothing_and_runs_no_harvest(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "harvest.py").write_text("raise SystemExit(3)\n")
    row = fr.reap(d, apply=False)
    assert row["applied"] is False and (d / "tree").is_dir()
    assert not (d / "RETENTION.txt").exists()


@pytest.mark.parametrize("hazard", [
    "no-done", "keep-tree", "unit", "scope", "process", "cwd", "mount",
    "eden-inside", "eden-parent", "loop", "symlink", "tar-symlink",
    "not-git", "empty-harvest"])
def test_every_hazard_keeps_the_folder_whole(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        hazard: str) -> None:
    d = folder(tmp_path, done=hazard != "no-done", git=hazard != "not-git")
    if hazard == "keep-tree":
        (d / "KEEP-TREE").touch()
    elif hazard == "unit":
        monkeypatch.setattr(fr, "units", lambda: {
            f"{d.name}.service": {"active": "active", "sub": "running",
                                  "desc": ""}})
    elif hazard == "scope":
        # The dagrun scope's name says nothing; its description names the tree.
        monkeypatch.setattr(fr, "units", lambda: {
            "dagrun-1131099.scope": {
                "active": "active", "sub": "running",
                "desc": f"[systemd-run] {d}/tree/dagrun run --dag x"}})
    elif hazard == "process":
        monkeypatch.setattr(fr, "farm_procs",
                            lambda: {4242: (f"bash {d}/run-farm.sh", "/")})
    elif hazard == "cwd":
        monkeypatch.setattr(fr, "farm_procs",
                            lambda: {4242: ("cargo test", str(d / "tree"))})
    elif hazard == "mount":
        monkeypatch.setattr(fr, "mounts", lambda: [
            ("/dev/loop3", str(d / "tree"), "ext4")])
    elif hazard == "eden-inside":
        monkeypatch.setattr(fr, "mounts", lambda: [
            ("edenfs:", str(d / "tree" / "checkout"), "fuse.edenfs")])
    elif hazard == "eden-parent":
        monkeypatch.setattr(fr, "mounts", lambda: [
            ("edenfs:", str(tmp_path), "fuse.edenfs")])
    elif hazard == "loop":
        monkeypatch.setattr(fr, "loop_sources",
                            lambda: [str(d / "slot.img")])
    elif hazard == "symlink":
        subprocess.run(["rm", "-rf", str(d / "tree")], check=True)
        (d / "tree").symlink_to(tmp_path)
    elif hazard == "tar-symlink":
        (d / "tree.tar.gz").unlink()
        (d / "tree.tar.gz").symlink_to(d / "summary.txt")
    elif hazard == "empty-harvest":
        (d / "harvest.tar.gz").touch()
    row = fr.reap(d, apply=True)
    assert "kept" in row and "reaped_bytes" not in row, row
    assert (d / "tree").exists() and (d / "tree.tar.gz").exists()
    assert not (d / "RETENTION.txt").exists()


def test_a_normal_parent_mount_and_a_sibling_do_not_block(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    d = folder(tmp_path)
    monkeypatch.setattr(fr, "mounts", lambda: [
        ("/dev/nvme0n1", str(tmp_path), "btrfs"),
        ("edenfs:", str(tmp_path / "elsewhere"), "fuse.edenfs")])
    monkeypatch.setattr(fr, "farm_procs", lambda: {
        4242: (f"bash {tmp_path}/{d.name}-auto-reap.sh", "/"),
        4243: (f"bash {tmp_path}/{d.name}5/run-farm.sh", "/")})
    monkeypatch.setattr(fr, "units", lambda: {
        f"{d.name}.service": {"active": "active", "sub": "exited", "desc": ""}})
    assert fr.blockers(d) == []


def test_own_harvest_runs_first_and_its_failure_keeps_everything(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    # The harvest can only succeed while the tree is still there, which
    # is what proves the order rather than asserting it.
    (d / "harvest.py").write_text(
        "import pathlib\n"
        "b = pathlib.Path(__file__).parent\n"
        "assert (b / 'tree' / 'big.bin').is_file()\n"
        "(b / 'harvest.tar.gz').write_bytes(b'harvested')\n")
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row
    assert (d / "harvest.tar.gz").read_bytes() == b"harvested"
    assert "harvest.tar.gz" in (d / "PRESERVED.sha256").read_text()

    for name, body in (("farm-y-87654321", "raise SystemExit(3)\n"),
                       ("farm-z-87654322", "pass\n")):
        e = folder(tmp_path, name)
        (e / "harvest.py").write_text(body)
        row = fr.reap(e, apply=True)
        assert "kept" in row and (e / "tree").is_dir(), row


def test_a_blocker_that_appears_during_the_harvest_still_refuses(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "harvest.py").write_text(
        "import pathlib\n"
        "b = pathlib.Path(__file__).parent\n"
        "(b / 'harvest.tar.gz').write_bytes(b'h')\n"
        "(b / 'KEEP-TREE').touch()\n")  # a rerun claimed it meanwhile
    row = fr.reap(d, apply=True)
    assert "kept" in row and (d / "tree").is_dir()


def test_dirty_tracked_tree_saves_staged_and_unstaged_alike(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    t = d / "tree"
    (t / "big.bin").write_bytes(b"staged\n")
    subprocess.run(["git", "-C", str(t), "add", "big.bin"], check=True, env=ENV)
    (t / "big.bin").write_bytes(b"staged then edited\n")
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row and row["dirty"]
    diff = (d / "reap-tree-dirty.diff").read_text()
    assert "+staged then edited" in diff
    assert "reap-tree-dirty.diff" in (d / "PRESERVED.sha256").read_text()


def test_untracked_and_tar_only_folders_stay_whole(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "tree" / "only-here.txt").write_text("evidence\n")
    assert "kept" in fr.reap(d, apply=True)
    assert (d / "tree" / "only-here.txt").is_file()

    e = folder(tmp_path, "farm-t-11112222")
    subprocess.run(["rm", "-rf", str(e / "tree")], check=True)
    assert "kept" in fr.reap(e, apply=True) and (e / "tree.tar.gz").exists()


def test_grace_waits_for_the_newest_receipt(fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    old = time.time() - 7200
    for p in (d / "DONE", d / "summary.txt", d / "logs" / "farm.log",
              d / "tree.tar.gz"):
        os.utime(p, (old, old))
    assert fr.wait_terminal(d, grace=3600, bound=1) == []
    (d / "RERUN-DONE").write_text("0\n")  # a rerun earns a fresh hour
    why = fr.wait_terminal(d, grace=3600, bound=0.2, poll=0.05)
    assert why and "grace" in why[0]


def test_wait_ends_at_once_without_done(fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path, done=False)
    assert "no DONE" in fr.wait_terminal(d, grace=0, bound=60)[0]


def test_detach_honours_keep_tree_env(fr: ModuleType, tmp_path: Path,
                                      monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("FARM_KEEP_TREE", "1")
    assert fr.detach("farm-x-12345678", tmp_path, 3600) == 0


def test_named_refusals_exit_two_and_a_sweep_does_not(
        fr: ModuleType, tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    folder(tmp_path, "farm-live-00000001", done=False)
    assert fr.main(["--root", str(tmp_path), "--apply",
                    "--only", "farm-live-00000001"]) == 2
    assert "no DONE" in capsys.readouterr().out
    assert fr.main(["--root", str(tmp_path), "--apply"]) == 0
    assert fr.main(["--root", str(tmp_path), "--only", "../farm-x"]) == 2
    assert fr.main(["--root", str(tmp_path), "--detach", "not-a-farm"]) == 2


def test_pins_name_exactly_what_a_leg_runs() -> None:
    run_leg = load("run_leg")
    pins = run_leg.load_pins(RECIPE / "pins.json")
    assert pins["farmd"]["commit"] and len(str(pins["farmd"]["commit"])) == 40
    assert pins["leg"]["network"] == "none"
    cfg = run_leg.worker_config("leg-a", "/usr/local/bin/cargo-focused",
                                ["farmd", "-"], Path("/w/farm"), Path("/s"), pins)
    profile = cfg["profiles"]["leg-a"]
    assert profile["argv"] == ["/usr/local/bin/cargo-focused", "farmd", "-"]
    assert profile["executor"]["image"] == pins["image"]
    assert profile["executor"]["storage_root"] == "/s/podman"
    # The recipe doesn't track the product crate, in either script.
    for script in ("run_leg.py", "farm_reaper.py"):
        assert "rs/farmd" not in (RECIPE / script).read_text()


def test_driver_refuses_an_unpinned_farmd(tmp_path: Path) -> None:
    run_leg = load("run_leg")
    pins = run_leg.load_pins(RECIPE / "pins.json")
    fake = tmp_path / "farmd"
    fake.write_text("#!/bin/sh\necho 'farmd 9.9.9'\necho 'commit deadbeef'\n")
    fake.chmod(0o755)
    with pytest.raises(SystemExit, match="refusing"):
        run_leg.check_farmd(str(fake), pins)
    fake.write_text("#!/bin/sh\necho 'farmd %s'\necho 'commit %s'\n"
                    % (pins["farmd"]["version"], pins["farmd"]["commit"]))
    run_leg.check_farmd(str(fake), pins)  # the pinned one passes
    bad = tmp_path / "pins.json"
    bad.write_text(json.dumps({**pins, "image": "localhost/x:latest"}))
    with pytest.raises(SystemExit, match="digest"):
        run_leg.load_pins(bad)
