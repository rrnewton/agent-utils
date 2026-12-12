"""Differential: wrkslotsd classify-create-journals against Python.

#562 rust-primary-wrkslots: the soak `classify-create-journals`
reader. The Python oracle is `_cmd_classify_create_journals` on a
copy of the fixture registry holding one interrupted create (a
failing post-provision hook left its journal); the Rust reader runs
on the original. Stdout must match byte for byte apart from fixture
roots and commit ids. Temporary fixture registries only.
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import io
import json
import os
import re
import subprocess
from collections.abc import Iterator
from pathlib import Path

import pytest
from wrkslots import cli as wrkslots_cli

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_create_text_rust import _fixture, _repo
from wrkslots.tests.test_transfer_owner_write_rust import (
    _dead_identity,
    _fixture as _transfer_fixture,
    _live_identity,
)


AU_ROOT = Path(__file__).resolve().parents[3]
HEX40 = re.compile(r"\b[0-9a-f]{40}\b")


def _norm(text: str, root: Path) -> str:
    text = text.replace(str(root), "ROOT").replace(str(root.parent), "BASE")
    return HEX40.sub("HEAD", text)


def _interrupted(
    root: Path,
    *,
    hooks: str = "  - 'echo hook-broken >&2; exit 3'\n",
    slot_type: str = "agent",
) -> None:
    config = root / ".wrkslots.yml"
    config.write_text(config.read_text() + "post_provision_hooks:\n" + hooks)
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot="slot-b", slot_type=slot_type,
        coordinator_authorized=True, agent="agent-new", task="task-1",
        purpose="testing", owner_pid=os.getpid(), coordinator_pid=os.getpid(),
        task_scope_unit=None, task_scope_invocation_id=None,
        repo=["repo=../upstream-repo"], remote=[], remote_url=[],
        branch=["repo=suite/new"], start=[], override_disk_floor=False,
        representation="config", format="human", wait_lock=0.0,
    )
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        with pytest.raises(Exception):
            wrkslots_cli._cmd_create(args)
    assert list((root / "worktrees").glob("CREATE.*.journal"))


def _python_classify(root: Path, *, fmt: str) -> tuple[int, str]:
    args = argparse.Namespace(
        project_root=str(root), machine="node-a", slot="slot-c",
        slot_type="agent", agent="agent-other", format=fmt,
    )
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        rc = wrkslots_cli._cmd_classify_create_journals(args)
    return rc, buffer.getvalue()


def _rust_classify(root: Path, *, fmt: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals", "slot-c",
            "--agent", "agent-other", "--slot-type", "agent",
            "--machine", "node-a", "--root", str(root), "--format", fmt,
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=dict(os.environ),
    )


def test_classify_journals_human_matches_python(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _interrupted(rust_root)
    _interrupted(oracle_root)
    rc, out = _python_classify(oracle_root, fmt="human")
    assert rc == 0
    result = _rust_classify(rust_root, fmt="human")
    assert result.returncode == 0, result.stderr
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    assert "live-incomplete-create=1" in result.stdout


def test_classify_journals_json_matches_python(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _interrupted(rust_root)
    _interrupted(oracle_root)
    rc, out = _python_classify(oracle_root, fmt="json")
    assert rc == 0
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 0, result.stderr
    # Journal identity (device/inode/size/sha) differs per fixture file.
    def scrub(text: str) -> str:
        return re.sub(r'"journal_identity": \{[^}]*\}', '"journal_identity": {}', text)
    assert scrub(_norm(result.stdout, rust_root)) == scrub(_norm(out, oracle_root))


def test_classify_typed_hook_journal_matches_python(tmp_path: Path) -> None:
    """#1122: classification filters hooks by the journal's own slot type.

    The interrupted validate journal records only its effective hooks; a
    reader comparing it with every configured hook would misreport it as
    differing from configuration.
    """

    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    hooks = (
        "  - 'true'\n"
        "  - {command: 'echo hook-broken >&2; exit 3', slot_types: [validate]}\n"
        "  - {command: 'true', slot_types: [agent]}\n"
    )
    _interrupted(rust_root, hooks=hooks, slot_type="validate")
    _interrupted(oracle_root, hooks=hooks, slot_type="validate")
    rc, out = _python_classify(oracle_root, fmt="human")
    assert rc == 0
    assert "differ from configuration" not in out
    result = _rust_classify(rust_root, fmt="human")
    assert result.returncode == 0, result.stderr
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)


def test_classify_hook_drift_matches_python(tmp_path: Path) -> None:
    """#1436 wrkslots-create-journal-hook-drift: hooks changed after
    the create started; both editions classify the journal against
    its recorded hooks and report the drift, never refuse."""

    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _interrupted(rust_root)
    _interrupted(oracle_root)
    for root in (rust_root, oracle_root):
        config = root / ".wrkslots.yml"
        config.write_text(
            config.read_text().replace("echo hook-broken >&2; exit 3", "true")
        )
    rc, out = _python_classify(oracle_root, fmt="json")
    assert rc == 0
    assert "hook_drift" in out
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 0, result.stderr

    def scrub(text: str) -> str:
        return re.sub(r'"journal_identity": \{[^}]*\}', '"journal_identity": {}', text)

    assert scrub(_norm(result.stdout, rust_root)) == scrub(_norm(out, oracle_root))
    rc, out = _python_classify(oracle_root, fmt="human")
    assert rc == 0
    result = _rust_classify(rust_root, fmt="human")
    assert result.returncode == 0, result.stderr
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    assert "differ from the current configuration" in result.stdout


def _write_import_journal(root: Path, owner: dict[str, object]) -> Path:
    active = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active.read_text(encoding="utf-8"))
    record = document["slots"][0]
    record["owner"] = owner
    record["coordinator_lease"] = owner
    journal = root / "worktrees" / "ACTIVE.node-a.journal"
    journal.write_text(
        json.dumps(
            {
                "schema": 2,
                "kind": "import-existing",
                "machine": "node-a",
                "slot": "slot-a",
                "record": record,
            }
        ),
        encoding="utf-8",
    )
    return journal


def test_live_non_create_journal_is_busy_in_both_editions(tmp_path: Path) -> None:
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    _write_import_journal(rust_root, _live_identity(os.getpid()))
    _write_import_journal(oracle_root, _live_identity(os.getpid()))
    with pytest.raises(wrkslots_cli._JournalBusy) as caught:
        _python_classify(oracle_root, fmt="json")
    assert caught.value.kind == "import-existing"
    assert caught.value.pid == os.getpid()
    assert "busy" in str(caught.value) and "interrupted" not in str(caught.value)
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer), contextlib.redirect_stderr(io.StringIO()):
        main_rc = wrkslots_cli.main(
            [
                "--project-root", str(oracle_root), "--machine", "node-a",
                "classify-create-journals", "slot-c", "--agent", "agent-other",
                "--slot-type", "agent", "--format", "json",
            ]
        )
    assert main_rc == 75
    assert json.loads(buffer.getvalue())["status"] == "busy"
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 75, result.stderr
    assert "busy" in result.stderr and "import-existing" in result.stderr
    assert str(os.getpid()) in result.stderr
    payload = json.loads(result.stdout)
    assert payload["status"] == "busy"
    assert payload["busy"]["kind"] == "import-existing"
    assert payload["busy"]["pid"] == os.getpid()


def _write_live_finish_journal(root: Path, *, pad_bytes: int = 0) -> Path:
    config = wrkslots_cli._load_config(str(root), "node-a")
    other_dir = wrkslots_cli._slot_directory(config, "slot-a", "validate")
    fenced_path = other_dir.parent / ".slot-a.fenced.1.test"
    payload: dict[str, object] = {
        "kind": "finish",
        "machine": "node-a",
        "slot": "slot-a",
        "owner": _live_identity(os.getpid()),
        "record": {"slot": "slot-a", "slot_type": "validate"},
        "fenced": fenced_path.relative_to(config.root).as_posix(),
    }
    if pad_bytes:
        payload["x"] = {"pad": "p" * pad_bytes}
    path = wrkslots_cli._finish_journal_path(config, "slot-a", "node-a")
    path.write_text(json.dumps(payload), encoding="utf-8")
    return path


def test_live_finish_journal_for_other_slot_does_not_block_in_both_editions(
    tmp_path: Path,
) -> None:
    # #1757: a live, healthy finish for another slot is never a recovery
    # journal, however large; classifying an unrelated create proceeds.
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    rust_journal = _write_live_finish_journal(
        rust_root, pad_bytes=4 * 1024 * 1024
    )
    oracle_journal = _write_live_finish_journal(
        oracle_root, pad_bytes=4 * 1024 * 1024
    )
    assert rust_journal.stat().st_size > 4 * 1024 * 1024
    assert oracle_journal.stat().st_size > 4 * 1024 * 1024
    args = argparse.Namespace(
        project_root=str(oracle_root), machine="node-a", slot="slot-c",
        slot_type="validate", agent="agent-other", format="json",
    )
    buffer = io.StringIO()
    with contextlib.redirect_stdout(buffer):
        rc = wrkslots_cli._cmd_classify_create_journals(args)
    assert rc == 0
    result = subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals", "slot-c",
            "--agent", "agent-other", "--slot-type", "validate",
            "--machine", "node-a", "--root", str(rust_root), "--format", "json",
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=dict(os.environ),
    )
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["blocking"] is False


def _write_scoped_import_journal(root: Path) -> Path:
    active = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active.read_text(encoding="utf-8"))
    record = document["slots"][0]
    owner = _live_identity(os.getpid())
    scope_cgroup = "/user.slice/user-1000.slice/user@1000.service/app.slice/wrkslots-recovery.scope"
    owner["cgroup_path"] = scope_cgroup
    record["owner"] = owner
    record["task_scope"] = {
        "unit": "wrkslots-recovery.scope",
        "invocation_id": "a" * 32,
        "cgroup_path": scope_cgroup,
        "boot_id": owner["boot_id"],
        "leader_pid": owner["pid"],
        "leader_start_ticks": owner["start_ticks"],
        "verification": "systemd-runtime-invocation-symlink-v1",
    }
    journal = root / "worktrees" / "ACTIVE.node-a.journal"
    journal.write_text(
        json.dumps(
            {
                "schema": 2,
                "kind": "import-existing",
                "machine": "node-a",
                "slot": "slot-a",
                "record": record,
            }
        ),
        encoding="utf-8",
    )
    return journal


def test_live_pid_with_ended_task_scope_refuses_not_busy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Unit proof: with the process generation itself live, only the
    # ended task scope stands between busy and the hard refusal.
    owner = _live_identity(os.getpid())
    scope_cgroup = "/user.slice/user-1000.slice/user@1000.service/app.slice/wrkslots-recovery.scope"
    owner["cgroup_path"] = scope_cgroup
    raw: dict[str, object] = {
        "kind": "import-existing",
        "owner": owner,
        "task_scope": {
            "unit": "wrkslots-recovery.scope",
            "invocation_id": "a" * 32,
            "cgroup_path": scope_cgroup,
            "boot_id": owner["boot_id"],
            "leader_pid": owner["pid"],
            "leader_start_ticks": owner["start_ticks"],
            "verification": "systemd-runtime-invocation-symlink-v1",
        },
    }
    monkeypatch.setattr(
        wrkslots_cli, "_process_state", lambda identity: ("live", "live")
    )
    monkeypatch.setattr(
        wrkslots_cli,
        "_verify_task_scope_invocation",
        lambda scope: (_ for _ in ()).throw(
            wrkslots_cli.Refusal("task scope invocation does not match")
        ),
    )
    assert wrkslots_cli._live_journal_owner(raw) is None
    monkeypatch.setattr(
        wrkslots_cli, "_verify_task_scope_invocation", lambda scope: None
    )
    live = wrkslots_cli._live_journal_owner(raw)
    assert live is not None and live.pid == os.getpid()
    monkeypatch.undo()

    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    _write_scoped_import_journal(rust_root)
    _write_scoped_import_journal(oracle_root)
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_classify(oracle_root, fmt="json")
    assert not isinstance(caught.value, wrkslots_cli._JournalBusy)
    assert "interrupted" in str(caught.value)
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 1, result.stderr
    assert "interrupted" in result.stderr


def test_dead_non_create_journal_still_refuses_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    _write_import_journal(rust_root, _dead_identity())
    _write_import_journal(oracle_root, _dead_identity())
    with pytest.raises(wrkslots_cli.Refusal) as caught:
        _python_classify(oracle_root, fmt="json")
    assert not isinstance(caught.value, wrkslots_cli._JournalBusy)
    assert "interrupted" in str(caught.value)
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 1, result.stderr
    assert "interrupted" in result.stderr


def _write_seal(
    root: Path,
    actor: dict[str, object],
    *,
    kind: str = "validate-batch-seal",
    with_target: bool = True,
) -> Path:
    control = root / "worktrees"
    targets: list[dict[str, object]] = []
    if with_target:
        slot_dir = control / "validate" / "target"
        slot_dir.mkdir(parents=True, exist_ok=True)
        info = slot_dir.stat()
        targets = [
            {
                "slot": "target",
                "generation": 1,
                "path": "worktrees/validate/target",
                "original_mode": 0o755,
                "identity": [info.st_dev, info.st_ino, 0o40755],
                # Real seals carry the filesystem id (#1869 N2): an
                # unsigned 64-bit value beyond i64 range.
                "fs_id": 17679763788836989252,
            }
        ]
    seal = control / "VALIDATE-BATCH-SEAL.node-a.journal"
    seal.write_text(
        json.dumps(
            {
                "schema": 1,
                "kind": kind,
                "machine": "node-a",
                "created_at": "2026-11-07T00:00:00+00:00",
                "actor": actor,
                "targets": targets,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    return seal


def _python_main_classify(root: Path) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(root), "--machine", "node-a",
                "classify-create-journals", "slot-c", "--agent", "agent-other",
                "--slot-type", "agent", "--format", "json",
            ]
        )
    return rc, out.getvalue(), err.getvalue()


def test_classify_live_seal_structured_blocking_reason_matches_python(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _write_seal(rust_root, _live_identity(os.getpid()))
    _write_seal(oracle_root, _live_identity(os.getpid()))
    rc, out, err = _python_main_classify(oracle_root)
    assert rc == 3, err
    # The actor (this process, the coordinator) is alive but no
    # wrkslots process acts on the sealed target, so both editions
    # call the seal interrupted; its structured state stays live.
    assert "interrupted validation-batch seal recorded" in err
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 3, result.stderr
    assert "interrupted validation-batch seal recorded" in result.stderr
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    reasons = json.loads(result.stdout)["blocking_reasons"]
    assert reasons[0]["kind"] == "validate-batch-seal"
    assert reasons[0]["operation"] == "remove-validate-batch"
    assert reasons[0]["actor_state"] == "live"
    assert reasons[0]["targets"] == ["target"]


@pytest.mark.parametrize(
    "shape,blocking",
    (
        ("no-operator", True),
        ("operator-reused", False),
        ("operator-moved-cgroup", True),
    ),
)
@pytest.mark.ordinary_environment(reason="seal liveness is judged by host-visible process IDs (#2065)")
def test_classify_unproven_dead_seal_blocks_in_both_editions(
    tmp_path: Path, shape: str, blocking: bool
) -> None:
    """#1869: seal classification agrees across editions, by proof strength.

    The shapes the cold reviews found diverging: a seal recording no
    operator (its dead actor proves nothing) and a live operator that
    only moved cgroup block in both editions; an operator whose PID
    was reused under this host's own namespace stamp is proven dead
    in both, so it does not block.
    """

    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    for root in (rust_root, oracle_root):
        if shape == "no-operator":
            _write_seal(root, _dead_identity())
            continue
        live = _live_identity(os.getpid())
        operator = dict(live)
        if shape == "operator-reused":
            operator["start_ticks"] = int(str(live["start_ticks"])) + 1
        else:
            operator["cgroup_path"] = "/user.slice/moved-elsewhere.scope"
        operator["pidns_inode"] = "pid:[4026531836]"
        seal = _write_seal(root, _dead_identity())
        raw = json.loads(seal.read_text(encoding="utf-8"))
        raw["x"] = {"operator": operator}
        seal.write_text(
            json.dumps(raw, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
    rc, out, err = _python_main_classify(oracle_root)
    assert rc == (3 if blocking else 0), err
    assert json.loads(out)["blocking"] is blocking
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == (3 if blocking else 0), result.stderr
    assert json.loads(result.stdout)["blocking"] is blocking
    assert _scrub_report(result.stdout, rust_root) == _scrub_report(out, oracle_root)


@pytest.mark.ordinary_environment(reason="seal liveness is judged by host-visible process IDs (#2065)")
def test_classify_dead_seal_is_not_blocking_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _write_dead_operator_seal(rust_root)
    _write_dead_operator_seal(oracle_root)
    rc, out, err = _python_main_classify(oracle_root)
    assert rc == 0, err
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["blocking"] is False
    assert "blocking_reasons" not in json.loads(result.stdout)
    assert json.loads(out)["blocking"] is False


def test_classify_unknown_and_other_kind_seals_match_python(
    tmp_path: Path,
) -> None:
    for label, actor, kind, want_kind, want_state in [
        ("unknown", {**_live_identity(os.getpid()), "host_id": "0" * 32},
         "validate-batch-seal", "validate-batch-seal", "unknown"),
        ("other", _live_identity(os.getpid()), "some-other-seal", "other", "unknown"),
    ]:
        rust_root = _fixture(tmp_path / f"rust-{label}")
        oracle_root = _fixture(tmp_path / f"oracle-{label}")
        _write_seal(rust_root, actor, kind=kind)
        _write_seal(oracle_root, actor, kind=kind)
        rc, out, err = _python_main_classify(oracle_root)
        assert rc == 3, (label, err)
        result = _rust_classify(rust_root, fmt="json")
        assert result.returncode == 3, (label, result.stderr)
        assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
        reason = json.loads(result.stdout)["blocking_reasons"][0]
        assert reason["kind"] == want_kind, label
        assert reason["actor_state"] == want_state, label
def _write_mismatched_import_journal(
    root: Path, owner: dict[str, object]
) -> Path:
    """A standalone journal whose append-only evidence says otherwise.

    The pending operation in the event log carries the same journal with
    one field altered, so the physical journal provably differs from the
    durable evidence: provenance's standalone mismatch (#1033).
    """
    journal = _write_import_journal(root, owner)
    physical = json.loads(journal.read_text(encoding="utf-8"))
    pending = json.loads(json.dumps(physical))
    pending["record"]["purpose"] = "altered after append-only publication"
    config = wrkslots_cli._load_config(str(root), "node-a")
    wrkslots_cli._ensure_event_log(config, "node-a")
    wrkslots_cli._write_event_file(
        config,
        "node-a",
        "operation-progress-recorded",
        {
            "slot": "slot-a",
            "operation": "import-existing",
            "journal": pending,
        },
    )
    return journal


def _hold_writer_lock(root: Path) -> contextlib.AbstractContextManager[None]:
    """Hold a registry's exclusive writer lock as an in-flight operation."""

    @contextlib.contextmanager
    def hold() -> Iterator[None]:
        path = root / "worktrees" / "ACTIVE.global.lock"
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            yield
        finally:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
            os.close(descriptor)

    return hold()


