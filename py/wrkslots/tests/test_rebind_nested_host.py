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

import json
import os
import shutil
import stat
import subprocess
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.test_lifecycle import (
    command,
    create,
    expire_heartbeat,
    git,
    make_project,
    mark_recorded_owner_dead,
)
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


@pytest.mark.ordinary_environment(
    reason="chmod 0 must actually deny the reader: the namespace shards map the user to root, whose DAC override reads it (#2790)"
)
@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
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


# --- D2 (status/doctor rows) and D4 (hold) on a real project, plus AC3 -----


def _slot_checkout(project: Path) -> Path:
    config = wrkslots_cli._load_config(str(project), "testhost")
    record = wrkslots_cli._find_record(wrkslots_cli._load_active(config), "slot01")
    return config.root / record.checkouts[0].path


def _live_host(tmp_path: Path, *, liveness_batch: bool = False) -> tuple[Path, Path, dict[str, Path]]:
    """slot01 (live owner, liveness alive) whose checkout hosts nested worktrees."""

    project, repository, _remote = make_project(tmp_path, liveness_batch=liveness_batch)
    made = create(project)
    assert made.returncode == 0, made.stderr
    checkout = _slot_checkout(project)
    trees = {
        "x": checkout / ".muse" / "worktrees" / "lane-x",
        "y": checkout / ".muse" / "worktrees" / "lane-y",
    }
    trees["z"] = trees["y"] / ".muse" / "worktrees" / "land-check"
    trees["gone"] = trees["y"] / ".muse" / "worktrees" / "gone"
    trees["x"].parent.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "-b", "lane/x", str(trees["x"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["y"]), "HEAD")
    trees["z"].parent.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "--detach", str(trees["z"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["gone"]), "HEAD")
    shutil.rmtree(trees["gone"])
    return project, repository, trees


def _json(result: subprocess.CompletedProcess[str]) -> dict[str, object]:
    assert result.returncode == 0, result.stderr
    value = json.loads(result.stdout)
    assert isinstance(value, dict)
    return value


def _items(document: dict[str, object], key: str) -> list[dict[str, object]]:
    return cast(list[dict[str, object]], document[key])


def test_status_shows_a_live_owned_slots_nested_worktrees_as_rows(tmp_path: Path) -> None:
    project, repository, trees = _live_host(tmp_path)
    status = _json(command(project, "status", "--format", "json"))
    active = status["active"]
    assert isinstance(active, list)
    (row,) = [item for item in active if item["slot"] == "slot01"]
    head = git(repository, "rev-parse", "HEAD").stdout.strip()
    assert row["nested_worktrees"] == [
        {"path": str(trees["x"]), "branch": "lane/x", "head": None, "depth": 1},
        {"path": str(trees["y"]), "branch": None, "head": head, "depth": 1},
        {"path": str(trees["z"]), "branch": None, "head": head, "depth": 2},
    ]
    kinds = [
        (item["kind"], item["remedy"])
        for item in _items(status, "registry_storage_inconsistencies")
        if item["slot"] == "slot01"
    ]
    assert kinds == [
        (
            "nested-registration-absent",
            "not proven gone outside this view: do not remove; see #2803",
        )
    ]
    human = command(project, "status")
    assert human.returncode == 0, human.stderr
    assert f"  NESTED path={trees['x']} branch=lane/x depth=1" in human.stdout
    assert f"  NESTED path={trees['z']} head={head} depth=2" in human.stdout
    # Not live-owned any more: the registrations are inconsistencies again.
    (project / "liveness-result").write_text("dead\n", encoding="utf-8")
    dead = _json(command(project, "status", "--format", "json"))
    (dead_row,) = [item for item in _items(dead, "active") if item["slot"] == "slot01"]
    assert dead_row["nested_worktrees"] == []
    assert sorted(
        str(item["kind"])
        for item in _items(dead, "registry_storage_inconsistencies")
        if item["slot"] == "slot01"
    ) == ["git-registration-without-row"] * 4


def test_doctor_shows_a_live_owned_slots_nested_worktrees_as_rows(tmp_path: Path) -> None:
    project, _repository, trees = _live_host(tmp_path)
    doctor = _json(command(project, "doctor", "--format", "json"))
    nested = doctor["nested_worktrees"]
    assert isinstance(nested, list)
    assert [(item["slot"], item["path"], item["depth"]) for item in nested] == [
        ("slot01", str(trees["x"]), 1),
        ("slot01", str(trees["y"]), 1),
        ("slot01", str(trees["z"]), 2),
    ]
    findings = doctor["findings"]
    assert isinstance(findings, list)
    assert not [item for item in findings if item["kind"] == "git-registration-without-row"]
    assert cast(dict[str, int], doctor["counts_by_kind"])["nested-registration-absent"] == 1
    human = command(project, "doctor")
    assert human.returncode == 0, human.stderr
    assert "nested-worktrees: 3 (rows of live-owned slots, not findings)" in human.stdout
    assert f"nested-worktree: slot01: path={trees['x']} branch=lane/x depth=1" in human.stdout


