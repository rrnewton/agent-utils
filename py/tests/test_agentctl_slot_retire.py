"""#2945 lane-retire-slot-coupling: stop refuses while the slot cannot go.

A lane holding a wrkslots slot stops only when `wrkslots slot-blockers`
judges the slot removable (or already gone); blockers refuse the stop
by name and change nothing.
"""

from __future__ import annotations

import hashlib
import json
import os
import shlex
from dataclasses import replace
import stat
from pathlib import Path

import pytest

from agentctl.client import Pane
from agentctl.errors import AgentDeliveryError, HerdrUnavailable
from agentctl.sessions import Sessions
from agentctl.stop_recovery import stop_refusal_message
from typing import cast
from agentctl.client import HerdrClient

from agentctl.subagents import (
    ManagedAgents, _wrkslots_slot_blockers_skew, redact_token_values, token_marker,
)

from .test_herdr_subagents import FakeManagedClient, setup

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


def _blocked(*kinds: str) -> dict[str, object]:
    return {"slot": "slot-a", "generation": 1, "removable": False,
            "blockers": [{"kind": kind, "detail": f"{kind} detail"} for kind in kinds]}


# The shapes #3000 exists for. "released" really does read no-handoff:
# slot-blockers tests only the structured finish handoff, while
# write-handoff publishes a prose sidecar and release appends an event,
# neither setting it; real remove admits a released slot and synthesizes
# the handoff itself. --keep-slot bypasses that judgement entirely
# rather than teaching agentctl a second handoff rule.
_MODES = {
    "blocked": _BLOCKED,
    "no-handoff": _blocked("live-processes", "no-handoff"),
    "successor": _blocked("branch-changed", "dirty-checkout", "live-processes"),
    "released": _blocked("no-handoff", "branch-changed", "live-processes"),
}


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
        "if [ \"$mode\" = blocked ] || [ \"$mode\" = no-handoff ] || "
        "[ \"$mode\" = successor ] || [ \"$mode\" = released ]; then\n"
        f"  printf '%s' '{json.dumps(_MODES.get(mode, _BLOCKED))}'\n"
        "  exit 0\n"
        "elif [ \"$mode\" = clean ] || [ \"$mode\" = remove-refuse ]; then\n"
        f"  printf '%s' '{json.dumps(_CLEAN)}'\n"
        "  exit 0\n"
        "elif [ \"$mode\" = gone ]; then\n"
        "  echo 'REFUSED: slot slot-a is not an active slot on node-a' >&2\n"
        "  exit 3\n"
        "elif [ \"$mode\" = old-wrkslots ]; then\n"
        # #3004: a stale wrkslots, resolver line first, then argparse;
        # the captured call must carry NO_COLOR.
        "  [ \"$NO_COLOR\" = 1 ] || exit 9\n"
        "  echo '[wrkslots] engine=python (tracked entrypoint: py/bin/wrkslots)' >&2\n"
        "  echo \"wrkslots: error: argument COMMAND: invalid choice: "
        "'slot-blockers' (choose from 'status', 'remove')\" >&2\n"
        "  exit 2\n"
        "else\n"
        "  echo 'boom' >&2\n"
        "  exit 1\n"
        "fi\n"
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    monkeypatch.setenv("AGENTCTL_WRKSLOTS_BIN", str(script))
    return script


def _slotted_worker(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> ManagedAgents:
    return _slotted(tmp_path, monkeypatch)[0]


def _slotted(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, cwd: Path | None = None,
) -> tuple[ManagedAgents, FakeManagedClient]:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(cwd or tmp_path), brief="worker task")
    record = manager._load("worker")
    record.slot = "slot-a"
    record.slot_project = str(tmp_path)
    manager._save(record)
    return manager, fake


def _calls(tmp_path: Path) -> str:
    log = tmp_path / "fake-wrkslots.log"
    return log.read_text(encoding="utf-8") if log.exists() else ""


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
    # #3004 leaves a generic failure's message exactly as it was.
    assert str(caught.value) == (
        "refusing to stop 'worker': judging wrkslots slot 'slot-a' failed: "
        "boom; resolve the slot first, then stop"
    )


