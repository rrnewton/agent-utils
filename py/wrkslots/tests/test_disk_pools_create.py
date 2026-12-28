"""Slot create as a disk-pool door, and the disk-pools verb (#3485).

The core arithmetic has its own suite; these cases prove where create
charges it. A create no pool covers behaves exactly as it did
before, a covered create reserves just before its journal and
commits before the journal goes, and every journal rewrite in
between names the same reservation. Fixtures are temporary projects
with a local remote, and nothing here reads a clock it doesn't set:
leases are long, drain dates are far off, and the one floor refusal
stands on numbers no host can satisfy rather than on measured room.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import io
import json
import os
import shutil
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots_cli
from wrkslots import pooladmission, reservations, slotimage, worktreesimage
from wrkslots.tests.test_create_text_rust import _fixture


def _write_pool_file(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    root: Path | None,
    **overrides: object,
) -> Path:
    """One pool file in ``tmp_path``, returning its control directory."""

    control = tmp_path / "pool-control"
    pool: dict[str, object] = {
        "id": "slots",
        "kind": "ledger-only",
        "control_dir": str(control),
        "budget_bytes": 1_000_000,
        "metadata_reserve_bytes": 10_000,
        "unallocated_floor_bytes": 50_000,
        "contingency_bytes": 20_000,
        "default_lane_bytes": 100_000,
        "default_validate_bytes": 50_000,
        "ceiling_bytes": 600_000,
        "lease_seconds": 86_400,
        "drain_date": "2099-01-01",
        "free_path": str(tmp_path),
        "free_floor_bytes": 1_000,
        "project_roots": [str(root)] if root is not None else [],
        "gate_roots": [],
        "gate_classes": {},
    }
    pool.update(overrides)
    if pool["kind"] == "backed":
        for key in ("drain_date", "free_path", "free_floor_bytes"):
            pool.pop(key, None)
    lines = ["version = 1", "", "[[pools]]"]
    lines.extend(f"{key} = {json.dumps(value)}" for key, value in pool.items())
    path = tmp_path / "disk-pools.toml"
    path.write_text("\n".join(lines) + "\n")
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(path))
    return control


def _args(root: Path, **overrides: object) -> argparse.Namespace:
    values: dict[str, object] = {
        "project_root": str(root),
        "machine": "node-a",
        "slot": "slot-a",
        "slot_type": "agent",
        "coordinator_authorized": True,
        "agent": "agent-a",
        "task": "task-1",
        "purpose": "pool admission",
        "owner_pid": os.getpid(),
        "coordinator_pid": os.getpid(),
        "task_scope_unit": None,
        "task_scope_invocation_id": None,
        "repo": ["repo=../upstream-repo"],
        "remote": [],
        "remote_url": [],
        "branch": ["repo=suite/pool-a"],
        "start": [],
        "override_disk_floor": False,
        "representation": "config",
        "format": "human",
        "wait_lock": 0.0,
    }
    values.update(overrides)
    return argparse.Namespace(**values)


def _create(root: Path, **overrides: object) -> int:
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(
        io.StringIO()
    ):
        return wrkslots_cli._cmd_create(_args(root, **overrides))


def _sidecars(control: Path) -> tuple[reservations.Sidecar, ...]:
    pool_file = pooladmission.load_pool_file()
    assert pool_file is not None
    (pool,) = pool_file.pools
    assert pool.control_dir == control
    return pooladmission.load_pool_sidecars(pool)


def _journals(root: Path) -> list[Path]:
    return sorted((root / "worktrees").glob("CREATE.*"))


def _journal_events(root: Path) -> list[dict[str, object]]:
    """Every create journal the event log recorded, in append order."""

    directory = root / "worktrees" / "EVENTS.node-a"
    journals: list[dict[str, object]] = []
    for path in sorted(directory.iterdir()):
        if path.suffix != ".json":
            continue
        event = json.loads(path.read_text())
        payload = event.get("payload")
        if not isinstance(payload, dict):
            continue
        journal = payload.get("journal")
        if isinstance(journal, dict) and journal.get("kind") in (
            "create",
            "create-eden",
        ):
            journals.append(journal)
    return journals


def _add_hook(root: Path, hook: str = "true") -> None:
    config = root / ".wrkslots.yml"
    config.write_text(
        config.read_text() + f"post_provision_hooks:\n  - '{hook}'\n"
    )


def test_create_is_inert_without_a_pool_file(tmp_path: Path) -> None:
    # The suite's conftest points admission at an absent file, so this
    # is also the guarantee that a host pool file can't reach a fixture.
    assert pooladmission.load_pool_file() is None
    root = _fixture(tmp_path / "case")
    assert _create(root) == 0
    assert (root / "worktrees" / "slot-a" / "repo" / "file.txt").exists()
    journals = _journal_events(root)
    assert journals, "the inert claim needs journals to judge"
    assert all("x" not in journal for journal in journals)


def test_create_is_inert_when_no_pool_names_the_project(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, tmp_path / "elsewhere")
    assert _create(root) == 0
    assert _sidecars(control) == ()
    journals = _journal_events(root)
    assert journals, "the inert claim needs journals to judge"
    assert all("x" not in journal for journal in journals)


def test_create_commits_its_reservation_and_journals_it_throughout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _add_hook(root)
    control = _write_pool_file(tmp_path, monkeypatch, root)
    assert _create(root) == 0

    (sidecar,) = _sidecars(control)
    assert sidecar.state == "live"
    assert sidecar.kind == "lane"
    assert sidecar.bytes == 100_000
    assert sidecar.pool_id == "slots"
    assert sidecar.allocation_path == str(root / "worktrees" / "slot-a")
    assert sidecar.owner is not None
    assert sidecar.owner["slot"] == "slot-a"
    assert sidecar.owner["agent"] == "agent-a"
    assert sidecar.owner["registry"] == str(root)
    assert sidecar.disk_floor_override is False

    # The first write, the per-checkout rewrite, the hook runner's own
    # rewrites and the final write all name the one reservation, under
    # the journal's own operation id, so recovery never matches a slot
    # to its bytes by name alone.
    journals = _journal_events(root)
    assert len(journals) >= 4, [sorted(item) for item in journals]
    for journal in journals:
        assert journal["operation_id"] == sidecar.operation_id
        assert journal["x"] == {
            "min_wrkslots_version": wrkslots_cli._CREATE_POOL_MIN_VERSION,
            "pool_reservation": {
                "pool_id": "slots",
                "reservation_id": sidecar.reservation_id,
                "operation_id": sidecar.operation_id,
                "name": sidecar.name,
                "kind": "lane",
                "bytes": 100_000,
            },
        }
    assert _journals(root) == []


def test_a_full_pool_refuses_create_by_name_before_the_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    # One lane fits beside the fixed encumbrances and a second doesn't,
    # whatever room the host happens to have.
    control = _write_pool_file(
        tmp_path, monkeypatch, root, default_lane_bytes=500_000
    )
    assert _create(root) == 0
    (holder,) = _sidecars(control)

    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _create(
            root,
            slot="slot-b",
            agent="agent-b",
            branch=["repo=suite/pool-b"],
        )
    message = str(caught.value)
    assert message.startswith("reservation-budget-exceeded: pool slots ")
    assert "ledger-only, not backed" in message.splitlines()[0]
    assert holder.name in message
    assert "largest_admissible=420000" in message
    # The refusal sold nothing and wrote no journal, so the slot name
    # isn't wedged behind an interrupted create either.
    assert _sidecars(control) == (holder,)
    assert _journals(root) == []
    assert not (root / "worktrees" / "slot-b").exists()


def test_a_backed_slot_pool_refuses_the_missing_lane_lifecycle(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root, kind="backed")
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _create(root)
    message = str(caught.value)
    assert message.startswith(
        "reservation-lane-lifecycle-missing: pool slots (backed)"
    )
    assert "sha256=" in message
    assert _sidecars(control) == ()
    assert _journals(root) == []
    assert not (root / "worktrees" / "slot-a").exists()


def test_validate_slots_charge_a_run_at_the_validate_bytes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    assert _create(root, slot_type="validate") == 0
    (sidecar,) = _sidecars(control)
    assert (sidecar.kind, sidecar.bytes, sidecar.state) == (
        "run",
        50_000,
        "live",
    )
    assert sidecar.owner is not None
    assert sidecar.owner["kind"] == "run"


def test_override_disk_floor_bypasses_the_live_floor_and_records_it(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    # A floor no host can satisfy, beside a budget the lane fits easily:
    # the summed ledger was never the problem here.
    control = _write_pool_file(
        tmp_path,
        monkeypatch,
        root,
        budget_bytes=10**15,
        free_floor_bytes=10**14,
    )
    with pytest.raises(wrkslots_cli.Refusal, match="reservation-host-floor"):
        _create(root)
    assert _sidecars(control) == ()
    assert _journals(root) == []

    assert _create(root, override_disk_floor=True) == 0
    (sidecar,) = _sidecars(control)
    assert sidecar.state == "live"
    assert sidecar.disk_floor_override is True


def test_a_failed_git_create_leaves_its_bytes_counted_for_recovery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _add_hook(root, "false")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    with pytest.raises(wrkslots_cli.Refusal):
        _create(root)
    (sidecar,) = _sidecars(control)
    assert sidecar.state == "reserved"
    (journal_path,) = _journals(root)
    journal = json.loads(journal_path.read_text())
    assert journal["operation_id"] == sidecar.operation_id
    assert journal["x"]["pool_reservation"]["reservation_id"] == (
        sidecar.reservation_id
    )
    # The bytes are still sold, which is the whole point: recovery
    # resumes or aborts beside them, and reconcile judges abandonment.
    pool_file = pooladmission.load_pool_file()
    assert pool_file is not None
    status = pooladmission.pool_status(pool_file.pools[0])
    assert status["committed_bytes"] == 180_000


def test_an_eden_rollback_returns_the_bytes_it_proved_gone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)

    def cleaned_failure(
        config: object, args: object, slot_path: Path
    ) -> object:
        del config, args, slot_path
        raise wrkslots_cli._EdenProvisionFailure(
            "the daemon would not start", cleaned=True
        )

    monkeypatch.setattr(
        wrkslots_cli, "_assert_eden_host_cap", lambda config: None
    )
    monkeypatch.setattr(wrkslots_cli, "_provision_eden_slot", cleaned_failure)
    with pytest.raises(
        wrkslots_cli._EdenProvisionFailure, match="would not start"
    ):
        _create(
            root,
            repo=[],
            branch=[],
            eden=[f"repo={tmp_path / 'backing'}"],
            eden_rev=[],
        )
    # The sidecar was durable before the daemon, and the journal the
    # event log kept names it; the rollback then proved the storage
    # gone, so nothing stays counted and no journal stands.
    journals = _journal_events(root)
    assert journals
    extension = journals[0]["x"]
    assert isinstance(extension, dict)
    assert extension["pool_reservation"]["pool_id"] == "slots"
    assert _sidecars(control) == ()
    assert _journals(root) == []


def test_the_pool_lock_is_a_leaf_under_the_mutation_locks() -> None:
    # The raw flock in admission_lock knows nothing about the checker,
    # so the doors record the rank themselves. Taking a registry lock
    # inside a pool section has to fail by name.
    with wrkslots_cli._disk_pool_section():
        with pytest.raises(AssertionError, match="lock order violation"):
            wrkslots_cli._lock_order_acquire("ACTIVE.machine")
    assert wrkslots_cli._LOCK_ORDER_RANKS["disk-pool"] == max(
        wrkslots_cli._LOCK_ORDER_RANKS.values()
    )


def test_a_removed_slot_returns_its_bytes_and_cleanup_stays_ungated(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    assert _create(root) == 0
    config = wrkslots_cli._load_config(str(root), "node-a")
    (record,) = wrkslots_cli._load_active(config).slots

    # A row whose allocation still stands isn't touched, whatever the
    # caller believes about the removal.
    wrkslots_cli._release_removed_slot_pool(config, record)
    assert len(_sidecars(control)) == 1

    # _finish_state_update calls this once the physical slot is proven
    # gone and archived; the row goes pending-delete, then the proven
    # absence releases it.
    shutil.rmtree(root / "worktrees" / "slot-a")
    wrkslots_cli._release_removed_slot_pool(config, record)
    assert _sidecars(control) == ()

    # A pool file nobody can read warns beside a finished removal
    # instead of failing it, since a tool that can't clean below its
    # own floor has made the floor permanent.
    Path(os.environ["DISK_POOLS_CONFIG"]).write_text("version = 1\npools = [\n")
    wrkslots_cli._release_removed_slot_pool(config, record)
    assert "WARNING" in capsys.readouterr().err


def _disk_pools(
    capsys: pytest.CaptureFixture[str], *words: str
) -> tuple[int, str, str]:
    result = wrkslots_cli.main(["disk-pools", *words])
    captured = capsys.readouterr()
    return result, captured.out, captured.err


def test_disk_pools_needs_no_project_and_says_when_admission_is_off(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.chdir(tmp_path)
    result, out, _err = _disk_pools(capsys, "status", "--format", "json")
    assert result == 0
    assert json.loads(out)["enabled"] is False
    result, out, _err = _disk_pools(capsys, "reconcile")
    assert result == 0
    assert "isn't enabled" in out
    # A sale with no pool file refuses by name instead of inventing one.
    result, _out, err = _disk_pools(
        capsys, "reserve", "--pool", "slots", "--name", "lane-a",
        "--bytes", "10", "--kind", "lane", "--owner-identity", "lane-a",
        "--registry", "/srv/project", "--purpose", "task-1 lane",
    )
    assert result == 3
    assert "disk-pool-admission-not-enabled" in err
    # The verb reads the host's file, so a project root is a usage error
    # rather than a hint it quietly ignores.
    with pytest.raises(SystemExit) as caught:
        wrkslots_cli.main(
            ["--project-root", str(tmp_path), "disk-pools", "status"]
        )
    assert caught.value.code == 2
    assert "takes no --project-root" in capsys.readouterr().err


def test_disk_pools_verb_carries_one_registry_through_the_ledger(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.chdir(tmp_path)
    control = _write_pool_file(tmp_path, monkeypatch, None)
    allocation = tmp_path / "cache" / "lane-a"
    sale = (
        "--pool", "slots", "--name", "lane-a", "--kind", "cache",
        "--owner-identity", "lane-a", "--registry", "/srv/project",
        "--slot", "lane-a", "--purpose", "task-1 cache",
    )
    result, out, err = _disk_pools(
        capsys, "reserve", *sale, "--bytes", "100000",
        "--allocation-path", str(allocation),
        "--operation-id", "a" * 32, "--format", "json",
    )
    assert result == 0, err
    reserved = json.loads(out)["reservation"]
    assert reserved["state"] == "reserved"
    assert reserved["operation_id"] == "a" * 32

    # A second registry asking for the same name meets the same ledger.
    result, _out, err = _disk_pools(
        capsys, "reserve", "--pool", "slots", "--name", "lane-a",
        "--kind", "cache", "--owner-identity", "other",
        "--registry", "/srv/other", "--purpose", "task-2 cache",
        "--bytes", "100000",
    )
    assert result == 3
    assert "reservation-already-exists" in err

    # Commit needs the allocation to stand, so it refuses until it does.
    result, _out, err = _disk_pools(
        capsys, "commit", "--pool", "slots", "--reservation", "lane-a"
    )
    assert result == 3
    assert "reservation-allocation-unproven" in err
    allocation.mkdir(parents=True)
    result, out, err = _disk_pools(
        capsys, "commit", "--pool", "slots", "--reservation", "lane-a"
    )
    assert result == 0, err
    assert "ledger-only, not backed" in out and "state=live" in out

    legacy = tmp_path / "slots" / "legacy-a"
    legacy.mkdir(parents=True)
    result, out, err = _disk_pools(
        capsys, "grandfather", "--pool", "slots", "--name", "legacy-a",
        "--measured-bytes", "90000", "--headroom-bytes", "10000",
        "--owner-identity", "legacy-a", "--registry", "/srv/project",
        "--slot", "legacy-a", "--purpose", "task-0 legacy",
        "--allocation-path", str(legacy),
        "--measured-at", "2026-01-01T00:00:00+00:00",
    )
    assert result == 0, err
    assert "grandfathered" in out

    result, out, err = _disk_pools(capsys, "status")
    assert result == 0, err
    assert "pool slots (ledger-only, not backed)" in out
    assert "lane-a" in out and "legacy-a" in out
    assert "drain_date=2099-01-01" in out
    result, out, err = _disk_pools(capsys, "status", "--format", "json")
    assert result == 0, err
    (report,) = json.loads(out)["pools"]
    assert report["committed_bytes"] == 280_000
    assert report["encumbrances"]["grandfathered"] == 100_000
    assert report["pool_file_sha256"]

    # Ordinary removal took the cache back outside the ledger. The dry
    # run says so and changes nothing, and --apply frees that row while
    # the standing legacy row stays.
    shutil.rmtree(allocation)
    result, out, err = _disk_pools(capsys, "reconcile", "--format", "json")
    assert result == 0, err
    rows = {row["name"]: row for row in json.loads(out)["pools"][0]["rows"]}
    assert rows["lane-a"]["action"] == "free"
    assert rows["lane-a"]["applied"] is False
    assert len(_sidecars(control)) == 2
    result, out, err = _disk_pools(capsys, "reconcile", "--apply")
    assert result == 0, err
    assert "free lane-a" in out
    (kept,) = _sidecars(control)
    assert kept.name == "legacy-a"

    # Release wants proof: the standing allocation refuses, and its
    # absence releases the row a coordinator asked about.
    result, _out, err = _disk_pools(
        capsys, "release", "--pool", "slots", "--reservation", "legacy-a",
        "--proof", "allocation-gone",
    )
    assert result == 3
    assert "reservation-release-unproven" in err
    shutil.rmtree(legacy)
    result, out, err = _disk_pools(
        capsys, "release", "--pool", "slots",
        "--reservation", kept.reservation_id,
        "--proof", "allocation-gone", "--mark-pending-delete",
    )
    assert result == 0, err
    assert _sidecars(control) == ()


def test_disk_pools_status_names_a_malformed_pool_file(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    path = tmp_path / "disk-pools.toml"
    path.write_text("version = 1\npools = [{id = 'slots', kind = 'ledger-only'}]\n")
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(path))
    result, _out, err = _disk_pools(capsys, "status")
    assert result == 3
    assert "disk-pool-file-malformed" in err
    assert "no code defaults" in err


def test_the_charge_is_the_bound_the_slot_actually_gets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    _write_pool_file(tmp_path, monkeypatch, root)
    pool_file = pooladmission.load_pool_file()
    assert pool_file is not None
    (pool,) = pool_file.pools
    config = wrkslots_cli._load_config(str(root), "node-a")
    settings = slotimage.ImageSettings(
        ceiling_bytes=700_000, state_ceiling_bytes=200_000
    )

    # An image slot can grow both sparse files, so it sells both.
    assert wrkslots_cli._create_pool_bytes(
        config, _args(root, representation="image"), pool, settings
    ) == 900_000
    # A quoted subvolume sells its qgroup limit, Git and Eden alike,
    # and it outranks the default however large it is.
    quoted = dataclasses.replace(
        config,
        worktrees_image=worktreesimage.WorktreesImageSettings(
            relative_path="slots.img",
            size_bytes=10_000_000,
            slot_quota_bytes=450_000,
        ),
        worktrees_image_state=worktreesimage.MOUNTED,
    )
    assert wrkslots_cli._create_pool_bytes(
        quoted, _args(root), pool, settings
    ) == 450_000
    assert wrkslots_cli._create_pool_bytes(
        quoted, _args(root, eden=["repo=/srv/backing"]), pool, settings
    ) == 450_000
    # No quota and plain directories have no per-slot bound at all.
    assert quoted.worktrees_image is not None
    unquoted = dataclasses.replace(
        quoted,
        worktrees_image=dataclasses.replace(
            quoted.worktrees_image, slot_quota_bytes=None
        ),
    )
    assert wrkslots_cli._create_pool_bytes(
        unquoted, _args(root), pool, settings
    ) == 100_000
    assert wrkslots_cli._create_pool_bytes(
        config, _args(root), pool, settings
    ) == 100_000
    assert wrkslots_cli._create_pool_bytes(
        config, _args(root, slot_type="validate"), pool, settings
    ) == 50_000


def test_an_image_ceiling_past_the_pool_ceiling_refuses_uncapped(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _create(
            root,
            representation="image",
            image_ceiling_gib=1,
            image_state_ceiling_gib=1,
        )
    message = str(caught.value)
    # Both ceilings, in full: capping this to the pool ceiling would
    # record a number the filesystem doesn't enforce.
    assert "reservation-never-admissible" in message
    assert "requested=2147483648" in message
    assert _sidecars(control) == ()
    assert _journals(root) == []


def _kill_before_journal(
    root: Path, monkeypatch: pytest.MonkeyPatch, **overrides: object
) -> None:
    original = wrkslots_cli._write_journal

    def killed(*_args: object, **_kwargs: object) -> None:
        raise RuntimeError("killed between charge and journal")

    monkeypatch.setattr(wrkslots_cli, "_write_journal", killed)
    try:
        with pytest.raises(RuntimeError, match="killed between"):
            _create(root, **overrides)
    finally:
        monkeypatch.setattr(wrkslots_cli, "_write_journal", original)


def test_a_killed_creators_retry_resumes_its_own_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    _kill_before_journal(root, monkeypatch)
    (stranded,) = _sidecars(control)
    assert stranded.state == "reserved"
    assert _journals(root) == []
    assert not (root / "worktrees" / "slot-a").exists()

    assert _create(root) == 0
    (sidecar,) = _sidecars(control)
    assert sidecar.state == "live"
    assert sidecar.reservation_id == stranded.reservation_id
    journals = _journal_events(root)
    assert journals
    assert all(
        journal["operation_id"] == stranded.operation_id
        for journal in journals
    )


def test_a_changed_retry_replaces_a_pending_pre_journal_row(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # An Eden rollback whose release failed after pending-delete lands
    # here too, as does a retry whose bytes or purpose moved.
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    _kill_before_journal(root, monkeypatch)
    (stranded,) = _sidecars(control)
    pool_file = pooladmission.load_pool_file()
    assert pool_file is not None
    pooladmission.mark_pending_delete(
        pool_file.pools[0], stranded.reservation_id
    )

    assert _create(root, purpose="a different purpose") == 0
    (sidecar,) = _sidecars(control)
    assert sidecar.state == "live"
    assert sidecar.reservation_id != stranded.reservation_id
    assert sidecar.purpose is not None
    assert "a different purpose" in sidecar.purpose


def test_every_journal_reader_parses_the_pool_linkage() -> None:
    raw: dict[str, object] = {
        "kind": "create",
        "slot_type": "agent",
        "operation_id": "a" * 32,
        "x": {
            "min_wrkslots_version": wrkslots_cli._CREATE_POOL_MIN_VERSION,
            "pool_reservation": {
                "pool_id": "slots",
                "reservation_id": "b" * 32,
                "operation_id": "a" * 32,
                "name": "slot-a-0123",
                "kind": "lane",
                "bytes": 100_000,
            },
        },
    }
    parsed = wrkslots_cli._pool_reservation_from_journal(raw, "create journal")
    assert parsed is not None
    assert (parsed.pool_id, parsed.bytes) == ("slots", 100_000)

    def broken(mutate: object) -> dict[str, object]:
        copy: dict[str, object] = json.loads(json.dumps(raw))
        assert callable(mutate)
        mutate(copy)
        return copy

    cases = [
        broken(lambda item: item["x"]["pool_reservation"].update(
            operation_id="c" * 32
        )),
        broken(lambda item: item["x"]["pool_reservation"].update(extra=1)),
        broken(lambda item: item["x"]["pool_reservation"].update(kind="run")),
        broken(lambda item: item["x"]["pool_reservation"].update(bytes=0)),
        broken(lambda item: item["x"].update(min_wrkslots_version="0.28.0")),
        broken(lambda item: item.update(kind="finish")),
    ]
    for item in cases:
        with pytest.raises(wrkslots_cli.StateError):
            wrkslots_cli._journal_forward_compatible(item, "create journal")


def _expire_rows(control: Path) -> None:
    """Move every fixture lease into the past, without a clock."""

    for path in (control / "reservations" / "sidecars").glob("*.json"):
        row = json.loads(path.read_text())
        row["lease"]["expires_at"] = "2020-01-01T00:00:00+00:00"
        path.write_text(json.dumps(row, indent=2, sort_keys=True) + "\n")


def test_reconcile_scans_create_journals_before_it_frees_anything(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    root = _fixture(tmp_path / "case")
    _add_hook(root, "false")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    with pytest.raises(wrkslots_cli.Refusal):
        _create(root)
    with pytest.raises(wrkslots_cli.Refusal):
        _create(
            root,
            slot="slot-v",
            slot_type="validate",
            agent="agent-v",
            branch=["repo=suite/pool-v"],
        )
    assert len(_journals(root)) == 2
    # The allocations go and the leases run out, which is exactly the
    # state reconcile frees where no journal knows the row. Both
    # journals still stand, one per slot type, so recovery may yet
    # resume either create and neither may come back uncharged.
    shutil.rmtree(root / "worktrees" / "slot-a")
    shutil.rmtree(root / "worktrees" / "validate" / "slot-v")
    _expire_rows(control)

    result, out, err = _disk_pools(
        capsys, "reconcile", "--apply", "--format", "json"
    )
    assert result == 0, err
    (entry,) = json.loads(out)["pools"]
    rows = [row for row in entry["rows"] if row["operation_id"]]
    assert len(rows) == 2
    assert {row["action"] for row in rows} == {"ask"}
    assert {row["operation_id"] for row in rows} == set(
        entry["known_operation_ids"]
    )
    assert len(_sidecars(control)) == 2

    # The caller-supplied extra has to name an operation, too.
    result, _out, err = _disk_pools(
        capsys, "reconcile", "--known-operation-id", "not-an-operation"
    )
    assert result == 3
    assert "disk-pool-operation-id-malformed" in err


def test_reconcile_pauses_where_a_project_root_cant_be_read(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    _write_pool_file(tmp_path, monkeypatch, tmp_path / "gone")
    result, _out, err = _disk_pools(capsys, "reconcile", "--apply")
    assert result == 3
    assert "disk-pool-journal-scan-unavailable" in err
    assert "rather than assuming no journal" in err


def test_removal_searches_every_pool_and_matches_the_allocation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    root = _fixture(tmp_path / "case")
    control = _write_pool_file(tmp_path, monkeypatch, root)
    assert _create(root) == 0
    config = wrkslots_cli._load_config(str(root), "node-a")
    (record,) = wrkslots_cli._load_active(config).slots
    pool_file = pooladmission.load_pool_file()
    assert pool_file is not None
    # A lane row naming this slot at another path isn't this slot's
    # storage, however absent that path is.
    unrelated = pooladmission.reserve(
        pool_file.pools[0],
        name="elsewhere-a",
        nbytes=10_000,
        kind="lane",
        owner=pooladmission.owner_record(
            "lane", "slot-a", str(root), agent="agent-a", slot="slot-a"
        ),
        purpose="task-1 elsewhere",
        operation_id="d" * 32,
        allocation_path=tmp_path / "elsewhere",
    )
    # The owner then moves the project out of the pool. The row was
    # sold while the pool covered it, so removal still has to find it.
    path = Path(os.environ["DISK_POOLS_CONFIG"])
    path.write_text(
        path.read_text().replace(
            f'project_roots = [{json.dumps(str(root))}]',
            "project_roots = []",
        )
    )
    assert "project_roots = []" in path.read_text()

    shutil.rmtree(root / "worktrees" / "slot-a")
    wrkslots_cli._release_removed_slot_pool(config, record)
    (kept,) = _sidecars(control)
    assert kept.reservation_id == unrelated.reservation_id
    err = capsys.readouterr().err
    assert "wasn't this slot's storage" in err

    # With the exact row gone, a standing file that covers nothing
    # still warns instead of stranding a removed pool silently.
    wrkslots_cli._release_removed_slot_pool(config, record)
    assert "no pool in it covers" in capsys.readouterr().err


def test_grandfather_needs_the_allocation_to_stand(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    control = _write_pool_file(tmp_path, monkeypatch, None)
    result, _out, err = _disk_pools(
        capsys, "grandfather", "--pool", "slots", "--name", "legacy-a",
        "--measured-bytes", "90000", "--headroom-bytes", "10000",
        "--owner-identity", "legacy-a", "--registry", "/srv/project",
        "--purpose", "task-0 legacy",
        "--allocation-path", str(tmp_path / "gone"),
    )
    assert result == 3
    assert "reservation-allocation-unproven" in err
    assert _sidecars(control) == ()
