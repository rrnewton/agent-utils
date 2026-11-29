"""A failed create blocks only its own slot (#2457).

A create whose post-provision hook failed leaves a CREATE journal
recording the failure. Other slots' mutations step past it with a
note; the failed slot itself refuses with the cleanup command, and
status lists it as a failed create.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import command, create, make_project


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def _project_with_failed_create(tmp_path: Path) -> Path:
    project, _repository, _remote = make_project(
        tmp_path, post_provision_hooks=("false",)
    )
    failed = create(project, slot="badslot", agent="agent-bad")
    assert failed.returncode != 0, failed.stdout
    config = wrkslots._load_config(str(project), "testhost")
    journals = list(config.control.glob("CREATE.*.journal"))
    assert len(journals) == 1, journals
    # Later creates use a working hook; the failed journal keeps the
    # hooks it recorded.
    config_path = project / ".wrkslots.yml"
    text = config_path.read_text()
    assert "false" in text
    config_path.write_text(text.replace("false", "true"))
    return project


def test_other_slots_proceed_beside_failed_create(tmp_path: Path) -> None:
    project = _project_with_failed_create(tmp_path)
    made = create(project, slot="goodslot", agent="agent-good", branch="codex/good")
    assert made.returncode == 0, made.stderr
    assert "badslot" in made.stderr
    heartbeat = command(
        project, "heartbeat", "goodslot", "--agent", "agent-good",
        "--owner-pid", str(__import__("os").getpid()), "--expected-generation", "1",
    )
    assert heartbeat.returncode == 0, heartbeat.stderr
    assert "proceeding beside the failed create of slot 'badslot'" in heartbeat.stderr


def test_failed_slot_heartbeat_refuses_with_cleanup(tmp_path: Path) -> None:
    project = _project_with_failed_create(tmp_path)
    heartbeat = command(
        project, "heartbeat", "badslot", "--agent", "agent-bad",
        "--owner-pid", str(__import__("os").getpid()), "--expected-generation", "1",
    )
    assert heartbeat.returncode != 0
    assert "failed create" in heartbeat.stderr
    assert "--abort-create" in heartbeat.stderr
    assert "badslot" in heartbeat.stderr


def test_status_lists_failed_create_and_cleanup_clears_it(
    tmp_path: Path,
) -> None:
    project = _project_with_failed_create(tmp_path)
    status = command(project, "status", "--format", "json")
    assert status.returncode == 0, status.stderr
    payload = json.loads(status.stdout)
    text = json.dumps(payload)
    assert "failed-create" in text
    assert "--abort-create" in text
    cleanup = command(
        project, "recover", "--slot", "badslot", "--abort-create",
        "--coordinator-pid", str(__import__("os").getpid()),
    )
    assert cleanup.returncode == 0, cleanup.stderr
    config = wrkslots._load_config(str(project), "testhost")
    assert not list(config.control.glob("CREATE.*.journal"))


def test_failed_create_step_past_matches_rust(tmp_path: Path) -> None:
    """Differential (#2457): Rust heartbeat steps past the same journal."""

    import os
    import subprocess

    from wrkslots.tests.rust_binary import rust_wrkslotsd

    project = _project_with_failed_create(tmp_path)
    made = create(project, slot="goodslot", agent="agent-good", branch="codex/good")
    assert made.returncode == 0, made.stderr
    env = dict(os.environ, WRKSLOTSD_FIXTURE_WRITER="1")
    good = subprocess.run(
        [
            str(rust_wrkslotsd()), "heartbeat", "goodslot",
            "--agent", "agent-good", "--owner-pid", str(os.getpid()),
            "--expected-generation", "1", "--root", str(project),
        ],
        capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert good.returncode == 0, good.stderr
    bad = subprocess.run(
        [
            str(rust_wrkslotsd()), "heartbeat", "badslot",
            "--agent", "agent-bad", "--owner-pid", str(os.getpid()),
            "--expected-generation", "1", "--root", str(project),
        ],
        capture_output=True, text=True, check=False, timeout=300, env=env,
    )
    assert bad.returncode != 0
    assert "failed create" in bad.stderr
    assert "--abort-create" in bad.stderr


def test_live_create_still_blocks_other_writers(tmp_path: Path) -> None:
    """A running (not failed) create journal keeps busy behaviour."""

    project, _repository, _remote = make_project(tmp_path)
    config = wrkslots._load_config(str(project), "testhost")
    record = {
        "schema": wrkslots.SCHEMA,
        "kind": "create",
        "machine": "testhost",
        "slot": "livingslot",
        "hook_failure": {
            "checkout": "product",
            "hook_index": 0,
            "command": "true",
            "status": "running",
        },
    }
    path = wrkslots._create_journal_path(config, "livingslot", "testhost")
    path.write_text(json.dumps(record))
    with pytest.raises(wrkslots.Refusal) as caught:
        wrkslots._assert_no_journal(config, target_slot="otherslot")
    assert caught.value.refusal_class != "operator" or "failed create" not in str(
        caught.value
    )
