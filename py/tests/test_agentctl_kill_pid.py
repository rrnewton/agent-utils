"""Guarded kill-pid (#1420, #3051): fixtures, and own-spawned children only.

No test signals a process it did not spawn: the process table and unit
list are fixtures, the killer records, and the one real child is this
file's own threaded child, still alive after its refusal. The tables
are the Rust edition's, in the same shape.
"""
from __future__ import annotations

import dataclasses
import fcntl
import hashlib
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

from agentctl import killpid
from agentctl.killpid import (
    KillRefused, ProcessInfo, ProcView, RealKiller, RealProcView,
    RealUnitView, RegistryConfig, UnitInfo, guarded_kill, load_registry_config,
)


class FakeProc:
    """Snapshots in read order; the last one stands."""

    def __init__(self, *snapshots: ProcessInfo | None, descendant: bool = False,
                 events: list[str] | None = None) -> None:
        self._snapshots = snapshots or (None,)
        self._descendant = descendant
        self._events = events
        self.reads = 0

    def host_pid_namespace(self) -> None:
        if self._descendant:
            raise killpid._namespace_refused(
                "kill-pid runs in a descendant PID namespace")

    def process(self, pid: int) -> ProcessInfo | None:
        if self._events is not None:
            self._events.append("proc")
        index = min(self.reads, len(self._snapshots) - 1)
        self.reads += 1
        return self._snapshots[index]


class FakeUnits:
    """A fixed unit list, or the refusal a failed query raises."""

    def __init__(self, units: tuple[UnitInfo, ...] = (),
                 error: KillRefused | None = None,
                 events: list[str] | None = None) -> None:
        self._units, self._error, self._events = units, error, events

    def units(self) -> tuple[UnitInfo, ...]:
        if self._events is not None:
            self._events.append("units")
        if self._error is not None:
            raise self._error
        return self._units


class FakeKiller:
    """Records signals instead of sending them; rechecks like the real one."""

    def __init__(self) -> None:
        self.sent: list[tuple[int, int]] = []

    def send(self, pid: int, signum: int, view: ProcView, expected: ProcessInfo) -> None:
        killpid._recheck(view, pid, expected)
        self.sent.append((pid, signum))


def proc(pid: int, argv: tuple[str, ...], starttime: int, cwd: str | None) -> ProcessInfo:
    raw = b"".join(item.encode() + b"\0" for item in argv)
    comm = argv[0].rsplit("/", 1)[-1] if argv else ""
    return ProcessInfo(
        pid=pid, argv=argv, starttime=starttime, cwd=cwd, cgroup="",
        comm=comm, tgid=pid,
        raw_cmdline_sha256=hashlib.sha256(raw).hexdigest(),
        cwd_bytes=None if cwd is None else os.fsencode(cwd),
        cgroup_sha256=hashlib.sha256(b"").hexdigest(),
        comm_sha256=hashlib.sha256(comm.encode()).hexdigest(),
        executable="/usr/bin/prog",
        executable_sha256=hashlib.sha256(b"/usr/bin/prog").hexdigest())


def unit(name: str, main_pid: int) -> UnitInfo:
    return UnitInfo(name=name, main_pid=main_pid)


@pytest.fixture()
def registry(tmp_path: Path) -> Path:
    path = tmp_path / "team" / ".agentctl"
    path.mkdir(parents=True)
    return path.resolve()


def fresh(tmp_path: Path, name: str) -> Path:
    path = tmp_path / name / "team" / ".agentctl"
    path.mkdir(parents=True)
    return path.resolve()


def kill(registry: Path, view: FakeProc, units: FakeUnits, killer: FakeKiller,
         pid: int, expect: str, start: int) -> object:
    return guarded_kill(
        pid=pid, expect_cmdline=expect, expect_start=start, signal_name="TERM",
        registry=registry, proc=view, unit_view=units, killer=killer,
        self_pid=999_999, now=1_700_000_000.0)


def refused(registry: Path, view: FakeProc, units: FakeUnits, killer: FakeKiller,
            pid: int, expect: str, start: int) -> KillRefused:
    with pytest.raises(KillRefused) as caught:
        kill(registry, view, units, killer, pid, expect, start)
    assert killer.sent == []
    return caught.value


