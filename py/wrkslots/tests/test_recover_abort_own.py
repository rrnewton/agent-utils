"""A lane aborts its own half-made create without a coordinator pid (#2017).

Recover ordinarily requires the named coordinator to be an ancestor of
the caller. A lane that created a slot and wants to roll that create
back has no coordinator to name; its authority is the recorded create
journal's owner: the caller must descend from that process identity
(the process lineage that ran `create`), and `_assert_caller_process`
proves that exactly. The hook configuration supplies a hook that only
runs for validate slots, so an agent create never triggers it.
"""

from __future__ import annotations

import os
import subprocess

import pytest
from pathlib import Path

from wrkslots import cli as wrkslots
from wrkslots.tests.test_lifecycle import (
    active_slots,
    checkout,
    command,
    create,
    create_journal_path,
    make_project,
    update_configuration,
)


@pytest.fixture(autouse=True)
def fixture_machine(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("WRKSLOTS_MACHINE", "testhost")


def test_abort_own_create_without_coordinator_pid(tmp_path: Path) -> None:
    project, _repository, _remote = make_project(tmp_path)
    # A hook that fails leaves a half-made create journal behind.
    update_configuration(project, post_provision_hooks=["false"])

    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()

    aborted = wrkslots.main(
        [
            "--project-root",
            str(project),
            "recover",
            "--slot",
            "slot01",
            "--abort-create",
        ]
    )
    assert aborted == 0
    assert active_slots(project) == []
    assert not journal.exists()
    assert not checkout(project).exists()


def _failed_create(tmp_path: Path) -> tuple[Path, Path]:
    project, _repository, _remote = make_project(tmp_path)
    update_configuration(project, post_provision_hooks=["false"])
    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()
    return project, journal


def _recover(project: Path, *extra: str) -> int:
    return wrkslots.main(
        ["--project-root", str(project), "recover", "--slot", "slot01", *extra]
    )


def test_abort_own_create_with_explicit_owner_pid(tmp_path: Path) -> None:
    """#2602: --owner-pid naming the journal owner (this process) aborts."""
    project, journal = _failed_create(tmp_path)

    aborted = _recover(project, "--abort-create", "--owner-pid", str(os.getpid()))

    assert aborted == 0
    assert not journal.exists()
    assert not checkout(project).exists()


def test_abort_own_explicit_owner_pid_refuses_a_guessed_live_pid(
    tmp_path: Path,
) -> None:
    """#2602: a different live process's pid is not the journal owner."""
    project, journal = _failed_create(tmp_path)
    sleeper = subprocess.Popen(["sleep", "60"])
    try:
        denied = _recover(project, "--abort-create", "--owner-pid", str(sleeper.pid))
    finally:
        sleeper.terminate()
        sleeper.wait(timeout=10)

    assert denied != 0
    assert journal.is_file()
    assert checkout(project).exists()


def test_abort_own_explicit_owner_pid_refuses_a_reused_pid_generation(
    tmp_path: Path,
) -> None:
    """#2602: same pid, different start ticks (a reused pid) refuses."""
    project, journal = _failed_create(tmp_path)
    import json

    raw = json.loads(journal.read_text(encoding="utf-8"))
    raw["owner"]["pid"] = os.getpid()
    raw["owner"]["start_ticks"] = int(raw["owner"]["start_ticks"]) + 1
    journal.write_text(json.dumps(raw))

    denied = _recover(project, "--abort-create", "--owner-pid", str(os.getpid()))

    assert denied != 0
    assert journal.is_file()
    assert checkout(project).exists()


def test_owner_pid_does_not_unlock_abort_import_or_resume(
    tmp_path: Path,
) -> None:
    """#2602: the owner proof is scoped to --abort-create only."""
    project, journal = _failed_create(tmp_path)

    assert _recover(project, "--abort-import", "--owner-pid", str(os.getpid())) != 0
    assert _recover(project, "--owner-pid", str(os.getpid())) != 0
    assert journal.is_file()
    assert checkout(project).exists()


@pytest.mark.ordinary_environment(reason="owner liveness is judged by host-visible process IDs (#2065)")
def test_abort_without_coordinator_refuses_a_foreign_journal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    project, _repository, _remote = make_project(tmp_path)
    update_configuration(project, post_provision_hooks=["false"])
    made = create(project)
    assert made.returncode != 0, made.stderr
    journal = create_journal_path(project)
    assert journal.is_file()

    # Rewrite the recorded owner to a process identity not in the
    # invoking process ancestry: the caller must not be able to pass.
    owner = wrkslots._read_process_identity(999999 % 4096 + 1)
    import json

    raw = json.loads(journal.read_text(encoding="utf-8"))
    raw["owner"] = {
        "pid": owner.pid,
        "start_ticks": owner.start_ticks,
        "boot_id": owner.boot_id,
        "host_id": owner.host_id,
        "cgroup_path": owner.cgroup_path,
    }
    journal.write_text(json.dumps(raw))

    denied = wrkslots.main(
        [
            "--project-root",
            str(project),
            "recover",
            "--slot",
            "slot01",
            "--abort-create",
        ]
    )
    assert denied != 0
    assert journal.is_file()
    assert checkout(project).exists()
