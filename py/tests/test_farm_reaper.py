"""The farm reaper harvests first, keeps live and mounted folders whole,
and only ever deletes a finished folder's tree beside intact receipts."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tarfile
import time
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Protocol, cast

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


def git(tree: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(tree), *args], check=True,
                          env=ENV, capture_output=True, text=True).stdout.strip()


def commit(tree: Path, message: str = "more") -> None:
    git(tree, "add", "-A")
    git(tree, "commit", "-qm", message)


def kept(row: dict[str, object], d: Path) -> str:
    assert "kept" in row and "reaped_bytes" not in row, row
    assert (d / "tree").is_dir() and (d / "tree.tar.gz").exists()
    why = row["kept"]
    assert isinstance(why, list)
    return "; ".join(str(x) for x in why)


def fail_command(fr: ModuleType, monkeypatch: pytest.MonkeyPatch,
                 needle: tuple[str, ...]) -> None:
    """Make one external command fail, in text and bytes alike."""
    def hit(args: tuple[str, ...]) -> bool:
        return any(args[i:i + len(needle)] == needle
                   for i in range(len(args) - len(needle) + 1))

    real = fr.run
    monkeypatch.setattr(fr, "run", lambda *a: subprocess.CompletedProcess(
        a, 128, "", "boom") if hit(a) else real(*a))
    real_bytes = getattr(fr, "run_bytes", None)
    if real_bytes is not None:
        monkeypatch.setattr(fr, "run_bytes", lambda *a: subprocess.CompletedProcess(
            a, 128, b"", b"boom") if hit(a) else real_bytes(*a))


def test_a_corrupt_index_does_not_read_as_a_clean_tree(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "tree" / ".git" / "index").write_bytes(b"garbage")
    (d / "tree" / "big.bin").write_bytes(b"dirty and only here\n")
    assert subprocess.run(["git", "-C", str(d / "tree"), "status",
                           "--porcelain"], capture_output=True).returncode != 0
    assert "git" in kept(fr.reap(d, apply=True), d)
    assert (d / "tree" / "big.bin").read_bytes() == b"dirty and only here\n"


@pytest.mark.parametrize("needle", [
    ("rev-parse", "HEAD"), ("rev-parse", "HEAD^{tree}"), ("status",),
    ("diff", "--raw"), ("diff", "--binary"), ("ls-tree",),
    ("bundle", "create"), ("bundle", "verify"), ("bundle", "list-heads"),
    ("--is-shallow-repository",), ("config", "--list"), ("ls-files",),
    ("--git-common-dir",), ("du",)])
def test_every_failed_command_a_decision_rests_on_keeps_the_folder(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        needle: tuple[str, ...]) -> None:
    d = folder(tmp_path)
    (d / "tree" / "big.bin").write_bytes(b"dirty\n")
    fail_command(fr, monkeypatch, needle)
    assert kept(fr.reap(d, apply=True), d)
    assert not (d / "RETENTION.txt").exists()


@pytest.mark.parametrize("tool", ["systemctl", "losetup"])
def test_a_down_host_list_is_not_a_quiet_host(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        tool: str) -> None:
    fresh = load("farm_reaper")  # the real readers, not the fixture's quiet host
    d = folder(tmp_path)
    monkeypatch.setattr(fresh, "mounts", list)
    monkeypatch.setattr(fresh, "farm_procs", dict)
    if tool == "systemctl":
        monkeypatch.setattr(fresh, "loop_sources", list)
    else:
        monkeypatch.setattr(fresh, "units", dict)
    fail_command(fresh, monkeypatch, (tool,))
    why = fresh.blockers(d)
    assert any(tool in w for w in why), why
    assert kept(fresh.reap(d, apply=True), d)


def test_an_unreadable_mount_list_keeps_the_folder(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    fresh = load("farm_reaper")
    d = folder(tmp_path)
    real_mounts = fresh.mounts
    monkeypatch.setattr(fresh, "mounts",
                        lambda: real_mounts(tmp_path / "no-such-mounts"))
    monkeypatch.setattr(fresh, "loop_sources", list)
    monkeypatch.setattr(fresh, "units", dict)
    monkeypatch.setattr(fresh, "farm_procs", dict)
    assert any("mount" in w for w in fresh.blockers(d))
    assert kept(fresh.reap(d, apply=True), d)



class _Run(Protocol):
    def __call__(self, *a: str) -> subprocess.CompletedProcess[str]: ...


HARVEST = ("import os, pathlib, subprocess, sys\n"
           "b = pathlib.Path(__file__).parent\n"
           "(b / 'harvest.tar.gz').write_bytes(b'h')\n")


@pytest.mark.parametrize("mutation", [
    "(b / 'tree/big.bin').write_bytes(b'changed by harvest')\n",
    "(b / 'tree/new.txt').write_text('untracked after')\n",
    "(b / 'DONE').write_text('0\\n'); os.utime(b / 'DONE', (2e9, 2e9))\n",
    "(b / 'tree.tar.gz').write_bytes(b'a different tarball')\n",
    ("subprocess.run(['git', '-C', str(b / 'tree'), 'commit', '-q',"
     " '--allow-empty', '-m', 'rerun'], check=True, env={**os.environ,"
     " 'GIT_AUTHOR_NAME': 't', 'GIT_AUTHOR_EMAIL': 't@t',"
     " 'GIT_COMMITTER_NAME': 't', 'GIT_COMMITTER_EMAIL': 't@t'})\n"),
])
def test_a_folder_that_moves_during_its_harvest_stays_whole(
        fr: ModuleType, tmp_path: Path, mutation: str) -> None:
    d = folder(tmp_path)
    (d / "harvest.py").write_text(HARVEST + mutation)
    why = kept(fr.reap(d, apply=True), d)
    assert "changed" in why, why


def test_a_dirty_file_edited_again_during_the_harvest_stays_whole(
        fr: ModuleType, tmp_path: Path) -> None:
    # Status alone reads the same before and after; the diff is the identity.
    d = folder(tmp_path)
    (d / "tree" / "big.bin").write_bytes(b"dirty before\n")
    before = git(d / "tree", "status", "--porcelain")
    (d / "harvest.py").write_text(
        HARVEST + "(b / 'tree/big.bin').write_bytes(b'dirty after')\n")
    assert "changed" in kept(fr.reap(d, apply=True), d)
    assert git(d / "tree", "status", "--porcelain") == before
    assert (d / "tree" / "big.bin").read_bytes() == b"dirty after"


@pytest.mark.parametrize("target", ["tree", "receipt", "done"])
def test_a_folder_that_moves_while_hashing_stays_whole(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        target: str) -> None:
    d = folder(tmp_path)
    real = cast(Callable[[Path], tuple[int, list[str]]], fr.preserve_hashes)

    def hashing_then_moving(folder_path: Path) -> tuple[int, list[str]]:
        out = real(folder_path)
        if target == "tree":
            (folder_path / "tree" / "big.bin").write_bytes(b"rerun edit")
        elif target == "receipt":
            (folder_path / "summary.txt").write_text("rc=1 rerun\n")
        else:
            os.utime(folder_path / "DONE", (2e9, 2e9))
        return out

    monkeypatch.setattr(fr, "preserve_hashes", hashing_then_moving)
    assert "changed" in kept(fr.reap(d, apply=True), d)
    assert not (d / "RETENTION.txt").exists()


def test_an_existing_harvest_is_refreshed_not_trusted(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "harvest.tar.gz").write_bytes(b"old")
    (d / "harvest.py").write_text(
        HARVEST.replace("b'h'", "b'new'"))
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row
    assert (d / "harvest.tar.gz").read_bytes() == b"new"


@pytest.mark.parametrize("script", ["pass\n", "raise SystemExit(3)\n"])
def test_a_harvest_that_does_not_refresh_keeps_the_old_one_and_the_tree(
        fr: ModuleType, tmp_path: Path, script: str) -> None:
    d = folder(tmp_path)
    (d / "harvest.tar.gz").write_bytes(b"old")
    (d / "harvest.py").write_text(script)
    assert "harvest" in kept(fr.reap(d, apply=True), d)
    assert (d / "harvest.tar.gz").read_bytes() == b"old"


def test_an_empty_harvest_with_a_script_is_harvested_again(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "harvest.tar.gz").touch()
    (d / "harvest.py").write_text(HARVEST)
    assert "reaped_bytes" in fr.reap(d, apply=True)
    assert (d / "harvest.tar.gz").read_bytes() == b"h"


def test_a_stale_harvest_no_script_can_refresh_keeps_the_folder(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "harvest.tar.gz").write_bytes(b"from an earlier run")
    old = time.time() - 7200
    os.utime(d / "harvest.tar.gz", (old, old))  # DONE and the receipts are newer
    why = kept(fr.reap(d, apply=True), d)
    assert "harvest.tar.gz" in why and "older" in why, why
    fresh = time.time() + 60
    os.utime(d / "harvest.tar.gz", (fresh, fresh))
    assert "reaped_bytes" in fr.reap(d, apply=True)


def test_mount_blockers_come_before_the_filesystem_is_touched(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    # The folder doesn't exist, so any stat of KEEP-TREE or DONE would add
    # its own reason, and asking the host lists would be work done too late.
    d = tmp_path / "farm-e-44444444"
    monkeypatch.setattr(fr, "mounts", lambda: [
        ("edenfs:", str(tmp_path), "fuse.edenfs")])

    def forbidden() -> dict[str, object]:
        raise AssertionError("host lists read after a mount blocker")

    monkeypatch.setattr(fr, "units", forbidden)
    monkeypatch.setattr(fr, "farm_procs", forbidden)
    why = fr.blockers(d)
    assert len(why) == 1 and "Eden" in why[0], why
    # The wait and the grace paths don't read receipts under a mount either.
    assert fr.wait_terminal(d, grace=3600, bound=0.1, poll=0.02) == why


def test_a_symlinked_root_does_not_hide_an_eden_checkout(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    real = tmp_path / "eden"
    real.mkdir()
    d = folder(real, "farm-e-44444444")
    link = tmp_path / "link"
    link.symlink_to(real)
    monkeypatch.setattr(fr, "mounts", lambda: [
        ("edenfs:", str(real), "fuse.edenfs")])
    assert any("Eden" in w for w in fr.blockers(link / d.name))
    for argv in (["--only", d.name], ["--only", d.name, "--grace-seconds", "3600"],
                 ["--only", d.name, "--wait-terminal", "0.1"]):
        assert fr.main(["--root", str(link), "--apply", *argv]) == 2
        assert "Eden" in capsys.readouterr().out
    assert (d / "tree").is_dir()


def test_a_sweep_refuses_an_eden_root_before_listing_it(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    d = folder(tmp_path)
    monkeypatch.setattr(fr, "mounts", lambda: [
        ("edenfs:", str(tmp_path), "fuse.edenfs")])

    def forbidden_glob(self: Path, pattern: str) -> object:
        raise AssertionError("the sweep listed a mounted root")

    monkeypatch.setattr(Path, "glob", forbidden_glob)
    assert fr.main(["--root", str(tmp_path), "--apply"]) == 2
    assert "Eden" in capsys.readouterr().out
    assert (d / "tree").is_dir()


def test_path_boundaries_cover_quoting_and_punctuation(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    d = folder(tmp_path)
    for text in (f"bash '{d}'", f"tool --dir={d}", f"tool {d},x",
                 f'tool "{d}/tree"', f"tool {d}:x", f"tool ({d})",
                 f"tool {d};x"):
        assert fr._names(d, text), text
    for text in (f"bash {tmp_path}/{d.name}-auto-reap.sh",
                 f"bash {tmp_path}/{d.name}5/run.sh",
                 f"bash {tmp_path}/{d.name}_old/run.sh",
                 f"bash {tmp_path}/{d.name}.bak/run.sh"):
        assert not fr._names(d, text), text
    monkeypatch.setattr(fr, "farm_procs",
                        lambda: {4242: (f"bash '{d}'", "/")})
    assert any("process" in w for w in fr.blockers(d))


def test_the_bundle_keeps_a_commit_no_remote_ever_saw(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    tree = d / "tree"
    (tree / "big.bin").write_bytes(b"reset away\n")
    commit(tree, "lost")
    lost = git(tree, "rev-parse", "HEAD")
    git(tree, "reset", "-q", "--hard", "HEAD^")
    head = git(tree, "rev-parse", "HEAD")
    other = git(tree, "commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "side")
    git(tree, "update-ref", "refs/heads/side", other)
    (tree / "big.bin").write_bytes(b"stashed work\n")
    git(tree, "stash", "push", "-qm", "keep me")
    git(tree, "checkout", "-q", "--detach")
    git(tree, "commit", "-q", "--allow-empty", "-m", "farmed, never pushed")
    head = git(tree, "rev-parse", "HEAD")  # detached, and no ref names it
    assert git(tree, "status", "--porcelain") == ""
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row, row
    bundle = d / "reap-head.bundle"
    assert bundle.stat().st_size > 0
    assert "reap-head.bundle" in (d / "PRESERVED.sha256").read_text()
    heads = subprocess.run(["git", "bundle", "list-heads", str(bundle)],
                           check=True, capture_output=True, text=True).stdout
    assert head in heads and other in heads and "refs/stash" in heads
    clone = tmp_path / "clone"
    subprocess.run(["git", "clone", "-q", str(bundle), str(clone)],
                   check=True, env=ENV)
    assert git(clone, "rev-parse", "HEAD") == head
    assert git(clone, "cat-file", "-t", other) == "commit"
    assert git(clone, "cat-file", "-t", lost) == "commit"  # the reflog rode along


def add_submodule(tmp_path: Path, d: Path, ignore: bool = False) -> str:
    src = tmp_path / "sub-src"
    src.mkdir()
    (src / "s.txt").write_text("only in the submodule\n")
    subprocess.run(["git", "init", "-q", str(src)], check=True, env=ENV)
    commit(src, "sub")
    git(d / "tree", "-c", "protocol.file.allow=always",
        "submodule", "add", "-q", str(src), "ext/sub")
    if ignore:
        # A superproject may be configured to say nothing about its
        # submodules, so the reaper has to look at them itself.
        git(d / "tree", "config", "-f", ".gitmodules",
            "submodule.ext/sub.ignore", "all")
    commit(d / "tree", "submodule")
    return git(src, "rev-parse", "HEAD")


def test_a_clean_submodule_gets_its_own_bundle(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    sub_head = add_submodule(tmp_path, d)
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row, row
    bundle = d / "reap-submodule-bundles" / "ext" / "sub.bundle"
    assert bundle.stat().st_size > 0
    clone = tmp_path / "sub-clone"
    subprocess.run(["git", "clone", "-q", str(bundle), str(clone)],
                   check=True, env=ENV)
    assert git(clone, "rev-parse", "HEAD") == sub_head
    assert (clone / "s.txt").read_text() == "only in the submodule\n"


@pytest.mark.parametrize("damage", ["dirty", "untracked", "moved"])
def test_an_ignored_submodule_still_keeps_the_folder(
        fr: ModuleType, tmp_path: Path, damage: str) -> None:
    d = folder(tmp_path)
    add_submodule(tmp_path, d, ignore=True)
    raw = git(d / "tree", "diff", "--raw", "HEAD")
    # Each case is invisible from the superproject in this configuration.
    if damage == "dirty":
        (d / "tree/ext/sub/s.txt").write_text("edited\n")
    elif damage == "untracked":
        (d / "tree/ext/sub/new.txt").write_text("new\n")
    else:
        git(d / "tree/ext/sub", "commit", "-q", "--allow-empty", "-m", "ahead")
    assert git(d / "tree", "diff", "--raw", "HEAD") == raw
    assert "submodule" in kept(fr.reap(d, apply=True), d)


def test_retention_is_written_before_anything_is_deleted(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    d = folder(tmp_path)
    seen: list[str] = []
    real = cast(_Run, fr.run)

    def failing_rm(*a: str) -> subprocess.CompletedProcess[str]:
        if "rm" in a:
            seen.append((d / "RETENTION.txt").read_text())
            return subprocess.CompletedProcess(a, 1, "", "rm refused")
        return real(*a)

    monkeypatch.setattr(fr, "run", failing_rm)
    assert kept(fr.reap(d, apply=True), d)
    assert seen and "why-safe" in seen[0] and "reap-head.bundle" in seen[0]
    assert "failed" in (d / "RETENTION.txt").read_text()


def test_ignored_files_are_disposable_and_the_docs_say_so(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "tree/.gitignore").write_text("build/\n")
    commit(d / "tree", "ignore")
    (d / "tree/build").mkdir()
    (d / "tree/build/out.bin").write_bytes(b"build output")
    assert "reaped_bytes" in fr.reap(d, apply=True)
    assert "ignored" in (d / "RETENTION.txt").read_text()
    readme = (RECIPE / "README.md").read_text()
    assert "ignored means disposable" in readme
    assert "open file" in readme  # the process check's blind spot, stated


def test_a_non_utf8_dirty_diff_moves_as_bytes(
        fr: ModuleType, tmp_path: Path) -> None:
    d = folder(tmp_path)
    (d / "tree/f.txt").write_bytes(b"\xff\xfe original\n")
    commit(d / "tree", "latin")
    (d / "tree/f.txt").write_bytes(b"\x80\x81 changed\n")
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row, row
    assert b"\x80\x81 changed" in (d / "reap-tree-dirty.diff").read_bytes()
    # The receipt still reproduces the tree: clone the bundle, apply the diff.
    clone = tmp_path / "again"
    subprocess.run(["git", "clone", "-q", str(d / "reap-head.bundle"),
                    str(clone)], check=True, env=ENV)
    diff = (d / "reap-tree-dirty.diff").read_bytes()
    (tmp_path / "change.diff").write_bytes(diff[diff.index(b"diff --git"):])
    git(clone, "apply", str(tmp_path / "change.diff"))
    assert (clone / "f.txt").read_bytes() == b"\x80\x81 changed\n"


def test_hashing_a_large_receipt_does_not_load_it(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    d = folder(tmp_path)
    (d / "harvest.tar.gz").write_bytes(b"y" * (3 * 1024 * 1024))

    def forbidden(self: Path) -> bytes:
        raise AssertionError("preserve_hashes loaded a whole file")

    monkeypatch.setattr(Path, "read_bytes", forbidden)
    hashed, _links = fr.preserve_hashes(d)
    monkeypatch.undo()
    assert hashed >= 3
    assert hashlib.sha256(b"y" * (3 * 1024 * 1024)).hexdigest() in \
        (d / "PRESERVED.sha256").read_text()


def test_a_rerun_after_a_refused_reap_does_not_keep_a_stale_diff(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    d = folder(tmp_path)
    (d / "tree/big.bin").write_bytes(b"dirty then\n")
    real = cast(Callable[[Path], tuple[int, list[str]]], fr.preserve_hashes)
    monkeypatch.setattr(fr, "preserve_hashes", lambda p: (
        real(p), (p / "KEEP-TREE").touch())[0])
    assert kept(fr.reap(d, apply=True), d)
    assert (d / "reap-tree-dirty.diff").exists()
    monkeypatch.undo()
    (d / "KEEP-TREE").unlink()
    git(d / "tree", "checkout", "-q", "--", "big.bin")
    assert "reaped_bytes" in fr.reap(d, apply=True)
    assert not (d / "reap-tree-dirty.diff").exists()
    assert "reap-tree-dirty.diff" not in (d / "PRESERVED.sha256").read_text()


def test_a_shallow_tree_stays_whole(fr: ModuleType, tmp_path: Path) -> None:
    src = tmp_path / "src"
    src.mkdir()
    subprocess.run(["git", "init", "-q", str(src)], check=True, env=ENV)
    for i in range(3):
        (src / "f").write_text(str(i))
        commit(src, str(i))
    d = tmp_path / "farm-s-12345678"
    d.mkdir()
    subprocess.run(["git", "clone", "-q", "--depth", "1", f"file://{src}",
                    str(d / "tree")], check=True, env=ENV)
    (d / "tree.tar.gz").write_bytes(b"tar")
    (d / "DONE").write_text("0\n")
    (d / "summary.txt").write_text("rc=0\n")
    assert "shallow" in kept(fr.reap(d, apply=True), d)


@pytest.mark.parametrize("damage,said", [
    ("partial", "partial"), ("assume-unchanged", "assume-unchanged"),
    ("lfs", "LFS"), ("conflict", "unmerged")])
def test_a_tree_a_bundle_cannot_carry_stays_whole(
        fr: ModuleType, tmp_path: Path, damage: str, said: str) -> None:
    d = folder(tmp_path)
    tree = d / "tree"
    if damage == "partial":
        git(tree, "config", "extensions.partialclone", "origin")
    elif damage == "assume-unchanged":
        git(tree, "update-index", "--assume-unchanged", "big.bin")
        (tree / "big.bin").write_bytes(b"status says nothing\n")
        assert git(tree, "status", "--porcelain") == ""
    elif damage == "lfs":
        objects = tree / ".git/lfs/objects/ab"
        objects.mkdir(parents=True)
        (objects / "object").write_bytes(b"large")
    else:
        branch = git(tree, "branch", "--show-current")
        git(tree, "branch", "theirs")
        (tree / "big.bin").write_bytes(b"ours\n")
        commit(tree, "ours")
        git(tree, "checkout", "-q", "theirs")
        (tree / "big.bin").write_bytes(b"theirs\n")
        commit(tree, "theirs")
        git(tree, "checkout", "-q", branch)
        subprocess.run(["git", "-C", str(tree), "merge", "theirs"],
                       capture_output=True, env=ENV)
        assert "UU" in git(tree, "status", "--porcelain")
    assert said in kept(fr.reap(d, apply=True), d)


def test_a_sweep_judges_a_mountpoint_folder_before_statting_it(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    d = folder(tmp_path)
    (tmp_path / "farm-reaper.log").write_text("not a folder\n")
    monkeypatch.setattr(fr, "mounts", lambda: [
        ("/dev/loop3", str(d), "ext4")])
    real_is_dir, real_is_link = Path.is_dir, Path.is_symlink

    def guarded(real: Callable[[Path], bool]) -> Callable[[Path], bool]:
        def check(self: Path) -> bool:
            if self == d:
                raise AssertionError("the sweep statted a mountpoint")
            return real(self)
        return check

    monkeypatch.setattr(Path, "is_dir", guarded(real_is_dir))
    monkeypatch.setattr(Path, "is_symlink", guarded(real_is_link))
    assert fr.main(["--root", str(tmp_path), "--apply"]) == 0
    out = capsys.readouterr().out
    assert "mountpoint" in out and "farm-reaper.log" not in out


def test_a_mount_or_down_bus_that_arrives_mid_reap_still_refuses(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    for name, arrive in (
            ("farm-m-11111111", "mount"), ("farm-n-22222222", "bus")):
        d = folder(tmp_path, name)
        real = cast(Callable[[Path], tuple[int, list[str]]], fr.preserve_hashes)

        def hashing_then_arriving(p: Path, arrive: str = arrive,
                                  d: Path = d) -> tuple[int, list[str]]:
            out = real(p)
            if arrive == "mount":
                monkeypatch.setattr(fr, "mounts", lambda: [
                    ("/dev/loop3", str(d / "tree"), "ext4")])
            else:
                def down() -> dict[str, dict[str, str]]:
                    raise fr._HostListUnavailable(
                        "systemctl --user list-units failed rc=1")
                monkeypatch.setattr(fr, "units", down)
            return out

        monkeypatch.setattr(fr, "preserve_hashes", hashing_then_arriving)
        why = kept(fr.reap(d, apply=True), d)
        assert "mountpoint" in why or "systemctl" in why, why
        assert not (d / "RETENTION.txt").exists()
        monkeypatch.undo()
        monkeypatch.setattr(fr, "mounts", list)
        monkeypatch.setattr(fr, "loop_sources", list)
        monkeypatch.setattr(fr, "units", dict)
        monkeypatch.setattr(fr, "farm_procs", dict)


# The stage template adopts the steward's proven trap line verbatim;
# these tests judge the generated folder, not the trap again.

PROVEN_TRAP = (
    "trap '[ -e \"$B/DONE\" ] && python3 \"$B/farm_reaper.py\" "
    "--root \"$(dirname \"$B\")\" --detach \"$(basename \"$B\")\" "
    "|| true' EXIT")


@pytest.fixture
def st(fr: ModuleType, monkeypatch: pytest.MonkeyPatch) -> ModuleType:
    module = load("stage_template")
    monkeypatch.setattr(module, "_FR", fr)  # the quiet-host reaper above
    return module


def stamped(st: ModuleType, tmp_path: Path, name: str = "farm-x-12345678",
            done: str | None = "0\n", commit: str | None = None,
            controls: str = "none") -> Path:
    d = folder(tmp_path, name, done=False)
    head = subprocess.run(["git", "-C", str(d / "tree"), "rev-parse", "HEAD"],
                          capture_output=True, text=True, check=True).stdout.strip()
    body = tmp_path / f"{name}-body.sh"
    body.write_text('say "work"\n')
    ctl = tmp_path / f"{name}-controls.sh"
    ctl.write_text('echo control > "$B/logs/control.log"\n')
    st.stamp(d, d, commit or head, body, ctl, controls=controls)
    if done is not None:
        (d / "DONE").write_text(done)
    return d


def test_both_wrappers_carry_the_proven_trap_immediately_after_b(
        st: ModuleType, tmp_path: Path) -> None:
    assert st.TRAP == PROVEN_TRAP
    d = stamped(st, tmp_path, controls="expected")
    for f in ("farm_reaper.py", "stage_template.py", "harvest.py",
              "FARM-IDENTITY.json", "run-farm.sh", "farm-body.sh",
              "run-controls.sh", "controls-body.sh", "KEEP-TREE",
              "CONTROLS-EXPECTED"):
        assert (d / f).exists(), f
    for script in ("run-farm.sh", "run-controls.sh"):
        lines = (d / script).read_text().splitlines()
        b = next(i for i, x in enumerate(lines) if x.startswith("B="))
        assert lines[b] == f"B={d}" or lines[b] == f"B='{d}'"
        assert lines[b + 1] == PROVEN_TRAP  # the proof's first condition
        assert "--grace" not in "\n".join(lines)  # and its third
        subprocess.run(["bash", "-n", str(d / script)], check=True)
    # The shipped reaper is byte-identical to the checked-in one, since
    # a missing or drifted copy would fail silently into the || true.
    assert (d / "farm_reaper.py").read_bytes() == \
        (RECIPE / "farm_reaper.py").read_bytes()


def test_the_template_refuses_drift_and_unidentified_stamps(
        st: ModuleType, tmp_path: Path) -> None:
    d = stamped(st, tmp_path)
    bad = tmp_path / "bad.sh"
    for text, why in (('B=/elsewhere\n', "assigns B="),
                      ("trap x EXIT\n", "exit trap"),
                      ("farm_reaper.py --detach x\n", "exit trap")):
        bad.write_text(text)
        with pytest.raises(SystemExit, match=why):
            st.stamp(tmp_path / "farm-y-1", tmp_path / "farm-y-1",
                     "0" * 40, bad)
    assert not (tmp_path / "farm-y-1").exists()  # no half-stamped folder
    for commit in ("abc", "0" * 40 + "x", "0" * 41):
        with pytest.raises(SystemExit, match="full commit"):
            st.stamp(tmp_path / "farm-y-1", tmp_path / "farm-y-1", commit,
                     tmp_path / "farm-x-12345678-body.sh")
    (d / "DONE").unlink()
    with pytest.raises(SystemExit, match="different farm"):
        st.stamp(d, d, "1" * 40, tmp_path / "farm-x-12345678-body.sh")


def test_failed_late_and_unidentified_cases_get_named_markers(
        st: ModuleType, tmp_path: Path) -> None:
    d = stamped(st, tmp_path)
    runner = (d / "run-farm.sh").read_text()
    # Failure stays terminal: the wrapper records the code and FAILED,
    # so the trap arms and the receipts outlive the tree.
    assert 'echo "$rc" > "$B/.DONE.tmp.$$"' in runner
    assert '"$B/FAILED"' in runner and "on_signal 143" in runner
    controls = (d / "run-controls.sh").read_text()
    # Late controls remove only the pair, never an operator's KEEP, and
    # their own trap (above, after B=) rearms the reaper.
    assert 'CONTROLS-EXPECTED" ] && [ ! -e "$B/UNIDENTIFIED"' in controls
    assert st.check_identity(d) == ""

    wrong = stamped(st, tmp_path, "farm-u-5", commit="2" * 40)
    assert "stamped commit" in st.check_identity(wrong)
    assert (wrong / "UNIDENTIFIED").exists()
    assert (wrong / "KEEP-TREE").exists() and (wrong / "tree").exists()


def test_classify_names_a_crash_only_once_nothing_is_live(
        st: ModuleType, fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    d = stamped(st, tmp_path, "farm-c-4", done=None)
    assert st.classify(d)["state"] == "staged"  # never started, not crashed
    assert not (d / "CRASHED").exists()
    (d / "STARTED").write_text("pid=1\n")
    assert st.classify(d)["state"] == "crashed"
    assert (d / "CRASHED").exists() and (d / "tree").exists()
    live = stamped(st, tmp_path, "farm-l-6", done=None)
    (live / "STARTED").write_text("pid=1\n")
    monkeypatch.setattr(fr, "units", lambda: {
        "farm-l-6.service": {"active": "active", "sub": "running",
                             "desc": "farm"}})
    assert st.classify(live)["state"] == "live"
    assert not (live / "CRASHED").exists()
    (live / "DONE").write_text("0\n")
    assert st.classify(live)["state"] == "terminal"


def test_the_wrappers_run_the_terminal_path_they_claim(
        st: ModuleType, tmp_path: Path) -> None:
    # Execute both wrappers against a recording reaper stand-in, since
    # string matches can't prove which markers a rerun leaves behind.
    d = stamped(st, tmp_path, "farm-r-7", done=None, controls="expected")
    (d / "farm_reaper.py").write_text(
        "import pathlib, sys\n"
        "p = pathlib.Path(__file__).parent / 'armed.log'\n"
        "p.write_text((p.read_text() if p.exists() else '')"
        " + ' '.join(sys.argv[1:]) + '\\n')\n")
    (d / "DONE").write_text("0\n")  # the last run's stale success
    (d / "CRASHED").write_text("old\n")
    (d / "farm-body.sh").write_text('echo 0 > "$B/DONE"; exit 3\n')
    env = {**os.environ, "FARM_KEEP_TREE": "1"}
    r = subprocess.run(["bash", str(d / "run-farm.sh")], env=env,
                       capture_output=True, text=True)
    assert r.returncode == 3, r.stdout + r.stderr
    assert (d / "DONE").read_text() == "3\n"  # the wrapper's code, not 0
    assert (d / "STARTED").exists() and (d / "FAILED").exists()
    assert not (d / "CRASHED").exists()
    # The operator's keep is bare even though controls were expected,
    # so the controls run below can't remove it.
    assert (d / "KEEP-TREE").exists()
    assert not (d / "CONTROLS-EXPECTED").exists()
    armed = (d / "armed.log").read_text().splitlines()
    assert armed == [f"--root {tmp_path} --detach farm-r-7"]

    (d / "FAILED-CONTROLS").write_text("old\n")
    r = subprocess.run(["bash", str(d / "run-controls.sh")],
                       capture_output=True, text=True)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "CONTROLS-DONE").read_text() == "0\n"
    assert not (d / "FAILED-CONTROLS").exists()
    assert (d / "KEEP-TREE").exists()
    assert len((d / "armed.log").read_text().splitlines()) == 2


def stub_systemd(tmp_path: Path, tag: str) -> tuple[Path, dict[str, str]]:
    """A recording user bus on PATH, so wrappers arm the real reaper.

    ``systemd-run`` refuses a unit that's already loaded, exactly as
    systemd does, and ``systemctl show`` answers from the same state.
    A ``bus-down`` file makes every launch fail, and an ``exiting``
    file makes the first collision clear the unit, as collecting a
    waiter that saw ``KEEP-TREE`` and gave up does.
    """
    state = tmp_path / f"systemd-{tag}"
    (state / "bin").mkdir(parents=True)
    run = state / "bin" / "systemd-run"
    run.write_text(
        f"#!{sys.executable}\n"
        "import json, pathlib, sys\n"
        "S = pathlib.Path(__file__).parent.parent\n"
        "args = sys.argv[1:]\n"
        "with (S / 'calls.log').open('a') as f:\n"
        "    f.write(json.dumps(args) + '\\n')\n"
        "if (S / 'bus-down').exists():\n"
        "    print('Failed to connect to bus: No such file or directory',\n"
        "          file=sys.stderr); raise SystemExit(1)\n"
        "unit = next(a.split('=', 1)[1] for a in args\n"
        "            if a.startswith('--unit='))\n"
        "f = S / f'{unit}.service'\n"
        "if f.exists():\n"
        "    if (S / 'exiting').exists():\n"
        "        (S / 'exiting').unlink(); f.unlink()\n"
        "    print(f'Failed to start transient service unit: Unit '\n"
        "          f'{unit}.service was already loaded.', file=sys.stderr)\n"
        "    raise SystemExit(1)\n"
        "f.write_text(' '.join(args))\n"
        "print(f'Running as unit: {unit}.service')\n")
    show = state / "bin" / "systemctl"
    show.write_text(
        f"#!{sys.executable}\n"
        "import pathlib, sys\n"
        "S = pathlib.Path(__file__).parent.parent\n"
        "unit = sys.argv[3] if len(sys.argv) > 3 else ''\n"
        "f = S / unit\n"
        "if f.exists():\n"
        "    print('LoadState=loaded\\nActiveState=active\\n'\n"
        "          'SubState=running')\n"
        "    print('ExecStart={ argv[]=' + f.read_text() + ' ; }')\n"
        "else:\n"
        "    print('LoadState=not-found\\nActiveState=inactive\\n'\n"
        "          'SubState=dead\\nExecStart=')\n")
    run.chmod(0o755)
    show.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if k != "FARM_KEEP_TREE"}
    env["PATH"] = f"{state / 'bin'}:{env['PATH']}"
    return state, env


def run_wrapper(d: Path, script: str,
                env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["bash", str(d / script)], env=env,
                          capture_output=True, text=True)


def test_controls_cannot_lose_done_or_the_reaper_silently(
        st: ModuleType, tmp_path: Path) -> None:
    # Controls before DONE aren't late controls: the folder is staged,
    # live, or crashed, and the trap would arm nothing while the
    # wrapper removed the keep that protected the tree.
    d = stamped(st, tmp_path, "farm-n-1", done=None, controls="expected")
    state, env = stub_systemd(tmp_path, "n")
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 2, r.stdout + r.stderr
    assert not (d / "logs" / "control.log").exists()  # the body never ran
    assert (d / "KEEP-TREE").exists()
    assert (d / "CONTROLS-EXPECTED").exists()
    assert "DONE" in (d / "summary.txt").read_text()
    assert not (state / "calls.log").exists()

    # The wrapper owns DONE through the body too. A body that deletes
    # or rewrites it can't turn the exit trap off, or claim a code
    # the run didn't finish with.
    d = stamped(st, tmp_path, "farm-d-2", done="3\n", controls="expected")
    state, env = stub_systemd(tmp_path, "d")
    (d / "controls-body.sh").write_text(
        'rm "$B/DONE"; echo control > "$B/logs/control.log"\n')
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "DONE").read_text() == "3\n"
    assert not (d / "KEEP-TREE").exists()
    assert (state / f"reap-{d.name}.service").exists()

    # A body that removes a shipped file gets the same named keep a
    # missing file gets at preflight, instead of a silent || true.
    d = stamped(st, tmp_path, "farm-m-3", controls="expected")
    state, env = stub_systemd(tmp_path, "m")
    (d / "controls-body.sh").write_text('rm "$B/farm_reaper.py"\n')
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "KEEP-TREE").exists() and (d / "UNIDENTIFIED").exists()
    assert "farm_reaper.py is missing" in (d / "summary.txt").read_text()
    assert not (state / f"reap-{d.name}.service").exists()


def test_controls_rearm_through_a_loaded_reap_unit(
        st: ModuleType, tmp_path: Path) -> None:
    # The first waiter is often still loaded when controls finish.
    # It may be on its way out, because the controls' KEEP-TREE ended
    # its wait, or it may still be polling, because short controls
    # came and went between polls. A collision alone can't tell those
    # apart, and the trap's || true used to hide either answer.
    for tag, seed in (("x", "exiting"), ("l", "live")):
        d = stamped(st, tmp_path, f"farm-{tag}-4", controls="expected")
        state, env = stub_systemd(tmp_path, tag)
        unit = state / f"reap-{d.name}.service"
        old = (f"python3 {d}/farm_reaper.py --apply "
               f"--root {tmp_path.resolve()} --grace-seconds 3600.0 "
               f"--wait-terminal 25200.0 --waiter-loop --only {d.name}")
        unit.write_text(old)
        if seed == "exiting":
            (state / "exiting").touch()
        r = run_wrapper(d, "run-controls.sh", env)
        assert r.returncode == 0, r.stdout + r.stderr
        assert not (d / "KEEP-TREE").exists()
        assert not (d / "REAPER-FAILED").exists()
        calls = (state / "calls.log").read_text().splitlines()
        if seed == "exiting":
            # A fresh waiter, not the collected one's leftover record.
            assert len(calls) >= 2
            assert "--wait-terminal" in unit.read_text()
            assert unit.read_text() != old
        else:
            # The live waiter still owns the folder, and said so.
            assert unit.read_text() == old
            assert "already" in r.stdout

    # An arming that can't happen at all leaves its reason in the
    # folder, where a sweep or a person finds it, not only in a
    # journal this host may not let anyone read.
    d = stamped(st, tmp_path, "farm-b-5", controls="expected")
    state, env = stub_systemd(tmp_path, "b")
    (state / "bus-down").touch()
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr  # the body's code
    failed = (d / "REAPER-FAILED").read_text()
    assert "no reaper is armed" in failed and "bus" in failed
    assert (d / "tree").is_dir() and not (d / "KEEP-TREE").exists()

    # FARM_KEEP_TREE on the controls is an operator's keep, as it is
    # on the runner. It used to remove the pair and then persuade
    # --detach to arm nobody, leaving neither marker nor reaper.
    d = stamped(st, tmp_path, "farm-k-6", controls="expected")
    state, env = stub_systemd(tmp_path, "k")
    r = run_wrapper(d, "run-controls.sh", {**env, "FARM_KEEP_TREE": "1"})
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "KEEP-TREE").exists()
    assert not (d / "CONTROLS-EXPECTED").exists()
    assert "FARM_KEEP_TREE" in (d / "summary.txt").read_text()
    assert not (state / f"reap-{d.name}.service").exists()


def test_git_detach_is_work_and_not_a_second_reaper(
        st: ModuleType, tmp_path: Path) -> None:
    # Farm bodies make base controls with git worktree add --detach,
    # so banning the flag itself refused the ordinary body. Only the
    # reaper's own detach is a second owner of the terminal path.
    body = tmp_path / "forms.sh"
    for text in ('git worktree add --detach "$B/base-tree" "$BASE"\n',
                 'git -C "$B/tree" checkout --detach "$BASE"\n',
                 'git -C "$B/tree" switch --detach HEAD~1\n',
                 'git -C "$B/tree" worktree add \\\n  --detach x HEAD\n',
                 '# the wrapper runs farm_reaper.py --detach itself\n',
                 'podman run --detach image\n'):
        body.write_text(text)
        assert st._body(body) == text
    for text in ('python3 "$B/farm_reaper.py" --detach x\n',
                 'python3 "$B/farm_reaper.py" --root "$R" \\\n'
                 '  --detach "$(basename "$B")"\n',
                 '"$B/farm_reaper.py" --detach=x\n',
                 'git worktree add --detach x HEAD; '
                 'python3 farm_reaper.py --detach y\n'):
        body.write_text(text)
        with pytest.raises(SystemExit, match="exit trap"):
            st._body(body)

    # And through the wrappers themselves, because a body that stamps
    # still has to run and leave a waiter behind.
    d = folder(tmp_path, "farm-g-7", done=False)
    head = subprocess.run(["git", "-C", str(d / "tree"), "rev-parse", "HEAD"],
                          capture_output=True, text=True,
                          check=True).stdout.strip()
    main = tmp_path / "git-body.sh"
    main.write_text('git -C "$B/tree" worktree add --detach '
                    '"$B/base-tree" HEAD\n')
    ctl = tmp_path / "git-controls.sh"
    ctl.write_text('git -C "$B/tree" checkout --detach HEAD\n'
                   'echo control > "$B/logs/control.log"\n')
    st.stamp(d, d, head, main, ctl, controls="expected")
    state, env = stub_systemd(tmp_path, "g")
    r = run_wrapper(d, "run-farm.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "base-tree" / "big.bin").is_file()
    (state / f"reap-{d.name}.service").unlink()  # its wait saw KEEP-TREE
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "logs" / "control.log").is_file()
    assert not (d / "KEEP-TREE").exists()
    assert (state / f"reap-{d.name}.service").exists()


def _launch_shell(d: Path) -> dict[int, tuple[str, str]]:
    # The shell that launches controls on the farm host, verbatim in
    # shape: it guards on DONE and KEEP-TREE, starts the unit, and then
    # sleeps three seconds before showing it. Fast controls finish and
    # arm their reaper inside that sleep, so this process is still
    # naming the folder -- with KEEP-TREE inside the first 120
    # characters of its command line -- when the waiter first polls.
    cmd = (f'bash -lc B=~/agent_scratch/{d.name}; '
           f'test "$(cat $B/DONE)" = 0 && '
           f'test -e $B/KEEP-TREE && test -e $B/CONTROLS-EXPECTED && '
           f'test -d $B/tree; systemd-run --user --collect '
           f'--unit={d.name}-controls /bin/bash $B/run-controls.sh; '
           f'sleep 3; systemctl --user show {d.name}-controls')
    assert "KEEP-TREE" in cmd[:120]
    return {4242: (cmd, str(d.parent))}


def test_a_launch_shell_naming_keep_tree_is_not_a_keep(
        st: ModuleType, fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # Two real farms left no reaper this way while a third, whose
    # controls ran for a minute, kept one. The waiter decided a keep
    # was standing by searching blocker text for "KEEP-TREE", and a
    # process blocker quotes the command line, so the launch shell's
    # own guard read as the marker it had checked for. A live process
    # is something to out-wait, whatever its command line says.
    d = folder(tmp_path, "farm-launch-1")
    polls = 0

    def procs() -> dict[int, tuple[str, str]]:
        nonlocal polls
        polls += 1
        return _launch_shell(d) if polls <= 2 else {}

    monkeypatch.setattr(fr, "farm_procs", procs)
    why = fr.blockers(d)
    assert len(why) == 1 and why[0].startswith("process 4242"), why
    polls = 0
    assert fr.wait_terminal(d, grace=0, bound=5, poll=0.01) == []
    assert polls > 2  # it out-waited the shell rather than returning

    # The same shell doesn't make a live folder look crashed either:
    # classify dropped every blocker whose text mentioned a marker,
    # which left nothing live standing.
    live = stamped(st, tmp_path, "farm-launch-2", done=None)
    (live / "STARTED").write_text("pid=1\n")
    monkeypatch.setattr(fr, "farm_procs", lambda: _launch_shell(live))
    assert st.classify(live)["state"] == "live"
    assert not (live / "CRASHED").exists()

    # And the markers themselves still end the wait at once.
    monkeypatch.setattr(fr, "farm_procs", dict)
    (d / "KEEP-TREE").touch()
    assert fr.wait_terminal(d, grace=0, bound=60) == \
        ["KEEP-TREE marker present"]


def test_the_waiter_rechecks_a_keep_that_went_away_mid_poll(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # blockers() samples the markers before it scans units and
    # processes, so controls can remove KEEP-TREE while a poll is
    # still scanning a hot host. Returning that stale sample would
    # leave the folder with neither marker nor waiter, and --detach
    # can't tell this waiter from a live one when it collides.
    d = folder(tmp_path, "farm-stale-3")
    (d / "KEEP-TREE").touch()

    def procs() -> dict[int, tuple[str, str]]:
        (d / "KEEP-TREE").unlink(missing_ok=True)
        return {}

    monkeypatch.setattr(fr, "farm_procs", procs)
    assert fr.wait_terminal(d, grace=0, bound=5, poll=0.01) == []


def test_a_waiter_out_waits_a_transient_mount_and_host_list(
        fr: ModuleType, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    # wait_terminal was built to poll through mounts without statting
    # them, but main() judged mounts and the root first and returned,
    # so the detached waiter never reached its own wait. A mount
    # that's still tearing down, or a losetup that fails once, ended
    # the reaper on its first look.
    d = folder(tmp_path, "farm-mount-4")
    calls = 0

    def mounts() -> list[tuple[str, str, str]]:
        nonlocal calls
        calls += 1
        return [("tmpfs", str(d / "tree"), "tmpfs")] if calls <= 3 else []

    monkeypatch.setattr(fr, "mounts", mounts)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "0", "--wait-terminal", "0.3"]) == 0
    assert not (d / "tree").exists(), capsys.readouterr().out

    d = folder(tmp_path, "farm-mount-5")
    calls = 0

    def loops() -> list[str]:
        nonlocal calls
        calls += 1
        if calls <= 3:
            raise fr._HostListUnavailable(
                "losetup -a failed rc=1; loop devices can't be judged")
        return []

    monkeypatch.setattr(fr, "mounts", list)
    monkeypatch.setattr(fr, "loop_sources", loops)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "0", "--wait-terminal", "0.3"]) == 0
    assert not (d / "tree").exists(), capsys.readouterr().out

    # A sweep still refuses an unjudgeable root at once, since it has
    # to list the root to learn any names at all.
    monkeypatch.setattr(fr, "loop_sources", loops)
    calls = 0
    assert fr.main(["--root", str(tmp_path), "--apply"]) == 2


def test_a_waiter_whose_bound_runs_out_leaves_the_reason(
        fr: ModuleType, tmp_path: Path) -> None:
    # Arming can't fail silently, and neither can the wait it armed:
    # a bound that expires on grace or a live blocker used to leave
    # the reason only in a journal nobody can read.
    d = folder(tmp_path, "farm-bound-6")
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "3600",
                    "--wait-terminal", "0.1"]) == 2
    failed = (d / "REAPER-FAILED").read_text()
    assert "grace not elapsed" in failed and (d / "tree").is_dir()


def _age_receipts(d: Path, seconds: float = 7200) -> None:
    old = time.time() - seconds
    for p in d.rglob("*"):
        if "tree" not in p.relative_to(d).parts and p.is_file() \
                and not p.is_symlink():
            os.utime(p, (old, old))


def _write_real_harvest(d: Path, before: str = "") -> None:
    """The shape every real custom harvest has, not the default's.

    It deletes ``harvest/`` whole, writes an invocation record that
    differs on every run, copies the receipts and logs in, and only
    then tars the directory. A harvest that writes the tarball
    directly, as the template's default does, can't show whether
    the reaper reads its own rebuilt directory as a rerun.
    """
    (d / "harvest.py").write_text(
        "import os, pathlib, shutil, subprocess, tarfile, time\n"
        "b = pathlib.Path(__file__).parent\n"
        + before +
        "h = b / 'harvest'\n"
        "if h.exists(): shutil.rmtree(h)\n"
        "h.mkdir()\n"
        "(h / 'harvest-invocation.txt').write_text(\n"
        "    f'at={time.time_ns()} pid={os.getpid()}\\n')\n"
        "for n in ('summary.txt', 'DONE', 'CONTROLS-DONE'):\n"
        "    if (b / n).exists(): shutil.copy2(b / n, h / n)\n"
        "if (b / 'logs').exists(): shutil.copytree(b / 'logs', h / 'logs')\n"
        "with tarfile.open(b / 'harvest.tar.gz', 'w:gz') as tar:\n"
        "    tar.add(h, arcname='harvest')\n"
        "print('harvest bytes', sum(p.stat().st_size\n"
        "      for p in h.rglob('*') if p.is_file()))\n")


def test_controls_finishing_during_the_harvest_earn_a_fresh_wait(
        st: ModuleType, fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # The fast-controls race an active unit can't answer. The waiter
    # is past its wait and inside a slow harvest when unplanned
    # controls run to completion and remove their own keep, so their
    # trap collides with the reaping unit and is told that waiter
    # still owns the folder. Grace was only judged in the wait, and
    # the receipts fingerprint came after the harvest, so the fresh
    # receipts became the baseline and the tree went seconds later.
    # The waiter has to notice what arrived, go back to waiting, and
    # harvest the controls on the attempt that finally deletes.
    d = stamped(st, tmp_path, "farm-race-1")
    state, env = stub_systemd(tmp_path, "race")
    unit = state / f"reap-{d.name}.service"
    waiter = (f"python3 {d}/farm_reaper.py --apply "
              f"--root {tmp_path.resolve()} --grace-seconds 2.0 "
              f"--wait-terminal 3.0 --waiter-loop --only {d.name}")
    unit.write_text(waiter)  # this very process, as systemd reports it
    # The real harvest shape, rebuilding harvest/ whole on every run,
    # so the reaper's own output can't be what keeps the loop going.
    _write_real_harvest(
        d,
        "with (b.parent / 'harvests.log').open('a') as f:\n"
        "    f.write('harvest\\n')\n"
        "if not (b / 'CONTROLS-DONE').exists():\n"
        "    subprocess.run(['bash', str(b / 'run-controls.sh')],"
        " check=True)\n")
    _age_receipts(d)
    monkeypatch.setenv("PATH", env["PATH"])
    monkeypatch.delenv("FARM_KEEP_TREE", raising=False)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "2",
                    "--wait-terminal", "3"]) == 0
    # Two harvests are the proof: the first attempt saw the receipts
    # arrive under it and deleted nothing, and only the second,
    # after a fresh grace, took the tree.
    assert (tmp_path / "harvests.log").read_text().splitlines() == \
        ["harvest", "harvest"]
    assert not (d / "tree").exists()
    assert (d / "CONTROLS-DONE").is_file()
    with tarfile.open(d / "harvest.tar.gz") as tar:
        log = tar.extractfile("harvest/logs/control.log")
        assert log is not None and b"control" in log.read()
    assert not (d / "KEEP-TREE").exists()
    assert not (d / "REAPER-FAILED").exists()
    assert unit.read_text() == waiter  # no second waiter was armed


def test_controls_in_the_gap_before_the_reap_still_earn_their_grace(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # Snapshotting at reap entry isn't enough on its own. Controls
    # that finish while reap()'s own blocker scan is running are
    # already in that snapshot, so only judging grace again inside
    # the reap catches them; the wait that passed them is over.
    d = folder(tmp_path, "farm-gap-2")
    _age_receipts(d)
    scans = 0

    def procs() -> dict[int, tuple[str, str]]:
        nonlocal scans
        scans += 1
        if scans == 2:  # the wait has passed; this scan is reap()'s
            (d / "CONTROLS-DONE").write_text("0\n")
            (d / "logs" / "control.log").write_text("control\n")
        return {}

    monkeypatch.setattr(fr, "farm_procs", procs)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "3600",
                    "--wait-terminal", "0.2"]) == 2
    assert (d / "tree").is_dir()
    assert "grace not elapsed" in (d / "REAPER-FAILED").read_text()


def test_a_folder_kept_past_the_wait_gets_a_waiter_or_a_marker(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # The controls' trap already returned success on the collision,
    # so the waiter itself owns every outcome past its wait. A change
    # during preservation used to stay whole with neither a reaper
    # nor a marker, and a plain refusal did the same.
    d = folder(tmp_path, "farm-hash-3")
    real = cast(Callable[[Path], tuple[int, list[str]]], fr.preserve_hashes)
    calls = 0

    def hashing_then_moving(folder_path: Path) -> tuple[int, list[str]]:
        nonlocal calls
        calls += 1
        out = real(folder_path)
        if calls == 1:
            (folder_path / "CONTROLS-DONE").write_text("0\n")
        return out

    monkeypatch.setattr(fr, "preserve_hashes", hashing_then_moving)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", d.name,
                    "--grace-seconds", "0",
                    "--wait-terminal", "1"]) == 0
    assert calls == 2 and not (d / "tree").exists()
    assert not (d / "REAPER-FAILED").exists()

    # What waiting can't fix leaves its reason in the folder instead.
    monkeypatch.setattr(fr, "preserve_hashes", real)
    e = folder(tmp_path, "farm-held-4")
    (e / "tree" / "only-here.txt").write_text("evidence\n")
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", e.name,
                    "--grace-seconds", "0",
                    "--wait-terminal", "1"]) == 2
    assert (e / "tree").is_dir()
    assert "untracked" in (e / "REAPER-FAILED").read_text()

    # And a harvest that moves the folder every time it runs can't
    # keep the unit waiting forever; the marker ends it by name.
    f = folder(tmp_path, "farm-loop-5")
    (f / "harvest.py").write_text(
        "import pathlib\n"
        "b = pathlib.Path(__file__).parent\n"
        "with (b.parent / 'loops.log').open('a') as out:\n"
        "    out.write('harvest\\n')\n"
        "(b / 'harvest.tar.gz').write_bytes(b'h')\n"
        "with (b / 'tree' / 'big.bin').open('ab') as out:\n"
        "    out.write(b'x')\n")
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", f.name,
                    "--grace-seconds", "0",
                    "--wait-terminal", "1"]) == 2
    assert len((tmp_path / "loops.log").read_text().splitlines()) == \
        fr.REWAIT_ATTEMPTS
    assert (f / "tree").is_dir()
    assert "changed" in (f / "REAPER-FAILED").read_text()


def test_a_keep_that_goes_as_the_bound_runs_out_still_leaves_a_reason(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # The recheck knows the marker is gone, so returning the stale
    # marker blocker would tell main() a record is standing when
    # none is, and the folder would get neither waiter nor file.
    d = folder(tmp_path, "farm-bound-7")
    (d / "KEEP-TREE").touch()

    def procs() -> dict[int, tuple[str, str]]:
        (d / "KEEP-TREE").unlink(missing_ok=True)
        return {}

    monkeypatch.setattr(fr, "farm_procs", procs)
    why = fr.wait_terminal(d, grace=0, bound=0)
    assert why and not fr.MARKER_BLOCKERS & set(why), why


def test_a_loaded_unit_proves_a_waiter_only_with_its_own_argv(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # An active unit whose command merely names the script and the
    # folder proves very little: a same-named folder under another
    # root passed, and so did a run with no wait in it at all. The
    # collision counts as a waiter only when the argv is the one
    # detach itself launches, for this root and this folder.
    root = tmp_path.resolve()
    name = "farm-unit-8"
    good = (f"/usr/bin/python3 {root}/{name}/farm_reaper.py --apply "
            f"--root {root} --grace-seconds 3600.0 "
            f"--wait-terminal 25200.0 --waiter-loop --only {name}")
    shown = {"argv": good, "active": "active", "sub": "running"}

    def show(*_a: str) -> subprocess.CompletedProcess[str]:
        return subprocess.CompletedProcess(
            _a, 0,
            "LoadState=loaded\n"
            f"ActiveState={shown['active']}\nSubState={shown['sub']}\n"
            f"ExecStart={{ path=/usr/bin/python3 ; argv[]={shown['argv']} ; "
            "ignore_errors=no ; }\n", "")

    monkeypatch.setattr(fr, "run", show)
    assert fr._unit_is_waiter(f"reap-{name}.service", name, root)
    for argv in (good.replace(" --apply", ""),
                 # A waiter from before the loop existed: its argv was
                 # otherwise identical, and it won't poll again.
                 good.replace(" --waiter-loop", ""),
                 good.replace(" --wait-terminal 25200.0", ""),
                 good.replace("--wait-terminal 25200.0",
                              "--wait-terminal 0"),
                 good.replace(f"--root {root}", f"--root {root}-other"),
                 good.replace(f"--only {name}", "--only farm-other-9"),
                 f"python3 {root}/{name}/farm_reaper.py --only {name}"):
        shown["argv"] = argv
        assert not fr._unit_is_waiter(f"reap-{name}.service", name, root), argv
    shown.update(argv=good, sub="exited")
    assert not fr._unit_is_waiter(f"reap-{name}.service", name, root)


def test_a_done_the_wrapper_cant_restore_gets_a_named_keep(
        st: ModuleType, tmp_path: Path) -> None:
    # The restore didn't verify itself. A body that deletes DONE and
    # the wrapper's backup under $A left cp failing, the wrapper
    # saying "DONE restored" anyway, the keep pair removed, and the
    # trap arming nobody because DONE was gone.
    d = stamped(st, tmp_path, "farm-done-9", controls="expected")
    state, env = stub_systemd(tmp_path, "done")
    (d / "controls-body.sh").write_text(
        'rm "$B/DONE"; rm -f "$A"/DONE.controls.*\n')
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert not (d / "DONE").exists()
    assert (d / "KEEP-TREE").exists() and (d / "UNIDENTIFIED").exists()
    assert "DONE" in (d / "UNIDENTIFIED").read_text()
    assert "DONE restored" not in r.stdout
    assert not (state / f"reap-{d.name}.service").exists()


def test_a_real_harvest_rebuilds_its_directory_without_reading_as_a_rerun(
        fr: ModuleType, tmp_path: Path,
        monkeypatch: pytest.MonkeyPatch) -> None:
    # Every real custom harvest deletes harvest/ whole, writes an
    # invocation record that differs each run, and tars it. Leaving
    # only harvest.tar.gz out of the pre-harvest snapshot therefore
    # made every folder with such a harvest unreapable: a manual
    # sweep kept it, and a waiter rewrote the harvest under all
    # eight attempts before leaving REAPER-FAILED. The default
    # harvest writes the tarball directly, which is why it passed.
    d = folder(tmp_path, "farm-harvest-1")
    _write_real_harvest(d)
    row = fr.reap(d, apply=True)
    assert "reaped_bytes" in row, row
    assert not (d / "tree").exists()
    assert (d / "harvest" / "harvest-invocation.txt").is_file()
    assert "harvest/harvest-invocation.txt" in \
        (d / "PRESERVED.sha256").read_text()
    with tarfile.open(d / "harvest.tar.gz") as tar:
        assert "harvest/logs/farm.log" in tar.getnames()

    # A waiter whose harvest/ already exists and is aged whole gets
    # the same answer on its first attempt, not a fresh hour per
    # rebuilt directory.
    e = folder(tmp_path, "farm-harvest-2")
    _write_real_harvest(e)
    subprocess.run([sys.executable, str(e / "harvest.py")], check=True,
                   capture_output=True)
    _age_receipts(e)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", e.name,
                    "--grace-seconds", "1",
                    "--wait-terminal", "2"]) == 0
    assert not (e / "tree").exists()
    assert not (e / "REAPER-FAILED").exists()

    # The directory returns for the preservation check, though. It
    # is harvest output only while the harvest is running; a copy
    # that moves while the folder is being hashed means somebody
    # else has the folder, so the waiter judges it again.
    f = folder(tmp_path, "farm-harvest-3")
    _write_real_harvest(f)
    real = cast(Callable[[Path], tuple[int, list[str]]], fr.preserve_hashes)
    calls = 0

    def hashing_then_moving(folder_path: Path) -> tuple[int, list[str]]:
        nonlocal calls
        calls += 1
        out = real(folder_path)
        if calls == 1:
            (folder_path / "harvest" / "harvest-invocation.txt") \
                .write_text("someone else\n")
        return out

    monkeypatch.setattr(fr, "preserve_hashes", hashing_then_moving)
    assert fr.main(["--root", str(tmp_path), "--apply", "--only", f.name,
                    "--grace-seconds", "0",
                    "--wait-terminal", "1"]) == 0
    assert calls == 2 and not (f / "tree").exists()


def test_the_controls_wrapper_believes_no_backup_it_didnt_verify(
        st: ModuleType, tmp_path: Path) -> None:
    # Comparing DONE against the backup file trusted both files. A
    # body that replaced DONE with a link to the backup read as
    # unchanged, and removing the backup then left a dangling link,
    # no keep and no reaper; a body that rewrote only the backup got
    # its code restated as the run's. The wrapper remembers what
    # DONE held instead, so it can tell all of these apart.
    cases = (
        ("farm-link-1", 'rm "$B/DONE"; ln -s "$A"/DONE.controls.* "$B/DONE"\n'),
        ("farm-bakgone-2", 'rm -f "$A"/DONE.controls.*\n'),
        ("farm-bakrewrite-3",
         'for f in "$A"/DONE.controls.*; do echo 9 > "$f"; done\n'),
    )
    for name, body in cases:
        d = stamped(st, tmp_path, name, done="3\n", controls="expected")
        state, env = stub_systemd(tmp_path, name)
        (d / "controls-body.sh").write_text(body)
        r = run_wrapper(d, "run-controls.sh", env)
        assert r.returncode == 0, r.stdout + r.stderr
        assert not (d / "DONE").is_symlink(), name
        assert (d / "DONE").read_text() == "3\n", name
        assert not (d / "KEEP-TREE").exists(), name
        assert not (d / "UNIDENTIFIED").exists(), name
        assert (state / f"reap-{d.name}.service").exists(), name

    # DONE gone and a backup that no longer holds what DONE held is
    # the unrecoverable case, and it still gets the named keep
    # rather than the body's invented code.
    d = stamped(st, tmp_path, "farm-both-4", done="3\n",
                controls="expected")
    state, env = stub_systemd(tmp_path, "both")
    (d / "controls-body.sh").write_text(
        'rm "$B/DONE"; for f in "$A"/DONE.controls.*; do echo 9 > "$f"; done\n')
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert not (d / "DONE").exists()
    assert (d / "KEEP-TREE").exists() and (d / "UNIDENTIFIED").exists()
    assert not (state / f"reap-{d.name}.service").exists()


def test_late_controls_refresh_the_shipped_code_they_rely_on(
        st: ModuleType, tmp_path: Path) -> None:
    # Controls stamped by a newer template into an older folder
    # promised the new terminal path while the folder still held the
    # old reaper, which doesn't wait again and doesn't leave a
    # marker. One folder gets one version of the shipped code; the
    # custom harvest stays, since that one is the lane's.
    d = stamped(st, tmp_path, "farm-late-5", controls="expected")
    (d / "farm_reaper.py").write_text("# an older reaper, no waiter loop\n")
    (d / "stage_template.py").write_text("# an older template\n")
    (d / "harvest.py").write_text("# the lane's own harvest\n")
    body = tmp_path / "late-controls.sh"
    body.write_text('echo control > "$B/logs/control.log"\n')
    st.stamp_controls(d, body)
    for shipped in ("farm_reaper.py", "stage_template.py"):
        assert (d / shipped).read_bytes() == \
            (RECIPE / shipped).read_bytes(), shipped
        assert os.access(d / shipped, os.X_OK), shipped
    assert (d / "harvest.py").read_text() == "# the lane's own harvest\n"
    state, env = stub_systemd(tmp_path, "late")
    r = run_wrapper(d, "run-controls.sh", env)
    assert r.returncode == 0, r.stdout + r.stderr
    assert (d / "logs" / "control.log").is_file()
    assert not (d / "KEEP-TREE").exists()
    assert "--waiter-loop" in (state / f"reap-{d.name}.service").read_text()
