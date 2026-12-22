"""Rust mirror of per-slot build cache roots (#2946)."""

from __future__ import annotations

import json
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
    # The daemon's custody setup creates the store (#2946).
    (tmp_path / "kache-store").mkdir()
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + f'build_cache_root: "{base}"\n'
        + 'kache: "opt-in"\n'
        + f'kache_store: "{tmp_path / "kache-store"}"\n',
        encoding="utf-8",
    )
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    config = cli._load_config(str(project), "testhost")
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    return project, root


def _rust(
    root: Path, *args: str, env_extra: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    env.update(env_extra or {})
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


def test_rust_a_provisioned_slot_finishes_and_is_removed(tmp_path: Path) -> None:
    # The Rust lifecycle over strict-provision's shape (#3333), which
    # stays with Python: the cargo directory and the exact build-out
    # link stand as it leaves them. The contents check alone passed
    # while storage_state's census called the link an unexpected
    # entry and remove_write's fenced check required the checkouts
    # exactly, so status, finish and remove all run here for real.
    project, root = _project_with_cache(tmp_path)
    (root / "cargo").mkdir(parents=True)
    (root / "cargo" / "artifact").write_bytes(b"built")
    sibling = root.parent / "slot02"
    (sibling / "cargo").mkdir(parents=True)
    (sibling / "cargo" / "keep").write_bytes(b"sibling")
    config = cli._load_config(str(project), "testhost")
    slot_dir = cli._slot_directory(config, "slot01")
    link = slot_dir / "build-out"
    link.symlink_to(root)

    def rust_finish() -> subprocess.CompletedProcess[str]:
        return _rust(
            project,
            "finish",
            "slot01",
            "--agent",
            "agent-1",
            "--owner-pid",
            str(os.getpid()),
            "--expected-generation",
            "1",
            "--validation",
            "pytest",
        )

    status = _rust(project, "status", "--format", "json")
    assert status.returncode == 0, status.stdout + status.stderr
    assert json.loads(status.stdout)["registry_storage_inconsistencies"] == []

    # A sibling target still refuses, and leaves the slot standing.
    link.unlink()
    link.symlink_to(sibling)
    refused = rust_finish()
    assert refused.returncode != 0
    assert "build-out" in refused.stdout + refused.stderr
    assert (slot_dir / "product").is_dir()
    link.unlink()
    link.symlink_to(root)

    finished = rust_finish()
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
    assert not slot_dir.exists()
    # Removal's cache cleanup took this slot's root by identity;
    # the sibling the link never named is untouched. That the
    # disposal itself doesn't follow the link is pinned where the
    # cache can be seen between the two, in finish_write's unit test.
    assert not root.exists()
    assert (sibling / "cargo" / "keep").read_bytes() == b"sibling"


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


def test_rust_env_slot_root_is_not_double_nested(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # No configured base: a box exports the per-slot root itself, and
    # the Rust edition inside the box must derive that same root, not
    # <root>/<project>/<slot>. A plain base and =none keep their meaning.
    project, _repository, _remote = make_project(tmp_path)
    assert create(project, slot="slot01", agent="agent-1", branch="suite/one").returncode == 0
    config = cli._load_config(str(project), "testhost")
    base = tmp_path / "env-targets"
    monkeypatch.setenv("WRKSLOTS_BUILD_CACHE_ROOT", str(base))
    root = cli._slot_build_cache_root(config, "slot01")
    assert root is not None
    for value, expected in (
        (str(root), f'"build_cache_root": "{root}"'),
        (str(base), f'"build_cache_root": "{root}"'),
        ("none", '"build_cache_root": null'),
    ):
        result = _rust(
            project,
            "status",
            "--slot",
            "slot01",
            "--format",
            "json",
            env_extra={"WRKSLOTS_BUILD_CACHE_ROOT": value},
        )
        assert result.returncode == 0, result.stdout + result.stderr
        assert expected in result.stdout, result.stdout
