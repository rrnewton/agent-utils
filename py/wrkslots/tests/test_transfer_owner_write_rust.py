"""Differential: wrkslotsd transfer-owner against the Python mutation.

#562 rust-primary-wrkslots slice 37, the twelfth writer slice. The
Python oracle is `_cmd_transfer_owner` on a copy of the fixture
registry; the Rust writer runs on the original. Resulting ACTIVE
shards and event kinds must match apart from wall-clock stamps.
Temporary fixture registries only: writers are never pointed at a
live registry before the edition cutover.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]
DIGEST = "b" * 64


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            # Deterministic fixture commits: the two fixture clones must
            # produce identical HEADs, or digests over records naming
            # them can never agree between the editions.
            "GIT_AUTHOR_DATE": "2026-10-26T00:00:00Z",
            "GIT_COMMITTER_DATE": "2026-10-26T00:00:00Z",
        }
    )
    result = subprocess.run(
        [
            "git", "-c", "user.email=test@example.invalid", "-c", "user.name=Test",
            "-c", "commit.gpgsign=false", "-C", str(cwd), *args,
        ],
        capture_output=True, text=True, check=True, env=env, timeout=120,
    )
    return result.stdout.strip()


def _repo(path: Path) -> str:
    path.mkdir(parents=True)
    _git(path, "init", "-q")
    (path / "file.txt").write_text("one\n")
    _git(path, "add", "file.txt")
    _git(path, "commit", "-q", "-m", "one")
    return _git(path, "rev-parse", "HEAD")


def _dead_identity() -> dict[str, object]:
    proc = subprocess.Popen(["sleep", "3600"])
    try:
        identity = wrkslots_cli._read_process_identity(proc.pid)
        return {
            "pid": identity.pid,
            "start_ticks": identity.start_ticks,
            "boot_id": identity.boot_id,
            "host_id": identity.host_id,
            "cgroup_path": identity.cgroup_path,
        }
    finally:
        proc.kill()
        proc.wait()


def _live_identity(pid: int) -> dict[str, object]:
    identity = wrkslots_cli._read_process_identity(pid)
    return {
        "pid": identity.pid,
        "start_ticks": identity.start_ticks,
        "boot_id": identity.boot_id,
        "host_id": identity.host_id,
        "cgroup_path": identity.cgroup_path,
    }


def _record(head: str, owner: dict[str, object] | None) -> dict[str, object]:
    return {
        "slot": "slot-a",
        "agent": "agent-slot-a",
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": owner,
        "coordinator_lease": owner,
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": "worktrees/slot-a/repo",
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


def _fixture(base: Path, owner: dict[str, object] | None) -> Path:
    root = base / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    upstream = base / "upstream-repo"
    head = _repo(upstream)
    _git(
        upstream, "worktree", "add", "-q", "-b", "suite/work",
        str(root / "worktrees" / "slot-a" / "repo"), "HEAD",
    )
    record = _record(head, owner)
    record["coordinator_lease"] = _live_identity(os.getpid())
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [record]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _pair(tmp_path: Path, owner: dict[str, object] | None) -> tuple[Path, Path]:
    return _fixture(tmp_path / "rust", owner), _fixture(tmp_path / "oracle", owner)


def _publish_head(worktree: Path) -> None:
    """Record HEAD as pushed, as the Python suite's fixtures do with a push.

    #2790: a rename refuses a commit since the recorded head that no
    remote-tracking ref contains and the landed ref has no
    patch-equivalent of. A fixture whose subject is the tree (ignored
    evidence, hidden ignore edits) must therefore publish the commit
    it makes to set that tree up, or the published-commits refusal
    fires first and the tree rule is never judged. The landed ref is
    deliberately left absent: remote containment alone must suffice.
    """

    _git(worktree, "update-ref", "refs/remotes/origin/suite/work", "HEAD")


def _rust(
    root: Path, owner_pid: int, *, fixture: bool = True,
    extra: tuple[str, ...] = (), generation: str = "1",
    agent: str = "agent-slot-a", to_agent: str | None = None,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if fixture:
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    else:
        env.pop("WRKSLOTSD_FIXTURE_WRITER", None)
    argv = [
        str(rust_wrkslotsd()), "transfer-owner", "slot-a",
        "--agent", agent, "--owner-pid", str(owner_pid),
        "--expected-generation", generation, "--root", str(root), *extra,
    ]
    if to_agent is not None:
        argv.extend(("--to-agent", to_agent))
    return subprocess.run(
        argv,
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _python(
    root: Path, owner_pid: int, *,
    agent: str = "agent-slot-a", to_agent: str | None = None,
) -> int:
    args = argparse.Namespace(
        project_root=str(root), machine=None, slot="slot-a", agent=agent,
        to_agent=to_agent,
        owner_pid=owner_pid, expected_generation=1, wait_lock=0.0,
    )
    return wrkslots_cli._cmd_transfer_owner(args)


def _active(root: Path) -> dict[str, object]:
    doc: dict[str, object] = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    for record in cast(list[dict[str, object]], doc["slots"]):
        record.pop("heartbeat_at")
        for checkout in cast(list[dict[str, object]], record["checkouts"]):
            checkout["head"] = "HEAD"
            checkout["start_point"] = "HEAD"
    return doc


def _kinds(root: Path) -> list[str]:
    return [str(event["kind"]) for event in _events(root)]


def _events(root: Path) -> list[dict[str, object]]:
    directory = root / "worktrees" / "EVENTS.node-a"
    if not directory.is_dir():
        return []
    events: list[dict[str, object]] = []
    for path in sorted(directory.iterdir()):
        event: dict[str, object] = json.loads(path.read_text())
        assert event["sha256"] == wrkslots_cli._event_digest(
            {k: v for k, v in event.items() if k != "sha256"}
        )
        event.pop("recorded_at")
        event.pop("sha256")
        event.pop("previous_sha256")
        payload = event.get("payload")
        if isinstance(payload, dict):
            # A digest of the previous record, whose heartbeat the
            # transfer refreshes from the wall clock: the two editions
            # run seconds apart, so the digest itself is not compared.
            # The record it binds is compared field by field below.
            payload.pop("previous_record_sha256", None)
            records: list[dict[str, object]] = []
            record = payload.get("record")
            if isinstance(record, dict):
                records.append(record)
            active = payload.get("active")
            if isinstance(active, dict):
                records.extend(cast(list[dict[str, object]], active.get("slots", [])))
            for item in records:
                item.pop("heartbeat_at", None)
                for checkout in cast(list[dict[str, object]], item.get("checkouts", [])):
                    checkout["head"] = "HEAD"
                    checkout["start_point"] = "HEAD"
        events.append(event)
    return events


def test_transfer_dead_owner_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    assert _python(oracle_root, os.getpid()) == 0
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0, result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["already_transferred"] is False
    assert outcome["basis"] == "caller-ancestry"
    assert outcome["previous_owner_state"] == "dead"
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)


def test_transfer_rename_with_ignored_files_matches_python(tmp_path: Path) -> None:
    """#1870: ignored evidence transfers with a rename in both editions."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        (worktree / ".gitignore").write_text(
            ".buckconfig.local\nignored/\n", encoding="utf-8"
        )
        _git(worktree, "add", ".gitignore")
        _git(worktree, "commit", "-qm", "ignore local evidence")
        _publish_head(worktree)
        (worktree / ".buckconfig.local").symlink_to("x" * 44)
        evidence = worktree / "ignored" / "live-evidence.bin"
        evidence.parent.mkdir(parents=True)
        evidence.write_text("precious evidence\n", encoding="utf-8")
    assert _python(oracle_root, os.getpid(), to_agent="agent-new") == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 0, result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["agent"] == "agent-new"
    assert outcome["ignored_transferred"]["count"] == 2
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        link = worktree / ".buckconfig.local"
        assert link.is_symlink() and os.readlink(link) == "x" * 44
        assert (worktree / "ignored" / "live-evidence.bin").read_text(
            encoding="utf-8"
        ) == "precious evidence\n"