def test_owned_child_is_signalled_and_logged(
        registry: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("AGENTCTL_AGENT", "")
    root = str(registry.parent)
    killer = FakeKiller()
    report = kill(registry, FakeProc(proc(4242, ("sleep", "60"), 111, root)),
                  FakeUnits(), killer, 4242, "sleep 60", 111)
    assert killer.sent == [(4242, int(signal.SIGTERM))]
    record = json.loads((registry / "kill-pid.jsonl").read_text(encoding="utf-8"))
    assert record["schema"] == "agentctl-kill-pid/v2"
    assert record["pid"] == 4242 and record["actor"] == "unknown"
    assert getattr(report, "pid") == 4242
    assert (registry / "kill-pid.jsonl").stat().st_mode & 0o777 == 0o600


def test_refusals_and_lookalikes(registry: Path) -> None:
    root = str(registry.parent)
    thread = dataclasses.replace(proc(4243, ("sleep", "60"), 111, root), tgid=4242)
    dead = dataclasses.replace(proc(4254, (), 111, None), state="Z", comm="sleep")
    manager = dataclasses.replace(
        proc(4255, ("renamed-init",), 111, root),
        cgroup="0::/user.slice/user-1001.slice/user@1001.service/init.scope\n")
    manager = dataclasses.replace(
        manager, cgroup_sha256=hashlib.sha256(manager.cgroup.encode()).hexdigest())
    cases = [
        (proc(4242, ("/usr/lib/systemd/systemd", "--user"), 111, root), (),
         "systemd --user", 111, "user-manager"),
        (thread, (unit("foreign.service", 4242),), "sleep 60", 111, "not-a-process"),
        (dataclasses.replace(thread, pid=4253, tgid=4252), (), "sleep 60", 111, "not-a-process"),
        (dead, (), "sleep", 111, "dead-process"),
        (manager, (), "renamed-init", 111, "user-manager"),
        (proc(4244, ("herdr", "server"), 111, root), (), "herdr server", 111, "herdr-server"),
        (proc(4245, ("sleep", "60"), 111, root), (unit("other.service", 4245),),
         "sleep 60", 111, "foreign-unit-main-pid"),
        (proc(4246, ("sleep", "60"), 111, "/elsewhere/team/.agentctl/agents/x"), (),
         "sleep 60", 111, "other-team"),
        (proc(4247, ("sleep", "60"), 111, "/tmp"), (), "sleep 60", 111, "not-owned"),
        (proc(4248, ("sleep", "60"), 111, root), (), "sleep 60", 999, "starttime-mismatch"),
        (proc(4249, ("sleep", "60"), 111, root), (), "other", 111, "cmdline-mismatch"),
    ]
    for info, units, expect, start, reason in cases:
        error = refused(registry, FakeProc(info), FakeUnits(units), FakeKiller(),
                        info.pid, expect, start)
        assert error.reason == reason, info.pid
    child = dataclasses.replace(
        proc(4260, ("sleep", "60"), 111, root),
        cgroup="0::/user.slice/user@1000.service/app.slice/foreign.service\n")
    child = dataclasses.replace(
        child, cgroup_sha256=hashlib.sha256(child.cgroup.encode()).hexdigest())
    # A cgroup line ends at a newline and nowhere else: a Unicode line
    # or paragraph separator or a carriage return is part of the last
    # component, in this edition and the Rust one, so none of these is
    # the manager's init.scope.
    lookalike_cgroups = [
        dataclasses.replace(
            proc(4261 + index, ("sleep", "60"), 111, root),
            cgroup=f"0::/user.slice/user@1000.service/init.scope{glyph}x\n")
        for index, glyph in enumerate(("\u2028", "\u2029"))]
    lookalike_cgroups.append(dataclasses.replace(
        proc(4263, ("sleep", "60"), 111, root),
        cgroup="0::/user.slice/user@1000.service/init.scope\r\n"))
    for info, expect in [
            (proc(4256, ("grep", "systemd --user", "x"), 111, root), "grep"),
            (proc(4257, ("systemd", "--test", "--user"), 111, root), "systemd"),
            (proc(4258, ("herdr", "pane", "run", "server"), 111, root), "herdr pane"),
            (child, "sleep 60"),
            *((info, "sleep 60") for info in lookalike_cgroups)]:
        killer = FakeKiller()
        kill(registry, FakeProc(info), FakeUnits((unit("foreign.service", 4000),)),
             killer, info.pid, expect, 111)
        assert len(killer.sent) == 1


def test_missing_protected_namespace_and_units(registry: Path) -> None:
    root = str(registry.parent)
    assert refused(registry, FakeProc(), FakeUnits(), FakeKiller(),
                   4242, "sleep", 1).reason == "no-such-process"
    for pid in (0, 1, 999_999, 2_147_483_648, 1 << 64):
        error = refused(registry, FakeProc(proc(pid, ("sleep",), 111, root)),
                        FakeUnits(), FakeKiller(), pid, "sleep", 111)
        assert error.reason == "protected-pid", pid
    error = refused(
        registry, FakeProc(proc(4242, ("sleep",), 111, root), descendant=True),
        FakeUnits(), FakeKiller(), 4242, "sleep", 111)
    assert error.reason == "pid-namespace" and "team act" in error.detail
    error = refused(
        registry, FakeProc(proc(4242, ("sleep",), 111, root)),
        FakeUnits(error=killpid._units_unproved("systemctl exited with 1")),
        FakeKiller(), 4242, "sleep", 111)
    assert error.reason == "units-unproved"


def test_order_and_every_identity_fact(registry: Path) -> None:
    root = str(registry.parent)
    events: list[str] = []
    view = FakeProc(proc(4242, ("sleep", "60"), 111, "/elsewhere"),
                    proc(4242, ("sleep", "60"), 111, root), events=events)
    kill(registry, view, FakeUnits(events=events), FakeKiller(), 4242, "sleep", 111)
    assert events == ["proc", "units", "proc", "proc"]
    moved = FakeProc(proc(4242, ("sleep", "60"), 111, root),
                     proc(4242, ("sleep", "60"), 111, "/elsewhere"))
    assert refused(registry, moved, FakeUnits(), FakeKiller(),
                   4242, "sleep", 111).reason == "not-owned"

    before = proc(4242, ("a b", "c"), 111, root)
    boundary = dataclasses.replace(
        proc(4242, ("a", "b c"), 111, root), comm=before.comm)
    cgroup = dataclasses.replace(before, cgroup="0::/foreign.service\n")
    changes = [
        dataclasses.replace(before, cwd="/elsewhere"),
        dataclasses.replace(
            cgroup, cgroup_sha256=hashlib.sha256(cgroup.cgroup.encode()).hexdigest()),
        dataclasses.replace(before, executable="/usr/bin/other"),
        dataclasses.replace(before, comm="other"),
        boundary,
        dataclasses.replace(
            before, raw_cmdline_sha256=hashlib.sha256(b"a b\0\0c\0").hexdigest()),
        dataclasses.replace(before, starttime=222),
        dataclasses.replace(before, cwd=None, cwd_unreadable=True),
        dataclasses.replace(before, executable=None, executable_unreadable=True),
    ]
    for after in changes:
        error = refused(registry, FakeProc(before, before, after), FakeUnits(),
                        FakeKiller(), 4242, "a b c", 111)
        assert error.reason == "changed-before-signal"
    killer = FakeKiller()
    kill(registry, FakeProc(before, before, dataclasses.replace(before, state="R")),
         FakeUnits(), killer, 4242, "a b c", 111)
    assert len(killer.sent) == 1  # state alone is not identity


def test_config_facts(tmp_path: Path) -> None:
    registry = fresh(tmp_path, "valid")
    (registry / "restore.json").write_text(
        '{"schema":"agentctl-restore/v1","early_units":["early.service"],'
        '"units":["late.service"],"coordinator":7,"future":{"x":1}}', encoding="utf-8")
    for name in ("early.service", "late.service"):
        killer = FakeKiller()
        kill(registry, FakeProc(proc(4242, ("agentctl", "chat"), 111, "/elsewhere")),
             FakeUnits((unit(name, 4242),)), killer, 4242, "agentctl", 111)
        assert len(killer.sent) == 1
    registry = fresh(tmp_path, "stray")
    (registry / "restore.json").write_text(
        '{"schema":"agentctl-restore/v1","bridges":["foreign.service"]}', encoding="utf-8")
    (registry / "watch.json").write_text(
        '{"schema":"agentctl-watch/v1","units":["foreign.service"],'
        '"early_units":["foreign.service"]}', encoding="utf-8")
    error = refused(registry, FakeProc(proc(4242, ("sleep",), 111, "/elsewhere")),
                    FakeUnits((unit("foreign.service", 4242),)), FakeKiller(),
                    4242, "sleep", 111)
    assert error.reason == "foreign-unit-main-pid"
    for index, (name, text) in enumerate([
            ("restore.json", '{"schema":"agentctl-restore/v1","units":["h.service"],'
             '"herdr_unit":"h.service"}'),
            ("watch.json", '{"schema":"agentctl-watch/v1","herdr_unit":"h.service"}')]):
        registry = fresh(tmp_path, f"herdr{index}")
        if name == "watch.json":
            (registry / "restore.json").write_text(
                '{"schema":"agentctl-restore/v1","units":["h.service"]}', encoding="utf-8")
        (registry / name).write_text(text, encoding="utf-8")
        error = refused(
            registry, FakeProc(proc(4242, ("/opt/herdr-1.2", "server"), 111,
                                    str(registry.parent))),
            FakeUnits((unit("h.service", 4242),)), FakeKiller(), 4242, "herdr-1.2", 111)
        assert error.reason == "herdr-server", name


def test_damaged_config(tmp_path: Path) -> None:
    schema = '"schema":"agentctl-restore/v1"'
    cases: list[tuple[str | None, str | None]] = [
        ('{"schema":"wrong","units":["a.service"]}', None),
        ('{"units":["a.service"]}', None),
        (f'{{{schema},"units":["a.service"],"units":["b.service"]}}', None),
        (f'{{{schema},"future":{{"x":1,"x":2}}}}', None),
        (f'{{{schema},"units":[7]}}', None),
        (f'{{{schema},"units":["--now"]}}', None),
        (f'{{{schema},"early_units":"a.service"}}', None),
        (f'{{{schema},"herdr_unit":"--now"}}', None),
        (f'{{{schema},"herdr_unit":7}}', None),
        ("[]", None), ("{torn", None),
        (None, '{"schema":"wrong"}'),
        (None, '{"schema":"agentctl-watch/v1","herdr_unit":7}'),
        (f'{{{schema},"herdr_unit":null}}',
         '{"schema":"agentctl-watch/v1","herdr_unit":"h.service"}'),
    ]
    for index, (restore, watch) in enumerate(cases):
        registry = fresh(tmp_path, f"bad{index}")
        if restore is not None:
            (registry / "restore.json").write_text(restore, encoding="utf-8")
        if watch is not None:
            (registry / "watch.json").write_text(watch, encoding="utf-8")
        error = refused(
            registry, FakeProc(proc(4242, ("sleep",), 111, str(registry.parent))),
            FakeUnits(), FakeKiller(), 4242, "sleep", 111)
        assert error.reason == "config-unproved", index
        assert "restore.json" in error.detail or "watch.json" in error.detail
    for index, shape in enumerate(("fifo", "directory", "dangling", "oversize")):
        registry = fresh(tmp_path, f"shape{index}")
        path = registry / "restore.json"
        if shape == "fifo":
            os.mkfifo(path)
        elif shape == "directory":
            path.mkdir()
        elif shape == "dangling":
            path.symlink_to(registry / "gone")
        else:
            path.write_bytes(b" " * (killpid._MAX_CONFIG_BYTES + 1))
        with pytest.raises(KillRefused) as caught:
            load_registry_config(registry)
        assert caught.value.reason == "config-unproved", shape
    registry = fresh(tmp_path, "empty")
    assert load_registry_config(registry) == RegistryConfig()
    (registry / "restore.json").write_text(
        '{"schema":"agentctl-restore/v1","herdr_unit":null}', encoding="utf-8")
    assert load_registry_config(registry).herdr_unit is None


def test_nested_deleted_and_registry(tmp_path: Path, registry: Path) -> None:
    root = str(registry.parent)
    for cwd in (root, f"{root}/worktrees/slots/lane", f"{root}/.agentctl/agents/x",
                f"{root} (deleted)", f"{root}/gone (deleted)", f"{root}/plain/sub"):
        killer = FakeKiller()
        kill(registry, FakeProc(proc(4242, ("sleep",), 111, cwd)),
             FakeUnits(), killer, 4242, "sleep", 111)
        assert len(killer.sent) == 1, cwd
    for cwd in (f"{root}/other/worktrees/slots/lane",
                f"{root}/other/.agentctl/agents/x",
                f"{root}/worktrees/slots/lane/.agentctl",
                f"{root}/other/.agentctl (deleted)"):
        error = refused(registry, FakeProc(proc(4242, ("sleep",), 111, cwd)),
                        FakeUnits(), FakeKiller(), 4242, "sleep", 111)
        assert error.reason == "other-team", cwd
    sibling = registry.parent.parent / "team (deleted)"
    sibling.mkdir()
    assert refused(registry, FakeProc(proc(4242, ("sleep",), 111, str(sibling))),
                   FakeUnits(), FakeKiller(), 4242, "sleep", 111).reason == "not-owned"
    (registry.parent / "recreated").write_text("x", encoding="utf-8")
    error = refused(
        registry,
        FakeProc(proc(4242, ("sleep",), 111, f"{root}/recreated/.agentctl (deleted)")),
        FakeUnits(), FakeKiller(), 4242, "sleep", 111)
    assert error.reason == "process-unproved"
    raw_root = os.fsencode(tmp_path) + b"/t\xff"
    raw_registry = Path(os.fsdecode(raw_root)) / ".agentctl"
    raw_registry.mkdir(parents=True)
    sibling_bytes = os.fsencode(tmp_path) + b"/t\xfe"
    info = dataclasses.replace(
        proc(4242, ("sleep",), 111, sibling_bytes.decode("utf-8", errors="replace")),
        cwd_bytes=sibling_bytes)
    assert refused(raw_registry, FakeProc(info), FakeUnits(), FakeKiller(),
                   4242, "sleep", 111).reason == "not-owned"
    kill(raw_registry, FakeProc(dataclasses.replace(info, cwd_bytes=raw_root)),
         FakeUnits(), FakeKiller(), 4242, "sleep", 111)
    info = dataclasses.replace(proc(4242, ("sleep",), 111, None), cwd_unreadable=True)
    assert refused(registry, FakeProc(info), FakeUnits(), FakeKiller(),
                   4242, "sleep", 111).reason == "process-unproved"
    a_file = tmp_path / "a-file"
    a_file.write_text("x", encoding="utf-8")
    for bad in (a_file, tmp_path / "missing", Path("/"), Path("/usr")):
        error = refused(bad, FakeProc(proc(4242, ("sleep",), 111, root)),
                        FakeUnits(), FakeKiller(), 4242, "sleep", 111)
        assert error.reason == "registry-unproved", bad
    link = tmp_path / "link"
    link.symlink_to(registry)
    report = kill(link, FakeProc(proc(4242, ("sleep",), 111, root)),
                  FakeUnits(), FakeKiller(), 4242, "sleep", 111)
    assert getattr(report, "log_path") == registry / "kill-pid.jsonl"


def test_unit_list_parses_whole_or_refuses() -> None:
    assert killpid._parse_units(b"") == ()
    assert killpid._parse_units(
        b"Id=a.service\nMainPID=4242\nFuture=x y\n\nMainPID=0\nId=user@1000.service\n"
    ) == (unit("a.service", 4242), unit("user@1000.service", 0))
    # Only a newline ends a line, as in Rust: Unicode separators inside
    # a value are value bytes, never a second line.
    assert killpid._parse_units(
        "Id=a.service\nMainPID=4242\nFuture=x\u2028y\u2029z\n".encode()
    ) == (unit("a.service", 4242),)
    large = "".join(f"Id=u{i}.service\nMainPID={i + 10}\n\n" for i in range(4097))
    assert len(killpid._parse_units(large.encode())) == 4097
    past = "".join(f"Id=u{i}.service\nMainPID=0\n\n"
                   for i in range(killpid._MAX_UNITS + 1))
    with pytest.raises(KillRefused):
        killpid._parse_units(past.encode())
    for text in (
            "Id=a.service\nMainPID=4242x\n", "Id=a.service\n", "MainPID=4242\n",
            "Id=a.service\nId=b.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1\nMainPID=2\n",
            "Id=a.service\nFuture=1\nFuture=2\nMainPID=1\n",
            "Id=a.service\nMainPID=1\n\nId=a.service\nMainPID=2\n",
            "Id=a.service\nMainPID=1\n\nId=b.service\nMainPID=1\n",
            "garbage\n", "Id=a.service\ngarbage line\nMainPID=1\n",
            "Id=a.service\nMainPID=-4242\n", "Id=a.service\nMainPID=2147483648\n",
            "Id=a.service\nMainPID=99999999999999999999\n",
            "Id=a.service\nMainPID=04242\n", "Id=a.timer\nMainPID=1\n",
            "Id=--now.service\nMainPID=1\n", "Id=.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1", "Id=a.service\r\nMainPID=1\r\n",
            "Id=a.service\u2028MainPID=1\n", "Id=a.service\u2029MainPID=1\n",
            "Id=a.service\nMainPID=1\u2028Future=x\n",
            "Id=a.service\nMainPID=1\u2029Future=x\n",
            "Id =a.service\nMainPID=1\n", "=a.service\nMainPID=1\n",
            "\n", "\n\n", "\nId=a.service\nMainPID=1\n",
            "Id=a.service\nMainPID=1\n\n\nId=b.service\nMainPID=2\n",
            "Id=a.service\nMainPID=" + "1" * 4301 + "\n"):
        with pytest.raises(KillRefused) as caught:
            killpid._parse_units(text.encode())
        assert caught.value.reason == "units-unproved", text
        assert "a.service" not in caught.value.detail
    with pytest.raises(KillRefused):
        killpid._parse_units(b"\xff\n")


def fake_systemctl(directory: Path, body: str) -> Path:
    path = directory / f"systemctl-{len(list(directory.glob('systemctl-*')))}"
    path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
    path.chmod(0o755)
    return path


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="pinned supervisor")
def test_unit_query_bounded_and_seams(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    def view(body: str, timeout: float = 5.0) -> RealUnitView:
        return RealUnitView(str(fake_systemctl(tmp_path, body)), timeout=timeout)

    assert view("printf 'Id=a.service\\nMainPID=4242\\n'").units() == (
        unit("a.service", 4242),)
    with pytest.raises(KillRefused) as caught:
        RealUnitView(str(tmp_path / "nope"), timeout=5.0).units()
    assert caught.value.reason == "units-unproved"
    for body in ("printf 'SENTINEL bus down\\n' >&2; exit 1", "kill -TERM $$",
                 "printf '\\377\\n'", "printf 'Id=a.service\\nMainPID=4242x\\n'",
                 "head -c 8388609 /dev/zero | tr '\\0' x",
                 "head -c 65537 /dev/zero | tr '\\0' x >&2"):
        with pytest.raises(KillRefused) as caught:
            view(body).units()
        assert caught.value.reason == "units-unproved", body
        assert "SENTINEL" not in caught.value.detail
    for body in ("sleep 5", "sleep 5 & exit 0", "sleep 5 >&2 & exit 0"):
        started = time.monotonic()
        with pytest.raises(KillRefused) as caught:
            view(body, timeout=1.0).units()
        assert caught.value.reason == "units-unproved", body
        assert time.monotonic() - started < 4, body
    # The group ends on a valid answer, on a deadline and past a cap,
    # descendants that closed both pipes and descendants holding one
    # included.
    marker = tmp_path / "survivor-valid"
    started = time.monotonic()
    assert view(f"(sleep 2; touch {marker}) >/dev/null 2>&1 & "
                "printf 'Id=a.service\\nMainPID=7\\n'").units() == (
        unit("a.service", 7),)
    time.sleep(max(0.0, 2.4 - (time.monotonic() - started)))
    assert not marker.exists()
    for name, body, timeout in (
            ("deadline", "(sleep 2; touch {marker}) & exit 0", 1.0),
            ("cap", "(sleep 2; touch {marker}) & "
             "head -c 65537 /dev/zero | tr '\\0' x >&2", 5.0)):
        marker = tmp_path / f"survivor-{name}"
        started = time.monotonic()
        with pytest.raises(KillRefused) as caught:
            view(body.format(marker=marker), timeout=timeout).units()
        assert caught.value.reason == "units-unproved", name
        time.sleep(max(0.0, 2.4 - (time.monotonic() - started)))
        assert not marker.exists(), name
    # A competing process-wide reaper in this process cannot reap the
    # query leader, because the trusted supervisor is its only waiter.
    # The leader therefore stays unreaped, pinning its group number,
    # while a descendant holds stdout to the deadline; ending the group
    # can neither miss the descendant nor reach a reused group.
    leader_file = tmp_path / "query-leader"
    marker = tmp_path / "survivor-reaper"
    stopped = threading.Event()
    reaped: list[int] = []

    def reaper() -> None:
        while not stopped.is_set():
            try:
                while True:
                    pid, _status = os.waitpid(-1, os.WNOHANG)
                    if not pid:
                        break
                    reaped.append(pid)
            except ChildProcessError:
                pass
            stopped.wait(0.005)

    thread = threading.Thread(target=reaper)
    thread.start()
    started = time.monotonic()
    try:
        with pytest.raises(KillRefused) as caught:
            view(f"printf '%s %s' \"$$\" \"$PPID\" > {leader_file}; "
                 f"(sleep 2; touch {marker}) & exit 0", timeout=1.0).units()
    finally:
        stopped.set()
        thread.join(timeout=5)
    assert caught.value.reason == "units-unproved"
    leader, parent = (int(item) for item in leader_file.read_text(
        encoding="utf-8").split())
    assert parent != os.getpid(), "the supervisor, not this process, waits for the query"
    assert leader not in reaped
    time.sleep(max(0.0, 2.4 - (time.monotonic() - started)))
    assert not marker.exists()
    # An interrupt here closes the supervisor's lifeline, and the
    # supervisor ends the group it alone can reap before it exits. The
    # session guard's cleanup handler would re-raise SIGINT as death,
    # so the production default handler stands for this case.
    ready = tmp_path / "interrupt-ready"
    marker = tmp_path / "interrupted"
    stopped = threading.Event()

    def interrupt() -> None:
        while not stopped.is_set():
            if ready.exists():
                os.kill(os.getpid(), signal.SIGINT)
                return
            stopped.wait(0.01)

    thread = threading.Thread(target=interrupt)
    previous = signal.signal(signal.SIGINT, signal.default_int_handler)
    thread.start()
    started = time.monotonic()
    try:
        with pytest.raises(KeyboardInterrupt):
            view(f"(sleep 2; touch {marker}) & touch {ready}; sleep 10",
                 timeout=10.0).units()
    finally:
        stopped.set()
        thread.join(timeout=5)
        signal.signal(signal.SIGINT, previous)
    time.sleep(max(0.0, 2.4 - (time.monotonic() - started)))
    assert not marker.exists()
    # A group kill that does not end the leader, as a D-state leader
    # does not end, is a bounded refusal naming the uncertain cleanup,
    # never an unbounded wait on the success path or any other.
    child = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(30)"],
        start_new_session=True)

    def no_kill(_pgid: int, _signum: int) -> None:
        return None

    try:
        monkeypatch.setattr(os, "killpg", no_kill)
        started = time.monotonic()
        with pytest.raises(KillRefused) as caught:
            killpid._end_child(child, timeout=0.2)
        assert caught.value.reason == "units-unproved"
        assert "cleanup is uncertain" in caught.value.detail
        assert time.monotonic() - started < 2
    finally:
        monkeypatch.undo()
        child.kill()
        child.wait(timeout=5)
    # A child that could vanish without a status refuses before it exists.
    previous = signal.signal(signal.SIGCHLD, signal.SIG_IGN)
    try:
        with pytest.raises(KillRefused) as caught:
            view("exit 1").units()
    finally:
        signal.signal(signal.SIGCHLD, previous)
    assert caught.value.reason == "units-unproved"
    # The seam the Rust edition and tab gardening already use.
    fake = fake_systemctl(tmp_path, "printf 'Id=seam.service\\nMainPID=7\\n'")
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(fake))
    monkeypatch.setenv("AGENTCTL_TEST_HARNESS", "1")
    assert RealUnitView(timeout=5.0).units() == (unit("seam.service", 7),)
    monkeypatch.delenv("AGENTCTL_SYSTEMCTL")
    with pytest.raises(KillRefused) as caught:
        RealUnitView(timeout=5.0).units()
    assert caught.value.reason == "units-unproved"


