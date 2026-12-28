"""Strict disk checker false-health regressions.

The fixtures name the machine in the configuration and build their own
mount tables and loop backing files, so nothing here depends on the
host the gate happens to run on. Host probes that would otherwise run
systemctl are replaced at the module seam; the command-line cases run
the real script, because exit codes and stdout purity are the product.
"""

from __future__ import annotations

import importlib.util
import json
import os
import signal
import subprocess
import sys
import time
from pathlib import Path
from types import ModuleType

import pytest

ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "skills/strict-disk-usage/scripts/check.py"
CACHE = {"/mnt/cache": {"source": "/dev/loop1", "fstype": "xfs", "options": "rw"}}


def _checker() -> ModuleType:
    spec = importlib.util.spec_from_file_location("strict_disk_check", CHECKER)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _team(tmp_path: Path, check: ModuleType, monkeypatch: pytest.MonkeyPatch,
          config: str, *, local: str | None = None,
          profiles: str | None = ('{"profiles":{"w":{"harness":"muse",'
                                  '"mode":"interactive","write_sandbox":true}}}'),
          backing: str | None = None, device: str = "loop2") -> Path:
    monkeypatch.delenv("WRKSLOTS_MACHINE", raising=False)
    root = tmp_path / "team"
    root.mkdir(exist_ok=True)
    (root / ".wrkslots.yml").write_text(config, encoding="utf-8")
    if local is not None:
        (root / ".wrkslots.local.yml").write_text(local, encoding="utf-8")
    if profiles is not None:
        (root / ".agentctl").mkdir(exist_ok=True)
        (root / ".agentctl/profiles.json").write_text(profiles, encoding="utf-8")
    sys_block = tmp_path / "sys-block"
    if backing is not None:
        loop = sys_block / device / "loop"
        loop.mkdir(parents=True, exist_ok=True)
        (loop / "backing_file").write_text(backing + "\n", encoding="utf-8")
    monkeypatch.setattr(check, "SYS_BLOCK", sys_block)
    return root


def _mount(source: str = "/dev/loop2", fstype: str = "btrfs") -> dict[str, str]:
    return {"source": source, "fstype": fstype, "options": "rw"}


def test_comments_missing_profiles_and_sibling_prefixes(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 "worktrees_dir: worktrees/slots\n# build_cache_root: /mnt/cache\n",
                 profiles=None)
    sibling = str(tmp_path / "team-old/worktrees/.slots-image")
    report = check.team("team", str(root), {sibling: _mount("/dev/loop7")})
    assert any("build_cache_root unset" in gap for gap in report["gaps"])
    assert any("profiles.json" in gap for gap in report["gaps"])
    assert report["checks"]["image_mounted_at"] == []
    assert check.home_device()


def test_strings_cant_configure(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 'worktrees_dir: worktrees/slots\n'
                 'note: "worktrees_image path: /x build_cache_root: /y"\n',
                 profiles='{"profiles":{"a":"nope","b":{"write_sandbox":"false"}}}')
    report = check.team("team", str(root), {})
    assert report["status"] == "partial"
    assert any("isn't a mapping" in g for g in report["gaps"])
    assert any("no worktrees_image" in g for g in report["gaps"])
    assert report["checks"]["lane_profiles"]["boxed"] == 0