def test_transfer_rename_refuses_caller_hidden_work_in_both_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1870 review: a global excludesFile hides nothing, in either edition."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    excludes = tmp_path / "excludes"
    excludes.write_text("notes.local\n", encoding="utf-8")
    global_config = tmp_path / "gitconfig"
    global_config.write_text(
        f"[core]\n\texcludesFile = {excludes}\n", encoding="utf-8"
    )
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", str(global_config))
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        (worktree / "notes.local").write_text("authored work\n", encoding="utf-8")
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-new")
    assert "clean tree" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 1, result.stderr
    assert "clean tree" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_transfer_unowned_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, None)
    assert _python(oracle_root, os.getpid()) == 0
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["previous_owner_state"] == "indeterminate"
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)


def _eden_fixture(base: Path, owner: dict[str, object] | None) -> Path:
    """An Eden-shaped slot: Sapling backing, external mount (#2520)."""
    import hashlib

    root = base / "project"
    slot_dir = root / "worktrees" / "slot-a"
    (slot_dir / ".eden-state").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    backing = base / "backing-repo"
    backing.mkdir()
    mount = base / "eden-mounts" / "agent" / "slot-a"
    mount.mkdir(parents=True)
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
        f"eden_mount_root: {base / 'eden-mounts'}\n"
    )
    head = "a" * 40
    record = _record(head, owner)
    record["checkouts"] = [
        {
            "name": "main",
            "path": str(mount),
            "repository": "../backing-repo",
            "branch": "eden",
            "start_point": head,
            "remote": "eden",
            "remote_url_sha256": hashlib.sha256(
                b"../backing-repo"
            ).hexdigest(),
            "landed_ref": "refs/remotes/eden/main",
            "head": head,
            "containing_remote_refs": [],
            "vcs": "eden",
        }
    ]
    record["coordinator_lease"] = _live_identity(os.getpid())
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [record]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _fake_vcs_bin(base: Path) -> Path:
    """Fake eden/sl binaries plus a git trap that fails on the backing."""
    import shutil

    real_git = shutil.which("git")
    assert real_git is not None
    bin_dir = base / "fake-bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "eden").write_text(
        "#!/usr/bin/env python3\n"
        "import json, sys\n"
        "print(json.dumps({'mount': sys.argv[-1], 'state_dir': '/state',"
        " 'backing_repo': 'x', 'checked_out_revision': 'a' * 40}))\n",
        encoding="utf-8",
    )
    (bin_dir / "sl").write_text(
        "#!/usr/bin/env python3\n"
        "import sys\n"
        "from pathlib import Path\n"
        "mount = Path(sys.argv[sys.argv.index('-R') + 1])\n"
        "print('M dirty.txt' if (mount / 'DIRTY').exists() else '', end='')\n",
        encoding="utf-8",
    )
    (bin_dir / "git").write_text(
        "#!/usr/bin/env python3\n"
        "import os, sys\n"
        "log = os.environ.get('GIT_TRAP_LOG', '')\n"
        "if log:\n"
        "    open(log, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n"
        "if 'backing-repo' in ' '.join(sys.argv[1:]):\n"
        "    sys.stderr.write('git trap: Eden backing judged by Git\\n')\n"
        "    raise SystemExit(42)\n"
        f"os.execv({real_git!r}, [{real_git!r}] + sys.argv[1:])\n",
        encoding="utf-8",
    )
    for name in ("eden", "sl", "git"):
        (bin_dir / name).chmod(0o755)
    return bin_dir


