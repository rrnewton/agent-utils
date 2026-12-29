"""Differential: wrkslotsd parse-journal against `_validate_journal_shape`.

#562 rust-primary-wrkslots slice 7. Fixture projects carry one recovery
journal; the Python shape validator (which inspects no journal targets)
and the Rust command must agree, including refusal messages. The shape
validator returns nothing, so the expected output is the journal as stored.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import cast

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]
SHA = "a" * 40
DIGEST = "b" * 64


def _root(tmp_path: Path) -> Path:
    root = tmp_path / "project"
    (root / "worktrees").mkdir(parents=True)
    (root / "live.py").write_text("# probe\n")
    (root / ".wrkslots.yml").write_text(
        "schema: 2\n"
        "machine: node-a\n"
        "worktrees_dir: worktrees\n"
        "default_remote: origin\n"
        "default_landed_ref: refs/remotes/origin/main\n"
        "heartbeat_ttl_seconds: 60\n"
        "liveness_command: live.py\n"
    )
    return root


def _identity(pid: int) -> dict[str, object]:
    return {
        "pid": pid,
        "start_ticks": 1000 + pid,
        "boot_id": "boot-1",
        "host_id": "host-1",
        "cgroup_path": "/user.slice/session.scope",
    }


def _record(slot: str, agent: str) -> dict[str, object]:
    return {
        "slot": slot,
        "agent": agent,
        "task": "do work",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": _identity(123),
        "coordinator_lease": _identity(456),
        "coordinator_recovery_note": None,
        "handoff": None,
        "checkouts": [
            {
                "name": "repo",
                "path": f"worktrees/{slot}/repo",
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": SHA,
                "remote": "origin",
                "remote_url_sha256": DIGEST,
                "landed_ref": "refs/remotes/origin/main",
                "head": SHA,
                "containing_remote_refs": ["refs/remotes/origin/main"],
                "vcs": "git",
            }
        ],
    }


def _create_journal() -> dict[str, object]:
    return {
        "schema": 2,
        "kind": "create",
        "machine": "node-a",
        "slot": "slot-a",
        "agent": "agent-a",
        "task": "do work",
        "purpose": "testing",
        "created_at": "2026-10-26T00:00:00Z",
        "heartbeat_at": "2026-10-26T01:00:00Z",
        "heartbeat_ttl_seconds": 60,
        "owner": _identity(123),
        "coordinator_lease": _identity(456),
        "planned": [
            {
                "name": "repo",
                "destination": "worktrees/slot-a/repo",
                "repository": "../upstream-repo",
                "branch": "suite/work",
                "start_point": SHA,
                "remote": "origin",
                "remote_url_sha256": DIGEST,
                "landed_ref": "refs/remotes/origin/main",
            }
        ],
        "created": [],
    }


def _finish_journal() -> dict[str, object]:
    return {
        "schema": 2,
        "kind": "finish",
        "machine": "node-a",
        "slot": "slot-a",
        "mode": "remove",
        "actor": "coordinator",
        "finished_at": "2026-10-26T02:00:00Z",
        "archive_id": "node-a:slot-a:1:2026-10-26T02:00:00Z",
        "phase": "prepared",
        "fenced": "yes",
        "removed": [],
        "record": _record("slot-a", "agent-a"),
    }


def _import_journal() -> dict[str, object]:
    return {
        "schema": 2,
        "kind": "import-existing",
        "machine": "node-a",
        "slot": "slot-a",
        "record": _record("slot-a", "agent-a"),
    }


def _legacy_journal() -> dict[str, object]:
    return {
        "schema": 2,
        "kind": "legacy-validate-remove",
        "machine": "node-a",
        "slot": "slot-a",
        "phase": "prepared",
        "checkout": "worktrees/validate/slot-a/repo",
        "repository": "../upstream-repo",
        "completed_record": "record",
        "completed_record_sha256": DIGEST,
        "head": SHA,
        "actor": _identity(789),
        "coordinator_authorized": True,
    }


FENCED_TOKEN = "c" * 32


def _ownerless_journal(root: Path, with_exclusion: bool) -> dict[str, object]:
    raw_fenced = f"worktrees/validate/.slot-a.ownerless-validate.{FENCED_TOKEN}"
    journal: dict[str, object] = {
        "schema": 2,
        "kind": "ownerless-validate-remove",
        "machine": "node-a",
        "slot": "slot-a",
        "phase": "prepared",
        "fenced": raw_fenced,
        "authorization": {
            "target_kind": "checkout",
            "path": "worktrees/validate/slot-a",
            "identity": [1, 2, 3],
            "actor": _identity(789),
            "evidence": {},
            "no_authored_work": True,
            "no_live_use": True,
            "repository": None,
            "head": None,
            "remote_url_sha256": None,
            "parent_identity": None,
        },
    }
    if with_exclusion:
        config = wrkslots_cli._load_config(str(root), None)
        guard_name = wrkslots_cli._ownerless_validation_exclusion_name(
            config, config.root / raw_fenced
        )
        journal["exclusion"] = {
            "schema": 1,
            "phase": "guard-created",
            "root": "/data/misc",
            "root_identity": [1, 2, 3],
            "guard": f"/data/misc/{guard_name}",
            "guard_identity": [4, 5, 6],
            "source_alias": "/data/misc/alias-source",
            "payload_identity": [1, 2],
        }
    return journal


def _write(root: Path, name: str, payload: dict[str, object]) -> Path:
    path = root / "worktrees" / name
    path.write_text(json.dumps(payload))
    return path


def _expected(root: Path, path: Path) -> dict[str, object]:
    config = wrkslots_cli._load_config(str(root), None)
    raw = json.loads(path.read_text())
    wrkslots_cli._validate_journal_shape(config, path, raw)
    return cast(dict[str, object], raw)


def _rust(root: Path, name: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), "parse-journal", "--root", str(root), "--name", name],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


@pytest.mark.parametrize(
    ("name", "payload"),
    [
        ("CREATE.6.node-a.6.slot-a.journal", _create_journal()),
        ("ACTIVE.node-a.journal", _import_journal()),
        ("ACTIVE.node-a.journal", _finish_journal()),
        ("ACTIVE.node-a.journal", _legacy_journal()),
    ],
)
def test_parse_journal_matches_python(
    tmp_path: Path, name: str, payload: dict[str, object]
) -> None:
    root = _root(tmp_path)
    path = _write(root, name, payload)
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


def _absent_journal() -> dict[str, object]:
    record = _record("slot-a", "agent-a")
    record["slot_type"] = "validate"
    record_obj = wrkslots_cli._record_from_obj(record, "fixture record")
    row = wrkslots_cli.AbsentValidateRow(
        machine="node-a",
        slot="slot-a",
        generation=1,
        record_sha256=wrkslots_cli._record_sha256(record_obj),
    )
    return {
        "schema": 2,
        "kind": "recover-absent-validate-rows",
        "machine": "node-a",
        "host_id": "host-1",
        "slot": "absent-validate-rows",
        "input_sha256": DIGEST,
        "cursor": 0,
        "actor": _identity(789),
        "items": [
            {
                "input": {
                    "machine": "node-a",
                    "slot": "slot-a",
                    "generation": 1,
                    "record_sha256": row.record_sha256,
                },
                "record": record,
                "archive_entry": wrkslots_cli._absent_validate_archive_entry(
                    record_obj, row, "2026-10-26T02:00:00Z"
                ),
            }
        ],
    }


def test_parse_journal_absent_rows_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _absent_journal())
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize(
    ("mutate", "fragment"),
    [
        ("cursor", "cursor exceeds its item count"),
        ("archive", "differs from its exact input row"),
        ("agent", "is not a validation row"),
    ],
)
def test_parse_journal_absent_rows_refusals(tmp_path: Path, mutate: str, fragment: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _absent_journal()
    if mutate == "cursor":
        journal["cursor"] = 5
    elif mutate == "archive":
        items = journal["items"]
        assert isinstance(items, list) and isinstance(items[0], dict)
        entry = items[0]["archive_entry"]
        assert isinstance(entry, dict)
        entry["continuation"] = "tampered"
    else:
        items = journal["items"]
        assert isinstance(items, list) and isinstance(items[0], dict)
        record = items[0]["record"]
        assert isinstance(record, dict)
        record["slot_type"] = "agent"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


def _ownerless_agent_journal(
    root: Path, present: bool, *, stable: bool = False
) -> dict[str, object]:
    (root.parent / "upstream-repo").mkdir(exist_ok=True)
    identity: list[object] = [1, 2, 3, "00ff"] if stable else [1, 2, 3]
    if present:
        target = root / "worktrees" / "slot-a"
        target.mkdir(exist_ok=True)
        config = wrkslots_cli._load_config(str(root), None)
        # Since #1374 new journals record (dev, ino, file-handle type, file
        # handle); older ones (dev, ino, namespace-local mount ID).
        identity = list(
            wrkslots_cli._stable_directory_identity(target, "ownerless agent worktree")
            if stable
            else wrkslots_cli._open_directory_identity(target, "ownerless agent worktree")
        )
    return {
        "schema": 2,
        "kind": "ownerless-agent-remove",
        "machine": "node-a",
        "slot": "slot-a",
        "phase": "prepared",
        "fenced": f"worktrees/.slot-a.ownerless-agent.{'c' * 32}",
        "authorization": {
            "path": "worktrees/slot-a",
            "identity": identity,
            "actor": _identity(789),
            "repository": "../upstream-repo",
            "head": SHA,
            "branch": None,
            "remote": "origin",
            "remote_url_sha256": DIGEST,
            "handoff_sha256": None,
            "recorded_at": "2026-10-26T02:00:00Z",
        },
        "salvage": [],
    }


@pytest.mark.parametrize("stable", [False, True])
@pytest.mark.parametrize("present", [False, True])
def test_parse_journal_ownerless_agent_matches_python(
    tmp_path: Path, present: bool, stable: bool
) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _ownerless_agent_journal(root, present, stable=stable))
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


def test_parse_journal_ownerless_agent_ignores_a_foreign_mount_id(tmp_path: Path) -> None:
    """#1374: a legacy identity's mount ID is namespace-local; validation compares dev+ino."""

    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _ownerless_agent_journal(root, present=True)
    authorization = journal["authorization"]
    assert isinstance(authorization, dict)
    identity = authorization["identity"]
    assert isinstance(identity, list)
    authorization["identity"] = [identity[0], identity[1], identity[2] + 5000]
    path = _write(root, name, journal)
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize(
    "mutate", ["both", "identity", "stable-inode", "handle", "five", "handle-type"]
)
def test_parse_journal_ownerless_agent_refusals(tmp_path: Path, mutate: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _ownerless_agent_journal(root, present=True, stable=mutate == "stable-inode")
    authorization = journal["authorization"]
    assert isinstance(authorization, dict)
    if mutate == "both":
        (root / "worktrees" / f".slot-a.ownerless-agent.{'c' * 32}").mkdir()
        fragment = "canonical and fenced ownerless agent paths both exist"
    elif mutate == "identity":
        authorization["identity"] = [9, 9, 9]
        fragment = "ownerless agent worktree identity changed; preserve it"
    elif mutate == "stable-inode":
        identity = authorization["identity"]
        assert isinstance(identity, list)
        authorization["identity"] = [identity[0], identity[1] + 1, *identity[2:]]
        fragment = "ownerless agent worktree identity changed; preserve it"
    elif mutate == "handle":
        authorization["identity"] = [1, 2, 3, "00FF"]
        fragment = "file handle must be bounded lowercase hexadecimal bytes"
    elif mutate == "five":
        authorization["identity"] = [1, 2, 3, "00", 5]
        fragment = "ownerless agent directory identity must have three or four fields"
    else:
        authorization["identity"] = [1, 2, -1, "00ff"]
        fragment = "ownerless agent directory identity must be an integer >= 0"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


def _ownerless_clone_journal(root: Path, present: bool) -> dict[str, object]:
    identity: list[int] = [1, 2, 3]
    if present:
        target = root / "worktrees" / "slot-a"
        target.mkdir(exist_ok=True)
        identity = list(wrkslots_cli._open_directory_identity(target, "ownerless clone"))
    return {
        "schema": 2,
        "kind": "ownerless-clone-remove",
        "machine": "node-a",
        "slot": "slot-a",
        "phase": "prepared",
        "fenced": f"worktrees/.slot-a.ownerless-clone.{'c' * 32}",
        "authorization": {
            "path": "worktrees/slot-a",
            "identity": identity,
            "actor": _identity(789),
            "remote_urls": {"origin": "https://example.invalid/repo.git"},
            "inventory_sha256": DIGEST,
            "handoff_sha256s": [],
            "discard_ignored": False,
            "recorded_at": "2026-10-26T02:00:00Z",
        },
        "rescue": [],
        "record": None,
    }


@pytest.mark.parametrize("present", [False, True])
def test_parse_journal_ownerless_clone_matches_python(tmp_path: Path, present: bool) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _ownerless_clone_journal(root, present))
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize("mutate", ["both", "digest"])
def test_parse_journal_ownerless_clone_refusals(tmp_path: Path, mutate: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _ownerless_clone_journal(root, present=True)
    if mutate == "both":
        (root / "worktrees" / f".slot-a.ownerless-clone.{'c' * 32}").mkdir()
        fragment = "canonical and fenced ownerless clone paths both exist"
    else:
        authorization = journal["authorization"]
        assert isinstance(authorization, dict)
        authorization["inventory_sha256"] = "zz"
        fragment = "ownerless clone digests are invalid"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


def _ownerless_cache_journal() -> dict[str, object]:
    return {
        "schema": 2,
        "kind": "ownerless-agent-cache-relocate",
        "machine": "node-a",
        "host_id": wrkslots_cli._host_id(),
        "slot": "ignored",
        "phase": "prepared",
        "source": "worktrees/ignored",
        "destination": "ignored/validate/cache/wrkslots-agent-ignored",
        "fenced": f"worktrees/.ignored.ownerless-agent-cache.{'c' * 32}",
        "identity": [1, 2, 3],
        "actor": _identity(789),
    }


def test_parse_journal_ownerless_cache_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _ownerless_cache_journal())
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize("mutate", ["host", "source"])
def test_parse_journal_ownerless_cache_refusals(tmp_path: Path, mutate: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _ownerless_cache_journal()
    if mutate == "host":
        journal["host_id"] = "another-host"
        fragment = "belongs to another host identity"
    else:
        journal["source"] = "worktrees/cache"
        fragment = "names a non-canonical path"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


def _absent_agent_journal(
    modern: bool, containing_ref: str | None = None
) -> dict[str, object]:
    record = _record("slot-a", "agent-a")
    record_obj = wrkslots_cli._record_from_obj(record, "fixture record")
    item = wrkslots_cli.AbsentAgentRow(
        machine="node-a",
        slot="slot-a",
        generation=1,
        record_sha256=wrkslots_cli._record_sha256(record_obj),
    )
    witnesses = (
        wrkslots_cli._AbsentAgentBranchWitness("repo", "refs/heads/suite/work", "present", SHA),
    )
    containment = (
        None if containing_ref is None else {"repo": (containing_ref, "c" * 40)}
    )
    planned = wrkslots_cli._absent_agent_planned_receipts(
        record_obj, witnesses, include_branch_witness=modern, containment=containment
    )
    journal: dict[str, object] = {
        "schema": 2,
        "kind": "recover-absent-agent-row",
        "machine": "node-a",
        "host_id": "host-1",
        "slot": "slot-a",
        "phase": "prepared",
        "actor": _identity(789),
        "input": {
            "machine": "node-a",
            "slot": "slot-a",
            "generation": 1,
            "record_sha256": item.record_sha256,
        },
        "record": record,
        "preserved": [],
        "removed": [],
        "archive_entry": wrkslots_cli._absent_agent_archive_entry(
            record_obj, item, "2026-10-26T02:00:00Z", planned
        ),
    }
    if containment is not None:
        journal["remote_containment"] = wrkslots_cli._absent_agent_containment_to_obj(
            containment
        )
        journal["phase"] = "preserved"
        journal["preserved"] = [dict(receipt) for receipt in planned]
    if modern:
        journal["branch_witnesses"] = [
            {
                "checkout": "repo",
                "branch_ref": "refs/heads/suite/work",
                "state": "present",
                "head": SHA,
            }
        ]
    return journal


@pytest.mark.parametrize("modern", [False, True])
def test_parse_journal_absent_agent_matches_python(tmp_path: Path, modern: bool) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _absent_agent_journal(modern))
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize("mutate", ["archive", "witness", "phase"])
def test_parse_journal_absent_agent_refusals(tmp_path: Path, mutate: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _absent_agent_journal(modern=True)
    if mutate == "archive":
        entry = journal["archive_entry"]
        assert isinstance(entry, dict)
        entry["continuation"] = "tampered"
        fragment = "archive entry differs from its exact inputs"
    elif mutate == "witness":
        witnesses = journal["branch_witnesses"]
        assert isinstance(witnesses, list) and isinstance(witnesses[0], dict)
        witnesses[0]["branch_ref"] = "refs/heads/other"
        fragment = "branch witness differs from checkout repo"
    else:
        journal["phase"] = "bogus"
        fragment = "unknown absent-agent-row phase"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


@pytest.mark.parametrize(
    "exact",
    [b"refs/archive/not-utf8-\xff", "refs/archive/no\u00a0break".encode()],
    ids=["not-utf8", "no-break-space"],
)
def test_parse_journal_absent_agent_unusual_containing_ref_crosses_editions(
    tmp_path: Path, exact: bytes
) -> None:
    """#2790: Python's persisted containing ref parses in Rust, and
    the Python-written event chain holding it replays there."""

    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _absent_agent_journal(modern=True, containing_ref=os.fsdecode(exact))
    # Legitimate JSON only: no lone surrogate in journal or receipts.
    json.dumps(journal, ensure_ascii=False).encode("utf-8")
    containment = cast(list[dict[str, object]], journal["remote_containment"])
    assert containment[0]["remote_ref"] == wrkslots_cli._persisted_ref(
        os.fsdecode(exact)
    )
    path = _write(root, name, journal)
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)
    # The same journal as a Python operation-progress event, replayed
    # by the Rust reader (which refuses a lone surrogate escape).
    (root / "worktrees" / "ACTIVE.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 0, "slots": []})
    )
    (root / "worktrees" / "ARCHIVED.node-a.json").write_text(
        json.dumps({"schema": 2, "machine": "node-a", "revision": 0, "records": []})
    )
    config = wrkslots_cli._load_config(str(root), None)
    wrkslots_cli._write_journal(config, journal)
    replay = subprocess.run(
        [str(rust_wrkslotsd()), "rebuild",
         "--events-dir", str(root / "worktrees" / "EVENTS.node-a"),
         "--index", str(tmp_path / "rebuild.sqlite3")],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )
    assert replay.returncode == 0, replay.stderr


