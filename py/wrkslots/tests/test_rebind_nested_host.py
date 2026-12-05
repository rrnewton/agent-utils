"""#2790: renaming a slot that hosts other checkouts' nested worktrees.

A shared host slot's checkout holds the nested worktrees of many lanes
(``<checkout>/.muse/worktrees/<lane>``). Each is a separate checkout with
its own HEAD, branch and attribution, so the rename guard
(``_assert_clean_tree_for_rebind``) tolerates an untracked or ignored
directory entry that holds only registered nested worktrees and empty
directories, and refuses anything else by name. It also refuses a branch
carrying a commit published nowhere since the recorded head (positive
membership: remote-tracking ref or ``patch_equivalents``), and its Git
status never rewrites the checkout's index (``GIT_OPTIONAL_LOCKS=0``).

Hermetic: plain directories, no root, no mounts. Every check is on state
(the record, refusal text, index bytes), never on elapsed time.
"""

from __future__ import annotations

import os
import stat
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.test_transfer_owner_write_rust import (
    _active,
    _dead_identity,
    _fixture,
    _git,
    _python,
)


def _root(tmp_path: Path, name: str = "case") -> Path:
    return _fixture(tmp_path / name, _dead_identity())


def _checkout(root: Path) -> Path:
    return root / "worktrees" / "slot-a" / "repo"


def _upstream(root: Path) -> Path:
    return root.parent / "upstream-repo"


def _nested(root: Path, relative: str, *, detach: bool = False) -> Path:
    path = _checkout(root) / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    branch = ["--detach"] if detach else ["-b", "lane/" + Path(relative).name]
    _git(_upstream(root), "worktree", "add", "-q", *branch, str(path), "HEAD")
    return path


def _exclude_nested_root(root: Path) -> None:
    """The shared repository's info/exclude hides the nested-worktree root (one collapsed entry)."""

    exclude = _upstream(root) / ".git" / "info" / "exclude"
    exclude.parent.mkdir(parents=True, exist_ok=True)
    with exclude.open("a", encoding="utf-8") as handle:
        handle.write("/.muse/worktrees/\n")


def _rename(root: Path) -> int:
    return _python(root, os.getpid(), to_agent="agent-host")


def _refusal(root: Path) -> str:
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _rename(root)
    assert _record(root)["agent"] == "agent-slot-a"
    return str(caught.value)


def _record(root: Path) -> dict[str, object]:
    slots = _active(root)["slots"]
    assert isinstance(slots, list)
    record = slots[0]
    assert isinstance(record, dict)
    return record


def _host_with_trees(root: Path) -> list[Path]:
    """Two nested worktrees, one doubly nested one, an empty skeleton and an absent registration."""

    trees = [
        _nested(root, ".muse/worktrees/lane-x"),
        _nested(root, ".muse/worktrees/lane-y", detach=True),
    ]
    trees.append(_nested(root, ".muse/worktrees/lane-y/.muse/worktrees/land-check", detach=True))
    (_checkout(root) / ".muse" / "worktrees" / "skeleton" / "rs" / "target").mkdir(parents=True)
    gone = _nested(root, ".muse/worktrees/lane-y/.muse/worktrees/gone", detach=True)
    # The directory is removed behind Git's back: a prunable registration.
    for dirpath, dirnames, filenames in os.walk(gone, topdown=False):
        for name in filenames:
            os.unlink(os.path.join(dirpath, name))
        for name in dirnames:
            os.rmdir(os.path.join(dirpath, name))
    os.rmdir(gone)
    return trees


def test_rename_tolerates_registered_nested_worktrees_in_a_collapsed_ignored_entry(
    tmp_path: Path,
) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    _host_with_trees(root)
    assert _rename(root) == 0
    record = _record(root)
    assert record["agent"] == "agent-host"
    assert record["generation"] == 2


