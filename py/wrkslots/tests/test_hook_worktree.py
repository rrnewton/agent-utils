"""Post-provision hooks need a Git working tree (#1731).

A slot whose checkout is an Eden (Sapling) mount — or any checkout
without a `.git` — has no working tree for the Git provisioning
hooks, and `git submodule update` there fails with "cannot be used
without a working tree".  The hooks are skipped for such checkouts
(progress still recorded, so recovery recomputes the same plan),
and ambient GIT_DIR-style variables never retarget a hook's Git
away from its checkout directory.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

import pytest

from wrkslots import cli


def _config(tmp_path: Path) -> cli.Config:
    return cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        post_provision_hooks=("false",),
    )


def _checkout(tmp_path: Path, name: str, vcs: str) -> cli.Checkout:
    return cli.Checkout(
        name=name,
        path=name,
        repository="repo",
        branch="eden" if vcs == "eden" else "main",
        start_point="a" * 40,
        remote="origin",
        remote_url_sha256="b" * 64,
        landed_ref="refs/remotes/origin/main",
        head="a" * 40,
        containing_remote_refs=(),
        vcs=vcs,
    )


def test_eden_checkout_hooks_are_skipped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_write_journal", lambda *a, **k: None)
    (tmp_path / "checkout").mkdir()
    config = _config(tmp_path)
    journal: dict[str, object] = {
        "slot_type": "agent",
        "post_provision_hooks": ["false"],
        "hook_progress": 0,
    }
    journal_path = tmp_path / "CREATE.journal"
    total = cli._run_post_provision_hooks(
        config,
        [_checkout(tmp_path, "checkout", "eden")],
        journal_path,
        journal,
    )
    # The failing hook never ran; the step still counts as done.
    assert total == 1
    assert journal["hook_progress"] == 1


def test_hook_env_drops_ambient_git_location(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(cli, "_write_journal", lambda *a, **k: None)
    checkout_dir = tmp_path / "checkout"
    checkout_dir.mkdir()
    (checkout_dir / ".git").mkdir()
    seen = tmp_path / "seen.json"
    monkeypatch.setenv("GIT_DIR", "/bare/repo.git")
    config = cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        post_provision_hooks=(
            "python3 -c \"import json,os; "
            f"json.dump(dict(os.environ), open({str(seen)!r},'w'))\"",
        ),
    )
    journal: dict[str, object] = {
        "slot_type": "agent",
        "post_provision_hooks": list(config.post_provision_hooks),
        "hook_progress": 0,
    }
    total = cli._run_post_provision_hooks(
        config,
        [_checkout(tmp_path, "checkout", "git")],
        tmp_path / "CREATE.journal",
        journal,
    )
    assert total == 1
    env = json.loads(seen.read_text(encoding="utf-8"))
    assert "GIT_DIR" not in env
    assert env["WRKSLOTS_CHECKOUT_NAME"] == "checkout"


def _record(
    tmp_path: Path, *, slot_type: str = "agent", checkout_name: str = "checkout"
) -> cli.ActiveRecord:
    return cli.ActiveRecord(
        slot="slot01",
        agent="agent-1",
        task="task-1",
        purpose="purpose",
        machine="node-a",
        generation=2,
        created_at="2026-12-20T00:00:00Z",
        heartbeat_at="2026-12-20T00:00:00Z",
        heartbeat_ttl_seconds=60,
        owner=None,
        coordinator_lease=cli.ProcessIdentity(
            pid=1, start_ticks=1, boot_id="b", host_id="h", cgroup_path="/"
        ),
        coordinator_recovery_note=None,
        checkouts=(_checkout(tmp_path, checkout_name, "git"),),
        handoff=None,
        slot_type=slot_type,
    )


def test_pre_remove_hooks_run_in_order_clear_git_env_and_filter_slot_types(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    checkout_dir = tmp_path / "checkout"
    checkout_dir.mkdir()
    seen = tmp_path / "seen.json"
    validate_only = tmp_path / "validate-only.txt"
    monkeypatch.setenv("GIT_DIR", "/bare/repo.git")
    config = cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        pre_remove_hooks=(
            "python3 -c \"import json,os; "
            f"json.dump(dict(os.environ), open({str(seen)!r},'w'))\"",
            f"printf ran > {str(validate_only)!r}",
        ),
        pre_remove_hook_slot_types=(None, ("validate",)),
    )
    total = cli._run_pre_remove_hooks(config, _record(tmp_path, slot_type="agent"))
    assert total == 1
    assert not validate_only.exists()
    env = json.loads(seen.read_text(encoding="utf-8"))
    assert "GIT_DIR" not in env
    assert env["WRKSLOTS_PROJECT_ROOT"] == str(tmp_path)
    assert env["WRKSLOTS_SLOT"] == "slot01"
    assert env["WRKSLOTS_CHECKOUT"] == str(checkout_dir)
    assert env["WRKSLOTS_CHECKOUT_NAME"] == "checkout"
    assert env["WRKSLOTS_SLOT_TYPE"] == "agent"
    assert env["WRKSLOTS_AGENT"] == "agent-1"
    assert env["WRKSLOTS_GENERATION"] == "2"
    assert env["WRKSLOTS_BRANCH"] == "main"
    assert env["WRKSLOTS_HEAD"] == "a" * 40


def test_pre_remove_hooks_refuse_on_nonzero_and_skip_absent_checkout(
    tmp_path: Path,
) -> None:
    config = cli.Config(
        config_path=tmp_path / ".wrkslots.yml",
        root=tmp_path,
        worktrees=tmp_path,
        control=tmp_path,
        machine="node-a",
        default_remote="origin",
        default_landed_ref="refs/remotes/origin/main",
        heartbeat_ttl_seconds=60,
        liveness_command=tmp_path / "live.py",
        pre_remove_hooks=("echo 'missing stamp on PR' >&2; exit 7",),
    )
    # Absent checkout directory is skipped cleanly.
    assert cli._run_pre_remove_hooks(config, _record(tmp_path)) == 1
    # Present checkout directory runs the hook and refuses with exit code and message.
    (tmp_path / "checkout").mkdir()
    with pytest.raises(cli.Refusal, match=r"pre-remove hook 1.*failed with rc 7: missing stamp on PR"):
        cli._run_pre_remove_hooks(config, _record(tmp_path))


def test_remove_command_honors_pre_remove_hooks_and_skip_override(
    tmp_path: Path,
) -> None:
    from wrkslots.tests.test_lifecycle import (
        active_slots,
        checkout,
        command,
        create,
        make_project,
        mark_owner_dead,
        raw_command,
        set_liveness,
        update_configuration,
    )

    project, _repository, _remote = make_project(tmp_path)
    for directory in (tmp_path, project, project / "worktrees"):
        directory.chmod(0o755)
    assert create(project).returncode == 0
    tree = checkout(project)
    preserved = tmp_path / "preserved.txt"
    update_configuration(
        project,
        pre_remove_hooks=[
            f"printf '%s\\n' \"$WRKSLOTS_SLOT:$WRKSLOTS_BRANCH\" > {str(preserved)!r}",
            "echo 'open PR lacks stamp' >&2; exit 2",
        ],
    )
    mark_owner_dead(project)
    set_liveness(project, "dead")

    refused = command(
        project,
        "remove",
        "slot01",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--no-lock-budget",
    )
    assert refused.returncode == 3
    assert "pre-remove hook 2" in refused.stderr
    assert "open PR lacks stamp" in refused.stderr
    assert preserved.read_text(encoding="utf-8").strip() == "slot01:codex/task"
    # Slot and registry row are untouched on hook refusal.
    assert tree.is_dir()
    assert len(active_slots(project)) == 1

    # --skip-pre-remove-hooks requires --coordinator-authorized.
    no_auth = raw_command(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--skip-pre-remove-hooks",
        "--no-lock-budget",
    )
    assert no_auth.returncode == 3
    assert "--coordinator-authorized" in no_auth.stderr

    # With --coordinator-authorized, --skip-pre-remove-hooks bypasses the refusing hook.
    bypassed = command(
        project,
        "remove",
        "slot01",
        "--coordinator-authorized",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        "--skip-pre-remove-hooks",
        "--no-lock-budget",
    )
    assert bypassed.returncode == 0, bypassed.stdout + bypassed.stderr
    assert not tree.exists()
    assert active_slots(project) == []