def test_parse_journal_absent_agent_old_surrogate_journal_resumes_in_python(
    tmp_path: Path,
) -> None:
    """#2790: a pre-fix journal's lone surrogate normalizes on read.

    The old hash-chained event is not rewritten (Rust still refuses
    that chain); Python validation and its next durable write hold
    the persisted spelling instead of meeting the event backstop.
    """

    root = _root(tmp_path)
    exact = os.fsdecode(b"refs/archive/not-utf8-\xff")
    journal = _absent_agent_journal(modern=True, containing_ref=exact)
    # Spell every ref as the old writer did: the surrogate itself.
    old = json.loads(
        json.dumps(journal).replace("\\\\udcff", "\\udcff")
    )
    config = wrkslots_cli._load_config(str(root), None)
    item, _recorded, _witnesses, planned, archive_entry = (
        wrkslots_cli._absent_agent_journal_inputs(config, old)
    )
    assert item.slot == "slot-a"
    assert planned[0]["remote_ref"] == "refs/archive/not-utf8-\\udcff"
    json.dumps(archive_entry, ensure_ascii=False).encode("utf-8")
    json.dumps(wrkslots_cli._absent_agent_journal_persisted(old), ensure_ascii=False).encode("utf-8")


@pytest.mark.parametrize("with_exclusion", [False, True])
def test_parse_journal_ownerless_matches_python(tmp_path: Path, with_exclusion: bool) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _ownerless_journal(root, with_exclusion))
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize(
    ("with_exclusion", "fragment"),
    [(False, "unknown ownerless validation phase"), (True, "paths are not canonical")],
)
def test_parse_journal_ownerless_refusals(tmp_path: Path, with_exclusion: bool, fragment: str) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _ownerless_journal(root, with_exclusion)
    if with_exclusion:
        exclusion = journal["exclusion"]
        assert isinstance(exclusion, dict)
        exclusion["guard"] = "/data/misc/.wrkslots-ownerless-validation.nope"
    else:
        journal["phase"] = "bogus"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


