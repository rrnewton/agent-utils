"""Exact-path prune of an absent validation checkout's registration (#2497 R2a).

`recover-absent-validate-rows` refuses a row whose checkout directory is
gone while Git still registers it, and nothing in wrkslots removed that
registration: the only prunes were repository-wide `git worktree prune`,
which also drops every other worktree whose directory is momentarily
absent (#2392 F2), and which never drops wrkslots' own "in worktrees image"
lock. `--prune-own-registration` retires exactly the requested rows' own
registrations, with the removal routes' deletion proof and exact retirement
(#2392 F2): no `git worktree prune`, and no Git command that deletes files.

Hermetic: worktree representation, no root, no image; every check here is
on state (admin directories, ACTIVE rows, JSON), never on elapsed time.
"""

from __future__ import annotations

import dataclasses
import errno
import json
import os
import shutil
import subprocess
from collections.abc import Iterator, Sequence
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots import slotimage, worktreesimage
from wrkslots.tests.test_lifecycle import (
    allow_test_host_for_absent_validate_recovery,
    create,
    make_project,
    make_validate_row_absent,
    mark_recorded_owner_dead,
    raw_command,
    write_absent_validate_input,
)

OWN_LOCK = wrkslots.WORKTREES_IMAGE_LOCK_REASON


def git(repository: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repository), *args], check=True, capture_output=True, text=True
    ).stdout


def admin_snapshot(repository: Path) -> dict[str, dict[str, str | None]]:
    """Every linked worktree admin directory with its identifying files."""

    root = repository / ".git" / "worktrees"
    snapshot: dict[str, dict[str, str | None]] = {}
    for admin in sorted(root.iterdir()) if root.is_dir() else ():
        files: dict[str, str | None] = {}
        for name in ("gitdir", "locked", "HEAD"):
            path = admin / name
            if path.is_file():
                files[name] = path.read_text(encoding="utf-8")
            else:
                files[name] = "<not a file>" if os.path.lexists(path) else None
        snapshot[admin.name] = files
    return snapshot


def retired_leftovers(repository: Path) -> list[str]:
    """What an exact retirement left beside ``worktrees/`` (nothing once it finished)."""

    moved = repository / ".git" / wrkslots.RETIRED_REGISTRATIONS_DIR
    return sorted(entry.name for entry in moved.iterdir()) if moved.is_dir() else []


def admin_for(repository: Path, path: Path) -> str:
    matches = [
        name
        for name, files in admin_snapshot(repository).items()
        if files["gitdir"] is not None and files["gitdir"].strip() == str(path / ".git")
    ]
    assert len(matches) == 1, matches
    return matches[0]


@pytest.fixture
def no_global_prune(monkeypatch: pytest.MonkeyPatch) -> Iterator[list[list[str]]]:
    """Fail the test on any wrkslots `git worktree prune` or `git worktree remove`."""

    calls: list[list[str]] = []
    original = wrkslots._GitVcs._run  # a staticmethod

    def guarded(
        repository: Path, args: Sequence[str], *, check: bool = True, **kw: object
    ) -> subprocess.CompletedProcess[str]:
        calls.append(list(args))
        assert list(args[:2]) != ["worktree", "prune"], f"repository-wide prune: {args}"
        assert list(args[:2]) != ["worktree", "remove"], f"a deleting git command: {args}"
        return original(repository, args, check=check, **kw)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots._GitVcs, "_run", staticmethod(guarded))
    yield calls


def validate_rows(project: Path, names: list[str]) -> dict[str, wrkslots.ActiveRecord]:
    for index, name in enumerate(names):
        made = create(project, slot=name, agent=f"validate-{index}", branch=None, slot_type="validate")
        assert made.returncode == 0, made.stderr
    return {name: mark_recorded_owner_dead(project, name) for name in names}


def checkout_path(project: Path, record: wrkslots.ActiveRecord) -> Path:
    config = wrkslots._load_config(str(project), "testhost")
    return wrkslots._stored_path(config, record.checkouts[0].path, "checkout").absolute()


def recover(
    project: Path,
    records: list[wrkslots.ActiveRecord],
    *,
    prune: bool = True,
    apply: bool = True,
    output_format: str = "json",
) -> int:
    args = [
        "--project-root",
        str(project),
        "recover-absent-validate-rows",
        "--input",
        str(write_absent_validate_input(project, records)),
        "--format",
        output_format,
    ]
    if apply:
        args += ["--apply", "--coordinator-authorized", "--coordinator-pid", str(os.getpid())]
    if prune:
        args.append("--prune-own-registration")
    return wrkslots.main(args)