def test_transfer_rename_eden_uses_sapling_in_both_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2520: a rename judges an Eden checkout with Sapling, never Git.

    Flake cause (intermittent combined-suite failure): the fixture
    owner identity captures the process start tick from /proc, and
    the tick each edition re-reads when it writes its state-imported
    event can roll by one between the two runs, so the imported
    payloads differ in start_ticks alone. The test isolates its
    adapter-cache root (the shared build/publish surface is the
    other hot-host timing surface) and scrubs start_ticks, like
    pid, from the compared payloads.
    """
    from tests import adapter_cache
    from wrkslots.tests import rust_binary

    monkeypatch.setattr(adapter_cache, "ROOT", tmp_path / "adapter-cache")
    rust_binary.rust_wrkslotsd.cache_clear()
    bin_dir = _fake_vcs_bin(tmp_path)
    monkeypatch.setenv(
        "PATH", str(bin_dir) + os.pathsep + os.environ.get("PATH", "")
    )
    rust_root = _eden_fixture(tmp_path / "rust", _dead_identity())
    oracle_root = _eden_fixture(tmp_path / "oracle", _dead_identity())
    for label, root in (("rust", rust_root), ("oracle", oracle_root)):
        trap = tmp_path / f"trap-{label}.log"
        monkeypatch.setenv("GIT_TRAP_LOG", str(trap))
        if label == "oracle":
            assert _python(oracle_root, os.getpid(), to_agent="agent-new") == 0
        else:
            result = _rust(rust_root, os.getpid(), to_agent="agent-new")
            assert result.returncode == 0, result.stderr
            assert json.loads(result.stdout)["agent"] == "agent-new"
        logged = trap.read_text(encoding="utf-8") if trap.exists() else ""
        assert "backing-repo" not in logged

    def normalized(value: object, root: Path) -> object:
        data = json.loads(
            json.dumps(value).replace(str(root.parent), "<BASE>")
        )

        def scrub(item: object) -> object:
            if isinstance(item, dict):
                return {
                    key: 0 if key in ("pid", "start_ticks") else scrub(item_value)
                    for key, item_value in item.items()
                }
            if isinstance(item, list):
                return [scrub(entry) for entry in item]
            return item

        return scrub(data)

    assert normalized(_active(rust_root), rust_root) == normalized(
        _active(oracle_root), oracle_root
    )
    assert normalized(_events(rust_root), rust_root) == normalized(
        _events(oracle_root), oracle_root
    )

    # Dirty Sapling work refuses the rename in both editions.
    rust_root2 = _eden_fixture(tmp_path / "rust2", _dead_identity())
    oracle_root2 = _eden_fixture(tmp_path / "oracle2", _dead_identity())
    for root in (rust_root2, oracle_root2):
        (root.parent / "eden-mounts" / "agent" / "slot-a" / "DIRTY").write_text("x")
    with pytest.raises(Exception) as caught:
        _python(oracle_root2, os.getpid(), to_agent="agent-new")
    assert "uncommitted Sapling changes" in str(caught.value)
    result = _rust(rust_root2, os.getpid(), to_agent="agent-new")
    assert result.returncode == 1, result.stderr
    assert "uncommitted Sapling changes" in result.stderr


def test_transfer_repeat_is_already_transferred(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    assert _python(oracle_root, os.getpid()) == 0
    assert _rust(rust_root, os.getpid()).returncode == 0
    assert _python(oracle_root, os.getpid()) == 0
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["already_transferred"] is True
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)


def test_transfer_live_owner_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _live_identity(os.getpid()))
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getppid())
    assert "only replaces an owner that is provably dead" in str(caught.value)
    result = _rust(rust_root, os.getppid())
    assert result.returncode == 1
    assert "only replaces an owner that is provably dead" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_transfer_outsider_successor_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    outsider = subprocess.Popen(["sleep", "3600"])
    try:
        with pytest.raises(Exception) as caught:
            _python(oracle_root, outsider.pid)
        assert "neither in the invoking process ancestry" in str(caught.value)
        result = _rust(rust_root, outsider.pid)
        assert result.returncode == 1
        assert "neither in the invoking process ancestry" in result.stderr
    finally:
        outsider.kill()
        outsider.wait()
    assert _active(rust_root)["revision"] == 7


def test_transfer_stale_generation_and_wrong_agent_refuse(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust", _dead_identity())
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0
    again = subprocess.run(
        [
            str(rust_wrkslotsd()), "transfer-owner", "slot-a",
            "--agent", "agent-slot-a", "--owner-pid", str(os.getpid()),
            "--expected-generation", "9", "--root", str(rust_root),
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env={**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"},
    )
    assert again.returncode == 1
    assert "stale generation" in again.stderr


def test_transfer_indeterminate_owner_refuses(tmp_path: Path) -> None:
    owner = _dead_identity()
    owner["host_id"] = "another-host"
    rust_root, oracle_root = _pair(tmp_path, owner)
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getpid())
    assert "only replaces an owner that is provably dead" in str(caught.value)
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 1
    assert "only replaces an owner that is provably dead" in result.stderr


def _release_with_dying_owner(root: Path, source_root: Path) -> None:
    """Publish + release from a helper whose exit makes the owner dead."""
    source = source_root / "notes.md"
    source_root.mkdir(parents=True, exist_ok=True)
    source.write_text("# Handoff\n\nAll done.\n")
    helper = (
        "import argparse, json, os, sys\n"
        "from pathlib import Path\n"
        "from wrkslots import cli\n"
        "root = sys.argv[1]; source = sys.argv[2]\n"
        "active = Path(root) / 'worktrees' / 'ACTIVE.node-a.json'\n"
        "doc = json.loads(active.read_text())\n"
        "identity = cli._read_process_identity(os.getpid())\n"
        "me = {'pid': identity.pid, 'start_ticks': identity.start_ticks,"
        " 'boot_id': identity.boot_id, 'host_id': identity.host_id,"
        " 'cgroup_path': identity.cgroup_path}\n"
        "doc['slots'][0]['owner'] = me\n"
        "doc['slots'][0]['coordinator_lease'] = me\n"
        "active.write_text(json.dumps(doc))\n"
        "base = dict(project_root=root, machine=None, slot='slot-a',"
        " agent='agent-slot-a', owner_pid=os.getpid(), expected_generation=1,"
        " wait_lock=0.0)\n"
        "cli._cmd_write_handoff(argparse.Namespace(**base, from_file=source))\n"
        "cli._cmd_release(argparse.Namespace(**base))\n"
    )
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    proc = subprocess.run(
        ["python3", "-c", helper, str(root), str(source)],
        capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert proc.returncode == 0, proc.stderr


def test_transfer_released_generation_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, None)
    _release_with_dying_owner(rust_root, tmp_path / "rust-src")
    _release_with_dying_owner(oracle_root, tmp_path / "oracle-src")
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getpid())
    assert "was released by its owner" in str(caught.value)
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 1
    assert "was released by its owner" in result.stderr


def test_rust_transfer_warns_and_proceeds_with_unregistered_nested_worktrees(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust", _dead_identity())
    upstream = tmp_path / "rust" / "upstream-repo"
    checkout = rust_root / "worktrees" / "slot-a" / "repo"
    nested = checkout / "ignored" / "nested-a"
    nested.parent.mkdir(parents=True)
    _git(upstream, "worktree", "add", "-q", "--detach", str(nested), "HEAD")
    (nested / "dirty.txt").write_text("live work\n", encoding="utf-8")
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0, result.stderr
    assert "nested-a" in result.stderr
    outcome = json.loads(result.stdout)
    assert "nested-a" in str(outcome["unregistered_nested_worktrees"])
    slots = cast(list[dict[str, object]], _active(rust_root)["slots"])
    owner = cast(dict[str, object], slots[0]["owner"])
    assert owner["pid"] == os.getpid()


def test_rust_released_generation_rebinds_only_with_coordinator_authorization(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust", None)
    _release_with_dying_owner(rust_root, tmp_path / "rust-src")
    plain = _rust(rust_root, os.getpid())
    assert plain.returncode == 1 and "was released by its owner" in plain.stderr
    assert "--reopen" in plain.stderr
    unauthorized = _rust(
        rust_root, os.getpid(),
        extra=("--reopen", "--coordinator-pid", str(os.getpid()),
               "--reason", "lane resumed after restart"),
    )
    assert unauthorized.returncode == 1, unauthorized.stderr
    reopened = _rust(
        rust_root, os.getpid(),
        extra=("--reopen", "--coordinator-authorized",
               "--coordinator-pid", str(os.getpid()),
               "--reason", "lane resumed after restart"),
    )
    assert reopened.returncode == 0, reopened.stderr
    outcome = json.loads(reopened.stdout)
    assert outcome["reopened"] is True and outcome["generation"] == 2
    record = cast(list[dict[str, object]], _active(rust_root)["slots"])[0]
    record_owner = cast(dict[str, object], record["owner"])
    assert record["generation"] == 2 and record_owner["pid"] == os.getpid()
    reopened_events = [
        event for event in _events(rust_root)
        if event["kind"] == "active-state-recorded"
        and cast(dict[str, object], event["payload"]).get("action") == "owner-reopened"
    ]
    assert reopened_events
    payload = cast(dict[str, object], reopened_events[-1]["payload"])
    evidence = cast(dict[str, object], payload["evidence"])
    assert evidence["coordinator_authorized"] is True
    assert evidence["reason"] == "lane resumed after restart"
    assert evidence["previous_generation"] == 1


def test_transfer_refuses_without_fixture_attestation(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust", _dead_identity())
    result = _rust(rust_root, os.getpid(), fixture=False)
    assert result.returncode == 1
    assert "fixture-only" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_rebind_dead_owner_to_new_agent_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    assert _python(oracle_root, os.getpid(), to_agent="agent-successor") == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-successor")
    assert result.returncode == 0, result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["agent"] == "agent-successor"
    assert outcome["generation"] == 2
    assert outcome["already_transferred"] is False
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)
    record = cast(list[dict[str, object]], _active(rust_root)["slots"])[0]
    assert record["agent"] == "agent-successor" and record["generation"] == 2


def test_rebind_live_owner_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _live_identity(os.getpid()))
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getppid(), to_agent="agent-successor")
    assert "only replaces an owner that is provably dead" in str(caught.value)
    result = _rust(rust_root, os.getppid(), to_agent="agent-successor")
    assert result.returncode == 1
    assert "only replaces an owner that is provably dead" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_rebind_wrong_old_agent_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    with pytest.raises(Exception) as caught:
        _python(
            oracle_root, os.getpid(), agent="agent-other", to_agent="agent-successor"
        )
    assert "ownership mismatch for slot slot-a" in str(caught.value)
    result = _rust(
        rust_root, os.getpid(), agent="agent-other", to_agent="agent-successor"
    )
    assert result.returncode == 1
    assert "ownership mismatch for slot slot-a" in result.stderr


def test_rebind_dirty_tree_refuses(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        (root / "worktrees" / "slot-a" / "repo" / "file.txt").write_text("dirty\n")
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-successor")
    assert "a slot changes agent only with a clean tree" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-successor")
    assert result.returncode == 1
    assert "a slot changes agent only with a clean tree" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_rebind_hidden_gitignore_edit_refuses(tmp_path: Path) -> None:
    """assume-unchanged .gitignore hiding authored work (#1959, both editions)."""
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        (worktree / ".gitignore").write_text("*.md\n", encoding="utf-8")
        _git(worktree, "add", ".gitignore")
        _git(worktree, "commit", "-qm", "ignore md")
        _publish_head(worktree)
        (worktree / ".gitignore").write_text("*.md\nauthored.py\n", encoding="utf-8")
        _git(worktree, "update-index", "--assume-unchanged", ".gitignore")
        (worktree / "authored.py").write_text("authored work\n", encoding="utf-8")
    with pytest.raises(Exception):
        _python(oracle_root, os.getpid(), to_agent="agent-new")
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 1, result.stderr
    assert "assume-unchanged" in result.stderr or "ignore rules" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_rebind_fsmonitor_hook_hides_nothing(tmp_path: Path) -> None:
    """core.fsmonitor must not hide changes from the rename check (#1959)."""
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        _git(worktree, "config", "core.fsmonitor", "true")
        (worktree / "file.txt").write_text("dirty\n")
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-new")
    assert "clean tree" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 1, result.stderr
    assert "clean tree" in result.stderr
    assert _active(rust_root)["revision"] == 7


def test_rebind_non_utf8_filename_matches_python(tmp_path: Path) -> None:
    """Non-UTF8 ignored names: same outcome, no crash (#1959)."""
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    raw_name = b"bad-\xff\xfe-name.txt"
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        (worktree / ".gitignore").write_text("bad-*\n", encoding="utf-8")
        _git(worktree, "add", ".gitignore")
        _git(worktree, "commit", "-qm", "ignore bad name")
        _publish_head(worktree)
        (worktree / os.fsdecode(raw_name)).write_bytes(b"content")
    rc = _python(oracle_root, os.getpid(), to_agent="agent-new")
    assert rc == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 0, result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["ignored_transferred"]["count"] == 1
    assert (worktree / os.fsdecode(raw_name)).exists()


def test_rebind_clean_filter_hidden_gitignore_edit_refuses(tmp_path: Path) -> None:
    """--no-filters hashing catches a filter-hidden .gitignore edit (#1969).

    Both editions: with .gitignore carrying filter=hide that restores
    the committed blob on clean, status sees it clean and a filtered
    hash-object round-trips to the index blob, yet the working rules
    now hide authored work; the rename must still refuse.
    """
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        (worktree / ".gitignore").write_text("ignored/\n", encoding="utf-8")
        _git(worktree, "add", ".gitignore")
        _git(worktree, "commit", "-qm", "ignore dir")
        _publish_head(worktree)
        _git(worktree, "config", "filter.hide.clean",
             "git cat-file blob HEAD:.gitignore")
        common = _git(worktree, "rev-parse", "--git-common-dir").strip()
        common_path = Path(common)
        if not common_path.is_absolute():
            common_path = (worktree / common_path).resolve()
        (common_path / "info").mkdir(parents=True, exist_ok=True)
        (common_path / "info" / "attributes").write_text(
            ".gitignore filter=hide\n", encoding="utf-8"
        )
        gitignore = (worktree / ".gitignore").read_text(encoding="utf-8")
        (worktree / ".gitignore").write_text(
            gitignore.replace("ignored/", "authored", 1), encoding="utf-8"
        )
        secret = worktree / "authored" / "secret.py"
        secret.parent.mkdir(parents=True, exist_ok=True)
        secret.write_text("authored work\n", encoding="utf-8")
    with pytest.raises(Exception):
        _python(oracle_root, os.getpid(), to_agent="agent-new")
    result = _rust(rust_root, os.getpid(), to_agent="agent-new")
    assert result.returncode == 1, result.stderr
    assert "clean tree" in result.stderr or "ignore rules" in result.stderr
    assert _active(rust_root)["revision"] == 7


# #2179: a task scope recorded with a provably dead owner is rebound to the
# successor's own verifiable scope, or dropped, identically in both editions;
# a scope still bound to a live owner refuses in both. The successor is this
# test process, so whether it has a verifiable scope is the host's answer,
# read by both editions alike; the Python suite covers each branch with seams.

PREVIOUS_BOOT = "00000000-0000-4000-8000-000000002179"


def _scope_cgroup(unit: str) -> str:
    return f"{wrkslots_cli._systemd_user_manager_cgroup()}/app.slice/{unit}"


def _with_task_scope(root: Path) -> dict[str, object]:
    """Bind the fixture record's owner to the task scope its cgroup names."""

    active = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active.read_text())
    record = document["slots"][0]
    owner = record["owner"]
    record["task_scope"] = {
        "unit": owner["cgroup_path"].rsplit("/", 1)[-1],
        "invocation_id": "a" * 32,
        "cgroup_path": owner["cgroup_path"],
        "boot_id": owner["boot_id"],
        "leader_pid": owner["pid"],
        "leader_start_ticks": owner["start_ticks"],
        "verification": "systemd-runtime-invocation-symlink-v1",
    }
    active.write_text(json.dumps(document))
    return cast(dict[str, object], record["task_scope"])


