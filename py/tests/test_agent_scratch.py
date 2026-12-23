"""agent-scratch tests: directory backend, injected clock, no root or btrfs.

Kernel enforcement (read-only shell, quota bound) is not claimed here; the
user guide names the gated root proof a human runs on a fresh image.
"""

from __future__ import annotations

import errno
import fcntl
import json
import os
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import replace
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from agent_scratch.backends import DirectoryBackend, HelperBackend
from agent_scratch.cli import install_plan, main
from agent_scratch import backends as backends_module
from agent_scratch import root_proof
from agent_scratch.core import (
    DAY,
    GIB,
    HELPER_VERSION,
    MAX_RENEWALS,
    Config,
    Renewal,
    ScratchError,
    Service,
    check_directory_chain,
    check_file_ancestry,
    load_config,
    loads_json,
    parse_config,
    parse_mountinfo,
    parse_quota,
    parse_ttl,
    proc_in_use,
    renew_reservation,
    reservation_from_json,
    stamp_warnings,
)
from agent_scratch.helper import (
    RootHelper,
    btrfs_argv,
    helper_mode,
    parse_qgroups,
    parse_subvolume_list,
)

NOW = 1_700_000_000
MIB = 1024**2


class Harness:
    def __init__(self, tmp: Path, **overrides: object) -> None:
        mount = tmp / "mount"
        mount.mkdir()
        values: dict[str, object] = {
            "image": tmp / "scratch.btrfs", "mount": mount,
            "budget_bytes": 512 * MIB, "uid": 1000, "state_dir": tmp / "state",
            "coordinator": "coord", "lane_quota_bytes": 256 * MIB,
            "max_lifetime_seconds": 90 * DAY,
        }
        values.update(overrides)
        self.tmp = tmp
        self.config = Config(**values)  # type: ignore[arg-type]
        self.config_path = tmp / "etc" / "config.json"
        self.config_path.parent.mkdir()
        self.proc = tmp / "proc"
        (self.proc / "self").mkdir(parents=True)
        (self.proc / "self" / "mountinfo").write_text("")
        self.backend = DirectoryBackend(self.config)
        self.backend.in_use = lambda _p: []
        self.sent: list[tuple[str, str]] = []
        self.fail_agents: set[str] = set()
        self.busy: set[str] = set()
        self.live: set[str] = set()
        self.service = Service(
            self.config, self.backend, notify=self._notify,
            in_use=lambda p: [f"pid 1 fd {p}"] if p.name in self.busy else [],
            owner_live=lambda a: a in self.live)

    def _notify(self, agent: str, text: str) -> bool:
        if agent in self.fail_agents:
            return False
        self.sent.append((agent, text))
        return True

    def create(self, name: str = "build-a", now: int = NOW, ttl: int = 3 * DAY,
               quota: int = 64 * MIB, lane: str = "lane-a",
               owner: str = "agent-a") -> dict[str, object]:
        return self.service.create(name, "build cache", owner, lane,
                                   "Disposable cache.", ttl, quota, now)

    def helper(self, run: Callable[[Sequence[str]], str] = lambda _a: "",
               proc: Path | None = None) -> RootHelper:
        return RootHelper(self.config, self.config_path, run=run,
                          proc=proc or self.proc)


@pytest.fixture
def h(tmp_path: Path) -> Harness:
    return Harness(tmp_path)


def test_validation_and_config_caps(tmp_path: Path) -> None:
    assert parse_ttl("3d") == 3 * DAY and parse_quota("16GiB") == 16 * GIB
    for bad in ("3", "1h", "31d", "3x"):
        with pytest.raises(ScratchError):
            parse_ttl(bad)
    for bad in ("16", "32MiB", "129GiB"):
        with pytest.raises(ScratchError):
            parse_quota(bad)
    base = {"schema": "agent-scratch-config/v1",
            "image": "/var/lib/agent-scratch/scratch.btrfs",
            "mount": "/mnt/agent-scratch",
            "state_dir": "/s", "budget_bytes": 512 * MIB, "uid": 1000}
    assert parse_config(base).lane_quota_bytes == 128 * GIB
    for patch in ({"max_lifetime_seconds": 91 * DAY}, {"surprise": 1},
                  {"quota_mode": "off"}, {"quota_mode": "full"},
                  {"mount": "relative"}):
        with pytest.raises(ScratchError):
            parse_config({**base, **patch})
    harness = Harness(tmp_path)
    for name in ("Bad", "-x", "x-", "validate", ".hidden", "a" * 49):
        with pytest.raises(ScratchError):
            harness.create(name)
    with pytest.raises(ScratchError):  # multi-line purpose
        harness.service.create("ok", "a\nb", "agent-a", "lane", "x.", DAY, 64 * MIB, NOW)
    with pytest.raises(ScratchError):  # blank-line README
        harness.service.create("ok", "a", "agent-a", "lane", "x.\n\ny.", DAY, 64 * MIB, NOW)
    with pytest.raises(ScratchError):  # missing fields are empty strings here
        harness.service.create("ok", "", "agent-a", "lane", "x.", DAY, 64 * MIB, NOW)


def test_create_order_admission_and_rollback(h: Harness) -> None:
    row = h.create()
    assert row["work"] == str(h.config.mount / "build-a" / "work")
    assert h.backend.calls.index("qgroup_limit work_exists=False") < \
        h.backend.calls.index("work")
    with pytest.raises(ScratchError, match="already exists"):
        h.create()
    h.create("lane-b", quota=192 * MIB)  # lane now exactly at its 256MiB cap
    with pytest.raises(ScratchError, match="lane cap"):
        h.create("lane-c")
    with pytest.raises(ScratchError, match="no overcommit"):
        h.create("big", quota=512 * MIB, lane="other")
    (h.config.mount / "stray").mkdir()
    with pytest.raises(ScratchError, match="unknown bytes"):
        h.create("blocked", lane="other")
    h.backend.qgroups["stray"] = 1
    h.backend.fail_at = "metadata"
    with pytest.raises(ScratchError, match="injected"):
        h.create("rolled", lane="other")
    assert not (h.config.mount / "rolled").exists()
    h.backend.fail_at, h.backend.fail_rollback = "work", True
    with pytest.raises(ScratchError, match="injected"):
        h.create("half", lane="other")
    assert {r["name"]: r["status"] for r in h.service.list_rows(NOW)}["half"] == "incomplete"


def test_list_problems_and_metadata_tamper(h: Harness) -> None:
    h.create()
    h.backend.qgroups.clear()
    (h.config.mount / "foreign.txt").write_text("x")
    bad = h.config.mount / "bad"
    bad.mkdir()
    (bad / "reservation.json").write_text("{nope")
    unowned = h.config.mount / "unowned"
    unowned.mkdir()
    (unowned / "reservation.json").write_text(json.dumps({"owner": ""}))
    rows = {str(r["name"]): r for r in h.service.list_rows(NOW)}
    assert rows["build-a"]["qgroup_bytes"] is None  # unknown, never zero
    assert rows["build-a"]["purpose"] == "build cache"
    assert rows["foreign.txt"]["status"] == "foreign"
    assert rows["bad"]["status"] == "unreadable"
    assert rows["unowned"]["status"] == "unowned"
    meta = h.config.mount / "build-a" / "reservation.json"
    meta.chmod(0o644)
    data = json.loads(meta.read_text())

    def build() -> dict[str, object]:
        return next(r for r in h.service.list_rows(NOW) if r["name"] == "build-a")

    for patch in ({"schema": "agent-scratch-reservation/v2"}, {"extra": 1},
                  {"expires_at": NOW + 91 * DAY}, {"name": "renamed"}):
        meta.write_text(json.dumps({**data, **patch}))
        assert build()["status"] == "unreadable"
    meta.write_text("x" * 70_000)
    assert "64KiB" in str(build()["reason"])


