"""Differential: wrkslotsd reap-stray-worktrees against Python (#775)."""

from __future__ import annotations

import json
import os
import shutil
import re
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots_cli
from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_reap_stray_worktrees import (
    _absent_worktree,
    _active_record,
    _admin_snapshot,
    _archived_record,
    _gone_archived_record,
    _run,
    _stray,
    _write_registry,
)
from wrkslots.tests.test_create_text_rust import _fixture, _git, _python_create, _repo


AU_ROOT = Path(__file__).resolve().parents[3]
_HEX40 = re.compile(r"\b[0-9a-f]{40}\b")


def _rust(root: Path, upstream: Path, *, apply: bool, fmt: str, wait_lock: str | None = None) -> subprocess.CompletedProcess[str]:
    args = [
        str(rust_wrkslotsd()), "reap-stray-worktrees",
        "--repository", str(upstream), "--root", str(root), "--format", fmt,
    ]
    if apply:
        args.append("--apply")
    env = dict(os.environ)
    if wait_lock is not None:
        env["WRKSLOTS_WAIT_LOCK"] = wait_lock
    return subprocess.run(args, cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env)


def _norm(text: str, root: Path) -> str:
    # The two fixture repositories are committed a moment apart, so their HEAD
    # hashes differ whenever creation crosses a second boundary (#827).
    return _HEX40.sub("HEAD", text.replace(str(root), "ROOT").replace(str(root.parent), "BASE"))


def _assert_output_head(text: str, upstream: Path) -> None:
    # Normalizing every 40-hex token to HEAD would also erase a wrong HEAD,
    # so first pin the identity: the plan must name exactly this fixture's
    # own HEAD and nothing else.
    head = _git(upstream, "rev-parse", "HEAD").strip()
    tokens = set(_HEX40.findall(text))
    assert tokens == {head}, f"plan names {sorted(tokens)}, fixture HEAD is {head}"