def test_rename_tolerates_per_tree_untracked_nested_worktrees(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _host_with_trees(root)
    assert _rename(root) == 0
    assert _record(root)["agent"] == "agent-host"


@pytest.mark.parametrize("collapsed", [True, False])
def test_rename_refuses_a_file_beside_nested_worktrees(tmp_path: Path, collapsed: bool) -> None:
    root = _root(tmp_path)
    if collapsed:
        _exclude_nested_root(root)
    _host_with_trees(root)
    stray = _checkout(root) / ".muse" / "worktrees" / "skeleton" / "rs" / "notes.txt"
    stray.write_text("authored\n", encoding="utf-8")
    detail = _refusal(root)
    if collapsed:
        assert f"{stray} is neither a registered nested worktree nor an empty directory" in detail
    else:
        assert ".muse/worktrees/skeleton/rs/notes.txt" in detail
    assert "a slot changes agent only with a clean tree" in detail


def test_rename_refuses_a_symlink_in_place_of_a_nested_worktree(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    trees = _host_with_trees(root)
    link = _checkout(root) / ".muse" / "worktrees" / "lane-z"
    link.symlink_to(trees[0])
    detail = _refusal(root)
    assert f"{link} is neither a registered nested worktree nor an empty directory" in detail


def test_rename_refuses_a_git_file_naming_another_admin_dir(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    trees = _host_with_trees(root)
    (trees[0] / ".git").write_bytes((trees[1] / ".git").read_bytes())
    detail = _refusal(root)
    assert f"{trees[0] / '.git'} names" in detail
    assert "whose gitdir names" in detail


def test_rename_refuses_an_admin_dir_naming_another_path(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    trees = _host_with_trees(root)
    admin = Path(_git(trees[0], "rev-parse", "--absolute-git-dir"))
    (admin / "gitdir").write_text(str(tmp_path / "elsewhere" / ".git") + "\n", encoding="utf-8")
    detail = _refusal(root)
    assert f"whose gitdir names {tmp_path / 'elsewhere'} instead" in detail


def test_rename_refuses_a_nested_worktree_of_another_repository(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    _host_with_trees(root)
    other = tmp_path / "other-repo"
    other.mkdir()
    _git(other, "init", "-q")
    (other / "o.txt").write_text("o\n", encoding="utf-8")
    _git(other, "add", "o.txt")
    _git(other, "commit", "-qm", "o")
    foreign = _checkout(root) / ".muse" / "worktrees" / "foreign"
    _git(other, "worktree", "add", "-q", "--detach", str(foreign), "HEAD")
    detail = _refusal(root)
    assert f"{foreign / '.git'} names" in detail
    assert "which is not an administrative directory of" in detail


def test_rename_refuses_an_unreadable_directory(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    _host_with_trees(root)
    locked = _checkout(root) / ".muse" / "worktrees" / "skeleton" / "rs"
    locked.chmod(0)
    try:
        detail = _refusal(root)
    finally:
        locked.chmod(stat.S_IRWXU)
    assert str(locked) in detail
    assert "a slot changes agent only with a clean tree" in detail


def test_rename_refuses_a_mount_crossing(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    root = _root(tmp_path)
    _exclude_nested_root(root)
    trees = _host_with_trees(root)
    real = wrkslots_cli._fd_mount_id

    def other_mount_at_lane_x(fd: int, label: str) -> int:
        value = real(fd, label)
        return value + 1 if label == str(trees[0]) else value

    monkeypatch.setattr(wrkslots_cli, "_fd_mount_id", other_mount_at_lane_x)
    detail = _refusal(root)
    assert f"refusing to act through {trees[0]}: it is on another mount" in detail


def _commit(path: Path, name: str, text: str) -> str:
    (path / name).write_text(text, encoding="utf-8")
    _git(path, "add", name)
    _git(path, "commit", "-qm", f"change {name}")
    return _git(path, "rev-parse", "HEAD")


def _landed_main(root: Path, *changes: tuple[str, str]) -> list[str]:
    """Build refs/remotes/origin/main from the recorded head with the given changes."""

    upstream = _upstream(root)
    base = _git(upstream, "rev-parse", "HEAD")
    scratch = root.parent / "landed"
    _git(upstream, "worktree", "add", "-q", "--detach", str(scratch), base)
    commits = [_commit(scratch, name, text) for name, text in changes]
    _git(upstream, "update-ref", "refs/remotes/origin/main", commits[-1] if commits else base)
    return commits


def test_rename_commit_check_is_positive_membership(tmp_path: Path) -> None:
    # A patch-equivalent of a landed commit transfers.
    equivalent = _root(tmp_path, "equivalent")
    landed = _landed_main(equivalent, ("a.txt", "a\n"))
    _git(_checkout(equivalent), "cherry-pick", landed[0])
    assert _rename(equivalent) == 0
    # A commit no remote contains and the landed ref has no equivalent of refuses.
    unpublished = _root(tmp_path, "unpublished")
    _landed_main(unpublished)
    local = _commit(_checkout(unpublished), "local.txt", "local\n")
    detail = _refusal(unpublished)
    assert "carries 1 commit(s) since its recorded head" in detail
    assert f"(oldest: {local})" in detail


def test_rename_refuses_an_uncontained_merge_commit(tmp_path: Path) -> None:
    root = _root(tmp_path)
    landed = _landed_main(root, ("a.txt", "a\n"), ("b.txt", "b\n"))
    checkout = _checkout(root)
    recorded = _git(checkout, "rev-parse", "HEAD")
    _git(checkout, "cherry-pick", landed[0])
    _git(checkout, "checkout", "-q", "-b", "side", recorded)
    _git(checkout, "cherry-pick", landed[1])
    _git(checkout, "checkout", "-q", "suite/work")
    _git(checkout, "merge", "-q", "--no-ff", "-m", "merge side", "side")
    merge = _git(checkout, "rev-parse", "HEAD")
    detail = _refusal(root)
    assert "carries 1 commit(s) since its recorded head" in detail
    assert f"(oldest: {merge})" in detail


def test_rename_leaves_the_checkout_index_untouched(tmp_path: Path) -> None:
    root = _root(tmp_path)
    checkout = _checkout(root)
    index = Path(_git(checkout, "rev-parse", "--path-format=absolute", "--git-path", "index"))
    _git(checkout, "status", "--porcelain")
    tracked = checkout / "file.txt"
    # Content unchanged, stat changed: a status that may take optional
    # locks refreshes the entry and rewrites the index. This is the
    # mechanism behind a racily clean entry, forced here deterministically.
    moved = index.stat().st_mtime_ns + 7_000_000_000
    os.utime(tracked, ns=(moved, moved))
    before = (index.read_bytes(), index.stat().st_mtime_ns)
    assert _rename(root) == 0
    assert (index.read_bytes(), index.stat().st_mtime_ns) == before