def active_slot_names(project: Path) -> set[str]:
    config = wrkslots._load_config(str(project), "testhost")
    return {record.slot for record in wrkslots._load_active_snapshot(config).slots}


def test_prune_retires_the_row_and_touches_no_other_registration(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["target", "sibling", "foreign", "present"])
    paths = {name: checkout_path(project, record) for name, record in rows.items()}
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(paths["target"]))
    git(repository, "worktree", "lock", "--reason", "lane: keep this one", str(paths["foreign"]))
    make_validate_row_absent(project, repository, rows["target"], unregister=False)
    make_validate_row_absent(project, repository, rows["foreign"], unregister=False)
    # The sibling's directory is only momentarily absent (as under an
    # unmounted image): a repository-wide prune would detach it.
    sibling_slot = paths["sibling"].parent
    aside = sibling_slot.with_name(sibling_slot.name + "-aside")
    sibling_slot.rename(aside)
    target_admin = admin_for(repository, paths["target"])
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["target"]]) == 0, capsys.readouterr().err
    captured = capsys.readouterr()

    payload = json.loads(captured.out)
    assert [row["outcome"] for row in payload["rows"]] == ["recovered"]
    pruned = payload["pruned_registrations"]
    assert len(pruned) == 1
    assert pruned[0]["slot"] == "target"
    assert pruned[0]["path"] == str(paths["target"])
    assert pruned[0]["admin"] == target_admin
    assert pruned[0]["lock"] == OWN_LOCK
    assert pruned[0]["head"] == (before[target_admin]["HEAD"] or "").strip()
    assert "wrkslots: registration-pruned:" in captured.err
    after = admin_snapshot(repository)
    expected = {name: files for name, files in before.items() if name != target_admin}
    assert after == expected  # every other admin directory byte-identical
    assert retired_leftovers(repository) == []
    assert "target" not in active_slot_names(project)
    assert {"sibling", "foreign", "present"} <= active_slot_names(project)
    assert not any(call[:2] == ["worktree", "prune"] for call in no_global_prune)
    aside.rename(sibling_slot)
    assert paths["sibling"] in wrkslots._GitVcs().listed_worktrees(repository)


def test_foreign_lock_refuses_by_name_and_changes_nothing(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["foreign"])
    path = checkout_path(project, rows["foreign"])
    git(repository, "worktree", "lock", "--reason", "lane: keep this one", str(path))
    make_validate_row_absent(project, repository, rows["foreign"], unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["foreign"]]) != 0
    captured = capsys.readouterr()

    payload = json.loads(captured.out)
    assert payload["pruned_registrations"] == []
    assert payload["rows"][0]["outcome"] == "refused"
    assert payload["rows"][0]["detail"].startswith(wrkslots.REGISTRATION_FOREIGN_LOCK + ":")
    assert payload["rows"][0]["refusal_class"] == "operator"
    assert "lane: keep this one" in payload["rows"][0]["detail"]
    assert admin_snapshot(repository) == before
    assert "foreign" in active_slot_names(project)


def test_without_the_flag_the_registration_still_refuses_and_output_is_unchanged(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]], prune=False) != 0
    payload = json.loads(capsys.readouterr().out)

    assert "pruned_registrations" not in payload
    assert payload["rows"][0]["detail"].startswith("Git still registers absent validation checkout")
    assert admin_snapshot(repository) == before


def test_the_flag_requires_apply(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]], apply=False) != 0
    payload = json.loads(capsys.readouterr().out)

    assert "requires --apply" in payload["rows"][0]["detail"]
    assert admin_snapshot(repository) == before


@pytest.mark.parametrize("obstacle", ("held", "owner-live"))
def test_a_row_refused_for_another_reason_keeps_its_registration(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    obstacle: str,
) -> None:
    project, repository, _remote = make_project(tmp_path)
    if obstacle == "owner-live":
        made = create(project, slot="gone", agent="validate-0", branch=None, slot_type="validate")
        assert made.returncode == 0, made.stderr
        config = wrkslots._load_config(str(project), "testhost")
        record = wrkslots._find_record(wrkslots._load_active(config), "gone")
    else:
        record = validate_rows(project, ["gone"])["gone"]
        held = raw_command(project, "hold", "gone", "--reason", "operator hold")
        assert held.returncode == 0, held.stderr
        config = wrkslots._load_config(str(project), "testhost")
        record = wrkslots._find_record(wrkslots._load_active(config), "gone")
    make_validate_row_absent(project, repository, record, unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [record]) != 0
    payload = json.loads(capsys.readouterr().out)

    assert payload["pruned_registrations"] == []
    detail = payload["rows"][0]["detail"]
    assert ("is held" in detail) if obstacle == "held" else ("still live" in detail), detail
    assert admin_snapshot(repository) == before


