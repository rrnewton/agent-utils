"""#2935 Slice 2: agentctl send relayed from a slot box.

The host entry proves the sender from the proof pipe: a live holder
descended from the sender record's pinned harness, inside that
record's slot slice. The host stamps the sender header itself and
re-asserts the proof under the target lifecycle lock.
"""

from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path
import pytest

from agentctl import cli as cli_module
from agentctl import relay
from agentctl.client import CustomProcessIdentity
from agentctl.sender_header import ancestry, boot_id

from agentctl.subagents import ManagedAgents

from .test_herdr_subagents import FakeManagedClient, setup

pytestmark = pytest.mark.ordinary_environment

_SLOT = "relaytest"


def _pin_sender(manager: object, name: str) -> None:
    links = ancestry()
    pid, start = links[0]
    exe = Path(f"/proc/{pid}/exe").stat()
    record = manager._load(name)  # type: ignore[attr-defined]
    record.harness_identity = CustomProcessIdentity(
        version=1,
        boot_id=boot_id(),
        pid=pid,
        starttime_ticks=start,
        executable_device=exe.st_dev,
        executable_inode=exe.st_ino,
    )
    record.slot = _SLOT
    manager._save(record)  # type: ignore[attr-defined]


def _registry(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[ManagedAgents, FakeManagedClient]:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="worker task")
    manager.start("sender", cwd=str(tmp_path), brief="sender task")
    _pin_sender(manager, "sender")
    monkeypatch.setattr(
        cli_module, "HerdrClient", lambda herdr_bin="herdr": fake
    )
    monkeypatch.setattr(
        relay, "_cgroup_path",
        lambda pid: f"/user.slice/wrkslots-{_SLOT}.slice/session.scope",
    )
    return manager, fake


def _host_run(frame: dict[str, object]) -> tuple[int, int]:
    """Run host_entry with a forked holder writing the frame, then holding."""
    read_fd, write_fd = os.pipe()
    holder = os.fork()
    if holder == 0:
        os.close(read_fd)
        os.write(write_fd, relay._encode_frame(frame))
        time.sleep(30)
        os._exit(0)
    os.close(write_fd)
    saved_stdin = sys.stdin
    saved_cwd = Path.cwd()
    saved_fd = os.dup(0)
    os.dup2(read_fd, 0)
    sys.stdin = open(read_fd, "r", closefd=False)
    try:
        code = relay.host_entry()
    finally:
        # host_entry stands where the sender stood; pytest isn't its process.
        os.chdir(saved_cwd)
        sys.stdin = saved_stdin
        os.dup2(saved_fd, 0)
        os.close(saved_fd)
        os.close(read_fd)
        os.kill(holder, 9)
        os.waitpid(holder, 0)
    return code, holder


def _frame(tmp_path: Path, **overrides: object) -> dict[str, object]:
    frame: dict[str, object] = {
        "v": 1,
        "verb": "send",
        "cwd": str(tmp_path),
        "registry": str(tmp_path / "registry"),
        "agentctl_agent_env": "sender",
        "target": {"kind": "name", "name": "worker"},
        "text": "relayed hello",
        "message_id": "relay-1",
        "supersede_key": None,
        "model": None,
        "queue_only": True,
        "options": {},
        "deliver_while_working": False,
    }
    frame.update(overrides)
    return frame


def test_relayed_queue_only_stamps_proved_sender(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, _fake = _registry(tmp_path, monkeypatch)
    before = Path.cwd()
    code, _holder = _host_run(_frame(tmp_path))
    assert Path.cwd() == before
    assert code == 0
    queue = Path(manager._queue("worker"))
    queued = json.loads((queue / "inbox" / "relay-1.json").read_text())
    assert queued["text"].startswith(
        "[from sender via agentctl · reply: agentctl send sender]\n"
    )
    assert queued["text"].endswith("relayed hello")
    log = (tmp_path / "registry" / ".relay-log" / "send.jsonl").read_text()
    assert '"sender": "sender"' in log
    assert "relayed hello" not in log


def test_forged_sender_env_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, _fake = _registry(tmp_path, monkeypatch)
    code, _holder = _host_run(
        _frame(tmp_path, agentctl_agent_env="worker", message_id="relay-2")
    )
    assert code == 3
    queue = Path(manager._queue("worker"))
    assert not (queue / "inbox" / "relay-2.json").exists()


def test_cross_slot_holder_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, _fake = _registry(tmp_path, monkeypatch)
    monkeypatch.setattr(
        relay, "_cgroup_path",
        lambda pid: "/user.slice/wrkslots-otherslot.slice/session.scope",
    )
    code, _holder = _host_run(_frame(tmp_path, message_id="relay-3"))
    assert code == 3
    queue = Path(manager._queue("worker"))
    assert not (queue / "inbox" / "relay-3.json").exists()


def test_dead_holder_replay_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, _fake = _registry(tmp_path, monkeypatch)
    before = Path.cwd()
    read_fd, write_fd = os.pipe()
    os.write(write_fd, relay._encode_frame(_frame(tmp_path, message_id="relay-4")))
    os.close(write_fd)
    saved_stdin = sys.stdin
    saved_cwd = Path.cwd()
    saved = os.dup(0)
    os.dup2(read_fd, 0)
    sys.stdin = open(read_fd, "r", closefd=False)
    try:
        code = relay.host_entry()
    finally:
        os.chdir(saved_cwd)
        sys.stdin = saved_stdin
        os.dup2(saved, 0)
        os.close(saved)
        os.close(read_fd)
    assert Path.cwd() == before
    assert code == 3
    queue = Path(manager._queue("worker"))
    assert not (queue / "inbox" / "relay-4.json").exists()


def test_raw_slash_refuses_before_the_slot_relay_can_drop_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # #2838: the relay frame names only known fields, so a --raw-slash that
    # reached the shim would be silently dropped and the command relayed as
    # ordinary text. This edition refuses it first, queueing nothing.
    monkeypatch.setenv("WRKSLOTS_SANDBOX", "userns")
    monkeypatch.delenv("WRKSLOTS_BOX", raising=False)
    assert relay.box_kind() == "slot"
    shimmed: list[str] = []

    def shim(args: object, text: str) -> int:
        shimmed.append(text)
        return 0

    monkeypatch.setattr(relay, "shim", shim)
    registry = tmp_path / "registry"
    assert cli_module.main(
        ["--registry", str(registry), "send", "worker", "/compact", "--raw-slash"]
    ) == 2
    assert "--raw-slash is implemented only by the Rust edition" in capsys.readouterr().err
    assert shimmed == [] and not registry.exists()
