"""#2945 lane-retire-slot-coupling: stop refuses while the slot cannot go.

A lane holding a wrkslots slot stops only when `wrkslots slot-blockers`
judges the slot removable (or already gone); blockers refuse the stop
by name and change nothing.
"""

from __future__ import annotations

import json
import os
import stat
from pathlib import Path

import pytest

from agentctl.errors import AgentDeliveryError

from agentctl.subagents import ManagedAgents

from .test_herdr_subagents import setup

pytestmark = pytest.mark.ordinary_environment

_BLOCKED = {
    "slot": "slot-a",
    "generation": 1,
    "removable": False,
    "blockers": [
        {"kind": "dirty-checkout", "checkout": "repo",
         "detail": "checkout repo is dirty or has untracked/ignored files (?? scratch.txt)"},
        {"kind": "unpushed-commits", "detail": "1 commit is not landed or open",
         "commits": [{"sha": "a" * 40, "subject": "two"}]},
    ],
}
_CLEAN = {"slot": "slot-a", "generation": 1, "removable": True, "blockers": []}


def _fake_wrkslots(tmp_path: Path, monkeypatch: pytest.MonkeyPatch, mode: str) -> Path:
    script = tmp_path / "fake-wrkslots"
    log = tmp_path / "fake-wrkslots.log"
    monkeypatch.setenv("FAKE_WRKSLOTS_LOG", str(log))
    script.write_text(
        "#!/bin/sh\n"
        f"mode={mode}\n"
        "printf '%s\\n' \"$*\" >> \"$FAKE_WRKSLOTS_LOG\"\n"
        "case \" $* \" in\n"
        "  *\" remove \"*)\n"
        "    if [ \"$mode\" = remove-refuse ]; then\n"
        "      echo 'REFUSED: owner is still live' >&2\n"
        "      exit 3\n"
        "    fi\n"
        "    echo 'removed and archived slot=slot-a generation=1'\n"
        "    exit 0\n"
        "    ;;\n"
        "esac\n"
        "if [ \"$mode\" = blocked ]; then\n"
        f"  printf '%s' '{json.dumps(_BLOCKED)}'\n"
        "  exit 0\n"
        "elif [ \"$mode\" = clean ] || [ \"$mode\" = remove-refuse ]; then\n"
        f"  printf '%s' '{json.dumps(_CLEAN)}'\n"
        "  exit 0\n"
        "elif [ \"$mode\" = gone ]; then\n"
        "  echo 'REFUSED: slot slot-a is not an active slot on node-a' >&2\n"
        "  exit 3\n"
        "else\n"
        "  echo 'boom' >&2\n"
        "  exit 1\n"
        "fi\n"
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(script))
    return script


def _slotted_worker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> ManagedAgents:
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="worker task")
    record = manager._load("worker")
    record.slot = "slot-a"
    record.slot_project = str(tmp_path)
    manager._save(record)
    return manager


def test_stop_refuses_naming_blockers(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager = _slotted_worker(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError) as caught:
        manager.stop("worker")
    message = str(caught.value)
    assert "slot-a" in message
    assert "dirty-checkout" in message
    assert "unpushed-commits" in message
    # Nothing changed: the lane is still registered and stoppable later.
    assert manager._load("worker").lifecycle == "running"


def test_stop_proceeds_when_slot_removable(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "clean")
    manager = _slotted_worker(tmp_path, monkeypatch)
    result = manager.stop("worker")
    assert result["pane_closed"] is True
    # Slice 2: the slot is removed after the lane retires.
    assert result["slot_removal"] == {"slot": "slot-a", "removed": True}
    calls = (tmp_path / "fake-wrkslots.log").read_text(encoding="utf-8")
    assert "remove slot-a" in calls
    assert "--expected-generation 1" in calls
    assert "--coordinator-pid" in calls


def test_stop_reports_remove_refusal_loudly(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "remove-refuse")
    manager = _slotted_worker(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError) as caught:
        manager.stop("worker")
    message = str(caught.value)
    assert "retired" in message
    assert "slot-a" in message
    assert "owner is still live" in message
    assert "wrkslots remove slot-a" in message
    # The lane retired; only the slot remains.
    with pytest.raises(AgentDeliveryError):
        manager._load("worker")


def test_stop_proceeds_when_slot_already_gone(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "gone")
    manager = _slotted_worker(tmp_path, monkeypatch)
    result = manager.stop("worker")
    assert result["pane_closed"] is True
    assert "slot_removal" not in result
    calls = (tmp_path / "fake-wrkslots.log").read_text(encoding="utf-8")
    assert " remove " not in calls


def test_stop_refuses_when_judgement_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "broken")
    manager = _slotted_worker(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError) as caught:
        manager.stop("worker")
    assert "judging wrkslots slot" in str(caught.value)


def test_stop_without_slot_never_consults_wrkslots(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    script = _fake_wrkslots(tmp_path, monkeypatch, "broken")
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="worker task")
    assert os.access(script, os.X_OK)
    result = manager.stop("worker")
    assert result["pane_closed"] is True
