"""Abort a create stopped at its empty worktrees-image storage (#3082).

The journal is real and records ``created: []``: create is stopped at
``git worktree add``.  Only the mount table and privileged image
commands are faked, on real directories, so recovery runs its ordinary
journal, Git, census, bind-record and slot-removal chain.
"""

from __future__ import annotations

import dataclasses
import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots import slotimage, worktreesimage
from wrkslots.tests.test_lifecycle import (
    create_journal_path,
    git,
    make_project,
    update_configuration,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


@dataclasses.dataclass
class _World:
    project: Path
    repository: Path
    control: Path
    slot: Path
    journal: Path
    subvolume: Path
    entries: list[slotimage.MountEntry]
    calls: list[list[str]]


def _mount_id(path: Path) -> int:
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        return wrkslots._fd_mount_id(fd, str(path))
    finally:
        os.close(fd)


def _world(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    direct: bool = False,
    recorded: bool = True,
) -> _World:
    project, repository, _remote = make_project(
        tmp_path, layout="flat", worktrees_directory="worktrees/slots"
    )

    def stopped(_self: object, *_args: object, attach_existing: bool = False) -> str:
        assert not attach_existing
        raise wrkslots.Refusal("fixture stopped create at git worktree add")

    with monkeypatch.context() as patch:
        patch.setattr(wrkslots._GitVcs, "add_worktree", stopped)
        made = wrkslots.main(
            [
                "--project-root", str(project), "create", "slot01",
                "--slot-type", "agent", "--coordinator-authorized",
                "--agent", "codex-1", "--task", "task-slot01",
                "--purpose", "test slot01", "--owner-pid", str(os.getpid()),
                "--coordinator-pid", str(os.getpid()),
                "--repo", "product=repo", "--branch", "product=codex/task",
            ]
        )
    assert made == 3
    journal = create_journal_path(project)
    assert json.loads(journal.read_text(encoding="utf-8"))["created"] == []

    image: dict[str, object] = {"path": "wt.img", "size_bytes": 2 << 30}
    if direct:
        image["mount_at"] = "worktrees_dir"
    update_configuration(project, worktrees_image=image)
    (project / "wt.img").write_bytes(b"")
    control = project / "worktrees"
    slot = control / "slots" / "slot01"
    mount_dir = control / "slots" if direct else control / ".slots-image"
    subvolume = slot if direct else mount_dir / "slot01"
    slot.mkdir(parents=True, exist_ok=True)
    subvolume.mkdir(parents=True, exist_ok=True)
    entries = [
        slotimage.MountEntry(
            mount_point=mount_dir, fstype="btrfs", source="/dev/loop7",
            device="0:77", root="/", mount_id=_mount_id(mount_dir), parent_id=1,
        )
    ]
    if not direct:
        entries.append(
            slotimage.MountEntry(
                mount_point=slot, fstype="btrfs", source="/dev/loop7",
                device="0:77", root="/slot01", mount_id=_mount_id(slot),
                parent_id=2,
            )
        )
        if recorded:
            worktreesimage.save_bind_records(
                control,
                {"slot01": worktreesimage.BindRecord(
                    subvolume="slot01", target=str(slot)
                )},
            )
    sysblock = tmp_path / "sysblock"
    (sysblock / "loop7" / "loop").mkdir(parents=True)
    (sysblock / "loop7" / "loop" / "backing_file").write_text(
        f"{project / 'wt.img'}\n", encoding="utf-8"
    )
    calls: list[list[str]] = []

    def run(
        argv: list[str],
        *,
        sudo: bool = False,
        timeout: float | None = None,
        stdin: str | None = None,
    ) -> subprocess.CompletedProcess[str]:
        del sudo, timeout, stdin
        calls.append(list(argv))
        if argv[:2] == ["mount", "--make-private"]:
            pass
        elif argv[:1] == ["umount"]:
            entries[:] = [e for e in entries if e.mount_point != Path(argv[1])]
        elif argv[:3] == ["btrfs", "subvolume", "delete"]:
            Path(argv[3]).rmdir()
        else:
            raise AssertionError(f"unexpected image command: {argv}")
        return subprocess.CompletedProcess(argv, 0, "", "")

    monkeypatch.setattr(slotimage, "SYS_BLOCK", sysblock)
    monkeypatch.setattr(
        slotimage, "mount_table",
        lambda mountinfo=Path("/proc/self/mountinfo"): list(entries),
    )
    monkeypatch.setattr(worktreesimage, "host_mount_table", lambda: list(entries))
    monkeypatch.setattr(worktreesimage, "ensure_image_mounted", lambda *a, **k: None)
    monkeypatch.setattr(worktreesimage, "ensure_binds", lambda *a, **k: [])
    monkeypatch.setattr(
        worktreesimage, "current_state", lambda *a, **k: worktreesimage.MOUNTED
    )
    monkeypatch.setattr(worktreesimage, "_run", run)
    if direct:
        monkeypatch.setattr(worktreesimage, "is_subvolume", lambda path: path == slot)
    return _World(project, repository, control, slot, journal, subvolume, entries, calls)


def _recover(world: _World) -> int:
    return wrkslots.main(
        [
            "--project-root", str(world.project), "recover",
            "--slot", "slot01", "--abort-create",
            "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
        ]
    )


def _assert_intact(world: _World) -> None:
    assert world.journal.is_file()
    assert world.slot.is_dir()
    assert world.subvolume.is_dir()
    assert not any(
        call[:1] == ["umount"] or call[:3] == ["btrfs", "subvolume", "delete"]
        for call in world.calls
    )


def test_abort_cleans_a_recorded_empty_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)
    capsys.readouterr()

    assert _recover(world) == 0, capsys.readouterr().err

    assert not world.journal.exists()
    assert not world.slot.exists()
    assert not world.subvolume.exists()
    assert worktreesimage.load_bind_records(world.control) == {}
    assert world.calls.index(["umount", str(world.slot)]) < world.calls.index(
        ["btrfs", "subvolume", "delete", str(world.subvolume)]
    )