def test_a_refusal_in_any_row_retires_nothing_and_a_rerun_recovers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["a-plain", "b-foreign"])
    paths = {name: checkout_path(project, record) for name, record in rows.items()}
    git(repository, "worktree", "lock", "--reason", "lane: keep", str(paths["b-foreign"]))
    for record in rows.values():
        make_validate_row_absent(project, repository, record, unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["a-plain"], rows["b-foreign"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    # Every retirement is planned before any is made: one row's refusal
    # leaves every registration in the batch as it was, so a row is never
    # reported both pruned and refused.
    assert payload["pruned_registrations"] == []
    assert all(row["outcome"] == "refused" for row in payload["rows"])
    assert payload["rows"][0]["detail"].startswith(wrkslots.REGISTRATION_FOREIGN_LOCK + ":")
    assert admin_snapshot(repository) == before
    assert {"a-plain", "b-foreign"} <= active_slot_names(project)

    plain_admin = admin_for(repository, paths["a-plain"])
    assert recover(project, [rows["a-plain"]]) == 0, capsys.readouterr().err
    payload = json.loads(capsys.readouterr().out)
    assert [item["admin"] for item in payload["pruned_registrations"]] == [plain_admin]
    assert [row["outcome"] for row in payload["rows"]] == ["recovered"]
    assert "a-plain" not in active_slot_names(project)

    # Idempotent: nothing is left to retire for an archived row.
    assert recover(project, [rows["a-plain"]]) == 0, capsys.readouterr().err
    payload = json.loads(capsys.readouterr().out)
    assert payload["pruned_registrations"] == []
    assert [row["outcome"] for row in payload["rows"]] == ["already-recovered"]


@pytest.mark.parametrize("blocker", ("live-seal", "foreign-journal", "partial-update"))
def test_state_the_ordinary_path_refuses_on_blocks_the_retirement(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
    blocker: str,
) -> None:
    """A live remove-validate-batch may keep a registration on purpose: its seal wins."""

    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(path))
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    config = wrkslots._load_config(str(project), "testhost")
    if blocker == "live-seal":
        seal = config.control / f"VALIDATE-BATCH-SEAL.{config.machine}.journal"
        monkeypatch.setattr(wrkslots, "_validate_batch_seal_journals", lambda *_a, **_k: [seal])
        monkeypatch.setattr(
            wrkslots,
            "_validate_batch_seal_owner_liveness",
            lambda *_a, **_k: ("live", os.getpid(), "2026-12-01T12:00:00Z", "the batch runs"),
        )
        expected = "validation-batch seal in progress"
    elif blocker == "foreign-journal":
        (config.control / f"FINISH.{config.machine}.journal").write_text("{}\n", encoding="utf-8")
        expected = "another interrupted mutation"
    else:
        (config.control / f"ACTIVE.{config.machine}.json.tmp.12345").write_text("{}", encoding="utf-8")
        expected = "partial atomic update"
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    assert expected in payload["rows"][0]["detail"], payload["rows"][0]["detail"]
    assert payload["pruned_registrations"] == []
    assert admin_snapshot(repository) == before
    assert "gone" in active_slot_names(project)


def test_live_use_checks_run_before_the_retirement(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(path))
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    def live_handle(_bindings: object) -> None:
        raise wrkslots.Refusal("retained validation handle process 4242 is live", refusal_class="busy")

    monkeypatch.setattr(wrkslots, "_assert_retained_handle_processes_dead", live_handle)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    assert "retained validation handle process 4242 is live" in payload["rows"][0]["detail"]
    assert payload["pruned_registrations"] == []
    assert admin_snapshot(repository) == before


def test_two_admin_directories_for_one_path_refuse_as_ambiguous(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = repository / ".git" / "worktrees" / admin_for(repository, path)
    shutil.copytree(admin, admin.with_name(admin.name + "-copy"))
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    assert payload["rows"][0]["detail"].startswith(wrkslots.REGISTRATION_AMBIGUOUS + ":")
    assert admin_snapshot(repository) == before


def write_hold(config: wrkslots.Config, record: wrkslots.ActiveRecord) -> None:
    """The writes `wrkslots hold` makes under the registry locks.

    Its CLI first judges the slot's storage, which an absent row no longer has.
    """

    with wrkslots._mutation_locks(config, 5.0):
        wrkslots._ensure_event_log(config, record.machine)
        wrkslots._write_event_file(
            config,
            record.machine,
            "slot-held",
            {"slot": record.slot, "generation": record.generation, "reason": "operator hold"},
        )
        wrkslots._atomic_write_json(
            wrkslots._hold_path(config, record.slot, record.machine),
            {
                "schema": wrkslots.HOLD_SCHEMA,
                "machine": record.machine,
                "slot": record.slot,
                "held_at": wrkslots._utc_now(),
                "reason": "operator hold",
            },
        )


def identity(record: wrkslots.ActiveRecord) -> wrkslots.AbsentValidateRow:
    return wrkslots.AbsentValidateRow(
        machine=record.machine,
        slot=record.slot,
        generation=record.generation,
        record_sha256=wrkslots._record_sha256(record),
    )


def _stale(project: Path, repository: Path, name: str) -> tuple[wrkslots.Config, wrkslots._StaleRegistration]:
    record = validate_rows(project, [name])[name]
    path = checkout_path(project, record)
    make_validate_row_absent(project, repository, record, unregister=False)
    config = wrkslots._load_config(str(project), "testhost")
    stale = wrkslots._StaleRegistration(record, record.checkouts[0], repository.absolute(), path)
    return config, stale


def test_an_unproven_deletion_refuses_by_name_and_keeps_the_own_lock(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, no_global_prune: list[list[str]]
) -> None:
    """The removal routes' proof decides; a missing path alone proves nothing."""

    project, repository, _remote = make_project(tmp_path)
    config, stale = _stale(project, repository, "gone")
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(stale.path))
    before = admin_snapshot(repository)
    vcs = wrkslots._GitVcs()

    # A configured worktrees image that is not mounted here hides the slot's subvolume.
    settings = worktreesimage.WorktreesImageSettings(relative_path="store.img", size_bytes=1 << 30)
    with_store = dataclasses.replace(config, worktrees_image=settings)
    with pytest.raises(wrkslots.Refusal, match=f"^{wrkslots.REGISTRATION_PATH_UNPROVEN}: ") as refused:
        wrkslots._plan_registration_retirement(with_store, stale, vcs)
    assert refused.value.refusal_class == "moment"
    assert admin_snapshot(repository) == before

    # A mount listed at the slot directory that is not provably the slot's own storage.
    slot_directory = wrkslots._slot_directory(config, stale.record.slot, "validate").absolute()
    entry = slotimage.MountEntry(mount_point=slot_directory, fstype="btrfs", source="/dev/loop9")
    real_table = slotimage.mount_table
    monkeypatch.setattr(slotimage, "mount_table", lambda *_a: [*real_table(), entry])
    with pytest.raises(wrkslots.Refusal, match=f"^{wrkslots.REGISTRATION_PATH_UNPROVEN}: "):
        wrkslots._plan_registration_retirement(config, stale, vcs)
    assert admin_snapshot(repository) == before

    # The checkout directory itself is back.
    monkeypatch.setattr(slotimage, "mount_table", real_table)
    stale.path.mkdir(parents=True)
    with pytest.raises(wrkslots.Refusal, match=f"^{wrkslots.REGISTRATION_PATH_UNPROVEN}: "):
        wrkslots._plan_registration_retirement(config, stale, vcs)
    assert admin_snapshot(repository) == before
    assert not any(call[:2] == ["worktree", "unlock"] for call in no_global_prune)


def test_an_entry_the_retirement_keeps_refuses_by_name_and_stays_registered(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(path))
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = admin_for(repository, path)
    before = admin_snapshot(repository)
    monkeypatch.setattr(
        wrkslots,
        "_retire_exact_registrations",
        lambda _vcs, repositories, checkouts: [(repositories[0], checkouts[0], "kept: simulated")],
    )
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    detail = payload["rows"][0]["detail"]
    assert detail.startswith(wrkslots.REGISTRATION_PRUNE_FAILED + ":"), detail
    assert "kept: simulated" in detail
    assert payload["rows"][0]["refusal_class"] == "moment"
    assert payload["pruned_registrations"] == []
    # Kept and still registered, as after a proven removal: only the own lock is gone.
    assert admin_snapshot(repository) == {admin: {**before[admin], "locked": None}}
    assert path in wrkslots._GitVcs().listed_worktrees(repository)
    assert "gone" in active_slot_names(project)


def test_the_proof_is_read_again_just_before_the_retirement(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(path))
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = admin_for(repository, path)
    before = admin_snapshot(repository)
    real_proof = wrkslots._checkout_deletion_unproven
    calls: list[int] = []

    def proof(*args: object) -> str | None:
        calls.append(1)
        # The first read (the plan) proves the deletion; the storage
        # reappears before the second read (just before the retirement).
        return None if len(calls) == 1 else "a mount appeared at the slot path"

    monkeypatch.setattr(wrkslots, "_checkout_deletion_unproven", proof)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    detail = payload["rows"][0]["detail"]
    assert detail.startswith(wrkslots.REGISTRATION_PATH_UNPROVEN + ": just before its retirement"), detail
    assert "registration and lock are kept" in detail
    assert payload["pruned_registrations"] == []
    # Read again before the own lock is dropped: a failed proof changes nothing.
    assert admin_snapshot(repository) == before
    assert (before[admin]["locked"] or "").strip() == OWN_LOCK
    assert len(calls) == 2
    assert real_proof is not proof


def test_a_lock_that_appears_after_the_plan_refuses_by_name(
    tmp_path: Path, no_global_prune: list[list[str]]
) -> None:
    project, repository, _remote = make_project(tmp_path)
    config, stale = _stale(project, repository, "gone")
    vcs = wrkslots._GitVcs()
    plan = wrkslots._plan_registration_retirement(config, stale, vcs)
    assert plan is not None and plan.lock is None
    git(repository, "worktree", "lock", "--reason", "lane: arrived late", str(stale.path))
    before = admin_snapshot(repository)

    pruned: list[wrkslots._PrunedRegistration] = []
    with pytest.raises(wrkslots.Refusal, match=f"^{wrkslots.REGISTRATION_FOREIGN_LOCK}: .*arrived late") as refused:
        wrkslots._retire_planned_registrations(
            config, [plan], {stale.record.slot: identity(stale.record)}, vcs, 5.0, pruned
        )

    assert refused.value.refusal_class == "operator"
    assert admin_snapshot(repository) == before


@pytest.mark.parametrize(
    "change",
    (
        "hold",
        "hold-after-recheck",
        "unindexed-hold-after-recheck",
        "new-owner",
        "new-generation",
        "seal",
        "journal",
        "fenced-path",
    ),
)
def test_a_change_between_the_plan_and_the_retirement_is_caught_under_the_locks(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
    change: str,
) -> None:
    """What the plan proved outside the locks is proven again before the retirement."""

    project, repository, _remote = make_project(tmp_path)
    config, stale = _stale(project, repository, "gone")
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(stale.path))
    vcs = wrkslots._GitVcs()
    plan = wrkslots._plan_registration_retirement(config, stale, vcs)
    assert plan is not None
    items = {"gone": identity(stale.record)}
    capsys.readouterr()

    # The change lands in the gap (during the census, the inventory, or an
    # earlier row's retirement), each the way its own command writes it.
    expected: str | None
    rechecks: list[int] = []
    if change == "hold":
        write_hold(config, stale.record)
        expected = "is held"
    elif change in ("hold-after-recheck", "unindexed-hold-after-recheck"):
        # The hold lands after the re-check outside the locks and before
        # they are taken: the history tip moved, so the re-check is redone.
        # Unindexed: the hold's index write failed (it is advisory), or an
        # older build that keeps no index wrote it; the proof must still
        # see the later event and fall back to the locked re-check.
        assert wrkslots._history_tip_proof(config) is not None  # the proven path, not the fallback
        real_recheck = wrkslots._recheck_planned_rows

        def recheck_then_hold(*args: object) -> dict[str, str | None]:
            result = real_recheck(*args)  # type: ignore[arg-type]
            rechecks.append(1)
            if len(rechecks) == 1:
                if change == "unindexed-hold-after-recheck":
                    with monkeypatch.context() as patch:
                        patch.setattr(wrkslots, "_note_event_in_index", lambda *_a, **_k: None)
                        before_proof = wrkslots._history_tip_proof(config)
                        write_hold(config, stale.record)
                    index_tip = wrkslots._load_event_index(
                        wrkslots._event_directory(config, stale.record.machine), stale.record.machine
                    )
                    assert before_proof is not None and index_tip is not None
                    tip = index_tip["tip"]
                    assert isinstance(tip, dict)
                    assert tip["sequence"] == before_proof[0][0][1]  # the index missed the hold
                    assert wrkslots._history_tip_proof(config) is None
                else:
                    write_hold(config, stale.record)
            return result

        monkeypatch.setattr(wrkslots, "_recheck_planned_rows", recheck_then_hold)
        expected = "is held"
    elif change in ("new-owner", "new-generation"):
        state = wrkslots._load_active(config)
        record = wrkslots._find_record(state, "gone")
        assert record.owner is not None
        updated = (
            dataclasses.replace(record, owner=dataclasses.replace(record.owner, pid=os.getpid()))
            if change == "new-owner"
            else dataclasses.replace(record, generation=record.generation + 1)
        )
        wrkslots._write_active_state(
            config, wrkslots._replace_record(state, updated), action="test-adopted", slot="gone"
        )
        expected = None  # skipped by name, not refused
    elif change == "seal":
        seal = config.control / f"VALIDATE-BATCH-SEAL.{config.machine}.journal"
        monkeypatch.setattr(wrkslots, "_validate_batch_seal_journals", lambda *_a, **_k: [seal])
        monkeypatch.setattr(
            wrkslots,
            "_validate_batch_seal_owner_liveness",
            lambda *_a, **_k: ("live", os.getpid(), "2026-12-01T12:00:00Z", "the batch runs"),
        )
        expected = "validation-batch seal in progress"
    elif change == "journal":
        (config.control / f"FINISH.{config.machine}.journal").write_text("{}\n", encoding="utf-8")
        expected = "interrupted mutation"
    else:
        validate_root = wrkslots._validate_slots_directory(config)
        (validate_root / f".gone.fenced.{stale.record.generation}.12345").mkdir(parents=True)
        expected = "possible fenced path"
    before = admin_snapshot(repository)
    pruned: list[wrkslots._PrunedRegistration] = []

    if expected is None:
        wrkslots._retire_planned_registrations(config, [plan], items, vcs, 5.0, pruned)
        err = capsys.readouterr().err
        assert "wrkslots: registration-kept:" in err, err
        assert ("changed since" in err) if change == "new-owner" else ("no longer in ACTIVE" in err), err
    else:
        with pytest.raises(wrkslots.Refusal, match=expected):
            wrkslots._retire_planned_registrations(config, [plan], items, vcs, 5.0, pruned)
    assert pruned == []
    assert admin_snapshot(repository) == before  # the own lock is still in place
    assert not any(call[:2] == ["worktree", "unlock"] for call in no_global_prune)
    if change in ("hold-after-recheck", "unindexed-hold-after-recheck"):
        assert len(rechecks) == 1  # the second, redone re-check refused


