"""Owner retire of an absent-directory row (#2083).

``remove --retire-absent-row`` deletes only the registry row, only
for the slot's verified live owner (recorded owner process live,
--agent naming the row's agent), only when the slot directory is
wholly absent and no mutation journal is outstanding. Everyone
else, and every other shape, refuses with the row preserved.
"""

from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_lifecycle as t  # type: ignore[import-not-found]  # noqa: E402


def _project(tmp_path: Path) -> Path:
    project: Path
    project, _repository, _remote = t.make_project(tmp_path)
    made = t.create(project)
    assert made.returncode == 0, made.stderr
    slot_dir = project / "worktrees" / "slot01"
    assert slot_dir.is_dir()
    shutil.rmtree(slot_dir)
    return project


def _remove_absent(project: Path, agent: str) -> object:
    return t.command(
        project, "remove", "slot01",
        "--coordinator-pid", str(os.getpid()),
        "--expected-generation", "1",
        "--retire-absent-row", "--agent", agent,
    )


def _slots(project: Path) -> list[str]:
    import json

    active = project / "worktrees" / "ACTIVE.testhost.json"
    payload = json.loads(active.read_text(encoding="utf-8"))
    return sorted(row["slot"] for row in payload["slots"])


def test_live_owner_retires_absent_row(tmp_path: Path) -> None:
    project = _project(tmp_path)
    done = _remove_absent(project, "codex-1")
    assert done.returncode == 0, done.stderr  # type: ignore[attr-defined]
    assert _slots(project) == []


def test_other_agent_cannot_retire_absent_row(tmp_path: Path) -> None:
    project = _project(tmp_path)
    done = _remove_absent(project, "other-agent")
    assert done.returncode == 3, done.stderr  # type: ignore[attr-defined]
    assert "only its own owner" in done.stderr  # type: ignore[attr-defined]
    assert _slots(project) == ["slot01"]


def test_dead_owner_cannot_retire_absent_row(tmp_path: Path) -> None:
    project, _repository, _remote = t.make_project(tmp_path)
    made = t.create(project)
    assert made.returncode == 0, made.stderr
    t.mark_owner_dead(project)
    shutil.rmtree(project / "worktrees" / "slot01")
    done = _remove_absent(project, "codex-1")
    assert done.returncode == 3, done.stderr  # type: ignore[attr-defined]
    assert "not live" in done.stderr  # type: ignore[attr-defined]
    assert _slots(project) == ["slot01"]


def test_present_directory_refuses_absent_row_retire(tmp_path: Path) -> None:
    project, _repository, _remote = t.make_project(tmp_path)
    made = t.create(project)
    assert made.returncode == 0, made.stderr
    done = _remove_absent(project, "codex-1")
    assert done.returncode == 3, done.stderr  # type: ignore[attr-defined]
    assert "is present" in done.stderr  # type: ignore[attr-defined]
    assert _slots(project) == ["slot01"]


def _spawn_sleep() -> object:
    import subprocess

    return subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(3600)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def test_stranger_cannot_retire_absent_row(tmp_path: Path) -> None:
    """Agent name + generation alone prove nothing (B2).

    A caller whose ancestry holds neither the coordinator nor the
    recorded owner refuses, even naming the right agent.
    """

    project = _project(tmp_path)
    stranger = _spawn_sleep()
    try:
        done = t.command(
            project, "remove", "slot01",
            "--coordinator-pid", str(stranger.pid),  # type: ignore[attr-defined]
            "--expected-generation", "1",
            "--retire-absent-row", "--agent", "codex-1",
        )
        assert done.returncode == 3, done.stderr
        assert "ancestry" in done.stderr
        assert _slots(project) == ["slot01"]
    finally:
        t.terminate_process(stranger)  # type: ignore[arg-type]


def test_owner_pid_retires_absent_row_for_foreign_coordinator(
    tmp_path: Path,
) -> None:
    """--owner-pid in ancestry retires despite a foreign coordinator."""

    project = _project(tmp_path)
    coordinator = _spawn_sleep()
    try:
        done = t.command(
            project, "remove", "slot01",
            "--coordinator-pid", str(coordinator.pid),  # type: ignore[attr-defined]
            "--owner-pid", str(os.getpid()),
            "--expected-generation", "1",
            "--retire-absent-row", "--agent", "codex-1",
        )
        assert done.returncode == 0, done.stderr
        assert _slots(project) == []
    finally:
        t.terminate_process(coordinator)  # type: ignore[arg-type]


def test_non_owner_pid_cannot_retire_absent_row(tmp_path: Path) -> None:
    project = _project(tmp_path)
    coordinator = _spawn_sleep()
    recorded_owner = _spawn_sleep()
    try:
        from wrkslots import cli as wrkslots

        t.replace_owner(
            project, wrkslots._read_process_identity(recorded_owner.pid)  # type: ignore[attr-defined]
        )
        done = t.command(
            project, "remove", "slot01",
            "--coordinator-pid", str(coordinator.pid),  # type: ignore[attr-defined]
            "--owner-pid", str(os.getpid()),
            "--expected-generation", "1",
            "--retire-absent-row", "--agent", "codex-1",
        )
        assert done.returncode == 3, done.stderr
        assert "not the assigned owner" in done.stderr
        assert _slots(project) == ["slot01"]
    finally:
        t.terminate_process(coordinator)  # type: ignore[arg-type]
        t.terminate_process(recorded_owner)  # type: ignore[arg-type]


def test_bind_backed_validate_row_refuses_retire_absent_row(
    tmp_path: Path,
) -> None:
    """Bind-backed validate rows retire through absent recovery."""

    import json

    project, _repository, _remote = t.make_project(tmp_path)
    made = t.create(project, slot_type="validate", branch=None)
    assert made.returncode == 0, made.stderr
    shutil.rmtree(project / "worktrees" / "validate" / "slot01")
    config = t.wrkslots._load_config(str(project), "testhost")
    from wrkslots import worktreesimage

    record_file = worktreesimage.record_path(config.control)
    record_file.write_text(
        json.dumps(
            {"binds": {"slot01": {"subvolume": "slot01", "target": "/x"}}}
        ),
        encoding="utf-8",
    )
    done = _remove_absent(project, "codex-1")
    assert done.returncode == 3, done.stderr  # type: ignore[attr-defined]
    assert "validate" in done.stderr  # type: ignore[attr-defined]
    assert _slots(project) == ["slot01"]