def test_hold_tolerates_absent_nested_registrations_and_counts(tmp_path: Path) -> None:
    project, _repository, trees = _live_host(tmp_path)
    held = command(project, "hold", "slot01", "--reason", "shared host")
    assert held.returncode == 0, held.stderr
    assert "hold: 4 nested registrations (3 present, 1 absent)" in held.stderr
    assert (
        "has a nested registration whose directory is absent here: " in held.stderr
        and str(trees["gone"]) in held.stderr
        and "not proven gone outside this view: do not remove; see #2803" in held.stderr
    )
    status = _json(command(project, "status", "--format", "json"))
    (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
    assert row["held"] is True


def _admin_snapshot(repository: Path) -> dict[str, tuple[str, bytes, int, int]]:
    """Every admin entry: type, bytes or link target, mtime and mode (#2790 AC3)."""

    snapshot: dict[str, tuple[str, bytes, int, int]] = {}
    for base in (repository / ".git" / "worktrees", repository / ".git" / "wrkslots-retired-worktrees"):
        if not base.exists() and not base.is_symlink():
            snapshot[str(base)] = ("absent", b"", 0, 0)
            continue
        for path in [base, *sorted(base.rglob("*"))]:
            info = path.lstat()
            if stat.S_ISLNK(info.st_mode):
                kind, data = "symlink", os.fsencode(os.readlink(path))
            elif stat.S_ISDIR(info.st_mode):
                kind, data = "directory", b""
            elif stat.S_ISREG(info.st_mode):
                kind, data = "file", path.read_bytes()
            else:
                kind, data = "other", b""
            snapshot[str(path.relative_to(repository))] = (
                kind, data, info.st_mtime_ns, stat.S_IMODE(info.st_mode)
            )
    return snapshot


def _stat_dirty(checkout: Path, trees: dict[str, Path]) -> None:
    """A stat-changed, content-clean entry in the slot and every present tree."""

    for tree in (checkout, trees["x"], trees["y"], trees["z"]):
        tracked = tree / "seed.txt"
        moved = tracked.stat().st_mtime_ns + 7_000_000_000
        os.utime(tracked, ns=(moved, moved))

def test_no_command_writes_an_admin_dir(tmp_path: Path) -> None:
    """AC3: status, doctor, hold, heartbeat and the rename leave every admin dir untouched."""

    project, repository, trees = _live_host(tmp_path)
    checkout = _slot_checkout(project)
    # Stat-dirty, content-clean entries in the slot and every present
    # nested tree: any status allowed optional locks would refresh and
    # rewrite that tree's index.
    _stat_dirty(checkout, trees)
    listing = git(repository, "worktree", "list", "--porcelain").stdout
    before = _admin_snapshot(repository)
    assert command(project, "status", "--format", "json").returncode == 0
    assert command(project, "doctor", "--format", "json").returncode == 0
    held = command(project, "hold", "slot01", "--reason", "shared host")
    assert held.returncode == 0, held.stderr
    beat = command(
        project, "heartbeat", "slot01", "--agent", "codex-1",
        "--owner-pid", str(os.getpid()), "--expected-generation", "1",
    )
    assert beat.returncode != 0
    assert str(trees["gone"]) in beat.stderr
    mark_recorded_owner_dead(project, "slot01")
    renamed = command(
        project, "transfer-owner", "slot01", "--agent", "codex-1",
        "--to-agent", "coord-host", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1",
    )
    assert renamed.returncode == 0, renamed.stderr
    assert _admin_snapshot(repository) == before
    assert git(repository, "worktree", "list", "--porcelain").stdout == listing


@pytest.mark.ordinary_environment(
    reason="chmod 0 must actually deny the reader: the namespace shards map the user to root, whose DAC override reads it (#2790)"
)
@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
def test_rename_refuses_status_diagnostics_for_an_unreadable_directory(tmp_path: Path) -> None:
    """Per-tree form (#2790 review): status exits 0 but omits the unreadable tree."""

    root = _root(tmp_path)
    _host_with_trees(root)
    locked = _checkout(root) / ".muse" / "worktrees" / "skeleton" / "rs"
    (locked / "notes.txt").write_text("authored\n", encoding="utf-8")
    locked.chmod(0)
    try:
        detail = _refusal(root)
    finally:
        locked.chmod(stat.S_IRWXU)
    assert "Git status for the clean-tree check in" in detail
    assert "wrote diagnostics:" in detail
    assert "Permission denied" in detail
    assert "a slot changes agent only with a clean tree" in detail


@pytest.mark.parametrize("spelling", ["empty", "trailing-space", "trailing-tab"])
def test_rename_refuses_an_inexact_admin_gitdir(tmp_path: Path, spelling: str) -> None:
    """Only the line ending is stripped; the final component is exactly .git."""

    root = _root(tmp_path)
    _exclude_nested_root(root)
    trees = _host_with_trees(root)
    admin = Path(_git(trees[0], "rev-parse", "--absolute-git-dir"))
    exact = os.fsencode(trees[0] / ".git")
    (admin / "gitdir").write_bytes(
        b"" if spelling == "empty" else exact + (b" \n" if spelling == "trailing-space" else b"\t\n")
    )
    detail = _refusal(root)
    assert "whose gitdir names None instead" in detail


def test_every_guard_git_call_takes_no_optional_locks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """#2790: verify, branch, common, list, status and published-commits alike."""

    root = _root(tmp_path)
    landed = _landed_main(root, ("a.txt", "a\n"))
    _git(_checkout(root), "cherry-pick", landed[0])
    # The fixture dates are fixed, so reword: a distinct commit whose
    # patch the landed ref holds, which is what makes cherry run.
    _git(_checkout(root), "commit", "-q", "--amend", "-m", "same change, own commit")
    _exclude_nested_root(root)
    _host_with_trees(root)
    calls: list[tuple[tuple[str, ...], dict[str, str]]] = []
    real_run = wrkslots_cli._GitVcs._run
    real_bytes = wrkslots_cli._GitVcs._run_bytes

    def recording_run(repository: Path, args: object, **kwargs: object) -> object:
        calls.append((tuple(cast(list[str], args)), dict(cast(dict[str, str], kwargs.get("env_overrides") or {}))))
        return real_run(repository, cast(list[str], args), **kwargs)  # type: ignore[arg-type]

    def recording_bytes(repository: Path, args: object, **kwargs: object) -> object:
        calls.append((tuple(cast(list[str], args)), dict(cast(dict[str, str], kwargs.get("env_overrides") or {}))))
        return real_bytes(repository, cast(list[str], args), **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli._GitVcs, "_run", staticmethod(recording_run))
    monkeypatch.setattr(wrkslots_cli._GitVcs, "_run_bytes", staticmethod(recording_bytes))
    config = wrkslots_cli._load_config(str(root), None)
    record = wrkslots_cli._find_record(wrkslots_cli._load_active(config), "slot-a")
    wrkslots_cli._assert_clean_tree_for_rebind(config, record)
    assert calls
    assert all(env.get("GIT_OPTIONAL_LOCKS") == "0" for _args, env in calls), calls
    subjects = {args[0] for args, _env in calls if args}
    assert {"status", "cherry", "worktree", "rev-parse", "symbolic-ref", "rev-list"} <= subjects


def _status_rows_and_kinds(
    project: Path, env: dict[str, str] | None = None
) -> tuple[list[dict[str, object]], list[str], dict[str, object]]:
    status = _json(command(project, "status", "--format", "json", env=env))
    (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
    kinds = sorted(
        str(item["kind"])
        for item in _items(status, "registry_storage_inconsistencies")
        if item["slot"] == "slot01"
    )
    return cast(list[dict[str, object]], row["nested_worktrees"]), kinds, row


def test_nested_path_is_structural_not_prose(tmp_path: Path) -> None:
    """A root holding ' inside' and ' registers ' truncates nothing (#2790)."""

    awkward = tmp_path / "x inside y registers z"
    awkward.mkdir()
    project, _repository, trees = _live_host(awkward)
    rows, kinds, _row = _status_rows_and_kinds(project)
    assert [item["path"] for item in rows] == [str(trees["x"]), str(trees["y"]), str(trees["z"])]
    assert kinds == ["nested-registration-absent"]
    held = command(project, "hold", "slot01", "--reason", "shared host")
    assert held.returncode == 0, held.stderr
    assert "hold: 4 nested registrations (3 present, 1 absent)" in held.stderr


def _add_not_directories(repository: Path, trees: dict[str, Path]) -> None:
    base = trees["x"].parent
    replacements = {}
    for name in ("as-file", "as-link", "as-broken-link"):
        path = base / name
        git(repository, "worktree", "add", "-q", "--detach", str(path), "HEAD")
        shutil.rmtree(path)
        replacements[name] = path
    replacements["as-file"].write_text("not a tree\n", encoding="utf-8")
    replacements["as-link"].symlink_to(trees["x"])
    replacements["as-broken-link"].symlink_to(base / "no-such-tree")


def test_a_registration_that_is_not_a_directory_is_neither_row_nor_absent(
    tmp_path: Path,
) -> None:
    """lstat decides (#2790): file, symlink and broken symlink keep the finding."""

    project, repository, trees = _live_host(tmp_path)
    _add_not_directories(repository, trees)
    rows, kinds, _row = _status_rows_and_kinds(project)
    assert [item["path"] for item in rows] == [str(trees["x"]), str(trees["y"]), str(trees["z"])]
    assert kinds == ["git-registration-without-row"] * 3 + ["nested-registration-absent"]
    held = command(project, "hold", "slot01", "--reason", "shared host")
    assert held.returncode == 0, held.stderr
    assert "hold: 7 nested registrations (3 present, 1 absent, 3 not a directory)" in held.stderr
    assert held.stderr.count("whose path is not a directory here") == 3


def test_nested_rows_need_the_bound_rc1_exactly(tmp_path: Path) -> None:
    """D2's condition (#2790): live recorded owner and the command's bound rc 1."""

    project, _repository, _trees = _live_host(tmp_path)
    expire_heartbeat(project)
    rows, _kinds, row = _status_rows_and_kinds(project)
    assert len(rows) == 3 and row["heartbeat_expired"] is True
    for state in ("dead", "unverifiable", "broken"):
        (project / "liveness-result").write_text(state + "\n", encoding="utf-8")
        rows, kinds, _row = _status_rows_and_kinds(project)
        assert rows == [], state
        assert kinds == ["git-registration-without-row"] * 4, state
    # An unbound rc 1 is not an answer.
    script = project / "liveness.py"
    original = script.read_text(encoding="utf-8")
    script.write_text("import sys\nprint('alive, trust me')\nraise SystemExit(1)\n", encoding="utf-8")
    try:
        rows, _kinds, _row = _status_rows_and_kinds(project)
        assert rows == []
    finally:
        script.write_text(original, encoding="utf-8")
    # Re-anchor evidence makes the authority alive; it is not rc 1.
    (project / "liveness-result").write_text("unverifiable\n", encoding="utf-8")
    agents = tmp_path / "agents"
    (agents / "codex-1").mkdir(parents=True)
    (agents / "codex-1" / "agent.json").write_text(
        json.dumps({"reanchors": [{
            "slot": "slot01", "slot_generation": 1, "at": 1, "reason": "test",
            "current": {"pid": os.getpid(), "pane_id": "pane-1"},
        }]}),
        encoding="utf-8",
    )
    rows, _kinds, row = _status_rows_and_kinds(
        project, env={"WRKSLOTS_AGENTCTL_AGENTS_DIR": str(agents)}
    )
    assert row["liveness_state"] == "alive"
    assert rows == []
    # A dead recorded owner is unchanged, whatever the command answers.
    (project / "liveness-result").write_text("alive\n", encoding="utf-8")
    mark_recorded_owner_dead(project, "slot01")
    rows, kinds, _row = _status_rows_and_kinds(project)
    assert rows == []
    assert kinds == ["git-registration-without-row"] * 4


def test_a_batch_liveness_authority_makes_no_nested_rows(tmp_path: Path) -> None:
    """The batch protocol is not the liveness command answering rc 1 (#2790)."""

    project, _repository, _trees = _live_host(tmp_path, liveness_batch=True)
    rows, kinds, row = _status_rows_and_kinds(project)
    assert row["liveness_state"] == "alive"
    assert rows == []
    assert kinds == ["git-registration-without-row"] * 4


def test_rust_no_command_writes_an_admin_dir(tmp_path: Path) -> None:
    """AC3 in the Rust edition (#2790), refusing heartbeat included."""

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project, repository, trees = _live_host(tmp_path)
    checkout = _slot_checkout(project)
    _stat_dirty(checkout, trees)
    listing = git(repository, "worktree", "list", "--porcelain").stdout
    before = _admin_snapshot(repository)
    env = {**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"}

    def rust(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(rust_wrkslotsd()), *args],
            capture_output=True, text=True, check=False, timeout=900, env=env,
        )

    for args in (
        ("status-text", "--root", str(project), "--format", "json"),
        ("doctor-text", "--root", str(project), "--format", "json"),
        ("hold", "slot01", "--reason", "shared host", "--root", str(project)),
    ):
        result = rust(*args)
        assert result.returncode == 0, (args, result.stderr)
    beat = rust(
        "heartbeat", "slot01", "--agent", "codex-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--root", str(project),
    )
    assert beat.returncode != 0
    assert str(trees["gone"]) in beat.stderr
    mark_recorded_owner_dead(project, "slot01")
    renamed = rust(
        "transfer-owner", "slot01", "--agent", "codex-1", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1", "--root", str(project), "--to-agent", "coord-host",
    )
    assert renamed.returncode == 0, renamed.stderr
    assert _admin_snapshot(repository) == before
    assert git(repository, "worktree", "list", "--porcelain").stdout == listing


def test_rust_nested_rows_are_structural_and_classified(tmp_path: Path) -> None:
    """#2790 review in Rust: awkward root, lstat classes, bound rc 1 only."""

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    awkward = tmp_path / "x inside y registers z"
    awkward.mkdir()
    project, repository, trees = _live_host(awkward)
    _add_not_directories(repository, trees)
    env = {**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"}

    def rust_status() -> tuple[list[dict[str, object]], list[str]]:
        result = subprocess.run(
            [str(rust_wrkslotsd()), "status-text", "--root", str(project), "--format", "json"],
            capture_output=True, text=True, check=False, timeout=900, env=env,
        )
        assert result.returncode == 0, result.stderr
        status = cast(dict[str, object], json.loads(result.stdout))
        (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
        kinds = sorted(
            str(item["kind"])
            for item in _items(status, "registry_storage_inconsistencies")
            if item["slot"] == "slot01"
        )
        return cast(list[dict[str, object]], row["nested_worktrees"]), kinds

    rows, kinds = rust_status()
    assert [item["path"] for item in rows] == [str(trees["x"]), str(trees["y"]), str(trees["z"])]
    assert kinds == ["git-registration-without-row"] * 3 + ["nested-registration-absent"]
    for state in ("dead", "unverifiable", "broken"):
        (project / "liveness-result").write_text(state + "\n", encoding="utf-8")
        rows, _kinds = rust_status()
        assert rows == [], state
    (project / "liveness-result").write_text("alive\n", encoding="utf-8")
    held = subprocess.run(
        [str(rust_wrkslotsd()), "hold", "slot01", "--reason", "shared host",
         "--root", str(project)],
        capture_output=True, text=True, check=False, timeout=900, env=env,
    )
    assert held.returncode == 0, held.stderr
    assert "hold: 7 nested registrations (3 present, 1 absent, 3 not a directory)" in held.stderr


def test_status_probes_liveness_once_per_live_slot(tmp_path: Path) -> None:
    """#2790 review: the bound rc 1 travels with the cached answer, so
    nested rows never re-probe the liveness command serially."""

    project, _repository, _trees = _live_host(tmp_path)
    (project / "liveness.py").write_text(
        "import os, pathlib, sys\n"
        "root = pathlib.Path(os.environ['WRKSLOTS_PROJECT_ROOT'])\n"
        "with (root / 'liveness-calls').open('a') as handle:\n"
        "    handle.write(sys.argv[1] + '\\n')\n"
        "print(f'alive agent={sys.argv[1]} rc=1')\n"
        "raise SystemExit(1)\n",
        encoding="utf-8",
    )
    rows, _kinds, row = _status_rows_and_kinds(project)
    assert len(rows) == 3 and row["liveness_state"] == "alive"
    assert (project / "liveness-calls").read_text(encoding="utf-8") == "codex-1\n"


def test_event_writer_refuses_lone_surrogates(tmp_path: Path) -> None:
    """#2790 review: a lone surrogate is never legitimate JSON, so no
    event carrying one is appended, wherever in the payload it hides."""

    (tmp_path / "events").mkdir()
    writer = wrkslots_cli._EventWriter(
        directory=tmp_path / "events", machine="testhost", sequence=0,
        previous_sha256="0" * 64,
    )
    with pytest.raises(wrkslots_cli.StateError, match="lone surrogate"):
        writer.append("probe", {"evidence": {"detail": ["lane-\udcff"]}})
    assert writer.sequence == 0
    assert list((tmp_path / "events").iterdir()) == []
    # Ordinary non-ASCII, astral characters included, still appends.
    event = writer.append("probe", {"detail": "café \U0001f600"})
    assert event["sequence"] == 1


def test_non_utf8_nested_worktree_crosses_editions(tmp_path: Path) -> None:
    """#2790 review: a present ``lane-\\xff`` is a row in both editions
    (byte-escaped, strict JSON), and each edition's transfer event is
    readable by the other."""

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project, repository, trees = _live_host(tmp_path)
    tree = trees["x"].parent / os.fsdecode(b"lane-\xff")
    git(repository, "worktree", "add", "-q", "-b", "lane/nonutf8", str(tree), "HEAD")
    shown = f"{trees['x'].parent}/lane-\\udcff"
    env = {**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"}

    def check_status(result: subprocess.CompletedProcess[str]) -> None:
        assert result.returncode == 0, result.stderr
        # Strict JSON: the escape is literal text, never a lone surrogate.
        assert "lane-\\\\udcff" in result.stdout
        status = cast(dict[str, object], json.loads(result.stdout))
        (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
        nested = cast(list[dict[str, object]], row["nested_worktrees"])
        (found,) = [item for item in nested if item["path"] == shown]
        assert found == {"path": shown, "branch": "lane/nonutf8", "head": None, "depth": 1}
        assert len(nested) == 4
        assert [
            item["kind"]
            for item in _items(status, "registry_storage_inconsistencies")
            if item["slot"] == "slot01"
        ] == ["nested-registration-absent"]

    def rust(*args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(rust_wrkslotsd()), *args],
            capture_output=True, text=True, check=False, timeout=900, env=env,
        )

    check_status(command(project, "status", "--format", "json"))
    check_status(rust("status-text", "--root", str(project), "--format", "json"))
    # A Python rename persists the census detail; Rust replays that chain.
    mark_recorded_owner_dead(project, "slot01")
    renamed = command(
        project, "transfer-owner", "slot01", "--agent", "codex-1",
        "--to-agent", "coord-host", "--owner-pid", str(os.getpid()),
        "--expected-generation", "1",
    )
    assert renamed.returncode == 0, renamed.stderr
    assert "lane-\\udcff" in renamed.stderr
    events = b"".join(
        path.read_bytes()
        for path in sorted((project / "worktrees" / "EVENTS.testhost").glob("*.json"))
    )
    assert b"lane-\\\\udcff" in events
    assert b"lane-\\udcff" not in events
    check_status(rust("status-text", "--root", str(project), "--format", "json"))
    # And a Rust rename's event is readable by Python.
    mark_recorded_owner_dead(project, "slot01")
    back = rust(
        "transfer-owner", "slot01", "--agent", "coord-host",
        "--owner-pid", str(os.getpid()), "--expected-generation", "2",
        "--root", str(project), "--to-agent", "coord-next",
    )
    assert back.returncode == 0, back.stderr
    check_status(command(project, "status", "--format", "json"))


def test_nested_counts_follow_the_records_validation_root(tmp_path: Path) -> None:
    """#2790 x #2698: the other validation root's namesake is not this row.

    A legacy validation row holds one present nested worktree while an
    absent registration sits under the same slot name in the configured
    root. The census already scopes that impostor to the directory, so
    hold counts only the row's own registration and the one-record
    derivation transfer-owner and heartbeat fall back to names only it.
    """

    project, repository, _remote = make_project(tmp_path)
    made = create(project, slot="leg01", slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    scratch = tmp_path / "scratch-root"
    scratch.mkdir()
    config_path = project / ".wrkslots.yml"
    document = dict(wrkslots_cli._read_config(config_path))
    document["validate_root"] = str(scratch)
    document["min_wrkslots_version"] = wrkslots_cli.VALIDATE_ROOT_MIN_VERSION
    wrkslots_cli._write_config(config_path, document)
    config = wrkslots_cli._load_config(str(project), "testhost")
    state = wrkslots_cli._load_active(config)
    record = wrkslots_cli._find_record(state, "leg01")
    checkout = wrkslots_cli._stored_path(config, record.checkouts[0].path, "checkout path")
    nested = checkout / "nested-lane"
    git(repository, "worktree", "add", "-q", "--detach", str(nested), "HEAD")
    impostor = scratch / "leg01" / "gone"
    impostor.parent.mkdir()
    git(repository, "worktree", "add", "-q", "--detach", str(impostor), "HEAD")
    shutil.rmtree(scratch / "leg01")

    states, _archives = wrkslots_cli._validate_global_state(config)
    registrations = [
        finding
        for finding in wrkslots_cli._registry_storage_inconsistencies(config, states)
        if finding.kind == "git-registration-without-row"
    ]
    assert {(finding.scope, finding.registered_path) for finding in registrations} == {
        ("row", nested),
        ("directory", impostor),
    }
    assert [
        item.path for item in wrkslots_cli._target_git_registrations(config, state, record)
    ] == [nested]
    held = command(project, "hold", "leg01", "--reason", "legacy row")
    assert held.returncode == 0, held.stderr
    assert "hold: 1 nested registrations (1 present, 0 absent)" in held.stderr
    assert str(impostor) not in held.stderr


def _rust(*args: str) -> subprocess.CompletedProcess[str]:
    from wrkslots.tests.rust_binary import rust_wrkslotsd

    return subprocess.run(
        [str(rust_wrkslotsd()), *args],
        capture_output=True, text=True, check=False, timeout=900,
        env={**os.environ, "WRKSLOTSD_FIXTURE_WRITER": "1"},
    )


def test_worktree_list_z_records_keep_every_field_and_byte() -> None:
    """#2790 review: one ``-z`` record per tree, nothing line-shaped."""

    sha = "a" * 40
    stdout = b"\0".join(
        [
            b"worktree /repo", b"bare", b"",
            b"worktree /s/lane\nx\r", f"HEAD {sha}".encode(),
            b"branch refs/heads/lane/x", b"locked why\nnot", b"",
            "worktree /s/lane\u2028sep\x85".encode() + b"\xff",
            f"HEAD {sha}".encode(), b"detached",
            b"prunable gitdir file points to non-existent location", b"", b"",
        ]
    )
    assert wrkslots_cli._parse_worktree_list_z(stdout) == [
        {"worktree": "/repo", "bare": None},
        {
            "worktree": "/s/lane\nx\r", "HEAD": sha,
            "branch": "refs/heads/lane/x", "locked": "why\nnot",
        },
        {
            "worktree": "/s/lane\u2028sep\x85\udcff", "HEAD": sha,
            "detached": None,
            "prunable": "gitdir file points to non-existent location",
        },
    ]
    with pytest.raises(wrkslots_cli.Refusal, match="repeats field"):
        wrkslots_cli._parse_worktree_list_z(
            b"worktree /s\0HEAD a\0HEAD b\0\0", strict=True
        )
    with pytest.raises(wrkslots_cli.Refusal, match="without a worktree"):
        wrkslots_cli._parse_worktree_list_z(b"HEAD a\0\0", strict=True)


def test_newline_cr_and_separator_paths_are_rows_and_counts_in_both_editions(
    tmp_path: Path,
) -> None:
    """#2790 review: the census listing is ``-z`` bytes, so a present tree
    whose name holds a newline, ends in a carriage return, or holds the
    separators ``str.splitlines`` splits at is a row (never absent), an
    absent newline registration stays absent, and hold counts both."""

    project, repository, trees = _live_host(tmp_path)
    parent = trees["x"].parent
    weird = {
        "lane\nx": "lane/newline",
        "lane-cr\r": "lane/cr",
        "lane\u2028sep\x85\u2029": "lane/separators",
        "lane\vy\fz": "lane/controls",
    }
    for name, branch in weird.items():
        git(repository, "worktree", "add", "-q", "-b", branch, str(parent / name), "HEAD")
    # A locked reason holding a newline forges no field of its own.
    git(repository, "worktree", "lock", "--reason", "why\nnot", str(parent / "lane\nx"))
    gone = parent / "gone\nx"
    git(repository, "worktree", "add", "-q", "--detach", str(gone), "HEAD")
    shutil.rmtree(gone)
    expected = {str(parent / name): branch for name, branch in weird.items()}

    def check_status(result: subprocess.CompletedProcess[str]) -> None:
        status = _json(result)
        (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
        nested = cast(list[dict[str, object]], row["nested_worktrees"])
        assert len(nested) == 7
        assert {
            str(item["path"]): item["branch"]
            for item in nested if str(item["path"]) in expected
        } == expected
        assert all(item["depth"] == 1 for item in nested if str(item["path"]) in expected)
        absent = [
            item for item in _items(status, "registry_storage_inconsistencies")
            if item["slot"] == "slot01"
        ]
        assert [item["kind"] for item in absent] == ["nested-registration-absent"] * 2
        assert any(str(gone) in str(item["detail"]) for item in absent)

    check_status(command(project, "status", "--format", "json"))
    check_status(_rust("status-text", "--root", str(project), "--format", "json"))
    for doctor in (
        _json(command(project, "doctor", "--format", "json")),
        _json(_rust("doctor-text", "--root", str(project), "--format", "json")),
    ):
        nested = cast(list[dict[str, object]], doctor["nested_worktrees"])
        assert expected.items() <= {
            str(item["path"]): item["branch"] for item in nested
        }.items()
        assert cast(dict[str, int], doctor["counts_by_kind"])[
            "nested-registration-absent"
        ] == 2
    # The same census counts the hold in each edition; the second hold
    # is the already-held answer, warned and counted before it returns.
    for held in (
        command(project, "hold", "slot01", "--reason", "shared host"),
        _rust("hold", "slot01", "--reason", "shared host", "--root", str(project)),
    ):
        assert held.returncode == 0, held.stderr
        assert "hold: 9 nested registrations (7 present, 2 absent)" in held.stderr
        assert str(parent / "lane\nx") in held.stderr


def test_fifo_oversized_and_symlink_nested_links_are_headless_in_both_editions(
    tmp_path: Path,
) -> None:
    """#2790 review: status/doctor never hang on, follow, or load a nested
    link. A FIFO ``.git`` or admin ``HEAD``, either link oversized (the
    HEAD one naming a branch in its first bytes, so truncation would
    show it), and either link a symlink to a valid file are all present
    headless rows. The fake admins are the links' own targets: Git's
    listing reads the real admin, so only the row's read is judged."""

    project, repository, trees = _live_host(tmp_path)
    parent = trees["x"].parent
    names = [
        "fifo-dotgit", "fifo-head", "big-dotgit", "big-head",
        "link-dotgit", "link-head",
    ]
    lanes = {}
    for name in names:
        lanes[name] = parent / name
        git(
            repository, "worktree", "add", "-q", "-b", f"lane/{name}",
            str(lanes[name]), "HEAD",
        )

    def fake_admin(name: str, head: bytes | None) -> Path:
        admin = tmp_path / f"admin-{name}"
        admin.mkdir()
        if head is None:
            os.mkfifo(admin / "HEAD")
        else:
            (admin / "HEAD").write_bytes(head)
        (lanes[name] / ".git").write_bytes(b"gitdir: " + os.fsencode(admin) + b"\n")
        return admin

    (lanes["fifo-dotgit"] / ".git").unlink()
    os.mkfifo(lanes["fifo-dotgit"] / ".git")
    fake_admin("fifo-head", None)
    admin = fake_admin("big-dotgit", b"ref: refs/heads/lane/big-dotgit\n")
    (lanes["big-dotgit"] / ".git").write_bytes(
        b"gitdir: " + os.fsencode(admin) + b"\n" + b" " * (64 * 1024)
    )
    fake_admin("big-head", b"ref: refs/heads/lane/big-head\n" + b" " * 4096)
    admin = fake_admin("link-dotgit", b"ref: refs/heads/lane/link-dotgit\n")
    target = tmp_path / "dotgit-target"
    target.write_bytes(b"gitdir: " + os.fsencode(admin) + b"\n")
    (lanes["link-dotgit"] / ".git").unlink()
    (lanes["link-dotgit"] / ".git").symlink_to(target)
    admin = tmp_path / "admin-link-head"
    admin.mkdir()
    head_target = tmp_path / "head-target"
    head_target.write_bytes(b"ref: refs/heads/lane/link-head\n")
    (admin / "HEAD").symlink_to(head_target)
    (lanes["link-head"] / ".git").write_bytes(b"gitdir: " + os.fsencode(admin) + b"\n")

    def check(nested: list[dict[str, object]]) -> None:
        found = {str(item["path"]): item for item in nested}
        for name in names:
            row = found[str(lanes[name])]
            assert (row["branch"], row["head"], row["depth"]) == (None, None, 1), name

    for result in (
        command(project, "status", "--format", "json"),
        _rust("status-text", "--root", str(project), "--format", "json"),
    ):
        status = _json(result)
        (row,) = [item for item in _items(status, "active") if item["slot"] == "slot01"]
        check(cast(list[dict[str, object]], row["nested_worktrees"]))
    for result in (
        command(project, "doctor", "--format", "json"),
        _rust("doctor-text", "--root", str(project), "--format", "json"),
    ):
        check(cast(list[dict[str, object]], _json(result)["nested_worktrees"]))


def test_persisted_ref_spelling_round_trips_exact_bytes() -> None:
    """#2790: a ref's persisted spelling is reversible, valid text unchanged."""

    exact = os.fsdecode(b"refs/archive/not-utf8-\xff\xfe")
    persisted = wrkslots_cli._persisted_ref(exact)
    assert persisted == "refs/archive/not-utf8-\\udcff\\udcfe"
    assert os.fsencode(wrkslots_cli._ref_from_persisted(persisted)) == (
        b"refs/archive/not-utf8-\xff\xfe"
    )
    # Valid UTF-8, a no-break space and an astral character included,
    # is stored as itself; a pre-#2790 lone surrogate decodes as itself.
    for valid in ("refs/stash", "refs/archive/no\u00a0break", "refs/heads/café-\U0001f600"):
        assert wrkslots_cli._persisted_ref(valid) == valid
        assert wrkslots_cli._ref_from_persisted(valid) == valid
    assert wrkslots_cli._ref_from_persisted(exact) == exact
    # A backslash no writer produced is left for ref validation to refuse.
    with pytest.raises(wrkslots_cli.Refusal):
        wrkslots_cli._validate_git_ref_name(
            wrkslots_cli._ref_from_persisted("refs/archive/a\\udc41"), "ref"
        )
    # Outside surrogateescape's range, and a non-canonical spelling of
    # valid UTF-8, likewise: the Rust reader refuses both too.
    for bad in ("refs/archive/a\\ud800", "refs/archive/a\\udcc2\\udca0"):
        with pytest.raises(wrkslots_cli.Refusal):
            wrkslots_cli._validate_git_ref_name(wrkslots_cli._ref_from_persisted(bad), "ref")


def test_non_utf8_refs_in_salvage_and_record_evidence_are_persisted(
    tmp_path: Path,
) -> None:
    """#2790 sweep: containing, thin-proof, dropped, drift, inventory
    and nested-evidence refs hold the persisted spelling, and the
    typed readers decode it back to the exact bytes."""

    sha = "a" * 40
    containing = os.fsdecode(b"refs/remotes/origin/bad-\xff")
    checkout = wrkslots_cli.Checkout(
        name="repo", path="worktrees/slot-a/repo", repository="../upstream-repo",
        branch="suite/work", start_point=sha, remote="origin",
        remote_url_sha256="b" * 64, landed_ref="refs/remotes/origin/main",
        head=sha, containing_remote_refs=(containing,),
    )
    stored = wrkslots_cli._checkout_to_obj(checkout)
    assert stored["containing_remote_refs"] == ["refs/remotes/origin/bad-\\udcff"]
    assert wrkslots_cli._checkout_from_obj(stored, "checkout") == checkout

    facts = wrkslots_cli._SalvageCandidate(
        head=sha, status_digest="c" * 64, commit=sha, dirty=False,
        remote_authority=wrkslots_cli._RemoteAuthority("origin", "b" * 64),
    )
    drift = wrkslots_cli._CheckoutDrift(
        recorded_branch="suite/work",
        observed_branch=os.fsdecode(b"lane-\xff"),
        recorded_remote_url_sha256="b" * 64,
        observed_remote_url_sha256="b" * 64,
    )
    payload = wrkslots_cli._local_salvage_receipt_payload(
        tmp_path, tmp_path / "bundle", "refs/salvage/x", "node-a", "slot-a", 1,
        checkout, facts, "d" * 64, 1, drift=drift,
        thin_proof=((os.fsdecode(b"refs/heads/bad-\xfe"), sha),),
    )
    json.dumps(payload, ensure_ascii=False).encode("utf-8")  # no lone surrogate anywhere
    thin = cast(dict[str, object], payload["thin_bundle"])
    assert thin["proof"] == [{"ref": "refs/heads/bad-\\udcfe", "commit": sha}]
    receipt = {
        "disposition": "archived-local",
        wrkslots_cli._CHECKOUT_DRIFT_RECEIPT_KEY: payload[
            wrkslots_cli._CHECKOUT_DRIFT_RECEIPT_KEY
        ],
    }
    assert wrkslots_cli._checkout_drift_from_receipt(receipt) == drift
    metadata = wrkslots_cli._shared_salvage_metadata(
        sha, "refs/salvage/x", "d" * 64, 1,
        thin_proof=((os.fsdecode(b"refs/heads/bad-\xfe"), sha),),
    )
    assert metadata["thin_proof"] == [{"ref": "refs/heads/bad-\\udcfe", "commit": sha}]

    dropped = wrkslots_cli._dropped_history_entries(
        wrkslots_cli._PrivateHistory(
            tips=(), commits=0, refs=(), unreferenced=0,
            not_kept=(("stale", sha, os.fsdecode(b"refs/heads/bad-\xff")),),
            unresolvable=(
                (os.fsdecode(b"refs/heads/gone-\xfe"), sha,
                 f"cannot read loose ref {os.fsdecode(b'/x/bad-')}\udcfe"),
            ),
        )
    )
    json.dumps(dropped, ensure_ascii=False).encode("utf-8")
    assert {str(entry["ref"]) for entry in dropped} == {
        "refs/heads/bad-\\udcff", "refs/heads/gone-\\udcfe",
    }
    assert wrkslots_cli._dropped_history_digest(dropped)

    # A real private ref inventory: encoded names, exact-byte digest.
    root = _root(tmp_path)
    checkout_path = _checkout(root)
    subprocess.run(
        [b"git", b"-C", os.fsencode(checkout_path), b"update-ref",
         b"refs/worktree/bad-\xff", b"HEAD"],
        capture_output=True, check=True,
    )
    config = wrkslots_cli._load_config(str(root), None)
    record = wrkslots_cli._load_active(config).slots[0]
    inventory = wrkslots_cli._ref_inventory(
        config, record, record.checkouts[0], checkout_path,
        wrkslots_cli._GitVcs(), None,
    )
    json.dumps(inventory, ensure_ascii=False).encode("utf-8")
    assert ["refs/worktree/bad-\\udcff", record.checkouts[0].head] in cast(
        list[object], inventory["refs"]
    )

    # Nested-repository evidence: display path, reversible ref.
    slot = tmp_path / "slot"
    nested = slot / os.fsdecode(b"cache-\xff") / ".git"
    evidence = wrkslots_cli._nested_git_evidence_item(
        "repo",
        wrkslots_cli._DisposableNestedRepository(
            path=nested, identity=(1, 2, stat.S_IFDIR), head=sha,
            remote_ref=os.fsdecode(b"refs/remotes/origin/bad-\xff"),
            ignored_entries=0, ignored_sample=(),
        ),
        fenced_slot=slot, canonical_slot=slot,
    )
    json.dumps(evidence, ensure_ascii=False).encode("utf-8")
    assert evidence["path"] == f"{slot}/cache-\\udcff/.git"
    assert evidence["remote_ref"] == "refs/remotes/origin/bad-\\udcff"