def test_reap_stray_rust_plan_matches_python(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    rust_stray = _stray(tmp_path / "rust")
    _stray(tmp_path / "oracle")
    rc, out = _run(oracle_root, apply=False)
    assert rc == 0
    result = _rust(rust_root, tmp_path / "rust" / "upstream-repo", apply=False, fmt="human")
    assert result.returncode == 0, result.stderr
    _assert_output_head(result.stdout, tmp_path / "rust" / "upstream-repo")
    _assert_output_head(out, tmp_path / "oracle" / "upstream-repo")
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    assert rust_stray.exists()


def test_reap_stray_plan_with_wrong_head_is_caught(tmp_path: Path) -> None:
    # Negative control: a plan naming a different valid HEAD must fail the
    # identity assertion even though normalization alone compares it equal.
    rust_root = _fixture(tmp_path / "rust")
    _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    result = _rust(rust_root, upstream, apply=False, fmt="human")
    assert result.returncode == 0, result.stderr
    head = _git(upstream, "rev-parse", "HEAD").strip()
    wrong = "0" * 40 if head != "0" * 40 else "1" * 40
    forged = _HEX40.sub(wrong, result.stdout)
    assert _norm(forged, rust_root) == _norm(result.stdout, rust_root)
    with pytest.raises(AssertionError):
        _assert_output_head(forged, upstream)


def test_reap_stray_rust_report_skips_unresolvable_archive(tmp_path: Path) -> None:
    # #1433: both editions name and skip an archived row whose source
    # repository is gone in report mode, and refuse it with --apply.
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _stray(tmp_path / "rust")
    _stray(tmp_path / "oracle")
    for root in (rust_root, oracle_root):
        _write_registry(
            root,
            active=[],
            archived=[
                _archived_record("slot-old"),
                _gone_archived_record("slot-gone"),
            ],
        )
    rc, out = _run(oracle_root, apply=False)
    assert rc == 0
    result = _rust(rust_root, tmp_path / "rust" / "upstream-repo", apply=False, fmt="human")
    assert result.returncode == 0, result.stderr
    assert "UNRESOLVABLE-ARCHIVE: machine=node-a slot=slot-gone" in result.stdout
    assert _norm(result.stdout, rust_root) == _norm(out, oracle_root)
    # --apply skips and names it too, and still reaps the stray.
    applied = _rust(rust_root, tmp_path / "rust" / "upstream-repo", apply=True, fmt="human")
    assert applied.returncode == 0, applied.stderr
    assert "UNRESOLVABLE-ARCHIVE: machine=node-a slot=slot-gone" in applied.stdout


def test_reap_stray_rust_refuses_active_record_with_deleted_repository(
    tmp_path: Path,
) -> None:
    # #1433: an active row whose repository is gone refuses in both
    # editions and both modes.
    rust_root = _fixture(tmp_path / "rust")
    oracle_root = _fixture(tmp_path / "oracle")
    _stray(tmp_path / "rust")
    _stray(tmp_path / "oracle")
    for root in (rust_root, oracle_root):
        _write_registry(
            root,
            active=[_active_record("slot-live", "../gone-source")],
            archived=[_gone_archived_record("slot-gone")],
        )
    for apply in (False, True):
        with pytest.raises(wrkslots_cli.Refusal, match="does not exist"):
            _run(oracle_root, apply=apply)
        result = _rust(
            rust_root, tmp_path / "rust" / "upstream-repo", apply=apply, fmt="human"
        )
        assert result.returncode != 0
        assert "does not exist or cannot be resolved" in result.stderr


def _absent_shape(
    base: Path,
) -> tuple[Path, Path, Path, Path, Path, Path, Path, Path]:
    root = _fixture(base)
    rc, _out, err = _python_create(root, fmt="json")
    assert rc == 0, err
    slot_checkout = root / "worktrees" / "slot-b" / "repo"
    nested = slot_checkout / ".muse" / "worktrees" / "nested-wt"
    nested.parent.mkdir(parents=True)
    _git(
        base / "upstream-repo",
        "worktree",
        "add",
        "-q",
        "-b",
        "nested-work",
        str(nested),
        "HEAD",
    )
    gone = _absent_worktree(base, "gone-stray")
    gone_two = _absent_worktree(base, "gone-stray-two")
    foreign = _absent_worktree(base, "gone-foreign", lock_reason="keep me")
    own_locked = _absent_worktree(base, "gone-own", lock_reason="in worktrees image")
    second = base / "second-repo"
    _repo(second)
    second_gone = base / "second-gone"
    _git(second, "worktree", "add", "-q", "-b", "second-work", str(second_gone), "HEAD")
    shutil.rmtree(second_gone)
    clean = _stray(base)
    return root, slot_checkout, nested, gone, gone_two, foreign, own_locked, clean


def _outcomes(payload: dict[str, list[dict[str, str]]]) -> dict[str, str]:
    outcomes = {Path(row["path"]).name: row["outcome"] for row in payload["stray"]}
    outcomes.update(
        {Path(row["path"]).name: row["outcome"] for row in payload["retained"]}
    )
    return outcomes


def test_reap_absent_stray_kept_by_name_in_both_editions(tmp_path: Path) -> None:
    # #2641/#2497: neither edition retires an unowned invisible
    # registration; both name it (Python behind its storage
    # proofs) and delete no absent admin directory, while the
    # clean present stray in the same repository is reaped (a
    # repository-wide prune would have dropped the invisible
    # unlocked ones with it). Momentarily absent owned and nested
    # registrations and a second repository's absent registration
    # survive in both.
    rust_root, rust_slot, rust_nested, *_rust_rest, rust_clean = _absent_shape(
        tmp_path / "rust"
    )
    oracle_root, oracle_slot, _o_nested, *_o_rest, oracle_clean = _absent_shape(
        tmp_path / "oracle"
    )
    for slot in (rust_slot, oracle_slot):
        slot.rename(slot.with_name("repo-aside"))
    try:
        rc, out = _run(oracle_root, apply=True, fmt="json")
        oracle_payload = json.loads(out)
        result = _rust(
            rust_root, tmp_path / "rust" / "upstream-repo", apply=True, fmt="json"
        )
    finally:
        for slot in (rust_slot, oracle_slot):
            slot.with_name("repo-aside").rename(slot)
    assert rc == 1
    assert result.returncode == 1, result.stderr
    rust_payload = json.loads(result.stdout)
    wanted = {
        "gone-stray": "retained-absent-unowned",
        "gone-stray-two": "retained-absent-unowned",
        "gone-foreign": "retained-locked",
        "gone-own": "retained-locked",
        "stray": "reaped",
    }
    assert _outcomes(oracle_payload) == wanted
    assert _outcomes(rust_payload) == wanted
    for payload in (oracle_payload, rust_payload):
        assert [row["outcome"] for row in payload["stray"]] == ["reaped"]
        absent = [
            row for row in payload["retained"]
            if row["outcome"] == "retained-absent-unowned"
        ]
        assert len(absent) == 2
        assert all("Remedy:" in row["reason"] for row in absent)
    rust_after = _admin_snapshot(tmp_path / "rust" / "upstream-repo")
    for survivor in (rust_slot, rust_nested, *_rust_rest):
        assert str(survivor.resolve()) in rust_after
    oracle_after = _admin_snapshot(tmp_path / "oracle" / "upstream-repo")
    for survivor in (oracle_slot, _o_nested, *_o_rest):
        assert str(survivor.resolve()) in oracle_after
    assert not rust_clean.exists() and not oracle_clean.exists()
    assert str(rust_clean.resolve()) not in rust_after
    assert str(oracle_clean.resolve()) not in oracle_after
    for base in (tmp_path / "rust", tmp_path / "oracle"):
        assert str((base / "second-gone").resolve()) in _admin_snapshot(
            base / "second-repo"
        )


@pytest.mark.skipif(os.geteuid() == 0, reason="chmod 000 does not deny root")
def test_reap_absent_stray_rust_unreadable_parent_refuses(tmp_path: Path) -> None:
    # M1/M4: an unreadable parent is not absence: the row is kept
    # unproven by name and its admin directory survives.
    rust_root = _fixture(tmp_path / "rust")
    hidden = _absent_worktree(tmp_path / "rust", "locked-parent/hidden-stray")
    locked_parent = tmp_path / "rust" / "locked-parent"
    locked_parent.chmod(0o000)
    try:
        result = _rust(
            rust_root, tmp_path / "rust" / "upstream-repo", apply=True, fmt="json"
        )
    finally:
        locked_parent.chmod(0o755)
    assert result.returncode == 1, result.stderr
    payload = json.loads(result.stdout)
    assert _outcomes(payload) == {"hidden-stray": "retained-registration-kept"}
    assert "cannot be inspected" in payload["retained"][0]["reason"]
    assert str(hidden.resolve()) in _admin_snapshot(
        tmp_path / "rust" / "upstream-repo"
    )


def test_reap_stray_rust_fails_closed_on_malformed_active(tmp_path: Path) -> None:
    # #2497/S1 N2: an unreadable ACTIVE must refuse the Rust reap,
    # never silently empty the owned set and reap live checkouts.
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    control = rust_root / "worktrees"
    # Coherent shards, so discovery reaches the malformed ACTIVE
    # itself rather than refusing the shard sets first.
    (control / "EVENTS.node-a").mkdir(parents=True, exist_ok=True)
    (control / "ARCHIVED.node-a.json").write_text(
        json.dumps(
            {"schema": 2, "machine": "node-a", "revision": 1, "records": []}
        )
    )
    active = control / "ACTIVE.node-a.json"
    active.write_text("{not json\n")
    result = _rust(
        rust_root, tmp_path / "rust" / "upstream-repo", apply=True, fmt="json"
    )
    assert result.returncode != 0
    assert "ACTIVE.node-a.json" in result.stderr
    assert stray.exists()


def test_reap_stray_rust_refuses_event_only_machine(tmp_path: Path) -> None:
    # S2: a machine with an event log but no ACTIVE shard refuses
    # by name; a missing ACTIVE never means the machine owns
    # nothing, so the present stray survives.
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    control = rust_root / "worktrees"
    (control / "EVENTS.node-a").mkdir(parents=True, exist_ok=True)
    (control / "ARCHIVED.node-a.json").write_text(
        json.dumps(
            {"schema": 2, "machine": "node-a", "revision": 1, "records": []}
        )
    )
    result = _rust(
        rust_root, tmp_path / "rust" / "upstream-repo", apply=True, fmt="json"
    )
    assert result.returncode != 0
    assert "missing active state for machine node-a" in result.stderr
    assert stray.exists()


def test_reap_stray_rust_apply_reaps(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    result = _rust(rust_root, upstream, apply=True, fmt="json")
    assert result.returncode == 0, result.stderr
    assert '"reaped"' in result.stdout
    assert not stray.exists()


def test_reap_dirty_stray_rust_refused_then_clean_reaps(tmp_path: Path) -> None:
    # #2641/#2497: dirty/untracked work the HEAD rescue ref does
    # not cover is refused by name in both modes, never
    # force-removed; cleaning it (the remedy) then reaps.
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    (stray / "file.txt").write_text("edited\n")
    (stray / "untracked.txt").write_text("untracked\n")
    for apply, wanted_rc in ((False, 0), (True, 1)):
        result = _rust(rust_root, upstream, apply=apply, fmt="json")
        assert result.returncode == wanted_rc, result.stderr
        payload = json.loads(result.stdout)
        assert payload["stray"] == []
        row = payload["retained"][0]
        assert row["outcome"] == "retained-dirty"
        for name in ("file.txt", "untracked.txt", "Remedy:"):
            assert name in row["reason"]
        assert (stray / "untracked.txt").read_text() == "untracked\n"
    assert _git(upstream, "for-each-ref", "refs/rescue/wrkslots/") == ""
    _git(stray, "reset", "-q", "--hard", "HEAD")
    (stray / "untracked.txt").unlink()
    result = _rust(rust_root, upstream, apply=True, fmt="json")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()


@pytest.mark.parametrize("bit", ["assume-unchanged", "skip-worktree"])
def test_reap_index_hidden_stray_rust_refused_with_remedy(
    tmp_path: Path, bit: str
) -> None:
    # #2641/#2497: as in Python, status-empty hidden work is
    # retained by name in both modes, never plain-removed.
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    _git(stray, "update-index", f"--{bit}", "file.txt")
    (stray / "file.txt").write_text("hidden work\n")
    assert _git(stray, "status", "--porcelain") == ""
    for apply, wanted_rc in ((False, 0), (True, 1)):
        result = _rust(rust_root, upstream, apply=apply, fmt="json")
        assert result.returncode == wanted_rc, result.stderr
        payload = json.loads(result.stdout)
        assert payload["stray"] == []
        row = payload["retained"][0]
        assert row["outcome"] == "retained-dirty"
        for name in (f"{bit} index state: file.txt", "Remedy:", f"--no-{bit}"):
            assert name in row["reason"]
        assert (stray / "file.txt").read_text() == "hidden work\n"
    assert _git(upstream, "for-each-ref", "refs/rescue/wrkslots/") == ""
    _git(stray, "update-index", f"--no-{bit}", "file.txt")
    _git(stray, "restore", "file.txt")
    result = _rust(rust_root, upstream, apply=True, fmt="json")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()


def test_reap_stray_rust_apply_queues_for_mutation_locks(tmp_path: Path) -> None:
    # #2641/#2497: direct Rust --apply takes the mutation locks
    # before reading journals or ownership (soak routing to
    # Python does not fix the exposed binary); busy locks refuse
    # it with nothing reaped, and it reaps once they free.
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    config = wrkslots_cli._load_config(str(rust_root), "node-a")
    with wrkslots_cli._mutation_locks(config, 0.0):
        result = _rust(rust_root, upstream, apply=True, fmt="json", wait_lock="0")
    assert result.returncode != 0
    assert "lock" in result.stderr.lower(), result.stderr
    assert stray.exists()
    result = _rust(rust_root, upstream, apply=True, fmt="json")
    assert result.returncode == 0, result.stderr
    assert json.loads(result.stdout)["stray"][0]["outcome"] == "reaped"
    assert not stray.exists()
