"""The test-mount sweeper (#1064, #3399), driven over fake tables only.

Nothing here mounts, unmounts or detaches anything, and no case ever
runs a real sudo: the tables, the recheck and the child runner are
faked at the script's own seams, and the one real child a case starts
is a script that case wrote.
"""
from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
from collections.abc import Mapping, Sequence
from pathlib import Path
from types import ModuleType
from typing import Protocol, cast

import pytest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/sweep_test_mounts.py"
TEMPS = ["/tmp"]
DEAD = "/tmp/tmpdeadroot"
POINT = f"{DEAD}/project/worktrees/slot01"


def _load() -> ModuleType:
    spec = importlib.util.spec_from_file_location("sweep_test_mounts", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module  # dataclasses look their module up there
    spec.loader.exec_module(module)
    return module


sw = _load()


class _Verdict(Protocol):
    verified: bool
    proofs: list[str]
    refusal: str | None
    roots: list[str]


def _strict(text: str) -> object:
    def refuse(value: str) -> object:
        raise AssertionError(f"not strict JSON: {value}")
    parsed = json.loads(text, parse_constant=refuse)
    text.encode("utf-8")  # a lone surrogate can't
    return parsed


def _document(text: str) -> dict[str, object]:
    return cast("dict[str, object]", _strict(text))


def _device(name: str = "/dev/loop1", backing: str | None = None,
            points: list[str] | None = None) -> object:
    return sw.Device(
        name,
        backing if backing is not None
        else f"{DEAD}/project/worktrees/slot-images/a/s/slot.img",
        [POINT] if points is None else points)


def _classify(devices: Mapping[str, object],
              temps: Sequence[str] = TEMPS,
              users: Mapping[str, list[int]] | None = None,
              ages: Mapping[str, float | None] | None = None,
              min_age: float = 3600.0, **kw: object) -> list[object]:
    """Classify with every observed view scanned, as the sweep does.

    A case that wants a missing measurement says so by passing its
    own ``users``; the rest shouldn't have to spell out a scan the
    real survey always supplies.
    """
    if users is None:
        users = {root: [] for device in devices.values()
                 for root in (sw.device_roots(device, temps) or [])}
    return cast("list[object]", sw.classify(
        devices, temps, users, ages or {}, min_age, **kw))


def _verdicts(age: float | None = 7200.0, **kw: object) -> list[_Verdict]:
    device = kw.pop("device", None) or _device()
    ages = cast("Mapping[str, float | None]", kw.pop("ages", {DEAD: age}))
    temps = cast("Sequence[str]", kw.pop("temps", TEMPS))
    users = cast("Mapping[str, list[int]] | None", kw.pop("users", None))
    return cast("list[_Verdict]", _classify(
        {device.name: device}, temps, users, ages, 3600.0,  # type: ignore[attr-defined]
        **kw))


def _run_cli(*args: str, env: dict[str, str] | None = None,
             cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    environ = dict(os.environ)
    environ.update(env or {})
    return subprocess.run([sys.executable, str(SCRIPT), *args],
                          capture_output=True, text=True, env=environ, cwd=cwd)


class _Fake:
    """Fake tables and a counting child runner, installed at the seams.

    The tables are the real shape -- devices by name, and every mount
    with its source -- and a case changes them inside a child, which
    is where the identity races actually live. Faking a boolean per
    path, as this used to, couldn't express a foreign mount standing
    where ours was.
    """

    def __init__(self, monkeypatch: pytest.MonkeyPatch,
                 verdicts: Sequence[object]) -> None:
        self.verdicts = list(verdicts)
        self.fresh: dict[str, object] = {
            v.device.name: v for v in verdicts}  # type: ignore[attr-defined]
        self.commands: list[list[str]] = []
        self.devices = {v.device.name: _device(  # type: ignore[attr-defined]
            v.device.name, v.device.backing,  # type: ignore[attr-defined]
            list(v.device.mount_points)) for v in verdicts}  # type: ignore[attr-defined]
        self.mounts = [sw._Mount(point, v.device.name)  # type: ignore[attr-defined]
                       for v in verdicts
                       for point in v.device.mount_points]  # type: ignore[attr-defined]
        self.child = sw._Done(0, "")
        self.surveys = 0
        self.program_calls: list[str] = []
        monkeypatch.setattr(sw, "_box_kind", lambda: None)
        monkeypatch.setattr(sw, "_current_verdicts", self._survey)
        monkeypatch.setattr(sw, "recheck", self._recheck)
        monkeypatch.setattr(sw, "_program", self._program)
        monkeypatch.setattr(sw, "_run_command", self._run)
        monkeypatch.setattr(sw, "_live_tables", self.tables)

    def _survey(self, seconds: float) -> list[object]:
        self.surveys += 1
        return self.verdicts

    def _recheck(self, name: str,
                 seconds: float) -> tuple[object, str | None]:
        fresh = self.fresh.get(name)
        if isinstance(fresh, tuple):
            return cast("tuple[object, str | None]", fresh)
        return fresh, None if fresh is not None else "no longer attached"

    def _program(self, name: str) -> str:
        self.program_calls.append(name)
        return f"/usr/bin/{name}"

    def tables(self) -> tuple[dict[str, object], list[object]]:
        devices = {}
        for name, device in self.devices.items():
            devices[name] = _device(name, device.backing,  # type: ignore[attr-defined]
                                    [m.point for m in self.mounts
                                     if m.source == name])
        return devices, list(self.mounts)

    def _run(self, command: list[str]) -> object:
        self.commands.append(command)
        if self.child.code == 0:
            if command[2].endswith("umount"):
                for mount in self.mounts:
                    if mount.point == command[-1]:
                        self.mounts.remove(mount)
                        break
            else:
                self.devices.pop(command[-1], None)
        return self.child

def test_the_text_plan_stays_and_json_names_it(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """A dry run is the default, and its proofs now say only what was
    actually checked; --json names that same plan, refusal included,
    and neither form touches a log."""
    left = _classify(
        {"/dev/loop2": _device(
            "/dev/loop2", backing="/tmp/tmpfreshroo/project/x.img",
            points=["/tmp/tmpfreshroo/project/worktrees/s"])},
        ages={"/tmp/tmpfreshroo": 60.0})[0]
    fake = _Fake(monkeypatch, [*_verdicts(), left])
    assert sw.main([]) == 0
    text = capfd.readouterr()
    assert text.err == "" and text.out == (
        f"RELEASE /dev/loop1 ({POINT}): inside test root {DEAD}; "
        "backing file path carries the root's name (not inode "
        f"identity): {DEAD}/project/worktrees/"
        "slot-images/a/s/slot.img; no readable cwd, root, exe, file "
        "or mapping names the root's observed views; "
        "root untouched for 2.0 h\n"
        "LEAVE   /dev/loop2 (/tmp/tmpfreshroo/project/worktrees/s): "
        "root modified 1 min ago (under 60)\n"
        "sweep-test-mounts: dry run: 1 device(s) would be released; "
        "nothing was changed (--apply releases them)\n")
    assert sw.main(["--dry-run", "--json"]) == 0
    out = capfd.readouterr()
    assert out.err == ""
    document = _document(out.out)
    assert document["schema"] == "sweep-test-mounts/v1"
    assert document["mode"] == "dry-run" and document["ok"] is True
    assert document["min_age_minutes"] == 60.0
    assert document["verified"] == 1 and document["released"] == 0
    assert document["log"] is None and document["log_lines"] == []
    devices = cast("list[dict[str, object]]", document["devices"])
    assert [d["device"] for d in devices] == ["/dev/loop1", "/dev/loop2"]
    assert devices[0]["verified"] is True and devices[0]["root"] == DEAD
    assert devices[0]["mount_points"] == [POINT]
    assert "root untouched for 2.0 h" in cast("list[str]", devices[0]["proofs"])
    assert devices[1]["verified"] is False
    assert "min ago" in str(devices[1]["refusal"])
    assert fake.commands == [] and list(tmp_path.iterdir()) == []


def test_a_bad_line_releases_nothing_and_reads_no_table(
        monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    """NaN was the sharp one: a fresh root isn't under NaN minutes, so
    --min-age nan verified every root however new it was. The whole
    line is judged before any table is read now, and a flag the mode
    doesn't read refuses instead of being quietly dropped."""
    fake = _Fake(monkeypatch, _verdicts(age=60.0))
    bad = [
        ["--min-age", "nan"], ["--min-age", "inf"], ["--min-age", "-1"],
        ["--min-age", "1e308"], ["--apply", "--dry-run"],
        ["--self-test", "--apply"], ["--self-test", "--min-age", "5"],
        ["--self-test", "--dry-run"], ["--log", "x.log"],
        ["--apply", "--log="], ["--apply", "--log", "a\0b"],
    ]
    for args in bad:
        assert sw.main([*args, "--json"]) == 2, args
        out = capfd.readouterr()
        assert _document(out.out)["schema"] == "sweep-test-mounts-error/v1", args
        assert str(_document(out.out)["message"]) in out.err, args
        assert "Traceback" not in out.err
    assert fake.surveys == 0 and fake.commands == []
    # Zero is an operator's explicit answer, not a bad one, and a
    # finished parse keeps an abbreviated --jso.
    assert sw.main(["--min-age", "0", "--jso"]) == 0
    assert _document(capfd.readouterr().out)["mode"] == "dry-run"


def test_the_parser_answers_json_only_for_the_exact_flag() -> None:
    done = _run_cli("--json", "--bogus")
    assert done.returncode == 2
    assert _document(done.stdout)["schema"] == "sweep-test-mounts-error/v1"
    assert "unrecognized" in done.stderr
    for args in (["--jso", "--bogus"], ["--", "--json"],
                 ["--json=1"], ["--log=--json", "--bogus"]):
        done = _run_cli(*args)
        assert done.returncode == 2 and done.stdout == "", args
    done = _run_cli("--self-test", "--json")
    assert done.returncode == 0
    assert _document(done.stdout) == {
        "schema": "sweep-test-mounts-self-test/v1", "ok": True}
    done = _run_cli("--self-test")
    assert done.stdout == "sweep_test_mounts --self-test: PASSED\n"
    help_text = _run_cli("--help").stdout
    for word in ("--dry-run", "--json", "--apply", "--min-age", "--log",
                 "Exit 0", "exit 1", "exit 2", "130", "sudo"):
        assert word in help_text, word


def test_the_age_proof_fails_closed() -> None:
    """An unreadable root and a gone one used to be the same None, and
    neither was mentioned in the proofs at all."""
    (gone_mounted,) = _verdicts(age=None)
    assert not gone_mounted.verified
    assert "gone" in str(gone_mounted.refusal)
    (gone_unmounted,) = _verdicts(age=None, device=_device(
        backing=f"{DEAD}/x.img (deleted)", points=[]))
    assert gone_unmounted.verified
    assert "test root is gone" in gone_unmounted.proofs
    (unreadable,) = _verdicts(
        age=None, root_problems={DEAD: "[Errno 13] Permission denied"})
    assert not unreadable.verified
    assert "Permission denied" in str(unreadable.refusal)
    (unmeasured,) = _verdicts(ages={})
    assert not unmeasured.verified
    assert "wasn't measured" in str(unmeasured.refusal)
    garbage = _device(
        backing="/pytest-of-u/garbage-1a2b/x.img (deleted)",
        points=["/tmp/pytest-of-u/garbage-1a2b/test_x0/project/worktrees/s"])
    (fresh_garbage,) = _verdicts(
        device=garbage, ages={"/tmp/pytest-of-u/garbage-1a2b": 60.0})
    assert fresh_garbage.verified  # the rename is the proof, as before


def test_a_release_is_verified_gone_not_believed() -> None:
    """release said True when sudo exited 0 and the mount and the
    device were both still there, which is exactly the answer its
    caller counts as released."""
    (verdict,) = _verdicts()
    commands: list[list[str]] = []
    logged: list[str] = []
    devices = {"/dev/loop1": verdict.device}  # type: ignore[attr-defined]
    mounts = [sw._Mount(POINT, "/dev/loop1")]

    def tables() -> tuple[dict[str, object], list[object]]:
        return dict(devices), list(mounts)

    def run(command: list[str]) -> object:
        commands.append(command)
        return sw._Done(0, "chatter from the child")

    programs = sw._Programs("/usr/bin/sudo", "/usr/bin/umount",
                            "/usr/sbin/losetup")
    assert sw.release(verdict, run, logged.append, tables,
                      programs) == "failed"
    assert commands == [["/usr/bin/sudo", "-n", "/usr/bin/umount", POINT]]
    assert logged[0].startswith("intent: umount")
    assert "chatter from the child" in logged[1]
    assert "backing file path carries" in logged[0]
    # A failure whose target went anyway is still gone, as before.
    def flaky(command: list[str]) -> object:
        if command[2].endswith("umount"):
            mounts.clear()
        else:
            devices.clear()
        return sw._Done(1, "umount: not mounted")

    assert sw.release(verdict, flaky, logged.append, tables,
                      programs) == "released"
    # A child that couldn't start at all leaves the device alone.
    devices["/dev/loop1"] = verdict.device  # type: ignore[attr-defined]
    mounts.append(sw._Mount(POINT, "/dev/loop1"))
    assert sw.release(verdict, lambda c: sw._Done(None, "no sudo"),
                      logged.append, tables, programs) == "failed"
    assert any("couldn't start" in line and "no sudo" in line
               for line in logged)

def test_apply_proves_the_log_and_sudo_before_touching_anything(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """The log was first opened after the first umount ran, so a log
    that was a directory left an action done, a traceback, and no
    record of either."""
    fake = _Fake(monkeypatch, _verdicts())
    for log in (tmp_path, tmp_path / "file" / "x.log"):
        if log.name == "x.log":
            (tmp_path / "file").write_text("not a directory\n")
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
        out = capfd.readouterr()
        assert _document(out.out)["schema"] == "sweep-test-mounts-error/v1"
        assert "log" in str(_document(out.out)["message"])
    monkeypatch.setattr(sw, "_program", lambda name: None)
    log = tmp_path / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
    assert "sudo" in str(_document(capfd.readouterr().out)["message"])
    assert fake.commands == [] and not log.exists()
    # A log that can't take the intent line stops the sweep before
    # the child runs, and the document still carries the progress.
    if Path("/dev/full").exists():
        monkeypatch.setattr(sw, "_program", lambda name: f"/usr/bin/{name}")
        fake.child = sw._Done(1, "busy")
        assert sw.main(["--apply", "--log", "/dev/full", "--json"]) == 1
        document = _document(capfd.readouterr().out)
        assert document["schema"] == "sweep-test-mounts/v1"
        assert "cannot write the log" in str(document["error"])
        assert "didn't run" in str(document["error"])
        assert document["released"] == 0
        assert document["stopped_at"] == "/dev/loop1"
        assert fake.commands == []


def test_apply_releases_only_the_device_it_planned(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """A loop number can be reused between the plan and the recheck.
    A different backing file, a different root, or a mount point the
    plan never showed is skipped and logged, never released."""
    fake = _Fake(monkeypatch, _verdicts())
    log = tmp_path / "sweep.log"
    changes = [
        _device(backing=f"{DEAD}/project/other.img"),
        _device(backing="/tmp/tmpotherroo/x.img",
                points=["/tmp/tmpotherroo/project/worktrees/s"]),
        _device(points=[POINT, f"{DEAD}/project/worktrees/extra"]),
        _device(points=[POINT, POINT]),
    ]
    roots = [DEAD, "/tmp/tmpotherroo", DEAD, DEAD]
    for device, root in zip(changes, roots, strict=True):
        fake.fresh["/dev/loop1"] = _classify(
            {"/dev/loop1": device}, ages={root: 7200.0})[0]
        assert fake.fresh["/dev/loop1"].verified  # type: ignore[attr-defined]
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
        document = _document(capfd.readouterr().out)
        assert document["released"] == 0 and document["skipped"] == 1
        assert "changed since the plan" in str(document["log_lines"])
    assert fake.commands == []
    # A mount point somebody already removed is a subset, not a change.
    fake.fresh["/dev/loop1"] = _classify(
        {"/dev/loop1": _device(points=[])}, ages={DEAD: 7200.0})[0]
    fake.mounts = []
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    assert _document(capfd.readouterr().out)["released"] == 1
    assert fake.commands == [["/usr/bin/sudo", "-n", "/usr/bin/losetup",
                               "-d", "/dev/loop1"]]


def test_apply_json_is_one_document_and_a_failure_stops(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    second = _device("/dev/loop2", backing="/tmp/tmpotherroo/x.img",
                      points=["/tmp/tmpotherroo/project/worktrees/s"])
    verdicts = [*_verdicts(), _classify(
        {"/dev/loop2": second}, ages={"/tmp/tmpotherroo": 7200.0})[0]]
    fake = _Fake(monkeypatch, verdicts)
    fake.child = sw._Done(1, "umount: target is busy")
    log = tmp_path / "nested" / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
    out = capfd.readouterr()
    document = _document(out.out)  # one document, child chatter inside it
    assert document["schema"] == "sweep-test-mounts/v1"
    assert document["ok"] is False and document["mode"] == "apply"
    assert document["released"] == 0
    assert document["stopped_at"] == "/dev/loop1"
    assert document["log"] == str(log)
    assert "target is busy" in str(document["log_lines"])
    assert log.read_text().splitlines() == document["log_lines"]
    assert fake.commands == [["/usr/bin/sudo", "-n", "/usr/bin/umount",
                               POINT]]
    assert all(Path(word).is_absolute()
               for command in fake.commands for word in command[:3:2])
    # The same run as text keeps the old summary shape.
    fake.commands.clear()
    assert sw.main(["--apply", "--log", str(log)]) == 1
    text = capfd.readouterr().out
    assert "RELEASE /dev/loop1" in text and "target is busy" in text
    assert text.endswith(
        f"sweep-test-mounts: released 0, skipped 0, stopped at "
        f"/dev/loop1; log {log}\n")


def test_a_box_and_unreadable_tables_refuse_by_name(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    fake = _Fake(monkeypatch, _verdicts())
    for kind in ("slot", "coordinator"):
        monkeypatch.setattr(sw, "_box_kind", lambda kind=kind: kind)
        assert sw.main(["--json"]) == 1
        message = str(_document(capfd.readouterr().out)["message"])
        assert kind in message and "outside the box" in message
    assert fake.surveys == 0 and fake.commands == []
    monkeypatch.setattr(sw, "_box_kind", lambda: None)
    with pytest.raises(sw._Refusal, match="cannot list"):
        sw.loop_devices("", tmp_path / "no-sys-block")
    with pytest.raises(sw._Refusal, match="cannot list"):
        sw.referencing_processes([DEAD], TEMPS, tmp_path / "no-proc")
    with pytest.raises(sw._Refusal, match="mountinfo"):
        sw._read_mountinfo(tmp_path / "no-mountinfo")
    # And through wrkslots' real box answer, not only the seam: a
    # coordinator-box environment refuses a real dry run by name.
    done = _run_cli("--json", env={"WRKSLOTS_SANDBOX": "userns",
                                   "WRKSLOTS_BOX": "1"})
    assert done.returncode == 1
    assert "coordinator box" in str(_document(done.stdout)["message"])


def test_paths_that_are_not_utf8_stay_strict(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """A backing file with a raw byte traced back, and an escaped
    UTF-8 mount point came back as two Latin-1 characters."""
    sys_block = tmp_path / "sys"
    (sys_block / "loop7" / "loop").mkdir(parents=True)
    (sys_block / "loop7" / "loop" / "backing_file").write_bytes(
        b"/tmp/tmpdeadroot/\xff.img\n")
    info = ("36 25 7:7 / /tmp/tmpdeadroot/project/worktrees/caf\\303\\251"
            "\\040x rw - ext4 /dev/loop7 rw\n")
    devices = sw.loop_devices(info, sys_block)
    assert devices["/dev/loop7"].mount_points == [
        "/tmp/tmpdeadroot/project/worktrees/café x"]
    assert "\udcff" in devices["/dev/loop7"].backing
    verdict = _classify(devices, ages={DEAD: 7200.0})
    _Fake(monkeypatch, verdict)
    assert sw.main(["--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert "\\udcff" in str(document["devices"])


def test_only_an_absolute_path_entry_can_supply_sudo(
        monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """With PATH empty or starting with an empty entry, the old bare
    "sudo" ran a planted binary in the current directory (probed)."""
    planted = tmp_path / "sudo"
    planted.write_text("#!/bin/sh\necho planted\n")
    planted.chmod(0o755)
    monkeypatch.chdir(tmp_path)
    for path in ("", ":", ".:", "relative:"):
        monkeypatch.setenv("PATH", path)
        assert sw._program("sudo") is None, path
    monkeypatch.setenv("PATH", f":{tmp_path}")
    assert sw._program("sudo") == str(planted)
    monkeypatch.delenv("PATH")
    found = sw._program("sh")
    assert found is not None and Path(found).is_absolute()


def test_a_child_never_inherits_a_stream(tmp_path: Path) -> None:
    noisy = tmp_path / "noisy"
    noisy.write_text(
        f"#!{sys.executable}\nimport sys\n"
        "sys.stdout.write('o' * 300000)\n"
        "sys.stderr.buffer.write(b'busy \\xff ' + b'e' * 300000)\n"
        "sys.exit(3)\n")
    noisy.chmod(0o755)
    done = sw._run_command([str(noisy)])
    assert done.code == 3 and done.detail.startswith("busy")
    assert len(done.detail) <= 200 and "\n" not in done.detail
    missing = sw._run_command([str(tmp_path / "no-such")])
    assert missing.code is None and "No such file" in missing.detail


def test_output_that_cannot_be_written_is_two(tmp_path: Path) -> None:
    if not Path("/dev/full").exists():
        pytest.skip("no /dev/full")
    with open("/dev/full", "wb") as full:
        done = subprocess.run([sys.executable, str(SCRIPT), "--help"],
                              stdout=full, stderr=subprocess.PIPE, text=True)
    assert done.returncode == 2 and "cannot write" in done.stderr
    # A dry run whose plan can't be written, and an apply whose plan
    # can't either: the second must not have touched anything.
    driver = tmp_path / "driver.py"
    marker = tmp_path / "touched"
    driver.write_text(
        "import importlib.util, sys\n"
        f"spec = importlib.util.spec_from_file_location('sw', {str(SCRIPT)!r})\n"
        "sw = importlib.util.module_from_spec(spec); sys.modules['sw'] = sw\n"
        "spec.loader.exec_module(sw)\n"
        "sw._box_kind = lambda: None\n"
        "d = sw.Device('/dev/loop1', '/tmp/tmpdeadroot/x.img',\n"
        "              ['/tmp/tmpdeadroot/project/worktrees/s'])\n"
        "v = sw.classify({'/dev/loop1': d}, ['/tmp'],\n"
        "                {'/tmp/tmpdeadroot': []},\n"
        "                {'/tmp/tmpdeadroot': 7200.0}, 3600.0)\n"
        "sw._current_verdicts = lambda s: v\n"
        "sw.recheck = lambda n, s: (v[0], None)\n"
        "sw._program = lambda n: '/usr/bin/' + n\n"
        "sw._live_tables = lambda: ({'/dev/loop1': d},\n"
        "    [sw._Mount(d.mount_points[0], '/dev/loop1')])\n"
        f"sw._run_command = lambda c: open({str(marker)!r}, 'w').close() or sw._Done(0, '')\n"
        "raise SystemExit(sw.main(sys.argv[1:]))\n")
    for args in ([], ["--apply", "--log", str(tmp_path / "sweep.log")]):
        with open("/dev/full", "wb") as full:
            done = subprocess.run([sys.executable, str(driver), *args],
                                  stdout=full, stderr=subprocess.PIPE, text=True)
        assert done.returncode == 2, (args, done.stderr)
        assert not marker.exists(), args
        assert not (tmp_path / "sweep.log").exists(), args


def test_an_interrupt_says_the_log_is_the_record(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    fake = _Fake(monkeypatch, _verdicts())

    def interrupt(command: list[str]) -> object:
        fake.commands.append(command)
        raise KeyboardInterrupt

    monkeypatch.setattr(sw, "_run_command", interrupt)
    log = tmp_path / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 130
    document = _document(capfd.readouterr().out)
    assert document["schema"] == "sweep-test-mounts-error/v1"
    assert document["exit_code"] == 130
    assert str(log) in str(document["message"])
    assert "root child may have kept running" in str(document["message"])
    assert len(fake.commands) == 1
    # The intent line was there before the child ran, so the log the
    # message points at isn't empty.
    lines = log.read_text().splitlines()
    assert len(lines) == 1 and "intent: umount" in lines[0]


def _two_points() -> list[_Verdict]:
    return _verdicts(device=_device(
        points=[POINT, f"{DEAD}/project/worktrees/s"]))


def test_a_swap_during_a_child_never_reaches_the_next_command(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """Identity used to end at the recheck. The code then asked only
    whether a path was mounted and whether a loop number existed, so
    a swap during the first sudo child -- a window as long as that
    child -- got a foreign mount unmounted or a reused number
    detached, and the run counted it as a clean release."""
    shorter = f"{DEAD}/project/worktrees/s"
    log = tmp_path / "sweep.log"

    def apply(fake: _Fake, run: object) -> dict[str, object]:
        monkeypatch.setattr(sw, "_run_command", run)
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
        return _document(capfd.readouterr().out)

    # A foreign device takes the second point during the first umount.
    # Our identity there went, so the sweep never unmounts that point;
    # its own device, still itself and mounted nowhere, can detach.
    fake = _Fake(monkeypatch, _two_points())

    def swap_point(command: list[str]) -> object:
        fake.commands.append(command)
        if command[2].endswith("umount"):
            fake.mounts = [sw._Mount(shorter, "/dev/loop99")]
        else:
            fake.devices = {}
        return sw._Done(0, "")

    monkeypatch.setattr(sw, "_run_command", swap_point)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert [c[-1] for c in fake.commands] == [POINT, "/dev/loop1"]
    assert document["released"] == 1
    assert fake.mounts == [sw._Mount(shorter, "/dev/loop99")]

    # The loop number is detached and reused during the umount.
    fake = _Fake(monkeypatch, _verdicts())

    def reuse(command: list[str]) -> object:
        fake.commands.append(command)
        fake.mounts = []
        fake.devices["/dev/loop1"] = _device(
            backing="/home/user/live-real-slot.img", points=[])
        return sw._Done(0, "")

    document = apply(fake, reuse)
    assert [c[2] for c in fake.commands] == ["/usr/bin/umount"]
    assert "identity isn't proven" in str(document["log_lines"])
    assert "was reused" not in str(document["log_lines"])
    assert "/home/user/live-real-slot.img" in str(document["log_lines"])

    # A new mount of our own device appears before the detach, and a
    # foreign copy stacked on the planned point stops the umount
    # itself, since umount takes whichever copy is topmost.
    for mounts_after, words in (
            ([sw._Mount("/home/user/newmount", "/dev/loop1")],
             "verified verdict didn't"),
            ([sw._Mount(POINT, "/dev/loop1"),
              sw._Mount(POINT, "/dev/loop99")], "also carries")):
        fake = _Fake(monkeypatch, _verdicts())
        if "also" in words:
            fake.mounts = list(mounts_after)

        def appear(command: list[str], fake: _Fake = fake,
                   after: list[object] = list(mounts_after)) -> object:
            fake.commands.append(command)
            fake.mounts = list(after)
            return sw._Done(0, "")

        document = apply(fake, appear)
        assert not any(c[2].endswith("losetup") for c in fake.commands)
        assert words in str(document["log_lines"]), document["log_lines"]

    # The controls: a stacked duplicate gets one umount per copy, a
    # device the kernel autocleared after the last umount needs no
    # detach, and a copy somebody else removed is simply skipped.
    fake = _Fake(monkeypatch, _verdicts(
        device=_device(points=[POINT, POINT])))
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    assert _document(capfd.readouterr().out)["released"] == 1
    assert [c[2] for c in fake.commands] == [
        "/usr/bin/umount", "/usr/bin/umount", "/usr/bin/losetup"]
    fake = _Fake(monkeypatch, _verdicts())

    def autoclear(command: list[str]) -> object:
        fake.commands.append(command)
        fake.mounts = []
        fake.devices = {}
        return sw._Done(0, "")

    monkeypatch.setattr(sw, "_run_command", autoclear)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    assert _document(capfd.readouterr().out)["released"] == 1
    assert [c[2] for c in fake.commands] == ["/usr/bin/umount"]


def test_every_program_is_absolute_and_stdin_is_closed(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """Only sudo came from an absolute path. It was handed the bare
    words umount and losetup beside the caller's environment, and
    Popen set only stdout and stderr, so the child also read
    whatever stdin the operator had given the sweep."""
    fake = _Fake(monkeypatch, _verdicts())
    monkeypatch.setattr(sw, "_program",
                        lambda name: None if name == "umount"
                        else f"/usr/bin/{name}")
    log = tmp_path / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
    message = str(_document(capfd.readouterr().out)["message"])
    assert "umount" in message and "absolute" in message
    assert fake.commands == [] and not log.exists()
    # A real child, reached through a driver whose stdin carries a
    # secret it must never see.
    child = tmp_path / "reader"
    child.write_text(f"#!{sys.executable}\nimport sys\n"
                     "sys.stderr.write(repr(sys.stdin.read()))\n")
    child.chmod(0o755)
    driver = tmp_path / "driver.py"
    driver.write_text(
        "import importlib.util, sys\n"
        f"spec = importlib.util.spec_from_file_location('sw', {str(SCRIPT)!r})\n"
        "sw = importlib.util.module_from_spec(spec); sys.modules['sw'] = sw\n"
        "spec.loader.exec_module(sw)\n"
        f"print(sw._run_command([{str(child)!r}]).detail)\n")
    done = subprocess.run([sys.executable, str(driver)],
                          input="OPERATOR-STDIN-SECRET",
                          capture_output=True, text=True)
    assert done.returncode == 0
    assert done.stdout.strip() == "''"


def test_the_log_and_the_document_say_what_already_happened(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """A device somebody else removed counted as released with an
    empty log, a table that stopped being readable partway through
    hid the release before it, and a reused loop number was logged
    as no longer attached."""
    log = tmp_path / "custom.log"
    real_recheck = sw.recheck
    fake = _Fake(monkeypatch, _verdicts())
    fake.mounts, fake.devices = [], {}
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert document["released"] == 0 and document["skipped"] == 1
    assert "already gone" in str(document["log_lines"])
    assert log.read_text().splitlines() == document["log_lines"]

    second = _classify({"/dev/loop2": _device(
        "/dev/loop2", backing="/tmp/tmpotherroo/x.img",
        points=["/tmp/tmpotherroo/project/worktrees/s"])},
        ages={"/tmp/tmpotherroo": 7200.0})[0]
    fake = _Fake(monkeypatch, [*_verdicts(), second])
    real = fake._recheck

    def unreadable(name: str, seconds: float) -> object:
        if name == "/dev/loop2":
            raise sw._Refusal("cannot read /proc/self/mountinfo "
                              "(the mountinfo table): [Errno 13] "
                              "Permission denied")
        return real(name, seconds)

    monkeypatch.setattr(sw, "recheck", unreadable)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
    out = capfd.readouterr()
    document = _document(out.out)
    assert document["schema"] == "sweep-test-mounts/v1"
    assert document["released"] == 1 and document["ok"] is False
    assert document["stopped_at"] == "/dev/loop2"
    assert document["log"] == str(log)
    assert "mountinfo" in str(document["error"])
    assert str(log) in str(document["error"])
    assert str(document["error"]) in out.err
    assert any("intent: losetup" in line
               for line in cast("list[str]", document["log_lines"]))

    # The recheck itself, over fake tables: gone isn't reused.
    monkeypatch.setattr(sw, "temp_directories", lambda: TEMPS)
    monkeypatch.setattr(sw, "_live_tables", lambda: ({}, []))
    assert real_recheck("/dev/loop1", 3600.0) == (None, "no longer attached")
    foreign = _device(backing="/home/user/live.img",
                      points=["/home/user/worktrees/s"])
    monkeypatch.setattr(sw, "_live_tables", lambda: (
        {"/dev/loop1": foreign},
        [sw._Mount("/home/user/worktrees/s", "/dev/loop1")]))
    verdict, why = real_recheck("/dev/loop1", 3600.0)
    assert verdict is None
    assert "still attached" in why and "/home/user/live.img" in why
    assert "reused" in why

    # Nothing verified needs no log, so a log that's a directory
    # doesn't fail a sweep with no work.
    fake = _Fake(monkeypatch, _verdicts(age=60.0))
    assert sw.main(["--apply", "--log", str(tmp_path), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert document["log"] is None and document["released"] == 0
    assert fake.program_calls == [] and fake.commands == []


def test_a_table_fails_closed_one_entry_at_a_time(tmp_path: Path) -> None:
    """A missing table already refused by name. Inside a table that
    listed, a mode-000 backing file read as detached and a mountinfo
    line nobody could parse turned a mounted device into an
    unmounted one."""
    sys_block = tmp_path / "sys"
    backing = sys_block / "loop7" / "loop" / "backing_file"
    backing.parent.mkdir(parents=True)
    good = ("36 25 7:7 / /tmp/tmpdeadroot/project/worktrees/s rw - "
            "ext4 /dev/loop7 rw\n")
    backing.write_text(f"{DEAD}/x.img\n")
    assert sw.loop_devices(good, sys_block)["/dev/loop7"].mount_points
    for info in ("", "garbage\n", "37 25\n",
                 good.replace(" rw - ext4", " rw ext4"),
                 good.replace(" /dev/loop7 rw", ""),
                 good + "36 25 7:7 / /x rw - ext4\n"):
        with pytest.raises(sw._Refusal, match="mountinfo"):
            sw.loop_devices(info, sys_block)
    backing.write_text("")
    with pytest.raises(sw._Refusal, match="empty"):
        sw.loop_devices(good, sys_block)
    backing.unlink()
    backing.mkdir()
    with pytest.raises(sw._Refusal, match="cannot read"):
        sw.loop_devices(good, sys_block)
    backing.rmdir()
    backing.write_text(f"{DEAD}/x.img\n")
    if os.geteuid() != 0:
        backing.chmod(0)
        try:
            with pytest.raises(sw._Refusal, match="cannot read"):
                sw.loop_devices(good, sys_block)
        finally:
            backing.chmod(0o644)
    # A backing file that's simply missing still means detached.
    backing.unlink()
    assert sw.loop_devices(good, sys_block) == {}
    empty = tmp_path / "empty"
    empty.mkdir()
    with pytest.raises(sw._Refusal, match="empty"):
        sw.loop_devices(good, empty)
    with pytest.raises(sw._Refusal, match="no process"):
        sw.referencing_processes([DEAD], TEMPS, empty)
    # With no root to prove, that same /proc proves nothing and
    # refuses nothing either.
    assert sw.referencing_processes([], TEMPS, empty) == {}
    with pytest.raises(sw._Refusal, match="temporary directory"):
        sw.classify({"/dev/loop1": _device()}, [], {}, {}, 3600.0)


def test_a_root_has_to_be_a_readable_directory(tmp_path: Path) -> None:
    """lstat answered for anything, so a mode-000 directory, a
    regular file and a symlink all aged happily at two hours. The
    test before this set root_problems by hand and never asked what
    the filesystem does."""
    now = 2_000_000_000.0
    plain = tmp_path / "plain"
    plain.mkdir()
    os.utime(plain, (now - 7200, now - 7200))
    assert sw._root_age(str(plain), now) == (7200.0, None)
    assert sw._root_age(str(tmp_path / "missing"), now) == (None, None)
    # Follow-symlinks matters: os.utime would otherwise age the target.
    kinds = {}
    (tmp_path / "file").write_text("x")
    (tmp_path / "link").symlink_to(plain)
    kinds["file"] = tmp_path / "file"
    kinds["link"] = tmp_path / "link"
    kinds["through-a-file"] = tmp_path / "file" / "root"
    if os.geteuid() != 0:
        for name, mode in (("closed", 0), ("enter-only", 0o111),
                           ("list-only", 0o444)):
            (tmp_path / name).mkdir()
            kinds[name] = tmp_path / name
            (tmp_path / name).chmod(mode)
    try:
        for name, path in kinds.items():
            age, problem = sw._root_age(str(path), now)
            assert age is None and problem, (name, age, problem)
    finally:
        for path in kinds.values():
            if path.is_dir() and not path.is_symlink():
                path.chmod(0o755)


def test_every_observed_view_passes_its_own_proofs(
        monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """A mount could stand below any prefix whose suffix matched,
    while the process scan and the age knew only the name under a
    temporary directory. Live work hid in that gap."""
    alt_root = "/data/tmpvol/tmpdeadroot"
    alt = f"{alt_root}/project/worktrees/slot01"
    device = _device(points=[POINT, alt])
    observed = sw.device_roots(device, TEMPS)
    assert observed == [DEAD, alt_root]
    # A cwd inside the root but outside the mount, seen only through
    # the bind view: the kernel's busy check wouldn't save it.
    proc = tmp_path / "proc"
    (proc / "4242" / "fd").mkdir(parents=True)
    (proc / "4242" / "cwd").symlink_to(f"{alt_root}/project")
    (proc / "4242" / "maps").write_text("")
    users = sw.referencing_processes(observed, TEMPS, proc)
    assert users[alt_root] == [4242]
    (verdict,) = _classify({"/dev/loop1": device}, users=users,
                           ages={DEAD: 7200.0, alt_root: 7200.0})
    assert not verdict.verified and "4242" in str(verdict.refusal)  # type: ignore[attr-defined]
    # The survey asks about the bind view on its own, too.
    asked: list[str] = []
    monkeypatch.setattr(sw, "temp_directories", lambda: TEMPS)
    monkeypatch.setattr(sw, "_live_tables", lambda: (
        {"/dev/loop1": device},
        [sw._Mount(p, "/dev/loop1") for p in device.mount_points]))  # type: ignore[attr-defined]
    def age(root: str, now: float) -> tuple[float, None]:
        asked.append(root)
        return 7200.0, None

    monkeypatch.setattr(sw, "_root_age", age)
    monkeypatch.setattr(sw, "referencing_processes",
                        lambda roots, temps: {r: [] for r in roots})
    assert sw._current_verdicts(3600.0)[0].verified
    assert sorted(asked) == sorted(observed)

    # Predictable names make the two-temp case ordinary: a fresh
    # second session doesn't inherit the first one's two hours, and
    # neither does a same-name backup directory.
    temps = ["/tmp", "/var/tmp"]
    session = sw.Device(
        "/dev/loop1", "/tmp/pytest-of-u/pytest-1/x.img",
        ["/tmp/pytest-of-u/pytest-1/t/project/worktrees/s",
         "/var/tmp/pytest-of-u/pytest-1/t/project/worktrees/s"])
    (fresh,) = _classify(
        {"/dev/loop1": session}, temps=temps,
        ages={"/tmp/pytest-of-u/pytest-1": 7200.0,
              "/var/tmp/pytest-of-u/pytest-1": 10.0})
    assert not fresh.verified  # type: ignore[attr-defined]
    assert "/var/tmp/pytest-of-u/pytest-1" in str(fresh.refusal)  # type: ignore[attr-defined]
    backup = _device(points=[
        POINT, "/home/user/backup/tmpdeadroot/project/worktrees/slot01"])
    (fresh,) = _classify({"/dev/loop1": backup},
                         ages={DEAD: 7200.0,
                               "/home/user/backup/tmpdeadroot": 10.0})
    assert not fresh.verified  # type: ignore[attr-defined]
    # An unmeasured view refuses rather than borrowing a scan.
    (unmeasured,) = _classify({"/dev/loop1": device},
                              users={DEAD: []},
                              ages={DEAD: 7200.0, alt_root: 7200.0})
    assert "weren't measured" in str(unmeasured.refusal)  # type: ignore[attr-defined]

    # The fixture component has to stand below the root.
    (prefix,) = _classify(
        {"/dev/loop1": sw.Device(
            "/dev/loop1", "/tmp/worktrees/tmpdeadroot/x.img",
            ["/tmp/worktrees/tmpdeadroot/slot01"])},
        temps=["/tmp/worktrees"],
        ages={"/tmp/worktrees/tmpdeadroot": 7200.0})
    assert not prefix.verified  # type: ignore[attr-defined]
    assert "fixture" in str(prefix.refusal)  # type: ignore[attr-defined]
    # And the proof lines claim only what was checked.
    (loose,) = _verdicts(device=_device(backing="/evil/tmpdeadroot/x.img"))
    assert loose.verified
    assert not any("inside the root:" in p or p.startswith("no process")
                   for p in loose.proofs), loose.proofs
    assert any("not inode identity" in p for p in loose.proofs)
    assert any("no readable" in p for p in loose.proofs)


def test_control_characters_cant_forge_a_line(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """Mountinfo's \\012 and \\033 come back as a newline and an ESC.
    A mount point shaped like a RELEASE line forged one in the dry
    run, and the log's physical lines no longer matched its JSON."""
    assert sw._shown("\n\x1b\x07\x7f\x85\u2028") == (
        r"\u000a\u001b\u0007\u007f\u0085\u2028")
    shown = {sw._shown(word) for word in
             ("\n", r"\u000a", r"\u005cu000a", "\udcff", r"\udcff")}
    assert len(shown) == 5
    sys_block = tmp_path / "sys"
    (sys_block / "loop7" / "loop").mkdir(parents=True)
    (sys_block / "loop7" / "loop" / "backing_file").write_bytes(
        b"/tmp/tmpdeadroot/x\nRELEASE forged\x1b[31m.img\n")
    info = (r"36 25 7:7 / /tmp/tmpdeadroot/project/worktrees/s\012"
            r"RELEASE\040/dev/loop99\040forged\033[31m rw - ext4 "
            "/dev/loop7 rw\n")
    verdicts = _classify(sw.loop_devices(info, sys_block),
                         ages={DEAD: 7200.0})
    assert verdicts[0].verified  # type: ignore[attr-defined]
    fake = _Fake(monkeypatch, verdicts)
    assert sw.main([]) == 0
    text = capfd.readouterr().out
    assert "\x1b" not in text
    assert not any(line.startswith("RELEASE /dev/loop99")
                   for line in text.splitlines())
    assert len(text.splitlines()) == 2
    # A child's escapes travel no further than the same helper.
    fake.child = sw._Done(1, "busy \x1b[31mRED\x07")
    log = tmp_path / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
    document = _document(capfd.readouterr().out)
    written = log.read_text()
    assert "\x1b" not in written and "\x07" not in written
    assert written.splitlines() == document["log_lines"]
    assert r"\u001b" in written


def test_an_unknown_user_in_the_log_is_a_bad_line(
        monkeypatch: pytest.MonkeyPatch,
        capfd: pytest.CaptureFixture[str]) -> None:
    """--log ~nosuchuser99/x.log raised RuntimeError out of
    expanduser, with no error document, and the interrupt handler
    expanded the same word while reporting an interrupt."""
    fake = _Fake(monkeypatch, _verdicts())
    assert sw.main(["--apply", "--log", "~nosuchuser99/x.log",
                    "--json"]) == 2
    out = capfd.readouterr()
    document = _document(out.out)
    assert document["schema"] == "sweep-test-mounts-error/v1"
    assert "nosuchuser99" in str(document["message"])
    assert "Traceback" not in out.err
    assert fake.surveys == 0 and fake.commands == []


def test_the_privileged_helpers_resolve_without_sbin_on_path(
        monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """The delta review's blocker, driven through the real resolver.

    Resolving every program through the caller's PATH broke the very
    case the docstring promised, because the platform default has no
    sbin in it and losetup commonly lives only there. The fake used to
    answer /usr/bin/losetup, a path that doesn't exist on this host,
    which is how the suite stayed green over it.
    """
    def first(name: str, directories: Sequence[str]) -> str | None:
        for directory in directories:
            candidate = Path(directory) / name
            if candidate.is_file() and os.access(candidate, os.X_OK):
                return str(candidate)
        return None

    sbin = ["/usr/sbin", "/sbin"]
    # Cron's PATH, and most distributions' non-root default.
    no_sbin = ["/usr/local/bin", "/usr/bin", "/bin"]
    expected = first("losetup", [*no_sbin, *sbin])
    if expected is None:
        pytest.skip("no losetup in the usual bin or sbin directories")
    monkeypatch.setenv("PATH", os.pathsep.join(no_sbin))
    assert sw._program("losetup") == expected
    if first("sudo", no_sbin) and first("umount", [*no_sbin, *sbin]):
        programs = sw._programs()
        assert programs.losetup == expected
        assert programs.sudo == first("sudo", no_sbin)
        assert all(Path(path).is_absolute() for path in
                   (programs.sudo, programs.umount, programs.losetup))
    # PATH unset takes the platform default, which needn't carry sbin
    # either, so a timer that doesn't set PATH still has to apply.
    try:
        default = os.confstr("CS_PATH") or os.defpath
    except (AttributeError, OSError, ValueError):
        default = os.defpath
    monkeypatch.delenv("PATH")
    assert sw._program("losetup") == first(
        "losetup",
        [entry for entry in default.split(os.pathsep)
         if entry and Path(entry).is_absolute()] + sbin)
    # An empty PATH still refuses overall, because sudo gets no such
    # fallback, and empty or relative entries still name nothing.
    monkeypatch.setenv("PATH", "")
    assert sw._program("sudo") is None
    with pytest.raises(sw._Refusal, match="sudo"):
        sw._programs()
    # Both helpers take the fallback, an absolute PATH entry still
    # wins over it, and a planted losetup in the current directory
    # doesn't. The real sbin may hold no umount, so that half runs
    # over a directory this case wrote.
    fake_sbin = tmp_path / "sbin"
    fake_sbin.mkdir()
    for name in ("umount", "losetup"):
        (fake_sbin / name).write_text("#!/bin/sh\n")
        (fake_sbin / name).chmod(0o755)
    monkeypatch.setattr(sw, "_SYSTEM_SBIN", (str(fake_sbin),))
    assert sw._program("umount") == str(fake_sbin / "umount")
    assert sw._program("losetup") == str(fake_sbin / "losetup")
    chosen = tmp_path / "bin"
    chosen.mkdir()
    (chosen / "losetup").write_text("#!/bin/sh\n")
    (chosen / "losetup").chmod(0o755)
    monkeypatch.setenv("PATH", f":{chosen}:relative")
    assert sw._program("losetup") == str(chosen / "losetup")
    (tmp_path / "losetup").write_text("#!/bin/sh\n")
    (tmp_path / "losetup").chmod(0o755)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", ":.:relative")
    assert sw._program("losetup") == str(fake_sbin / "losetup")


def test_a_planned_point_this_sweep_didnt_unmount_is_logged(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """The detach judgement was right and the record wasn't.

    A foreign mount replacing ours during a child left a run reporting
    a clean release, with a log that explained one of the two planned
    points. An operator couldn't tell whether the missing point went
    cleanly or was still mounted under a stranger.
    """
    shorter = f"{DEAD}/project/worktrees/s"
    log = tmp_path / "sweep.log"

    def lines(document: dict[str, object]) -> list[str]:
        return cast("list[str]", document["log_lines"])

    # A foreign device replaces the second point during the first
    # umount. Our device still detaches; the point is named, with
    # what stands there now.
    fake = _Fake(monkeypatch, _two_points())

    def swap(command: list[str]) -> object:
        fake.commands.append(command)
        if command[2].endswith("umount"):
            fake.mounts = [sw._Mount(shorter, "/dev/loop99")]
        else:
            fake.devices = {}
        return sw._Done(0, "")

    monkeypatch.setattr(sw, "_run_command", swap)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert [c[-1] for c in fake.commands] == [POINT, "/dev/loop1"]
    assert document["released"] == 1 and document["ok"] is True
    skipped = [line for line in lines(document)
               if "weren't unmounted by this sweep" in line]
    assert len(skipped) == 1, lines(document)
    assert shorter in skipped[0] and "/dev/loop99" in skipped[0]
    assert "1 planned copy(ies)" in skipped[0]
    assert log.read_text().splitlines() == lines(document)

    # Somebody simply removes the second copy during the child, and
    # the normal control beside it: a point this sweep did unmount
    # gets no such line, however the loop re-reads it afterwards.
    for removed in (True, False):
        fake = _Fake(monkeypatch, _two_points())
        if removed:
            def clear(command: list[str], fake: _Fake = fake) -> object:
                fake.commands.append(command)
                if command[2].endswith("umount"):
                    fake.mounts = []
                else:
                    fake.devices = {}
                return sw._Done(0, "")

            monkeypatch.setattr(sw, "_run_command", clear)
        else:
            monkeypatch.setattr(sw, "_run_command", fake._run)
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
        document = _document(capfd.readouterr().out)
        skipped = [line for line in lines(document)
                   if "weren't unmounted by this sweep" in line]
        if removed:
            assert len(skipped) == 1 and shorter in skipped[0]
            assert "no mount" in skipped[0]
            assert [c[-1] for c in fake.commands] == [POINT, "/dev/loop1"]
        else:
            assert skipped == [], lines(document)
            assert len(fake.commands) == 3

    # One copy of a stacked pair is already gone, so the point is
    # explained copy by copy rather than as a whole, and a second
    # copy that vanishes during our own umount is one more than that
    # command can have taken.
    for during in (False, True):
        fake = _Fake(monkeypatch, _verdicts(
            device=_device(points=[POINT, POINT])))
        if during:
            def both(command: list[str], fake: _Fake = fake) -> object:
                fake.commands.append(command)
                if command[2].endswith("umount"):
                    fake.mounts = []
                else:
                    fake.devices = {}
                return sw._Done(0, "")

            monkeypatch.setattr(sw, "_run_command", both)
        else:
            fake.mounts = [sw._Mount(POINT, "/dev/loop1")]
            monkeypatch.setattr(sw, "_run_command", fake._run)
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
        document = _document(capfd.readouterr().out)
        skipped = [line for line in lines(document)
                   if "weren't unmounted by this sweep" in line]
        assert len(skipped) == 1, lines(document)
        assert "1 planned copy(ies)" in skipped[0] and POINT in skipped[0]
        assert ("no mount" in skipped[0]) is during
        if not during:
            assert "1 mount(s) from /dev/loop1" in skipped[0]
        assert [c[2] for c in fake.commands] == [
            "/usr/bin/umount", "/usr/bin/losetup"]

    # The whole device is gone before the release, over a point a
    # stranger now holds: the device-level skip doesn't swallow the
    # points the plan showed.
    fake = _Fake(monkeypatch, _two_points())
    fake.devices = {}
    fake.mounts = [sw._Mount(shorter, "/dev/loop99")]
    monkeypatch.setattr(sw, "_run_command", fake._run)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert document["released"] == 0 and document["skipped"] == 1
    skipped = [line for line in lines(document)
               if "weren't unmounted by this sweep" in line]
    assert len(skipped) == 2, lines(document)
    assert any(shorter in line and "/dev/loop99" in line for line in skipped)
    assert any(POINT in line and "no mount" in line for line in skipped)
    assert "already gone" in str(lines(document))
    assert fake.commands == []

    # And the same gap one step earlier, where the recheck's fresh
    # verdict is a subset of the plan. The sweep still only commands
    # what the recheck proved, but the plan's other point gets its
    # line and a fresh look at what stands there.
    fake = _Fake(monkeypatch, _two_points())
    fake.fresh["/dev/loop1"] = _classify(
        {"/dev/loop1": _device(points=[POINT])}, ages={DEAD: 7200.0})[0]
    fake.mounts = [sw._Mount(POINT, "/dev/loop1"),
                   sw._Mount(shorter, "/dev/loop99")]
    monkeypatch.setattr(sw, "_run_command", fake._run)
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 0
    document = _document(capfd.readouterr().out)
    assert document["released"] == 1
    skipped = [line for line in lines(document)
               if "weren't unmounted by this sweep" in line]
    assert len(skipped) == 1, lines(document)
    assert shorter in skipped[0] and "/dev/loop99" in skipped[0]
    assert "recheck" in skipped[0]
    assert [c[-1] for c in fake.commands] == [POINT, "/dev/loop1"]
    assert fake.mounts == [sw._Mount(shorter, "/dev/loop99")]


def test_a_changed_backing_file_doesnt_claim_the_number_was_reused(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """Stopping is right in every case; reuse is only one of them.

    A backing file deleted during a child gains the kernel's
    ``(deleted)`` spelling and a renamed one changes path, while the
    sweep hasn't proved anything was detached and reused. The next
    run re-proves a deleted backing file cleanly, so identity doesn't
    widen to accept the suffix either.
    """
    backing = str(_device().backing)  # type: ignore[attr-defined]
    for changed in (f"{backing} (deleted)", f"{DEAD}/renamed.img",
                    "/home/user/live-real-slot.img"):
        fake = _Fake(monkeypatch, _verdicts())

        def swap(command: list[str], fake: _Fake = fake,
                 changed: str = changed) -> object:
            fake.commands.append(command)
            fake.mounts = []
            fake.devices["/dev/loop1"] = _device(backing=changed, points=[])
            return sw._Done(0, "")

        monkeypatch.setattr(sw, "_run_command", swap)
        log = tmp_path / "sweep.log"
        assert sw.main(["--apply", "--log", str(log), "--json"]) == 1
        document = _document(capfd.readouterr().out)
        written = str(document["log_lines"])
        assert changed in written
        assert "identity isn't proven" in written
        assert "was reused" not in written
        assert [c[2] for c in fake.commands] == ["/usr/bin/umount"]


def test_an_interrupt_before_any_child_says_so(
        monkeypatch: pytest.MonkeyPatch, capfd: pytest.CaptureFixture[str],
        tmp_path: Path) -> None:
    """The intent line covers a child that ran. An interrupt in the
    recheck ran none, and saying the log holds one before each child
    was true only vacuously, over an empty file."""
    fake = _Fake(monkeypatch, _verdicts())

    def interrupt(name: str, seconds: float) -> object:
        raise KeyboardInterrupt

    monkeypatch.setattr(sw, "recheck", interrupt)
    log = tmp_path / "sweep.log"
    assert sw.main(["--apply", "--log", str(log), "--json"]) == 130
    document = _document(capfd.readouterr().out)
    assert "no child had started" in str(document["message"])
    assert str(log) in str(document["message"])
    assert log.read_text() == "" and fake.commands == []
