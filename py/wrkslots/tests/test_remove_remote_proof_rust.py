"""Rust mirror of remove --remote-proof (#2947)."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_remove_remote_proof import (
    _slot_with_network_remote,
    _write_proof,
    _URL,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2947)"
)


def _rust_remove(project: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [
            str(rust_wrkslotsd()),
            "remove",
            "slot01",
            "--coordinator-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            *extra,
            "--root",
            str(project),
        ],
        cwd=project,
        capture_output=True,
        text=True,
        check=False,
        timeout=900,
        env=env,
    )


def test_rust_remove_with_remote_proof(tmp_path: Path) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    proof = _write_proof(tmp_path / "proof.json", _URL, {"refs/heads/main": head})
    removed = _rust_remove(project, "--remote-proof", str(proof))
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not target.exists()


def test_rust_remove_remote_proof_stale_refuses(tmp_path: Path) -> None:
    project, target, head = _slot_with_network_remote(tmp_path)
    stale = _write_proof(
        tmp_path / "stale.json",
        _URL,
        {"refs/heads/main": head},
        captured_at="2020-01-01T00:00:00Z",
    )
    removed = _rust_remove(project, "--remote-proof", str(stale))
    assert removed.returncode != 0
    assert target.exists()
