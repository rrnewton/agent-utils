"""Reap stray Git worktree registrations (#775).

The fixture registry owns one slot checkout; a second worktree of
the same source repository belongs to no slot. Plan mode reports
it, apply mode preserves a rescue ref and removes it, and a stray
with unpushed commits is retained. Temporary fixtures only.
"""

from __future__ import annotations

import argparse
import ast
import dataclasses
import contextlib
import io
import json
import os
import re
import shutil
import subprocess
import threading
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots_cli
from wrkslots import slotimage, worktreesimage

from wrkslots.tests.test_create_text_rust import _fixture, _git, _python_create, _repo


def _stray(base: Path) -> Path:
    upstream = base / "upstream-repo"
    stray = base / "stray"
    _git(upstream, "worktree", "add", "-q", "-b", "stray-work", str(stray), "HEAD")
    return stray


def _run(root: Path, *, apply: bool, fmt: str = "human") -> tuple[int, str]:
    args = argparse.Namespace(
        project_root=str(root), machine="node-a",
        repository=[str(root.parent / "upstream-repo")],
        apply=apply, format=fmt,
    )
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        rc = wrkslots_cli._cmd_reap_stray_worktrees(args)
    return rc, buffer.getvalue()


def test_reap_stray_plan_then_apply(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    rc, out = _run(root, apply=False)
    assert rc == 0
    assert f"STRAY: {stray}" in out
    assert stray.exists()
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    assert payload["applied"] is True
    assert payload["stray"][0]["outcome"] == "reaped"
    assert payload["stray"][0]["rescue_ref"].startswith("refs/rescue/wrkslots/stray-")
    assert not stray.exists()
    upstream = tmp_path / "case" / "upstream-repo"
    refs = _git(upstream, "for-each-ref", "--format=%(refname)", "refs/rescue/wrkslots/")
    assert "stray-" in refs


def _archived_record(slot: str, *, generation: int = 1) -> dict[str, object]:
    """One record in the archive schema `_archive_to_obj` writes (#877)."""

    finished = "2026-10-26T01:00:00Z"
    return {
        "archive_id": f"node-a:{slot}:{generation}:{finished}",
        "slot": slot,
        "agent": f"agent-{slot}",
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": generation,
        "created_at": "2026-10-26T00:00:00Z",
        "finished_at": finished,
        "mode": "remove",
        "actor": "coordinator",
        "physical_storage": "removed",
        "validation": ["clean"],
        "limitations": [],
        "continuation": "none",
        "checkouts": [
            {
                "name": "repo",
                "path": f"worktrees/{slot}/repo",
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": "a" * 40,
                "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main",
                "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }


def test_reap_stray_reports_past_archived_records(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    control = root / "worktrees"
    valid = _archived_record("slot-old")
    malformed = _archived_record("slot-bad")
    # Not the archive schema's "remove": the record is genuinely
    # malformed, as an interrupted or hand-edited archive can be.
    malformed["mode"] = "forget"
    (control / "ARCHIVED.node-a.json").write_text(
        json.dumps(
            {
                "schema": 2,
                "machine": "node-a",
                "revision": 4,
                "records": [valid, malformed],
            }
        )
    )
    (control / "EVENTS.node-a").mkdir(exist_ok=True)
    (control / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 1, "slots": []})
    )

    rc, out = _run(root, apply=False, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    # The malformed record is named, and the report still covers the
    # stray; the valid record's repository is among the sources.
    assert payload["malformed_archives"] == [
        {
            "machine": "node-a",
            "slot": "slot-bad",
            "reason": "archive state.records[1].mode is invalid: 'forget'",
        }
    ]
    assert [row["path"] for row in payload["stray"]] == [str(stray)]
    assert payload["stray"][0]["outcome"] == "would-reap"

    # A malformed record does not bear on this removal, so apply works.
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    assert payload["stray"][0]["outcome"] == "reaped"
    assert payload["malformed_archives"][0]["slot"] == "slot-bad"
    assert not stray.exists()


def _gone_archived_record(slot: str) -> dict[str, object]:
    record = _archived_record(slot)
    checkouts = record["checkouts"]
    assert isinstance(checkouts, list)
    checkout = checkouts[0]
    assert isinstance(checkout, dict)
    checkout["repository"] = "../gone-source"
    return record


def _active_record(slot: str, repository: str) -> dict[str, object]:
    identity: dict[str, object] = {
        "pid": 123,
        "start_ticks": 1123,
        "boot_id": "boot-1",
        "host_id": "host-1",
        "cgroup_path": "/user.slice/session.scope",
    }
    return {
        "slot": slot,
        "agent": f"agent-{slot}",
        "task": "do work",
        "purpose": "testing",
        "slot_type": "agent",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": identity,
        "coordinator_lease": dict(identity, pid=456, start_ticks=1456),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": f"worktrees/{slot}/repo",
                "repository": repository,
                "branch": "suite/work",
                "start_point": "a" * 40,
                "remote": "origin",
                "remote_url_sha256": "b" * 64,
                "landed_ref": "refs/remotes/origin/main",
                "head": "a" * 40,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }


def _write_registry(
    root: Path,
    *,
    active: list[dict[str, object]],
    archived: list[dict[str, object]],
) -> None:
    control = root / "worktrees"
    control.mkdir(parents=True, exist_ok=True)
    (control / "ARCHIVED.node-a.json").write_text(
        json.dumps(
            {"schema": 2, "machine": "node-a", "revision": 4, "records": archived}
        )
    )
    (control / "EVENTS.node-a").mkdir(exist_ok=True)
    (control / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 1, "slots": active})
    )


def test_reap_stray_report_skips_archived_record_with_deleted_repository(
    tmp_path: Path,
) -> None:
    # #1433 (1): the report census names and skips an archived row
    # whose source repository is gone, and still completes.
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    _write_registry(
        root,
        active=[],
        archived=[_archived_record("slot-old"), _gone_archived_record("slot-gone")],
    )

    rc, out = _run(root, apply=False, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    skipped = payload["unresolvable_archives"]
    assert len(skipped) == 1
    assert skipped[0]["machine"] == "node-a"
    assert skipped[0]["slot"] == "slot-gone"
    assert skipped[0]["repository"] == "../gone-source"
    assert "does not exist or cannot be resolved" in skipped[0]["reason"]
    assert [row["path"] for row in payload["stray"]] == [str(stray)]
    assert stray.exists()

    rc, out = _run(root, apply=False)
    assert rc == 0
    assert "UNRESOLVABLE-ARCHIVE: machine=node-a slot=slot-gone" in out
    assert "repository=../gone-source" in out


def test_reap_stray_report_still_refuses_active_record_with_deleted_repository(
    tmp_path: Path,
) -> None:
    # #1433 (3): an active row with a missing repository refuses in
    # both modes.
    root = _fixture(tmp_path / "case")
    _stray(tmp_path / "case")
    _write_registry(
        root,
        active=[_active_record("slot-live", "../gone-source")],
        archived=[_gone_archived_record("slot-gone")],
    )

    with pytest.raises(wrkslots_cli.Refusal, match="does not exist"):
        _run(root, apply=False)
    with pytest.raises(wrkslots_cli.Refusal, match="does not exist"):
        _run(root, apply=True)


def test_reap_stray_apply_skips_archived_record_with_deleted_repository(
    tmp_path: Path,
) -> None:
    # #1433 (2): with --apply the archived row is skipped and named,
    # and the real strays are still reaped: a gone source repository
    # cannot own any live registration, so refusing would block the
    # reap forever for no safety gain.
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    _write_registry(
        root,
        active=[],
        archived=[_archived_record("slot-old"), _gone_archived_record("slot-gone")],
    )

    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    assert [row["slot"] for row in payload["unresolvable_archives"]] == ["slot-gone"]
    assert payload["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()


def _admin_snapshot(upstream: Path) -> dict[str, tuple[bytes, bytes | None, bytes]]:
    """Admin directories keyed by the checkout path their gitdir names."""

    snapshot: dict[str, tuple[bytes, bytes | None, bytes]] = {}
    admin_root = upstream / ".git" / "worktrees"
    if not admin_root.is_dir():
        return snapshot
    for admin in sorted(admin_root.iterdir()):
        if not admin.is_dir():
            continue
        gitdir = (admin / "gitdir").read_bytes()
        locked_path = admin / "locked"
        locked = locked_path.read_bytes() if locked_path.exists() else None
        head = (admin / "HEAD").read_bytes()
        checkout = str(Path(gitdir.decode().strip()).parent.resolve())
        snapshot[checkout] = (gitdir, locked, head)
    return snapshot


def _absent_worktree(base: Path, name: str, *, lock_reason: str | None = None) -> Path:
    upstream = base / "upstream-repo"
    path = base / name
    _git(upstream, "worktree", "add", "-q", "-b", f"{name}-work", str(path), "HEAD")
    if lock_reason is not None:
        _git(upstream, "worktree", "lock", "--reason", lock_reason, str(path))
    shutil.rmtree(path)
    return path


def test_reap_absent_stray_is_reported_by_name_and_kept(tmp_path: Path) -> None:
    # #2641/#2497: an unowned invisible unlocked registration is
    # reported by name and never retired -- a deleted checkout
    # cannot be told from another project's hidden one. Also
    # surviving are registrations reap skips: an ACTIVE
    # row's checkout and a nested registration under it, both
    # momentarily absent, plus an absent registration in a second
    # repository reap was not asked about. Locked absent strays
    # (foreign or wrkslots' own lock) are retained by name with
    # their admin directories byte-identical: a stray has no slot
    # record, so no lock is ever dropped for it.
    root = _fixture(tmp_path / "case")
    rc, _out, err = _python_create(root, fmt="json")
    assert rc == 0, err
    upstream = tmp_path / "case" / "upstream-repo"
    slot_checkout = root / "worktrees" / "slot-b" / "repo"
    assert slot_checkout.is_dir()
    nested = slot_checkout / ".muse" / "worktrees" / "nested-wt"
    nested.parent.mkdir(parents=True)
    _git(upstream, "worktree", "add", "-q", "-b", "nested-work", str(nested), "HEAD")
    gone = _absent_worktree(tmp_path / "case", "gone-stray")
    gone_two = _absent_worktree(tmp_path / "case", "gone-stray-two")
    foreign = _absent_worktree(tmp_path / "case", "gone-foreign", lock_reason="keep me")
    own_locked = _absent_worktree(
        tmp_path / "case", "gone-own", lock_reason="in worktrees image"
    )
    second = tmp_path / "case" / "second-repo"
    _repo(second)
    second_gone = second.parent / "second-gone"
    _git(second, "worktree", "add", "-q", "-b", "second-work", str(second_gone), "HEAD")
    shutil.rmtree(second_gone)
    before = _admin_snapshot(upstream)
    second_before = _admin_snapshot(second)
    for path in (slot_checkout, nested, gone, gone_two, foreign, own_locked):
        assert str(path.resolve()) in before
    # The owned slot (and its nested registration) is momentarily
    # absent while the reap runs.
    slot_checkout.rename(slot_checkout.with_name("repo-aside"))
    try:
        dry_rc, dry_out = _run(root, apply=False, fmt="json")
        rc, out = _run(root, apply=True, fmt="json")
    finally:
        slot_checkout.with_name("repo-aside").rename(slot_checkout)
    assert rc == 1  # every absent entry is retained
    # The dry run plans nothing it would refuse to retire.
    dry = json.loads(dry_out)
    assert dry_rc == 0 and dry["stray"] == []
    assert {row["path"]: row["outcome"] for row in dry["retained"]} == {
        str(gone): "retained-absent-unowned",
        str(gone_two): "retained-absent-unowned",
        str(foreign): "retained-locked",
        str(own_locked): "retained-locked",
    }
    payload = json.loads(out)
    reaped = {row["path"]: row["outcome"] for row in payload["stray"]}
    retained = {row["path"]: row for row in payload["retained"]}
    assert reaped == {}
    for absent in (gone, gone_two):
        assert retained[str(absent)]["outcome"] == "retained-absent-unowned"
        assert str(absent) in retained[str(absent)]["reason"]
        assert "Remedy:" in retained[str(absent)]["reason"]
    assert retained[str(foreign)]["outcome"] == "retained-locked"
    assert "keep me" in retained[str(foreign)]["reason"]
    assert retained[str(own_locked)]["outcome"] == "retained-locked"
    assert "in worktrees image" in retained[str(own_locked)]["reason"]
    assert str(slot_checkout) not in reaped and str(slot_checkout) not in retained
    assert str(nested) not in reaped and str(nested) not in retained
    after = _admin_snapshot(upstream)
    for survivor in (slot_checkout, nested, gone, gone_two, foreign, own_locked):
        assert after[str(survivor.resolve())] == before[str(survivor.resolve())]
    assert _admin_snapshot(second) == second_before
    listed = _git(upstream, "worktree", "list", "--porcelain")
    for survivor in (slot_checkout, nested, gone, gone_two, foreign, own_locked):
        assert str(survivor) in listed


def test_reap_apply_refuses_while_a_journal_is_outstanding(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    journal = root / "worktrees" / "FINISH.node-a.journal"
    journal.write_text("{}\n")
    with pytest.raises(wrkslots_cli.Refusal, match="interrupted mutation"):
        _run(root, apply=True)
    assert stray.exists()
    rc, out = _run(root, apply=False)
    assert rc == 0 and f"STRAY: {stray}" in out


def test_reap_skips_a_checkout_under_a_fenced_sibling(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    rc, _out, err = _python_create(root, fmt="json")
    assert rc == 0, err
    upstream = tmp_path / "case" / "upstream-repo"
    fenced_checkout = (
        root / "worktrees" / ".slot-b.fenced.1.deadbeef" / "repo"
    )
    fenced_checkout.parent.mkdir(parents=True)
    _git(
        upstream,
        "worktree",
        "add",
        "-q",
        "-b",
        "fenced-work",
        str(fenced_checkout),
        "HEAD",
    )
    before = _admin_snapshot(upstream)
    shutil.rmtree(fenced_checkout)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    payload = json.loads(out)
    assert payload["stray"] == [] and payload["retained"] == []
    assert _admin_snapshot(upstream) == before


def test_stray_absence_proof_is_errno_exact(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    config = wrkslots_cli._load_config(str(root), "node-a")
    target = tmp_path / "case" / "gone-checkout"
    real_lstat = os.lstat

    def denied(
        path: str | bytes | os.PathLike[str] | os.PathLike[bytes],
        *,
        dir_fd: int | None = None,
    ) -> os.stat_result:
        if str(path) == str(target):
            raise PermissionError(13, "Permission denied", str(path))
        return real_lstat(path, dir_fd=dir_fd)

    monkeypatch.setattr(os, "lstat", denied)
    unproven = wrkslots_cli._stray_absence_unproven(config, target)
    assert unproven is not None and "cannot be inspected" in unproven


def test_stray_absence_proof_refuses_an_unreadable_mount_table(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    config = wrkslots_cli._load_config(str(root), "node-a")

    def unreadable() -> object:
        raise slotimage.ImageError("no mount table")

    monkeypatch.setattr(slotimage, "mount_table", unreadable)
    unproven = wrkslots_cli._stray_absence_unproven(
        config, tmp_path / "case" / "gone-checkout"
    )
    assert unproven is not None and "mount table cannot be read" in unproven


def _slots_config(root: Path) -> wrkslots_cli.Config:
    """The devbig014 layout: slots under worktrees/slots, validate beside it."""

    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees/slots\n"
        "layout: flat\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    (root / "worktrees" / "slots").mkdir(parents=True, exist_ok=True)
    (root / "worktrees" / "validate").mkdir(parents=True, exist_ok=True)
    config = wrkslots_cli._load_config(str(root), "node-a")
    return dataclasses.replace(
        config,
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="worktrees.img", size_bytes=1 << 30
        ),
    )


def test_stray_absence_proof_refuses_image_not_mounted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # M2/M4: a validate stray with the image configured and not
    # mounted refuses. Red on ef9e27cb4, whose gate only covered
    # paths inside config.worktrees (the slots directory).
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    assert config.worktrees == root / "worktrees" / "slots"
    monkeypatch.setattr(
        wrkslots_cli,
        "_configured_image_mount",
        lambda _config, _settings: (None, "the worktrees image is not mounted at X"),
    )
    unproven = wrkslots_cli._stray_absence_unproven(
        config, root / "worktrees" / "validate" / "gone-slot" / "repo"
    )
    assert unproven is not None and "cannot be seen" in unproven


def test_stray_absence_proof_refuses_unmounted_validate_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # M2/M4: a bind record targeting a validate slot without a
    # mount refuses. Red on ef9e27cb4 for the same gate reason.
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    target = root / "worktrees" / "validate" / "gone-slot"
    record = worktreesimage.BindRecord(
        subvolume="gone-slot", mount_id=None, target=str(target)
    )
    entry = slotimage.MountEntry(
        mount_point=root / "worktrees" / ".slots-image",
        fstype="btrfs",
        source="/dev/loop0",
        device="7:0",
        root="/",
        mount_id=42,
    )
    monkeypatch.setattr(
        worktreesimage,
        "load_bind_records",
        lambda _control: {"gone-slot": record},
    )
    monkeypatch.setattr(
        wrkslots_cli,
        "_configured_image_mount",
        lambda _config, _settings: (entry, ""),
    )
    monkeypatch.setattr(slotimage, "mount_table", lambda: [entry])
    unproven = wrkslots_cli._stray_absence_unproven(config, target / "repo")
    assert unproven is not None and "bind record" in unproven


@pytest.mark.parametrize("image_present", [True, False])
def test_stray_absence_proof_refuses_per_slot_image_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, image_present: bool
) -> None:
    # M2: a per-slot image record on the ancestor slot directory
    # refuses whether its image file is present or gone.
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    slot_dir = root / "worktrees" / "slots" / "gone-slot"
    image_file = root / "worktrees" / "slot-images" / "gone-slot.img"
    if image_present:
        image_file.parent.mkdir(parents=True, exist_ok=True)
        image_file.write_bytes(b"image")
    stub = type("Stub", (), {"slot_image": image_file})()
    monkeypatch.setattr(
        wrkslots_cli,
        "_slot_image_at",
        lambda _config, path: stub if path == slot_dir else None,
    )
    unproven = wrkslots_cli._stray_absence_unproven(config, slot_dir / "repo")
    assert unproven is not None and "per-slot image" in unproven


@pytest.mark.parametrize("image_present", [True, False])
def test_stray_absence_proof_refuses_per_slot_image_record_flat(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, image_present: bool
) -> None:
    # MUST-1: on the flat layout the checkout path IS the slot
    # directory holding the per-slot image record, so the check
    # must look at the path itself. Red on 77e3111f1, whose loop
    # over path.parents never saw it.
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    assert config.layout == "flat"
    slot_dir = root / "worktrees" / "slots" / "gone-slot"
    image_file = root / "worktrees" / "slot-images" / "gone-slot.img"
    if image_present:
        image_file.parent.mkdir(parents=True, exist_ok=True)
        image_file.write_bytes(b"image")
    stub = type("Stub", (), {"slot_image": image_file})()
    monkeypatch.setattr(
        wrkslots_cli,
        "_slot_image_at",
        lambda _config, path: stub if path == slot_dir else None,
    )
    unproven = wrkslots_cli._stray_absence_unproven(config, slot_dir)
    assert unproven is not None and "per-slot image" in unproven


def test_stray_absence_proof_refuses_direct_validate_bind(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # S5: the direct-layout validate bind must be the image's
    # validate directory; no bind, or a mismatched one, refuses.
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    assert config.worktrees_image is not None
    config = dataclasses.replace(
        config,
        worktrees_image=dataclasses.replace(
            config.worktrees_image,
            mount_at=worktreesimage.MOUNT_AT_WORKTREES_DIR,
        ),
    )
    entry = slotimage.MountEntry(
        mount_point=root / "worktrees" / "slots",
        fstype="btrfs",
        source="/dev/loop0",
        device="7:0",
        root="/",
        mount_id=42,
    )
    monkeypatch.setattr(
        wrkslots_cli, "_configured_image_mount", lambda _config, _settings: (entry, "")
    )
    monkeypatch.setattr(slotimage, "mount_table", lambda: [entry])
    target = root / "worktrees" / "validate" / "gone-slot" / "repo"
    monkeypatch.setattr(
        wrkslots_cli,
        "_topmost_mount_at",
        lambda _table, _path: (None, "nothing is mounted at the validate directory"),
    )
    unproven = wrkslots_cli._stray_absence_unproven(config, target)
    assert unproven is not None and "validate directory is not bound" in unproven
    wrong = dataclasses.replace(entry, device="8:0", root="/elsewhere")
    monkeypatch.setattr(
        wrkslots_cli, "_topmost_mount_at", lambda _table, _path: (wrong, "")
    )
    unproven = wrkslots_cli._stray_absence_unproven(config, target)
    assert unproven is not None and "not a bind of the image's validate directory" in unproven


def test_stray_absence_proof_ancestor_unreadable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The ancestor walk refuses on a non-ENOENT error instead of
    # climbing past the unreadable directory.
    root = _fixture(tmp_path / "case")
    config = wrkslots_cli._load_config(str(root), "node-a")
    target = tmp_path / "case" / "locked-parent" / "gone-checkout"
    real_lstat = os.lstat

    def denied(
        path: str | bytes | os.PathLike[str] | os.PathLike[bytes],
        *,
        dir_fd: int | None = None,
    ) -> os.stat_result:
        if str(path) == str(target.parent):
            raise PermissionError(13, "Permission denied", str(path))
        return real_lstat(path, dir_fd=dir_fd)

    monkeypatch.setattr(os, "lstat", denied)
    unproven = wrkslots_cli._stray_absence_unproven(config, target)
    assert unproven is not None and "cannot be inspected" in unproven


def test_reap_absent_stray_inside_project_root(tmp_path: Path) -> None:
    # The plain-layout proof through the parent descriptor on the
    # control mount (_plain_absence_unproven) for a stray inside
    # the project root.
    root = _fixture(tmp_path / "case")
    upstream = tmp_path / "case" / "upstream-repo"
    inside = root / "worktrees" / "gone-stray"
    _git(upstream, "worktree", "add", "-q", "-b", "inside-work", str(inside), "HEAD")
    shutil.rmtree(inside)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    assert {row["path"]: row["outcome"] for row in payload["retained"]} == {
        str(inside): "retained-absent-unowned"
    }


def test_absent_stray_reproof_keeps_registration(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The full absence proof re-runs before an absent stray is
    # named proven absent; storage that unmounts in the window
    # keeps it as unproven instead. Nothing is moved either way.
    root = _fixture(tmp_path / "case")
    gone = _absent_worktree(tmp_path / "case", "gone-stray")
    upstream = tmp_path / "case" / "upstream-repo"
    before = _admin_snapshot(upstream)
    real_proof = wrkslots_cli._stray_absence_unproven
    calls = {"count": 0}

    def flaky(
        config: wrkslots_cli.Config, path: Path
    ) -> str | None:
        calls["count"] += 1
        if calls["count"] >= 2:
            return "its absence cannot be seen here (test: storage unmounted)"
        return real_proof(config, path)

    monkeypatch.setattr(wrkslots_cli, "_stray_absence_unproven", flaky)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    assert payload["retained"][0]["outcome"] == "retained-registration-kept"
    assert "storage unmounted" in payload["retained"][0]["reason"]
    assert calls["count"] == 2
    assert _admin_snapshot(upstream) == before
    assert str(gone) in _git(upstream, "worktree", "list", "--porcelain")

def test_absent_stray_with_submodule_history_is_retained(tmp_path: Path) -> None:
    # Real inventory: a submodule whose module repository lives in
    # the stray's admin modules/ retains the stray by name.
    root = _fixture(tmp_path / "case")
    upstream = tmp_path / "case" / "upstream-repo"
    _repo(tmp_path / "case" / "sub-src")
    stray = tmp_path / "case" / "gone-stray"
    _git(upstream, "worktree", "add", "-q", "-b", "stray-work", str(stray), "HEAD")
    _git(
        stray,
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        "../sub-src",
        "sub",
    )
    _git(stray, "commit", "-q", "-m", "add submodule")
    _git(stray, "push", "-q", "origin", "HEAD:refs/heads/stray-work")
    _git(upstream, "fetch", "-q", "origin", "+refs/heads/*:refs/remotes/origin/*")
    shutil.rmtree(stray)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    assert payload["retained"][0]["outcome"] == "retained-registration-kept"
    assert "submodule" in payload["retained"][0]["reason"]
    assert str(stray.resolve()) in _admin_snapshot(upstream)


def test_absent_stray_with_unknown_submodule_inventory_is_retained(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    gone = _absent_worktree(tmp_path / "case", "gone-stray")
    inventory = wrkslots_cli._AdminInventory(False, (), ("walk failed",))
    monkeypatch.setattr(
        wrkslots_cli, "_stray_submodule_inventory", lambda _admin: inventory
    )
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    assert payload["retained"][0]["outcome"] == "retained-registration-kept"
    assert "cannot be counted" in payload["retained"][0]["reason"]
    assert str(gone.resolve()) in _admin_snapshot(tmp_path / "case" / "upstream-repo")


def test_absent_stray_with_symlinked_modules_root_is_retained(
    tmp_path: Path,
) -> None:
    # The modules root is judged errno-exact: a symlink there is
    # not a plain directory, so the inventory is incomplete.
    root = _fixture(tmp_path / "case")
    gone = _absent_worktree(tmp_path / "case", "gone-stray")
    upstream = tmp_path / "case" / "upstream-repo"
    admin = upstream / ".git" / "worktrees" / "gone-stray"
    empty = tmp_path / "case" / "empty-modules"
    empty.mkdir()
    (admin / "modules").symlink_to(empty, target_is_directory=True)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    assert payload["retained"][0]["outcome"] == "retained-registration-kept"
    assert "cannot be counted" in payload["retained"][0]["reason"]
    assert str(gone.resolve()) in _admin_snapshot(upstream)


@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
def test_reap_absent_stray_under_unreadable_parent_is_kept(tmp_path: Path) -> None:
    # M1: an unreadable path counts as absent no longer. The row is
    # kept unproven, the other stray is named absent, and the
    # report prints.
    root = _fixture(tmp_path / "case")
    gone = _absent_worktree(tmp_path / "case", "gone-stray")
    locked_parent = tmp_path / "case" / "locked-parent"
    hidden = _absent_worktree(tmp_path / "case", "locked-parent/hidden-stray")
    locked_parent.chmod(0o000)
    try:
        rc, out = _run(root, apply=True, fmt="json")
    finally:
        locked_parent.chmod(0o755)
    assert rc == 1
    payload = json.loads(out)
    assert payload["stray"] == []
    retained = {row["path"]: row for row in payload["retained"]}
    assert retained[str(gone)]["outcome"] == "retained-absent-unowned"
    assert retained[str(hidden)]["outcome"] == "retained-registration-kept"
    assert "cannot be inspected" in retained[str(hidden)]["reason"]
    assert str(hidden.resolve()) in _admin_snapshot(tmp_path / "case" / "upstream-repo")


def test_reap_report_prints_when_a_later_repository_cannot_list(
    tmp_path: Path,
) -> None:
    # M1/S4: a mid-command failure after rows were reaped still
    # prints the report naming them, then refuses.
    root = _fixture(tmp_path / "case")
    gone = _stray(tmp_path / "case")
    args = argparse.Namespace(
        project_root=str(root),
        machine="node-a",
        repository=[
            str(tmp_path / "case" / "upstream-repo"),
            str(tmp_path / "case" / "zzz-not-a-repo"),
        ],
        apply=True,
        format="json",
    )
    (tmp_path / "case" / "zzz-not-a-repo").mkdir()
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer), pytest.raises(
        wrkslots_cli.Refusal, match="cannot list worktrees"
    ):
        wrkslots_cli._cmd_reap_stray_worktrees(args)
    payload = json.loads(buffer.getvalue())
    assert {row["path"]: row["outcome"] for row in payload["stray"]} == {
        str(gone): "reaped"
    }


def test_stray_absence_proof_image_branch_proves_under_root_paths(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # S1: with an image configured, an under-root path outside the
    # managed tree still gets the parent-descriptor mount proof.
    root = _fixture(tmp_path / "case")
    config = _slots_config(root)
    monkeypatch.setattr(
        wrkslots_cli,
        "_plain_absence_unproven",
        lambda *_args: "parent reaches mount 9, not the control mount (test)",
    )
    unproven = wrkslots_cli._stray_absence_unproven(
        config, root / "agent-utils" / "gone-checkout"
    )
    assert unproven is not None and "control mount" in unproven


def test_reap_apply_refuses_when_fenced_listing_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # S3: a fenced-sibling listing error other than ENOENT refuses
    # the reap before anything acts.
    root = _fixture(tmp_path / "case")
    rc, _out, err = _python_create(root, fmt="json")
    assert rc == 0, err
    stray = _stray(tmp_path / "case")
    real_iterdir = Path.iterdir

    def denied(self: Path) -> object:
        if self == root / "worktrees":
            raise PermissionError(13, "Permission denied", str(self))
        return real_iterdir(self)

    monkeypatch.setattr(Path, "iterdir", denied)
    with pytest.raises(wrkslots_cli.Refusal, match="fenced siblings"):
        _run(root, apply=True)
    assert stray.exists()


def test_no_repository_wide_worktree_prune_in_product_code() -> None:
    # #2497/S3 pin: no repository-wide `git worktree prune` call site
    # in either edition's wrkslots product code. Scope is wrkslots
    # only (other tools' own clones are out of scope).
    root = Path(__file__).resolve().parents[3]
    offenders: list[str] = []
    for source in sorted((root / "py" / "wrkslots").glob("*.py")):
        tree = ast.parse(source.read_text(encoding="utf-8"), filename=str(source))
        for node in ast.walk(tree):
            if not isinstance(node, (ast.List, ast.Tuple)):
                continue
            values = [
                elt.value
                for elt in node.elts
                if isinstance(elt, ast.Constant) and isinstance(elt.value, str)
            ]
            if any(
                pair == ("worktree", "prune")
                for pair in zip(values, values[1:], strict=False)
            ):
                offenders.append(f"{source.name}:{node.lineno}")
    # The Rust scan is whitespace-normalized so a rustfmt-split
    # array cannot hide the call; the shell scope covers the
    # wrkslots launchers in common/bin.
    rust_pattern = '"worktree","prune"'
    for source in sorted((root / "rs" / "wrkslotsd" / "src").glob("*.rs")):
        text = source.read_text(encoding="utf-8")
        normalized = "".join(text.split())
        if rust_pattern in normalized or '.arg("prune")' in normalized:
            offenders.append(source.name)
    # A shell-string call (`"git worktree prune"` as one argument)
    # evades the adjacency pin; flag it in run-like calls only, so
    # message text and docstrings stay legal.
    run_like = {"run", "Popen", "call", "check_call", "check_output", "system", "_run"}
    shell_pattern = re.compile(r"\bworktree\s+prune\b")
    for source in sorted((root / "py" / "wrkslots").glob("*.py")):
        tree = ast.parse(source.read_text(encoding="utf-8"), filename=str(source))
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            func = node.func
            name = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", "")
            if name not in run_like:
                continue
            for arg in [*node.args, *(kw.value for kw in node.keywords)]:
                for sub in ast.walk(arg):
                    if (
                        isinstance(sub, ast.Constant)
                        and isinstance(sub.value, str)
                        and shell_pattern.search(sub.value)
                    ):
                        offenders.append(f"{source.name}:{node.lineno}")
    for source in sorted((root / "common" / "bin").glob("wrkslots*")):
        if not source.is_file():
            continue
        for line in source.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.lstrip().startswith("#"):
                continue
            normalized = "".join(
                char for char in line if char not in " \t\"',"
            )
            if "worktreeprune" in normalized:
                offenders.append(source.name)
                break
    assert offenders == []


def test_reap_stray_unpushed_is_retained(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    (stray / "new.txt").write_text("unpushed\n")
    _git(stray, "add", "new.txt")
    _git(stray, "commit", "-q", "-m", "unpushed work")
    rc, out = _run(root, apply=True)
    assert rc == 1
    assert "retained-unpushed" in out
    assert stray.exists()


def test_reap_dirty_and_untracked_stray_is_refused_with_remedy(
    tmp_path: Path,
) -> None:
    # #2641/#2497: the HEAD rescue ref covers no uncommitted work,
    # so a dirty/untracked stray is refused by name in both modes,
    # never force-removed; the named remedy (clean it) then reaps.
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    (stray / "file.txt").write_text("edited\n")
    (stray / "staged.txt").write_text("staged\n")
    _git(stray, "add", "staged.txt")
    (stray / "untracked.txt").write_text("untracked\n")
    for apply, wanted_rc in ((False, 0), (True, 1)):
        rc, out = _run(root, apply=apply, fmt="json")
        assert rc == wanted_rc
        payload = json.loads(out)
        assert payload["stray"] == []
        assert len(payload["retained"]) == 1
        row = payload["retained"][0]
        assert row["path"] == str(stray)
        assert row["outcome"] == "retained-dirty"
        for name in ("file.txt", "staged.txt", "untracked.txt", "Remedy:"):
            assert name in row["reason"]
        assert (stray / "untracked.txt").read_text() == "untracked\n"
        assert (stray / "file.txt").read_text() == "edited\n"
    upstream = tmp_path / "case" / "upstream-repo"
    assert _git(upstream, "for-each-ref", "refs/rescue/wrkslots/") == ""
    _git(stray, "reset", "-q", "--hard", "HEAD")
    (stray / "untracked.txt").unlink()
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    assert json.loads(out)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()


def test_reap_locked_present_stray_is_retained(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    upstream = tmp_path / "case" / "upstream-repo"
    _git(upstream, "worktree", "lock", "--reason", "keep me", str(stray))
    for apply, wanted_rc in ((False, 0), (True, 1)):
        rc, out = _run(root, apply=apply, fmt="json")
        assert rc == wanted_rc
        payload = json.loads(out)
        assert payload["stray"] == []
        assert payload["retained"][0]["outcome"] == "retained-locked"
        assert "keep me" in payload["retained"][0]["reason"]
    assert stray.exists()


@pytest.mark.parametrize("bit", ["assume-unchanged", "skip-worktree"])
def test_reap_index_hidden_stray_is_refused_with_remedy(
    tmp_path: Path, bit: str
) -> None:
    # #2641/#2497: status is empty and a plain worktree remove
    # succeeds over an edit under either bit, so the ordinary-index
    # guard is the only check; retained by name in both modes.
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    _git(stray, "update-index", f"--{bit}", "file.txt")
    (stray / "file.txt").write_text("hidden work\n")
    assert _git(stray, "status", "--porcelain") == ""
    for apply, wanted_rc in ((False, 0), (True, 1)):
        rc, out = _run(root, apply=apply, fmt="json")
        assert rc == wanted_rc
        payload = json.loads(out)
        assert payload["stray"] == []
        row = payload["retained"][0]
        assert row["outcome"] == "retained-dirty"
        for name in (f"{bit} index state: file.txt", "Remedy:", f"--no-{bit}"):
            assert name in row["reason"]
        assert (stray / "file.txt").read_text() == "hidden work\n"
    upstream = tmp_path / "case" / "upstream-repo"
    assert _git(upstream, "for-each-ref", "refs/rescue/wrkslots/") == ""
    _git(stray, "update-index", f"--no-{bit}", "file.txt")
    _git(stray, "restore", "file.txt")
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    assert json.loads(out)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()


def test_reap_apply_holds_mutation_locks_through_both_guard_passes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # #2641/#2497: ownership must not be an unlocked snapshot. A
    # rival mutation queues at the plan guard and again at the
    # guard immediately before the removal, so no slot can be
    # created or checkout adopted between snapshot and removal.
    root = _fixture(tmp_path / "case")
    stray = _stray(tmp_path / "case")
    config = wrkslots_cli._load_config(str(root), "node-a")
    probes: list[str] = []
    original = wrkslots_cli._stray_retention

    def probed(*args: object) -> tuple[str, str] | None:
        def rival() -> None:
            try:
                with wrkslots_cli._mutation_locks(config, 0.0):
                    probes.append("acquired")
            except wrkslots_cli.Refusal as exc:
                probes.append(str(exc))

        thread = threading.Thread(target=rival)
        thread.start()
        thread.join(timeout=30)
        assert not thread.is_alive()
        return original(*args)  # type: ignore[arg-type]

    monkeypatch.setattr(wrkslots_cli, "_stray_retention", probed)
    rc, out = _run(root, apply=True, fmt="json")
    assert rc == 0
    assert json.loads(out)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()
    assert len(probes) == 2
    assert all("lock is busy" in probe for probe in probes), probes
