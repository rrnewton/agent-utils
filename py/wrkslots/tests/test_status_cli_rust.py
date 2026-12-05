"""Differential: wrkslotsd status-text against the Python status command.

#562 rust-primary-wrkslots soak slice: the Python `status` envelope
(schema/project/worktrees/control/layout/journals/registry_storage)
and its human form, at parity, so the soak launcher can run status
in Rust in both formats. Storage inconsistencies come from the real
filesystem/Git censuses on this fixture (missing slot directories).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from typing import cast

from wrkslots.tests.test_status_state_rust import _fixture, _root

from wrkslots.tests.rust_binary import rust_wrkslotsd


AU_ROOT = Path(__file__).resolve().parents[3]


def _python(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(AU_ROOT / "py")
    return subprocess.run(
        ["python3", "-m", "wrkslots", "--project-root", str(root), "status", *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900, env=env,
    )


def _rust(root: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(rust_wrkslotsd()), "status-text", "--root", str(root), *args],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
    )


def _normalized(document: dict[str, object]) -> dict[str, object]:
    active = cast(list[dict[str, object]], document["active"])
    for record in active:
        age = cast(int, record.pop("heartbeat_age_seconds"))
        assert age >= 0
    return document


def test_status_json_envelope_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root, "--format", "json")
    rust_result = _rust(root, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    # The fixture's slot directories do not exist: both editions must
    # report the storage drift, not an empty list.
    assert python_document["registry_storage_state"] == "inconsistent"
    assert rust_document["registry_storage_inconsistencies"]


def test_status_human_form_matches_python(tmp_path: Path) -> None:
    root = _root(tmp_path)
    _fixture(root)
    python_result = _python(root)
    rust_result = _rust(root)
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    # Heartbeat ages move with the clock; compare everything else.
    def scrub(text: str) -> list[str]:
        lines = []
        for line in text.splitlines():
            if "heartbeat_age=" in line:
                head, _, rest = line.partition("heartbeat_age=")
                _, _, tail = rest.partition("s ")
                line = f"{head}heartbeat_age=<age>s {tail}"
            lines.append(line)
        return lines

    assert scrub(rust_result.stdout) == scrub(python_result.stdout)


#: Rewrites the first registered row's task, as a writer landing mid-read would (#1200).
CHANGE_FIRST_TASK = """
import json, sys
from pathlib import Path
shard = Path(sys.argv[1])
document = json.loads(shard.read_text())
document["slots"][0]["task"] = "changed while measuring"
document["revision"] += 1
shard.write_text(json.dumps(document))
"""


def change_mid_read_env(root: Path, tmp_path: Path) -> dict[str, str]:
    """The environment that lands CHANGE_FIRST_TASK after a Rust reader's first measurement."""
    script = tmp_path / "change-first-task.py"
    script.write_text(CHANGE_FIRST_TASK)
    shard = root / "worktrees" / "ACTIVE.node-a.json"
    return {
        **os.environ,
        "WRKSLOTS_TEST_REGISTRY_CHANGE": f"{sys.executable} {script} {shard}",
    }


def test_status_publishes_the_registry_after_a_change_mid_read_like_python(
    tmp_path: Path,
) -> None:
    """#1200 rust-status-consistency: a report never mixes two instants of the registry."""
    root = _root(tmp_path)
    _fixture(root)
    rust_result = subprocess.run(
        [str(rust_wrkslotsd()), "status-text", "--root", str(root), "--format", "json"],
        cwd=AU_ROOT, capture_output=True, text=True, check=False, timeout=900,
        env=change_mid_read_env(root, tmp_path),
    )
    assert rust_result.returncode == 0, rust_result.stderr
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    first = cast(list[dict[str, object]], rust_document["active"])[0]
    assert first["task"] == "changed while measuring", first
    # Re-measured from the registry as it is now: the report Python makes of it.
    python_result = _python(root, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)