def test_warnings_thresholds_fallback_and_short_grant(h: Harness) -> None:
    h.create()
    rows, clean = h.service.reap(NOW + 2 * DAY - 1, apply=True)
    assert rows[0]["action"] == "live" and clean and not h.sent
    rows, _ = h.service.reap(NOW + 2 * DAY, apply=True)  # 24h left
    assert rows[0]["action"] == "warned" and rows[0]["thresholds"] == [DAY]
    rows, _ = h.service.reap(NOW + 2 * DAY, apply=True)
    assert rows[0]["action"] == "live" and len(h.sent) == 1  # no repeat
    h.fail_agents.add("agent-a")
    rows, _ = h.service.reap(NOW + 3 * DAY - 3600, apply=True)
    assert rows[0]["via"] == "coordinator" and h.sent[-1][0] == "coord"
    h.create("short", now=NOW, ttl=4 * 3600, lane="other")
    rows, _ = h.service.reap(NOW + 3 * 3600, apply=True)
    short = next(r for r in rows if r["name"] == "short")
    assert short["action"] == "warned" and short["thresholds"] == [3600]


def test_undeliverable_stamps_nothing_and_retries(h: Harness) -> None:
    h.create()
    h.fail_agents.update({"agent-a", "coord"})
    rows, clean = h.service.reap(NOW + 2 * DAY, apply=True)
    assert rows[0]["action"] == "problem" and not clean
    h.fail_agents.clear()
    rows, _ = h.service.reap(NOW + 2 * DAY, apply=True)
    assert rows[0]["action"] == "warned"


def test_reap_delete_missed_deferral_blocks_and_dry(h: Harness) -> None:
    h.create("warned")
    h.service.reap(NOW + 2 * DAY, apply=True)
    (h.config.mount / "bad").mkdir()
    rows, clean = h.service.reap(NOW + 3 * DAY, apply=False)
    actions = {str(r["name"]): r["action"] for r in rows}
    assert actions["warned"] == "would_delete" and actions["bad"] == "problem"
    assert not clean and (h.config.mount / "warned").exists()  # dry mutates none
    sent_before = len(h.sent)
    h.service.reap(NOW + 3 * DAY, apply=False)
    assert len(h.sent) == sent_before
    h.backend.qgroups["bad"] = 0
    h.create("unwarned", now=NOW + 3 * DAY, ttl=4 * 3600, lane="fourth")
    rows, _ = h.service.reap(NOW + 3 * DAY + 4 * 3600, apply=True)
    unwarned = next(r for r in rows if r["name"] == "unwarned")
    assert unwarned["action"] == "deferred"
    assert (h.config.mount / "unwarned").exists()
    assert (h.config.mount / "bad").exists()  # problem survives, first-seen named
    assert next(r for r in rows if r["name"] == "bad")["first_seen"] is not None
    rows, _ = h.service.reap(NOW + 4 * DAY + 4 * 3600, apply=True)
    assert next(r for r in rows if r["name"] == "unwarned")["action"] == "deleted"


def test_in_use_and_live_owner_block(h: Harness) -> None:
    h.create()
    h.service.reap(NOW + 2 * DAY, apply=True)
    h.busy.add("build-a")
    rows, clean = h.service.reap(NOW + 3 * DAY, apply=True)
    assert rows[0]["action"] == "deferred" and not clean
    h.busy.clear()
    h.live.add("agent-a")
    rows, _ = h.service.reap(NOW + 3 * DAY, apply=True)
    assert "live" in str(rows[0]["reason"])
    h.live.clear()
    rows, _ = h.service.reap(NOW + 3 * DAY, apply=True)
    assert rows[0]["action"] == "deleted"


def test_renew_release_force(h: Harness) -> None:
    h.create()
    h.service.reap(NOW + 2 * DAY, apply=True)
    row = h.service.renew("build-a", 3 * DAY, "more", NOW + 2 * DAY)
    assert row["expires_at"] == NOW + 5 * DAY and row["renewals"] == 1
    meta = json.loads((h.config.mount / "build-a" / "reservation.json").read_text())
    assert meta["warnings"] == []
    row = h.service.renew("build-a", 3 * DAY, None, NOW + 9 * DAY)  # revive expired
    assert row["expires_at"] == NOW + 12 * DAY
    with pytest.raises(ScratchError, match="cumulative lifetime"):
        h.service.renew("build-a", 30 * DAY, None, NOW + 61 * DAY)
    assert h.service.release("build-a", NOW, yes=False)["action"] == "would_release"
    h.busy.add("build-a")
    with pytest.raises(ScratchError, match="in use"):
        h.service.release("build-a", NOW, yes=True)
    h.busy.clear()
    h.service.release("build-a", NOW, yes=True)
    with pytest.raises(ScratchError, match="does not exist"):
        h.service.renew("build-a", DAY, None, NOW)
    (h.config.mount / "bad").mkdir()
    with pytest.raises(ScratchError, match="never auto-deleted"):
        h.service.release("bad", NOW, yes=True)
    assert main(["release", "bad", "--force", "--yes", "--reason", "human"],
                service=h.service, now=NOW) == 1  # no terminal in tests
    assert h.service.force_release("bad", "inspected", NOW)["action"] == "force_released"
    audit = (h.config.state_dir / "audit.jsonl").read_text()
    assert "force_release" in audit and "inspected" in audit


def test_helper_argv_parsing_and_refusals(h: Harness) -> None:
    assert btrfs_argv("qgroup_limit", "9", "/m/a") == \
        ["btrfs", "qgroup", "limit", "9", "/m/a"]
    assert btrfs_argv("subvolume_delete", "/m/a") == \
        ["btrfs", "subvolume", "delete", "/m/a"]  # no recursive flag
    with pytest.raises(ScratchError):
        btrfs_argv("rm", "-rf", "/")
    assert parse_mountinfo("1 2 0:1 / /m rw - btrfs /dev/loop0 rw\n",
                           Path("/m")) == "btrfs"
    assert parse_qgroups("0/257 123 0\n0/258 9 0\n") == {"257": 123, "258": 9}
    helper = h.helper()
    with pytest.raises(ScratchError, match="unknown helper"):
        helper.handle({"op": "shell", "cmd": "id"}, NOW)
    with pytest.raises(ScratchError, match="fs_uuid"):
        helper.handle({"op": "qgroups"}, NOW)
    h.create()
    data = json.loads((h.config.mount / "build-a" / "reservation.json").read_text())
    with pytest.raises(ScratchError, match="uid"):
        helper.create({**data, "name": "new", "uid": 999}, NOW)
    with pytest.raises(ScratchError, match="helper clock"):
        helper.create({**data, "name": "new"}, NOW + 10_000)


def test_helper_delete_uses_helper_clock(h: Harness,
                                         monkeypatch: pytest.MonkeyPatch) -> None:
    h.create()
    ident = str(h.service.list_rows(NOW)[0]["uuid"])
    h.backend.stamp("build-a", ident, [DAY], NOW + 2 * DAY, "agent-a", "owner")
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        return ""

    helper = h.helper(run=run)
    monkeypatch.setattr(helper, "_verify_mount", lambda: None)
    monkeypatch.setattr(helper, "_subvolume", lambda name: h.config.mount / name)
    with pytest.raises(ScratchError, match="not expired"):
        helper.delete({"name": "build-a", "uuid": ident, "expired_only": True},
                      NOW)  # caller claims in the request cannot move this clock
    with pytest.raises(ScratchError, match="UUID"):
        helper.delete({"name": "build-a", "uuid": "00000000-0000-4000-8000-000000000000",
                       "expired_only": False}, NOW)
    assert helper.delete({"name": "build-a", "uuid": ident,
                          "expired_only": True}, NOW + 3 * DAY) == {"deleted": "build-a"}
    assert calls == [["btrfs", "subvolume", "list", str(h.config.mount)],
                     ["btrfs", "subvolume", "delete",
                      str(h.config.mount / "build-a")]]