@pytest.mark.parametrize(
    ("name", "payload", "fragment"),
    [
        (
            "CREATE.6.node-a.6.slot-a.journal",
            {**_create_journal(), "planned": []},
            "contains no planned checkouts",
        ),
        (
            "CREATE.6.node-a.6.slot-b.journal",
            _create_journal(),
            "filename does not match its machine, operation, and slot",
        ),
        (
            "ACTIVE.node-a.journal",
            {**_finish_journal(), "archive_id": "node-a:slot-a:9:later"},
            "archive_id does not match its record",
        ),
        (
            "ACTIVE.node-a.journal",
            {**_import_journal(), "slot": "slot-b"},
            "does not match its shard or slot",
        ),
        (
            "ACTIVE.node-a.journal",
            {**_legacy_journal(), "coordinator_authorized": "yes"},
            "coordinator_authorized must be boolean",
        ),
        (
            "ACTIVE.node-a.journal",
            {**_legacy_journal(), "actor": None},
            "has no actor",
        ),
        (
            "ACTIVE.node-a.journal",
            {"schema": 2, "kind": "teleport", "machine": "node-a", "slot": "slot-a"},
            "unsupported recovery journal kind",
        ),
    ],
)
def test_parse_journal_refusals_name_the_same_problem(
    tmp_path: Path,
    name: str,
    payload: dict[str, object],
    fragment: str,
) -> None:
    root = _root(tmp_path)
    path = _write(root, name, payload)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


