"""Tests for production disk-pool admission (#3485).

Everything here is a fixture: byte counts are plain numbers in a
temporary pool file, free space and btrfs evidence are injected, and
the clock arrives as a ``now`` argument. No test waits on wall-clock
time passing or touches a live pool, slot, timer or configuration.
The ledger-only pool in most tests has a 1000-byte budget whose
metadata reserve (100), unallocated floor (50) and contingency (50)
leave exactly 800 bytes to sell, which makes the boundaries legible.
"""

from __future__ import annotations

import dataclasses
import datetime
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest

from wrkslots import pooladmission, reservations
from wrkslots.pooladmission import BackedEvidence, Pool, PoolError
from wrkslots.reservations import Qgroup, Sidecar, Subvolume

NOW = datetime.datetime(2027, 1, 1, tzinfo=datetime.timezone.utc).timestamp()
DAY = 86400.0
PY_ROOT = Path(__file__).resolve().parents[2]


def _op(number: int) -> str:
    return f"{number:032x}"


def _toml_value(value: object) -> str:
    if isinstance(value, str):
        return json.dumps(value)
    if isinstance(value, int):
        return str(value)
    if isinstance(value, (list, tuple)):
        return "[" + ", ".join(_toml_value(item) for item in value) + "]"
    if isinstance(value, dict):
        return (
            "{"
            + ", ".join(f"{key} = {_toml_value(item)}" for key, item in value.items())
            + "}"
        )
    raise AssertionError(f"unrenderable fixture value {value!r}")


def _pool_toml(root: Path, **over: object) -> str:
    """One ``[[pools]]`` table; an override of None omits the key."""

    pool_id = str(over.get("id", "slots"))
    fields: dict[str, object] = {
        "id": pool_id,
        "kind": "ledger-only",
        "control_dir": str(root / f"{pool_id}-control"),
        "budget_bytes": 1000,
        "metadata_reserve_bytes": 100,
        "unallocated_floor_bytes": 50,
        "contingency_bytes": 50,
        "default_lane_bytes": 300,
        "default_validate_bytes": 100,
        "ceiling_bytes": 800,
        "lease_seconds": 3600,
        "drain_date": "2027-03-31",
        "free_path": str(root),
        "free_floor_bytes": 50,
        "project_roots": [str(root / "project")],
        "gate_roots": [str(root / "project")],
        "gate_classes": {"shared": 100, "exclusive": 200},
    }
    if over.get("kind") == "backed":
        for key in ("drain_date", "free_path", "free_floor_bytes"):
            fields.pop(key)
    fields.update(over)
    lines = ["[[pools]]"]
    lines.extend(
        f"{key} = {_toml_value(value)}"
        for key, value in fields.items()
        if value is not None
    )
    return "\n".join(lines) + "\n"


def _pool_file(root: Path, *tables: str) -> Path:
    path = root / "disk-pools.toml"
    path.write_text("version = 1\n" + "\n".join(tables), encoding="utf-8")
    return path


def _load(root: Path, *tables: str) -> pooladmission.PoolFile:
    loaded = pooladmission.load_pool_file(_pool_file(root, *tables))
    assert loaded is not None
    return loaded


def _pool(root: Path, **over: object) -> Pool:
    return _load(root, _pool_toml(root, **over)).pools[0]


def _owner(
    kind: str = "lane",
    identity: str = "agent-a@example",
    registry: str = "registry-a",
    **over: str | None,
) -> dict[str, object]:
    fields: dict[str, str | None] = {
        "agent": "agent-a", "slot": "lane-a", "run_id": None,
    }
    fields.update(over)
    return pooladmission.owner_record(
        kind, identity, registry,
        agent=fields["agent"], slot=fields["slot"], run_id=fields["run_id"],
    )


def _reserve(pool: Pool, name: str = "lane-a", nbytes: int = 300,
             op: int = 1, **over: object) -> Sidecar:
    fields: dict[str, object] = {
        "name": name, "nbytes": nbytes, "kind": "lane",
        "owner": _owner(slot=name), "purpose": "#123 example-work",
        "operation_id": _op(op), "now": NOW, "free_bytes": 100000,
    }
    fields.update(over)
    return pooladmission.reserve(pool, **fields)  # type: ignore[arg-type]


# --- the planted overcommit ---------------------------------------------