def test_log_before_signal(tmp_path: Path) -> None:
    for index, shape in enumerate(
            ("directory", "fifo", "link", "hard-link", "full", "sealed")):
        registry = fresh(tmp_path, f"log{index}")
        log = registry / "kill-pid.jsonl"
        victim = tmp_path / f"victim{index}"
        victim.write_text("keep\n", encoding="utf-8")
        if shape == "directory":
            log.mkdir()
        elif shape == "fifo":
            os.mkfifo(log)
        elif shape == "link":
            log.symlink_to(victim)
        elif shape == "hard-link":
            os.link(victim, log)
        elif shape == "full":
            log.symlink_to("/dev/full")
        else:
            log.write_text("", encoding="utf-8")
            log.chmod(0o400)
            if os.geteuid() == 0:
                continue
        error = refused(
            registry, FakeProc(proc(4242, ("sleep",), 111, str(registry.parent))),
            FakeUnits(), FakeKiller(), 4242, "sleep", 111)
        assert error.reason == "log-unproved", shape
        assert victim.read_text(encoding="utf-8") == "keep\n", shape
    if os.geteuid() != 0:
        registry = fresh(tmp_path, "readonly")
        registry.chmod(0o555)
        try:
            error = refused(
                registry, FakeProc(proc(4242, ("sleep",), 111, str(registry.parent))),
                FakeUnits(), FakeKiller(), 4242, "sleep", 111)
        finally:
            registry.chmod(0o755)
        assert error.reason == "log-unproved"
    registry = fresh(tmp_path, "torn")
    log = registry / "kill-pid.jsonl"
    log.write_text('{"torn":', encoding="utf-8")
    log.chmod(0o644)
    before = proc(4242, ("sleep", "60"), 111, str(registry.parent))
    after = dataclasses.replace(before, cwd="/elsewhere")
    assert refused(registry, FakeProc(before, before, after), FakeUnits(),
                   FakeKiller(), 4242, "sleep", 111).reason == "changed-before-signal"
    assert log.read_text(encoding="utf-8") == '{"torn":'
    kill(registry, FakeProc(before), FakeUnits(), FakeKiller(), 4242, "sleep", 111)
    lines = log.read_text(encoding="utf-8").splitlines()
    assert lines[0] == '{"torn":' and json.loads(lines[1])["pid"] == 4242
    assert log.stat().st_mode & 0o777 == 0o600