@pytest.mark.parametrize(
    ("name", "payload"),
    [
        ("CREATE.6.node-a.6.slot-a.journal", _create_journal()),
        ("ACTIVE.node-a.journal", _import_journal()),
        ("ACTIVE.node-a.journal", _finish_journal()),
        ("ACTIVE.node-a.journal", _legacy_journal()),
    ],
)
def test_parse_journal_extension_slot_is_ignored_by_both_editions(
    tmp_path: Path, name: str, payload: dict[str, object]
) -> None:
    """An unknown field inside ``x`` parses in both editions (#1124).

    This reader knows no ``creator`` field: it is the reader from before the
    field existed, and the journal is not a flag day for it. The stored
    journal, extension included, is echoed unchanged -- the slot is never
    stripped, so provenance equality with the event-embedded copy holds.
    """

    root = _root(tmp_path)
    extended = {
        **payload,
        "x": {"creator": _identity(999), "future_field": {"nested": [1, 2]}},
    }
    path = _write(root, name, extended)
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path) == extended


@pytest.mark.parametrize(
    ("extension", "fragment"),
    [
        ("not-an-object", "create journal.x must be a JSON object"),
        ({"pad": "a" * 17_000}, "create journal extension exceeds the 16384-byte limit"),
        (
            {"min_wrkslots_version": "1.x"},
            "create journal.x.min_wrkslots_version must be a version",
        ),
    ],
)
def test_parse_journal_extension_slot_refusals(
    tmp_path: Path, extension: object, fragment: str
) -> None:
    root = _root(tmp_path)
    name = "CREATE.6.node-a.6.slot-a.journal"
    path = _write(root, name, {**_create_journal(), "x": extension})
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr


def test_parse_journal_min_version_refuses_before_key_checks(tmp_path: Path) -> None:
    """A newer minimum refuses naming versions, ahead of unknown-key errors."""

    root = _root(tmp_path)
    name = "CREATE.6.node-a.6.slot-a.journal"
    payload = {
        **_create_journal(),
        "unknown_top_level": True,
        "x": {"min_wrkslots_version": "99.0.0"},
    }
    path = _write(root, name, payload)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    expected = str(caught.value)
    assert "requires wrkslots 99.0.0 or later (x.min_wrkslots_version)" in expected
    assert "unknown_top_level" not in expected
    result = _rust(root, name)
    assert result.returncode == 1
    assert expected in result.stderr


def _grouped_member_journal(**extension: object) -> dict[str, object]:
    """A grouped remove-agent-batch member's finish journal (#1201)."""

    return {
        **_finish_journal(),
        "original_mode": 0o755,
        "x": {
            "min_wrkslots_version": "0.10.0",
            "group": {"id": "c" * 32, "size": 3},
            "sealed": True,
            **extension,
        },
    }


def test_grouped_member_journal_python_reads_it_rust_refuses_it(tmp_path: Path) -> None:
    """#1201 batch-grouped-fencing: this edition reads a grouped member's journal; Rust refuses.

    The Python edition accepts the scoped FINISH journal of an agent slot only
    as a grouped member (x.group, x.sealed, x.min_wrkslots_version 0.10.0),
    and refuses each malformed variant.  The Rust edition, which never resumes
    or rolls back a finish journal, refuses a grouped member by name.
    """

    root = _root(tmp_path)
    name = "FINISH.6.node-a.6.slot-a.journal"
    grouped = _grouped_member_journal()
    path = _write(root, name, grouped)
    assert _expected(root, path) == grouped
    result = _rust(root, name)
    assert result.returncode == 1
    assert "grouped agent removal's member (x.group, #1201)" in result.stderr
    variants: list[tuple[str, dict[str, object], str]] = [
        (name, _grouped_member_journal(sealed=False), "x.sealed must be true"),
        (name, _grouped_member_journal(group={"id": "c" * 32, "size": 1}), "x.group.size"),
        (name, _grouped_member_journal(group={"id": "C" * 32, "size": 3}), "x.group.id"),
        (name, _grouped_member_journal(min_wrkslots_version="0.9.0"),
         "must require wrkslots 0.10.0"),
        ("ACTIVE.node-a.journal", _grouped_member_journal(), "must be its scoped journal"),
        (name, {**_finish_journal()}, "scoped finish journal is not a direct"),
    ]
    for variant_name, payload, fragment in variants:
        variant = _write(root, variant_name, payload)
        with pytest.raises(Exception) as caught:
            _expected(root, variant)
        assert fragment in str(caught.value), (fragment, caught.value)
        variant.unlink()


