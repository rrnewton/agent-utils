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


def test_rust_build_cache_admission_matches_python(tmp_path: Path) -> None:
    project, root = _project_with_cache(tmp_path)
    (root / "buck-out").mkdir(parents=True)
    artifact = root / "buck-out" / "artifact"
    artifact.write_bytes(b"active")
    huge = 10**15
    config_path = project / ".wrkslots.yml"
    config_path.write_text(
        config_path.read_text(encoding="utf-8")
        + 'min_wrkslots_version: "0.18.0"\n'
        + "build_cache_admission: {"
        + 'semantics: "marginal-only", '
        + f"new_step_floor_bytes: {huge}, pause_floor_bytes: {huge - 1}, "
        + f"hard_stop_floor_bytes: {huge - 2}, agent_reservation_bytes: 128, "
        + "validate_reservation_bytes: 64}\n",
        encoding="utf-8",
    )
    validated = _rust(project, "validate-config")
    assert validated.returncode == 0, validated.stdout + validated.stderr
    assert json.loads(validated.stdout)["build_cache_admission"] == {
        "semantics": "marginal-only",
        "new_step_floor_bytes": huge,
        "pause_floor_bytes": huge - 1,
        "hard_stop_floor_bytes": huge - 2,
        "agent_reservation_bytes": 128,
        "validate_reservation_bytes": 64,
    }
    refused = _rust(
        project,
        "create",
        "slot02",
        "--slot-type",
        "agent",
        "--coordinator-authorized",
        "--agent",
        "agent-2",
        "--task",
        "task-slot02",
        "--purpose",
        "test slot02",
        "--owner-pid",
        str(os.getpid()),
        "--coordinator-pid",
        str(os.getpid()),
        "--repo",
        "product=repo",
        "--branch",
        "product=suite/two",
        "--override-disk-floor",
        # Native create refuses a configured shard that isn't this
        # host long before admission, and no fixture here pins one.
        "--machine",
        "testhost",
    )
    assert refused.returncode != 0
    assert "build cache admission refuses a new agent slot" in refused.stderr
    assert "state hard-stop" in refused.stderr
    assert "--override-disk-floor does not bypass" in refused.stderr
    assert not (project / "worktrees" / "slot02").exists()
    assert artifact.read_bytes() == b"active"
    audit = _rust(project, "audit", "--format", "json")
    assert audit.returncode in (0, 1), audit.stdout + audit.stderr
    cache_disk = json.loads(audit.stdout)["build_cache_disk"]
    assert cache_disk["state"] == "hard-stop"
    assert cache_disk["agent_reservation_bytes"] == 128
    assert cache_disk["validate_reservation_bytes"] == 64

    # The version floor and the floor order refuse by the same names.
    text = config_path.read_text(encoding="utf-8")
    config_path.write_text(
        text.replace('min_wrkslots_version: "0.18.0"\n', ""), encoding="utf-8"
    )
    refused = _rust(project, "validate-config")
    assert refused.returncode != 0
    assert "requires min_wrkslots_version 0.18.0" in refused.stderr
    config_path.write_text(
        text.replace(f"pause_floor_bytes: {huge - 1}", f"pause_floor_bytes: {huge}"),
        encoding="utf-8",
    )
    refused = _rust(project, "validate-config")
    assert refused.returncode != 0
    assert "hard-stop < pause < new-step" in refused.stderr
    # So do a missing marginal-only sign-off and the ignorable fence.
    for broken, message in (
        (
            text.replace('"marginal-only"', '"aggregate-ledger"'),
            'semantics must be "marginal-only"',
        ),
        (
            text + "ignorable_keys: [build_cache_admission]\n",
            "ignorable_keys must not list build_cache_admission",
        ),
    ):
        config_path.write_text(broken, encoding="utf-8")
        refused = _rust(project, "validate-config")
        assert refused.returncode != 0
        assert message in refused.stderr, refused.stdout + refused.stderr
