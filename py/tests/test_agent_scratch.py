"""agent-scratch tests: directory backend, injected clock, no root or btrfs.

Kernel enforcement (read-only shell, quota bound) is not claimed here; the
user guide names the gated root tests a human runs on a fresh image.
"""

from __future__ import annotations

import json
import sys
from collections.abc import Sequence
from dataclasses import replace
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from agent_scratch.backends import DirectoryBackend, HelperBackend
from agent_scratch.cli import main
from agent_scratch.core import (
    DAY,
    GIB,
    Config,
    ScratchError,
    Service,
    parse_config,
    parse_quota,
    parse_mountinfo,
    parse_ttl,
    proc_in_use,
)
from agent_scratch.helper import RootHelper, btrfs_argv, parse_qgroups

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
        self.config = Config(**values)  # type: ignore[arg-type]
        self.backend = DirectoryBackend(self.config)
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
    base = {"schema": "agent-scratch-config/v1", "image": "/i", "mount": "/m",
            "state_dir": "/s", "budget_bytes": 512 * MIB, "uid": 1000}
    assert parse_config(base).lane_quota_bytes == 128 * GIB
    for patch in ({"max_lifetime_seconds": 91 * DAY}, {"surprise": 1},
                  {"quota_mode": "off"}, {"mount": "relative"}):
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
    helper = RootHelper(h.config, run=lambda argv: "")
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
    calls: list[list[str]] = []

    def run(argv: Sequence[str]) -> str:
        calls.append(list(argv))
        return ""

    helper = RootHelper(h.config, run=run)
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
    assert calls == [["btrfs", "subvolume", "delete",
                      str(h.config.mount / "build-a")]]


def test_helper_client_version_and_proc_evidence(h: Harness, tmp_path: Path) -> None:
    requests: list[dict[str, object]] = []

    def runner(req: dict[str, object]) -> dict[str, object]:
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
    monkeypatch.setattr(sys.stdout, "isatty", lambda: True)
    monkeypatch.setattr("builtins.input", lambda _prompt: "wrong")
    assert main(["release", "bad", "--force", "--yes", "--reason", "human"],
                service=h.service, now=NOW) == 1
    assert (h.config.mount / "bad").exists()
    monkeypatch.setattr("builtins.input", lambda _prompt: "bad")
    assert main(["release", "bad", "--force", "--yes", "--reason", "human"],
                service=h.service, now=NOW) == 0
    assert not (h.config.mount / "bad").exists()