def test_log_full_late_failure_and_lock(
        tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    held = bytearray()

    def short(_descriptor: int, raw: bytes) -> int:
        held.extend(raw[:1])
        return 1

    killpid._write_all(0, b"one whole line\n", write=short)
    assert bytes(held) == b"one whole line\n"

    registry = fresh(tmp_path, "sync")
    killer = FakeKiller()

    def full(_descriptor: int) -> None:
        raise OSError(28, "full")

    monkeypatch.setattr(os, "fsync", full)
    with pytest.raises(KillRefused) as caught:
        kill(registry, FakeProc(proc(4242, ("sleep",), 111, str(registry.parent))),
             FakeUnits(), killer, 4242, "sleep", 111)
    monkeypatch.undo()
    assert caught.value.reason == "log-failed"
    assert "the signal was sent" in caught.value.detail
    assert len(killer.sent) == 1

    registry = fresh(tmp_path, "lock")
    log = registry / "kill-pid.jsonl"
    log.write_text("", encoding="utf-8")
    holder = os.open(log, os.O_RDWR | os.O_APPEND)
    fcntl.flock(holder, fcntl.LOCK_EX)
    killer = FakeKiller()
    outcome: list[object] = []
    thread = threading.Thread(target=lambda: outcome.append(kill(
        registry, FakeProc(proc(4242, ("sleep",), 111, str(registry.parent))),
        FakeUnits(), killer, 4242, "sleep", 111)))
    thread.start()
    time.sleep(0.2)
    assert killer.sent == [] and thread.is_alive()
    fcntl.flock(holder, fcntl.LOCK_UN)
    os.close(holder)
    thread.join(timeout=5)
    assert not thread.is_alive() and len(killer.sent) == 1 and outcome


def proc_fixture(root: Path, pid: int, tgid: int, state: str, cmdline: bytes) -> Path:
    base = root / str(pid)
    base.mkdir(parents=True)
    (base / "stat").write_text(
        f"{pid} (sleep) {state} {' '.join(['1'] * 18)} 111\n", encoding="utf-8")
    (base / "status").write_text(
        f"Name:\tsleep\nTgid:\t{tgid}\nPid:\t{pid}\n", encoding="utf-8")
    (base / "cmdline").write_bytes(cmdline)
    (base / "cgroup").write_text("0::/team.scope\n", encoding="utf-8")
    (base / "cwd").symlink_to(root)
    (base / "exe").symlink_to("/usr/bin/sleep")
    return base


def test_real_proc_and_namespace(tmp_path: Path) -> None:
    view = RealProcView(str(tmp_path))
    assert view.process(4242) is None
    base = proc_fixture(tmp_path, 4243, 4243, "S", b"sleep\0\0" + b"60\0")
    first = view.process(4243)
    assert first is not None and first.tgid == 4243
    assert first.argv == ("sleep", "60") and first.executable == "/usr/bin/sleep"
    (base / "cmdline").write_bytes(b"sleep\0" + b"60\0")
    plain = view.process(4243)
    assert plain is not None and plain.argv == first.argv
    assert plain.raw_cmdline_sha256 != first.raw_cmdline_sha256
    (base / "cgroup").write_bytes(b"0::/\xff.scope\n")
    info = view.process(4243)
    assert info is not None and info.cgroup_lossy
    (base / "cgroup").write_text("0::/team.scope\n", encoding="utf-8")
    (base / "cwd").unlink()
    (base / "cwd").write_text("x", encoding="utf-8")
    (base / "exe").unlink()
    info = view.process(4243)
    assert info is not None and info.cwd_unreadable and info.cwd is None
    assert not info.executable_unreadable and info.executable is None
    base = proc_fixture(tmp_path, 4245, 4245, "S", b"a" * 300_000)
    info = view.process(4245)
    assert info is not None and len(info.argv[0]) == 300_000
    (base / "cmdline").write_bytes(b"a" * killpid._MAX_CMDLINE_BYTES)
    assert view.process(4245) is not None
    (base / "cmdline").write_bytes(b"a" * (killpid._MAX_CMDLINE_BYTES + 1))
    with pytest.raises(KillRefused) as caught:
        view.process(4245)
    assert caught.value.reason == "cmdline-unproved"
    (base / "cmdline").unlink()
    (base / "cmdline").mkdir()
    with pytest.raises(KillRefused) as caught:
        view.process(4245)
    assert caught.value.reason == "cmdline-unproved"
    (base / "status").unlink()
    with pytest.raises(KillRefused) as caught:
        view.process(4245)
    assert caught.value.reason == "process-unproved"
    # A vertical tab is not status whitespace in either edition.
    base = proc_fixture(tmp_path, 4246, 4246, "S", b"sleep\0")
    (base / "status").write_bytes(b"Name:\tsleep\nTgid:\x0b4246\nPid:\t4246\n")
    with pytest.raises(KillRefused) as caught:
        view.process(4246)
    assert caught.value.reason == "process-unproved"
    # A thread and a dead process refuse by name before the command
    # line and every fact after it. The real snapshot is where that
    # order has to hold: a fake snapshot in evaluate cannot prove it.
    # A dead thread is still a thread, as evaluate has it, and a dead
    # process whose status is damaged is still dead, from its stat.
    for index, (thread, state, damage, reason) in enumerate((
            (True, "S", "past-cap", "not-a-process"),
            (True, "S", "unreadable", "not-a-process"),
            (True, "S", "cgroup", "not-a-process"),
            (True, "Z", "unreadable", "not-a-process"),
            (False, "Z", "past-cap", "dead-process"),
            (False, "Z", "unreadable", "dead-process"),
            (False, "Z", "cgroup", "dead-process"),
            (False, "Z", "status", "dead-process"),
            (False, "X", "unreadable", "dead-process"),
            (False, "x", "unreadable", "dead-process"))):
        pid = 4300 + index
        base = proc_fixture(
            tmp_path, pid, pid - 1 if thread else pid, state, b"sleep\0")
        if damage == "past-cap":
            (base / "cmdline").write_bytes(b"a" * (killpid._MAX_CMDLINE_BYTES + 1))
        elif damage == "unreadable":
            (base / "cmdline").unlink()
            (base / "cmdline").mkdir()
        elif damage == "cgroup":
            (base / "cgroup").unlink()
            (base / "cgroup").mkdir()
        else:
            (base / "status").unlink()
        with pytest.raises(KillRefused) as caught:
            view.process(pid)
        assert caught.value.reason == reason, (thread, state, damage)
    if sys.platform.startswith("linux"):
        with pytest.raises(KillRefused):
            view.host_pid_namespace()
        (tmp_path / "self").mkdir()
        for text, host in (("NSpid:\t4242\n", True), ("NSpid:\t4242\t7\n", False),
                           ("Pid:\t7\n", False), ("NSpid:\t0\n", False),
                           ("NSpid:\t7\nNSpid:\t7\n", False)):
            (tmp_path / "self" / "status").write_text(text, encoding="utf-8")
            if host:
                view.host_pid_namespace()
            else:
                with pytest.raises(KillRefused) as caught:
                    view.host_pid_namespace()
                assert caught.value.reason == "pid-namespace", text


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="pidfd")
def test_refused_pidfd_never_falls_back() -> None:
    child = subprocess.Popen(
        [sys.executable, "-c",
         "import os,threading,time; "
         "t=threading.Thread(target=time.sleep,args=(30,),daemon=True); t.start(); "
         "print(os.getpid(),t.native_id,flush=True); time.sleep(30)"],
        stdout=subprocess.PIPE, text=True)
    assert child.stdout is not None
    leader, tid = (int(item) for item in child.stdout.readline().split())
    view = RealProcView()
    try:
        assert tid != leader
        with pytest.raises(KillRefused) as caught:
            view.process(tid)
        assert caught.value.reason == "not-a-process"
        assert f"thread of pid {leader}" in caught.value.detail
        # Directly at the killer, past the guard: pidfd_open refuses a
        # thread, and the bare number would reach the whole child.
        owner = view.process(leader)
        assert owner is not None
        thread = dataclasses.replace(owner, pid=tid, tgid=leader)
        with pytest.raises(KillRefused) as caught:
            RealKiller().send(tid, int(signal.SIGTERM), view, thread)
        assert caught.value.reason == "signal-failed"
        assert "pidfd" in caught.value.detail
        assert view.process(leader) is not None, "the child still runs"
        with pytest.raises(KillRefused) as caught:
            RealKiller().send(2_147_483_647, int(signal.SIGTERM), view,
                              proc(2_147_483_647, ("sleep",), 111, None))
        assert caught.value.reason == "signal-failed"
    finally:
        os.kill(leader, signal.SIGKILL)
        child.kill()
        child.wait(timeout=5)


def test_cli_and_no_command_line(registry: Path) -> None:
    from agentctl.cli import parser
    args = parser().parse_args(
        ["kill-pid", "4242", "--expect-cmdline", "sleep 60", "--expect-start", "111"])
    assert (args.command, args.pid, args.signal_name) == ("kill-pid", 4242, "TERM")
    root = str(registry.parent)
    target = proc(4242, ("sleep", "SENTINEL-private"), 111, root)
    error = refused(registry, FakeProc(target), FakeUnits(), FakeKiller(),
                    4242, "SENTINEL-expected", 111)
    assert error.detail == "pid 4242 (sleep) does not contain the expected command-line text"
    assert not (registry / "kill-pid.jsonl").exists()
    target = proc(4242, ("sleep", "SENTINEL-private-argument"), 111, root)
    report = kill(registry, FakeProc(target), FakeUnits(), FakeKiller(),
                  4242, "sleep", 111)
    assert getattr(report, "cmdline_sha256") == (
        "6f4ed57472ade184efc0e49063419281f0abcf1c3bab7f7d8e9749533b7a23ed")
    log = (registry / "kill-pid.jsonl").read_text(encoding="utf-8")
    assert "SENTINEL" not in log and "cmdline" not in json.loads(log)
