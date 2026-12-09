"""Rust mirror of per-slot build cache roots (#2946)."""

from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

from wrkslots import cli
from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_lifecycle import (
    create,
    finish,
    make_project,
    mark_owner_dead,
    set_liveness,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (#2946)"
)


def _project_with_cache(tmp_path: Path) -> tuple[Path, Path]:
    project, _repository, _remote = make_project(tmp_path)
    base = tmp_path / "targets"
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'build_cache_root: "{base}"\n'
        + 'kache: "opt-in"\n',
        encoding="utf-8",
    )
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    return project, root


def _rust(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [str(rust_wrkslotsd()), *args, "--root", str(root)],
        cwd=root,
        capture_output=True,
        text=True,
        check=False,
        timeout=600,
        env=env,
    )


def test_rust_status_reports_same_root(tmp_path: Path) -> None:
    project, root = _project_with_cache(tmp_path)
    result = _rust(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert str(root) in result.stdout


def test_rust_remove_deletes_root(tmp_path: Path) -> None:
    project, root = _project_with_cache(tmp_path)
    (root / "cargo").mkdir(parents=True)
    (root / "cargo" / "artifact").write_bytes(b"x")
    finished = finish(project, "slot01", agent="agent-1")
    assert finished.returncode == 0, finished.stdout + finished.stderr
    mark_owner_dead(project)
    set_liveness(project, "dead")
    removed = _rust(
        project,
        "remove",
        "slot01",
        "--coordinator-pid",
        str(os.getpid()),
        "--expected-generation",
        "1",
    )
    assert removed.returncode == 0, removed.stdout + removed.stderr
    assert not root.exists()


def test_rust_none_disables_root(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8") + 'build_cache_root: "none"\n',
        encoding="utf-8",
    )
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    result = _rust(project, "status", "--slot", "slot01", "--format", "json")
    assert result.returncode == 0, result.stdout + result.stderr
    assert '"build_cache_root": null' in result.stdout


def test_rust_config_accepts_keys(tmp_path: Path) -> None:
    project, _root = _project_with_cache(tmp_path)
    result = _rust(project, "status")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "slot01" in result.stdout
