"""Differential: wrkslotsd create against the Python create mutation.

#562 rust-primary-wrkslots slice 34, the ninth writer slice. The
Python oracle is `_cmd_create` on a copy of the fixture registry; the
Rust writer runs on the original. Resulting HOLD records and
`slot-held` events must match apart from the wall-clock stamps (and
the event digest, re-verified with the Python digest function).
Temporary fixture registries only: writers are never pointed at a
live registry before the edition cutover.
"""

from __future__ import annotations

import argparse
import contextlib
import io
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
HOLD_NAME = "HOLD.6.node-a.slot-a.json"


def _git(cwd: Path, *args: str) -> str:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        {
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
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
    _git(path, "init", "-q", "-b", "main")
    (path / "file.txt").write_text("one\n")
    _git(path, "add", "file.txt")
    _git(path, "commit", "-q", "-m", "one")
    return _git(path, "rev-parse", "HEAD")


def _record(head: str) -> dict[str, object]:
    identity = {
        "pid": 123,
        "start_ticks": 1123,
        "boot_id": "boot-1",
        "host_id": "host-1",
        "cgroup_path": "/user.slice/session.scope",
    }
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
        "owner": identity,
        "coordinator_lease": identity,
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


def _wire_origin(upstream: Path) -> None:
    _git(upstream, "remote", "add", "origin", str(upstream))
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")


def _fixture(base: Path) -> Path:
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
    _wire_origin(upstream)
    _git(
        upstream, "worktree", "add", "-q", "-b", "suite/work",
        str(root / "worktrees" / "slot-a" / "repo"), "HEAD",
    )
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 7, "slots": [_record(head)]})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 3, "records": []})
    )
    return root