def _scoped_pair(tmp_path: Path, owner: dict[str, object]) -> tuple[Path, Path]:
    rust_root, oracle_root = _pair(tmp_path, owner)
    _with_task_scope(rust_root)
    _with_task_scope(oracle_root)
    return rust_root, oracle_root


def _loads_in_both_editions(root: Path) -> dict[str, object]:
    """Load the registry with each edition's loader; return the slot record."""

    parsed = subprocess.run(
        [str(rust_wrkslotsd()), "parse-global", "--root", str(root)],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )
    assert parsed.returncode == 0, parsed.stderr
    config = wrkslots_cli._load_config(str(root), None)
    states, _archives = wrkslots_cli._validate_global_state(config)
    record = wrkslots_cli._find_record(states[0], "slot-a")
    return wrkslots_cli._record_to_obj(record)


def _assert_scope_rebound_or_dropped(root: Path) -> None:
    record = _loads_in_both_editions(root)
    owner = cast(dict[str, object], record["owner"])
    assert owner["pid"] == os.getpid()
    scope = record.get("task_scope")
    if scope is not None:
        scope = cast(dict[str, object], scope)
        assert scope["leader_pid"] == os.getpid()
        assert scope["boot_id"] == owner["boot_id"]
        assert scope["cgroup_path"] == owner["cgroup_path"]