def test_planted_overcommit_refused_by_name(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    _reserve(pool, "lane-a", 500, op=1)
    _reserve(pool, "lane-b", 300, op=2, owner=_owner(
        identity="agent-b@example", agent="agent-b", slot="lane-b"),
        purpose="#124 other-work")
    # The pool is now sold to the byte: 200 fixed + 500 + 300 == 1000.
    with pytest.raises(PoolError) as caught:
        _reserve(pool, "lane-c", 1, op=3)
    message = str(caught.value)
    assert message.startswith("reservation-budget-exceeded:")
    assert "ledger-only" in message.splitlines()[0]
    assert "pool slots" in message.splitlines()[0]
    for fragment in (
        "budget_bytes=1000", "metadata_reserve=100", "unallocated_floor=50",
        "contingency=50", "reserved=800", "pending_delete=0",
        "grandfathered=0", "requested=1", "largest_admissible=0",
        "lane-a 500", "lane-b 300", "#123 example-work", "#124 other-work",
        "registry-a", "remedy:", str(pool.source_path), pool.source_sha256,
    ):
        assert fragment in message, fragment
    # The refusal sold nothing.
    assert sorted(s.name for s in pooladmission.load_pool_sidecars(pool)) == [
        "lane-a", "lane-b",
    ]


def _problems(status: dict[str, object]) -> list[str]:
    problems = status["problems"]
    assert isinstance(problems, list)
    return [str(item) for item in problems]


def _actions(rows: list[dict[str, object]]) -> dict[str, str]:
    return {str(row["name"]): str(row["action"]) for row in rows}


# --- exact boundaries -------------------------------------------------------


def test_exact_boundaries_floor_contingency_pending_grandfathered(
    tmp_path: Path,
) -> None:
    pool = _pool(tmp_path, ceiling_bytes=1000)
    empty = pooladmission.decide(pool, (), 800, free_bytes=100000, now=NOW)
    assert empty.ok, empty.refusals
    assert empty.encumbrances["metadata_reserve"] == 100
    assert empty.encumbrances["unallocated_floor"] == 50
    assert empty.encumbrances["contingency"] == 50
    assert empty.committed_bytes == 200 and empty.largest_admissible_bytes == 800
    over = pooladmission.decide(pool, (), 801, free_bytes=100000, now=NOW)
    assert any("reservation-never-admissible" in text for text in over.refusals)
    assert pooladmission.never_admissible(pool, 800) is None
    assert pooladmission.never_admissible(pool, 801) is not None

    # The live floor is exact too: landing on it fits, a byte under
    # it doesn't, and the largest admissible says so.
    assert pooladmission.decide(pool, (), 100, free_bytes=150, now=NOW).ok
    floored = pooladmission.decide(pool, (), 100, free_bytes=149, now=NOW)
    assert any("reservation-host-floor" in text for text in floored.refusals)
    assert floored.largest_admissible_bytes == 99

    # Protected bytes are what a queue holds for tickets ahead.
    assert pooladmission.decide(
        pool, (), 300, free_bytes=100000, now=NOW, protected_bytes=500
    ).ok
    leapfrog = pooladmission.decide(
        pool, (), 301, free_bytes=100000, now=NOW, protected_bytes=500
    )
    assert leapfrog.encumbrances["protected"] == 500
    assert any("reservation-budget-exceeded" in text for text in leapfrog.refusals)

    # Pending return counts to the byte until the return is proven.
    allocation = tmp_path / "lane-a"
    allocation.mkdir()
    row = _reserve(pool, "lane-a", 300, op=1, allocation_path=allocation)
    pooladmission.mark_pending_delete(pool, row.reservation_id)
    sidecars = pooladmission.load_pool_sidecars(pool)
    assert pooladmission.decide(pool, sidecars, 500, free_bytes=100000, now=NOW).ok
    pending = pooladmission.decide(pool, sidecars, 501, free_bytes=100000, now=NOW)
    assert pending.encumbrances["pending_delete"] == 300
    assert any("pending_delete=300" in text for text in pending.refusals)

    # A grandfathered row counts in its own class, exactly.
    (tmp_path / "legacy").mkdir()
    other = _pool(tmp_path / "legacy", id="legacy", ceiling_bytes=1000)
    legacy_path = tmp_path / "legacy" / "lane-old"
    legacy_path.mkdir()
    pooladmission.record_grandfathered(
        other, name="lane-old", measured_bytes=250, headroom_bytes=50,
        owner=_owner(slot="lane-old"), purpose="#90 legacy-lane",
        operation_id=_op(9), allocation_path=legacy_path, now=NOW,
    )
    rows = pooladmission.load_pool_sidecars(other)
    assert pooladmission.decide(other, rows, 500, free_bytes=100000, now=NOW).ok
    crowded = pooladmission.decide(other, rows, 501, free_bytes=100000, now=NOW)
    assert crowded.encumbrances["grandfathered"] == 300
    assert crowded.encumbrances["live"] == 0
    assert any("grandfathered=300" in text for text in crowded.refusals)


def _fresh(root: Path, name: str, **over: object) -> Pool:
    (root / name).mkdir()
    return _pool(root / name, id=name, **over)


def test_live_floor_subtracts_unmaterialised_and_protected(
    tmp_path: Path,
) -> None:
    pool = _pool(tmp_path)
    # The review probe: 100 protected for the head and 100 asked by a
    # later ticket can't both come out of 150 free above a 50 floor.
    protected = pooladmission.decide(
        pool, (), 100, free_bytes=150, now=NOW, protected_bytes=100
    )
    assert any("reservation-host-floor" in text for text in protected.refusals)
    assert any("protected 100" in text for text in protected.refusals)
    assert protected.largest_admissible_bytes == 0
    assert pooladmission.decide(
        pool, (), 100, free_bytes=250, now=NOW, protected_bytes=100
    ).ok  # 250 - 100 protected - 100 requested == the floor

    # Reclaimable rows protect nothing in the budget, but ten
    # reserved ones still owe the filesystem 900 bytes.
    output = _fresh(tmp_path, "output")
    for index in range(10):
        _reserve(
            output, f"build-{index}", 90, op=index + 1, kind="cache",
            owner=_owner(kind="cache", identity="cache-example", slot=None),
            purpose="#200 build-output", reclaimable_build_output=True,
        )
    rows = pooladmission.load_pool_sidecars(output)
    judged = pooladmission.decide(output, rows, 1, free_bytes=100, now=NOW)
    assert judged.unmaterialised_bytes == 900
    assert judged.committed_bytes == 200
    assert any("reservation-host-floor" in text for text in judged.refusals)
    assert judged.largest_admissible_bytes == 0

    # A reserved lane counts whole, exactly, and the largest
    # admissible request is what the floor has left.
    reserved = _fresh(tmp_path, "reserved")
    _reserve(reserved, "lane-a", 300, op=1,
             allocation_path=tmp_path / "reserved" / "lane-a")
    rows = pooladmission.load_pool_sidecars(reserved)
    assert pooladmission.decide(reserved, rows, 50, free_bytes=400, now=NOW).ok
    over = pooladmission.decide(reserved, rows, 51, free_bytes=400, now=NOW)
    assert not over.ok and over.largest_admissible_bytes == 50

    # A live allocation that was proven to stand is already in free
    # space, and so is a pending one. Charging either again would
    # bill the host twice for one slot.
    for name, pending in (("live", False), ("pending", True)):
        standing = _fresh(tmp_path, name)
        allocation = tmp_path / name / "lane-a"
        allocation.mkdir()
        row = _reserve(standing, "lane-a", 300, op=1, allocation_path=allocation)
        pooladmission.commit(standing, row.reservation_id, now=NOW)
        if pending:
            pooladmission.mark_pending_delete(standing, row.reservation_id)
        rows = pooladmission.load_pool_sidecars(standing)
        judged = pooladmission.decide(standing, rows, 100, free_bytes=150, now=NOW)
        assert judged.ok, judged.refusals
        assert judged.unmaterialised_bytes == 0

    # A gate row goes live at grant, before the run spends a byte, so
    # its live state doesn't put anything on disk.
    gates = _fresh(tmp_path, "gates")
    gate = _reserve(
        gates, "gate-1", 300, op=1, kind="gate",
        owner=_owner(kind="gate", identity="run-1", agent=None, slot=None,
                     run_id="run-1"),
        purpose="gate shared run run-1",
    )
    pooladmission.commit(gates, gate.reservation_id, now=NOW)
    rows = pooladmission.load_pool_sidecars(gates)
    assert pooladmission.decide(gates, rows, 50, free_bytes=400, now=NOW).ok
    assert not pooladmission.decide(gates, rows, 51, free_bytes=400, now=NOW).ok

    # Grandfathering records the split, so only the headroom is debt.
    legacy = _fresh(tmp_path, "legacyfloor")
    allocation = tmp_path / "legacyfloor" / "lane-old"
    allocation.mkdir()
    pooladmission.record_grandfathered(
        legacy, name="lane-old", measured_bytes=250, headroom_bytes=50,
        owner=_owner(slot="lane-old"), purpose="#90 legacy-lane",
        operation_id=_op(1), allocation_path=allocation, now=NOW,
    )
    rows = pooladmission.load_pool_sidecars(legacy)
    judged = pooladmission.decide(legacy, rows, 50, free_bytes=150, now=NOW)
    assert judged.ok and judged.unmaterialised_bytes == 50
    assert not pooladmission.decide(legacy, rows, 51, free_bytes=150, now=NOW).ok
    status = pooladmission.pool_status(legacy, now=NOW, free_bytes=150)
    assert status["unmaterialised_bytes"] == 50
    assert status["largest_admissible_bytes"] == 50


def test_override_bypasses_live_floor_only(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    with pytest.raises(PoolError, match="reservation-host-floor"):
        _reserve(pool, "lane-a", 100, op=1, free_bytes=60)
    row = _reserve(pool, "lane-a", 100, op=1, free_bytes=60,
                   override_disk_floor=True)
    assert row.disk_floor_override
    status = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert "disk-floor override" in str(status["holder_lines"])
    # The override never reaches past the summed budget.
    _reserve(pool, "lane-b", 700, op=2)
    with pytest.raises(PoolError, match="reservation-budget-exceeded"):
        _reserve(pool, "lane-c", 1, op=3, free_bytes=0, override_disk_floor=True)


def test_operation_conflict_and_taken_name(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    row = _reserve(pool, "lane-a", 300, op=1)
    assert _reserve(pool, "lane-a", 300, op=1) == row  # blind retry
    with pytest.raises(PoolError, match="reservation-operation-conflict"):
        _reserve(pool, "lane-a", 301, op=1)
    with pytest.raises(PoolError, match="reservation-operation-conflict"):
        _reserve(pool, "lane-b", 300, op=1)
    with pytest.raises(PoolError) as caught:
        _reserve(pool, "lane-a", 100, op=2)
    assert "reservation-already-exists" in str(caught.value)
    assert "lane-a 300" in str(caught.value)


def test_second_registry_refused_by_same_ledger(tmp_path: Path) -> None:
    path = _pool_file(tmp_path, _pool_toml(tmp_path))
    first = pooladmission.load_pool_file(path)
    second = pooladmission.load_pool_file(path)
    assert first is not None and second is not None
    _reserve(first.pools[0], "lane-a", 700, op=1)
    # The other registry is just another client of the pool's ledger,
    # so the bytes the first one hasn't spent yet still count.
    with pytest.raises(PoolError) as caught:
        _reserve(
            second.pools[0], "lane-b", 101, op=2,
            owner=_owner(identity="agent-b@example", registry="registry-b",
                         agent="agent-b", slot="lane-b"),
            purpose="#124 other-registry-work",
        )
    message = str(caught.value)
    assert "reservation-budget-exceeded" in message
    assert "registry-a" in message and "lane-a 700" in message
    assert _reserve(second.pools[0], "lane-b", 100, op=2, owner=_owner(
        identity="agent-b@example", registry="registry-b",
        agent="agent-b", slot="lane-b"), purpose="#124 other-registry-work")


# --- the pool file --------------------------------------------------------------


def test_missing_number_and_other_malformed_pool_files(tmp_path: Path) -> None:
    for over, fragment in (
        ({"budget_bytes": None}, "budget_bytes"),
        ({"contingency_bytes": None}, "contingency_bytes"),
        ({"drain_date": None}, "drain_date"),
        ({"free_floor_bytes": None}, "free_floor_bytes"),
        ({"surprise_bytes": 5}, "surprise_bytes"),
        ({"budget_bytes": 200}, "doesn't exceed"),
        ({"control_dir": "relative/control"}, "absolute"),
        ({"drain_date": "soon"}, "drain_date"),
        ({"kind": "sort-of-backed"}, "kind"),
    ):
        path = _pool_file(tmp_path, _pool_toml(tmp_path, **over))
        with pytest.raises(PoolError) as caught:
            pooladmission.load_pool_file(path)
        assert "disk-pool-file-malformed" in str(caught.value)
        assert fragment in str(caught.value)
    # A backed pool may not blur itself with a drain date.
    path = _pool_file(
        tmp_path, _pool_toml(tmp_path, kind="backed", drain_date="2027-03-31")
    )
    with pytest.raises(PoolError, match="backing is the proof"):
        pooladmission.load_pool_file(path)
    # Duplicate ids and control directories refuse.
    with pytest.raises(PoolError, match="more than once"):
        _load(tmp_path, _pool_toml(tmp_path), _pool_toml(tmp_path))
    shared = str(tmp_path / "shared-control")
    with pytest.raises(PoolError, match="control_dir"):
        _load(
            tmp_path,
            _pool_toml(tmp_path, id="one", control_dir=shared),
            _pool_toml(tmp_path, id="two", control_dir=shared),
        )
    bad = tmp_path / "disk-pools.toml"
    bad.write_text("version = 2\npools = []\n", encoding="utf-8")
    with pytest.raises(PoolError, match="version"):
        pooladmission.load_pool_file(bad)
    bad.write_text("not [ toml", encoding="utf-8")
    with pytest.raises(PoolError, match="not valid TOML"):
        pooladmission.load_pool_file(bad)


def test_absent_pool_file_is_inert_and_roots_match(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert pooladmission.load_pool_file(tmp_path / "absent.toml") is None
    monkeypatch.setenv("DISK_POOLS_CONFIG", str(tmp_path / "absent.toml"))
    assert pooladmission.pool_file_path().name == "absent.toml"
    assert pooladmission.load_pool_file() is None
    loaded = _load(
        tmp_path,
        _pool_toml(tmp_path, id="slots"),
        _pool_toml(
            tmp_path, id="cache", project_roots=[],
            gate_roots=[str(tmp_path / "elsewhere")], gate_classes={},
        ),
    )
    project = tmp_path / "project"
    found = pooladmission.find_slot_pool(loaded, project)
    assert found is not None and found.id == "slots"
    assert pooladmission.find_slot_pool(loaded, tmp_path / "elsewhere") is None
    gate = pooladmission.find_gate_pool(loaded, project / "deep" / "nested")
    assert gate is not None and gate.id == "slots"
    assert loaded.pool("cache") is not None
    assert loaded.sha256 == loaded.pools[0].source_sha256
    # Two pools claiming one root is ambiguity, not a coin flip.
    crowded = _load(
        tmp_path, _pool_toml(tmp_path, id="one"), _pool_toml(tmp_path, id="two")
    )
    with pytest.raises(PoolError, match="disk-pool-ambiguous"):
        pooladmission.find_slot_pool(crowded, project)
    with pytest.raises(PoolError, match="disk-pool-ambiguous"):
        pooladmission.find_gate_pool(crowded, project)


def test_ledger_only_honesty_and_expired_drain_gap(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    _reserve(pool, "lane-a", 300, op=1)
    status = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert status["kind"] == "ledger-only" and status["backed"] is False
    assert status["ok"] is True and status["drain_date"] == "2027-03-31"
    assert status["pool_file_sha256"] == pool.source_sha256
    assert status["largest_admissible_bytes"] == 500
    # The day after the drain date, status carries the named gap and
    # the pool doesn't read as healthy.
    late = datetime.datetime(
        2027, 4, 1, tzinfo=datetime.timezone.utc
    ).timestamp()
    expired = pooladmission.pool_status(pool, now=late, free_bytes=100000)
    assert expired["drain_expired"] is True and expired["ok"] is False
    assert any(
        "disk-pool-drain-expired" in text for text in _problems(expired)
    )
    with pytest.raises(PoolError) as caught:
        _reserve(pool, "lane-b", 501, op=2, now=late)
    first = str(caught.value).splitlines()[0]
    assert "ledger-only, not backed" in first
    # Status degrades by name over a malformed ledger, and takes no lock.
    directory = reservations.sidecars_dir(pool.control_dir)
    (directory / "stray.json").write_text("{}", encoding="utf-8")
    degraded = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert degraded["ok"] is False
    assert any("sidecar-malformed" in text for text in _problems(degraded))


def test_old_reader_refuses_v2_and_v2_is_strict(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    row = _reserve(pool, "lane-a", 300, op=1, allocation_path=tmp_path / "lane-a")
    record = reservations.sidecar_to_obj(row)
    assert record["schema"] == "wrkslots-reservation/v2"
    assert reservations.sidecar_from_obj(record) == row
    with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
        reservations.sidecar_v1_from_obj(record)
    owner = dict(_owner())
    for change in (
        {"extra": 1},
        {"pool_id": "../slots"},
        {"owner": {**owner, "kind": "person"}},
        {"owner": {key: value for key, value in owner.items() if key != "slot"}},
        {"lease": {"expires_at": "2027-01-01T01:00:00", "renewal": "evidence"}},
        {"backing": {"class": "backed", "image_identity": None}},
        {"backing": {"class": "ledger-only", "image_identity": "image-x"}},
        {"pool_file": {"path": "relative", "sha256": "a" * 64}},
        {"purpose": "two\nlines"},
        {"subvolume_id": 256},
        {"disk_floor_override": 1},
        {"allocation_path": "relative/path"},
    ):
        with pytest.raises(reservations.ReservationError, match="sidecar-malformed"):
            reservations.sidecar_from_obj({**record, **change})


def test_v1_and_foreign_rows_count_and_pause(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    reservations.write_sidecar(pool.control_dir, Sidecar(
        reservation_id="a" * 32, name="lane-old", kind="lane",
        incarnation_id="b" * 32, operation_id="c" * 32, bytes=300,
        state="reserved", created_at="2027-01-01T00:00:00+00:00",
    ))
    judged = pooladmission.decide(
        pool, pooladmission.load_pool_sidecars(pool), 1,
        free_bytes=100000, now=NOW,
    )
    assert judged.encumbrances["reserved"] == 300
    assert judged.largest_admissible_bytes == 0
    assert any("v1 sidecar" in text for text in judged.refusals)
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    foreign = _reserve(_pool(elsewhere, id="cache"), "cache-a", 100, op=5)
    reservations.write_sidecar(pool.control_dir, foreign)
    judged = pooladmission.decide(
        pool, pooladmission.load_pool_sidecars(pool), 0,
        free_bytes=100000, now=NOW,
    )
    assert judged.committed_bytes == 600
    assert any("spends from pool 'cache'" in text for text in judged.refusals)
    # Recovery won't move what it can't attribute.
    assert set(_actions(pooladmission.reconcile(pool, now=NOW)).values()) == {
        "pause"
    }


# --- commit, release, leases ------------------------------------------------------


def test_commit_and_release_require_proof(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    allocation = tmp_path / "lane-a"
    row = _reserve(pool, "lane-a", 300, op=1, allocation_path=allocation)
    with pytest.raises(PoolError, match="reservation-allocation-unproven"):
        pooladmission.commit(pool, row.reservation_id, now=NOW)
    assert pooladmission.load_pool_sidecars(pool)[0].state == "reserved"
    allocation.mkdir()
    live = pooladmission.commit(pool, row.reservation_id, now=NOW)
    assert live.state == "live" and live.subvolume_id is None
    assert pooladmission.commit(pool, row.reservation_id, now=NOW) == live
    with pytest.raises(PoolError, match="reservation-release-unproven"):
        pooladmission.release(pool, row.reservation_id, proof="allocation-gone")
    with pytest.raises(PoolError, match="reservation-release-unproven"):
        pooladmission.release(pool, row.reservation_id, proof="run-finished")
    pooladmission.mark_pending_delete(pool, row.reservation_id)
    status = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert status["pending_return_bytes"] == 300
    allocation.rmdir()
    released = pooladmission.release(
        pool, row.reservation_id, proof="allocation-gone"
    )
    assert released.name == "lane-a"
    assert pooladmission.load_pool_sidecars(pool) == ()
    # A gate row is the one pathless shape that goes live, on its run,
    # and it returns its bytes when that run finishes.
    run = _reserve(
        pool, "gate-1", 100, op=2, kind="gate",
        owner=_owner(kind="gate", identity="run-1", agent=None, slot=None,
                     run_id="run-1"),
        purpose="gate shared run run-1",
    )
    assert pooladmission.commit(pool, run.reservation_id, now=NOW).state == "live"
    pooladmission.release(pool, run.reservation_id, proof="run-finished")
    assert pooladmission.load_pool_sidecars(pool) == ()


def test_pathless_rows_need_a_gate_proof_and_stay_asks(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    lane = _reserve(pool, "lane-a", 100, op=1)
    run_path = tmp_path / "validate-a"
    run_path.mkdir()
    run = _reserve(
        pool, "validate-a", 100, op=2, kind="run",
        owner=_owner(kind="run", slot="validate-a"),
        purpose="#123 validate", allocation_path=run_path,
    )
    # Nothing proven to stand isn't live, whatever proof gets named.
    for proof in (None, "gate-run", "allocation-stands"):
        with pytest.raises(PoolError, match="reservation-allocation-unproven"):
            pooladmission.commit(
                pool, lane.reservation_id, now=NOW, proof=proof
            )
    pooladmission.commit(pool, run.reservation_id, now=NOW)
    with pytest.raises(PoolError, match="reservation-release-unproven"):
        pooladmission.release(pool, run.reservation_id, proof="run-finished")
    # Reserved, live and pending pathless lanes all stay asks: an
    # unrecorded path isn't an absent allocation in any state.
    late = NOW + 3600
    assert _actions(pooladmission.reconcile(pool, apply=True, now=late))[
        "lane-a"
    ] == "ask"
    reservations.write_sidecar(
        pool.control_dir, dataclasses.replace(lane, state="live")
    )
    assert _actions(pooladmission.reconcile(pool, apply=True, now=late))[
        "lane-a"
    ] == "ask"
    pooladmission.mark_pending_delete(pool, lane.reservation_id)
    assert _actions(pooladmission.reconcile(pool, apply=True, now=late))[
        "lane-a"
    ] == "ask"
    assert len(pooladmission.load_pool_sidecars(pool)) == 2

    # Gate rows judge by their run instead. An expired reservation
    # that never went live and a recorded teardown both free, while
    # a live run that may still stand stays an ask.
    gates = _fresh(tmp_path, "gaterecovery")
    owner = _owner(kind="gate", identity="run-1", agent=None, slot=None,
                   run_id="run-1")
    stranded = _reserve(gates, "gate-1", 100, op=1, kind="gate", owner=owner,
                        purpose="gate shared run run-1")
    assert _actions(pooladmission.reconcile(gates, now=late)) == {
        "gate-1": "free"
    }
    pooladmission.commit(gates, stranded.reservation_id, now=NOW,
                         proof="gate-run")
    assert _actions(pooladmission.reconcile(gates, apply=True, now=late)) == {
        "gate-1": "ask"
    }
    pooladmission.mark_pending_delete(gates, stranded.reservation_id)
    assert _actions(pooladmission.reconcile(gates, apply=True, now=late)) == {
        "gate-1": "free"
    }
    assert pooladmission.load_pool_sidecars(gates) == ()


def test_retry_refuses_pending_foreign_and_flipped_rows(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    row = _reserve(pool, "lane-a", 100, op=1,
                   allocation_path=tmp_path / "lane-a")
    pooladmission.mark_pending_delete(pool, row.reservation_id)
    with pytest.raises(PoolError, match="reservation-operation-conflict"):
        _reserve(pool, "lane-a", 100, op=1,
                 allocation_path=tmp_path / "lane-a")
    # The same request planted from another pool, or with its class
    # flipped, isn't this operation's row coming back successfully.
    for name, planted in (
        ("foreign", dataclasses.replace(
            row, state="reserved", pool_id="cache")),
        ("flipped", dataclasses.replace(
            row, state="reserved", pool_id="flipped",
            backing={"class": "backed", "image_identity": "image-x"})),
    ):
        other = _fresh(tmp_path, name)
        reservations.write_sidecar(other.control_dir, planted)
        with pytest.raises(PoolError, match="reservation-operation-conflict"):
            _reserve(other, "lane-a", 100, op=1,
                     allocation_path=tmp_path / "lane-a")
        # Recovery won't move either shape, and the report names the
        # admission doubt beside the row.
        actions = _actions(pooladmission.reconcile(other, apply=True, now=NOW))
        assert actions["lane-a"] == "pause"
        assert actions["reservation-pool-ledger-mismatch"] == "pause"


def test_leases_renew_on_evidence_and_expire_into_asks(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    row = _reserve(pool, "lane-a", 300, op=1)
    assert pooladmission.expired_asks(pool, now=NOW) == ()
    unchanged = pooladmission.renew_lease(
        pool, row.reservation_id, evidence="cant-tell", now=NOW + 10
    )
    assert unchanged == row  # can't-tell renews nothing, deletes nothing
    renewed = pooladmission.renew_lease(
        pool, row.reservation_id, evidence="transcript-progress", now=NOW + 1800
    )
    assert renewed.lease is not None and row.lease is not None
    assert str(renewed.lease["expires_at"]) > str(row.lease["expires_at"])
    with pytest.raises(PoolError, match="lease evidence"):
        pooladmission.renew_lease(
            pool, row.reservation_id, evidence="heartbeat", now=NOW
        )
    asks = pooladmission.expired_asks(pool, now=NOW + 4 * 3600)
    assert len(asks) == 1 and "reservation-lease-expired" in asks[0]
    assert "lane-a 300" in asks[0] and "keep counting" in asks[0]
    # The bytes still count after expiry; nobody re-sells them.
    judged = pooladmission.decide(
        pool, pooladmission.load_pool_sidecars(pool), 501,
        free_bytes=100000, now=NOW + 4 * 3600,
    )
    assert not judged.ok


def test_raise_goes_through_admission(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    row = _reserve(pool, "lane-a", 300, op=1)
    raised = pooladmission.raise_reservation(
        pool, row.reservation_id, 500, operation_id=_op(7),
        free_bytes=100000, now=NOW,
    )
    assert raised.bytes == 500 and len(raised.raise_history) == 1
    assert pooladmission.raise_reservation(
        pool, row.reservation_id, 500, operation_id=_op(7),
        free_bytes=100000, now=NOW,
    ) == raised
    _reserve(pool, "lane-b", 100, op=2)
    with pytest.raises(PoolError, match="reservation-budget-exceeded"):
        pooladmission.raise_reservation(
            pool, row.reservation_id, 800, free_bytes=100000, now=NOW
        )
    with pytest.raises(PoolError, match="ceiling"):
        pooladmission.raise_reservation(
            pool, row.reservation_id, 801, free_bytes=100000, now=NOW
        )
    with pytest.raises(PoolError, match="isn't above"):
        pooladmission.raise_reservation(
            pool, row.reservation_id, 500, free_bytes=100000, now=NOW
        )


def test_holder_clean_build_output_is_unprotected(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    output = tmp_path / "build-output"
    output.mkdir()
    _reserve(
        pool, "build-output", 800, op=1, kind="cache",
        owner=_owner(kind="cache", identity="cache-example", slot=None),
        purpose="#200 build-output", allocation_path=output,
        reclaimable_build_output=True,
    )
    sidecars = pooladmission.load_pool_sidecars(pool)
    judged = pooladmission.decide(pool, sidecars, 800, free_bytes=100000, now=NOW)
    # The row shows as reclaimable and protects nothing, so the whole
    # sellable budget is still there for work that needs it.
    assert judged.ok, judged.refusals
    assert judged.encumbrances["reclaimable_build_output"] == 800
    assert judged.committed_bytes == 200
    status = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert status["reclaimable_bytes"] == 800
    # The live floor still catches the physical bytes, though.
    floored = pooladmission.decide(pool, sidecars, 800, free_bytes=800, now=NOW)
    assert any("reservation-host-floor" in text for text in floored.refusals)
    # No ask ever stands in the way, expired or not.
    assert pooladmission.expired_asks(pool, now=NOW + 30 * DAY) == ()
    dry = pooladmission.reconcile(pool, now=NOW)
    assert _actions(dry) == {"build-output": "free"}
    assert dry[0]["applied"] is False
    applied = pooladmission.reconcile(pool, apply=True, now=NOW)
    assert applied[0]["applied"] is True
    assert pooladmission.load_pool_sidecars(pool) == ()
    assert pooladmission.reconcile(pool, apply=True, now=NOW) == []


def test_migration_rehearsal_drains_to_empty(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    paths = {}
    rows = {}
    legacy = (("lane-old-a", 600), ("lane-old-b", 300))
    for index, (name, measured) in enumerate(legacy):
        paths[name] = tmp_path / name
        paths[name].mkdir()
        rows[name] = pooladmission.record_grandfathered(
            pool, name=name, measured_bytes=measured, headroom_bytes=100,
            owner=_owner(slot=name), purpose="#90 legacy-lane",
            operation_id=_op(10 + index), allocation_path=paths[name], now=NOW,
        )
    # Ceilings nobody backed aren't counted, and the measured truth
    # can still be over budget: 200 fixed + 700 + 400 against 1000.
    status = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert status["committed_bytes"] == 1300
    assert len(str(status["grandfathered"])) > 0
    assert any(
        "reservation-budget-exceeded" in text for text in _problems(status)
    )
    with pytest.raises(PoolError, match="reservation-budget-exceeded"):
        _reserve(pool, "lane-new", 1, op=3)
    with pytest.raises(PoolError) as caught:
        pooladmission.raise_reservation(
            pool, rows["lane-old-a"].reservation_id, 701,
            free_bytes=100000, now=NOW,
        )
    message = str(caught.value)
    assert "reservation-grandfathered-growth" in message
    assert "migrate the lane to a backed pool" in message
    assert "cleanup, rescue and removal stay ungated" in message
    # Cleanup admits nothing, so it works at zero free: ordinary
    # removal takes the allocations, reconcile frees the rows, and a
    # second reconcile has nothing left to do.
    for path in paths.values():
        path.rmdir()
    dry = pooladmission.reconcile(pool, now=NOW)
    assert set(_actions(dry).values()) == {"free"}
    assert len(pooladmission.load_pool_sidecars(pool)) == 2
    pooladmission.reconcile(pool, apply=True, now=NOW)
    assert pooladmission.load_pool_sidecars(pool) == ()
    assert pooladmission.reconcile(pool, apply=True, now=NOW) == []
    drained = pooladmission.pool_status(pool, now=NOW, free_bytes=100000)
    assert drained["ok"] is True and drained["largest_admissible_bytes"] == 800
    assert _reserve(pool, "lane-new", 800, op=3)


# --- crashes, races and bundles -------------------------------------------------

_CHILD = '''
import json, os, signal, sys, time
from pathlib import Path
from wrkslots import pooladmission, reservations

request = json.loads(sys.argv[1])
if request.get("die"):
    # Die inside the pool lock, in the instant after the durable
    # sidecar write and before reserve can return. That's the
    # narrowest window a fixture can reach without a torn-write
    # seam, and it doesn't claim the rename itself was interrupted.
    original = reservations.write_sidecar
    def write_then_die(control, sidecar):
        original(control, sidecar)
        print("OK", sidecar.reservation_id, flush=True)
        os.kill(os.getpid(), signal.SIGKILL)
    reservations.write_sidecar = write_then_die
go = request.get("go")
if go:
    # Say we're standing at the barrier first. The parent releases
    # nobody until both creators have, so the race can't pass by
    # running one child to completion before the other starts.
    Path(request["ready"]).touch()
    deadline = time.monotonic() + 180
    while not Path(go).exists():
        if time.monotonic() > deadline:
            raise SystemExit("the go file never appeared")
        time.sleep(0.001)
loaded = pooladmission.load_pool_file(request["pool_file"])
pool = loaded.pool(request["pool_id"])
try:
    row = pooladmission.reserve(
        pool, name=request["name"], nbytes=request["nbytes"], kind="lane",
        owner=pooladmission.owner_record(
            "lane", request["identity"], request["registry"],
            agent=request["agent"], slot=request["name"]),
        purpose=request["purpose"], operation_id=request["operation_id"],
        allocation_path=request.get("allocation_path"),
        now=request["now"], free_bytes=100000)
except pooladmission.PoolError as exc:
    print("REFUSED")
    print(exc)
    raise SystemExit(0)
print("OK", row.reservation_id, flush=True)
'''


def _wait_ready(children: list[subprocess.Popen[str]], ready: list[Path]) -> None:
    """Wait until every child stands at the barrier, or one dies."""

    deadline = time.monotonic() + 180
    while not all(path.exists() for path in ready):
        assert all(child.poll() is None for child in children), (
            "a creator exited before signalling ready"
        )
        assert time.monotonic() < deadline, "creators never signalled ready"
        time.sleep(0.001)


def _child(root: Path, **request: object) -> subprocess.Popen[str]:
    script = root / "child.py"
    if not script.exists():
        script.write_text(_CHILD, encoding="utf-8")
    fields: dict[str, object] = {
        "pool_file": str(root / "disk-pools.toml"), "pool_id": "slots",
        "name": "lane-a", "nbytes": 300, "identity": "agent-a@example",
        "registry": "registry-a", "agent": "agent-a",
        "purpose": "#123 example-work", "operation_id": _op(1), "now": NOW,
    }
    fields.update(request)
    environment = dict(os.environ)
    environment["PYTHONPATH"] = os.pathsep.join(
        item for item in (str(PY_ROOT), environment.get("PYTHONPATH", "")) if item
    )
    return subprocess.Popen(
        [sys.executable, str(script), json.dumps(fields)],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        env=environment,
    )


def _finish(child: subprocess.Popen[str]) -> tuple[int, str]:
    output, _ = child.communicate(timeout=180)
    return child.returncode, output


def test_killed_creator_bytes_count_retry_resumes_reconcile_frees(
    tmp_path: Path,
) -> None:
    pool = _pool(tmp_path)
    allocation = tmp_path / "lane-a"
    code, output = _finish(_child(
        tmp_path, die=True, allocation_path=str(allocation)
    ))
    # The creator died by SIGKILL inside the pool lock, just after
    # the durable sidecar write. This doesn't interrupt the rename
    # itself or a commit; it proves the counted-from-the-write half.
    assert code == -9, output
    reservation_id = output.split()[1]
    sidecars = pooladmission.load_pool_sidecars(pool)
    assert [item.reservation_id for item in sidecars] == [reservation_id]
    # Its bytes count from the sidecar write onward, dead or not.
    judged = pooladmission.decide(pool, sidecars, 501, free_bytes=100000, now=NOW)
    assert not judged.ok and judged.encumbrances["reserved"] == 300
    # A blind retry under the same operation resumes the same row
    # rather than selling the bytes twice.
    retried = _reserve(pool, "lane-a", 300, op=1, allocation_path=allocation)
    assert retried.reservation_id == reservation_id
    # A journal that knows the operation keeps recovery from freeing
    # it; abandonment becomes visible at expiry, then frees.
    late = NOW + 3600
    known = pooladmission.reconcile(
        pool, apply=True, now=late, known_operation_ids=frozenset({_op(1)})
    )
    assert _actions(known) == {"lane-a": "ask"}
    assert len(pooladmission.load_pool_sidecars(pool)) == 1
    freed = pooladmission.reconcile(pool, apply=True, now=late)
    assert _actions(freed) == {"lane-a": "free"}
    assert pooladmission.load_pool_sidecars(pool) == ()
    assert pooladmission.reconcile(pool, apply=True, now=late) == []


def test_a_retry_after_expiry_renews_past_a_stale_reconcile_scan(
    tmp_path: Path,
) -> None:
    # The scan, the retry and the apply, in that order. Reconcile
    # freezes what its journal scan knew before it applies any pool,
    # so a scan that ran before this journal existed knows nothing
    # about it; the retry's renewal is what keeps the apply from
    # freeing a journaled create's row underneath recovery.
    pool = _pool(tmp_path)
    allocation = tmp_path / "lane-a"
    row = _reserve(pool, "lane-a", 300, op=1, allocation_path=allocation)
    known: frozenset[str] = frozenset()  # the scan: no journal stands yet
    later = NOW + 7200  # the 3600-second lease has run out
    resumed = _reserve(
        pool, "lane-a", 300, op=1, allocation_path=allocation, now=later
    )
    assert resumed.reservation_id == row.reservation_id
    assert resumed.lease != row.lease
    assert resumed.lease == {"expires_at": "2027-01-01T03:00:00+00:00",
                             "renewal": "evidence"}
    # The create journals the row now, and the stale scan applies.
    entries = pooladmission.reconcile(
        pool, apply=True, now=later, known_operation_ids=known
    )
    assert _actions(entries) == {"lane-a": "keep"}
    assert [item.reservation_id for item in
            pooladmission.load_pool_sidecars(pool)] == [row.reservation_id]
    # Abandonment still ends the same way once the renewed lease
    # runs out with no journal and no allocation behind it.
    freed = pooladmission.reconcile(pool, apply=True, now=later + 3600)
    assert _actions(freed) == {"lane-a": "free"}
    # A retry asking for a shorter lease never shortens what the
    # row already holds.
    fresh = _reserve(pool, "lane-b", 100, op=2)
    short = _reserve(pool, "lane-b", 100, op=2, now=NOW + 60,
                     lease_seconds=60)
    assert short.lease == fresh.lease


def test_concurrent_creators_racing_last_bytes(tmp_path: Path) -> None:
    pool = _pool(tmp_path)
    go = tmp_path / "go"
    ready = [tmp_path / "ready-a", tmp_path / "ready-b"]
    creators = [
        _child(tmp_path, go=str(go), ready=str(ready[0]), name="lane-a",
               nbytes=800, operation_id=_op(1)),
        _child(
            tmp_path, go=str(go), ready=str(ready[1]), name="lane-b",
            nbytes=800, operation_id=_op(2), identity="agent-b@example",
            registry="registry-b", agent="agent-b",
            purpose="#124 other-work",
        ),
    ]
    _wait_ready(creators, ready)
    go.touch()
    results = [_finish(child) for child in creators]
    winners = [text for _code, text in results if text.startswith("OK ")]
    refusals = [text for _code, text in results if text.startswith("REFUSED")]
    assert len(winners) == 1 and len(refusals) == 1, results
    standing = pooladmission.load_pool_sidecars(pool)
    assert len(standing) == 1 and standing[0].bytes == 800
    # One sidecar, and one refusal that names the winner.
    assert "reservation-budget-exceeded" in refusals[0]
    assert f"{standing[0].name} 800" in refusals[0]


def _request(
    pool: Pool, name: str, nbytes: int, **over: object
) -> pooladmission.PoolRequest:
    fields: dict[str, object] = {
        "pool": pool, "name": name, "nbytes": nbytes, "kind": "lane",
        "owner": _owner(slot=name), "purpose": "#123 example-work",
        "free_bytes": 100000,
    }
    fields.update(over)
    return pooladmission.PoolRequest(**fields)  # type: ignore[arg-type]


def test_bundle_rollback_and_crash_completion(tmp_path: Path) -> None:
    loaded = _load(
        tmp_path,
        _pool_toml(tmp_path, id="a-slots"),
        _pool_toml(tmp_path, id="b-cache", project_roots=[], gate_roots=[]),
    )
    slots, cache = loaded.pools
    # Requests arrive in one order and locks go in canonical pool-id
    # order anyway; the sidecars come back as they were asked for.
    _reserve(cache, "cache-full", 800, op=9,
             allocation_path=tmp_path / "cache-full")
    with pytest.raises(PoolError, match="reservation-budget-exceeded"):
        pooladmission.reserve_bundle(
            [_request(cache, "cache-a", 100), _request(slots, "lane-a", 300)],
            operation_id=_op(1), now=NOW,
        )
    # The slot row this attempt created rolled back, since no
    # allocation existed yet, and the full cache kept its holder.
    assert pooladmission.load_pool_sidecars(slots) == ()
    assert [item.name for item in pooladmission.load_pool_sidecars(cache)] == [
        "cache-full"
    ]
    # A creator that dies between the two pools leaves half a bundle
    # counted; the same operation completes it on retry.
    code, output = _finish(_child(
        tmp_path, pool_id="a-slots", die=True, name="lane-a", nbytes=300
    ))
    assert code == -9, output
    stranded = pooladmission.load_pool_sidecars(slots)
    assert len(stranded) == 1 and stranded[0].operation_id == _op(1)
    # The cache is still full, so completing the bundle needs room:
    # its holder finishes through ordinary pending-delete and a
    # proven release first.
    holder = pooladmission.load_pool_sidecars(cache)[0]
    pooladmission.mark_pending_delete(cache, holder.reservation_id)
    assert _actions(pooladmission.reconcile(cache, apply=True, now=NOW)) == {
        "cache-full": "free"
    }
    rows = pooladmission.reserve_bundle(
        [_request(cache, "cache-a", 100), _request(slots, "lane-a", 300)],
        operation_id=_op(1), now=NOW,
    )
    assert [item.name for item in rows] == ["cache-a", "lane-a"]
    assert rows[1].reservation_id == stranded[0].reservation_id
    assert {item.operation_id for item in rows} == {_op(1)}
    with pytest.raises(PoolError, match="more than once"):
        pooladmission.reserve_bundle(
            [_request(slots, "lane-x", 1), _request(slots, "lane-y", 1)],
            operation_id=_op(4), now=NOW,
        )


# --- backed evidence -------------------------------------------------------------

TOP = Qgroup(0, 5, referenced=10, exclusive=10, limit=None)


def _evidence(
    qgroups: list[Qgroup],
    subvolumes: list[Subvolume],
    *,
    problems: tuple[str, ...] = (),
    allocated: int = 1000,
    identity: str | None = "image-example",
) -> BackedEvidence:
    return BackedEvidence(
        tuple(qgroups), tuple(subvolumes), problems, allocated, identity
    )


def test_backed_evidence_pauses_by_name(tmp_path: Path) -> None:
    pool = _pool(tmp_path, id="image", kind="backed", ceiling_bytes=1000)
    # No evidence isn't an empty image, and a status line says which
    # class this is without claiming the bytes exist.
    missing = pooladmission.decide(pool, (), 100, now=NOW)
    assert any(
        "reservation-backed-evidence-unavailable" in text
        for text in missing.refusals
    )
    assert missing.largest_admissible_bytes == 0
    status = pooladmission.pool_status(pool, now=NOW)
    assert status["kind"] == "backed" and status["ok"] is False
    assert any("evidence-unavailable" in text for text in _problems(status))
    with pytest.raises(PoolError, match="evidence-unavailable"):
        _reserve(pool, "lane-a", 100, op=1, free_bytes=None)
    # Allocated bytes that don't cover the budget pause admission,
    # since a host write could then fail outside the image.
    thin = pooladmission.decide(
        pool, (), 100, backed_evidence=_evidence([TOP], [], allocated=999),
        now=NOW,
    )
    assert any("reservation-image-underallocated" in t for t in thin.refusals)
    # The substrate's hazards, through the pool: an unnamed subvolume,
    # a nested one above zero, and an uncapped qgroup all count and
    # pause, while a stale-zero qgroup counts zero.
    unnamed = pooladmission.decide(
        pool, (), 0,
        backed_evidence=_evidence(
            [TOP, Qgroup(0, 256, 20, 20, 200)], [Subvolume("snapshot", 256)]
        ),
        now=NOW,
    )
    assert unnamed.encumbrances["unnamed"] == 200
    assert unnamed.encumbrances["top_level"] == 10
    assert any("unexpected-subvolume" in text for text in unnamed.refusals)
    nested = pooladmission.decide(
        pool, (), 0,
        backed_evidence=_evidence([TOP, Qgroup(0, 257, 50, 50, None)], []),
        now=NOW,
    )
    assert nested.encumbrances["unnamed"] == 50
    assert any("nested subvolume" in text for text in nested.refusals)
    assert any("qgroup-uncapped" in text for text in nested.refusals)
    assert pooladmission.decide(
        pool, (), 790,
        backed_evidence=_evidence([TOP, Qgroup(0, 261, 0, 0, 128)], []),
        now=NOW,
    ).ok  # 200 fixed + 10 top-level + 790 == 1000, stale-zero aside
    report = pooladmission.reconcile(
        pool, apply=True, now=NOW,
        backed_evidence=_evidence([TOP, Qgroup(0, 257, 50, 50, None)], []),
    )
    assert report[0]["action"] == "pause" and report[0]["bytes"] == 50
    assert "never deletes unattributed" in str(report[0]["reason"])


def test_backed_lifecycle_commit_pending_and_return(tmp_path: Path) -> None:
    pool = _pool(tmp_path, id="image", kind="backed", ceiling_bytes=1000)
    empty = _evidence([TOP], [])
    row = _reserve(pool, "lane-a", 300, op=1, free_bytes=None,
                   backed_evidence=empty)
    assert row.backing == {"class": "backed", "image_identity": "image-example"}
    # An uncapped subvolume for a named row pauses through the substrate.
    uncapped = pooladmission.decide(
        pool, pooladmission.load_pool_sidecars(pool), 0,
        backed_evidence=_evidence(
            [TOP, Qgroup(0, 256, 20, 20, None)], [Subvolume("lane-a", 256)]
        ),
        now=NOW,
    )
    assert any("qgroup-uncapped" in text for text in uncapped.refusals)
    # Commit wants the whole proof, and a wrong limit leaves the row
    # reserved and counting.
    with pytest.raises(PoolError, match="level-0 limit"):
        pooladmission.commit(
            pool, row.reservation_id, now=NOW,
            backed_evidence=_evidence(
                [TOP, Qgroup(0, 256, 20, 20, 301)], [Subvolume("lane-a", 256)]
            ),
        )
    live_evidence = _evidence(
        [TOP, Qgroup(0, 256, 20, 20, 300)], [Subvolume("lane-a", 256)]
    )
    live = pooladmission.commit(
        pool, row.reservation_id, backed_evidence=live_evidence, now=NOW
    )
    assert live.state == "live" and live.subvolume_id == 256
    judged = pooladmission.decide(
        pool, pooladmission.load_pool_sidecars(pool), 490,
        backed_evidence=live_evidence, now=NOW,
    )
    assert judged.ok and judged.encumbrances["live"] == 300
    with pytest.raises(PoolError) as caught:
        _reserve(pool, "lane-b", 491, op=2, free_bytes=None,
                 backed_evidence=live_evidence)
    first = str(caught.value).splitlines()[0]
    assert "(backed)" in first and "ledger-only" not in first
    assert "no override reaches past proven backing" in str(caught.value)
    with pytest.raises(PoolError, match="can't manufacture"):
        _reserve(pool, "lane-b", 10, op=2, free_bytes=None,
                 backed_evidence=live_evidence, override_disk_floor=True)
    # A live row whose subvolume vanished pauses in recovery; only a
    # recorded teardown plus a returned qgroup frees the bytes.
    actions = _actions(pooladmission.reconcile(
        pool, apply=True, now=NOW, backed_evidence=empty
    ))
    assert actions["lane-a"] == "pause"
    assert actions["reservation-unexpected-subvolume"] == "pause"
    pooladmission.mark_pending_delete(pool, row.reservation_id)
    lagging = _evidence([TOP, Qgroup(0, 256, 90, 90, 300)], [])
    with pytest.raises(PoolError, match="pending-return"):
        pooladmission.release(
            pool, row.reservation_id, proof="qgroup-returned",
            backed_evidence=lagging,
        )
    assert _actions(pooladmission.reconcile(
        pool, now=NOW, backed_evidence=lagging
    ))["lane-a"] == "keep"
    returned = _evidence([TOP, Qgroup(0, 256, 0, 0, 300)], [])
    pooladmission.release(
        pool, row.reservation_id, proof="qgroup-returned",
        backed_evidence=returned,
    )
    assert pooladmission.load_pool_sidecars(pool) == ()


def test_backed_evidence_must_describe_the_rows_own_image(
    tmp_path: Path,
) -> None:
    pool = _pool(tmp_path, id="image", kind="backed", ceiling_bytes=1000)
    row = _reserve(pool, "lane-a", 300, op=1, free_bytes=None,
                   backed_evidence=_evidence([TOP], []))
    standing = [Subvolume("lane-a", 256)]
    qgroups = [TOP, Qgroup(0, 256, 20, 20, 300)]
    # Another image's sysfs reads exactly like this row standing, or
    # like its qgroup coming back. Neither proves a thing here.
    for identity, code in (
        ("image-other", "reservation-image-identity-mismatch"),
        (None, "reservation-backed-evidence-unavailable"),
    ):
        with pytest.raises(PoolError, match=code):
            pooladmission.commit(
                pool, row.reservation_id, now=NOW,
                backed_evidence=_evidence(qgroups, standing, identity=identity),
            )
    assert pooladmission.load_pool_sidecars(pool)[0].state == "reserved"
    pooladmission.commit(
        pool, row.reservation_id, now=NOW,
        backed_evidence=_evidence(qgroups, standing),
    )
    pooladmission.mark_pending_delete(pool, row.reservation_id)
    for identity, code in (
        ("image-other", "reservation-image-identity-mismatch"),
        (None, "reservation-backed-evidence-unavailable"),
    ):
        empty_other = _evidence([TOP], [], identity=identity)
        with pytest.raises(PoolError, match=code):
            pooladmission.release(
                pool, row.reservation_id, proof="qgroup-returned",
                backed_evidence=empty_other,
            )
        actions = _actions(pooladmission.reconcile(
            pool, apply=True, now=NOW, backed_evidence=empty_other
        ))
        assert actions["lane-a"] == "pause"
        assert actions[code] == "pause"
        assert len(pooladmission.load_pool_sidecars(pool)) == 1


def test_reconcile_names_a_broken_image_with_no_rows(tmp_path: Path) -> None:
    pool = _pool(tmp_path, id="image", kind="backed", ceiling_bytes=1000)
    # No top-level qgroup and no sidecars used to report clean.
    report = pooladmission.reconcile(
        pool, apply=True, now=NOW, backed_evidence=_evidence([], [])
    )
    assert _actions(report) == {"reservation-qgroup-unreadable": "pause"}
    # An uncapped named subvolume pauses beside its row, which
    # recovery keeps rather than freeing on broken evidence.
    _reserve(pool, "lane-a", 300, op=1, free_bytes=None,
             backed_evidence=_evidence([TOP], []))
    report = pooladmission.reconcile(
        pool, apply=True, now=NOW,
        backed_evidence=_evidence(
            [TOP, Qgroup(0, 256, 20, 20, None)], [Subvolume("lane-a", 256)]
        ),
    )
    actions = _actions(report)
    assert actions["reservation-qgroup-uncapped"] == "pause"
    assert len(pooladmission.load_pool_sidecars(pool)) == 1
    # A backed pool nobody gathered evidence for isn't clean either.
    assert _actions(pooladmission.reconcile(pool, now=NOW))[
        "reservation-backed-evidence-unavailable"
    ] == "pause"


# --- filesystem edges -----------------------------------------------------------


def test_pool_path_absence_and_free_path_typo(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("DISK_POOLS_CONFIG", "relative/../pools.toml")
    assert pooladmission.pool_file_path() == tmp_path / "pools.toml"
    assert pooladmission.pool_file_path("other.toml").is_absolute()
    # ENOENT and ENOTDIR both prove no file can stand there.
    blocker = tmp_path / "blocker"
    blocker.write_text("x", encoding="utf-8")
    assert pooladmission.load_pool_file(blocker / "pools.toml") is None
    if os.geteuid() != 0:
        hidden = tmp_path / "hidden"
        hidden.mkdir()
        (hidden / "pools.toml").write_text("version = 1\npools = []\n",
                                           encoding="utf-8")
        hidden.chmod(0o000)
        try:
            # EACCES proves no such thing: the file may well stand
            # there, and running inert over it drops the budget.
            with pytest.raises(PoolError, match="disk-pool-file-malformed"):
                pooladmission.load_pool_file(hidden / "pools.toml")
        finally:
            hidden.chmod(0o755)
    # A free_path typo refuses instead of measuring the parent disk.
    pool = _pool(tmp_path, free_path=str(tmp_path / "no-such-filesystem"))
    with pytest.raises(PoolError) as caught:
        _reserve(pool, "lane-a", 100, op=1, free_bytes=None)
    assert "reservation-host-floor-unavailable" in str(caught.value)
    assert "wrong filesystem" in str(caught.value)
    status = pooladmission.pool_status(pool, now=NOW)
    assert status["ok"] is False
    assert any("host-floor-unavailable" in text for text in _problems(status))


def test_sidecar_writes_and_grandfathering_fail_by_name(tmp_path: Path) -> None:
    blocker = tmp_path / "blocker"
    blocker.write_text("x", encoding="utf-8")
    row = Sidecar(
        reservation_id="a" * 32, name="lane-a", kind="lane",
        incarnation_id="b" * 32, operation_id="c" * 32, bytes=300,
        state="reserved", created_at="2027-01-01T00:00:00+00:00",
    )
    # A control directory that won't take writes is the host-full
    # shape: a named refusal, not a traceback.
    with pytest.raises(
        reservations.ReservationError, match="reservation-sidecar-write-failed"
    ):
        reservations.write_sidecar(blocker / "control", row)
    with pytest.raises(
        reservations.ReservationError, match="reservation-admission-lock-unavailable"
    ):
        with reservations.admission_lock(blocker / "control"):
            pass
    with pytest.raises(
        reservations.ReservationError, match="reservation-sidecar-write-failed"
    ):
        reservations.remove_sidecar(tmp_path / "empty", "a" * 32)
    pool = _pool(tmp_path)
    with pytest.raises(PoolError, match="reservation-allocation-unproven"):
        pooladmission.record_grandfathered(
            pool, name="lane-old", measured_bytes=250, headroom_bytes=50,
            owner=_owner(slot="lane-old"), purpose="#90 legacy-lane",
            operation_id=_op(1), allocation_path=tmp_path / "gone", now=NOW,
        )
    assert pooladmission.load_pool_sidecars(pool) == ()


def test_a_held_flock_refuses_busy_under_a_short_timeout(
    tmp_path: Path,
) -> None:
    pool = _pool(tmp_path)
    gate = _reserve(
        pool, "gate-1", 100, op=1, kind="gate",
        owner=_owner(kind="gate", identity="run-1", agent=None, slot=None,
                     run_id="run-1"),
        purpose="gate shared run run-1",
    )
    # The held flock is the whole condition, and a zero timeout tries
    # it once, so nothing here measures how fast a hot machine is.
    # Each call is the real verb rather than a probe in front of it,
    # which is what leaves the gate no race to lose.
    with reservations.admission_lock(pool.control_dir):
        with pytest.raises(PoolError, match="reservation-admission-lock-busy"):
            _reserve(pool, "lane-a", 100, op=2, lock_timeout=0)
        with pytest.raises(PoolError, match="reservation-admission-lock-busy"):
            pooladmission.commit(
                pool, gate.reservation_id, now=NOW, proof="gate-run",
                lock_timeout=0,
            )
        with pytest.raises(PoolError, match="reservation-admission-lock-busy"):
            pooladmission.release(
                pool, gate.reservation_id, proof="run-finished",
                lock_timeout=0,
            )
        with pytest.raises(PoolError, match="reservation-admission-lock-busy"):
            pooladmission.reconcile(pool, apply=True, now=NOW, lock_timeout=0)
        # Reading never needed the flock, and the busy calls sold
        # nothing and moved nothing.
        assert _actions(pooladmission.reconcile(pool, now=NOW)) == {
            "gate-1": "keep"
        }
        standing = pooladmission.load_pool_sidecars(pool)
        assert [(row.name, row.state) for row in standing] == [
            ("gate-1", "reserved")
        ]
    # Once the flock goes, the same calls work, and the default
    # they're measured against is still the substrate's own wait.
    assert pooladmission.commit(
        pool, gate.reservation_id, now=NOW, proof="gate-run", lock_timeout=0
    ).state == "live"
    pooladmission.release(pool, gate.reservation_id, proof="run-finished")
    for timeout in (-1.0, float("inf"), float("nan")):
        with pytest.raises(
            PoolError, match="reservation-admission-lock-unavailable"
        ):
            _reserve(pool, "lane-a", 100, op=2, lock_timeout=timeout)