def _rust(root: Path, slot: str, reason: str, *, fixture: bool = True) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if fixture:
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    else:
        env.pop("WRKSLOTSD_FIXTURE_WRITER", None)
    return subprocess.run(
        [str(rust_wrkslotsd()), "hold", slot, "--reason", reason, "--root", str(root)],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _python(root: Path, slot: str, reason: str) -> int:
    args = argparse.Namespace(
        project_root=str(root), machine=None, slot=slot, reason=reason, wait_lock=0.0
    )
    return wrkslots_cli._cmd_hold(args)


def _pair(tmp_path: Path) -> tuple[Path, Path]:
    return _fixture(tmp_path / "rust"), _fixture(tmp_path / "oracle")


def _hold_record(root: Path) -> dict[str, object] | None:
    path = root / "worktrees" / HOLD_NAME
    if not path.exists():
        return None
    record: dict[str, object] = json.loads(path.read_text())
    record.pop("held_at")
    return record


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
        # Each fixture pair has its own Git history, so commit ids differ.
        payload = event.get("payload")
        if isinstance(payload, dict):
            active = payload.get("active")
            if isinstance(active, dict):
                for record in active.get("slots", []):
                    for checkout in record.get("checkouts", []):
                        checkout["head"] = "HEAD"
                        checkout["start_point"] = "HEAD"
        events.append(event)
    return events




def _empty_fixture(base: Path) -> Path:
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
    _repo(upstream)
    _wire_origin(upstream)
    return root


def _rust_create(
    root: Path,
    *,
    slot: str = "slot-b",
    branch: str = "suite/new",
    agent: str = "agent-new",
    fixture: bool = True,
    authorized: bool = True,
    representation: str = "config",
    slot_type: str = "agent",
    attach_branch: bool = False,
    start: str | None = None,
    path_prefix: Path | None = None,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    if fixture:
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    else:
        env.pop("WRKSLOTSD_FIXTURE_WRITER", None)
    if path_prefix is not None:
        env["PATH"] = f"{path_prefix}{os.pathsep}{env['PATH']}"
    args = [
        str(rust_wrkslotsd()), "create", slot, "--slot-type", slot_type,
        "--agent", agent, "--task", "task-1", "--purpose", "testing",
        "--owner-pid", str(os.getpid()), "--coordinator-pid", str(os.getpid()),
        "--repo", "repo=../upstream-repo", "--branch", f"repo={branch}",
        "--representation", representation,
        "--machine", "node-a", "--root", str(root),
    ]
    if start is not None:
        args.extend(["--start", f"repo={start}"])
    if attach_branch:
        args.append("--attach-branch")
    if authorized:
        args.insert(args.index("--agent"), "--coordinator-authorized")
    return subprocess.run(
        args, cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env
    )


def _python_create(
    root: Path,
    *,
    slot: str = "slot-b",
    branch: str = "suite/new",
    agent: str = "agent-new",
    slot_type: str = "agent",
    attach_branch: bool = False,
    start: str | None = None,
) -> int:
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot=slot, slot_type=slot_type,
        coordinator_authorized=True, agent=agent, task="task-1",
        purpose="testing", owner_pid=os.getpid(), coordinator_pid=os.getpid(),
        task_scope_unit=None, task_scope_invocation_id=None,
        repo=["repo=../upstream-repo"], remote=[], remote_url=[],
        branch=[f"repo={branch}"], start=[] if start is None else [f"repo={start}"],
        attach_branch=attach_branch, override_disk_floor=False,
        representation="config", format="human", wait_lock=0.0,
    )
    return wrkslots_cli._cmd_create(args)


def _active_doc(root: Path) -> dict[str, object]:
    doc: dict[str, object] = json.loads((root / "worktrees" / "ACTIVE.node-a.json").read_text())
    for record in cast(list[dict[str, object]], doc["slots"]):
        record.pop("created_at")
        record.pop("heartbeat_at")
        for checkout in cast(list[dict[str, object]], record["checkouts"]):
            checkout["head"] = "HEAD"
            checkout["start_point"] = "HEAD"
            checkout["remote_url_sha256"] = "URLSHA"
    return doc


def _kinds(root: Path) -> list[str]:
    return [str(event["kind"]) for event in _events(root)]


def test_create_matches_python(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    oracle_root = _empty_fixture(tmp_path / "oracle")
    assert _python_create(oracle_root) == 0
    result = _rust_create(rust_root)
    assert result.returncode == 0, result.stderr
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    assert _kinds(rust_root) == _kinds(oracle_root)
    assert "active-state-recorded" in _kinds(rust_root)
    checkout = rust_root / "worktrees" / "slot-b" / "repo"
    assert (checkout / "file.txt").read_text() == "one\n"
    assert not list((rust_root / "worktrees").glob("CREATE.*.journal"))


def test_create_duplicate_slot_refuses(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    oracle_root = _empty_fixture(tmp_path / "oracle")
    assert _python_create(oracle_root) == 0
    assert _rust_create(rust_root).returncode == 0
    with pytest.raises(Exception):
        _python_create(oracle_root)
    result = _rust_create(rust_root)
    assert result.returncode == 1


def test_create_existing_branch_refuses(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    oracle_root = _empty_fixture(tmp_path / "oracle")
    assert _python_create(oracle_root, branch="suite/work") == 0
    assert _rust_create(rust_root, branch="suite/work").returncode == 0
    assert _python_create(oracle_root, slot="slot-c", branch="suite/work2", agent="agent-two") == 0
    # suite/work2 now exists in the oracle upstream only; use a branch that
    # exists in both histories: create slot-c in rust too, then reuse its branch.
    assert _rust_create(rust_root, slot="slot-c", branch="suite/work2", agent="agent-two").returncode == 0
    with pytest.raises(Exception) as caught:
        _python_create(oracle_root, slot="slot-d", branch="suite/work2", agent="agent-three")
    assert "local branch already exists" in str(caught.value)
    result = _rust_create(rust_root, slot="slot-d", branch="suite/work2", agent="agent-three")
    assert result.returncode == 1
    assert "local branch already exists" in result.stderr


def test_create_without_coordinator_authorization_refuses(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    result = _rust_create(rust_root, authorized=False)
    assert result.returncode == 1
    assert "coordinator assignment" in result.stderr
    assert not (rust_root / "worktrees" / "slot-b").exists()


def test_create_hook_failure_records_journal(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    config = rust_root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
    )
    result = _rust_create(rust_root)
    assert result.returncode == 1
    assert "post-provision hook 0" in result.stderr
    journals = list((rust_root / "worktrees").glob("CREATE.*.journal"))
    assert len(journals) == 1
    journal = json.loads(journals[0].read_text())
    failure = cast(dict[str, object], journal["hook_failure"])
    assert failure["status"] == "failed"
    assert failure["hook_index"] == 0
    assert failure["returncode"] == 3
    # The hook's stderr belongs in the refusal, not the journal, where
    # recovery refuses it as impossible completion details.
    assert "detail" not in failure
    assert "hook-broken" in result.stderr
    assert not (rust_root / "worktrees" / "ACTIVE.node-a.json").exists() or (
        "slot-b" not in json.loads((rust_root / "worktrees" / "ACTIVE.node-a.json").read_text())["slots"]
    )


def _harness_fixture(base: Path) -> Path:
    root = _empty_fixture(base)
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text()
        + "layout: nested\nharness_repo: app\nproduct_repos: [repo]\n"
    )
    return root


def _rust_create_harness(
    root: Path,
    *,
    repos: list[str],
    branches: list[str] | None = None,
    include: bool = False,
    reason: str | None = None,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    args = [
        str(rust_wrkslotsd()), "create", "slot-b", "--slot-type", "agent",
        "--coordinator-authorized",
        "--agent", "agent-new", "--task", "task-1", "--purpose", "testing",
        "--owner-pid", str(os.getpid()), "--coordinator-pid", str(os.getpid()),
        "--machine", "node-a", "--root", str(root),
    ]
    for item in repos:
        args += ["--repo", item]
    for item in branches or []:
        args += ["--branch", item]
    if include:
        args.append("--include-harness-checkout-i-know-this-is-heavy")
    if reason is not None:
        args += ["--harness-checkout-reason", reason]
    return subprocess.run(
        args, cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env
    )


def _python_create_harness(
    root: Path,
    *,
    repos: list[str],
    branches: list[str] | None = None,
    include: bool = False,
    reason: str | None = None,
) -> int:
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot="slot-b", slot_type="agent",
        coordinator_authorized=True, agent="agent-new", task="task-1",
        purpose="testing", owner_pid=os.getpid(), coordinator_pid=os.getpid(),
        task_scope_unit=None, task_scope_invocation_id=None,
        repo=repos, remote=[], remote_url=[],
        branch=branches or [], start=[], override_disk_floor=False,
        representation="config", format="human", wait_lock=0.0,
        include_harness_checkout=include, harness_checkout_reason=reason,
    )
    return wrkslots_cli._cmd_create(args)


def test_create_harness_repo_refuses_without_heavy_opt_in(tmp_path: Path) -> None:
    rust_root = _harness_fixture(tmp_path / "rust")
    oracle_root = _harness_fixture(tmp_path / "oracle")
    with pytest.raises(Exception) as caught:
        _python_create_harness(oracle_root, repos=["app=../upstream-repo"])
    result = _rust_create_harness(rust_root, repos=["app=../upstream-repo"])
    assert result.returncode == 1
    assert str(caught.value) in result.stderr
    _assert_no_create_side_effects(rust_root)


def test_create_harness_flags_validate_like_python(tmp_path: Path) -> None:
    rust_root = _harness_fixture(tmp_path / "rust")
    oracle_root = _harness_fixture(tmp_path / "oracle")
    cases = [
        (["app=../upstream-repo"], True, None,
         "--include-harness-checkout-i-know-this-is-heavy requires"),
        (["app=../upstream-repo"], False, "needed",
         "--harness-checkout-reason requires"),
        (["zzz=../upstream-repo"], False, None,
         "not declared as product repos in harness mode"),
    ]
    for repos, include, reason, needle in cases:
        with pytest.raises(Exception) as caught:
            _python_create_harness(oracle_root, repos=repos, include=include, reason=reason)
        result = _rust_create_harness(rust_root, repos=repos, include=include, reason=reason)
        assert result.returncode == 1
        assert needle in str(caught.value)
        assert needle in result.stderr
        _assert_no_create_side_effects(rust_root)


def test_create_harness_checkout_with_flags_matches_python(tmp_path: Path) -> None:
    rust_root = _harness_fixture(tmp_path / "rust")
    oracle_root = _harness_fixture(tmp_path / "oracle")
    assert _python_create_harness(
        oracle_root,
        repos=["app=../upstream-repo"], branches=["app=suite/new"],
        include=True, reason="suite setup",
    ) == 0
    result = _rust_create_harness(
        rust_root,
        repos=["app=../upstream-repo"], branches=["app=suite/new"],
        include=True, reason="suite setup",
    )
    assert result.returncode == 0, result.stderr
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    record = _active_doc(rust_root)["slots"][0]  # type: ignore[index]
    assert isinstance(record, dict)
    assert record["harness_checkout_reason"] == "suite setup"


def test_create_refuses_without_fixture_attestation(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "plain")
    result = _rust_create(rust_root, fixture=False)
    assert result.returncode == 1
    assert "fixture-only" in result.stderr
    assert not (rust_root / "worktrees" / "slot-b").exists()


def _assert_no_create_side_effects(root: Path) -> None:
    assert not (root / "worktrees" / "slot-b").exists()
    assert not list((root / "worktrees").glob("CREATE.*.journal"))
    assert not (root / "worktrees" / "ACTIVE.node-a.json").exists()


def test_create_config_image_refuses_without_side_effects(tmp_path: Path) -> None:
    # config -> image must refuse, never fall through to a plain
    # worktree (the create fail-open the resolution hook closes).
    rust_root = _empty_fixture(tmp_path / "rust")
    config = rust_root / ".wrkslots.yml"
    config.write_text(config.read_text() + "slot_representation: image\n")
    result = _rust_create(rust_root)
    assert result.returncode == 1, result.stderr
    assert "slot-image provisioning stays with the Python edition" in result.stderr
    _assert_no_create_side_effects(rust_root)


def test_create_explicit_image_refuses_without_side_effects(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    result = _rust_create(rust_root, representation="image")
    assert result.returncode == 1, result.stderr
    assert "slot-image provisioning stays with the Python edition" in result.stderr
    _assert_no_create_side_effects(rust_root)


def test_create_config_image_explicit_worktree_proceeds(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    config = rust_root / ".wrkslots.yml"
    config.write_text(config.read_text() + "slot_representation: image\n")
    result = _rust_create(rust_root, representation="worktree")
    assert result.returncode == 0, result.stderr
    checkout = rust_root / "worktrees" / "slot-b" / "repo"
    assert (checkout / "file.txt").read_text() == "one\n"


def test_create_invalid_representation_refuses(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    result = _rust_create(rust_root, representation="bogus")
    assert result.returncode == 1, result.stderr
    assert "--representation must be config, worktree, or image, not 'bogus'" in result.stderr
    _assert_no_create_side_effects(rust_root)


def _identity_fixture(base: Path, *, extra: str = "", extension: bool = True) -> Path:
    """An empty fixture whose repository has a submodule and an identity configured (#1096).

    The repository owner has run the one-time ``extensions.worktreeConfig``
    enable in the main checkout (#2600), unless ``extension`` is false.
    """

    root = _empty_fixture(base)
    leaf = base / "leaf-repo"
    _repo(leaf)
    upstream = base / "upstream-repo"
    _git(upstream, "-c", "protocol.file.allow=always", "submodule", "add", "-q", str(leaf), "leaf")
    _git(upstream, "commit", "-q", "-m", "add leaf")
    if extension:
        _git(upstream, "config", "extensions.worktreeConfig", "true")
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text()
        + "identity: {name: Slot Bot, email: slot-bot@example.invalid}\n"
        + "post_provision_hooks:\n"
        + "  - 'git -c protocol.file.allow=always submodule update --init --quiet'\n"
        + extra
    )
    return root


def _identity_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.startswith("identity: ")]


def _config_list(cwd: Path, *scope: str) -> list[str]:
    return sorted(
        line for line in _git(cwd, "config", *scope, "--list").splitlines()
        if line.startswith(("user.", "extensions."))
    )


def test_create_identity_matches_python(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    rust_root = _identity_fixture(tmp_path / "rust")
    oracle_root = _identity_fixture(tmp_path / "oracle")
    capsys.readouterr()
    assert _python_create(oracle_root) == 0
    oracle_lines = _identity_lines(capsys.readouterr().err)
    result = _rust_create(rust_root)
    assert result.returncode == 0, result.stderr
    assert _identity_lines(result.stderr) == oracle_lines == [
        "identity: checkout=repo worktree config: Slot Bot <slot-bot@example.invalid>",
        "identity: checkout=repo submodule=leaf: set",
    ]
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    for root in (rust_root, oracle_root):
        checkout = root / "worktrees" / "slot-b" / "repo"
        shared = root.parent / "upstream-repo" / ".git" / "config"
        assert _config_list(checkout, "--worktree") == [
            "user.email=slot-bot@example.invalid", "user.name=Slot Bot",
        ]
        assert _config_list(checkout / "leaf", "--local") == [
            "user.email=slot-bot@example.invalid", "user.name=Slot Bot",
        ]
        assert _config_list(checkout, "--file", str(shared)) == [
            "extensions.worktreeconfig=true",
        ]


def test_create_identity_refusal_matches_python(tmp_path: Path) -> None:
    rust_root = _identity_fixture(tmp_path / "rust")
    oracle_root = _identity_fixture(tmp_path / "oracle")
    for root in (rust_root, oracle_root):
        upstream = root.parent / "upstream-repo"
        _git(upstream, "config", "core.worktree", str(upstream))
    with pytest.raises(Exception) as caught:
        _python_create(oracle_root)
    result = _rust_create(rust_root)
    assert result.returncode == 1
    for text in (str(caught.value), result.stderr):
        assert "which also sets core.worktree" in text
        assert "remove identity from the configuration" in text
    for root in (rust_root, oracle_root):
        assert not (root / "worktrees" / "slot-b").exists()
        assert not list((root / "worktrees").glob("CREATE.*.journal"))


def test_create_identity_shared_extension_off_refuses_both(tmp_path: Path) -> None:
    """#2600: neither edition writes a shared repo's common config."""
    rust_root = _identity_fixture(tmp_path / "rust", extension=False)
    oracle_root = _identity_fixture(tmp_path / "oracle", extension=False)
    befores: dict[Path, bytes] = {}
    for root in (rust_root, oracle_root):
        shared = root.parent / "upstream-repo" / ".git" / "config"
        befores[root] = shared.read_bytes()
    with pytest.raises(Exception) as caught:
        _python_create(oracle_root)
    result = _rust_create(rust_root)
    assert result.returncode == 1, result.stderr
    for text in (str(caught.value), result.stderr):
        assert "git config extensions.worktreeConfig true" in text
        assert "remove identity from the configuration" in text
    for root in (rust_root, oracle_root):
        shared = root.parent / "upstream-repo" / ".git" / "config"
        assert shared.read_bytes() == befores[root]
        assert not (root / "worktrees" / "slot-b").exists()


def _submodule_repo_identity_fixture(base: Path) -> Path:
    """A fixture whose repository is itself a submodule (#1941).

    The superproject is `base` itself, its submodule sits at
    `upstream-repo` (module git dir under `.git/modules/`), and the
    wrkslots root is `base/project` with an identity configured.
    """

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
        "identity: {name: Slot Bot, email: slot-bot@example.invalid}\n"
    )
    child = base / "child-source"
    _repo(child)
    _git(base, "init", "-q", "-b", "main")
    (base / "super.txt").write_text("super\n")
    _git(base, "add", "super.txt")
    _git(base, "commit", "-q", "-m", "super base")
    _git(
        base, "-c", "protocol.file.allow=always",
        "submodule", "add", "-q", str(child), "upstream-repo",
    )
    _git(base, "commit", "-q", "-m", "add upstream submodule")
    return root


def test_create_identity_skips_submodule_repo_matches_python(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    rust_root = _submodule_repo_identity_fixture(tmp_path / "rust")
    oracle_root = _submodule_repo_identity_fixture(tmp_path / "oracle")
    capsys.readouterr()
    assert _python_create(oracle_root) == 0
    oracle_lines = _identity_lines(capsys.readouterr().err)
    result = _rust_create(rust_root)
    assert result.returncode == 0, result.stderr
    assert _identity_lines(result.stderr) == oracle_lines == [
        "identity: WARNING checkout=repo: not set: repository is a shared "
        "submodule git dir; extensions.worktreeConfig is never enabled "
        "there, identity skipped"
    ]
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    for root in (rust_root, oracle_root):
        module_config = (
            root.parent / ".git" / "modules" / "upstream-repo" / "config"
        )
        assert "worktreeConfig" not in module_config.read_text()
        checkout = root / "worktrees" / "slot-b" / "repo"
        assert (checkout / "file.txt").read_text() == "one\n"


def test_create_hooks_see_the_slot_type_in_both_editions(tmp_path: Path) -> None:
    """#1122: every post-provision hook sees WRKSLOTS_SLOT_TYPE."""

    roots = {edition: _empty_fixture(tmp_path / edition) for edition in ("rust", "python")}
    for root in roots.values():
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + "post_provision_hooks:\n  - 'printf %s \"$WRKSLOTS_SLOT_TYPE\" > slot-type'\n"
        )
    assert _python_create(roots["python"]) == 0
    result = _rust_create(roots["rust"])
    assert result.returncode == 0, result.stderr
    for root in roots.values():
        assert (root / "worktrees" / "slot-b" / "repo" / "slot-type").read_text() == "agent"


def test_create_hands_on_a_variable_that_is_not_text_in_both_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#705: a value or a name that isn't UTF-8 stops neither edition, and a hook gets the value unchanged."""

    monkeypatch.setitem(os.environb, b"X", b"\xffback")
    monkeypatch.setitem(os.environb, b"\xffname", b"text")
    roots = {edition: _empty_fixture(tmp_path / edition) for edition in ("rust", "python")}
    for root in roots.values():
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text() + "post_provision_hooks:\n  - 'printf %s \"$X\" > value'\n"
        )
    assert _python_create(roots["python"]) == 0
    result = _rust_create(roots["rust"])
    assert result.returncode == 0, result.stderr
    assert _active_doc(roots["rust"]) == _active_doc(roots["python"])
    for root in roots.values():
        assert (root / "worktrees" / "slot-b" / "repo" / "value").read_bytes() == b"\xffback"


def test_create_hook_ignores_the_callers_git_directory_in_both_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#1768 parity: a submodule hook runs in its checkout even when the
    caller exports GIT_DIR (a bare mirror) and GIT_WORK_TREE (another tree)."""

    roots: dict[str, Path] = {}
    for edition in ("rust", "python"):
        base = tmp_path / edition
        root = _empty_fixture(base)
        upstream = base / "upstream-repo"
        leaf = base / "leaf-repo"
        _repo(leaf)
        _git(
            upstream, "-c", "protocol.file.allow=always",
            "submodule", "add", str(leaf), "leaf",
        )
        _git(upstream, "add", ".gitmodules", "leaf")
        _git(upstream, "commit", "-q", "-m", "add leaf")
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + "post_provision_hooks:\n"
            + "  - 'git -c protocol.file.allow=always submodule update --init --recursive'\n"
        )
        roots[edition] = root
    for edition, root in roots.items():
        base = tmp_path / edition
        monkeypatch.setenv("GIT_WORK_TREE", str(base / "leaf-repo"))
        # GIT_DIR must name a bare repository for the reported failure; the
        # upstream's own .git is not bare, so point at a bare clone instead.
        mirror = base / "mirror.git"
        _git(base, "clone", "-q", "--bare", str(base / "upstream-repo"), str(mirror))
        monkeypatch.setenv("GIT_DIR", str(mirror))
        if edition == "python":
            assert _python_create(root) == 0
        else:
            result = _rust_create(root)
            assert result.returncode == 0, result.stderr
    assert _active_doc(roots["rust"]) == _active_doc(roots["python"])
    for root in roots.values():
        checkout = root / "worktrees" / "slot-b" / "repo"
        assert (checkout / "leaf" / "file.txt").read_text() == "one\n"


def test_create_hook_slot_types_entry_matches_python(tmp_path: Path) -> None:
    """#1122 parity: both editions run an agent-scoped mapping hook for an agent slot."""

    roots = {edition: _empty_fixture(tmp_path / edition) for edition in ("rust", "python")}
    for root in roots.values():
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + "post_provision_hooks:\n"
            + "  - {command: 'printf ran > agent-hook', slot_types: [agent]}\n"
        )
    assert _python_create(roots["python"]) == 0
    result = _rust_create(roots["rust"])
    assert result.returncode == 0, result.stderr
    for root in roots.values():
        assert (root / "worktrees" / "slot-b" / "repo" / "agent-hook").read_text() == "ran"
    assert _active_doc(roots["rust"]) == _active_doc(roots["python"])
    assert _kinds(roots["rust"]) == _kinds(roots["python"])


def test_create_hook_slot_types_select_by_type_in_both_editions(tmp_path: Path) -> None:
    """#1122 parity: scoped hooks run in only their slot types in both editions."""

    roots = {edition: _empty_fixture(tmp_path / edition) for edition in ("rust", "python")}
    hook_lines = (
        "post_provision_hooks:\n"
        "  - 'printf x >> everywhere-hooks'\n"
        "  - {command: 'printf ran > agent-only', slot_types: [agent]}\n"
        "  - {command: 'printf ran > validate-only', slot_types: [validate]}\n"
    )
    for root in roots.values():
        config = root / ".wrkslots.yml"
        config.write_text(config.read_text() + hook_lines)
    for edition, root in roots.items():
        for slot, branch, agent, slot_type in (
            ("slot-b", "suite/new", "agent-new", "agent"),
            ("slot-c", "suite/new-validate", "agent-validate", "validate"),
        ):
            if edition == "python":
                assert _python_create(root, slot=slot, branch=branch, agent=agent, slot_type=slot_type) == 0
            else:
                result = _rust_create(root, slot=slot, branch=branch, agent=agent, slot_type=slot_type)
                assert result.returncode == 0, result.stderr
    assert _active_doc(roots["rust"]) == _active_doc(roots["python"])
    assert _kinds(roots["rust"]) == _kinds(roots["python"])
    for root in roots.values():
        agent_checkout = root / "worktrees" / "slot-b" / "repo"
        validate_checkout = root / "worktrees" / "validate" / "slot-c" / "repo"
        assert (agent_checkout / "agent-only").read_text() == "ran"
        assert not (agent_checkout / "validate-only").exists()
        assert (agent_checkout / "everywhere-hooks").read_text() == "x"
        assert (validate_checkout / "validate-only").read_text() == "ran"
        assert not (validate_checkout / "agent-only").exists()
        assert (validate_checkout / "everywhere-hooks").read_text() == "x"


def test_create_validate_root_stamps_record_in_both_editions(tmp_path: Path) -> None:
    """#2698: a validate row records its configured root, an agent row never does.

    Placement alone is not the record: without the stamp a later reader
    resolves the row as legacy, so the ACTIVE document and the
    ``slot-created`` event record must both carry it in both editions.
    """

    tmp_path = tmp_path.resolve()  # the root must not resolve through a symlink
    roots: dict[str, Path] = {}
    scratches: dict[str, Path] = {}
    for edition in ("rust", "python"):
        base = tmp_path / edition
        root = _empty_fixture(base)
        scratch = base / "scratch-root"
        scratch.mkdir()
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + f"validate_root: {scratch}\n"
            + f"min_wrkslots_version: {wrkslots_cli.VALIDATE_ROOT_MIN_VERSION}\n"
            # Explicit, so the fixture never depends on the real home
            # directory's default Eden root.
            + f"eden_mount_root: {base / 'eden-mounts'}\n"
        )
        roots[edition] = root
        scratches[edition] = scratch
        for slot, branch, agent, slot_type in (
            ("slot-b", "suite/new", "agent-new", "agent"),
            ("slot-c", "suite/new-validate", "agent-validate", "validate"),
        ):
            if edition == "python":
                assert _python_create(
                    root, slot=slot, branch=branch, agent=agent, slot_type=slot_type
                ) == 0
            else:
                result = _rust_create(
                    root, slot=slot, branch=branch, agent=agent, slot_type=slot_type
                )
                assert result.returncode == 0, result.stderr

    def normalised(edition: str) -> dict[str, object]:
        # The editions' scratch roots differ; everything else must not.
        text = json.dumps(_active_doc(roots[edition]), sort_keys=True)
        return cast(
            dict[str, object],
            json.loads(text.replace(str(scratches[edition]), "<scratch-root>")),
        )

    assert normalised("rust") == normalised("python")
    assert _kinds(roots["rust"]) == _kinds(roots["python"])
    for edition, root in roots.items():
        scratch = scratches[edition]
        rows = {
            str(row["slot"]): row
            for row in cast(list[dict[str, object]], _active_doc(root)["slots"])
        }
        assert "validate_root" not in rows["slot-b"], edition
        assert rows["slot-c"]["validate_root"] == str(scratch), edition
        checkouts = cast(list[dict[str, object]], rows["slot-c"]["checkouts"])
        assert checkouts[0]["path"] == str(scratch / "slot-c" / "repo"), edition
        assert (scratch / "slot-c" / "repo" / "file.txt").read_text() == "one\n"
        created = {
            str(payload["slot"]): cast(dict[str, object], payload["record"])
            for event in _events(root)
            if event["kind"] == "active-state-recorded"
            for payload in [cast(dict[str, object], event["payload"])]
            if payload.get("action") == "slot-created"
        }
        assert set(created) == {"slot-b", "slot-c"}, edition
        assert "validate_root" not in created["slot-b"], edition
        assert created["slot-c"]["validate_root"] == str(scratch), edition


def _setup_pushed_local_branch(base: Path, branch: str, *, stale: bool = False) -> tuple[Path, str]:
    root = _empty_fixture(base)
    upstream = base / "upstream-repo"
    # Create branch at main, push a commit to a bare remote so origin/<branch> exists.
    remote = base / "origin.git"
    _git(base, "init", "--bare", "-q", str(remote))
    _git(upstream, "remote", "set-url", "origin", str(remote))
    _git(upstream, "push", "-q", "origin", "main")
    _git(upstream, "checkout", "-q", "-b", branch)
    (upstream / "branch.txt").write_text("v1\n")
    _git(upstream, "add", "branch.txt")
    _git(upstream, "commit", "-q", "-m", "v1")
    v1_sha = _git(upstream, "rev-parse", "HEAD")
    _git(upstream, "push", "-q", "origin", branch)
    expected_sha = v1_sha
    if stale:
        # Advance remote branch via a second commit, then reset local branch back to v1.
        (upstream / "branch.txt").write_text("v2\n")
        _git(upstream, "add", "branch.txt")
        _git(upstream, "commit", "-q", "-m", "v2")
        expected_sha = _git(upstream, "rev-parse", "HEAD")
        _git(upstream, "push", "-q", "origin", branch)
        _git(upstream, "reset", "--hard", "-q", v1_sha)
    _git(upstream, "checkout", "-q", "main")
    _git(upstream, "fetch", "-q", "origin")
    return root, expected_sha


def test_create_attach_branch_attaches_pushed_branch_and_matches_python(
    tmp_path: Path,
) -> None:
    rust_root, rust_tip = _setup_pushed_local_branch(
        tmp_path / "rust", "suite/existing", stale=True
    )
    oracle_root, oracle_tip = _setup_pushed_local_branch(
        tmp_path / "oracle", "suite/existing", stale=True
    )

    # Without --attach-branch, both editions refuse the existing local branch.
    with pytest.raises(wrkslots_cli.Refusal, match="local branch already exists: suite/existing"):
        _python_create(oracle_root, branch="suite/existing")
    refused = _rust_create(rust_root, branch="suite/existing")
    assert refused.returncode != 0
    assert "local branch already exists: suite/existing" in refused.stderr

    # With --attach-branch, both attach at the authoritative remote tip (v2, not stale v1).
    assert _python_create(oracle_root, branch="suite/existing", attach_branch=True) == 0
    attached = _rust_create(rust_root, branch="suite/existing", attach_branch=True)
    assert attached.returncode == 0, attached.stderr
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    assert _kinds(rust_root) == _kinds(oracle_root)
    assert _git(oracle_root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == oracle_tip
    assert _git(rust_root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == rust_tip


def test_create_attach_branch_refuses_unpushed_and_checked_out_branches(
    tmp_path: Path,
) -> None:
    # Unpushed local branch refuses in both editions even with --attach-branch.
    for edition in ("oracle", "rust"):
        base = tmp_path / f"unpushed-{edition}"
        root = _empty_fixture(base)
        upstream = base / "upstream-repo"
        remote = base / "origin.git"
        _git(base, "init", "--bare", "-q", str(remote))
        _git(upstream, "remote", "set-url", "origin", str(remote))
        _git(upstream, "push", "-q", "origin", "main")
        _git(upstream, "checkout", "-q", "-b", "suite/unpushed")
        (upstream / "local.txt").write_text("unpushed\n")
        _git(upstream, "add", "local.txt")
        _git(upstream, "commit", "-q", "-m", "unpushed")
        _git(upstream, "checkout", "-q", "main")
        if edition == "oracle":
            with pytest.raises(wrkslots_cli.Refusal, match="not contained in any ref on remote"):
                _python_create(root, branch="suite/unpushed", attach_branch=True)
        else:
            result = _rust_create(root, branch="suite/unpushed", attach_branch=True)
            assert result.returncode != 0
            assert "not contained in any ref on remote" in result.stderr

    # A pushed branch already checked out in the primary worktree refuses in both editions.
    for edition in ("oracle", "rust"):
        base = tmp_path / f"checked-out-{edition}"
        root, _tip = _setup_pushed_local_branch(base, "suite/live")
        _git(base / "upstream-repo", "checkout", "-q", "suite/live")
        if edition == "oracle":
            with pytest.raises(wrkslots_cli.Refusal, match="already checked out in another worktree"):
                _python_create(root, branch="suite/live", attach_branch=True)
        else:
            result = _rust_create(root, branch="suite/live", attach_branch=True)
            assert result.returncode != 0
            assert "already checked out in another worktree" in result.stderr


def test_create_attach_branch_creates_new_branch_normally(tmp_path: Path) -> None:
    rust_root = _empty_fixture(tmp_path / "rust")
    oracle_root = _empty_fixture(tmp_path / "oracle")
    assert _python_create(oracle_root, branch="suite/brand-new", attach_branch=True) == 0
    result = _rust_create(rust_root, branch="suite/brand-new", attach_branch=True)
    assert result.returncode == 0, result.stderr
    assert _active_doc(rust_root) == _active_doc(oracle_root)


# Interrupted attach creates: the journal has to carry the attach across
# editions, classification, resume and abort.  Each case stops a real
# create at `git worktree add`, after its journal and event copies are
# durable and before the worktree exists, because that's the crash
# window where the pre-existing branch stands on its own.

_JOURNAL_NAME = "CREATE.6.node-a.6.slot-b.journal"
_OLD_PLANNED_KEYS = {
    "name", "destination", "repository", "branch", "start_point",
    "remote", "remote_url_sha256", "landed_ref",
}


def _journal_doc(root: Path) -> dict[str, object]:
    doc: dict[str, object] = json.loads((root / "worktrees" / _JOURNAL_NAME).read_text())
    return doc


def _planned_doc(root: Path) -> dict[str, object]:
    planned = cast(list[dict[str, object]], _journal_doc(root)["planned"])
    assert len(planned) == 1
    return planned[0]


def _fail_worktree_add_bin(base: Path) -> Path:
    """A git shim that refuses `worktree add` and delegates everything else."""
    real_git = shutil.which("git")
    assert real_git is not None
    bin_dir = base / "fail-add-bin"
    bin_dir.mkdir(parents=True)
    (bin_dir / "git").write_text(
        "#!/usr/bin/env python3\n"
        "import os, sys\n"
        "args = sys.argv[1:]\n"
        "if any(args[i:i + 2] == ['worktree', 'add'] for i in range(len(args))):\n"
        "    sys.stderr.write('fixture stopped create at git worktree add\\n')\n"
        "    raise SystemExit(1)\n"
        f"os.execv({real_git!r}, [{real_git!r}] + args)\n",
        encoding="utf-8",
    )
    (bin_dir / "git").chmod(0o755)
    return bin_dir


def _interrupted_python_create(
    root: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    branch: str,
    attach_branch: bool = True,
) -> None:
    def stopped(
        _self: object, *_args: object, attach_existing: bool = False
    ) -> str:
        raise wrkslots_cli.Refusal(
            f"fixture stopped create at git worktree add attach={attach_existing}"
        )

    with monkeypatch.context() as patch:
        patch.setattr(wrkslots_cli._GitVcs, "add_worktree", stopped)
        with pytest.raises(wrkslots_cli.Refusal, match="fixture stopped create"):
            _python_create(root, branch=branch, attach_branch=attach_branch)
    assert _journal_doc(root)["created"] == []


def _classify_both(root: Path) -> None:
    """Both editions classify the interrupted journal for another slot."""
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(root), "classify-create-journals",
                "slot-c", "--agent", "agent-other", "--slot-type", "agent",
                "--format", "json",
            ]
        )
    assert rc == 0, buffer.getvalue()
    result = subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals", "slot-c",
            "--agent", "agent-other", "--slot-type", "agent",
            "--machine", "node-a", "--root", str(root), "--format", "json",
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=900, env=dict(os.environ),
    )
    assert result.returncode == 0, result.stderr


def _python_recover(root: Path, *, abort: bool = False) -> tuple[int, str]:
    args = [
        "--project-root", str(root), "recover", "--slot", "slot-b",
        "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
    ]
    if abort:
        args.append("--abort-create")
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(args)
    return rc, out.getvalue() + err.getvalue()


def _rust_recover(root: Path, *, abort: bool = False) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    args = [
        str(rust_wrkslotsd()), "recover", "--slot", "slot-b",
        "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
        "--machine", "node-a", "--root", str(root),
    ]
    if abort:
        args.append("--abort-create")
    return subprocess.run(
        args, cwd=AU_ROOT, capture_output=True, text=True, check=False,
        timeout=900, env=env,
    )


def _as_written_by_0_24_0(root: Path, edition: str) -> None:
    """Rewrite a real interrupted journal as the 0.24.0 writers left it.

    Python wrote ``attach_existing`` on every planned checkout and no
    reader understood it.  Rust recorded no attach state at all, wrote
    ``task_scope: null`` for an unscoped create, and journaled a failed
    hook's stderr as ``detail`` beside its return code.  Neither wrote a
    version floor.  The journal file and every event-log copy change
    together, with the chain re-hashed, so provenance judges the
    journal the old writer actually left rather than a tampered one.
    """

    def transform(journal: dict[str, object]) -> None:
        journal.pop("x", None)
        for item in cast(list[dict[str, object]], journal["planned"]):
            if edition == "python":
                item["attach_existing"] = item.get("attach_existing") is True
            else:
                item.pop("attach_existing", None)
        if edition == "rust":
            journal["task_scope"] = None
            failure = journal.get("hook_failure")
            if isinstance(failure, dict) and failure.get("status") == "failed":
                failure["detail"] = "hook-broken"

    path = root / "worktrees" / _JOURNAL_NAME
    journal = _journal_doc(root)
    transform(journal)
    path.write_text(json.dumps(journal, indent=2, sort_keys=True) + "\n")
    events = sorted((root / "worktrees" / "EVENTS.node-a").glob("*.json"))
    previous = "0" * 64
    for event_path in events:
        event: dict[str, object] = json.loads(event_path.read_text())
        payload = event.get("payload")
        if isinstance(payload, dict):
            embedded = payload.get("journal")
            if isinstance(embedded, dict) and embedded.get("kind") == "create":
                transform(cast(dict[str, object], embedded))
        event["previous_sha256"] = previous
        core = {k: v for k, v in event.items() if k != "sha256"}
        event["sha256"] = wrkslots_cli._event_digest(core)
        previous = str(event["sha256"])
        event_path.write_text(json.dumps(event, indent=2, sort_keys=True) + "\n")


def test_interrupted_attach_create_recovers_across_editions(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Rust writes the journal; both editions classify it and Python,
    # which owns create resume, finishes the attach at the remote tip
    # rather than the stale local one the branch still sits at.
    rust_base = tmp_path / "rust"
    rust_root, rust_tip = _setup_pushed_local_branch(rust_base, "suite/existing", stale=True)
    stale = _git(rust_base / "upstream-repo", "rev-parse", "refs/heads/suite/existing")
    assert stale != rust_tip
    stopped = _rust_create(
        rust_root, branch="suite/existing", attach_branch=True,
        path_prefix=_fail_worktree_add_bin(rust_base),
    )
    assert stopped.returncode != 0, stopped.stdout
    assert _journal_doc(rust_root)["created"] == []
    assert _planned_doc(rust_root)["attach_existing"] is True
    assert _journal_doc(rust_root)["x"] == {"min_wrkslots_version": "0.24.1"}
    assert "task_scope" not in _journal_doc(rust_root)
    assert not (rust_root / "worktrees" / "slot-b" / "repo").exists()
    _classify_both(rust_root)
    rc, text = _python_recover(rust_root)
    assert rc == 0, text
    assert _git(rust_root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == rust_tip
    assert not (rust_root / "worktrees" / _JOURNAL_NAME).exists()

    # The same crash window from the Python writer, read by Rust first.
    oracle_base = tmp_path / "oracle"
    oracle_root, oracle_tip = _setup_pushed_local_branch(
        oracle_base, "suite/existing", stale=True
    )
    _interrupted_python_create(oracle_root, monkeypatch, branch="suite/existing")
    assert _planned_doc(oracle_root)["attach_existing"] is True
    assert _journal_doc(oracle_root)["x"] == {"min_wrkslots_version": "0.24.1"}
    _classify_both(oracle_root)
    rc, text = _python_recover(oracle_root)
    assert rc == 0, text
    assert (
        _git(oracle_root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD")
        == oracle_tip
    )


def test_ordinary_create_journal_keeps_the_old_shape(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # An older reader has to keep reading ordinary journals, so neither
    # edition adds the field or the floor where no attach happened.
    oracle_root = _empty_fixture(tmp_path / "oracle")
    _interrupted_python_create(
        oracle_root, monkeypatch, branch="suite/new", attach_branch=False
    )
    assert set(_planned_doc(oracle_root)) == _OLD_PLANNED_KEYS
    assert "x" not in _journal_doc(oracle_root)
    _classify_both(oracle_root)
    rc, text = _python_recover(oracle_root)
    assert rc == 0, text

    rust_base = tmp_path / "rust"
    rust_root = _empty_fixture(rust_base)
    stopped = _rust_create(rust_root, path_prefix=_fail_worktree_add_bin(rust_base))
    assert stopped.returncode != 0, stopped.stdout
    assert set(_planned_doc(rust_root)) == _OLD_PLANNED_KEYS
    assert "x" not in _journal_doc(rust_root)
    assert "task_scope" not in _journal_doc(rust_root)
    _classify_both(rust_root)
    rc, text = _python_recover(rust_root)
    assert rc == 0, text
    assert (rust_root / "worktrees" / "slot-b" / "repo" / "file.txt").exists()


def test_abort_never_deletes_a_pre_existing_pushed_branch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Before the worktree add the stale branch still sits at its own
    # tip, which isn't the recorded remote start.  Abort leaves the
    # create's journal and slot behind and doesn't judge the branch.
    base = tmp_path / "before-add"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    stale = _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing")
    assert stale != tip
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert not (root / "worktrees" / _JOURNAL_NAME).exists()
    assert not (root / "worktrees" / "slot-b").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == stale

    # After the worktree add, a failing hook leaves the checkout at the
    # remote tip.  Rust refuses create abort outright and touches
    # nothing; Python removes the worktree it made and leaves the
    # branch the create didn't make standing at that tip.
    base = tmp_path / "after-add"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
    )
    result = _rust_create(root, branch="suite/existing", attach_branch=True)
    assert result.returncode != 0
    assert _planned_doc(root)["attach_existing"] is True
    assert _git(root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == tip
    _classify_both(root)
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert (root / "worktrees" / "slot-b" / "repo").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert not (root / "worktrees" / "slot-b").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip


def test_attach_resume_reproves_the_branch_before_resetting_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A branch that gained unpushed commits while the journal sat
    # interrupted must not be reset to the recorded start.
    base = tmp_path / "unpushed"
    root, _tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    upstream = base / "upstream-repo"
    tree = _git(upstream, "rev-parse", "refs/heads/suite/existing^{tree}")
    unpushed = _git(
        upstream, "commit-tree", tree, "-p", "refs/heads/suite/existing",
        "-m", "unpushed",
    )
    _git(upstream, "update-ref", "refs/heads/suite/existing", unpushed)
    rc, text = _python_recover(root)
    assert rc != 0, text
    assert "not contained in any ref on remote" in text
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert not (root / "worktrees" / "slot-b" / "repo").exists()
    assert _git(upstream, "rev-parse", "refs/heads/suite/existing") == unpushed

    # A branch checked out elsewhere in the meantime refuses the same way.
    base = tmp_path / "checked-out"
    root, _tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    _git(base / "upstream-repo", "checkout", "-q", "suite/existing")
    rc, text = _python_recover(root)
    assert rc != 0, text
    assert "already checked out in another worktree" in text
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert not (root / "worktrees" / "slot-b" / "repo").exists()


def test_0_24_0_journals_recover_or_refuse_without_guessing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The journal that broke main: 0.24.0's Python writer wrote
    # attach_existing on an ordinary create, so neither edition could
    # read any interrupted create it left.  It classifies and recovers now.
    root = _empty_fixture(tmp_path / "python-ordinary")
    _interrupted_python_create(root, monkeypatch, branch="suite/new", attach_branch=False)
    _as_written_by_0_24_0(root, "python")
    assert _planned_doc(root)["attach_existing"] is False
    _classify_both(root)
    rc, text = _python_recover(root)
    assert rc == 0, text
    assert (root / "worktrees" / "slot-b" / "repo" / "file.txt").exists()

    # Its attach journal recorded the state, just without a floor, so
    # that one resumes the attach rather than merely parsing.
    base = tmp_path / "python-attach"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    _as_written_by_0_24_0(root, "python")
    assert _planned_doc(root)["attach_existing"] is True
    assert "x" not in _journal_doc(root)
    _classify_both(root)
    rc, text = _python_recover(root)
    assert rc == 0, text
    assert _git(root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == tip

    # 0.24.0's Rust writer recorded no attach state, so its attach
    # journal is indistinguishable from an ordinary create whose branch
    # appeared.  Resume refuses it fail-closed instead of guessing that
    # a reset is safe, and abort refuses it too while the branch sits at
    # its stale tip rather than the recorded start, because custody
    # isn't the moved-branch contract.
    base = tmp_path / "rust-attach"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    stale = _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing")
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    _as_written_by_0_24_0(root, "rust")
    assert "attach_existing" not in _planned_doc(root)
    assert _journal_doc(root)["task_scope"] is None
    rc, text = _python_recover(root)
    assert rc != 0, text
    assert "without its registered path" in text
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert not (root / "worktrees" / "slot-b" / "repo").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == stale
    assert stale != tip
    rc, text = _python_recover(root, abort=True)
    assert rc != 0, text
    assert "moved from" in text
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == stale

    # A stateless ordinary journal from that writer isn't collateral:
    # the null task scope reads as none recorded and the create resumes.
    root = _empty_fixture(tmp_path / "rust-ordinary")
    _interrupted_python_create(root, monkeypatch, branch="suite/new", attach_branch=False)
    _as_written_by_0_24_0(root, "rust")
    _classify_both(root)
    rc, text = _python_recover(root)
    assert rc == 0, text

    # Its hook-failure journals journaled the hook's stderr beside the
    # return code, which recovery used to refuse outright.  The writer
    # doesn't do that any more, and the journals it left still abort.
    root = _empty_fixture(tmp_path / "rust-hook")
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
    )
    assert _rust_create(root).returncode != 0
    _as_written_by_0_24_0(root, "rust")
    failure = cast(dict[str, object], _journal_doc(root)["hook_failure"])
    assert failure["detail"] == "hook-broken"
    _classify_both(root)
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert not (root / "worktrees" / "slot-b").exists()


def test_planned_attach_field_compatibility(monkeypatch: pytest.MonkeyPatch) -> None:
    base: dict[str, object] = {
        "name": "repo",
        "destination": "worktrees/slot-b/repo",
        "repository": "../upstream-repo",
        "branch": "suite/existing",
        "start_point": "a" * 40,
        "remote": "origin",
        "remote_url_sha256": "b" * 64,
        "landed_ref": "refs/remotes/origin/main",
    }
    # Old journal, broken-main explicit false, and a recorded attach.
    assert not wrkslots_cli._planned_from_obj(base, "planned").attach_existing
    assert not wrkslots_cli._planned_from_obj(
        {**base, "attach_existing": False}, "planned"
    ).attach_existing
    assert wrkslots_cli._planned_from_obj(
        {**base, "attach_existing": True}, "planned"
    ).attach_existing
    # Exact keys stay exact: only this one known boolean is optional.
    for bad in ("yes", 1, None):
        with pytest.raises(wrkslots_cli.StateError, match="must be a boolean"):
            wrkslots_cli._planned_from_obj({**base, "attach_existing": bad}, "planned")
    with pytest.raises(wrkslots_cli.StateError, match="unknown future_field"):
        wrkslots_cli._planned_from_obj({**base, "future_field": True}, "planned")
    # Writers record an attach and nothing else.
    ordinary = wrkslots_cli._planned_from_obj(base, "planned")
    assert set(wrkslots_cli._planned_to_obj(ordinary)) == _OLD_PLANNED_KEYS
    attach = wrkslots_cli._planned_from_obj({**base, "attach_existing": True}, "planned")
    assert wrkslots_cli._planned_to_obj(attach)["attach_existing"] is True
    # A reader at 0.24.0 refuses an attach journal by version, naming
    # both versions, before exact keys can misclassify it.
    monkeypatch.setattr(wrkslots_cli, "VERSION", "0.24.0")
    with pytest.raises(
        wrkslots_cli.StateError, match=r"requires wrkslots 0\.24\.1 or later"
    ):
        wrkslots_cli._journal_forward_compatible(
            {"x": {"min_wrkslots_version": wrkslots_cli._CREATE_ATTACH_MIN_VERSION}},
            "create journal",
        )
    wrkslots_cli._journal_forward_compatible({}, "create journal")


def test_stateless_attach_abort_keeps_an_up_to_date_pushed_branch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Cold-review probes: no journal evidence tells these apart.

    An up-to-date branch before the worktree add, and a stale one the
    add already reset to the remote tip, both sit exactly at the
    recorded start in a journal that never recorded an attach.  The
    same-name remote-tracking branch is the surviving evidence that
    the local branch was pushed, so abort keeps it in both cases.
    Rust refuses create abort outright and touches nothing first.
    """

    # Up to date, before the add: local, remote-tracking and the
    # recorded start are one commit.
    base = tmp_path / "up-to-date"
    root, tip = _setup_pushed_local_branch(base, "suite/existing")
    _interrupted_python_create(root, monkeypatch, branch="suite/existing")
    _as_written_by_0_24_0(root, "rust")
    assert "attach_existing" not in _planned_doc(root)
    assert _planned_doc(root)["start_point"] == tip
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip
    # Resume still won't guess that resetting the branch is safe.
    rc, text = _python_recover(root)
    assert rc != 0, text
    assert "without its registered path" in text
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert not (root / "worktrees" / _JOURNAL_NAME).exists()
    assert not (root / "worktrees" / "slot-b").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip

    # Stale, after the add: a failing hook leaves the checkout at the
    # remote tip, with the broken writer's null scope and hook detail.
    base = tmp_path / "after-add"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
    )
    assert _rust_create(root, branch="suite/existing", attach_branch=True).returncode != 0
    _as_written_by_0_24_0(root, "rust")
    assert "attach_existing" not in _planned_doc(root)
    assert _planned_doc(root)["start_point"] == tip
    assert _git(root / "worktrees" / "slot-b" / "repo", "rev-parse", "HEAD") == tip
    _classify_both(root)
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    assert (root / "worktrees" / "slot-b" / "repo").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert not (root / "worktrees" / "slot-b").exists()
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip

    # The guard is the remote-tracking branch, not a blanket refusal to
    # clean up: an ordinary provisional branch with no same-name remote
    # branch still goes away with its aborted create.
    base = tmp_path / "ordinary"
    root = _empty_fixture(base)
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
    )
    with pytest.raises(wrkslots_cli.Refusal, match="post-provision hook"):
        _python_create(root, branch="suite/new", attach_branch=False)
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    gone = subprocess.run(
        ["git", "-C", str(base / "upstream-repo"), "show-ref", "--verify", "--quiet",
         "refs/heads/suite/new"],
        capture_output=True, text=True, check=False,
    )
    assert gone.returncode == 1


def test_abort_deletes_only_a_branch_it_can_prove_the_create_made(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Custody, where remote evidence alone can't settle it.

    A merged branch whose remote branch was deleted and pruned is
    contained only in the landed ref, exactly as a provisional branch
    there is, so the reflog carries the proof instead.  A prune during
    removal mustn't erase protection preflight already saw, and an
    ordinary collision the abort keeps gets named rather than left
    silently for the retry to trip over.
    """

    def contained_only(base: Path) -> tuple[Path, str]:
        root, tip = _setup_pushed_local_branch(base, "suite/existing")
        upstream = base / "upstream-repo"
        _git(upstream, "checkout", "-q", "main")
        _git(upstream, "merge", "-q", "--ff-only", "suite/existing")
        (upstream / "file.txt").write_text("two\n")
        _git(upstream, "add", "file.txt")
        _git(upstream, "commit", "-q", "-m", "two")
        _git(upstream, "push", "-q", "origin", "main")
        _git(upstream, "push", "-q", "origin", "--delete", "suite/existing")
        _git(upstream, "fetch", "-q", "--prune", "origin")
        return root, tip

    def failing_hook(root: Path) -> None:
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + "post_provision_hooks:\n  - 'echo hook-broken >&2; exit 3'\n"
        )

    for label, after_add in (("contained-before", False), ("contained-after", True)):
        base = tmp_path / label
        root, tip = contained_only(base)
        if after_add:
            failing_hook(root)
            with pytest.raises(wrkslots_cli.Refusal, match="post-provision hook"):
                _python_create(root, branch="suite/existing", attach_branch=True)
        else:
            _interrupted_python_create(root, monkeypatch, branch="suite/existing")
        _as_written_by_0_24_0(root, "rust")
        assert "attach_existing" not in _planned_doc(root)
        assert _planned_doc(root)["start_point"] == tip
        refused = _rust_recover(root, abort=True)
        assert refused.returncode != 0
        assert "Python edition" in refused.stderr
        rc, text = _python_recover(root, abort=True)
        assert rc == 0, text
        assert "kept branch suite/existing" in text
        assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip

    # A concurrent fetch --prune during worktree removal erases the
    # remote-tracking branch preflight saw.  Either decision keeps the
    # branch, so the prune changes nothing.
    base = tmp_path / "pruned-mid-abort"
    root, tip = _setup_pushed_local_branch(base, "suite/existing", stale=True)
    failing_hook(root)
    assert _rust_create(root, branch="suite/existing", attach_branch=True).returncode != 0
    _as_written_by_0_24_0(root, "rust")
    original = wrkslots_cli._GitVcs.remove_worktree

    def pruned(
        _self: wrkslots_cli._GitVcs, repository: Path, destination: Path, **kw: bool
    ) -> None:
        original(_self, repository, destination, **kw)
        _git(repository, "update-ref", "-d", "refs/remotes/origin/suite/existing")

    with monkeypatch.context() as patch:
        patch.setattr(wrkslots_cli._GitVcs, "remove_worktree", pruned)
        rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert "kept branch suite/existing" in text
    assert _git(base / "upstream-repo", "rev-parse", "refs/heads/suite/existing") == tip

    # An ordinary create whose name the remote already carried: the
    # abort keeps the local branch, since a pushed branch would look
    # the same, and it says so instead of leaving the retry to guess.
    base = tmp_path / "collision"
    root, _tip = _setup_pushed_local_branch(base, "suite/existing")
    upstream = base / "upstream-repo"
    main = _git(upstream, "rev-parse", "refs/remotes/origin/main")
    _git(upstream, "branch", "-D", "suite/existing")
    failing_hook(root)
    assert _rust_create(root, branch="suite/existing").returncode != 0
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert "kept branch suite/existing" in text
    assert _git(upstream, "rev-parse", "refs/heads/suite/existing") == main


def test_abort_keeps_a_branch_made_by_hand_at_the_recorded_start(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """One reflog entry isn't proof on its own: the journal dates it.

    A branch somebody made by hand at exactly the recorded sha, and
    never committed to, leaves the same single creation entry a create
    does.  It still predates the journal, so the abort keeps it.
    """

    base = tmp_path / "hand"
    root = _empty_fixture(base)
    upstream = base / "upstream-repo"
    remote = base / "origin.git"
    _git(base, "init", "--bare", "-q", str(remote))
    _git(upstream, "remote", "set-url", "origin", str(remote))
    _git(upstream, "push", "-q", "origin", "main")
    _git(upstream, "fetch", "-q", "--prune", "origin")
    main = _git(upstream, "rev-parse", "refs/remotes/origin/main")
    env = dict(os.environ)
    env["GIT_COMMITTER_DATE"] = "2000-01-01T00:00:00Z"
    subprocess.run(
        ["git", "-C", str(upstream), "branch", "suite/hand", main],
        check=True, capture_output=True, text=True, env=env,
    )
    _interrupted_python_create(root, monkeypatch, branch="suite/hand")
    _as_written_by_0_24_0(root, "rust")
    assert _planned_doc(root)["start_point"] == main
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    rc, text = _python_recover(root, abort=True)
    assert rc == 0, text
    assert "kept branch suite/hand" in text
    assert _git(upstream, "rev-parse", "refs/heads/suite/hand") == main


def test_abort_refuses_a_moved_unrecorded_branch_before_destroying_anything(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Custody decides deletion; a moved tip still refuses the abort.

    Every accepted custody probe sits exactly at its recorded start,
    after-add, collision, pruned and contained-only included, so none
    of them needs a narrower rule.  A branch away from that start is
    the standing contract instead, and the journal, slot and branch
    all survive for inspection.  Rust refuses create abort outright.
    """

    base = tmp_path / "moved"
    root = _empty_fixture(base)
    _interrupted_python_create(
        root, monkeypatch, branch="suite/new", attach_branch=False
    )
    upstream = base / "upstream-repo"
    (upstream / "later.txt").write_text("later\n")
    _git(upstream, "add", "later.txt")
    _git(upstream, "commit", "-q", "-m", "later")
    later = _git(upstream, "rev-parse", "HEAD")
    _git(upstream, "branch", "suite/new", "HEAD")
    assert later != _planned_doc(root)["start_point"]
    refused = _rust_recover(root, abort=True)
    assert refused.returncode != 0
    assert "Python edition" in refused.stderr
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    rc, text = _python_recover(root, abort=True)
    assert rc != 0, text
    assert "moved from" in text
    assert (root / "worktrees" / _JOURNAL_NAME).exists()
    assert (root / "worktrees" / "slot-b").exists()
    assert _git(upstream, "rev-parse", "refs/heads/suite/new") == later


def test_hook_flip_cannot_redirect_submodule_repo_slot_both_editions(
    tmp_path: Path,
) -> None:
    """Both writers pin the checkout before a hook can flip the switch.

    Submodule sharing stays with the Python edition, but the linked
    worktree each edition adds carries its own location, so a hook
    enabling extensions.worktreeConfig in the shared module git dir
    delivers a clean slot either way.
    """

    roots = []
    for name in ("rust", "oracle"):
        root = _submodule_repo_identity_fixture(tmp_path / name)
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text()
            + "post_provision_hooks:\n"
            + "  - 'git config extensions.worktreeConfig true'\n"
        )
        roots.append(root)
    rust_root, oracle_root = roots
    assert _python_create(oracle_root) == 0
    result = _rust_create(rust_root)
    assert result.returncode == 0, result.stderr
    for root in roots:
        checkout = root / "worktrees" / "slot-b" / "repo"
        assert _git(checkout, "rev-parse", "--show-toplevel") == str(
            checkout.resolve()
        )
        assert _git(checkout, "status", "--porcelain=v1", "-uall") == ""


def test_create_reads_git_booleans_and_pins_in_both_editions(
    tmp_path: Path,
) -> None:
    """`yes` enables the extension in Rust too, not just `true`.

    Comparing the config text with ``true`` read a hand-enabled
    repository as off in both editions, so identity refused a
    repository the owner had already prepared and the new checkout
    got no location pin.
    """

    rust_root = _identity_fixture(tmp_path / "rust")
    oracle_root = _identity_fixture(tmp_path / "oracle")
    for root in (rust_root, oracle_root):
        _git(root.parent / "upstream-repo", "config",
             "extensions.worktreeConfig", "yes")
    assert _python_create(oracle_root) == 0
    result = _rust_create(rust_root)
    assert result.returncode == 0, result.stderr
    assert _active_doc(rust_root) == _active_doc(oracle_root)
    for root in (rust_root, oracle_root):
        checkout = root / "worktrees" / "slot-b" / "repo"
        pinned = _git(checkout, "config", "--worktree", "--get", "core.worktree")
        assert Path(pinned).resolve() == checkout.resolve()
        assert _git(checkout, "status", "--porcelain=v1") == ""