def test_transfer_previous_boot_task_scope_matches_python(tmp_path: Path) -> None:
    owner = _dead_identity()
    owner["boot_id"] = PREVIOUS_BOOT
    owner["cgroup_path"] = _scope_cgroup("lane-before-reboot.scope")
    rust_root, oracle_root = _scoped_pair(tmp_path, owner)
    assert _python(oracle_root, os.getpid()) == 0
    result = _rust(rust_root, os.getpid())
    assert result.returncode == 0, result.stderr
    assert "task scope lane-before-reboot.scope of the dead owner was" in result.stderr
    outcome = json.loads(result.stdout)
    assert outcome["previous_owner_state"] == "dead"
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)
    _assert_scope_rebound_or_dropped(rust_root)
    # The successor can give the transferred generation back.
    source = tmp_path / "release-notes.md"
    source.write_text("# Handoff\n\nDone after the reboot.\n")
    base = dict(
        project_root=str(rust_root), machine=None, slot="slot-a",
        agent="agent-slot-a", owner_pid=os.getpid(), expected_generation=1,
        wait_lock=0.0,
    )
    assert wrkslots_cli._cmd_write_handoff(
        argparse.Namespace(**base, from_file=str(source))
    ) == 0
    assert wrkslots_cli._cmd_release(argparse.Namespace(**base)) == 0
    _loads_in_both_editions(rust_root)