def test_the_direct_layout_is_compliant_and_a_mount_over_a_slot_isnt(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = tmp_path / "team"
    config = ("machine: host-a\nworktrees_dir: worktrees/slots\n"
              "worktrees_image: {path: worktrees.img, size_bytes: 2000000000, mount_at: worktrees_dir}\n"
              "build_cache_root: /mnt/cache\n")
    _team(tmp_path, check, monkeypatch, config,
          backing=str(root.resolve() / "worktrees.img"))
    (root / "worktrees/slots/lane").mkdir(parents=True)
    mnt = dict(CACHE)
    mnt[str(root.resolve() / "worktrees/slots")] = _mount()
    report = check.team("team", str(root), mnt)
    assert report["status"] == "compliant", report
    assert report["checks"]["image_mounted_at"] == [str(root.resolve() / "worktrees/slots")]
    assert report["checks"]["slots_not_image_mounts"] == []
    # Something mounted over one slot isn't the image's own subvolume.
    mnt[str(root.resolve() / "worktrees/slots/lane")] = _mount("tmpfs", "tmpfs")
    report = check.team("team", str(root), mnt)
    assert any("carry a mount over the direct image" in g for g in report["gaps"])


def test_binds_follow_the_configured_directory_layout_and_backing(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = tmp_path / "team"
    # A flat layout whose slots directory isn't named slots keeps its
    # control files beside it, so the image mounts at the project root.
    config = ("machine: host-a\nlayout: flat\nworktrees_dir: wt\n"
              "worktrees_image:\n  path: images/wt.img\n  size_bytes: 2000000000\n  machines:\n    - host-a\n"
              "build_cache_root: cache\n")
    _team(tmp_path, check, monkeypatch, config,
          backing=str(root.resolve() / "images/wt.img"))
    (root / "wt/lane").mkdir(parents=True)
    real = root.resolve()
    mnt = {str(real / ".slots-image"): _mount(), str(real / "wt/lane"): _mount(),
           str(real / "cache"): _mount("/dev/loop1", "xfs")}
    report = check.team("team", str(root), mnt)
    assert report["status"] == "compliant", report
    assert report["checks"]["build_cache_root"] == str(real / "cache")
    for source, fstype, words in (
            ("tmpfs", "tmpfs", "aren't image mounts"),
            ("/dev/loop9", "btrfs", "aren't image mounts")):
        mnt[str(real / "wt/lane")] = _mount(source, fstype)
        report = check.team("team", str(root), mnt)
        assert any(words in g for g in report["gaps"]), (source, report)
    # The right mount point holding another team's image isn't proof.
    mnt[str(real / "wt/lane")] = _mount()
    (tmp_path / "sys-block/loop2/loop/backing_file").write_text("/elsewhere.img\n")
    report = check.team("team", str(root), mnt)
    assert any("backed by /elsewhere.img" in g for g in report["gaps"])
    (tmp_path / "sys-block/loop2/loop/backing_file").unlink()
    report = check.team("team", str(root), mnt)
    assert any("couldn't be proved" in g for g in report["gaps"])


def test_the_local_override_moves_the_machine_scope_and_nothing_else(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    base = ("min_wrkslots_version: 0.13.0\nmachine: host-a\n"
            "worktrees_dir: worktrees/slots\n"
            "worktrees_image: {path: w.img, size_bytes: 2000000000}\nbuild_cache_root: /mnt/cache\n")
    root = _team(tmp_path, check, monkeypatch, base,
                 local="worktrees_image: {machines: [host-b]}\n")
    report = check.team("team", str(root), dict(CACHE))
    assert any("scoped away from host-a" in g for g in report["gaps"]), report
    assert report["checks"]["worktrees_image"] is None
    # A host whose name is a prefix of a listed one isn't listed.
    (root / ".wrkslots.local.yml").write_text(
        "worktrees_image: {machines: [host-a9]}\n", encoding="utf-8")
    report = check.team("team", str(root), dict(CACHE))
    assert any("scoped away" in g for g in report["gaps"])
    # The override can also name this machine, and then the image applies.
    (root / ".wrkslots.local.yml").write_text(
        "machine: host-b\nworktrees_image:\n  machines: [host-b]\n", encoding="utf-8")
    report = check.team("team", str(root), dict(CACHE))
    assert report["checks"]["machine"] == "host-b"
    assert any("not mounted" in g for g in report["gaps"])
    for local, words in (
            ("build_cache_root: /home/cache\n", "may not set build_cache_root"),
            ("worktrees_image: {path: other.img}\n", "may not set worktrees_image.path"),
            ("sandbox: {limits: {memory: 1}}\n", "sandbox.limits.memory")):
        (root / ".wrkslots.local.yml").write_text(local, encoding="utf-8")
        report = check.team("team", str(root), dict(CACHE))
        assert any(words in g for g in report["gaps"]), (local, report)


def test_an_override_without_its_floor_or_behind_a_symlink_is_a_gap(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 "worktrees_dir: worktrees/slots\n",
                 local="machine: host-b\n")
    report = check.team("team", str(root), {})
    assert any("min_wrkslots_version" in g for g in report["gaps"])
    (root / ".wrkslots.yml").write_text(
        "min_wrkslots_version: '0.14.0'\nworktrees_dir: worktrees/slots\n",
        encoding="utf-8")
    elsewhere = tmp_path / "elsewhere.yml"
    elsewhere.write_text("machine: host-b\n", encoding="utf-8")
    (root / ".wrkslots.local.yml").unlink()
    (root / ".wrkslots.local.yml").symlink_to(elsewhere)
    report = check.team("team", str(root), {})
    assert any("couldn't be judged" in g for g in report["gaps"]), report


@pytest.mark.parametrize("config,words", [
    ("worktrees_dir: a\nworktrees_dir: b\n", "duplicate key"),
    ("machine: 449\nworktrees_dir: a\n", "machine must be a non-empty string"),
    ("layout: wide\nworktrees_dir: a\n", "layout must be"),
    ("worktrees_dir: ../outside\n", "relative path inside"),
    ("worktrees_dir: /absolute\n", "relative path inside"),
    ("worktrees_dir: a\nworktrees_image: {path: w.img, size_bytes: 2000000000, machines: []}\n", "machines must be"),
    ("worktrees_dir: a\nworktrees_image: {path: w.img, size_bytes: 2000000000, machines: [h, h]}\n", "machines must be"),
    ("worktrees_dir: a\nworktrees_image: {path: w.img, size_bytes: 2000000000, mount_at: fuse}\n", "mount_at must be"),
    ("worktrees_dir: a\nworktrees_image: {path: /w.img, size_bytes: 2000000000}\n", "project-relative"),
    ("\tworktrees_dir: a\n", "tab indentation"),
])
def test_a_configuration_wrkslots_refuses_is_a_gap_not_a_guess(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, config: str, words: str) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch, config)
    report = check.team("team", str(root), {})
    assert report["status"] == "partial"
    assert any(words in g for g in report["gaps"]), report


def test_json_configuration_forms_and_a_fifo(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch, json.dumps({
        "machine": "host-a", "worktrees_dir": "worktrees/slots",
        "worktrees_image": {"path": "w.img", "size_bytes": 2000000000, "machines": ["host-b"]}}))
    report = check.team("team", str(root), {})
    assert any("scoped away from host-a" in g for g in report["gaps"])
    (root / ".wrkslots.yml").write_text(
        '{"worktrees_dir": "a", "worktrees_dir": "b"}', encoding="utf-8")
    assert any("duplicate key" in g for g in check.team("team", str(root), {})["gaps"])
    (root / ".wrkslots.yml").unlink()
    os.mkfifo(root / ".wrkslots.yml")
    report = check.team("team", str(root), {})
    assert any("isn't a regular file" in g for g in report["gaps"]), report


def test_cache_none_coordinator_only_profiles_and_a_symlinked_root(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 "machine: host-a\nworktrees_dir: worktrees/slots\n"
                 "build_cache_root: none\n",
                 profiles='{"profiles":{"c":{"role":"coordinator"}}}')
    report = check.team("team", str(root), {})
    assert any("'none'" in g for g in report["gaps"])
    assert any("no lane profiles" in g for g in report["gaps"])
    # The mount table carries real paths, so a symlinked spelling of the
    # root has to find the same cache the real one does.
    (root / ".wrkslots.yml").write_text(
        "machine: host-a\nworktrees_dir: worktrees/slots\nbuild_cache_root: cache\n",
        encoding="utf-8")
    link = tmp_path / "link"
    link.symlink_to(root, target_is_directory=True)
    mnt = {str(root.resolve() / "cache"): _mount("/dev/loop1", "xfs")}
    report = check.team("team", str(link), mnt)
    assert not any("build cache" in g for g in report["gaps"]), report

def _run_checker(*argv: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([sys.executable, str(CHECKER), *argv],
                          capture_output=True, text=True, timeout=60)


@pytest.mark.parametrize("argv", [
    [],
    ["--team"],
    ["--team", "noequals"],
    ["--team", "=/root"],
    ["--team", "a="],
    ["--te", "a=/root"],
    ["--team", "a=/one", "--team", "a=/two"],
    ["--team", "a=/one", "--team", "b=/one"],
    ["--team", "a=/one", "--io", "-1"],
    ["--team", "a=/one", "--io", "1_0"],
    ["--team", "a=/one", "--io", "+30"],
    ["--team", "a=/one", "--io", "3601"],
    # Five thousand digits trip Python's integer-string limit, zeros
    # included, and the line still owes one error document at exit 2.
    ["--team", "a=/one", "--io", "9" * 5000],
    ["--team", "a=/one", "--io", "0" * 5000],
    # The report's own word for an agent outside every team can't
    # name one, or the host gaps would filter that team out.
    ["--team", "unattributed=/one"],
    ["--team", "unattributed=/one", "--team", "b=/two"],
    ["--team", "a=/one", "--io", "30", "--io", "0"],
    ["--team", "a=/one", "--json", "--json"],
    ["--team", "a=/one", "--json=1"],
    ["--team", "a=/one", "--top-coordinator", "just-a-name"],
    ["--team", "--json"],
    ["--team", "a=/one", "positional"],
    ["--team", "a=/one", "--"],
    ["--help", "--bogus"],
    ["-h", "--help"],
])
def test_a_bad_line_is_one_error_document_before_any_probe(argv: list[str]) -> None:
    run = _run_checker(*argv)
    assert run.returncode == 2, (argv, run.stdout, run.stderr)
    document = json.loads(run.stdout)
    assert document["schema"] == "strict-disk-error/v1"
    assert document["exit_code"] == 2
    assert document["errors"] and document["errors"][0] in run.stderr


def test_help_names_the_line_and_an_unwritable_answer_is_exit_two(tmp_path: Path) -> None:
    run = _run_checker("--help")
    assert run.returncode == 0 and not run.stderr
    for words in ("--team NAME=PROJECT_ROOT", "--io SECONDS", "0 to 3600",
                  "--top-coordinator NAME=CWD", "exit codes:", "130", "143",
                  "examples:", ".wrkslots.local.yml", "unattributed is\n      reserved",
                  "at most 64 digits"):
        assert words in run.stdout, words
    with open("/dev/full", "wb") as full:
        run = subprocess.run([sys.executable, str(CHECKER), "--help"],
                             stdout=full, stderr=subprocess.PIPE, text=True, timeout=60)
    assert run.returncode == 2
    assert "cannot write the help" in run.stderr
    with open("/dev/full", "wb") as full:
        run = subprocess.run([sys.executable, str(CHECKER), "--bogus"],
                             stdout=full, stderr=subprocess.PIPE, text=True, timeout=60)
    assert run.returncode == 2
    assert "unknown argument" in run.stderr


def _quiet_host(check: ModuleType, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(check, "mounts", lambda: dict(CACHE))
    monkeypatch.setattr(check, "stores", lambda _mnt: {
        "podman": {"graphroot": "/mnt/cache", "error": None,
                   "on_mounted_image": True, "default_store_still_present": False},
        "farmd": {"state": None, "images_in_home": [], "error": None,
                  "worker": {"persistent": True}, "tunnel": {"persistent": True}}})
    monkeypatch.setattr(check, "services", lambda: {})
    monkeypatch.setattr(check, "agents", lambda *_args: [])
    monkeypatch.setattr(check, "_run", lambda *_a, **_k: subprocess.CompletedProcess(
        [], 1, stdout="", stderr=""))


def test_a_report_exits_zero_with_gaps_and_json_is_the_same_document(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    check = _checker()
    _quiet_host(check, monkeypatch)
    root = _team(tmp_path, check, monkeypatch,
                 "machine: host-a\nworktrees_dir: worktrees/slots\n")
    assert check.main(["--team", f"team={root}"]) == 0
    first = capfd.readouterr()
    assert not first.err
    report = json.loads(first.out)
    assert report["teams"][0]["status"] == "partial"
    assert report["teams"][0]["gaps"] and report["gaps"] == []
    assert check.main(["--json", "--team", f"team={root}"]) == 0
    assert capfd.readouterr().out == first.out


def test_missing_and_hanging_probes_become_gaps(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    check = _checker()
    real_stores = check.stores
    _quiet_host(check, monkeypatch)
    monkeypatch.setattr(check, "services", lambda: {
        "systemctl": {"error": "systemctl couldn't run: No such file", "persistent": False}})
    monkeypatch.setattr(check, "_run", lambda *_a, **_k: "pgrep didn't answer within 15 seconds")
    config = tmp_path / ".config/containers"
    config.mkdir(parents=True)
    os.mkfifo(config / "storage.conf")
    monkeypatch.setattr(check, "HOME", tmp_path)
    monkeypatch.setattr(check, "unit", lambda _name: {"error": "systemctl exited 1"})
    # The real stores() meets the FIFO; only the unit seam is faked.
    monkeypatch.setattr(check, "stores", real_stores)
    root = _team(tmp_path, check, monkeypatch,
                 "machine: host-a\nworktrees_dir: worktrees/slots\n"
                 "build_cache_root: /mnt/cache\n")
    assert check.main(["--team", f"team={root}"]) == 0
    report = json.loads(capfd.readouterr().out)
    assert any("podman storage couldn't be judged" in g for g in report["gaps"])
    assert any("systemctl couldn't check" in g for g in report["gaps"])
    assert any("Eden couldn't be checked" in g for g in report["gaps"])


def test_an_incomplete_io_sample_says_so(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    monkeypatch.setattr(check, "CGROUP", tmp_path / "missing")
    sample = check.io_sample(0)
    assert sample["incomplete"] and sample["cgroups"] == {}
    cgroup = tmp_path / "cgroup"
    (cgroup / "lane").mkdir(parents=True)
    (cgroup / "lane/io.stat").write_text("7:1 wbytes=lots\n", encoding="utf-8")
    monkeypatch.setattr(check, "CGROUP", cgroup)
    sample = check.io_sample(0)
    assert any("can't read" in p for p in sample["incomplete"])


_WRAPPER = """
import importlib.util, pathlib, sys
spec = importlib.util.spec_from_file_location("c", sys.argv[1])
check = importlib.util.module_from_spec(spec); spec.loader.exec_module(check)
marker = pathlib.Path(sys.argv[2])
real_emit = check._emit
def emit(text, what):
    marker.write_text(what)
    return real_emit(text, what)
check._emit = emit
raise SystemExit(check.main(sys.argv[3:]))
"""


@pytest.mark.parametrize("signum,expected", [(signal.SIGINT, 130), (signal.SIGTERM, 143)])
@pytest.mark.parametrize("argv", [["--help"], ["--bogus"]])
def test_a_signal_blocked_on_a_final_document_keeps_its_exit(
        tmp_path: Path, signum: int, expected: int, argv: list[str]) -> None:
    """Help and the refusal document earn the ending the report does.

    The pipe starts exactly full and nobody drains it, and the marker
    is written from inside main just before the write, so the signal
    can't land during imports however hot the machine is.
    """
    wrapper = tmp_path / "wrapper.py"
    wrapper.write_text(_WRAPPER, encoding="utf-8")
    marker = tmp_path / "emitting"
    read_end, write_end = os.pipe()
    os.set_blocking(write_end, False)
    try:
        while True:
            os.write(write_end, b"x" * 4096)
    except BlockingIOError:
        pass
    os.set_blocking(write_end, True)
    errors = (tmp_path / "stderr.txt").open("wb")
    process = subprocess.Popen(
        [sys.executable, str(wrapper), str(CHECKER), str(marker), *argv],
        stdout=write_end, stderr=errors)
    os.close(write_end)
    try:
        deadline = time.monotonic() + 60
        while not marker.exists():
            assert time.monotonic() < deadline, "the checker never reached its document"
            assert process.poll() is None
            time.sleep(0.01)
        process.send_signal(signum)
        assert process.wait(timeout=60) == expected
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        errors.close()
        os.close(read_end)
    assert "Traceback" not in (tmp_path / "stderr.txt").read_text(encoding="utf-8")


def test_agents_are_attributed_by_the_configured_slots_not_a_substring(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    proc = tmp_path / "proc"
    outer = tmp_path / "outer"
    inner = outer / "inner"
    for pid, cwd in ((11, inner / "wt/lane"), (12, outer / "worktrees/slots/fake"),
                     (13, tmp_path / "elsewhere/worktrees/slots/fake")):
        cwd.mkdir(parents=True, exist_ok=True)
        process = proc / str(pid)
        (process / "fd").mkdir(parents=True)
        (process / "cmdline").write_bytes(b"/opt/muse.real\0--serve\0")
        (process / "cwd").symlink_to(cwd, target_is_directory=True)
    monkeypatch.setattr(check, "PROC", proc)
    rows = {row["pid"]: row for row in check.agents(
        {}, {"outer": str(outer / "slots"), "inner": str(inner / "wt")},
        {"outer": str(outer), "inner": str(inner)})}
    # The longest root keeps the nested team's lane, and a path that only
    # contains the old hardcoded spelling isn't a slot anywhere.
    assert rows[11]["team"] == "inner" and rows[11]["cwd_in_slot"] is True
    assert rows[12]["team"] == "outer" and rows[12]["cwd_in_slot"] is False
    assert rows[13]["team"] == "unattributed" and rows[13]["cwd_in_slot"] is False


def test_storage_conf_fuse_images_and_the_machine_environment(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    conf = tmp_path / "storage.conf"
    conf.write_text('[storage.options]\ngraphroot = "/wrong"\n[storage]\n'
                    'graphroot = "/mnt/podman"  # the image\n', encoding="utf-8")
    assert check._storage_graphroot(conf) == ("/mnt/podman", None)
    conf.write_text('[storage]\ngraphroot = "/a"\ngraphroot = "/b"\n', encoding="utf-8")
    assert check._storage_graphroot(conf)[1] is not None
    assert check.on_image("/mnt/x/file", {
        "/mnt/x": {"source": "fuse2fs", "fstype": "fuse.fuse2fs", "options": "rw"}})
    assert not check.on_image("/mnt/x/file", {
        "/mnt/x": {"source": "edenfs", "fstype": "fuse.edenfs", "options": "rw"}})
    root = _team(tmp_path, check, monkeypatch,
                 "machine: auto\nworktrees_dir: wt\n")
    monkeypatch.setenv("WRKSLOTS_MACHINE", "env-host")
    assert check.team("team", str(root), {})["checks"]["machine"] == "env-host"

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


def _mounted(tmp_path: Path, check: ModuleType, monkeypatch: pytest.MonkeyPatch,
             config: str, mount_point: str, *, backing: str = "w.img",
             local: str | None = None) -> tuple[Path, dict[str, dict[str, str]]]:
    root = tmp_path / "team"
    _team(tmp_path, check, monkeypatch, config,
          backing=str(root.resolve() / backing), local=local)
    mnt = dict(CACHE)
    mnt[str(root.resolve() / mount_point)] = _mount()
    return root, mnt


_DIRECT = ("machine: host-a\nworktrees_dir: worktrees/slots\n"
           "worktrees_image: {{path: {path}, size_bytes: {size}, mount_at: worktrees_dir{extra}}}\n"
           "build_cache_root: /mnt/cache\n")
_BIND = ("machine: host-a\nworktrees_dir: worktrees/slots\n"
         "worktrees_image: {{path: {path}, size_bytes: {size}{extra}}}\n"
         "build_cache_root: /mnt/cache\n")


def _image_config(template: str, *, path: str = "w.img",
                  size: str = "2000000000", extra: str = "") -> str:
    return template.format(path=path, size=size, extra=extra)


@pytest.mark.parametrize("size", ["02000000000", "+02000000000",
                                  "0x77359400", "0o16715312000"])
def test_a_documented_number_spelling_is_the_number_it_names(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, size: str) -> None:
    """0755 is documented wrkslots YAML for 755, not a crash.

    The parser passed its integer regex to Python's base-0 reader,
    which refuses a leading zero, so one team's size took down every
    team's report. Decimal, hex and octal now read the way wrkslots'
    own reader takes them.
    """
    check = _checker()
    root, mnt = _mounted(tmp_path, check, monkeypatch,
                         _image_config(_DIRECT, size=size), "worktrees/slots")
    (root / "worktrees/slots/lane").mkdir(parents=True)
    report = check.team("team", str(root), mnt)
    assert report["status"] == "compliant", report


@pytest.mark.parametrize("config,words", [
    ("machine: 0755\nworktrees_dir: a\n", "machine must be a non-empty string"),
    ("machine: .inf\nworktrees_dir: a\n", "machine must be a non-empty string"),
    ("machine: 'host a!'\nworktrees_dir: a\n", "isn't a name wrkslots accepts"),
    (_image_config(_BIND, size="9" * 5000), "more than 64 digits"),
    (_image_config(_BIND, size="0" * 5000), "more than 64 digits"),
    (_image_config(_BIND, size="0x" + "f" * 5000), "more than 64 digits"),
    ("worktrees_dir: a\nbuild_cache_root: " + "[" * 600 + "]" * 600 + "\n",
     "nested too deeply"),
    (_image_config(_BIND, extra=", machines: " + "[" * 600 + "]" * 600),
     "nested too deeply"),
], ids=["leading-zero-machine", "inf-machine", "bad-machine", "huge-size",
        "huge-zeros", "huge-hex", "deep-cache", "deep-machines"])
def test_a_number_or_nesting_the_checker_cant_read_is_a_gap_not_a_crash(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, config: str, words: str) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch, config)
    report = check.team("team", str(root), {})
    assert report["status"] == "partial"
    assert any(words in g for g in report["gaps"]), report


@pytest.mark.parametrize("config", [
    _image_config(_BIND, extra=", machines: [host-a,,]"),
    _image_config(_BIND, extra=", machines: [host-a,]"),
    _image_config(_BIND, extra=", machines: [,host-a]"),
    _image_config(_BIND, extra=", machines:"),
    _image_config(_BIND, extra=","),
    "machine: host-a\nworktrees_dir: a\nsandbox: {limits: {slot_cpu_quotas: [a,,]}}\n",
], ids=["double-comma", "trailing-comma", "leading-comma", "empty-value",
        "mapping-trailing-comma", "nested"])
def test_an_empty_flow_entry_doesnt_vanish(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, config: str) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch, config)
    report = check.team("team", str(root), {})
    assert report["status"] == "partial"
    assert any("an empty entry in a flow value" in g for g in report["gaps"]), report


def test_a_bom_and_an_environment_machine_name(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 "\ufeffmachine: host-a\nworktrees_dir: a\n")
    (root / "a").mkdir()
    assert check.team("team", str(root), {})["checks"]["machine"] == "host-a"
    monkeypatch.setenv("WRKSLOTS_MACHINE", "host a!")
    report = check.team("team", str(root), {})
    assert any("isn't a name wrkslots accepts" in g for g in report["gaps"]), report


def test_a_symlinked_slot_escapes_neither_layout(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """A link's writes don't live in the image the mount table proves.

    The direct layout only asked that a slot carry no mount, so a
    symlink to a plain directory on home reported compliant. That
    is worse than the plain-directory case beside it, since a plain
    directory at least spends the image's bytes.
    """
    check = _checker()
    root, mnt = _mounted(tmp_path, check, monkeypatch,
                         _image_config(_DIRECT), "worktrees/slots")
    slots = root / "worktrees/slots"
    slots.mkdir(parents=True)
    plain_elsewhere = tmp_path / "plain"
    plain_elsewhere.mkdir()
    (slots / "lane").symlink_to(plain_elsewhere, target_is_directory=True)
    (slots / "gone").symlink_to(tmp_path / "nothing-here")
    (slots / "note").symlink_to(root / ".wrkslots.yml")
    (slots / "real").mkdir()
    # A stray regular file isn't a slot at all, and still isn't one.
    (slots / "README").write_text("slots\n", encoding="utf-8")
    report = check.team("team", str(root), mnt)
    assert report["status"] == "partial", report
    assert report["checks"]["slots_not_image_mounts"] == ["gone", "lane", "note"]
    assert any("symlinks rather than slot directories: gone, lane, note" in g
               for g in report["gaps"]), report
    # The bind layout's mount test can't rescue a link either, even
    # when the mount table carries a row at the link's own path.
    (root / ".wrkslots.yml").write_text(_image_config(_BIND), encoding="utf-8")
    mnt = dict(CACHE)
    mnt[str(root.resolve() / "worktrees/.slots-image")] = _mount()
    mnt[str(root.resolve() / "worktrees/slots/lane")] = _mount()
    mnt[str(root.resolve() / "worktrees/slots/real")] = _mount()
    report = check.team("team", str(root), mnt)
    assert report["status"] == "partial", report
    assert report["checks"]["slots_not_image_mounts"] == ["gone", "lane", "note"]


@pytest.mark.parametrize("shape,words", [
    ("missing", "the slots directory is missing"),
    ("linked", "the slots directory is a symlink"),
    ("crossed", "the slots directory crosses a symlink"),
    ("file", "the slots directory isn't a directory"),
])
def test_a_slots_directory_wrkslots_wont_load_is_a_named_gap(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, shape: str, words: str) -> None:
    """With the image mounted and backed, no slots isn't compliance."""
    check = _checker()
    root, mnt = _mounted(tmp_path, check, monkeypatch,
                         _image_config(_BIND), "worktrees/.slots-image")
    if shape == "linked":
        elsewhere = tmp_path / "elsewhere"
        (elsewhere / "lane").mkdir(parents=True)
        (root / "worktrees").mkdir()
        (root / "worktrees/slots").symlink_to(elsewhere, target_is_directory=True)
    elif shape == "crossed":
        elsewhere = tmp_path / "elsewhere"
        (elsewhere / "slots/lane").mkdir(parents=True)
        (root / "worktrees").symlink_to(elsewhere, target_is_directory=True)
    elif shape == "file":
        (root / "worktrees").mkdir()
        (root / "worktrees/slots").write_text("gone\n", encoding="utf-8")
    report = check.team("team", str(root), mnt)
    assert report["status"] == "partial", report
    assert any(words in g for g in report["gaps"]), report
    # Nothing is listed through a link, and the image beside the
    # broken directory still reports what it's doing.
    assert report["checks"]["slots_not_image_mounts"] == []
    assert report["checks"]["image_mounted_at"]
    if shape in ("missing", "crossed"):
        assert any("the control directory" in g for g in report["gaps"]), report


def test_a_flat_control_and_an_uninspectable_slot_entry(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    config = ("machine: host-a\nlayout: flat\nworktrees_dir: wt\n"
              "worktrees_image: {path: w.img, size_bytes: 2000000000}\n"
              "build_cache_root: /mnt/cache\n")
    root, mnt = _mounted(tmp_path, check, monkeypatch, config, ".slots-image")
    # The control directory is the root itself here, so only the
    # missing slots speak.
    report = check.team("team", str(root), mnt)
    assert any("the slots directory is missing" in g for g in report["gaps"])
    assert not any("control directory" in g for g in report["gaps"]), report
    if os.geteuid() == 0:
        pytest.skip("root can inspect a slot through any mode")
    (root / "wt/lane").mkdir(parents=True)
    mnt[str(root.resolve() / "wt/lane")] = _mount()
    os.chmod(root / "wt", 0o444)
    try:
        report = check.team("team", str(root), mnt)
    finally:
        os.chmod(root / "wt", 0o755)
    assert report["status"] == "partial", report
    assert report["checks"]["slots_not_image_mounts"] == ["lane"]
    assert any("couldn't be inspected" in g for g in report["gaps"]), report


@pytest.mark.parametrize("path,extra", [
    ("worktrees/slots/w.img", ""),
    ("worktrees/slots", ""),
    # The scope doesn't rescue it: wrkslots judges containment
    # before it asks whether this machine is named.
    ("worktrees/slots/w.img", ", machines: [host-b]"),
    # Nor does a symlink that spells the slots another way.
    ("link/w.img", ""),
])
def test_an_image_inside_the_slots_it_mounts_is_a_gap(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, path: str, extra: str) -> None:
    check = _checker()
    root = _team(tmp_path, check, monkeypatch,
                 _image_config(_BIND, path=path, extra=extra))
    (root / "worktrees/slots").mkdir(parents=True)
    (root / "link").symlink_to(root / "worktrees/slots", target_is_directory=True)
    report = check.team("team", str(root), dict(CACHE))
    assert report["status"] == "partial", report
    assert any("must live outside the slots directory it mounts" in g
               for g in report["gaps"]), report
    assert not any("scoped away" in g for g in report["gaps"]), report


def test_a_symlinked_configuration_is_a_gap_like_a_symlinked_override(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    root, mnt = _mounted(tmp_path, check, monkeypatch,
                         _image_config(_DIRECT), "worktrees/slots")
    (root / "worktrees/slots/lane").mkdir(parents=True)
    elsewhere = tmp_path / "real.yml"
    elsewhere.write_text(_image_config(_DIRECT), encoding="utf-8")
    (root / ".wrkslots.yml").unlink()
    (root / ".wrkslots.yml").symlink_to(elsewhere)
    report = check.team("team", str(root), mnt)
    assert report["status"] == "partial", report
    assert any(".wrkslots.yml must not be a symlink" in g for g in report["gaps"])
    # A dangling link is the same refusal, not a team that hasn't started.
    elsewhere.unlink()
    report = check.team("team", str(root), mnt)
    assert report["status"] == "partial", report
    assert any("must not be a symlink" in g for g in report["gaps"]), report


@pytest.mark.parametrize("local,words", [
    ("sandbox: null\n", "sandbox must be a mapping"),
    ("sandbox:\n", "sandbox must be a mapping"),
    ("sandbox: []\n", "sandbox must be a mapping"),
    ("worktrees_image: null\n", "worktrees_image must be a mapping"),
    ("worktrees_image:\n", "worktrees_image must be a mapping"),
    ("sandbox: {limits: null}\n", "sandbox.limits must be a mapping"),
    ("sandbox:\n  limits: null\n", "sandbox.limits must be a mapping"),
    ("sandbox:\n  limits:\n", "sandbox.limits must be a mapping"),
    ("sandbox: {limits: []}\n", "sandbox.limits must be a mapping"),
    ('{"sandbox": {"limits": null}}', "sandbox.limits must be a mapping"),
    ('{"worktrees_image": null}', "worktrees_image must be a mapping"),
], ids=["sandbox-null", "sandbox-bare", "sandbox-list", "image-null",
        "image-bare", "limits-null-flow", "limits-null-block", "limits-bare",
        "limits-list", "limits-null-json", "image-null-json"])
def test_a_null_intermediate_in_the_override_doesnt_merge(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch, local: str, words: str) -> None:
    """Absent and null aren't the same answer on the way to a leaf."""
    check = _checker()
    base = "min_wrkslots_version: 0.13.0\n" + _image_config(_BIND)
    root = _team(tmp_path, check, monkeypatch, base, local=local)
    report = check.team("team", str(root), dict(CACHE))
    assert report["status"] == "partial", report
    assert any(words in g for g in report["gaps"]), report


def test_the_merge_judges_the_tracked_side_and_lets_leaves_be_null(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    check = _checker()
    image = _image_config(_BIND)
    for tracked, local, words in (
            ("sandbox: null\n", "sandbox: {limits: {slot_cpu_quotas: {}}}\n",
             "configuration.sandbox must be a mapping"),
            ("sandbox: {limits: null}\n", "sandbox: {limits: {slot_cpu_quotas: {}}}\n",
             "configuration.sandbox.limits must be a mapping")):
        root = _team(tmp_path, check, monkeypatch,
                     "min_wrkslots_version: 0.13.0\n" + tracked + image, local=local)
        report = check.team("team", str(root), dict(CACHE))
        assert any(words in g for g in report["gaps"]), report
    # A tracked image that's null can't take a machine scope either.
    root = _team(tmp_path, check, monkeypatch,
                 "min_wrkslots_version: 0.13.0\nmachine: host-a\n"
                 "worktrees_dir: worktrees/slots\nworktrees_image: null\n",
                 local="worktrees_image: {machines: [host-a]}\n")
    report = check.team("team", str(root), dict(CACHE))
    assert any("configuration.worktrees_image must be a mapping" in g
               for g in report["gaps"]), report
    # The leaf itself may be null, though: an override that clears
    # the scope leaves the image applying here, and a version floor
    # with five thousand digits is a gap rather than a crash.
    scoped = _image_config(_BIND, extra=", machines: [host-b]")
    root = _team(tmp_path, check, monkeypatch,
                 "min_wrkslots_version: 0.13.0\n" + scoped,
                 local="worktrees_image: {machines: null}\n")
    (root / "worktrees/slots").mkdir(parents=True)
    report = check.team("team", str(root), dict(CACHE))
    assert any("not mounted" in g for g in report["gaps"]), report
    assert not any("must be a mapping" in g for g in report["gaps"]), report
    (root / ".wrkslots.yml").write_text(
        "min_wrkslots_version: " + "9" * 5000 + ".0.0\n" + scoped, encoding="utf-8")
    report = check.team("team", str(root), dict(CACHE))
    assert any("min_wrkslots_version" in g for g in report["gaps"]), report


def test_a_write_sandbox_profile_is_judged_against_the_configured_isolation(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3490: the flag alone doesn't box a lane on a cgroup project."""
    check = _checker()
    profiles = json.dumps({"profiles": {
        "muse-lane": {"harness": "muse", "mode": "interactive",
                      "write_sandbox": True},
        "muse-headless": {"harness": "muse", "mode": "headless",
                          "write_sandbox": True},
        "claude-lane": {"harness": "claude", "mode": "interactive",
                        "write_sandbox": True},
        "eden-lane": {"harness": "muse", "mode": "interactive",
                      "write_sandbox": True, "slot_isolation": "cgroup"},
        "plain": {"harness": "muse", "mode": "interactive"},
        "lead": {"harness": "muse", "role": "coordinator"},
    }})
    root = _team(tmp_path, check, monkeypatch,
                 "worktrees_dir: worktrees/slots\n"
                 "sandbox:\n  isolation: cgroup\n",
                 profiles=profiles)
    report = check.team("team", str(root), {})
    lanes = report["checks"]["lane_profiles"]
    # Both Muse forms coerce to the userns view, headless included,
    # so the stale #3328 gap doesn't come back with them.
    assert lanes == {"boxed": 2, "unboxed": 1, "headless": 1,
                     "cgroup_exceptions": 1, "refused": 1}, report
    assert report["checks"]["sandbox_isolation"] == "cgroup"
    assert any("profile claude-lane asks for write_sandbox" in g
               and "refuses that launch" in g for g in report["gaps"]), report
    assert any("profile eden-lane spells cgroup" in g for g in report["gaps"])
    assert not any("can't take a slot" in g for g in report["gaps"]), report

    # The same Claude profile is boxed where the relayed view is
    # what the project configures, and refused under userns, which
    # its launcher can't enter.
    for isolation, boxed, refused in (("root", 1, 0), ("userns", 0, 1)):
        root = _team(tmp_path, check, monkeypatch,
                     "worktrees_dir: worktrees/slots\n"
                     f"sandbox: {{isolation: {isolation}}}\n",
                     profiles=json.dumps({"profiles": {"c": {
                         "harness": "claude", "mode": "interactive",
                         "write_sandbox": True}}}))
        lanes = check.team("team", str(root), {})["checks"]["lane_profiles"]
        assert (lanes["boxed"], lanes["refused"]) == (boxed, refused), isolation

    # A word wrkslots wouldn't accept is a named gap, and no profile
    # gets counted boxed on a configuration nobody could judge.
    root = _team(tmp_path, check, monkeypatch,
                 "worktrees_dir: worktrees/slots\nsandbox: {isolation: namespace}\n",
                 profiles=json.dumps({"profiles": {"m": {
                     "harness": "muse", "mode": "interactive",
                     "write_sandbox": True}}}))
    report = check.team("team", str(root), {})
    assert report["checks"]["lane_profiles"]["boxed"] == 0, report
    assert any("sandbox.isolation must be" in g for g in report["gaps"]), report


def test_an_unloadable_profile_isnt_boxed(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """#3490: the loader comes before the table, in the checker too."""
    check = _checker()
    profiles = json.dumps({"profiles": {
        "cloud": {"harness": "agentcloud", "mode": "interactive",
                  "write_sandbox": True},
        "bogus": {"harness": "bogus", "mode": "interactive",
                  "write_sandbox": True},
        "nameless": {"write_sandbox": True},
        "headless-claude": {"harness": "claude", "mode": "headless",
                            "write_sandbox": True, "slot_isolation": "cgroup"},
        "real": {"harness": "muse", "mode": "interactive",
                 "write_sandbox": True},
    }})
    root = _team(tmp_path, check, monkeypatch,
                 "worktrees_dir: worktrees/slots\nsandbox: {isolation: userns}\n",
                 profiles=profiles)
    report = check.team("team", str(root), {})
    lanes = report["checks"]["lane_profiles"]
    assert lanes["boxed"] == 1 and lanes["refused"] == 4, report
    assert lanes["cgroup_exceptions"] == 0, report