def test_a_registration_gone_since_the_listing_is_not_ambiguous(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, repository, _remote = make_project(tmp_path)
    config, stale = _stale(project, repository, "gone")
    vcs = wrkslots._GitVcs()
    listings = [[stale.path], []]
    monkeypatch.setattr(vcs, "listed_worktrees", lambda _repository: listings.pop(0))
    monkeypatch.setattr(wrkslots, "_registration_admin_entries", lambda _common: {})

    assert wrkslots._plan_registration_retirement(config, stale, vcs) is None
    assert listings == []


def test_an_unreadable_admin_entry_refuses_as_ambiguous(
    tmp_path: Path, no_global_prune: list[list[str]]
) -> None:
    project, repository, _remote = make_project(tmp_path)
    config, stale = _stale(project, repository, "gone")
    # Git itself skips this entry, but whether it names the path cannot be read.
    (repository / ".git" / "worktrees" / "unreadable" / "gitdir").mkdir(parents=True)
    before = admin_snapshot(repository)

    with pytest.raises(wrkslots.Refusal, match=f"^{wrkslots.REGISTRATION_AMBIGUOUS}: cannot read .*unreadable") as refused:
        wrkslots._plan_registration_retirement(config, stale, wrkslots._GitVcs())

    assert refused.value.refusal_class == "operator"
    assert admin_snapshot(repository) == before


def test_private_submodule_admin_is_counted_or_the_retirement_refuses(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = repository / ".git" / "worktrees" / admin_for(repository, path)
    module = admin / "modules" / "vendored"
    module.mkdir(parents=True)
    (module / "objects.pack").write_bytes(b"x" * 8192)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    inventory = wrkslots._AdminInventory(False, (), ("the walk reached its entry bound",))
    monkeypatch.setattr(wrkslots, "_retained_private_admin", lambda *_a: inventory)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    detail = payload["rows"][0]["detail"]
    assert detail.startswith(wrkslots.REGISTRATION_SUBMODULES_UNKNOWN + ":"), detail
    assert "entry bound" in detail
    assert payload["rows"][0]["refusal_class"] == "moment"
    assert admin_snapshot(repository) == before
    assert module.is_dir()

    inventory = wrkslots._AdminInventory(True, (("vendored", module),), ())
    assert recover(project, [rows["gone"]]) == 0, capsys.readouterr().err
    captured = capsys.readouterr()
    payload = json.loads(captured.out)

    retired = payload["pruned_registrations"][0]["submodule_admin"]
    assert [item["submodule"] for item in retired] == ["vendored"]
    assert retired[0]["git_dir"] == str(module)
    assert retired[0]["bytes"] != "unknown" and int(str(retired[0]["bytes"])) >= 8192
    assert f"wrkslots: submodule-admin-retired: {module} bytes=" in captured.err
    assert not admin.exists()
    assert "gone" not in active_slot_names(project)


def test_a_second_repository_registering_the_same_path_is_untouched(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    second = tmp_path / "second"
    subprocess.run(["git", "clone", "-q", str(remote), str(second)], check=True, capture_output=True, text=True)
    admin = repository / ".git" / "worktrees" / admin_for(repository, path)
    shutil.copytree(admin, second / ".git" / "worktrees" / admin.name)
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    assert path in wrkslots._GitVcs().listed_worktrees(second)
    second_before = admin_snapshot(second)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) == 0, capsys.readouterr().err
    payload = json.loads(capsys.readouterr().out)

    assert [item["repository"] for item in payload["pruned_registrations"]] == [str(repository.absolute())]
    assert not admin.exists()
    assert admin_snapshot(second) == second_before  # only the recorded repository is touched


def test_a_registration_spelled_through_a_symlink_is_retired_exactly(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone", "sibling"])
    path = checkout_path(project, rows["gone"])
    alias = tmp_path / "alias"
    alias.symlink_to(project, target_is_directory=True)
    spelled = alias / path.relative_to(project)
    admin = repository / ".git" / "worktrees" / admin_for(repository, path)
    (admin / "gitdir").write_text(f"{spelled / '.git'}\n", encoding="utf-8")
    git(repository, "worktree", "lock", "--reason", OWN_LOCK, str(spelled))
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    assert spelled in wrkslots._GitVcs().listed_worktrees(repository)
    before = admin_snapshot(repository)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]]) == 0, capsys.readouterr().err
    payload = json.loads(capsys.readouterr().out)

    [item] = payload["pruned_registrations"]
    assert item["path"] == str(path)
    assert item["registered_path"] == str(spelled)
    assert item["lock"] == OWN_LOCK
    assert admin_snapshot(repository) == {
        name: files for name, files in before.items() if name != admin.name
    }
    assert "gone" not in active_slot_names(project)