def test_abort_cleans_an_unrecorded_empty_bind_and_its_branch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    """The bind crash window: mounted, no record yet, branch at its start."""

    world = _world(tmp_path, monkeypatch, recorded=False)
    journal = json.loads(world.journal.read_text(encoding="utf-8"))
    git(world.repository, "branch", "codex/task", journal["planned"][0]["start_point"])
    capsys.readouterr()

    assert _recover(world) == 0, capsys.readouterr().err

    assert not world.journal.exists()
    assert not world.slot.exists()
    assert not world.subvolume.exists()
    assert worktreesimage.load_bind_records(world.control) == {}
    assert git(
        world.repository, "show-ref", "--verify", "--quiet",
        "refs/heads/codex/task", check=False,
    ).returncode == 1


def test_abort_cleans_an_empty_direct_subvolume(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch, direct=True)
    capsys.readouterr()

    assert _recover(world) == 0, capsys.readouterr().err

    assert not world.journal.exists()
    assert not world.slot.exists()
    assert ["btrfs", "subvolume", "delete", str(world.slot)] in world.calls


@pytest.mark.parametrize("case", ("foreign", "stacked"))
def test_abort_refuses_an_empty_mount_it_cannot_prove_its_own(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    case: str,
) -> None:
    world = _world(tmp_path, monkeypatch)
    if case == "foreign":
        world.entries[1] = dataclasses.replace(
            world.entries[1], source="/dev/loop9", device="0:99", root="/other"
        )
    else:
        world.entries.append(
            slotimage.MountEntry(
                mount_point=world.slot, fstype="tmpfs", source="tmpfs",
                device="0:88", root="/", mount_id=_mount_id(world.slot),
                parent_id=3,
            )
        )
    capsys.readouterr()

    assert _recover(world) == 3

    error = capsys.readouterr().err
    assert "not proven" in error and "REMEDY:" in error
    _assert_intact(world)


def test_abort_refuses_a_registered_empty_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)
    git(
        world.repository, "worktree", "add", "-b", "codex/task",
        str(world.slot), "origin/main",
    )
    for entry in world.slot.iterdir():
        shutil.rmtree(entry) if entry.is_dir() else entry.unlink()
    capsys.readouterr()

    assert _recover(world) == 3

    assert "still registers" in capsys.readouterr().err
    _assert_intact(world)