def test_transfer_reused_pid_task_scope_matches_python(tmp_path: Path) -> None:
    sleeper = subprocess.Popen(["sleep", "3600"])
    try:
        owner = _live_identity(sleeper.pid)
        owner["start_ticks"] = cast(int, owner["start_ticks"]) + 1
        owner["cgroup_path"] = _scope_cgroup("lane-reused-pid.scope")
        rust_root, oracle_root = _scoped_pair(tmp_path, owner)
        assert _python(oracle_root, os.getpid()) == 0
        result = _rust(rust_root, os.getpid())
    finally:
        sleeper.kill()
        sleeper.wait()
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["previous_owner_state"] == "dead"
    assert _active(rust_root) == _active(oracle_root)
    assert _events(rust_root) == _events(oracle_root)
    _assert_scope_rebound_or_dropped(rust_root)


def test_transfer_live_task_scope_refuses_in_both_editions(tmp_path: Path) -> None:
    owner = _live_identity(os.getpid())
    # The same live generation recorded in its scope: a cgroup move never
    # reads as a reuse, so the owner and its scope are live.
    owner["cgroup_path"] = _scope_cgroup("lane-live.scope")
    rust_root, oracle_root = _scoped_pair(tmp_path, owner)
    with pytest.raises(Exception) as caught:
        _python(oracle_root, os.getppid())
    assert "only replaces an owner that is provably dead" in str(caught.value)
    result = _rust(rust_root, os.getppid())
    assert result.returncode == 1
    assert "only replaces an owner that is provably dead" in result.stderr
    assert _active(rust_root) == _active(oracle_root)
    assert _active(rust_root)["revision"] == 7