def test_mismatched_standalone_journal_with_live_owner_is_busy_in_both_editions(
    tmp_path: Path,
) -> None:
    # #1033: the reclaim race. A standalone journal that differs from
    # append-only evidence while its writer lock is held is retryable
    # busy, never the hard provenance refusal. A merely live recorded
    # owner would prove nothing: owners routinely outlive operations.
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    _write_mismatched_import_journal(rust_root, _live_identity(os.getpid()))
    _write_mismatched_import_journal(oracle_root, _live_identity(os.getpid()))
    with _hold_writer_lock(oracle_root):
        with pytest.raises(wrkslots_cli._JournalBusy) as caught:
            _python_classify(oracle_root, fmt="json")
    assert caught.value.kind == "import-existing"
    assert caught.value.pid == os.getpid()
    with _hold_writer_lock(rust_root):
        result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 75, result.stderr
    assert "busy" in result.stderr and "import-existing" in result.stderr
    payload = json.loads(result.stdout)
    assert payload["status"] == "busy"
    assert payload["busy"]["kind"] == "import-existing"
    assert payload["busy"]["pid"] == os.getpid()


def test_mismatched_standalone_journal_with_no_live_operation_still_refuses(
    tmp_path: Path,
) -> None:
    # The same mismatch with nothing running is real corruption.
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    _write_mismatched_import_journal(rust_root, _dead_identity())
    _write_mismatched_import_journal(oracle_root, _dead_identity())
    with pytest.raises(
        wrkslots_cli.StateError, match="differs from append-only"
    ):
        _python_classify(oracle_root, fmt="json")
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 1, result.stderr
    assert "standalone recovery journal differs" in result.stderr
    assert "busy" not in result.stdout