def test_wrkslots_slot_blockers_skew_reads_only_this_calls_shapes() -> None:
    # #3004: only this call's two real stale shapes, behind the engine
    # resolver's own stderr line. The clap text is the old binary's
    # verbatim: it has no global, so it never reaches a subcommand name.
    assert _wrkslots_slot_blockers_skew(
        2, "[wrkslots] engine=python\nerror: argument COMMAND: invalid "
        "choice: 'slot-blockers' (choose from 'status', 'remove')")
    assert _wrkslots_slot_blockers_skew(
        2, "[wrkslots] engine=rust\nerror: unexpected argument "
        "'--project-root' found\n\nUsage: wrkslotsd <COMMAND>\n\n"
        "For more information, try '--help'.")
    # Another exit, command, or argument is not skew; nor is the
    # unreachable clap subcommand wording, nor a current copy's
    # subcommand-level refusal of an option-like slot or project value,
    # nor its fixture-only guard, nor a plain failure.
    assert not _wrkslots_slot_blockers_skew(1, "invalid choice: 'slot-blockers'")
    assert not _wrkslots_slot_blockers_skew(2, "invalid choice: 'remove'")
    assert not _wrkslots_slot_blockers_skew(
        2, "error: unexpected argument '--bogus' found\n\n"
        "Usage: wrkslotsd <COMMAND>")
    assert not _wrkslots_slot_blockers_skew(
        2, "error: unrecognized subcommand 'slot-blockers'")
    assert not _wrkslots_slot_blockers_skew(
        2, "error: unexpected argument '--project-root' found\n\n"
        "  tip: to pass '--project-root' as a value, use "
        "'-- --project-root'\n\nUsage: wrkslotsd slot-blockers [OPTIONS] <SLOT>")
    assert not _wrkslots_slot_blockers_skew(
        3, "wrkslotsd: this writer is fixture-only")
    assert not _wrkslots_slot_blockers_skew(2, "boom")


def test_stop_refuses_by_name_when_wrkslots_is_too_old(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    script = _fake_wrkslots(tmp_path, monkeypatch, "old-wrkslots")
    manager, fake = _slotted(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError) as caught:
        manager.stop("worker")
    assert caught.value.exit_code == 75
    # Verbatim in both editions: the executable, the missing command,
    # and every remedy; no choose-from list.
    assert str(caught.value) == (
        f"refusing to stop 'worker': the wrkslots at {script} is too old "
        "for this agentctl — it cannot answer 'slot-blockers' (#2945 "
        "lane-retire-slot-coupling), so slot 'slot-a' cannot be judged; "
        'nothing was changed. Update that wrkslots, re-pin "wrkslots" '
        "in the project's .agentctl/profiles.json to a current one, or "
        "set AGENTCTL_WRKSLOTS_BIN to a current one for this command; "
        "rerun the same command with --keep-slot to retire the lane "
        "without consulting wrkslots, leaving the slot for a "
        "coordinator decision"
    )
    assert manager._load("worker").lifecycle == "running"
    assert fake.closed == []
    # The named escape hatch never calls the stale wrkslots again.
    before = _calls(tmp_path)
    assert manager.stop("worker", keep_slot=True)["pane_closed"] is True
    assert _calls(tmp_path) == before


def test_stop_without_slot_never_consults_wrkslots(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    script = _fake_wrkslots(tmp_path, monkeypatch, "broken")
    manager, _fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), brief="worker task")
    assert os.access(script, os.X_OK)
    result = manager.stop("worker")
    assert result["pane_closed"] is True


def test_keep_slot_live_no_handoff_closes_pane_and_records_awaiting(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "no-handoff")
    manager, fake = _slotted(tmp_path, monkeypatch)
    manager.queue_only("worker", "undelivered prompt", message_id="keep-1")
    # No idle check: a working lane can be closed, as in any stop.
    pane = manager._load("worker").pane_id
    assert pane
    fake.infos[pane] = replace(fake.infos[pane], status="working")
    with pytest.raises(AgentDeliveryError, match="no-handoff"):
        manager.stop("worker")
    before = _calls(tmp_path)
    result = manager.stop("worker", keep_slot=True)
    assert result["pane_closed"] is True and result["tab_closed"] is True
    assert fake.presentations == []
    kept = {"slot": "slot-a", "project": str(tmp_path), "kept": True,
            "awaiting": "coordinator"}
    assert result["slot_kept"] == kept
    assert "slot_removal" not in result
    # wrkslots was not consulted at all for the kept stop.
    assert _calls(tmp_path) == before
    archive = Path(str(result["archive"]))
    saved = json.loads((archive / "agent.json").read_text(encoding="utf-8"))
    assert saved["lifecycle"] == "stopped"
    # The slot may sit in the launch section of a nested record.
    assert "slot-a" in json.dumps(saved)
    stop_record = json.loads((archive / "stop.json").read_text(encoding="utf-8"))
    assert stop_record["slot_kept"] == kept
    # Existing queue semantics: stranded-cancelled, never silently lost.
    aside = json.loads(
        (archive / "queue/cancelled/keep-1.json").read_text(encoding="utf-8"))
    assert aside["cancel_reason"] == "stranded-archived"
    # A repeat is a refusal, not a second close.
    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", keep_slot=True)