def _absent_empty_journal(shape: str) -> dict[str, object]:
    """One #3499 journal as Python writes it: Eden, mixed, or Git."""
    record = _record("slot-a", "agent-a")
    checkouts = cast(list[dict[str, object]], record["checkouts"])
    eden_checkout: dict[str, object] = {
        "name": "monorepo",
        "path": "/data/eden-mounts/agent/slot-a",
        "repository": "/data/slots-image/.eden-backing/monorepo",
        "branch": "eden",
        "start_point": SHA,
        "remote": "eden",
        "remote_url_sha256": DIGEST,
        "landed_ref": "refs/remotes/eden/main",
        "head": SHA,
        "containing_remote_refs": [],
        "vcs": "eden",
    }
    if shape in ("eden", "unverifiable"):
        record["checkouts"] = [eden_checkout]
    elif shape == "mixed":
        record["checkouts"] = [eden_checkout, *checkouts]
    record_obj = wrkslots_cli._record_from_obj(record, "fixture record")
    item = wrkslots_cli.AbsentAgentRow(
        machine="node-a", slot="slot-a", generation=1,
        record_sha256=wrkslots_cli._record_sha256(record_obj),
    )
    witnesses = () if shape in ("eden", "unverifiable") else (
        wrkslots_cli._AbsentAgentBranchWitness(
            "repo", "refs/heads/suite/work", "present", SHA
        ),
    )
    planned = wrkslots_cli._absent_agent_planned_receipts(
        record_obj, witnesses, include_branch_witness=True
    )
    return {
        "schema": 2,
        "kind": "recover-absent-agent-row",
        "machine": "node-a",
        "host_id": "host-1",
        "slot": "slot-a",
        "phase": "prepared",
        "actor": _identity(789),
        "input": {
            "machine": "node-a", "slot": "slot-a", "generation": 1,
            "record_sha256": item.record_sha256,
        },
        "record": record,
        "branch_witnesses": [
            wrkslots_cli._absent_agent_branch_witness_to_obj(w) for w in witnesses
        ],
        "empty_slot_subvolume": {"kind": "bind", "subvolume": "slot-a-old"},
        **(
            {"liveness_unverifiable": "pane 7 is unattributed"}
            if shape == "unverifiable"
            else {}
        ),
        "x": {"min_wrkslots_version": "0.30.0"},
        "preserved": [],
        "removed": [],
        "archive_entry": wrkslots_cli._absent_agent_archive_entry(
            record_obj, item, "2026-10-26T02:00:00Z", planned,
            empty_slot_subvolume="bind",
            liveness_unverifiable=(
                "pane 7 is unattributed" if shape == "unverifiable" else None
            ),
        ),
    }


