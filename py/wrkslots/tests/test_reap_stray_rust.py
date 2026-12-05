"""Differential: wrkslotsd reap-stray-worktrees against Python (#775)."""

from __future__ import annotations

import json
import os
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
from wrkslots.tests.test_create_text_rust import _fixture, _git, _python_create


AU_ROOT = Path(__file__).resolve().parents[3]
_HEX40 = re.compile(r"\b[0-9a-f]{40}\b")


def _rust(root: Path, upstream: Path, *, apply: bool, fmt: str) -> subprocess.CompletedProcess[str]:
    args = [
        str(rust_wrkslotsd()), "reap-stray-worktrees",
        "--repository", str(upstream), "--root", str(root), "--format", fmt,
    ]
    if apply:
        args.append("--apply")
    return subprocess.run(args, cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=dict(os.environ))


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


def _absent_shape(base: Path) -> tuple[Path, Path, Path, Path, Path]:
    root = _fixture(base)
    rc, _out, err = _python_create(root, fmt="json")
    assert rc == 0, err
    slot_checkout = root / "worktrees" / "slot-b" / "repo"
    gone = _absent_worktree(base, "gone-stray")
    foreign = _absent_worktree(base, "gone-foreign", lock_reason="keep me")
    own_locked = _absent_worktree(base, "gone-own", lock_reason="in worktrees image")
    return root, slot_checkout, gone, foreign, own_locked


def _outcomes(payload: dict[str, list[dict[str, str]]]) -> dict[str, str]:
    outcomes = {Path(row["path"]).name: row["outcome"] for row in payload["stray"]}
    outcomes.update(
        {Path(row["path"]).name: row["outcome"] for row in payload["retained"]}
    )
    return outcomes


def test_reap_absent_stray_rust_matches_python(tmp_path: Path) -> None:
    # #2497/S3: both editions retire exactly the absent stray's own
    # registration. The momentarily absent owned sibling and the
    # foreign-locked entry survive; outcomes agree across editions.
    rust_root, rust_slot, rust_gone, rust_foreign, rust_own = _absent_shape(
        tmp_path / "rust"
    )
    oracle_root, oracle_slot, _o_gone, _o_foreign, _o_own = _absent_shape(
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
    expected = {
        "gone-stray": "reaped",
        "gone-own": "reaped",
        "gone-foreign": "retained-registration-kept",
    }
    assert _outcomes(oracle_payload) == expected
    assert _outcomes(rust_payload) == expected
    for base, slot, gone, foreign, own in (
        (tmp_path / "rust", rust_slot, rust_gone, rust_foreign, rust_own),
        (tmp_path / "oracle", oracle_slot, _o_gone, _o_foreign, _o_own),
    ):
        after = _admin_snapshot(base / "upstream-repo")
        assert str(slot.resolve()) in after
        assert str(foreign.resolve()) in after
        assert str(gone.resolve()) not in after
        assert str(own.resolve()) not in after


def test_reap_stray_rust_apply_reaps(tmp_path: Path) -> None:
    rust_root = _fixture(tmp_path / "rust")
    stray = _stray(tmp_path / "rust")
    upstream = tmp_path / "rust" / "upstream-repo"
    result = _rust(rust_root, upstream, apply=True, fmt="json")
    assert result.returncode == 0, result.stderr
    assert '"reaped"' in result.stdout
    assert not stray.exists()