def test_classify_journals_empty_matches_python(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    rc, out = _python_classify(oracle_root, fmt="human")
    assert rc == 0
    result = _rust_classify(rust_root, fmt="human")
    assert result.returncode == 0, result.stderr
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    assert "journals=0" in result.stdout


def _orphan_archive_claim(root: Path) -> Path:
    """An interrupted create for slot-b plus an archive record for it.

    #1086: the interrupted create alone classifies non-blocking; the
    archive claim on the same slot is the second condition that makes
    classification refuse for every unrelated slot on the host.
    """
    _interrupted(root)
    journal = next((root / "worktrees").glob("CREATE.*.journal"))
    raw = json.loads(journal.read_text(encoding="utf-8"))
    config = wrkslots_cli._load_config(str(root), "node-a")
    finished = "2026-10-26T02:00:00Z"
    entry: dict[str, object] = {
        "archive_id": f"node-a:slot-b:1:{finished}",
        "slot": "slot-b",
        "agent": "agent-new",
        "task": "task-1",
        "purpose": "testing",
        "machine": "node-a",
        "generation": 1,
        "created_at": "2026-10-26T00:00:00Z",
        "finished_at": finished,
        "mode": "remove",
        "actor": "coordinator",
        "physical_storage": "removed",
        "validation": ["archived before the interrupted create"],
        "limitations": [],
        "continuation": "none needed",
        "checkouts": raw["created"],
    }
    archive = wrkslots_cli._load_archive(config)
    wrkslots_cli._write_archive_state(
        config,
        wrkslots_cli.ArchiveState(
            archive.machine, archive.revision + 1, (*archive.records, entry)
        ),
        action="slot-archived",
        slot="slot-b",
        evidence={"archive_id": entry["archive_id"]},
    )
    return journal


def test_orphan_archive_claim_refusal_names_journal_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    rust_journal = _orphan_archive_claim(rust_root)
    oracle_journal = _orphan_archive_claim(oracle_root)
    rc, _out, err = _python_main_classify(oracle_root)
    assert rc == 3, err
    for needle in (
        "host fault",
        str(oracle_journal),
        "slot-b",
        "agent-new",
        "conflicts with an archive",
        "wrkslots recover",
        "classify-create-journals",
    ):
        assert needle in err, needle
    assert re.search(r"age=\d+s", err), err
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 1, result.stderr
    for needle in (
        "host fault",
        str(rust_journal),
        "slot-b",
        "agent-new",
        "conflicts with an archive",
        "wrkslots recover",
        "classify-create-journals",
    ):
        assert needle in result.stderr, needle
    assert re.search(r"age=\d+s", result.stderr), result.stderr

    def scrub(text: str, root: Path) -> str:
        text = text.split("host fault:", 1)[-1]
        text = _norm(text.strip(), root).replace('"', "'")
        return re.sub(r"age=\d+s", "age=Ns", text)

    assert scrub(result.stderr, rust_root) == scrub(err.splitlines()[0], oracle_root)


def _python_main_all_kinds(root: Path, fmt: str = "json") -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(root), "--machine", "node-a",
                "classify-create-journals", "--all-kinds", "--format", fmt,
            ]
        )
    return rc, out.getvalue(), err.getvalue()


