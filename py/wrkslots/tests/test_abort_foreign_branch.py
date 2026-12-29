"""Abort a failed create whose planned branch a later slot made (#3503).

`create slot01` died at `git worktree add` (journal `created: []`, empty
image storage, no branch). The lane then ran `create slot02` with the same
branch name, which made the branch, and committed to it there.
`recover --slot slot01 --abort-create` refused with "created branch ...
moved", though slot01's create never made that branch, and the journal
blocked ordinary changes to every other slot meanwhile.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots import worktreesimage
from wrkslots.tests import test_abort_empty_mount as empty
from wrkslots.tests.test_lifecycle import git, update_configuration


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _world_with_second_slot(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> tuple[empty._World, Path]:
    """The #3082 world, with a real second `create` of the same branch.

    The second create runs before the fixture turns the image on, so it is an
    ordinary flat checkout with a durable ACTIVE row.
    """

    configure = update_configuration

    def create_second_then_configure(project: Path, **changes: object) -> None:
        # The image step ran before `git worktree add`, so the failed slot's
        # empty storage already stands. Classification calls it an
        # "unrecorded path" and skips the journal for any other slot name, so
        # the same-agent guard never sees it and this create is admitted.
        (project / "worktrees" / "slots" / "slot01").mkdir()
        made = wrkslots.main(
            [
                "--project-root", str(project), "create", "slot02",
                "--slot-type", "agent", "--coordinator-authorized",
                "--agent", "codex-1", "--task", "task-slot01",
                "--purpose", "second try", "--owner-pid", str(os.getpid()),
                "--coordinator-pid", str(os.getpid()),
                "--repo", "product=repo", "--branch", "product=codex/task",
            ]
        )
        assert made == 0
        configure(project, **changes)

    monkeypatch.setattr(empty, "update_configuration", create_second_then_configure)
    world = empty._world(tmp_path, monkeypatch)
    second = world.control / "slots" / "slot02"
    assert git(second, "branch", "--show-current").stdout.strip() == "codex/task"
    return world, second


def _tip(world: empty._World) -> str:
    return git(world.repository, "rev-parse", "refs/heads/codex/task").stdout.strip()


def _commit_in(second: Path) -> None:
    (second / "candidate.txt").write_text("candidate\n", encoding="utf-8")
    git(second, "add", "candidate.txt")
    git(second, "commit", "-m", "candidate")


def _hold(world: empty._World) -> int:
    return wrkslots.main(
        ["--project-root", str(world.project), "hold", "slot02", "--reason", "keep"]
    )


@pytest.mark.parametrize("committed", (True, False), ids=("moved", "at-start"))
def test_abort_leaves_a_branch_another_active_slot_holds(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    committed: bool,
) -> None:
    world, second = _world_with_second_slot(tmp_path, monkeypatch)
    if committed:
        _commit_in(second)
        # Uncommitted work in the holder is its own business too; the
        # abort must leave the checkout exactly as it found it.
        (second / "uncommitted.txt").write_text("mine\n", encoding="utf-8")
        # The journal is what wedges the other slot today.
        capsys.readouterr()
        assert _hold(world) == 3
        assert "interrupted mutation for slot 'slot01'" in capsys.readouterr().err
    tip = _tip(world)
    capsys.readouterr()

    assert empty._recover(world) == 0, capsys.readouterr().err

    assert "kept branch codex/task (slot slot02)" in capsys.readouterr().out
    assert not world.journal.exists()
    assert not world.slot.exists()
    assert not world.subvolume.exists()
    assert worktreesimage.load_bind_records(world.control) == {}
    # The other slot is untouched: same tip, same checkout, same row.
    assert _tip(world) == tip
    assert git(second, "rev-parse", "HEAD").stdout.strip() == tip
    assert git(second, "branch", "--show-current").stdout.strip() == "codex/task"
    active = json.loads(
        (world.control / "ACTIVE.testhost.json").read_text(encoding="utf-8")
    )
    assert [row["slot"] for row in active["slots"]] == ["slot02"]
    if committed:
        assert (second / "uncommitted.txt").read_text(encoding="utf-8") == "mine\n"
        assert (second / "candidate.txt").is_file()
        # Other slots move again, and a rerun finds nothing to abort
        # and changes nothing.
        assert _hold(world) == 0, capsys.readouterr().err
        capsys.readouterr()
        assert empty._recover(world) == 3
        assert "no interrupted mutation" in capsys.readouterr().err
        assert _tip(world) == tip
        assert (second / "uncommitted.txt").is_file()
    else:
        assert git(second, "status", "--porcelain").stdout == ""


@pytest.mark.parametrize("shape", ("detached", "absent"))
def test_abort_still_refuses_a_moved_branch_no_active_slot_holds(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    shape: str,
) -> None:
    """A row that names the branch isn't enough: its checkout must hold it."""

    world, second = _world_with_second_slot(tmp_path, monkeypatch)
    _commit_in(second)
    if shape == "detached":
        git(second, "checkout", "--detach")
    else:
        git(world.repository, "worktree", "remove", "--force", str(second))
    tip = _tip(world)
    capsys.readouterr()

    assert empty._recover(world) == 3

    assert "moved from" in capsys.readouterr().err
    empty._assert_intact(world)
    assert _tip(world) == tip


def test_abort_still_refuses_while_a_process_uses_the_failed_storage(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """A held branch waives the branch check, never the use census."""

    world, second = _world_with_second_slot(tmp_path, monkeypatch)
    _commit_in(second)
    tip = _tip(world)
    capsys.readouterr()
    user = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(600)"], cwd=world.slot
    )
    try:
        assert empty._recover(world) == 3
    finally:
        user.terminate()
        user.wait(timeout=30)

    assert str(user.pid) in capsys.readouterr().err
    empty._assert_intact(world)
    assert _tip(world) == tip