def test_status_interrupted_journal_matches_python(tmp_path: Path) -> None:
    """#1700: a dead actor's finish reads INTERRUPTED in both editions."""
    from wrkslots.tests.test_lifecycle import (
        create,
        make_project,
        prepare_removal_journal,
    )

    project, _repository, _remote = make_project(tmp_path)
    assert create(project).returncode == 0
    journal = prepare_removal_journal(project)
    raw = json.loads(journal.read_text(encoding="utf-8"))

    python_result = _python(project, "--format", "json")
    rust_result = _rust(project, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    fields = ("slot", "kind", "schema", "actor_pid", "alive", "state", "recover_command")
    python_reports = cast(list[dict[str, object]], python_document["interrupted_journals"])
    rust_reports = cast(list[dict[str, object]], rust_document["interrupted_journals"])
    assert [
        {key: report[key] for key in fields} for report in python_reports
    ] == [{key: report[key] for key in fields} for report in rust_reports]
    (report,) = python_reports
    assert report["slot"] == "slot01"
    assert report["kind"] == "finish"
    assert report["alive"] is False
    assert report["actor_pid"] == raw["owner"]["pid"]

    python_human = _python(project)
    rust_human = _rust(project)
    assert python_human.returncode == 0, python_human.stderr
    assert rust_human.returncode == 0, rust_human.stderr
    for line in python_human.stdout.splitlines():
        if line.startswith("INTERRUPTED"):
            assert "alive=false" in line
            assert any(
                candidate.startswith("INTERRUPTED slot=slot01 kind=finish")
                and "alive=false" in candidate
                for candidate in rust_human.stdout.splitlines()
            )


def live_nested_host(tmp_path: Path) -> tuple[Path, dict[str, Path]]:
    """#2790: slot01 with a live owner and liveness alive, hosting nested worktrees."""

    import shutil

    from wrkslots import cli as wrkslots_cli
    from wrkslots.tests.test_lifecycle import create, git, make_project

    project, repository, _remote = make_project(tmp_path)
    made = create(project)
    assert made.returncode == 0, made.stderr
    config = wrkslots_cli._load_config(str(project), "testhost")
    record = wrkslots_cli._find_record(wrkslots_cli._load_active(config), "slot01")
    base = config.root / record.checkouts[0].path / ".muse" / "worktrees"
    trees = {"x": base / "lane-x", "y": base / "lane-y"}
    trees["z"] = trees["y"] / ".muse" / "worktrees" / "land-check"
    trees["gone"] = trees["y"] / ".muse" / "worktrees" / "gone"
    base.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "-b", "lane/x", str(trees["x"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["y"]), "HEAD")
    trees["z"].parent.mkdir(parents=True)
    git(repository, "worktree", "add", "-q", "--detach", str(trees["z"]), "HEAD")
    git(repository, "worktree", "add", "-q", "--detach", str(trees["gone"]), "HEAD")
    shutil.rmtree(trees["gone"])
    return project, trees


def _scrub_ages(text: str) -> list[str]:
    lines = []
    for line in text.splitlines():
        if "heartbeat_age=" in line:
            head, _, rest = line.partition("heartbeat_age=")
            _, _, tail = rest.partition("s ")
            line = f"{head}heartbeat_age=<age>s {tail}"
        lines.append(line)
    return lines


def test_status_nested_rows_match_python(tmp_path: Path) -> None:
    """#2790: a live-owned slot's nested worktrees are rows in both editions."""

    project, trees = live_nested_host(tmp_path)
    python_result = _python(project, "--format", "json")
    rust_result = _rust(project, "--format", "json")
    assert python_result.returncode == 0, python_result.stderr
    assert rust_result.returncode == 0, rust_result.stderr
    python_document = cast(dict[str, object], json.loads(python_result.stdout))
    rust_document = cast(dict[str, object], json.loads(rust_result.stdout))
    assert _normalized(rust_document) == _normalized(python_document)
    (row,) = [
        item
        for item in cast(list[dict[str, object]], rust_document["active"])
        if item["slot"] == "slot01"
    ]
    assert [item["path"] for item in cast(list[dict[str, object]], row["nested_worktrees"])] == [
        str(trees["x"]), str(trees["y"]), str(trees["z"]),
    ]
    kinds = [
        item["kind"]
        for item in cast(list[dict[str, object]], rust_document["registry_storage_inconsistencies"])
        if item["slot"] == "slot01"
    ]
    assert kinds == ["nested-registration-absent"]
    python_human = _python(project)
    rust_human = _rust(project)
    assert python_human.returncode == 0, python_human.stderr
    assert rust_human.returncode == 0, rust_human.stderr
    assert _scrub_ages(rust_human.stdout) == _scrub_ages(python_human.stdout)
    assert f"  NESTED path={trees['x']} branch=lane/x depth=1" in rust_human.stdout