def _rust_all_kinds(root: Path, fmt: str = "json") -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals", "--all-kinds",
            "--machine", "node-a", "--root", str(root), "--format", fmt,
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=dict(os.environ),
    )


def _scrub_report(text: str, root: Path) -> str:
    text = _norm(text, root)
    text = re.sub(r'"age_seconds": \d+', '"age_seconds": 0', text)
    return re.sub(r"age=\d+s", "age=Ns", text)


def _snapshot(root: Path) -> dict[str, tuple[bytes, int, int]]:
    return {
        path.relative_to(root).as_posix(): (
            path.read_bytes(),
            path.stat(follow_symlinks=False).st_ino,
            path.stat(follow_symlinks=False).st_mtime_ns,
        )
        for path in root.rglob("*")
        if path.is_file() and not path.is_symlink()
    }


def _row(payload: dict[str, object], kind: str) -> dict[str, object]:
    rows = payload["journals"]
    assert isinstance(rows, list)
    return next(row for row in rows if row["kind"] == kind)


def test_all_kinds_reports_create_and_live_seal_read_only_in_both_editions(
    tmp_path: Path,
) -> None:
    # #1098: one interrupted create plus one live validation-batch seal.
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _interrupted(rust_root)
    _interrupted(oracle_root)
    _write_seal(rust_root, _live_identity(os.getpid()))
    _write_seal(oracle_root, _live_identity(os.getpid()))
    oracle_before = _snapshot(oracle_root)
    rc, out, err = _python_main_all_kinds(oracle_root)
    assert rc == 0, err
    assert _snapshot(oracle_root) == oracle_before
    payload = json.loads(out)
    assert payload["blocking"] is True
    create_row = _row(payload, "create")
    assert create_row["slot"] == "slot-b"
    assert create_row["agent"] == "agent-new"
    assert create_row["owner_pid"] == os.getpid()
    assert create_row["owner_state"] == "live"
    assert create_row["blocks"] == "create-same-slot-agent-path"
    assert isinstance(create_row["age_seconds"], int)
    assert os.path.isabs(str(create_row["journal"]))
    seal_row = _row(payload, "validate-batch-seal")
    assert seal_row["owner_pid"] == os.getpid()
    assert seal_row["owner_state"] == "live"
    assert seal_row["blocks"] == "lifecycle"
    assert seal_row["targets"] == ["target"]
    rust_before = _snapshot(rust_root)
    result = _rust_all_kinds(rust_root)
    assert result.returncode == 0, result.stderr
    assert _snapshot(rust_root) == rust_before
    assert _scrub_report(result.stdout, rust_root) == _scrub_report(out, oracle_root)
    rc_h, out_h, err_h = _python_main_all_kinds(oracle_root, fmt="human")
    assert rc_h == 0, err_h
    assert "ALL JOURNALS: journals=2" in out_h
    assert "kind=create" in out_h and "kind=validate-batch-seal" in out_h
    result_h = _rust_all_kinds(rust_root, fmt="human")
    assert result_h.returncode == 0, result_h.stderr
    assert _scrub_report(result_h.stdout, rust_root) == _scrub_report(
        out_h, oracle_root
    )