def test_abort_refuses_a_moved_branch_beside_an_empty_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)
    (world.repository / "later.txt").write_text("later\n", encoding="utf-8")
    git(world.repository, "add", "later.txt")
    git(world.repository, "commit", "-m", "later")
    git(world.repository, "branch", "codex/task", "HEAD")
    capsys.readouterr()

    assert _recover(world) == 3

    assert "moved from" in capsys.readouterr().err
    _assert_intact(world)


def test_content_arriving_after_the_census_is_preserved(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)

    def late(slot_path: Path, *_args: object, **_kwargs: object) -> None:
        (slot_path / "late.txt").write_text("late\n", encoding="utf-8")

    monkeypatch.setattr(wrkslots, "_assert_slot_unused", late)
    capsys.readouterr()

    assert _recover(world) == 3

    assert "late.txt" in capsys.readouterr().err
    assert (world.slot / "late.txt").is_file()
    _assert_intact(world)


def _resume(world: _World) -> int:
    return wrkslots.main(
        [
            "--project-root", str(world.project), "recover",
            "--slot", "slot01",
            "--coordinator-pid", str(os.getpid()), "--coordinator-authorized",
        ]
    )


@pytest.mark.parametrize("direct", (False, True))
def test_resume_fills_proven_empty_storage_and_publishes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
    direct: bool,
) -> None:
    world = _world(tmp_path, monkeypatch, direct=direct)
    capsys.readouterr()

    assert _resume(world) == 0, capsys.readouterr().err

    assert not world.journal.exists()
    assert (world.slot / ".git").exists()
    assert git(world.slot, "branch", "--show-current").stdout.strip() == "codex/task"
    if not direct:
        assert set(worktreesimage.load_bind_records(world.control)) == {"slot01"}


def test_resume_records_an_unrecorded_bind_before_it_publishes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch, recorded=False)
    capsys.readouterr()

    assert _resume(world) == 0, capsys.readouterr().err

    assert not world.journal.exists()
    assert (world.slot / ".git").exists()
    assert set(worktreesimage.load_bind_records(world.control)) == {"slot01"}
    # The consequence the bind record exists for: publication sees the
    # slot in the image and takes the Git worktree lock.
    listed = git(world.repository, "worktree", "list", "--porcelain").stdout
    blocks = [block.splitlines() for block in listed.strip().split("\n\n")]
    own = [lines for lines in blocks if f"worktree {world.slot}" in lines]
    assert len(own) == 1 and "locked in worktrees image" in own[0]


def test_resume_refuses_an_empty_mount_it_cannot_prove_its_own(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)
    world.entries[1] = dataclasses.replace(
        world.entries[1], source="/dev/loop9", device="0:99", root="/other"
    )
    capsys.readouterr()

    assert _resume(world) == 3

    error = capsys.readouterr().err
    assert "cannot resume" in error and "not proven" in error
    assert "--abort-create" not in error
    _assert_intact(world)


def test_resume_content_arriving_after_the_census_is_preserved(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    world = _world(tmp_path, monkeypatch)

    def late(slot_path: Path, *_args: object, **_kwargs: object) -> None:
        (slot_path / "late.txt").write_text("late\n", encoding="utf-8")

    monkeypatch.setattr(wrkslots, "_assert_slot_unused", late)
    capsys.readouterr()

    assert _resume(world) == 3

    assert "late.txt" in capsys.readouterr().err
    assert (world.slot / "late.txt").is_file()
    assert world.journal.is_file()


def test_resume_refuses_a_branch_without_its_registered_path(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # The empty storage doesn't weaken the branch guard: a branch the
    # journal didn't record attaching still refuses, journal intact.
    world = _world(tmp_path, monkeypatch)
    journal = json.loads(world.journal.read_text(encoding="utf-8"))
    git(world.repository, "branch", "codex/task", journal["planned"][0]["start_point"])
    capsys.readouterr()

    assert _resume(world) == 3

    assert "without its registered path" in capsys.readouterr().err
    _assert_intact(world)