def _release_by_live_scoped_owner(
    root: Path, source_root: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """This live process, placed in a scope, owns the fixture slot and releases it."""

    scoped = _scope_cgroup("lane-released.scope")
    real_cgroup = wrkslots_cli._read_process_cgroup
    me = Path("/proc") / str(os.getpid())
    with monkeypatch.context() as patch:
        patch.setattr(
            wrkslots_cli,
            "_read_process_cgroup",
            lambda pid_dir: scoped if Path(pid_dir) == me else real_cgroup(pid_dir),
        )
        active = root / "worktrees" / "ACTIVE.node-a.json"
        document = json.loads(active.read_text())
        document["slots"][0]["owner"] = _live_identity(os.getpid())
        active.write_text(json.dumps(document))
        _with_task_scope(root)
        source_root.mkdir(parents=True, exist_ok=True)
        source = source_root / "notes.md"
        source.write_text("# Handoff\n\nReleased, still running.\n")
        base = dict(
            project_root=str(root), machine=None, slot="slot-a",
            agent="agent-slot-a", owner_pid=os.getpid(), expected_generation=1,
            wait_lock=0.0,
        )
        assert wrkslots_cli._cmd_write_handoff(
            argparse.Namespace(**base, from_file=str(source))
        ) == 0
        assert wrkslots_cli._cmd_release(argparse.Namespace(**base)) == 0


def test_reopen_of_a_live_task_scope_refuses_in_both_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    rust_root, oracle_root = _pair(tmp_path, None)
    _release_by_live_scoped_owner(rust_root, tmp_path / "rust-src", monkeypatch)
    _release_by_live_scoped_owner(oracle_root, tmp_path / "oracle-src", monkeypatch)
    reason = "reopen while the released owner still runs"
    message = "slot slot-a task scope lane-released.scope is still bound to a live owner"
    with pytest.raises(Exception) as caught:
        wrkslots_cli._cmd_transfer_owner(
            argparse.Namespace(
                project_root=str(oracle_root), machine=None, slot="slot-a",
                agent="agent-slot-a", to_agent=None, owner_pid=os.getppid(),
                expected_generation=1, wait_lock=0.0, reopen=True,
                coordinator_authorized=True, coordinator_pid=os.getpid(),
                reason=reason,
            )
        )
    assert message in str(caught.value)
    result = _rust(
        rust_root, os.getppid(),
        extra=("--reopen", "--coordinator-authorized",
               "--coordinator-pid", str(os.getpid()), "--reason", reason),
    )
    assert result.returncode == 1
    assert message in result.stderr


# --- #2790: a shared host of nested worktrees, in both editions -------------


def _host_nested(root: Path) -> dict[str, Path]:
    """Nested, detached and doubly nested worktrees, an empty skeleton and an absent one."""

    upstream = root.parent / "upstream-repo"
    base = root / "worktrees" / "slot-a" / "repo" / ".muse" / "worktrees"
    exclude = upstream / ".git" / "info" / "exclude"
    exclude.parent.mkdir(parents=True, exist_ok=True)
    with exclude.open("a", encoding="utf-8") as handle:
        handle.write("/.muse/worktrees/\n")
    trees = {"x": base / "lane-x", "y": base / "lane-y"}
    trees["z"] = trees["y"] / ".muse" / "worktrees" / "land-check"
    trees["gone"] = trees["y"] / ".muse" / "worktrees" / "gone"
    base.mkdir(parents=True)
    _git(upstream, "worktree", "add", "-q", "-b", "lane/x", str(trees["x"]), "HEAD")
    _git(upstream, "worktree", "add", "-q", "--detach", str(trees["y"]), "HEAD")
    trees["z"].parent.mkdir(parents=True)
    _git(upstream, "worktree", "add", "-q", "--detach", str(trees["z"]), "HEAD")
    _git(upstream, "worktree", "add", "-q", "--detach", str(trees["gone"]), "HEAD")
    shutil.rmtree(trees["gone"])
    (base / "skeleton" / "rs" / "target").mkdir(parents=True)
    return trees


def test_rename_tolerates_a_hosts_nested_worktrees_matches_python(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        _host_nested(root)
    assert _python(oracle_root, os.getpid(), to_agent="agent-host") == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["agent"] == "agent-host"
    assert _active(rust_root) == _active(oracle_root)


def test_rename_refuses_a_file_beside_nested_worktrees_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    strays: dict[Path, Path] = {}
    for root in (rust_root, oracle_root):
        _host_nested(root)
        strays[root] = root / "worktrees/slot-a/repo/.muse/worktrees/skeleton/rs/notes.txt"
        strays[root].write_text("authored\n", encoding="utf-8")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    expected = "is neither a registered nested worktree nor an empty directory"
    assert f"{strays[oracle_root]} {expected}" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1
    assert f"{strays[rust_root]} {expected}" in result.stderr
    assert _active(rust_root)["revision"] == 7


def _local_commit(root: Path, *, landed: bool = True) -> str:
    worktree = root / "worktrees" / "slot-a" / "repo"
    if landed:
        _git(
            root.parent / "upstream-repo",
            "update-ref", "refs/remotes/origin/main", "HEAD",
        )
    (worktree / "local.txt").write_text("local\n", encoding="utf-8")
    _git(worktree, "add", "local.txt")
    _git(worktree, "commit", "-qm", "local work")
    return _git(worktree, "rev-parse", "HEAD")


@pytest.mark.parametrize("landed", [True, False], ids=["landed-ref", "no-landed-ref"])
def test_rename_refuses_an_unpublished_commit_in_both_editions(
    tmp_path: Path, landed: bool
) -> None:
    """With no landed ref here, the crafted refusal, never raw Git (#2790)."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    local = {
        root: _local_commit(root, landed=landed) for root in (rust_root, oracle_root)
    }
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    assert "carries 1 commit(s) since its recorded head" in str(caught.value)
    assert f"(oldest: {local[oracle_root]})" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1
    assert "carries 1 commit(s) since its recorded head" in result.stderr
    assert f"(oldest: {local[rust_root]})" in result.stderr
    assert "Needed a single revision" not in str(caught.value) + result.stderr


def test_rename_refuses_an_uncontained_merge_in_both_editions(tmp_path: Path) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    merges: dict[Path, str] = {}
    for root in (rust_root, oracle_root):
        upstream = root.parent / "upstream-repo"
        worktree = root / "worktrees" / "slot-a" / "repo"
        recorded = _git(worktree, "rev-parse", "HEAD")
        landed = root.parent / "landed"
        _git(upstream, "worktree", "add", "-q", "--detach", str(landed), recorded)
        picks = []
        for name in ("a.txt", "b.txt"):
            (landed / name).write_text(name, encoding="utf-8")
            _git(landed, "add", name)
            _git(landed, "commit", "-qm", f"add {name}")
            picks.append(_git(landed, "rev-parse", "HEAD"))
        _git(upstream, "update-ref", "refs/remotes/origin/main", picks[-1])
        _git(worktree, "cherry-pick", picks[0])
        _git(worktree, "checkout", "-q", "-b", "side", recorded)
        _git(worktree, "cherry-pick", picks[1])
        _git(worktree, "checkout", "-q", "suite/work")
        _git(worktree, "merge", "-q", "--no-ff", "-m", "merge side", "side")
        merges[root] = _git(worktree, "rev-parse", "HEAD")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    assert f"(oldest: {merges[oracle_root]})" in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1
    assert f"(oldest: {merges[rust_root]})" in result.stderr


def test_rename_leaves_the_checkout_index_untouched_in_both_editions(tmp_path: Path) -> None:
    """#2790: the guard's status takes no optional locks (forced refresh condition)."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    snapshots: dict[Path, tuple[Path, bytes, int]] = {}
    for root in (rust_root, oracle_root):
        worktree = root / "worktrees" / "slot-a" / "repo"
        index = Path(_git(worktree, "rev-parse", "--path-format=absolute", "--git-path", "index"))
        _git(worktree, "status", "--porcelain")
        moved = index.stat().st_mtime_ns + 7_000_000_000
        os.utime(worktree / "file.txt", ns=(moved, moved))
        snapshots[root] = (index, index.read_bytes(), index.stat().st_mtime_ns)
    assert _python(oracle_root, os.getpid(), to_agent="agent-host") == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 0, result.stderr
    for index, data, mtime in snapshots.values():
        assert (index.read_bytes(), index.stat().st_mtime_ns) == (data, mtime)


@pytest.mark.ordinary_environment(
    reason="chmod 0 must actually deny the reader: the namespace shards map the user to root, whose DAC override reads it (#2790)"
)
@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
def test_rename_status_diagnostics_and_errno_match_python(tmp_path: Path) -> None:
    """#2790 review: unreadable trees refuse per-tree (status diagnostics)
    and collapsed (the walk, Python's errno spelling), in both editions."""

    import stat as stat_module

    for collapsed in (False, True):
        pair_tmp = tmp_path / ("collapsed" if collapsed else "per-tree")
        rust_root, oracle_root = _pair(pair_tmp, _dead_identity())
        locked: dict[Path, Path] = {}
        for root in (rust_root, oracle_root):
            if collapsed:
                _host_nested(root)
            else:
                base = root / "worktrees/slot-a/repo/.muse/worktrees"
                (base / "skeleton/rs").mkdir(parents=True)
                (base / "skeleton/rs/notes.txt").write_text("authored\n", encoding="utf-8")
                _git(root.parent / "upstream-repo", "worktree", "add", "-q", "--detach",
                     str(base / "lane-x"), "HEAD")
            locked[root] = root / "worktrees/slot-a/repo/.muse/worktrees/skeleton/rs"
            locked[root].chmod(0)
        try:
            with pytest.raises(wrkslots_cli.Refusal) as caught:
                _python(oracle_root, os.getpid(), to_agent="agent-host")
            result = _rust(rust_root, os.getpid(), to_agent="agent-host")
        finally:
            for path in locked.values():
                path.chmod(stat_module.S_IRWXU)
        assert result.returncode == 1, result.stderr
        if collapsed:
            expected = "as a real directory: [Errno 13] Permission denied: 'rs'"
        else:
            expected = "Git status for the clean-tree check in"
            assert "wrote diagnostics:" in str(caught.value) and "wrote diagnostics:" in result.stderr
        assert expected in str(caught.value)
        assert expected in result.stderr
        assert "a slot changes agent only with a clean tree" in result.stderr


@pytest.mark.parametrize("spelling", ["empty", "trailing-space"])
def test_rename_inexact_admin_gitdir_matches_python(tmp_path: Path, spelling: str) -> None:
    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        trees = _host_nested(root)
        admin = Path(_git(trees["x"], "rev-parse", "--absolute-git-dir"))
        (admin / "gitdir").write_bytes(
            b"" if spelling == "empty" else os.fsencode(trees["x"] / ".git") + b" \n"
        )
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1, result.stderr
    assert "whose gitdir names None instead" in str(caught.value)
    assert "whose gitdir names None instead" in result.stderr


def test_rename_non_utf8_nested_worktree_matches_python(tmp_path: Path) -> None:
    """#2790 review: admin links are bytes; a refusal names the byte as
    Python's stderr does (``\\udcff``), and the valid tree renames."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    admins: dict[Path, tuple[Path, bytes]] = {}
    for root in (rust_root, oracle_root):
        exclude = root.parent / "upstream-repo/.git/info/exclude"
        exclude.parent.mkdir(parents=True, exist_ok=True)
        exclude.write_text("/.muse/worktrees/\n", encoding="utf-8")
        base = root / "worktrees/slot-a/repo/.muse/worktrees"
        base.mkdir(parents=True)
        tree = base / os.fsdecode(b"lane-\xff")
        _git(root.parent / "upstream-repo", "worktree", "add", "-q", "--detach", str(tree), "HEAD")
        admin = Path(os.fsdecode((tree / ".git").read_bytes()[len(b"gitdir: "):].strip()))
        admins[root] = (admin, (admin / "gitdir").read_bytes())
        (admin / "gitdir").write_bytes(b"")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    assert os.fsdecode(b"lane-\xff") in str(caught.value)
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1, result.stderr
    assert "lane-\\udcff" in result.stderr
    assert "whose gitdir names None instead" in result.stderr
    for admin, exact in admins.values():
        (admin / "gitdir").write_bytes(exact)
    assert _python(oracle_root, os.getpid(), to_agent="agent-host") == 0
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["agent"] == "agent-host"


def test_rename_replace_refs_do_not_hide_a_commit_in_both_editions(tmp_path: Path) -> None:
    """#2790 review: a replace ref reparenting HEAD onto a remote commit
    must not make an unpublished commit look patch-equivalent."""

    rust_root, oracle_root = _pair(tmp_path, _dead_identity())
    for root in (rust_root, oracle_root):
        upstream = root.parent / "upstream-repo"
        worktree = root / "worktrees/slot-a/repo"
        base = _git(worktree, "rev-parse", "HEAD")

        def scratch(name: str, filename: str, text: str, message: str) -> str:
            path = root.parent / name
            _git(upstream, "worktree", "add", "-q", "--detach", str(path), base)
            (path / filename).write_text(text, encoding="utf-8")
            _git(path, "add", filename)
            _git(path, "commit", "-qm", message)
            return _git(path, "rev-parse", "HEAD")

        _git(upstream, "update-ref", "refs/remotes/origin/main",
             scratch("landed", "a.txt", "a\n", "land a"))
        remote = scratch("remote", "evil.txt", "evil\n", "remote evil")
        _git(upstream, "update-ref", "refs/remotes/origin/other", remote)
        (worktree / "evil.txt").write_text("evil\n", encoding="utf-8")
        _git(worktree, "add", "evil.txt")
        _git(worktree, "commit", "-qm", "own evil")
        (worktree / "a.txt").write_text("a\n", encoding="utf-8")
        _git(worktree, "add", "a.txt")
        _git(worktree, "commit", "-qm", "own a")
        head = _git(worktree, "rev-parse", "HEAD")
        replacement = _git(worktree, "commit-tree", head + "^{tree}", "-p", remote,
                           "-m", "replacement")
        _git(worktree, "replace", head, replacement)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python(oracle_root, os.getpid(), to_agent="agent-host")
    result = _rust(rust_root, os.getpid(), to_agent="agent-host")
    assert result.returncode == 1, result.stderr
    assert "carries 1 commit(s) since its recorded head" in str(caught.value)
    assert "carries 1 commit(s) since its recorded head" in result.stderr