def test_keep_slot_successor_branch_and_dirty_bytes_untouched(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "successor")
    slot = tmp_path / "slot-a"
    slot.mkdir()
    manager, fake = _slotted(tmp_path, monkeypatch, cwd=slot)
    manager.start("successor", cwd=str(slot), brief="successor task")
    (slot / "HEAD").write_text("ref: refs/heads/successor\n", encoding="utf-8")
    (slot / "dirty.txt").write_bytes(b"successor work\x00bytes")
    before_bytes = {p.name: p.read_bytes() for p in slot.iterdir()}
    with pytest.raises(AgentDeliveryError, match="branch-changed"):
        manager.stop("worker")
    calls = _calls(tmp_path)
    result = manager.stop("worker", keep_slot=True)
    assert result["slot_kept"]["slot"] == "slot-a"  # type: ignore[index]
    assert _calls(tmp_path) == calls
    # Identity is the record's pane, never the shared cwd.
    assert manager._load("successor").lifecycle == "running"
    assert [p.pane_id for p in fake.presentations] == [
        manager._load("successor").pane_id]
    assert {p.name: p.read_bytes() for p in slot.iterdir()} == before_bytes


def test_keep_slot_released_still_refused_by_default_then_kept(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # RELEASED after write-handoff+release: default stop still reads
    # no-handoff (see _MODES), and --keep-slot is the named bypass.
    _fake_wrkslots(tmp_path, monkeypatch, "released")
    manager, _fake = _slotted(tmp_path, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="no-handoff.*branch-changed"):
        manager.stop("worker")
    assert manager.stop("worker", keep_slot=True)["pane_closed"] is True


def test_keep_slot_broken_wrkslots_and_no_slot_refusal(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "broken")
    manager, _fake = _slotted(tmp_path, monkeypatch)
    assert manager.stop("worker", keep_slot=True)["pane_closed"] is True
    assert _calls(tmp_path) == ""
    manager.start("plain", cwd=str(tmp_path))
    with pytest.raises(AgentDeliveryError, match="holds none"):
        manager.stop("plain", keep_slot=True)
    assert manager._load("plain").lifecycle == "running"


def test_keep_slot_guards_still_refuse_sibling_and_queued_input(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, fake = _slotted(tmp_path, monkeypatch)
    record = manager._load("worker")
    assert record.tab_id and record.workspace_id and record.pane_id
    fake.presentations.append(Pane("w1:human", record.tab_id, record.workspace_id))
    with pytest.raises(AgentDeliveryError, match="pane ownership changed"):
        manager.stop("worker", keep_slot=True)
    fake.presentations = [p for p in fake.presentations if p.pane_id != "w1:human"]
    monkeypatch.setattr(
        fake, "read",
        lambda pane_id, *, source, lines: "Queued follow-up inputs\n  ↳ later\n")
    with pytest.raises(AgentDeliveryError, match="queued"):
        manager.stop("worker", keep_slot=True)
    assert manager._load("worker").lifecycle == "running"
    assert fake.closed == []


def test_keep_slot_managed_dead_retry_carries_flag_then_closes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, fake = _slotted(tmp_path, monkeypatch)
    record = manager._load("worker")
    assert record.pane_id
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], agent=None, status="unknown",
        session_agent=None, session_value=None)
    with pytest.raises(AgentDeliveryError, match="requires --expected-token") as caught:
        manager.stop("worker", keep_slot=True)
    message = stop_refusal_message(
        caught.value, prefix="agentctl", registry=str(manager.registry),
        herdr_bin="herdr")
    assert "--expected-token=sha256:" in message and "--keep-slot" in message
    marker = next(w.split("=", 1)[1] for w in shlex.split(message)
                  if w.startswith("--expected-token="))
    result = manager.stop("worker", expected_token=marker, keep_slot=True)
    assert result["managed_dead"] is True and result["pane_closed"] is True
    assert result["slot_kept"]["awaiting"] == "coordinator"  # type: ignore[index]
    assert _calls(tmp_path) == ""