def test_a_failure_after_a_retirement_still_reports_it(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = admin_for(repository, path)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    def broken(*_a: object, **_k: object) -> object:
        raise OSError(errno.EIO, "simulated read error")

    monkeypatch.setattr(wrkslots, "_plan_absent_validate_rows", broken)

    assert recover(project, [rows["gone"]]) != 0
    payload = json.loads(capsys.readouterr().out)

    assert [item["admin"] for item in payload["pruned_registrations"]] == [admin]
    assert payload["rows"][0]["outcome"] == "refused"
    assert "OSError" in payload["rows"][0]["detail"] and "simulated read error" in payload["rows"][0]["detail"]
    assert "gone" in active_slot_names(project)


def test_human_output_names_each_retirement(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    project, repository, _remote = make_project(tmp_path)
    rows = validate_rows(project, ["gone"])
    path = checkout_path(project, rows["gone"])
    make_validate_row_absent(project, repository, rows["gone"], unregister=False)
    admin = admin_for(repository, path)
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)

    assert recover(project, [rows["gone"]], output_format="human") == 0, capsys.readouterr().err
    out = capsys.readouterr().out.splitlines()

    assert any(line.startswith("ROW ") and "outcome=recovered" in line for line in out), out
    [pruned] = [line for line in out if line.startswith("PRUNED ")]
    assert f"path={json.dumps(str(path))}" in pruned
    assert f"registered={json.dumps(str(path))}" in pruned
    assert f"admin={admin} lock=null" in pruned


def test_the_reported_shape_own_locked_registrations_in_source_repositories(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    no_global_prune: list[list[str]],
) -> None:
    """The consumer's 11-28 state, scaled down.

    Validation rows whose checkouts were made from two poll checkouts
    (source repositories other than the project's own); every registration
    carries wrkslots' own lock "in worktrees image" and no checkout path is
    present. On the reporting host that was 145 rows (68 + 51 in two poll
    checkouts, the rest in run clones), refused on every sweep. A repository-
    wide prune never drops a locked entry, which is why they stayed; one
    flagged recovery prunes each in its own repository and retires every row,
    while a momentarily absent sibling in the same repository is untouched.
    """

    project, _repository, remote = make_project(tmp_path)
    sources = {}
    for name in ("poll-a", "poll-b"):
        source = project / name / "checkout"
        subprocess.run(
            ["git", "clone", "-q", str(remote), str(source)],
            check=True, capture_output=True, text=True,
        )
        sources[name] = source.absolute()
    layout = {"poll-a": ["a1", "a2", "a3", "a-sibling"], "poll-b": ["b1", "b2"]}
    rows: dict[str, wrkslots.ActiveRecord] = {}
    for source_name, slots in layout.items():
        for slot in slots:
            made = create(
                project, slot=slot, agent=f"validate-{slot}", branch=None,
                slot_type="validate", repository_name=f"{source_name}/checkout",
            )
            assert made.returncode == 0, made.stderr
            rows[slot] = mark_recorded_owner_dead(project, slot)
    for source_name, slots in layout.items():
        for slot in slots:
            git(sources[source_name], "worktree", "lock", "--reason", OWN_LOCK,
                str(checkout_path(project, rows[slot])))
    targets = ["a1", "a2", "a3", "b1", "b2"]
    for slot in targets:
        repository = sources["poll-a" if slot.startswith("a") else "poll-b"]
        make_validate_row_absent(project, repository, rows[slot], unregister=False)
    sibling_slot = checkout_path(project, rows["a-sibling"]).parent
    aside = sibling_slot.with_name(sibling_slot.name + "-aside")
    sibling_slot.rename(aside)
    before = {name: admin_snapshot(source) for name, source in sources.items()}
    assert all(not checkout_path(project, rows[slot]).exists() for slot in targets)
    # Why they never cleared: a repository-wide prune keeps every locked
    # entry (and would detach any unlocked momentarily absent one).
    for source in sources.values():
        git(source, "worktree", "prune", "--expire", "now")
    assert {name: admin_snapshot(source) for name, source in sources.items()} == before
    allow_test_host_for_absent_validate_recovery(project, monkeypatch)
    target_records = [rows[slot] for slot in targets]

    assert recover(project, target_records, prune=False) != 0  # the sweep-after-sweep refusal
    capsys.readouterr()
    assert recover(project, target_records) == 0, capsys.readouterr().err
    payload = json.loads(capsys.readouterr().out)

    assert [row["outcome"] for row in payload["rows"]] == ["recovered"] * len(targets)
    pruned = {item["slot"]: item for item in payload["pruned_registrations"]}
    assert sorted(pruned) == sorted(targets)
    for slot, item in pruned.items():
        expected_source = sources["poll-a" if slot.startswith("a") else "poll-b"]
        assert item["repository"] == str(expected_source)
        assert item["lock"] == OWN_LOCK
        assert item["path"] == str(checkout_path(project, rows[slot]))
    after_a = admin_snapshot(sources["poll-a"])
    sibling_admin = admin_for(sources["poll-a"], checkout_path(project, rows["a-sibling"]))
    assert after_a == {sibling_admin: before["poll-a"][sibling_admin]}
    assert admin_snapshot(sources["poll-b"]) == {}
    assert retired_leftovers(sources["poll-a"]) == retired_leftovers(sources["poll-b"]) == []
    assert active_slot_names(project) == {"a-sibling"}
    aside.rename(sibling_slot)