def test_helper_client_version_and_proc_evidence(h: Harness, tmp_path: Path) -> None:
    requests: list[dict[str, object]] = []

    def runner(req: dict[str, object], _priv: bool) -> dict[str, object]:
        requests.append(req)
        return {"version": "old"} if req["op"] == "version" else {}

    with pytest.raises(ScratchError, match="version"):
        HelperBackend(h.config, runner).entries()
    unmounted = HelperBackend(replace(h.config, fs_uuid="x"), runner)
    with pytest.raises(ScratchError, match="not a btrfs mount"):
        unmounted.entries()
    proc = tmp_path / "proc"
    (proc / "7" / "fd").mkdir(parents=True)
    target = h.config.mount / "build-a" / "work"
    (proc / "7" / "fd" / "3").symlink_to(target)
    assert proc_in_use(h.config.mount / "build-a", proc)
    (proc / "7" / "cwd").symlink_to("/elsewhere")
    assert proc_in_use(tmp_path / "nowhere", proc) == []
    assert proc_in_use(target, tmp_path / "missing") == ["proc-unavailable"]


def test_cli_init_and_json(h: Harness, capsys: pytest.CaptureFixture[str]) -> None:
    assert main(["init", "--print-install"]) == 0
    out = capsys.readouterr().out
    assert "sudoers" in out and "Nothing was installed" in out
    assert main(["create", "build-a", "--purpose", "c", "--owner", "agent-a",
                 "--lane", "lane-a", "--readme", "Cache.", "--quota", "64MiB", "--format", "json"],
                service=h.service, now=NOW) == 0
    assert json.loads(capsys.readouterr().out)["expires_at"] == NOW + 3 * DAY
    assert main(["reap", "--format", "json"], service=h.service,
                now=NOW + 3 * DAY) == 1  # dry, deferred unwarned