def _write_dead_operator_seal(
    root: Path, dead: dict[str, object] | None = None
) -> Path:
    """A dead seal whose batch operator is recorded dead (#1869 D3).

    A seal recording no operator is never auto-judged orphaned since
    the cold review, so the nonblocking fixture names its operator.
    """

    identity = _dead_identity() if dead is None else dead
    seal = _write_seal(root, identity)
    raw = json.loads(seal.read_text(encoding="utf-8"))
    # The batch writer stamps its host PID namespace (#1869); without
    # the stamp a missing operator PID would prove nothing.
    raw["x"] = {
        "operator": {**identity, "pidns_inode": "pid:[4026531836]"}
    }
    seal.write_text(json.dumps(raw, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return seal


def _write_finish_journal(root: Path, owner: dict[str, object]) -> Path:
    active = root / "worktrees" / "ACTIVE.node-a.json"
    document = json.loads(active.read_text(encoding="utf-8"))
    record = document["slots"][0]
    record["owner"] = owner
    record["coordinator_lease"] = owner
    journal = root / "worktrees" / "FINISH.6.node-a.6.slot-a.journal"
    journal.write_text(
        json.dumps(
            {
                "schema": wrkslots_cli.SCHEMA,
                "kind": "finish",
                "machine": "node-a",
                "slot": "slot-a",
                "record": record,
            }
        ),
        encoding="utf-8",
    )
    return journal


def test_all_kinds_reports_import_and_finish_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root = _transfer_fixture(tmp_path / "rust", None)
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    dead = _dead_identity()
    _write_import_journal(rust_root, dead)
    _write_import_journal(oracle_root, dead)
    live = _live_identity(os.getpid())
    _write_finish_journal(rust_root, live)
    _write_finish_journal(oracle_root, live)
    rc, out, err = _python_main_all_kinds(oracle_root)
    assert rc == 0, err
    payload = json.loads(out)
    import_row = _row(payload, "import-existing")
    assert import_row["slot"] == "slot-a"
    assert import_row["owner_pid"] == dead["pid"]
    assert import_row["owner_state"] == "dead"
    assert import_row["blocks"] == "disjoint-create-only"
    finish_row = _row(payload, "finish")
    assert finish_row["slot"] == "slot-a"
    assert finish_row["agent"] == "agent-slot-a"
    assert finish_row["owner_pid"] == os.getpid()
    assert finish_row["owner_state"] == "live"
    assert finish_row["blocks"] == "concurrent-mutations"
    result = _rust_all_kinds(rust_root)
    assert result.returncode == 0, result.stderr
    assert _scrub_report(result.stdout, rust_root) == _scrub_report(out, oracle_root)


@pytest.mark.ordinary_environment(reason="seal liveness is judged by host-visible process IDs (#2065)")
def test_all_kinds_reports_dead_seal_as_nonblocking_in_both_editions(
    tmp_path: Path,
) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    dead = _dead_identity()
    _write_dead_operator_seal(rust_root, dead)
    _write_dead_operator_seal(oracle_root, dead)
    rc, out, err = _python_main_all_kinds(oracle_root)
    assert rc == 0, err
    payload = json.loads(out)
    assert payload["blocking"] is False
    seal_row = _row(payload, "validate-batch-seal")
    assert seal_row["owner_state"] == "dead"
    assert seal_row["blocks"] == "none"
    result = _rust_all_kinds(rust_root)
    assert result.returncode == 0, result.stderr
    assert _scrub_report(result.stdout, rust_root) == _scrub_report(out, oracle_root)


def test_adopt_proceeds_beside_disjoint_live_seal_and_the_all_kinds_report(
    tmp_path: Path,
) -> None:
    oracle_root = _transfer_fixture(tmp_path / "oracle", None)
    seal = _write_seal(oracle_root, _live_identity(os.getpid()))
    sealed = seal.read_bytes()
    # The seal covers a validate target, never this agent slot: the adopt
    # proceeds beside it (#1869) instead of refusing with the seal text.
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(oracle_root), "--machine", "node-a",
                "adopt", "slot-a", "--agent", "agent-slot-a",
                "--owner-pid", str(os.getpid()), "--expected-generation", "1",
            ]
        )
    assert rc == 0, err.getvalue()
    assert "proceeding beside the validation-batch seal" in err.getvalue()
    assert seal.read_bytes() == sealed
    # The default classify seal refusal keeps its text and gains the pointer,
    # in both editions.
    rc_c, _out_c, err_c = _python_main_classify(oracle_root)
    assert rc_c == 3, err_c
    assert "interrupted validation-batch seal recorded" in err_c
    assert "classify-create-journals --all-kinds" in err_c
    rust_root = _fixture(tmp_path / "rust")
    _write_seal(rust_root, _live_identity(os.getpid()))
    result = _rust_classify(rust_root, fmt="json")
    assert result.returncode == 3, result.stderr
    assert "interrupted validation-batch seal recorded" in result.stderr
    assert "classify-create-journals --all-kinds" in result.stderr