@pytest.mark.parametrize("lifecycle", ["running", "stopping"])
def test_unknown_native_status_prints_exact_dead_native_command(
    lifecycle: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A half-stopped record (#3050 stopping-recovery) gets the same
    # printed command; the command re-proves death, status does not.
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, fake = _slotted(tmp_path, monkeypatch)
    record = manager._load("worker")
    record.lifecycle = lifecycle
    manager._save(record)
    assert record.pane_id
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], agent=None, status="unknown",
        session_agent=None, session_value=None)

    def gone(name: str) -> str:
        raise HerdrUnavailable('agent get: {"error":{"code":"agent_not_found"}}')

    monkeypatch.setattr(fake, "agent_pane", gone)
    fake.herdr_bin = "/custom/herdr-x"
    status = manager.status("worker")
    assert status["agent_status"] == "unknown"
    recovery = status["dead_native_recovery"]
    # Printed output redaction leaves the marker and digest copyable.
    shown = redact_token_values(status)
    assert isinstance(shown, dict) and shown["dead_native_recovery"] == recovery
    assert isinstance(recovery, dict)
    raw = (manager._directory("worker") / "agent.json").read_bytes()
    assert recovery["expected_record_sha256"] == hashlib.sha256(raw).hexdigest()
    argv = shlex.split(str(recovery["command"]))
    # The Herdr probed is pinned beside the registry (#3000).
    assert argv[:3] == ["agentctl", f"--registry={manager.registry}",
                        "--herdr-bin=/custom/herdr-x"]
    assert "--retire-dead-native" in argv and "--keep-slot" in argv
    # The printed path works; honestly, it closes no pane.
    result = manager.stop(
        "worker", retire_dead_native=True, keep_slot=True,
        expected_token=str(recovery["expected_token"]),
        expected_record_sha256=str(recovery["expected_record_sha256"]))
    assert result["retired_dead_native"] is True
    assert result["pane_closed"] is False
    assert fake.presentations != []
    archive = Path(str(result["archive"]))
    assert (archive / "agent.json").read_bytes() == raw
    assert json.loads((archive / "stop.json").read_text())["slot_kept"]["kept"] is True
    assert _calls(tmp_path) == ""


def test_keep_slot_mismatched_identity_still_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, fake = _slotted(tmp_path, monkeypatch)
    record = manager._load("worker")
    assert record.pane_id
    fake.infos[record.pane_id] = replace(
        fake.infos[record.pane_id], session_value="someone-else")
    with pytest.raises(AgentDeliveryError):
        manager.stop("worker", keep_slot=True)
    assert fake.closed == []
    assert manager._load("worker").lifecycle == "running"