def test_force_release_tty_confirmation(h: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    (h.config.mount / "bad").mkdir()
    monkeypatch.setattr(sys.stdin, "isatty", lambda: True)
    monkeypatch.setattr(sys.stderr, "isatty", lambda: True)
    monkeypatch.setattr("builtins.input", lambda: "wrong")
    assert main(["release", "bad", "--force", "--yes", "--reason", "human"],
                service=h.service, now=NOW) == 1
    assert (h.config.mount / "bad").exists()
    monkeypatch.setattr("builtins.input", lambda: "bad")
    assert main(["release", "bad", "--force", "--yes", "--reason", "human"],
                service=h.service, now=NOW) == 0
    assert not (h.config.mount / "bad").exists()


def _mount_row(root: str, point: str, device: str = "0:44") -> str:
    return f"36 25 {device} {root} {point} rw,nosuid,nodev - btrfs /dev/loop0 rw\n"


def test_proc_in_use_every_source(h: Harness) -> None:
    h.create()
    shell = h.config.mount / "build-a"
    proc = h.proc
    (proc / "self" / "mountinfo").write_text(_mount_row("/", str(h.config.mount)))
    for pid, kind in ((10, "fd"), (11, "cwd"), (12, "exe"), (13, "root")):
        (proc / str(pid) / "fd").mkdir(parents=True)
        link = proc / str(pid) / "fd" / "3" if kind == "fd" else proc / str(pid) / kind
        link.symlink_to(shell / "work")
    (proc / "14").mkdir()
    (proc / "14" / "maps").write_text(
        f"1000-2000 r-xp 00000000 0:44 1 {shell}/work/lib.so\n")
    (proc / "15").mkdir()
    (proc / "15" / "mountinfo").write_text(_mount_row("/", f"{shell}/work/mnt"))
    (proc / "16").mkdir()  # a bind seen without the scratch mount itself
    (proc / "16" / "mountinfo").write_text(_mount_row("/build-a/work", "/work"))
    (proc / "17").mkdir()  # sibling and another filesystem do not count
    (proc / "17" / "mountinfo").write_text(
        _mount_row("/build-a2/work", "/other") + _mount_row("/build-a", "/x", "0:99"))
    (proc / "18").mkdir()
    (proc / "18" / "maps").write_text("1000-2000 r-xp 0 0:1 1 /elsewhere/lib.so\n")
    evidence = proc_in_use(shell, proc, strict=True)
    joined = "\n".join(evidence)
    for wanted in ("pid 10 fd 3", "pid 11 cwd", "pid 12 exe", "pid 13 root",
                   "pid 14 maps", "pid 15 mountinfo mount",
                   "pid 16 mountinfo bind /build-a/work"):
        assert wanted in joined, joined
    assert "pid 17" not in joined and "pid 18" not in joined
    (proc / "19").mkdir()
    (proc / "19" / "maps").write_text("x")
    (proc / "19" / "maps").chmod(0)
    assert "unreadable" in "\n".join(proc_in_use(shell, proc, strict=True))
    assert "pid 19" not in "\n".join(proc_in_use(shell, proc))


def _fake_helper(h: Harness, monkeypatch: pytest.MonkeyPatch,
                 run: Callable[[Sequence[str]], str] = lambda _a: "") -> RootHelper:
    helper = h.helper(run=run)
    monkeypatch.setattr(helper, "_verify_mount", lambda: None)
    monkeypatch.setattr(helper, "_subvolume", lambda name: h.config.mount / name)
    return helper


def test_helper_in_use_and_missed_warning(h: Harness,
                                          monkeypatch: pytest.MonkeyPatch) -> None:
    h.create()
    ident = str(h.service.list_rows(NOW)[0]["uuid"])
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        return ""

    helper = _fake_helper(h, monkeypatch, run)
    (h.proc / "7").mkdir()
    (h.proc / "7" / "cwd").symlink_to(h.config.mount / "build-a" / "work")
    with pytest.raises(ScratchError, match="in use"):  # ordinary too
        helper.delete({"name": "build-a", "uuid": ident,
                       "expired_only": False}, NOW + 3 * DAY)
    (h.proc / "7" / "cwd").unlink()
    with pytest.raises(ScratchError, match="without a delivered warning"):
        helper.delete({"name": "build-a", "uuid": ident, "expired_only": True},
                      NOW + 3 * DAY)
    helper.stamp({"name": "build-a", "uuid": ident, "thresholds": [0],
                  "to": "agent-a", "via": "owner"}, NOW + 3 * DAY)
    with pytest.raises(ScratchError, match="deferral"):
        helper.delete({"name": "build-a", "uuid": ident, "expired_only": True},
                      NOW + 3 * DAY + DAY // 2)
    assert not calls  # nothing was deleted on any refusal
    assert helper.delete({"name": "build-a", "uuid": ident,
                          "expired_only": True}, NOW + 4 * DAY) == {"deleted": "build-a"}
    (h.config.mount / "bad").mkdir()
    (h.proc / "7" / "cwd").symlink_to(h.config.mount / "bad")
    with pytest.raises(ScratchError, match="in use"):
        helper.force_delete({"name": "bad", "reason": "inspected"})
    (h.proc / "7" / "cwd").unlink()
    assert helper.force_delete({"name": "bad", "reason": "inspected"})["status"] == "unreadable"


def test_helper_in_use_rescan_before_final_delete(
        h: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    h.create()
    ident = str(h.service.list_rows(NOW)[0]["uuid"])
    (h.proc / "7").mkdir()
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        if list(argv)[2] == "list":  # a process arrives during enumeration
            (h.proc / "7" / "cwd").symlink_to(h.config.mount / "build-a" / "work")
        return ""

    helper = _fake_helper(h, monkeypatch, run)
    with pytest.raises(ScratchError, match="in use"):
        helper.delete({"name": "build-a", "uuid": ident,
                       "expired_only": False}, NOW)
    assert [c[2] for c in calls] == ["list"]  # shell delete never ran


def test_helper_modes_fields_lock_and_audit(h: Harness,
                                            monkeypatch: pytest.MonkeyPatch) -> None:
    h.create()
    ident = str(h.service.list_rows(NOW)[0]["uuid"])
    helper = _fake_helper(h, monkeypatch)
    assert helper_mode([]) == "ordinary" and helper_mode(["force"]) == "force"
    for argv in (["x"], ["force", "x"], ["--force"]):
        with pytest.raises(ScratchError):
            helper_mode(argv)
    cases: list[tuple[dict[str, object], str]] = [
        ({"op": "force_delete", "name": "bad", "reason": "r"}, "ordinary"),
        ({"op": "init"}, "ordinary"), ({"op": "version"}, "force"),
        ({"op": "create", "reservation": {}}, "force"),
        ({"op": "qgroups"}, "force")]
    for req, mode in cases:
        with pytest.raises(ScratchError, match="force mode|passworded"):
            helper.handle(req, NOW, mode)
    bad_requests: list[dict[str, object]] = [
{"op": "delete", "name": "build-a", "uuid": ident,
                 "expired_only": False, "now": NOW},
                {"op": "force_delete", "name": "bad", "reason": "r",
                 "human": True},
                {"op": "renew", "name": "build-a", "uuid": ident,
                 "ttl_seconds": DAY},
                {"op": "version", "extra": 1}]
    for req in bad_requests:
        with pytest.raises(ScratchError, match="fields must be exactly"):
            helper.handle(req, NOW, "force" if req["op"] == "force_delete" else "ordinary")
    with pytest.raises(ScratchError, match="not expired"):
        helper.handle({"op": "delete", "name": "build-a", "uuid": ident,
                       "expired_only": True}, NOW)
    # The root flock blocks a second mutating operation until released.
    lock = h.config_path.parent / "mutation.lock"
    fd = os.open(lock, os.O_RDWR)
    fcntl.flock(fd, fcntl.LOCK_EX)
    done: list[dict[str, object]] = []
    thread = threading.Thread(target=lambda: done.append(helper.handle(
        {"op": "delete", "name": "build-a", "uuid": ident,
         "expired_only": False}, NOW)))
    thread.start()
    time.sleep(0.2)
    assert thread.is_alive() and not done
    fcntl.flock(fd, fcntl.LOCK_UN)
    os.close(fd)
    thread.join(5)
    assert done == [{"deleted": "build-a"}]
    rows = [json.loads(line) for line in
            (h.config_path.parent / "audit.jsonl").read_text().splitlines()]
    # Five mode refusals audited attempt+refused, wrong fields unaudited,
    # then the refused and successful deletes.
    assert [r["phase"] for r in rows] == \
        ["attempt", "refused"] * 6 + ["attempt", "ok"]
    assert [(r["op"], r["mode"]) for r in rows[::2]] == [
        ("force_delete", "ordinary"), ("init", "ordinary"),
        ("version", "force"), ("create", "force"), ("qgroups", "force"),
        ("delete", "ordinary"), ("delete", "ordinary")]
    assert all(r["uid"] == 1000 for r in rows)
    assert lock.stat().st_mode & 0o777 == 0o600
    assert (h.config_path.parent / "audit.jsonl").stat().st_mode & 0o777 == 0o600


def test_sudo_split_and_request_shape(h: Harness,
                                      monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[dict[str, object], bool]] = []

    def runner(req: dict[str, object], privileged: bool) -> dict[str, object]:
        seen.append((req, privileged))
        return {"version": HELPER_VERSION} if req["op"] == "version" else {}

    backend = HelperBackend(h.config, runner)
    backend.delete("build-a", "u", NOW, expired_only=False)
    backend.force_delete("bad", "inspected")
    backend.init_image()
    assert [(r["op"], p) for r, p in seen] == [
        ("version", False), ("delete", False),
        ("force_delete", True), ("init", True)]
    assert all("now" not in r and "human" not in r for r, _ in seen)
    installed = h.tmp / "agent-scratch-helper"
    installed.write_text("#!/bin/sh\n")
    installed.chmod(0o755)
    monkeypatch.setattr(backends_module, "HELPER_PATH", installed)
    argv_seen: list[list[str]] = []

    def fake_run(argv: Sequence[str], **_kwargs: object) \
            -> subprocess.CompletedProcess[str]:
        argv_seen.append(list(argv))
        return subprocess.CompletedProcess(list(argv), 0, "{}", "")

    monkeypatch.setattr(subprocess, "run", fake_run)
    client = HelperBackend(h.config)
    client._sudo({"op": "version"})
    client._sudo({"op": "init"}, True)
    assert argv_seen == [["/usr/bin/sudo", "-n", str(installed)],
                         ["/usr/bin/sudo", str(installed), "force"]]


def test_renew_stamp_roundtrip_caps_and_recursion(h: Harness) -> None:
    h.create()
    data = json.loads((h.config.mount / "build-a" / "reservation.json").read_text())
    r = reservation_from_json(data, "build-a")
    due = r.expires_at - DAY  # 24h threshold due, 1h not yet
    calls_to_refuse: list[Callable[[], object]] = [
            lambda: stamp_warnings(r, [DAY], due, "other", "owner"),
            lambda: stamp_warnings(r, [DAY], due, "other", "coordinator",
                                   coordinator="coord"),
            lambda: stamp_warnings(r, [DAY], due, "coord", "bogus"),
            lambda: stamp_warnings(r, [123], due, "agent-a", "owner"),
            lambda: stamp_warnings(r, [], due, "agent-a", "owner"),
            # Due window: early, not-yet-due 1h, and at expiry.
            lambda: stamp_warnings(r, [DAY], due - 1, "agent-a", "owner"),
            lambda: stamp_warnings(r, [3600], due, "agent-a", "owner"),
            lambda: stamp_warnings(r, [DAY], r.expires_at, "agent-a", "owner")]
    for call in calls_to_refuse:
        with pytest.raises(ScratchError):
            call()
    h.create("short", ttl=4 * 3600)
    short = reservation_from_json(json.loads(
        (h.config.mount / "short" / "reservation.json").read_text()), "short")
    with pytest.raises(ScratchError, match="not due"):
        stamp_warnings(short, [DAY], short.expires_at - 3600,
                       "agent-a", "owner")  # threshold above the grant
    stamped = stamp_warnings(r, [DAY, DAY, 3600], r.expires_at - 3600,
                             "coord", "coordinator", coordinator="coord")
    assert [w.threshold_seconds for w in stamped.warnings] == [DAY, 3600]
    with pytest.raises(ScratchError, match="renewals"):
        reservation_from_json(
            {**data, "renewals": [{}] * (MAX_RENEWALS + 1)}, "build-a")
    capped = replace(r, renewals=tuple(
        Renewal(NOW, NOW, NOW + DAY, DAY) for _ in range(MAX_RENEWALS)))
    with pytest.raises(ScratchError, match="renewals already"):
        renew_reservation(h.config, capped, NOW, DAY, None)
    chain: list[Renewal] = []
    previous = r.expires_at
    for i in range(200):
        at = NOW + i * 3600
        chain.append(Renewal(at, previous, at + DAY, DAY, "x" * 500))
        previous = at + DAY
    heavy = replace(r, renewals=tuple(chain),
                    expires_at=chain[-1].expires_at, ttl_seconds=DAY)
    with pytest.raises(ScratchError, match="64KiB"):
        renew_reservation(h.config, heavy, chain[-1].at + 3600, DAY, "more")
    with pytest.raises(ScratchError, match="does not match"):
        reservation_from_json({**data, "expires_at": NOW + DAY}, "build-a")
    with pytest.raises(ScratchError, match="nested too deeply"):
        loads_json("[" * 30000 + "]" * 30000)
    deep = h.config.mount / "deep"
    deep.mkdir()
    (deep / "reservation.json").write_text("[" * 30000 + "]" * 30000)
    assert next(x for x in h.backend.entries() if x.name == "deep").status == "unreadable"


def test_config_locations_chain_and_links(h: Harness) -> None:
    base: dict[str, object] = {
        "schema": "agent-scratch-config/v1",
        "image": "/var/lib/agent-scratch/scratch.btrfs",
        "mount": "/mnt/agent-scratch", "state_dir": "/s",
        "budget_bytes": 512 * MIB, "uid": 1000}
    assert parse_config(base).mount == Path("/mnt/agent-scratch")
    for patch in ({"mount": "/etc/scratch"}, {"mount": "/mnt/a/b"},
                  {"mount": "/mnt/Bad"}, {"image": "/etc/passwd"},
                  {"image": "/home/u/scratch.btrfs"},
                  {"image": "/tmp/scratch.btrfs"},
                  {"image": "/var/tmp/scratch.btrfs"},
                  {"image": "/usr/local/scratch.btrfs"},
                  {"image": "/mnt/agent-scratch/scratch.btrfs"},
                  {"image": "/var/lib/../etc/scratch.btrfs"}):
        with pytest.raises(ScratchError):
            parse_config({**base, **patch})
    real = h.tmp / "real.json"
    real.write_text(json.dumps(base))
    link = h.tmp / "link.json"
    link.symlink_to(real)
    with pytest.raises(ScratchError):
        load_config(link)
    with pytest.raises(ScratchError):  # tmp parents are not root-owned
        load_config(real, require_root=True)
    deep = h.tmp / "deep.json"
    deep.write_text("[" * 30000 + "]" * 30000)
    with pytest.raises(ScratchError, match="nested|configuration"):
        load_config(deep)
    check_directory_chain(Path("/etc"), owner=0)
    with pytest.raises(ScratchError):
        check_directory_chain(h.tmp, owner=0)
    if Path("/usr/bin/sudo").is_file():
        check_file_ancestry(Path("/usr/bin/sudo"), owner=0)
    with pytest.raises(ScratchError):
        check_file_ancestry(real, owner=0)


def _listed(*paths: str) -> str:
    return "".join(f"ID {256 + i} gen 1 top level 5 path {p}\n"
                   for i, p in enumerate(paths))


def test_nested_confined_deepest_first(h: Harness,
                                       monkeypatch: pytest.MonkeyPatch) -> None:
    h.create()
    shell = h.config.mount / "build-a"
    (shell / "work" / "nested" / "inner").mkdir(parents=True)
    (shell / "work" / "other").mkdir()
    lines = _listed("build-a", "other/x", "build-a/work/other",
                    "build-a/work/nested", "build-a/work/nested/inner")
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        return lines if list(argv)[2] == "list" else ""

    helper = _fake_helper(h, monkeypatch, run)
    monkeypatch.setattr(helper, "_is_subvolume_root",
                        lambda p: p.is_dir() and not p.is_symlink())
    ident = str(h.service.list_rows(NOW)[0]["uuid"])
    helper.delete({"name": "build-a", "uuid": ident, "expired_only": False}, NOW)
    deleted = [c[-1] for c in calls if c[2] == "delete"]
    assert deleted == [str(shell / "work/nested/inner"),
                       str(shell / "work/nested"), str(shell / "work/other"),
                       str(shell)]
    assert parse_subvolume_list(_listed("a/work/with space")) == ("a/work/with space",)
    with pytest.raises(ScratchError, match="unparsable"):
        parse_subvolume_list("garbage\n")
    h.create("second", lane="other")
    second = str(next(r["uuid"] for r in h.service.list_rows(NOW)
                      if r["name"] == "second"))
    for bad in (_listed("second/work/../evil"), _listed("second/work//x")):
        calls.clear()

        def run_bad(argv: Sequence[str], bad: str = bad) -> str:
            return bad if list(argv)[2] == "list" else ""

        helper2 = _fake_helper(h, monkeypatch, run_bad)
        monkeypatch.setattr(helper2, "_is_subvolume_root", lambda p: p.is_dir())
        with pytest.raises(ScratchError, match="not confined"):
            helper2.delete({"name": "second",
                            "uuid": second,
                            "expired_only": False}, NOW)
    outside = h.tmp / "outside"
    (outside / "nested").mkdir(parents=True)
    (h.config.mount / "second" / "work" / "link").symlink_to(outside)
    helper3 = _fake_helper(
        h, monkeypatch,
        lambda a: _listed("second/work/link/nested") if list(a)[2] == "list" else "")
    monkeypatch.setattr(helper3, "_is_subvolume_root", lambda p: p.is_dir())
    with pytest.raises(ScratchError, match="crosses a link"):
        helper3.delete({"name": "second",
                        "uuid": second,
                        "expired_only": False}, NOW)


def test_init_fake_mount_options_rewrite_and_budget(
        h: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    h.config_path.write_text("{}")
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        return "uuid: abc-123\n" if list(argv)[1] == "filesystem" else ""

    helper = h.helper(run=run)
    monkeypatch.setattr(helper, "_check_chain", lambda *a, **k: None)
    assert helper.handle({"op": "init"}, NOW, "force")["fs_uuid"] == "abc-123"
    mount = next(c for c in calls if c[0] == "mount")
    assert "nosuid" in mount[2] and "nodev" in mount[2]
    mkfs = next(c for c in calls if c[0] == "mkfs.btrfs")
    assert mkfs[mkfs.index("-L") + 1] == h.config.mount.name
    written = json.loads(h.config_path.read_text())
    assert written["fs_uuid"] == "abc-123" and written["mount"] == str(h.config.mount)
    rows = [json.loads(x) for x in
            (h.config_path.parent / "audit.jsonl").read_text().splitlines()]
    assert [r["phase"] for r in rows] == ["attempt", "ok"]
    # A symlink configuration target refuses before provisioning.
    h2 = h.helper(run=run)
    monkeypatch.setattr(h2, "_check_chain", lambda *a, **k: None)
    h2.config = replace(h.config, fs_uuid=None, image=h.tmp / "new.btrfs")
    target = h.tmp / "target.json"
    target.write_text("{}")
    h.config_path.unlink()
    h.config_path.symlink_to(target)
    with pytest.raises(ScratchError, match="plain file"):
        h2.init()
    # Admission is capped by statvfs, not the configured spelling.
    h.create()
    data = json.loads((h.config.mount / "build-a" / "reservation.json").read_text())
    helper3 = _fake_helper(h, monkeypatch)
    monkeypatch.setattr(helper3, "_filesystem_bytes", lambda: 32 * MIB)
    with pytest.raises(ScratchError, match="budget"):
        helper3.create({**data, "name": "new"}, NOW)


def test_cli_human_gates_plan_and_root_proof(
        h: Harness, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    assert main(["init", "--print-install"]) == 0
    out = capsys.readouterr().out
    assert 'NOPASSWD: /usr/local/libexec/agent-scratch-helper ""' in out
    assert "PASSWD: /usr/local/libexec/agent-scratch-helper force" in out
    assert "timestamp_timeout=0" in out and "nosuid,nodev" in out
    plan = install_plan(Path("/var/lib/agent-scratch/scratch.btrfs"),
                        Path("/mnt/agent-scratch"), 256 * GIB,
                        Path("/home/person/.local/state/agent-scratch"),
                        None, 212630, user="person",
                        home=Path("/home/person"))
    assert [line.strip() for line in plan.splitlines()
            if "Defaults!" in line or "ALL=(root)" in line] == [
        "Defaults!/usr/local/libexec/agent-scratch-helper "
        "!requiretty, timestamp_timeout=0",
        '#212630 ALL=(root) NOPASSWD: '
        '/usr/local/libexec/agent-scratch-helper ""',
        "#212630 ALL=(root) PASSWD: "
        "/usr/local/libexec/agent-scratch-helper force"]
    # Gate 0, pinned as text: a 3.10-or-later interpreter by full path in
    # both shebangs, dereferenced documents with a no-link check, the CLI
    # file the timer names, the disposable proof, and a reap service that
    # runs as the served user rather than root.
    lines = [line.strip() for line in plan.splitlines()]
    assert "#!/usr/bin/python3 -I" not in plan
    assert lines.count("#!/usr/local/bin/python3 -I") == 2
    assert "/usr/local/bin/python3 -c 'import sys; raise SystemExit" \
        "(sys.version_info < (3, 10))'" in lines
    assert lines.count(
        'raise SystemExit("agent-scratch requires Python 3.10 or later")') == 2
    assert "cp -rL py/agent_scratch /usr/local/lib/agent-scratch/" in lines
    assert "cp -r py/agent_scratch" not in plan
    assert 'test -z "$(find /usr/local/lib/agent-scratch -type l ' \
        '-print -quit)"' in lines
    assert "/usr/local/bin/agent-scratch (root:root 0755):" in lines
    assert "from agent_scratch.cli import main" in lines
    assert "from agent_scratch.helper import run_helper" in lines
    assert "User=person" in lines
    assert "Environment=HOME=/home/person" in lines
    assert "Environment=PATH=/home/person/.local/bin:/home/person/bin:" \
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" in lines
    assert "ExecStart=/usr/local/bin/agent-scratch reap " \
        "--apply --format json" in lines
    # The mount is a pinned unit, not a delegation: its guarded start is
    # a no-op success while the init mount is active, and the reaper
    # requires it, so a Persistent timer catch-up cannot race the mount.
    assert "human-owned mount unit or fstab entry" not in plan
    assert "agent-scratch-mount.service:" in lines
    assert "After=local-fs.target" in lines
    assert "RemainAfterExit=yes" in lines
    assert "ExecStart=/bin/sh -c '/usr/bin/mountpoint -q " \
        "/mnt/agent-scratch || /usr/bin/mount -o " \
        "loop,compress=zstd:3,noatime,nosuid,nodev " \
        "/var/lib/agent-scratch/scratch.btrfs " \
        "/mnt/agent-scratch'" in lines
    assert "ExecStop=/usr/bin/umount /mnt/agent-scratch" in lines
    assert "WantedBy=multi-user.target" in lines
    assert "After=agent-scratch-mount.service" in lines
    assert "Requires=agent-scratch-mount.service" in lines
    assert plan.index("agent-scratch-mount.service:") < \
        plan.index("agent-scratch-reap.service:") < \
        plan.index("agent-scratch-reap.timer:")
    configs = []
    decoder = json.JSONDecoder()
    for at in (i for i in range(len(plan)) if plan.startswith("{\n", i)):
        value, _end = decoder.raw_decode(plan, at)
        configs.append(value)
    assert configs[0]["mount"] == "/mnt/agent-scratch"
    assert configs[1] == {
        "schema": "agent-scratch-config/v1",
        "image": "/var/lib/agent-scratch-proof/scratch.btrfs",
        "mount": "/mnt/agent-scratch-proof", "fs_uuid": None,
        "budget_bytes": 4 * GIB, "uid": 212630,
        "state_dir": "/home/person/.local/state/agent-scratch-proof",
        "coordinator": None, "lane_quota_bytes": 4 * GIB,
        "max_lifetime_seconds": 90 * DAY, "quota_mode": "simple"}
    assert "sudo env PYTHONPATH=/usr/local/lib/agent-scratch " \
        "/usr/local/bin/python3 \\" in lines
    assert "--config /etc/agent-scratch-proof/config.json" in lines
    assert plan.index("root_proof --run") < plan.index("init --apply")
    other = install_plan(Path("/var/lib/agent-scratch/scratch.btrfs"),
                         Path("/mnt/agent-scratch"), 256 * GIB, Path("/s"),
                         None, 212630, python=Path("/opt/py312/bin/python3"),
                         user="person", home=Path("/home/person"))
    assert other.count("#!/opt/py312/bin/python3 -I") == 2
    assert "#!/usr/local/bin/python3" not in other
    for bad in ({"python": Path("python3")},
                {"python": Path("/opt/my python/python3")},
                {"user": "person;root"}, {"home": Path("/home/a b")}):
        with pytest.raises(ScratchError):
            install_plan(Path("/var/lib/agent-scratch/scratch.btrfs"),
                         Path("/mnt/agent-scratch"), 256 * GIB, Path("/s"),
                         None, 212630,
                         **{"user": "person", "home": Path("/home/person"),
                            **bad})  # type: ignore[arg-type]
    # The image lands unquoted in the mount unit's shell guard.
    for image in ("/var/lib/my scratch.btrfs", "/var/lib/%i.btrfs",
                  "/var/lib/a'b.btrfs"):
        with pytest.raises(ScratchError):
            install_plan(Path(image), Path("/mnt/agent-scratch"),
                         256 * GIB, Path("/s"), None, 212630,
                         user="person", home=Path("/home/person"))
    assert main(["init", "--mount", "/etc/scratch"]) == 1
    assert main(["init", "--apply"], service=h.service, now=NOW) == 1
    monkeypatch.setattr(sys.stdin, "isatty", lambda: True)
    monkeypatch.setattr(sys.stderr, "isatty", lambda: True)
    monkeypatch.setattr("builtins.input", lambda: "wrong")
    assert main(["init", "--apply"], service=h.service, now=NOW) == 1
    monkeypatch.setattr(h.backend, "init_image", lambda: {"fs_uuid": "x"})
    monkeypatch.setattr("builtins.input", lambda: str(h.config.mount))
    assert main(["init", "--apply"], service=h.service, now=NOW) == 0
    assert not hasattr(root_proof, "main")  # -m only, no entry point
    assert root_proof._main([]) == 0
    checklist = capsys.readouterr().out
    assert "nested subvolume" in checklist and "sudoers" in checklist
    assert "snapshot plus original" in checklist
    assert "reflinking an 80MiB" in checklist and "1GiB to" in checklist
    assert "full qgroups are not selectable" in checklist
    assert "/usr/local/bin/python3 -m" in checklist
    assert "--config /etc/agent-scratch-proof/config.json" in checklist
    assert "helper init from the" in checklist
    monkeypatch.setattr(os, "geteuid", lambda: 1000)
    assert root_proof._main(["--run", "--disposable"]) == 1
    monkeypatch.setattr(os, "geteuid", lambda: 0)
    assert root_proof._main(["--run"]) == 1


def test_disposable_proof_provisions_only_pinned_config(
        h: Harness, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    proof_path = h.tmp / "etc-proof" / "config.json"
    prod_path = h.tmp / "etc" / "config.json"
    prod_path.write_text("{}")  # exists, so the collision check reads it
    proof = replace(h.config, image=h.tmp / "proof.btrfs",
                    budget_bytes=4 * GIB, fs_uuid=None)
    configs = {proof_path: proof,
               prod_path: replace(proof, image=h.tmp / "prod.btrfs",
                                  mount=h.tmp / "prod-mount",
                                  budget_bytes=256 * GIB)}
    inits: list[tuple[dict[str, object], str]] = []
    ran: list[Config] = []

    class FakeHelper:
        def __init__(self, config: Config, path: Path) -> None:
            self.config, self.path = config, path

        def handle(self, req: dict[str, object], _now: int,
                   mode: str = "ordinary") -> dict[str, object]:
            inits.append((req, mode))
            configs[self.path] = replace(self.config, fs_uuid="proof-uuid")
            return {"fs_uuid": "proof-uuid"}

    monkeypatch.setattr(root_proof, "PROOF_CONFIG_PATH", proof_path)
    monkeypatch.setattr(root_proof, "CONFIG_PATH", prod_path)
    monkeypatch.setattr(root_proof, "load_config",
                        lambda path, require_root=False: configs[path])
    monkeypatch.setattr(root_proof, "RootHelper", FakeHelper)
    monkeypatch.setattr(root_proof, "check_file_ancestry", lambda _p: None)
    monkeypatch.setattr(root_proof, "_run",
                        lambda config, _path: ran.append(config))
    monkeypatch.setattr(os, "geteuid", lambda: 0)
    monkeypatch.setattr(sys.stdin, "isatty", lambda: True)
    monkeypatch.setattr(sys.stdout, "isatty", lambda: True)
    argv = ["--run", "--disposable", "--config", str(proof_path)]
    monkeypatch.setattr("builtins.input", lambda _p: "wrong")
    assert root_proof._main(argv) == 1 and not inits and not ran
    monkeypatch.setattr("builtins.input", lambda _p: str(proof.mount))
    assert root_proof._main(argv) == 0
    assert inits == [({"op": "init"}, "force")]
    assert [c.fs_uuid for c in ran] == ["proof-uuid"]
    assert "PASS disposable image provisioned through helper init" in \
        capsys.readouterr().out
    # A provisioned empty image runs again without a second init; the
    # production config and a proof copy of it both refuse outright.
    assert root_proof._main(argv) == 0 and len(inits) == 1
    assert root_proof._main(
        ["--run", "--disposable", "--config", str(prod_path)]) == 1
    configs[prod_path] = replace(configs[prod_path], image=proof.image)
    assert root_proof._main(argv) == 1
    configs[proof_path] = replace(proof, budget_bytes=256 * GIB)
    configs[prod_path] = replace(proof, image=h.tmp / "p.btrfs",
                                 mount=h.tmp / "prod-mount")
    assert root_proof._main(argv) == 1 and len(inits) == 1


def test_root_proof_quota_cases_fake_kernel(
        h: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    """Case shapes only: a fake kernel, not kernel enforcement evidence."""
    class FakeHelper(RootHelper):
        def __init__(self) -> None:
            self.ops: list[tuple[str, object]] = []
            self.charged = 80 * MIB

        def handle(self, req: dict[str, object], now: int,  # type: ignore[override]
                   mode: str = "ordinary") -> dict[str, object]:
            reservation = req.get("reservation")
            self.ops.append((str(req["op"]), reservation.get("name")
                             if isinstance(reservation, dict)
                             else req.get("name")))
            if req["op"] == "qgroups":
                return {"qgroup_bytes": {"proof-reflink": self.charged}}
            return {}

    helper = FakeHelper()
    writes: list[tuple[Path, int]] = []
    btrfs: list[tuple[str, ...]] = []

    def write(_config: object, path: Path, mib: int) -> tuple[int, int | None]:
        writes.append((path, mib))
        if mib == 128:
            return 63, errno.ENOSPC
        if path.name == "more":
            return (3, errno.EDQUOT) if mib == 20 else (0, errno.ENOSPC)
        return mib, None

    monkeypatch.setattr(root_proof, "_uid_write", write)
    monkeypatch.setattr(root_proof, "_uid_btrfs",
                        lambda _c, *a: btrfs.append(a))
    root_proof._nested_case(helper, h.config, NOW)
    root_proof._snapshot_case(helper, h.config, NOW)
    assert (h.config.mount / "proof-nested/work/nested/random", 128) in writes
    assert (h.config.mount / "proof-snapshot/work/data", 40) in writes
    assert (h.config.mount / "proof-carrier/work/proof-snap/work/extra",
            20) in writes
    assert (h.config.mount / "proof-snapshot/work/more", 20) in writes
    assert [a[1] for a in btrfs] == ["create", "snapshot"]
    state: dict[str, int | None] = {"errno": errno.ENOSPC}
    monkeypatch.setattr(root_proof, "_uid_child",
                        lambda _c, _code, *_a: {"errno": state["errno"]})
    root_proof._reflink_case(helper, h.config, NOW)  # fails past quota
    state["errno"] = None
    root_proof._reflink_case(helper, h.config, NOW)  # charged and blocks
    assert (h.config.mount / "proof-reflink-src/work/blob", 80) in writes
    helper.charged = MIB
    with pytest.raises(ScratchError, match="not shown to bound"):
        root_proof._reflink_case(helper, h.config, NOW)  # uncharged escape
    monkeypatch.setattr(root_proof, "_uid_write",
                        lambda _c, _p, mib: (mib, None))
    with pytest.raises(ScratchError, match="not shown to bound"):
        root_proof._must_hit_quota(h.config, h.config.mount / "x", 128, "x")


def test_root_proof_writes_run_as_served_uid(
        h: Harness, monkeypatch: pytest.MonkeyPatch) -> None:
    seen: list[tuple[list[str], dict[str, object]]] = []

    def run(argv: list[str], **kwargs: object) \
            -> subprocess.CompletedProcess[str]:
        seen.append((argv, kwargs))
        return subprocess.CompletedProcess(
            argv, 0, json.dumps({"written_mib": 2, "errno": None}), "")

    monkeypatch.setattr(subprocess, "run", run)
    assert root_proof._uid_write(h.config, h.config.mount / "x", 2) == (2, None)
    argv, kwargs = seen[0]
    assert kwargs["user"] == h.config.uid == 1000
    assert argv[1:3] == ["-I", "-c"] and "urandom" in argv[3]
    root_proof._uid_btrfs(h.config, "subvolume", "create", "/x")
    assert seen[1][0][1:] == ["subvolume", "create", "/x"]
    assert seen[1][1]["user"] == 1000


def test_cli_json_everywhere_and_hidden_aliases(
        h: Harness, monkeypatch: pytest.MonkeyPatch,
        capsys: pytest.CaptureFixture[str]) -> None:
    """#3366 agent-scratch-cli: --json is the spelling, and it's honest.

    The rows keep the shape --format json always printed, because the
    reaper unit the install plan writes spells that form and the JSON
    is the stable surface. What changes is that init stops accepting
    the flag and printing prose, a refusal answers a document instead
    of leaving a caller to parse stderr, and stdout carries that
    document alone -- the human gate's prompt included.
    """
    from agent_scratch.cli import build_parser

    help_text = build_parser().format_help()
    for name in ("init", "create", "list", "renew", "release", "reap",
                 "quickstart", "userguide", "--json", "/etc/agent-scratch"):
        assert name in help_text
    assert "--userguide" not in help_text and "--format" not in help_text
    # --format lived on the subparsers, so their help is where it hides.
    for name in ("init", "create", "list", "renew", "release", "reap",
                 "quickstart", "userguide"):
        with pytest.raises(SystemExit) as help_exit:
            main([name, "--help"], service=h.service, now=NOW)
        assert help_exit.value.code == 0
        sub_help = capsys.readouterr().out
        assert "--format" not in sub_help and "--userguide" not in sub_help, name
    # Help and version aren't reports, and they stay text on purpose.
    for argv in (["--json", "--help"], ["--json", "--version"]):
        with pytest.raises(SystemExit) as text_exit:
            main(argv)
        assert text_exit.value.code == 0
        assert capsys.readouterr().out.startswith(("usage:", "agent-scratch "))

    # The install plan, which used to ignore the request entirely.
    assert main(["init", "--print-install", "--json"]) == 0
    captured = capsys.readouterr()
    document = json.loads(captured.out)
    assert document["schema"] == "agent-scratch-install-plan/v1"
    assert document["installed"] is False and document["provisioned"] is False
    assert "sudoers" in document["plan"] and captured.err == ""
    assert main(["init", "--print-install"]) == 0
    assert json.loads(captured.out)["plan"] in capsys.readouterr().out

    create = ["create", "build-a", "--purpose", "c", "--owner", "agent-a",
              "--lane", "lane-a", "--readme", "Cache.", "--quota", "64MiB"]
    assert main([*create, "--json"], service=h.service, now=NOW) == 0
    row = json.loads(capsys.readouterr().out)
    assert row["expires_at"] == NOW + 3 * DAY and "schema" not in row
    # The exact key set, so a dropped or renamed field can't slip by.
    row_keys = {"name", "status", "reason", "path", "work", "qgroup_bytes",
                "purpose", "owner", "lane", "age_seconds", "created_at",
                "expires_at", "expires", "seconds_left", "ttl_seconds",
                "quota_bytes", "renewals", "uuid"}
    assert set(row) == row_keys
    for argv in (["list", "--json"], ["--json", "list"],
                 ["list", "--format", "json"], ["list", "--format=json"],
                 ["list", "--json", "--format", "json"]):
        assert main(argv, service=h.service, now=NOW) == 0, argv
        listed = json.loads(capsys.readouterr().out)
        assert listed[0]["name"] == "build-a" and set(listed[0]) == row_keys
    assert main(["renew", "build-a", "--ttl", "3d", "--json"],
                service=h.service, now=NOW) == 0
    row = json.loads(capsys.readouterr().out)
    assert set(row) == row_keys and row["renewals"] == 1

    # A refusal is a document on stdout and the words on stderr.
    assert main(["renew", "missing", "--json"], service=h.service, now=NOW) == 1
    captured = capsys.readouterr()
    error = json.loads(captured.out)
    assert error["schema"] == "agent-scratch-error/v1"
    assert error["command"] == "renew" and error["exit_code"] == 1
    assert error["error"] in captured.err
    assert main(["renew", "missing"], service=h.service, now=NOW) == 1
    captured = capsys.readouterr()
    assert captured.out == "" and "agent-scratch:" in captured.err

    # An unclean dry run exits 1 on its own terms; the rows are the answer.
    assert main(["reap", "--dry-run", "--json"], service=h.service,
                now=NOW + 3 * DAY) == 1
    rows = json.loads(capsys.readouterr().out)
    assert isinstance(rows, list) and len(rows) == 1
    assert set(rows[0]) == row_keys | {"action"}
    assert rows[0]["action"] == "deferred"
    assert main(["release", "build-a", "--dry-run", "--json"],
                service=h.service, now=NOW) == 0
    row = json.loads(capsys.readouterr().out)
    assert set(row) == row_keys | {"action"} and row["action"] == "would_release"
    assert (h.config.mount / "build-a").exists()

    # Lines that contradict themselves refuse before touching anything.
    # The guide alias is one of them: it used to win over the command
    # after it, so ``--userguide reap --json`` printed the guide at
    # exit 0 and reaped nothing.
    for argv, service, command in (
            (["reap", "--dry-run", "--apply", "--json"], h.service, "reap"),
            (["release", "build-a", "--dry-run", "--yes", "--json"],
             h.service, "release"),
            (["release", "build-a", "--dry-run", "--force", "--json"],
             h.service, "release"),
            (["list", "--json", "--format", "human"], h.service, "list"),
            (["--json", "list", "--format", "human"], h.service, "list"),
            (["init", "--print-install", "--apply", "--json"], h.service, "init"),
            (["--json", "quickstart"], None, "quickstart"),
            (["--json", "--userguide", "list"], h.service, "list"),
            (["--userguide", "list", "--json"], h.service, "list"),
            (["--userguide", "reap", "--json"], h.service, "reap"),
            (["--json", "--userguide"], None, None),
            (["--json"], None, None)):
        assert main(argv, service=service, now=NOW) == 2, argv
        error = json.loads(capsys.readouterr().out)
        assert error["schema"] == "agent-scratch-error/v1"
        assert error["exit_code"] == 2 and error["command"] == command, argv
    for argv in (["--userguide", "quickstart"], ["--userguide", "reap"],
                 ["init", "--print-install", "--apply"]):
        assert main(argv, service=h.service, now=NOW) == 2, argv
        assert capsys.readouterr().out == ""
    assert (h.config.mount / "build-a").exists()

    # Argparse raises some usage errors itself, in subparsers included.
    for argv, command in ((["list", "--json", "--nonsense"], "list"),
                          (["--json", "nonsense"], None),
                          (["--json", "nonsense", "list"], None),
                          (["create", "--format", "json"], "create"),
                          (["list", "--format=json", "--nonsense"], "list"),
                          (["--format", "json", "list"], "list"),
                          (["list", "--format", "human", "--format", "json",
                            "--nonsense"], "list")):
        with pytest.raises(SystemExit) as exit_info:
            main(argv, service=h.service, now=NOW)
        assert exit_info.value.code == 2
        error = json.loads(capsys.readouterr().out)
        assert error["exit_code"] == 2 and error["command"] == command, argv
    # Plain lines stay plain, including a value after -- and a
    # repeated --format whose last word was human.
    for argv in (["list", "--nonsense"], ["list", "--", "--json"],
                 ["list", "--format", "json", "--format", "human",
                  "--nonsense"]):
        with pytest.raises(SystemExit):
            main(argv, service=h.service, now=NOW)
        assert capsys.readouterr().out == "", argv

    # The gated reports answer JSON too. The real input() reads a
    # terminal stdin while stdout isn't one, which is the redirect a
    # script wants; input(prompt) would put the prompt on stdout, in
    # front of the document, and every parse here would fail.
    import io

    class Tty(io.StringIO):
        def isatty(self) -> bool:
            return True

    def typed(text: str) -> None:
        monkeypatch.setattr(sys, "stdin", Tty(text))

    monkeypatch.setattr(sys.stderr, "isatty", lambda: True)
    monkeypatch.setattr(sys.stdout, "isatty", lambda: False)
    monkeypatch.setattr(h.backend, "init_image", lambda: {"fs_uuid": "x"})
    typed(f"{h.config.mount}\n")
    assert main(["init", "--apply", "--json"], service=h.service, now=NOW) == 0
    captured = capsys.readouterr()
    assert json.loads(captured.out) == {"fs_uuid": "x"}
    assert f"Type {h.config.mount} to provision it: " in captured.err

    (h.config.mount / "bad").mkdir()
    force = ["release", "bad", "--force", "--yes", "--reason", "human",
             "--json"]
    for answer in ("wrong\n", ""):  # a mismatch, then end of input
        typed(answer)
        assert main(force, service=h.service, now=NOW) == 1
        captured = capsys.readouterr()
        error = json.loads(captured.out)
        assert error["command"] == "release" and error["exit_code"] == 1
        assert "Type bad to force-release it: " in captured.err
        assert (h.config.mount / "bad").exists()
    typed("bad\n")
    assert main(force, service=h.service, now=NOW) == 0
    captured = capsys.readouterr()
    row = json.loads(captured.out)
    assert set(row) == {"name", "action", "status"}
    assert row["name"] == "bad" and row["action"] == "force_released"
    assert "Type bad to force-release it: " in captured.err
    assert not (h.config.mount / "bad").exists()

    assert main(["release", "build-a", "--yes", "--json"],
                service=h.service, now=NOW) == 0
    row = json.loads(capsys.readouterr().out)
    assert set(row) == {"name", "action", "uuid"} and row["action"] == "released"

    # The hidden spellings still work for scripts that carry them.
    assert main(["--userguide"]) == 0
    guide = capsys.readouterr().out
    assert main(["userguide"]) == 0
    assert capsys.readouterr().out == guide