def test_classify_without_slot_or_agent_requires_all_kinds(
    tmp_path: Path,
) -> None:
    oracle_root = _fixture(tmp_path / "oracle")
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = wrkslots_cli.main(
            [
                "--project-root", str(oracle_root), "--machine", "node-a",
                "classify-create-journals", "--slot-type", "agent",
            ]
        )
    assert rc == 3, err.getvalue()
    assert "requires SLOT and --agent" in err.getvalue()
    result = subprocess.run(
        [
            str(rust_wrkslotsd()), "classify-create-journals",
            "--machine", "node-a", "--root", str(oracle_root), "--format", "json",
        ],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=dict(os.environ),
    )
    assert result.returncode == 1, result.stderr
    assert "requires SLOT and --agent" in result.stderr


def test_wide_fs_id_round_trips_in_python(tmp_path: Path) -> None:
    root = _fixture(tmp_path / "root")
    slot_dir = root / "worktrees" / "validate" / "target"
    slot_dir.mkdir(parents=True, exist_ok=True)
    info = slot_dir.stat()
    config = wrkslots_cli._load_config(str(root), "node-a")
    _slot, _gen, target = wrkslots_cli._private_cleanup_target_from_obj(
        config,
        {"slot": "target", "generation": 1, "path": "worktrees/validate/target",
         "original_mode": 0o755, "identity": [info.st_dev, info.st_ino, 0o40755],
         "fs_id": 17679763788836989252},
        "target",
    )
    assert target.fs_id == 17679763788836989252