def test_keep_slot_refuses_non_interactive_runtime(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    manager, fake = _slotted(tmp_path, monkeypatch)
    record = manager._load("worker")
    record.adapter = "turn-runner"
    manager._save(record)
    sessions = Sessions(cast(HerdrClient, fake), manager.registry)
    with pytest.raises(AgentDeliveryError, match="only to interactive"):
        sessions.stop("worker", keep_slot=True)


def test_dead_native_status_refuses_a_same_token_rewrite(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, _fake = _slotted(tmp_path, monkeypatch)
    probed = manager._load("worker")
    status: dict[str, object] = {"agent_status": "unknown"}
    manager._add_dead_native_recovery(probed, status)
    assert "dead_native_recovery" in status
    rewritten = manager._load("worker")
    rewritten.slot = "slot-b"
    rewritten.pane_id = "elsewhere"
    manager._save(rewritten)
    status = {"agent_status": "unknown"}
    manager._add_dead_native_recovery(probed, status)
    assert "dead_native_recovery" not in status


def test_current_boot_dead_native_retry_is_the_exact_kept_command(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, fake = _slotted(tmp_path, monkeypatch)
    fake.herdr_bin = "/custom/herdr-x"
    record = manager._load("worker")
    record.harness_identity = None
    record.custom_process_identity = None
    manager._save(record)
    fake.presentations = []
    raw = (manager._directory("worker") / "agent.json").read_bytes()
    digest = hashlib.sha256(raw).hexdigest()
    with pytest.raises(AgentDeliveryError, match="current boot is not proof") as caught:
        manager.stop("worker", retire_dead_native=True, keep_slot=True,
                     expected_token=token_marker(record.token),
                     expected_record_sha256=digest)
    message = str(caught.value)
    assert (f"retry `agentctl --registry={manager.registry} "
            f"--herdr-bin=/custom/herdr-x stop worker --retire-dead-native "
            f"--expected-token={token_marker(record.token)} "
            f"--expected-record-sha256={digest} --keep-slot`") in message
    assert "<sha256-of-agent.json>" not in message
    # The CLI recovery line is that command too, not doctor.
    printed = stop_refusal_message(
        caught.value, prefix="agentctl", registry=str(manager.registry),
        herdr_bin="/custom/herdr-x")
    assert printed.rsplit("Recovery command: ", 1)[1].endswith(
        f"--expected-record-sha256={digest} --keep-slot")
    assert "--retire-dead-native" in printed.rsplit("Recovery command: ", 1)[1]
    assert manager._load("worker").lifecycle == "running"


def _kept_with_stale_stop_record(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, content: bytes,
) -> dict[str, object]:
    _fake_wrkslots(tmp_path, monkeypatch, "blocked")
    manager, _fake = _slotted(tmp_path, monkeypatch)
    (manager._directory("worker") / "stop.json").write_bytes(content)
    result = manager.stop("worker", keep_slot=True)
    archive = Path(str(result["archive"]))
    record = json.loads((archive / "stop.json").read_text(encoding="utf-8"))
    assert isinstance(record, dict)
    assert record["slot_kept"] == result["slot_kept"]
    return record


def test_keep_slot_revived_stale_stop_record_is_not_merged(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Revive renames the archive back without clearing stop.json.
    record = _kept_with_stale_stop_record(
        tmp_path, monkeypatch,
        b'{"source":"pane-missing","detail":"old","stopped_at":1,"pane_id":"old"}')
    assert set(record) == {"stopped_at", "slot_kept"}
    assert isinstance(record["stopped_at"], float) and record["stopped_at"] > 1


def test_keep_slot_malformed_stale_stop_record_is_replaced(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    record = _kept_with_stale_stop_record(tmp_path, monkeypatch, b"{not json")
    assert set(record) == {"stopped_at", "slot_kept"}


def test_stop_help_carries_the_exact_keep_slot_sequence() -> None:
    """#3000: both Python stop helps spell live / dead-shell / unknown.

    The coordinator designation and handover guard are Rust-only (this
    edition refuses the coordinator command), so neither Python CLI has
    handover flags; the sequence itself is the same.
    """
    import argparse

    from agentctl import cli, legacy_cli

    root = cli.parser()
    subparsers = next(
        action for action in root._actions
        if isinstance(action, argparse._SubParsersAction)
    )
    helps = {
        "agentctl": subparsers.choices["stop"].format_help(),
        "herdr-agent": legacy_cli._parser().format_help(),
    }
    for program, text in helps.items():
        flat = " ".join(text.split())
        for exact in (
            "1. Live, handed-off, released, dirty, or successor-held slot",
            f"{program} stop NAME --keep-slot",
            "2. Harness exited, its pane at the idle shell",
            "agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME "
            "--expected-token=sha256:<12 hex> --keep-slot",
            "3. Unknown native: `agentctl status NAME` prints dead_native_recovery",
            "--retire-dead-native --expected-token=sha256:<12 hex> "
            "--expected-record-sha256=<64 hex> --keep-slot",
            "archives the pinned record bytes, and closes no pane",
            "A stopping record -- a stop that died before archival -- takes cases 2 and 3 on the same proof (#3050).",
        ):
            assert exact in flat, f"{program} help lacks {exact!r}"
        assert "--handover-to" not in flat
