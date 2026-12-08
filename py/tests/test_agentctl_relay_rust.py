"""#2935 Slice 2 differential: the Rust host entry proves and stamps."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

from agentctl import relay
from agentctl.client import CustomProcessIdentity
from agentctl.sender_header import ancestry, boot_id

from .rust_binary import rust_agentctl
from .test_herdr_subagents import setup

pytestmark = pytest.mark.ordinary_environment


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
    record.slot = None
    manager._save(record)  # type: ignore[attr-defined]


def test_rust_host_entry_stamps_proved_sender(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    binary = rust_agentctl()
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="worker task")
    manager.start("sender", cwd=str(tmp_path), brief="sender task")
    _pin_sender(manager, "sender")
    frame = {
        "v": 1,
        "verb": "send",
        "cwd": str(tmp_path),
        "registry": str(tmp_path / "registry"),
        "agentctl_agent_env": "sender",
        "target": {"kind": "name", "name": "worker"},
        "text": "rust relayed hello",
        "message_id": "rust-relay-1",
        "supersede_key": None,
        "model": None,
        "queue_only": True,
        "urgent": False,
        "boundary_wait": 60.0,
        "ttl": None,
        "deadline": None,
        "ready_timeout": 900.0,
        "working_timeout": 30.0,
        "max_attempts": 3,
        "deliver_while_working": False,
    }
    # This process is the pipe holder, as the shim is in production:
    # it writes the frame and keeps the write end open until the host
    # exits, so the host's proof scan finds a live holder descended
    # from the pinned sender (this process).
    read_fd, write_fd = os.pipe()
    os.write(write_fd, relay._encode_frame(frame))
    env = dict(os.environ)
    env[relay.HOST_MARKER_ENV] = "1"
    try:
        result = subprocess.run(
            [str(binary)],
            stdin=read_fd,
            capture_output=True,
            text=True,
            timeout=120,
            env=env,
            cwd=str(tmp_path),
        )
    finally:
        os.close(write_fd)
        os.close(read_fd)
    assert result.returncode == 0, result.stderr
    queue = Path(manager._queue("worker"))
    queued = json.loads((queue / "inbox" / "rust-relay-1.json").read_text())
    assert queued["text"].startswith(
        "[from sender via agentctl · reply: agentctl send sender]\n"
    )
    assert queued["text"].endswith("rust relayed hello")
