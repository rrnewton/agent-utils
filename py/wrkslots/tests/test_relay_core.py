"""Host relay for slot-box protocol verbs (#2935 Slice 1).

The shim runs in a real slot slice scope with a slot-box
environment; the host entry runs through the real user manager.
Fixtures are throwaway registries only.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli
from wrkslots import relay, sandbox

pytestmark = pytest.mark.ordinary_environment(
    reason="relay proof reads host /proc holder ancestry and the user manager (#2935)"
)

AU_ROOT = Path(__file__).resolve().parents[3]
DIGEST = "b" * 64


def _require_user_manager() -> None:
    if shutil.which("systemd-run") is None:
        pytest.skip("no systemd-run on this host")
    probe = subprocess.run(
        ["systemd-run", "--user", "--quiet", "--collect", "--wait", "--pipe",
         "--service-type=exec", "--", "true"],
        capture_output=True, timeout=60, check=False,
    )
    if probe.returncode != 0:
        pytest.skip("the user manager does not answer on this host")


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_AUTHOR_DATE": "2026-10-26T00:00:00+00:00",
            "GIT_COMMITTER_DATE": "2026-10-26T00:00:00+00:00",
        }
    )
    result = subprocess.run(
        ["git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
         "-c", "commit.gpgsign=false", "-C", str(cwd), *args],
        capture_output=True, text=True, check=True, env=env, timeout=120,
    )
    return result.stdout.strip()


def _identity(pid: int) -> dict[str, object]:
    identity = wrkslots_cli._read_process_identity(pid)
    return {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }


def _record(head: str, slot: str, owner: dict[str, object] | None) -> dict[str, object]:
    return {
        "slot": slot,
        "agent": f"agent-{slot}",
        "task": "relay work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 600,
        "owner": owner,
        "coordinator_lease": _identity(os.getpid()),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": f"worktrees/{slot}/repo",
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": head,
                "remote": "origin",
                "remote_url_sha256": DIGEST,
                "landed_ref": "refs/remotes/origin/main",
                "head": head,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }


def _fixture(
    base: Path,
    slots: tuple[str, ...] = ("slot-a",),
    owner_pid: int | None = None,
    bound: bool = True,
) -> Path:
    root = base / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n"
        "default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 600\nliveness_command: live.py\n"
    )
    upstream = base / "upstream-repo"
    upstream.mkdir(parents=True)
    _git(upstream, "init", "-q")
    (upstream / "file.txt").write_text("one\n")
    _git(upstream, "add", "file.txt")
    _git(upstream, "commit", "-q", "-m", "one")
    head = _git(upstream, "rev-parse", "HEAD")
    records = []
    for slot in slots:
        _git(
            upstream, "worktree", "add", "-q", "-b", f"suite/{slot}",
            str(root / "worktrees" / slot / "repo"), "HEAD",
        )
        owner = _identity(owner_pid if owner_pid is not None else os.getpid()) if bound else None
        records.append(_record(head, slot, owner))
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": records})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _shim(
    root: Path, argv: list[str], *, slice_slot: str = "slot-a"
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env.update(
        {
            "WRKSLOTS_SANDBOX": "userns",
            "WRKSLOTS_SLOT": slice_slot,
            "WRKSLOTS_SLOT_TYPE": "agent",
            "PYTHONPATH": str(AU_ROOT / "py"),
        }
    )
    env.pop("WRKSLOTS_BOX", None)
    env.pop("WRKSLOTS_RELAY_HOST", None)
    slice_name = sandbox.slice_name("agent", slice_slot)
    return subprocess.run(
        ["systemd-run", "--user", "--scope", "--quiet", "--collect",
         f"--slice={slice_name}", "--",
         sys.executable, "-m", "wrkslots", *argv],
        cwd=root, capture_output=True, text=True, check=False, timeout=300, env=env,
    )


def _active(root: Path) -> dict[str, object]:
    data: dict[str, object] = json.loads(
        (root / "worktrees" / "ACTIVE.node-a.json").read_text()
    )
    return data


def _slot_row(root: Path, slot: str) -> dict[str, object]:
    slots = _active(root)["slots"]
    assert isinstance(slots, list)
    for row in slots:
        if isinstance(row, dict) and row.get("slot") == slot:
            return row
    raise AssertionError(f"slot {slot} missing")


def _relay_log(root: Path) -> list[dict[str, object]]:
    path = root / "worktrees" / "relay-log" / "node-a.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def test_heartbeat_relays_from_slot_box(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    before = _slot_row(root, "slot-a")["heartbeat_at"]
    result = _shim(
        root,
        ["heartbeat", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1"],
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert _slot_row(root, "slot-a")["heartbeat_at"] != before
    log = _relay_log(root)
    assert [entry["event"] for entry in log] == ["accepted", "verdict"]
    assert log[0]["verb"] == "heartbeat"
    assert log[1]["exit_code"] == 0


def test_adopt_relays_from_slot_box(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path, bound=False)
    result = _shim(
        root,
        ["adopt", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1"],
    )
    assert result.returncode == 0, result.stdout + result.stderr
    owner = _slot_row(root, "slot-a")["owner"]
    assert isinstance(owner, dict) and owner["pid"] == os.getpid()


def test_write_handoff_relays_with_tmp_source(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    source = tmp_path / "notes.txt"
    source.write_text("relay handoff notes\nsecond line\n")
    result = _shim(
        root,
        ["write-handoff", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--from-file", str(source)],
    )
    assert result.returncode == 0, result.stdout + result.stderr
    sidecars = list((root / "worktrees").glob("HANDOFF.*.json"))
    assert len(sidecars) == 1
    payload = json.loads(sidecars[0].read_text())
    assert payload["source_path"] == str(source.resolve())
    assert payload["contents_utf8"] == "relay handoff notes\nsecond line\n"


def test_cross_slot_relay_refuses(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path, slots=("slot-a", "slot-b"))
    before_b = _slot_row(root, "slot-b")["heartbeat_at"]
    result = _shim(
        root,
        ["heartbeat", "slot-b", "--agent", "agent-slot-b",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1"],
        slice_slot="slot-a",
    )
    assert result.returncode == 3, result.stdout + result.stderr
    assert "relay proof refused" in result.stderr
    assert _slot_row(root, "slot-b")["heartbeat_at"] == before_b


def test_forged_owner_relay_refuses(tmp_path: Path) -> None:
    _require_user_manager()
    sleeper = subprocess.Popen(["sleep", "60"])
    try:
        root = _fixture(tmp_path, owner_pid=sleeper.pid)
        result = _shim(
            root,
            ["heartbeat", "slot-a", "--agent", "agent-slot-a",
             "--owner-pid", str(sleeper.pid), "--expected-generation", "1"],
        )
        assert result.returncode == 3, result.stdout + result.stderr
        assert "relay proof refused" in result.stderr
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=30)


def test_transfer_reopen_relay_refuses(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    result = _shim(
        root,
        ["transfer-owner", "slot-a", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1",
         "--reopen", "--coordinator-authorized", "--coordinator-pid", str(os.getpid()),
         "--reason", "test"],
    )
    assert result.returncode == 3, result.stdout + result.stderr
    assert "coordinator claims" in result.stderr


def test_non_allowlisted_verb_refuses_on_host() -> None:
    _require_user_manager()
    frame = relay._encode_frame(
        {"v": 1, "verb": "create", "raw_arguments": ["create", "x"], "cwd": "/", "machine_env": None}
    )
    env = dict(os.environ)
    env["WRKSLOTS_RELAY_HOST"] = "1"
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    result = subprocess.run(
        [sys.executable, "-m", "wrkslots"],
        input=frame, capture_output=True, check=False, timeout=120, env=env,
    )
    assert result.returncode == 3
    assert b"relay refuses verb" in result.stderr


def test_traversal_slot_creates_nothing(tmp_path: Path) -> None:
    _require_user_manager()
    root = _fixture(tmp_path)
    before = sorted(path.name for path in (root / "worktrees").iterdir())
    result = _shim(
        root,
        ["heartbeat", "../evil", "--agent", "agent-slot-a",
         "--owner-pid", str(os.getpid()), "--expected-generation", "1"],
    )
    assert result.returncode == 3, result.stdout + result.stderr
    after = sorted(path.name for path in (root / "worktrees").iterdir())
    assert after == before
    assert not (tmp_path / "evil").exists()


def test_list_command_never_relays(tmp_path: Path) -> None:
    # The run verb stores its command words as a list; the relay
    # intercept must ignore non-string commands instead of crashing.
    root = _fixture(tmp_path)
    code = wrkslots_cli.main(
        ["--project-root", str(root), "run", "slot-a", "--closed-set", "--", "true"]
    )
    assert code != 0


def test_stale_pipe_replay_refuses() -> None:
    read_fd, write_fd = os.pipe()
    holder = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(60)"],
        stdin=subprocess.DEVNULL,
    )
    try:
        owner = wrkslots_cli._read_process_identity(os.getpid())
        # The holder does not write the pipe; use the test process as
        # the writer and a dead-end child as the stale holder record.
        proof = relay.RelayProof(
            holder=wrkslots_cli._read_process_identity(holder.pid),
            owner=owner,
            slot="slot-a",
            proof_fd=read_fd,
        )
        with pytest.raises(wrkslots_cli.Refusal):
            relay.assert_holder_current(proof)
        holder.terminate()
        holder.wait(timeout=30)
        with pytest.raises(wrkslots_cli.Refusal):
            relay.assert_holder_current(proof)
    finally:
        if holder.poll() is None:
            holder.terminate()
            holder.wait(timeout=30)
        os.close(read_fd)
        os.close(write_fd)
    _ = time.monotonic()
