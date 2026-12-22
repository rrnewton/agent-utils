"""Read-only trees do not wedge removal or its recovery (#1598).

Build output leaves mode-0555 directories.  Forward removal makes the
fenced tree's own directories writable after every judgment and before
the first deletion, so Git can empty what it unregisters.  A removal
that still dies inside ``git worktree remove`` -- the registration
gone, ``.git`` gone or left dangling by the filesystem's directory
order, files left, the journal already naming the checkout
in ``removing`` -- is finished by recovery by archiving that residue,
never by deleting it unseen.  Beside that fence another slot's hold
proceeds, but a removal that would write a journal of its own refuses
naming the fenced slot instead of taking its journal; letting such a
removal proceed needs a scoped ordinary finish and recovery that can
coexist with another finish, and Rust finish recovery stays with
Python.  Both remain #1598's named remainder.
"""

from __future__ import annotations

import contextlib
import json
import os
import shutil
import stat
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.test_lifecycle import (
    _kill_grouped_batch_after_prepare,
    active_slots,
    allow_test_host_for_absent_validate_recovery,
    checkout,
    command,
    create,
    finish,
    git,
    make_project,
    mark_owner_dead,
    prepare_absent_validate_row,
    prepare_dead_validate_slots,
    remove,
    set_liveness,
    stub_validate_batch_censuses,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _config(project: Path) -> cli.Config:
    return cli._load_config(str(project), "testhost")


def _restore_write(root: Path) -> None:
    """Give every real directory back owner write, wherever a failure left it."""

    for dirpath, dirnames, _filenames in os.walk(root):
        with contextlib.suppress(OSError):
            Path(dirpath).chmod(0o755)
        dirnames[:] = [
            name for name in dirnames if not (Path(dirpath) / name).is_symlink()
        ]
        for name in dirnames:
            with contextlib.suppress(OSError):
                (Path(dirpath) / name).chmod(0o755)


def _project(tmp_path: Path, *, flat: bool = False) -> tuple[Path, Path, Path]:
    """A project whose tracked tree has a/b/f and a link to an outside sentinel."""

    project, repository, _remote = make_project(
        tmp_path,
        cache_globs=("target",),
        worktrees_directory="worktrees/slots" if flat else "worktrees",
        layout="flat" if flat else None,
    )
    sentinel = tmp_path / "outside"
    sentinel.mkdir()
    (sentinel / "keep").write_text("keep\n", encoding="utf-8")
    sentinel.chmod(0o555)
    (repository / "a" / "b").mkdir(parents=True)
    (repository / "a" / "b" / "f").write_text("f\n", encoding="utf-8")
    (repository / ".gitignore").write_text("target/\n", encoding="utf-8")
    (repository / "link").symlink_to(sentinel, target_is_directory=True)
    git(repository, "add", ".gitignore", "a", "link")
    git(repository, "commit", "-m", "readonly tree")
    git(repository, "push", "origin", "main")
    return project, repository, sentinel


def _cache(tree: Path) -> None:
    (tree / "target" / "debug").mkdir(parents=True)
    (tree / "target" / "debug" / "artifact").write_text("cache\n", encoding="utf-8")


def _make_read_only(tree: Path) -> None:
    for path in (tree / "a" / "b", tree / "a", tree):
        path.chmod(0o555)


def _assert_sentinel(sentinel: Path) -> None:
    assert stat.S_IMODE(sentinel.stat().st_mode) == 0o555
    assert (sentinel / "keep").read_text(encoding="utf-8") == "keep\n"


def _fenced_journal(project: Path) -> tuple[Path, dict[str, object], Path]:
    config = _config(project)
    journal = cli._journal_path(config)
    raw = json.loads(journal.read_text(encoding="utf-8"))
    assert isinstance(raw, dict)
    record = cli._record_from_obj(raw["record"], "finish journal.record")
    return journal, raw, cli._finish_fenced_slot(config, record, raw)


def _recover(project: Path) -> int:
    return cli.main(
        [
            "--project-root",
            str(project),
            "recover",
            "--slot",
            "slot01",
            "--coordinator-authorized",
            "--coordinator-pid",
            str(os.getpid()),
        ]
    )


def _git_admin(tree: Path) -> Path:
    admin = Path(
        (tree / ".git").read_text(encoding="utf-8").removeprefix("gitdir:").strip()
    )
    return admin if admin.is_absolute() else tree / admin


def _delete_registration(tree: Path) -> Path:
    """Delete only the registration, leaving ``.git`` naming what is gone."""

    admin = _git_admin(tree)
    shutil.rmtree(admin)
    return admin


def _delete_git_and_registration(tree: Path) -> None:
    """Leave only a checkout's files, as a failed ``git worktree remove`` does."""

    _delete_registration(tree)
    (tree / ".git").unlink()


def _residue_directory(config: cli.Config, slot: str, fenced_name: str) -> Path:
    return (
        cli._default_salvage_archive_root(config)
        / cli._LOCAL_SALVAGE_DIRECTORY
        / "testhost"
        / slot
        / "1"
        / "fenced-residue"
        / fenced_name
    )


def _fence_readonly_slot01(
    project: Path,
) -> tuple[Path, dict[str, object], Path]:
    """Fence slot01's read-only tree in a subprocess that then exits.

    The journal actor is therefore provably dead, exactly as a removal
    that refused or was killed after its path fence leaves it.
    """

    tree = checkout(project)
    _cache(tree)
    _make_read_only(tree)
    interrupted = command(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-path-fence"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    journal, raw, fenced = _fenced_journal(project)
    assert raw["kind"] == "finish"
    assert raw["slot"] == "slot01"
    assert cli._journal_blocker(raw, journal)[0] == "dead"
    assert (fenced / "product" / "a" / "b" / "f").is_file()
    return journal, raw, fenced


def test_agent_remove_empties_a_read_only_tree(tmp_path: Path) -> None:
    try:
        project, repository, sentinel = _project(tmp_path)
        assert create(project).returncode == 0
        tree = checkout(project)
        head = git(repository, "rev-parse", "refs/heads/codex/task").stdout.strip()
        handed_off = finish(project)
        assert handed_off.returncode == 0, handed_off.stderr
        mark_owner_dead(project, slot="slot01")
        set_liveness(project, "dead")
        _cache(tree)
        # The read-only root is load-bearing: it blocks the configured
        # cache's final rmdir if the walk runs after cache deletion.
        _make_read_only(tree)

        removed = remove(project)

        assert removed.returncode == 0, removed.stderr
        assert not tree.parent.exists()
        assert active_slots(project) == []
        _assert_sentinel(sentinel)
        assert git(
            repository, "rev-parse", "--verify", "refs/heads/codex/task"
        ).stdout.strip() == head
    finally:
        _restore_write(tmp_path)


def test_validate_remove_empties_a_read_only_tree(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The plain, non-subvolume validate path: no subvolume delete can
    # carry this one, so the writable walk and Git do the work.
    try:
        project, repository, sentinel = _project(tmp_path)
        slot_path = prepare_dead_validate_slots(project, ("slot01",))["slot01"]
        tree = checkout(project, slot="slot01", slot_type="validate")
        assert tree == slot_path / "product"
        _cache(tree)
        branch = cli._load_active(_config(project)).slots[0].checkouts[0].branch
        _make_read_only(tree)
        stub_validate_batch_censuses(monkeypatch)

        code = cli.main(
            [
                "--project-root",
                str(project),
                "remove-validate-batch",
                "--coordinator-authorized",
                "--coordinator-pid",
                str(os.getpid()),
                "--slot",
                "slot01=1",
                "--format",
                "json",
            ]
        )

        captured = capsys.readouterr()
        assert code == 0, captured.err
        report = json.loads(captured.out)
        assert report.get("removed") == [{"generation": 1, "slot": "slot01"}]
        assert report.get("retained") == []
        assert not slot_path.exists()
        assert active_slots(project) == []
        _assert_sentinel(sentinel)
        assert (
            git(
                repository,
                "rev-parse",
                "--verify",
                "--quiet",
                f"refs/heads/{branch}",
                check=False,
            ).returncode
            != 0
        )
    finally:
        _restore_write(tmp_path)


@pytest.mark.ordinary_environment(
    reason="mode 0555 must actually deny Git: the namespace shards map the user to root, whose DAC override empties the tree, so no midpoint occurs (#1598)"
)
@pytest.mark.skipif(os.geteuid() == 0, reason="mode 0555 does not deny root")
def test_recovery_archives_the_real_git_midpoint(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    try:
        project, repository, sentinel = _project(tmp_path)
        assert create(project).returncode == 0
        assert (
            create(
                project, slot="slot02", agent="codex-2", branch="codex/task2"
            ).returncode
            == 0
        )
        tree = checkout(project)
        head = git(repository, "rev-parse", "refs/heads/codex/task").stdout.strip()
        handed_off = finish(project)
        assert handed_off.returncode == 0, handed_off.stderr
        mark_owner_dead(project, slot="slot01")
        set_liveness(project, "dead")
        _cache(tree)
        _make_read_only(tree)

        original = cli._GitVcs.remove_worktree

        def reapply_read_only(
            self: cli._GitVcs, source: Path, fenced_tree: Path, *, force: bool = False
        ) -> None:
            # The forward walk already ran; put the tree back the way a
            # removal without it met Git.  The root stays writable, so
            # Git deletes the registration and then fails emptying the
            # tree at a, exactly the audited midpoint.
            (fenced_tree / "a" / "b").chmod(0o555)
            (fenced_tree / "a").chmod(0o555)
            original(self, source, fenced_tree, force=force)

        monkeypatch.setattr(cli._GitVcs, "remove_worktree", reapply_read_only)
        code = cli.main(
            [
                "--project-root",
                str(project),
                "remove",
                "slot01",
                "--coordinator-authorized",
                "--coordinator-pid",
                str(os.getpid()),
                "--expected-generation",
                "1",
            ]
        )
        monkeypatch.setattr(cli._GitVcs, "remove_worktree", original)
        assert code == 3, capsys.readouterr()
        capsys.readouterr()

        journal, raw, fenced = _fenced_journal(project)
        assert raw["removing"] == ["product"]
        assert raw["removed"] == []
        # Git stops emptying the tree at the first entry it cannot
        # delete, in directory order, so whether .git went first is the
        # filesystem's choice: btrfs puts it before a, ext4 after it.
        # Either way the registration is gone, and a surviving .git is
        # only a file naming that deleted registration.
        git_file = fenced / "product" / ".git"
        if git_file.exists() or git_file.is_symlink():
            assert git_file.is_file() and not git_file.is_symlink()
            assert not _git_admin(fenced / "product").exists()
        assert (fenced / "product" / "a" / "b" / "f").is_file()
        listed = git(repository, "worktree", "list", "--porcelain").stdout
        assert str(tree) not in listed
        assert str(fenced / "product") not in listed
        fenced_name = fenced.name

        # A captured identity whose process has exited, so the journal
        # is a dead actor's and an unrelated slot can still be held.
        sleeper = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(3600)"]
        )
        try:
            identity = cli._read_process_identity(sleeper.pid)
        finally:
            sleeper.kill()
            sleeper.wait(timeout=5)
        assert cli._process_state(identity)[0] == "dead"
        config = _config(project)
        raw["owner"] = cli._identity_to_obj(identity)
        cli._write_journal(config, raw, journal_path=journal)

        assert (
            cli.main(
                [
                    "--project-root",
                    str(project),
                    "hold",
                    "slot02",
                    "--reason",
                    "keep",
                ]
            )
            == 0
        )
        capsys.readouterr()
        assert _recover(project) == 0, capsys.readouterr().err

        assert not fenced.exists()
        assert not journal.exists()
        assert [row.slot for row in cli._load_active(config).slots] == ["slot02"]
        _assert_sentinel(sentinel)
        assert git(
            repository, "rev-parse", "--verify", "refs/heads/codex/task"
        ).stdout.strip() == head
        residue = (
            cli._default_salvage_archive_root(config)
            / cli._LOCAL_SALVAGE_DIRECTORY
            / "testhost"
            / "slot01"
            / "1"
            / "fenced-residue"
            / fenced_name
        )
        receipt = json.loads((residue / "receipt.json").read_text(encoding="utf-8"))
        assert receipt["kind"] == "fenced-slot-residue"
        assert receipt["entries"] == ["product"]
        assert (residue / "product" / "a" / "b" / "f").read_text(
            encoding="utf-8"
        ) == "f\n"
    finally:
        _restore_write(tmp_path)


def _fenced_agent(
    tmp_path: Path, *, flat: bool = False
) -> tuple[Path, Path, Path, dict[str, object], Path]:
    """One agent slot interrupted at its path fence, before any Git call."""

    project, repository, _sentinel = _project(tmp_path, flat=flat)
    assert create(project).returncode == 0
    handed_off = finish(project)
    assert handed_off.returncode == 0, handed_off.stderr
    mark_owner_dead(project, slot="slot01")
    set_liveness(project, "dead")
    interrupted = command(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
        env={"WRKSLOTS_TEST_INTERRUPT": "after-path-fence"},
    )
    assert interrupted.returncode == 86, interrupted.stderr
    journal, raw, fenced = _fenced_journal(project)
    return project, repository, journal, raw, fenced


def test_recovery_refuses_missing_git_without_removing_intent(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    try:
        project, repository, journal, raw, fenced = _fenced_agent(tmp_path)
        assert raw.get("removing", []) == []
        _delete_git_and_registration(fenced / "product")
        assert str(fenced / "product") not in git(
            repository, "worktree", "list", "--porcelain"
        ).stdout

        assert _recover(project) == 3
        capsys.readouterr()

        assert journal.is_file()
        assert (fenced / "product" / "a" / "b" / "f").is_file()
        assert active_slots(project) != []
    finally:
        _restore_write(tmp_path)


def test_recovery_refuses_missing_git_while_git_still_lists_it(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    try:
        project, repository, journal, raw, fenced = _fenced_agent(tmp_path)
        (fenced / "product" / ".git").unlink()
        raw["removing"] = ["product"]
        cli._write_journal(_config(project), raw, journal_path=journal)
        assert str(fenced / "product") in git(
            repository, "worktree", "list", "--porcelain"
        ).stdout

        assert _recover(project) == 3
        capsys.readouterr()

        assert journal.is_file()
        assert (fenced / "product" / "a" / "b" / "f").is_file()
        assert active_slots(project) != []
    finally:
        _restore_write(tmp_path)


def test_recovery_archives_journaled_residue_with_a_dangling_git_file(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # The ext4 spelling of the real midpoint, made by hand so a btrfs
    # host exercises it too: Git deleted the registration, then stopped
    # emptying the tree before directory order reached .git.  The
    # journal's removing intent is what licenses archiving an agent
    # checkout, and only a gitfile naming the deleted registration
    # counts, so the same tree refuses first unjournaled and then with
    # a malformed .git.
    try:
        project, repository, journal, raw, fenced = _fenced_agent(tmp_path)
        tree = fenced / "product"
        head = git(repository, "rev-parse", "refs/heads/codex/task").stdout.strip()
        git_file = tree / ".git"
        gitfile = git_file.read_bytes()
        admin = _delete_registration(tree)
        assert not admin.exists()
        assert str(tree) not in git(
            repository, "worktree", "list", "--porcelain"
        ).stdout
        (tree / "a" / "b").chmod(0o555)
        (tree / "a").chmod(0o555)
        assert raw.get("removing", []) == []

        assert _recover(project) == 3
        capsys.readouterr()
        assert journal.is_file()
        assert (tree / "a" / "b" / "f").is_file()

        raw["removing"] = ["product"]
        cli._write_journal(_config(project), raw, journal_path=journal)
        git_file.write_text("not a gitfile\n", encoding="utf-8")
        assert _recover(project) == 3
        capsys.readouterr()
        assert journal.is_file()
        assert (tree / "a" / "b" / "f").is_file()

        git_file.write_bytes(gitfile)
        assert _recover(project) == 0, capsys.readouterr().err

        assert not fenced.exists()
        assert not journal.exists()
        assert active_slots(project) == []
        assert git(
            repository, "rev-parse", "--verify", "refs/heads/codex/task"
        ).stdout.strip() == head
        residue = _residue_directory(_config(project), "slot01", fenced.name)
        receipt = json.loads((residue / "receipt.json").read_text(encoding="utf-8"))
        assert receipt["kind"] == "fenced-slot-residue"
        assert receipt["entries"] == ["product"]
        assert (residue / "product" / "a" / "b" / "f").read_text(
            encoding="utf-8"
        ) == "f\n"
        assert (residue / "product" / ".git").read_bytes() == gitfile
    finally:
        _restore_write(tmp_path)


def test_writable_walk_skips_symlinks_and_keeps_non_utf8_names(
    tmp_path: Path,
) -> None:
    try:
        root = tmp_path / "slot"
        nested = root / "a" / "b"
        nested.mkdir(parents=True)
        (nested / "f").write_text("f\n", encoding="utf-8")
        non_utf8 = root / os.fsdecode(b"dir-\xff")
        non_utf8.mkdir()
        sentinel = tmp_path / "sentinel"
        sentinel.mkdir()
        (sentinel / "keep").write_text("keep\n", encoding="utf-8")
        (root / "link").symlink_to(sentinel, target_is_directory=True)
        for path in (nested, root / "a", non_utf8, sentinel, root):
            path.chmod(0o555)

        cli._make_removal_tree_writable(root)

        for path in (root, root / "a", nested, non_utf8):
            assert stat.S_IMODE(path.stat().st_mode) == 0o755
        _assert_sentinel(sentinel)
    finally:
        _restore_write(tmp_path)


def test_writable_walk_refuses_a_child_mount_before_chmod(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    try:
        root = tmp_path / "slot"
        child = root / "child"
        child.mkdir(parents=True)
        child.chmod(0o555)
        real = cli._fd_mount_id

        def faked(fd: int, label: str) -> int:
            return real(fd, label) + 999 if label == str(child) else real(fd, label)

        monkeypatch.setattr(cli, "_fd_mount_id", faked)
        with pytest.raises(cli.Refusal, match="another mount"):
            cli._make_removal_tree_writable(root)
        assert stat.S_IMODE(child.stat().st_mode) == 0o555
    finally:
        _restore_write(tmp_path)


def test_census_refusal_keeps_residue_fenced_and_retry_recovers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # A late private census that cannot close rolls an ordinary fence
    # back (#1923), but journaled-removing residue has no registration
    # to repair and no canonical checkout the reclaim checks could
    # judge, so rolling it back would wedge it forever.  The fence,
    # journal and seal stay exactly where recover can resume them.
    try:
        project, _repository, _remote = make_project(tmp_path)
        slot_paths = prepare_dead_validate_slots(project, ("slot01", "slot02"))
        stub_validate_batch_censuses(monkeypatch)
        _kill_grouped_batch_after_prepare(project, monkeypatch, ("slot01", "slot02"))
        config = _config(project)
        finish_path = cli._finish_journal_path(config, "slot01")
        seal_path = cli._validate_batch_seal_journal_path(config)
        seal_before = seal_path.read_bytes()
        raw = json.loads(finish_path.read_text(encoding="utf-8"))
        assert isinstance(raw, dict)
        record = cli._record_from_obj(raw["record"], "finish journal.record")
        fenced = cli._finish_fenced_slot(config, record, raw)
        checkout_record = record.checkouts[0]
        _moved, tree = cli._checkout_at_slot(config, record, checkout_record, fenced)
        assert (tree / "seed.txt").is_file()
        _delete_git_and_registration(tree)
        tree.chmod(0o555)
        raw["removing"] = [checkout_record.name]
        raw["removed"] = []
        cli._write_journal(config, raw, journal_path=finish_path)
        journal_before = json.loads(finish_path.read_text(encoding="utf-8"))
        # No validation slice decides this one: the census below does.
        monkeypatch.setattr(cli, "_slice_subtree_state", lambda *_a, **_k: "unknown")

        def unclosed(
            _paths: Sequence[Path], *, budget: cli._ReadOnlyCommandBudget
        ) -> cli._ProcessPathCensus:
            del budget
            raise cli._CensusDidNotClose("same-UID process census did not close", ())

        def recover() -> int:
            return cli.main(
                [
                    "--project-root",
                    str(project),
                    "recover",
                    "--coordinator-pid",
                    str(os.getpid()),
                    "--slot",
                    "slot01",
                ]
            )

        monkeypatch.setattr(cli, "_capture_same_uid_process_path_census", unclosed)
        assert recover() == 3
        err = capsys.readouterr().err
        assert "did not close" in err
        assert "journaled-removing" in err
        assert not slot_paths["slot01"].exists()
        assert (tree / "seed.txt").is_file()
        assert not (tree / ".git").exists()
        journal_after = json.loads(finish_path.read_text(encoding="utf-8"))
        assert journal_after["phase"] == journal_before["phase"]
        assert journal_after["removing"] == [checkout_record.name]
        assert journal_after["removed"] == []
        assert seal_path.read_bytes() == seal_before

        stub_validate_batch_censuses(monkeypatch)
        assert recover() == 0, capsys.readouterr().err
        assert not fenced.exists()
        assert not slot_paths["slot01"].exists()
        assert not finish_path.exists()
        # slot02 is still sealed: the seal outlives slot01's finish.
        assert seal_path.is_file()
        assert "slot01" not in {row.slot for row in cli._load_active(config).slots}
        residue = _residue_directory(config, "slot01", fenced.name)
        receipt = json.loads((residue / "receipt.json").read_text(encoding="utf-8"))
        assert receipt["entries"] == [checkout_record.name]
        assert (residue / checkout_record.name / "seed.txt").read_text(
            encoding="utf-8"
        ) == "seed\n"
    finally:
        _restore_write(tmp_path)


def test_flat_image_root_residue_never_archives_lost_found(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # mkfs leaves a root-owned mode-0700 lost+found at an ext4 image
    # root.  A nonempty flat residue archives the checkout's own
    # entries only; copying lost+found across filesystems would raise
    # an unhandled PermissionError partway through the archive.  The
    # fixture's lost+found is this user's, so what pins the fix is
    # that it is never selected and the image destroy still finds it.
    try:
        project, repository, journal, raw, fenced = _fenced_agent(tmp_path, flat=True)
        assert (fenced / "a" / "b" / "f").is_file()
        _delete_git_and_registration(fenced)
        (fenced / "lost+found").mkdir()
        (fenced / "lost+found").chmod(0o700)
        (fenced / "a" / "b").chmod(0o555)
        (fenced / "a").chmod(0o555)
        raw["removing"] = ["product"]
        raw["removed"] = []
        config = _config(project)
        cli._write_journal(config, raw, journal_path=journal)
        assert str(fenced) not in git(
            repository, "worktree", "list", "--porcelain"
        ).stdout
        monkeypatch.setattr(
            cli,
            "_is_owned_image_root",
            lambda path: Path(os.path.abspath(path)) == Path(os.path.abspath(fenced)),
        )
        real_remove = cli._remove_slot_directory
        destroyed: list[set[str]] = []

        def destroy_image(config_arg: cli.Config, path: Path) -> None:
            if path != fenced:
                real_remove(config_arg, path)
                return
            # Destroying the real image deletes its file system, mkfs
            # residue included; record what the archive left for it.
            destroyed.append({entry.name for entry in path.iterdir()})
            if (path / "lost+found").is_dir():
                (path / "lost+found").rmdir()
            path.rmdir()

        monkeypatch.setattr(cli, "_remove_slot_directory", destroy_image)
        assert _recover(project) == 0, capsys.readouterr().err

        assert destroyed == [{"lost+found"}]
        assert not fenced.exists()
        assert not journal.exists()
        assert active_slots(project) == []
        residue = _residue_directory(config, "slot01", fenced.name)
        receipt = json.loads((residue / "receipt.json").read_text(encoding="utf-8"))
        assert "lost+found" not in receipt["entries"]
        assert "a" in receipt["entries"]
        assert not (residue / "lost+found").exists()
        assert (residue / "a" / "b" / "f").read_text(encoding="utf-8") == "f\n"
    finally:
        _restore_write(tmp_path)


def test_residue_entries_keep_lost_found_off_an_image_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Only an owned image root's lost+found is mkfs residue; a plain
    # flat checkout's own directory of that name is residue to archive,
    # and a nested checkout is archived whole either way.
    root = tmp_path / "slot"
    (root / "lost+found").mkdir(parents=True)
    (root / "seed.txt").write_text("seed\n", encoding="utf-8")
    monkeypatch.setattr(cli, "_is_owned_image_root", lambda _path: False)
    assert set(cli._fenced_checkout_residue_entries(root, root)) == {
        "lost+found",
        "seed.txt",
    }
    monkeypatch.setattr(cli, "_is_owned_image_root", lambda _path: True)
    assert cli._fenced_checkout_residue_entries(root, root) == ["seed.txt"]
    assert cli._fenced_checkout_residue_entries(root / "product", root) == ["product"]


def test_other_slot_holds_beside_fence_but_its_removal_never_takes_the_journal(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    # #1700 steps a slot-local mutation past a dead actor's finish, and
    # a hold writes no journal, so it proceeds.  An ordinary removal
    # writes this machine's one ACTIVE journal -- the file the fenced
    # slot's finish already occupies -- so stepping past it there
    # overwrote that finish and then cleared it, orphaning the fenced
    # tree with no journal to recover it by.  A new finish refuses by
    # name instead, until recover finishes the first slot.
    try:
        project, _repository, sentinel = _project(tmp_path)
        assert create(project).returncode == 0
        made = create(
            project, slot="slot02", agent="codex-2", branch="codex/task2"
        )
        assert made.returncode == 0, made.stderr
        assert finish(project).returncode == 0
        handed_off = finish(project, slot="slot02", agent="codex-2")
        assert handed_off.returncode == 0, handed_off.stderr
        mark_owner_dead(project, slot="slot01")
        mark_owner_dead(project, slot="slot02")
        set_liveness(project, "dead")
        journal, _raw, fenced = _fence_readonly_slot01(project)
        journal_before = journal.read_bytes()
        other = checkout(project, slot="slot02")

        for verb, extra in (("hold", ["--reason", "keep"]), ("unhold", [])):
            assert (
                cli.main(
                    ["--project-root", str(project), verb, "slot02", *extra]
                )
                == 0
            ), capsys.readouterr().err
            capsys.readouterr()
        refused = remove(project, slot="slot02")

        assert refused.returncode == 3, refused.stdout + refused.stderr
        assert "interrupted mutation for slot 'slot01'" in refused.stderr
        assert (
            "run 'wrkslots recover --coordinator-pid PID --slot slot01' first"
            in refused.stderr
        )
        assert journal.read_bytes() == journal_before
        assert (fenced / "product" / "a" / "b" / "f").is_file()
        assert (other / "a" / "b" / "f").is_file()
        config = _config(project)
        assert [row.slot for row in cli._load_active(config).slots] == [
            "slot01",
            "slot02",
        ]

        assert _recover(project) == 0, capsys.readouterr().err
        removed = remove(project, slot="slot02")
        assert removed.returncode == 0, removed.stderr
        assert not fenced.exists()
        assert not journal.exists()
        assert active_slots(project) == []
        _assert_sentinel(sentinel)
    finally:
        _restore_write(tmp_path)


def test_absent_validate_removal_never_takes_a_fenced_slots_journal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The other global-journal removal: an absent validate row
    # reconciles through the same ACTIVE journal, and it reached that
    # write with no journal gate at all.
    try:
        project, repository, _sentinel = _project(tmp_path)
        assert create(project).returncode == 0
        prepare_absent_validate_row(
            project, repository, slot="gone", agent="validate-gone"
        )
        assert finish(project).returncode == 0
        mark_owner_dead(project, slot="slot01")
        set_liveness(project, "dead")
        journal, _raw, fenced = _fence_readonly_slot01(project)
        journal_before = journal.read_bytes()
        allow_test_host_for_absent_validate_recovery(project, monkeypatch)

        def remove_gone() -> int:
            return cli.main(
                [
                    "--project-root",
                    str(project),
                    "remove",
                    "gone",
                    "--validate-complete",
                    "--coordinator-authorized",
                    "--coordinator-pid",
                    str(os.getpid()),
                    "--expected-generation",
                    "1",
                ]
            )

        assert remove_gone() == 3
        err = capsys.readouterr().err
        assert "interrupted mutation for slot 'slot01'" in err
        assert journal.read_bytes() == journal_before
        assert (fenced / "product" / "a" / "b" / "f").is_file()
        config = _config(project)
        assert sorted(row.slot for row in cli._load_active(config).slots) == [
            "gone",
            "slot01",
        ]

        assert _recover(project) == 0, capsys.readouterr().err
        assert remove_gone() == 0, capsys.readouterr().err
        assert not fenced.exists()
        assert not journal.exists()
        assert active_slots(project) == []
    finally:
        _restore_write(tmp_path)