@pytest.mark.parametrize("shape", ["eden", "mixed", "git", "unverifiable"])
def test_parse_journal_absent_empty_subvolume_matches_python(
    tmp_path: Path, shape: str
) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    path = _write(root, name, _absent_empty_journal(shape))
    result = _rust(root, name)
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout) == _expected(root, path)


@pytest.mark.parametrize(
    "mutate", ["floor", "kind", "subvolume", "identity", "archive"]
)
def test_parse_journal_absent_empty_subvolume_refusals(
    tmp_path: Path, mutate: str
) -> None:
    root = _root(tmp_path)
    name = "ACTIVE.node-a.journal"
    journal = _absent_empty_journal("eden")
    if mutate == "floor":
        journal.pop("x")
        fragment = "without the version floor"
    elif mutate == "kind":
        journal["empty_slot_subvolume"] = {"kind": "image", "subvolume": "slot-a"}
        fragment = "must be 'bind' or 'direct'"
    elif mutate == "subvolume":
        journal["empty_slot_subvolume"] = {"kind": "bind", "subvolume": "../slot-a"}
        fragment = "must name one subvolume in the image"
    elif mutate == "identity":
        # The kind alone, as the first draft wrote it, names nothing.
        journal["empty_slot_subvolume"] = "bind"
        fragment = "empty_slot_subvolume"
    else:
        entry = cast(dict[str, object], journal["archive_entry"])
        entry["continuation"] = "tampered"
        fragment = "archive entry differs from its exact inputs"
    path = _write(root, name, journal)
    with pytest.raises(Exception) as caught:
        _expected(root, path)
    assert fragment in str(caught.value)
    result = _rust(root, name)
    assert result.returncode == 1
    assert fragment in result.stderr
