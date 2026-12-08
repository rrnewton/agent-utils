"""slot-blockers (#2945 lane-retire-slot-coupling): why remove would refuse.

The collector mirrors remove's preconditions but records every blocker
instead of raising at the first, so agentctl stop can name them all
before retiring a lane that holds the slot.
"""

from __future__ import annotations

import hashlib
import json
import shutil
import time
import os
import subprocess
import sys
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

pytestmark = pytest.mark.ordinary_environment(
    reason="slot-blockers runs the live slot-use census over /proc (#2945)"
)

AU_ROOT = Path(__file__).resolve().parents[3]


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


_OWNER_PROGRAM = """
import json, os, subprocess, sys, time
from pathlib import Path
control = Path(sys.argv[1])
print(os.getpid(), flush=True)
while not (control / "go").exists():
    time.sleep(0.05)
argv = json.loads((control / "argv.json").read_text())
result = subprocess.run(argv, capture_output=True, text=True, timeout=300)
(control / "result.json").write_text(json.dumps(
    {"returncode": result.returncode, "stdout": result.stdout, "stderr": result.stderr}))
time.sleep(600)
"""


def _spawn_owner(base: Path) -> tuple[subprocess.Popen[str], int, Path]:
    """The slot owner: a process in the slot slice that runs finish itself.

    finish requires the owner pid in the invoking ancestry, so the
    owner process spawns the finish subprocess when the test drops
    its argv into the control directory.
    """
    from wrkslots import sandbox

    control = base / "owner-control"
    control.mkdir(parents=True)
    slice_name = sandbox.slice_name("agent", "slot-a")
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    proc = subprocess.Popen(
        ["systemd-run", "--user", "--scope", "--quiet", "--collect",
         f"--slice={slice_name}", "--",
         sys.executable, "-c", _OWNER_PROGRAM, str(control)],
        stdout=subprocess.PIPE, text=True, env=env,
    )
    assert proc.stdout is not None
    pid = int(proc.stdout.readline().strip())
    return proc, pid, control


def _fixture(base: Path) -> tuple[Path, subprocess.Popen[str], int, Path]:
    _require_user_manager()
    root = base / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\nmachine: node-a\nworktrees_dir: worktrees\n"
        "default_remote: origin\ndefault_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 600\nliveness_command: live.py\n"
    )
    bare = base / "remote.git"
    _git(base, "init", "-q", "--bare", "-b", "main", str(bare))
    upstream = base / "upstream-repo"
    _git(base, "clone", "-q", str(bare), str(upstream))
    (upstream / "file.txt").write_text("one\n")
    _git(upstream, "add", "file.txt")
    _git(upstream, "commit", "-q", "-m", "one")
    _git(upstream, "push", "-q", "origin", "main")
    head = _git(upstream, "rev-parse", "HEAD")
    _git(
        upstream, "worktree", "add", "-q", "-b", "suite/slot-a",
        str(root / "worktrees" / "slot-a" / "repo"), "HEAD",
    )
    owner_proc, owner_pid, owner_control = _spawn_owner(base)
    record = {
        "slot": "slot-a",
        "agent": "agent-slot-a",
        "task": "blocker work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 600,
        "owner": _identity(owner_pid),
        "coordinator_lease": _identity(os.getpid()),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": "worktrees/slot-a/repo",
                "repository": "../upstream-repo",
                "branch": "suite/slot-a",
                "start_point": head,
                "remote": "origin",
                "remote_url_sha256": hashlib.sha256(str(bare).encode()).hexdigest(),
                "landed_ref": "refs/remotes/origin/main",
                "head": head,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [record]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root, owner_proc, owner_pid, owner_control


def _run(root: Path, *argv: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    env.pop("WRKSLOTS_SANDBOX", None)
    return subprocess.run(
        [sys.executable, "-m", "wrkslots", "--project-root", str(root), *argv],
        cwd=root, capture_output=True, text=True, check=False, timeout=300, env=env,
    )


def _blockers(root: Path) -> dict[str, object]:
    result = _run(root, "slot-blockers", "slot-a", "--json")
    assert result.returncode == 0, result.stdout + result.stderr
    document: dict[str, object] = json.loads(result.stdout)
    return document


def _kinds(document: dict[str, object]) -> list[str]:
    blockers = document["blockers"]
    assert isinstance(blockers, list)
    return [str(item["kind"]) for item in blockers if isinstance(item, dict)]


def _finish(root: Path, owner_pid: int, control: Path) -> None:
    argv = [
        sys.executable, "-m", "wrkslots", "--project-root", str(root),
        "finish", "slot-a", "--agent", "agent-slot-a",
        "--owner-pid", str(owner_pid), "--expected-generation", "1",
        "--validation", "blocker fixture validated",
    ]
    (control / "argv.json").write_text(json.dumps(argv))
    (control / "go").write_text("go\n")
    result_path = control / "result.json"
    deadline = time.monotonic() + 300
    while not result_path.exists():
        assert time.monotonic() < deadline, "owner never ran finish"
        time.sleep(0.05)
    result = json.loads(result_path.read_text())
    assert result["returncode"] == 0, result["stdout"] + result["stderr"]


def _retire_owner(proc: subprocess.Popen[str]) -> None:
    proc.terminate()
    proc.wait(timeout=30)


def test_no_handoff_blocks(tmp_path: Path) -> None:
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    document = _blockers(root)
    assert document["removable"] is False
    assert _kinds(document) == ["no-handoff"]


def test_dirty_checkout_blocks(tmp_path: Path) -> None:
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    (root / "worktrees" / "slot-a" / "repo" / "scratch.txt").write_text("dirty\n")
    document = _blockers(root)
    assert _kinds(document) == ["no-handoff", "dirty-checkout"]


def test_clean_handed_off_slot_is_removable(tmp_path: Path) -> None:
    root, owner_proc, owner_pid, control = _fixture(tmp_path)
    _finish(root, owner_pid, control)
    _retire_owner(owner_proc)
    document = _blockers(root)
    assert document["removable"] is True, document
    assert _kinds(document) == []


def test_unpushed_commit_blocks(tmp_path: Path) -> None:
    root, owner_proc, owner_pid, control = _fixture(tmp_path)
    _finish(root, owner_pid, control)
    _retire_owner(owner_proc)
    checkout = root / "worktrees" / "slot-a" / "repo"
    (checkout / "file.txt").write_text("two\n")
    _git(checkout, "add", "file.txt")
    _git(checkout, "commit", "-q", "-m", "two")
    document = _blockers(root)
    kinds = _kinds(document)
    assert "unpushed-commits" in kinds, document
    assert "heads-changed-since-handoff" in kinds, document


def test_unknown_slot_refuses(tmp_path: Path) -> None:
    root, owner_proc, _owner_pid, _control = _fixture(tmp_path)
    _retire_owner(owner_proc)
    result = _run(root, "slot-blockers", "slot-zzz", "--json")
    assert result.returncode == 3
    assert "is not an active slot" in result.stderr
