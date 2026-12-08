"""remove-shared-store-writes (#2948): removing one slot never writes
another slot's repository store.

When a slot's checkouts are linked worktrees of a parent repository
embedded in a different slot's checkout, remove's fetch and salvage
object writes must land in a per-removal temp store, not in that
parent store: the embedded store stays byte-stable (no new objects,
no ref moves) while the removal still salvages verifiably.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2948)"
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


def _store_snapshot(parent: Path) -> dict[str, str]:
    """Every store file's path -> sha256, plus every ref's value."""
    snapshot: dict[str, str] = {}
    objects = parent / ".git" / "objects"
    for path in sorted(objects.rglob("*")):
        if path.is_file():
            snapshot[str(path.relative_to(objects))] = hashlib.sha256(
                path.read_bytes()
            ).hexdigest()
    refs = _git(parent, "for-each-ref", "--format=%(refname) %(objectname)")
    snapshot["<refs>"] = refs
    return snapshot


def _fixture(base: Path) -> tuple[Path, Path]:
    """Project with slot-x; its parent repo embedded in a sibling slot checkout."""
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
    litdrive = base / "litdrive"
    litdrive.mkdir(parents=True)
    # litdrive is another slot's checkout: a Git worktree of its own.
    _git(litdrive, "init", "-q", "-b", "main")
    (litdrive / "marker.txt").write_text("litdrive\n")
    _git(litdrive, "add", "marker.txt")
    _git(litdrive, "commit", "-q", "-m", "litdrive")
    parent = litdrive / "rv-parent"
    _git(base, "clone", "-q", str(bare), str(parent))
    (parent / "file.txt").write_text("one\n")
    _git(parent, "add", "file.txt")
    _git(parent, "commit", "-q", "-m", "one")
    _git(parent, "push", "-q", "origin", "main")
    head = _git(parent, "rev-parse", "HEAD")
    _git(
        parent, "worktree", "add", "-q", "-b", "suite/slot-x",
        str(root / "worktrees" / "slot-x" / "repo"), "HEAD",
    )
    # Advance the remote so remove's fetch has objects to transfer.
    (parent / "file.txt").write_text("two\n")
    _git(parent, "add", "file.txt")
    _git(parent, "commit", "-q", "-m", "two")
    _git(parent, "push", "-q", "origin", "main")
    # Dirty slot-x so salvage constructs a commit (blob/tree writes).
    checkout = root / "worktrees" / "slot-x" / "repo"
    (checkout / "file.txt").write_text("dirty build output\n")
    record = {
        "slot": "slot-x",
        "agent": "agent-slot-x",
        "task": "shared store",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 600,
        "owner": None,
        "coordinator_lease": _identity(os.getpid()),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": "worktrees/slot-x/repo",
                "repository": "../litdrive/rv-parent",
                "branch": "suite/slot-x",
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
    return root, parent


def test_remove_leaves_embedded_parent_store_byte_stable(tmp_path: Path) -> None:
    root, parent = _fixture(tmp_path)
    before = _store_snapshot(parent)
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    result = subprocess.run(
        [sys.executable, "-m", "wrkslots", "--project-root", str(root),
         "remove", "slot-x", "--coordinator-pid", str(os.getpid()),
         "--expected-generation", "1"],
        cwd=root, capture_output=True, text=True, check=False, timeout=600, env=env,
    )
    assert result.returncode == 0, result.stdout + result.stderr
    assert "removed and archived slot=slot-x" in result.stdout
    after = _store_snapshot(parent)
    assert after == before, (
        "embedded parent store changed during another slot's removal: "
        f"added={sorted(set(after) - set(before))} "
        f"changed={sorted(k for k in before if before.get(k) != after.get(k))}"
    )
