"""Rust mirror of remove --owner-pid (assigned-owner removal).

The assigned owner removes its released agent slot through the Rust
writer while the coordinator runs in another lineage: --owner-pid
names the recorded owner in the invoking ancestry (create's
self-binding rule), and the coordinator is recorded by identity. A
--owner-pid naming anyone else refuses.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

from wrkslots import cli as wrkslots
from wrkslots.tests.rust_binary import rust_wrkslotsd
from wrkslots.tests.test_lifecycle import (
    _owner_consent_ready,
    _release,
    active_slots,
    checkout,
    replace_owner,
    terminate_process,
)

pytestmark = pytest.mark.ordinary_environment(
    reason="remove runs the live slot-use census over /proc (owner-pid)"
)


def _spawn_sleep() -> subprocess.Popen[str]:
    return subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(3600)"],
        text=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def _rust_remove_owner(
    project: Path, coordinator_pid: int, owner_pid: int
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
    return subprocess.run(
        [
            str(rust_wrkslotsd()),
            "remove",
            "slot01",
            "--coordinator-pid",
            str(coordinator_pid),
            "--owner-pid",
            str(owner_pid),
            "--expected-generation",
            "1",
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


def test_rust_remove_by_assigned_owner(tmp_path: Path) -> None:
    project, _digest = _owner_consent_ready(tmp_path)
    released = _release(project)
    assert released.returncode == 0, released.stderr
    coordinator = _spawn_sleep()
    try:
        removed = _rust_remove_owner(project, coordinator.pid, os.getpid())
        assert removed.returncode == 0, removed.stdout + removed.stderr
        assert not checkout(project).exists()
        assert active_slots(project) == []
    finally:
        terminate_process(coordinator)


def test_rust_remove_by_owner_from_inside_its_slot(tmp_path: Path) -> None:
    """Owner-invoked removal standing inside the slot (B3 parity).

    The census excludes the invoking ancestry: the owner shell's
    cwd in the checkout is the remover, not a foreign use.
    """

    project, _digest = _owner_consent_ready(tmp_path)
    released = _release(project)
    assert released.returncode == 0, released.stderr
    coordinator = _spawn_sleep()
    try:
        env = dict(os.environ)
        env["WRKSLOTSD_FIXTURE_WRITER"] = "1"
        removed = subprocess.run(
            [
                str(rust_wrkslotsd()),
                "remove",
                "slot01",
                "--coordinator-pid",
                str(coordinator.pid),
                "--owner-pid",
                str(os.getpid()),
                "--expected-generation",
                "1",
                "--root",
                str(project),
            ],
            cwd=checkout(project),
            capture_output=True,
            text=True,
            check=False,
            timeout=900,
            env=env,
        )
        assert removed.returncode == 0, removed.stdout + removed.stderr
        assert active_slots(project) == []
    finally:
        terminate_process(coordinator)


def test_rust_remove_refuses_non_owner_pid(tmp_path: Path) -> None:
    project, _digest = _owner_consent_ready(tmp_path)
    coordinator = _spawn_sleep()
    recorded_owner = _spawn_sleep()
    try:
        replace_owner(
            project, wrkslots._read_process_identity(recorded_owner.pid)
        )
        removed = _rust_remove_owner(project, coordinator.pid, os.getpid())
        assert removed.returncode != 0
        assert "not the assigned owner" in removed.stderr
        assert checkout(project).exists()
        assert len(active_slots(project)) == 1
    finally:
        terminate_process(coordinator)
        terminate_process(recorded_owner)
