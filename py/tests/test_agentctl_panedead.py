"""#1944: previous-boot proof for retire/revive with a stale Herdr agent object."""
from __future__ import annotations

import hashlib
import os
import signal
import subprocess
import sys
from pathlib import Path

import pytest

from agentctl.errors import AgentDeliveryError, HerdrUnavailable
from agentctl.subagents import AgentRecord, ManagedAgents
from .test_agentctl_lifecycle import prepare_revive
import agentctl.subagents as subagents_module
from .test_herdr_subagents import FakeManagedClient, own_process_tree, setup

OLD_BOOT = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"


def _current_boot() -> str:
    return Path("/proc/sys/kernel/random/boot_id").read_text(encoding="ascii").strip()


def _make_pane_gone(fake: FakeManagedClient, pane: str, monkeypatch: pytest.MonkeyPatch) -> None:
    fake.presentations = [item for item in fake.presentations if item.pane_id != pane]

    def info(pane_id: str):  # type: ignore[no-untyped-def]
        if pane_id == pane:
            raise HerdrUnavailable('pane get: {"error":{"code":"pane_not_found"}}')
        return FakeManagedClient.pane_info(fake, pane_id)

    monkeypatch.setattr(fake, "pane_info", info)


def _retire(manager: ManagedAgents, name: str = "worker"):  # type: ignore[no-untyped-def]
    path = manager._directory(name) / "agent.json"
    record = manager.get(name)
    return manager.stop(
        name, expected_token=record.token, retire_dead_native=True,
        expected_record_sha256=hashlib.sha256(path.read_bytes()).hexdigest(),
    )


def test_retire_previous_boot_missing_pane_stale_agent_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None
    mutated = manager.get("worker")
    assert mutated.harness_anchor is not None
    object.__setattr__(mutated.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(mutated)
    _make_pane_gone(fake, record.pane_id, monkeypatch)
    # agent_pane still resolves: the stale Herdr agent object remains.
    assert fake.agent_pane("worker") == record.pane_id
    result = _retire(manager)
    assert result["retired_dead_native"] is True
    assert not (manager._directory("worker") / "agent.json").exists()



def test_retire_ignores_a_session_holder_outside_this_test_process_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A same-uid process elsewhere on a shared host whose argv carries the
    # fake's short session id must not decide this test (two gate reds, 11-25).
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None and record.harness_anchor is not None
    object.__setattr__(record.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(record)
    session = record.native_session["value"] if record.native_session else record.session_value
    assert isinstance(session, str) and len(session) < 16
    # Double fork: the holder is reparented away, outside this process tree.
    launcher = subprocess.run(
        [sys.executable, "-c",
         "import subprocess, sys; print(subprocess.Popen([sys.executable, '-c', "
         "'import time; time.sleep(600)', sys.argv[1]], "
         "start_new_session=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, "
         "stderr=subprocess.DEVNULL).pid)", session],
        capture_output=True, text=True, check=True,
    )
    stranger = int(launcher.stdout)
    try:
        assert stranger not in own_process_tree()
        # The unrestricted scan does see it, so the fixture is what keeps it out.
        monkeypatch.setattr(subagents_module, "_proc_pids",
                            lambda: [int(name) for name in os.listdir("/proc") if name.isdigit()])
        assert ManagedAgents._live_session_holder_refusal(manager.get("worker")) is not None
        monkeypatch.setattr(subagents_module, "_proc_pids", own_process_tree)
        _make_pane_gone(fake, record.pane_id, monkeypatch)
        result = _retire(manager)
        assert result["retired_dead_native"] is True
    finally:
        os.kill(stranger, signal.SIGKILL)

def test_retire_same_boot_missing_pane_refuses_with_remedy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None and record.harness_anchor is not None
    object.__setattr__(record.harness_anchor, "boot_id", _current_boot())
    manager._save(record)
    _make_pane_gone(fake, record.pane_id, monkeypatch)
    with pytest.raises(AgentDeliveryError, match="remedy"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def _same_boot_dead(
    manager: ManagedAgents, fake: FakeManagedClient,
    monkeypatch: pytest.MonkeyPatch, *, liveness: str = "dead",
) -> AgentRecord:
    record = manager.get("worker")
    assert record.pane_id is not None and record.harness_anchor is not None
    object.__setattr__(record.harness_anchor, "boot_id", _current_boot())
    manager._save(record)
    _make_pane_gone(fake, record.pane_id, monkeypatch)
    monkeypatch.setattr(fake, "process_liveness", lambda _expected: liveness, raising=False)
    return manager.get("worker")


def test_retire_same_boot_dead_generation_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _same_boot_dead(manager, fake, monkeypatch)
    result = _retire(manager)
    assert result["retired_dead_native"] is True
    assert result["pane_closed"] is False
    assert not (manager._directory("worker") / "agent.json").exists()


@pytest.mark.parametrize("liveness", ("alive", "unknown"))
def test_retire_same_boot_unproven_generation_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, liveness: str,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _same_boot_dead(manager, fake, monkeypatch, liveness=liveness)
    with pytest.raises(AgentDeliveryError, match="death proof"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_name_at_other_live_pane_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = _same_boot_dead(manager, fake, monkeypatch)
    from agentctl.client import Pane
    fake.presentations.append(Pane("w9:other", record.tab_id or "w1:t9", "w1"))
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w9:other")
    with pytest.raises(AgentDeliveryError, match="w9:other"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_session_holder_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    _same_boot_dead(manager, fake, monkeypatch)
    monkeypatch.setattr(
        ManagedAgents, "_live_session_holder_refusal",
        staticmethod(lambda _record: "live process 424243 holds the recorded native session"),
    )
    with pytest.raises(AgentDeliveryError, match="live process"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_sessionless_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The holder scan is vacuous without a session, and a dead leader
    # doesn't prove its children died.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = _same_boot_dead(manager, fake, monkeypatch)
    record.native_session = None
    record.session_value = None
    manager._save(record)
    with pytest.raises(AgentDeliveryError, match="death proof"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_relay_identity_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A relay record pins the relay process, not the harness.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = _same_boot_dead(manager, fake, monkeypatch)
    record.adapter = "herdr-relay"
    record.custom_process_identity = record.harness_anchor
    manager._save(record)
    monkeypatch.setattr(fake, "pane_is_idle_shell", lambda _pane: False, raising=False)
    with pytest.raises(AgentDeliveryError, match="death proof"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_custom_pane_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # A herdr-pane identity comes from custom_process_identity, which
    # pins the harness the pane launched.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path), harness="muse")
    started = manager.get("worker")
    assert started.adapter == "herdr-pane" and started.custom_process_identity is not None
    # Pin the same generation the helper proves dead, in this boot.
    record = _same_boot_dead(manager, fake, monkeypatch) if started.harness_anchor else started
    if not started.harness_anchor:
        assert record.pane_id is not None and record.custom_process_identity is not None
        object.__setattr__(record.custom_process_identity, "boot_id", _current_boot())
        record.session_agent = "muse"
        record.session_value = "custom-pane-session"
        record.native_session = {"schema": "agentctl-native-session/v1",
                                 "agent": "muse", "value": "custom-pane-session",
                                 "source": "observed"}
        manager._save(record)
        _make_pane_gone(fake, record.pane_id, monkeypatch)
        monkeypatch.setattr(fake, "process_liveness", lambda _e: "dead", raising=False)
    monkeypatch.setattr(fake, "pane_is_idle_shell", lambda _pane: False, raising=False)
    result = _retire(manager)
    assert result["retired_dead_native"] is True
    assert result["pane_closed"] is False
    assert not (manager._directory("worker") / "agent.json").exists()


def test_retire_previous_boot_restored_entry_archives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2662: Herdr restored the pane object (census still lists it, pane get
    # still answers) with no process behind it; only the gone-entry proof carries.
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None
    mutated = manager.get("worker")
    assert mutated.harness_anchor is not None
    object.__setattr__(mutated.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(mutated)
    fake.gone_entries.add(record.pane_id)
    assert fake.agent_pane("worker") == record.pane_id
    result = _retire(manager)
    assert result["retired_dead_native"] is True
    assert not (manager._directory("worker") / "agent.json").exists()


def test_retire_same_boot_restored_entry_refuses_with_remedy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2662: a gone entry alone is never proof in the current boot (#1944's rule).
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None and record.harness_anchor is not None
    object.__setattr__(record.harness_anchor, "boot_id", _current_boot())
    manager._save(record)
    fake.gone_entries.add(record.pane_id)
    with pytest.raises(AgentDeliveryError, match="remedy"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_revive_previous_boot_restored_entry_revives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2662: previous boot + an entry Herdr restored with no process behind it
    # (the pane stays in the census) revives like a missing pane does.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.gone_entries.add(old.pane_id)
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True


def test_revive_same_boot_restored_entry_refuses_with_remedy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2662: a gone entry alone is never proof in the current boot (#1944's rule).
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", _current_boot())
    manager._save(old)
    fake.gone_entries.add(old.pane_id)
    monkeypatch.setattr(fake, "process_liveness", lambda _expected: "alive", raising=False)
    with pytest.raises(AgentDeliveryError, match="remedy"):
        manager.revive("worker", expected_token=old.token)


def test_revive_restored_entry_with_a_sibling_in_the_tab_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #2662: the census excuse covers exactly the proven-gone pane item; any
    # other pane in the recorded tab is a changed presentation.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.gone_entries.add(old.pane_id)
    from agentctl.client import Pane

    fake.presentations.append(Pane("w9:sibling", old.tab_id or "w1:t9", old.workspace_id or "w1"))
    with pytest.raises(AgentDeliveryError, match="recorded presentation changed"):
        manager.revive("worker", expected_token=old.token)


def test_retire_name_at_other_live_pane_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # F1: the Herdr name pointing at a different live pane is not stale.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    from agentctl.client import Pane
    fake.presentations.append(Pane("w9:other", old.tab_id or "w1:t9", "w1"))
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w9:other")
    with pytest.raises(AgentDeliveryError, match="w9:other"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_revive_name_at_other_live_pane_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    from agentctl.client import Pane
    fake.presentations.append(Pane("w9:other", old.tab_id or "w1:t9", "w1"))
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w9:other")
    with pytest.raises(AgentDeliveryError, match="w9:other"):
        manager.revive("worker", expected_token=old.token)


def test_retire_herdr_unavailable_is_unproven(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None
    mutated = manager.get("worker")
    assert mutated.harness_anchor is not None
    object.__setattr__(mutated.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(mutated)
    _make_pane_gone(fake, record.pane_id, monkeypatch)

    def down(**_kwargs):  # type: ignore[no-untyped-def]
        raise HerdrUnavailable("server unavailable")

    monkeypatch.setattr(fake, "panes", down)
    with pytest.raises(AgentDeliveryError):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_retire_missing_identity_is_unproven(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake = setup(tmp_path, monkeypatch)
    manager.start("worker", cwd=str(tmp_path))
    record = manager.get("worker")
    assert record.pane_id is not None
    record.harness_identity = None
    record.custom_process_identity = None
    manager._save(record)
    _make_pane_gone(fake, record.pane_id, monkeypatch)
    with pytest.raises(AgentDeliveryError):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_revive_live_session_holder_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # F2: a live process carrying the recorded session in its environment.
    import subprocess
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    # Hold the session the record itself names: rewriting some selectors
    # to a fresh token leaves launch_spec.native_session disagreeing,
    # which #1603 agentctl-orphaned-harness refuses before this scan.
    assert old.native_session is not None
    token = old.native_session["value"]
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    holder = subprocess.Popen(["sleep", "30"], env={"HOLDER_SESSION": token, "PATH": "/usr/bin:/bin"})
    try:
        with pytest.raises(AgentDeliveryError, match="live process"):
            manager.revive("worker", expected_token=old.token)
    finally:
        holder.kill()
        holder.wait()


def test_retire_pane_reporting_recorded_session_refuses(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Item 2: a live pane reporting the recorded session is alive, not stale.
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    from dataclasses import replace as _replace
    from agentctl.client import Pane
    fake.presentations.append(Pane("w9:other", old.tab_id or "w1:t9", "w1"))
    session = old.native_session["value"] if old.native_session else "claude-session"
    fake.infos["w9:other"] = _replace(
        fake.infos[old.pane_id], pane_id="w9:other", agent="claude",
        session_agent="claude", session_value=session,
    )
    monkeypatch.setattr(fake, "agent_pane", lambda _name: "w9:other")
    with pytest.raises(AgentDeliveryError, match="w9:other"):
        _retire(manager)
    assert (manager._directory("worker") / "agent.json").exists()


def test_revive_candidate_holding_session_after_launch_is_not_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Item 1: the fake launch itself starts a real --resume holder process.
    import subprocess
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    session = old.native_session["value"] if old.native_session else "claude-session"
    holders: list[subprocess.Popen[bytes]] = []
    original_start = fake.start_agent

    def start_with_holder(*args: object, **kwargs: object) -> None:
        original_start(*args, **kwargs)  # type: ignore[arg-type]
        holders.append(subprocess.Popen(
            ["python3", "-c", "import time; time.sleep(30)", "--resume", session],
        ))

    monkeypatch.setattr(fake, "start_agent", start_with_holder)
    try:
        result = manager.revive("worker", expected_token=old.token)
        assert result["revived"] is True
    finally:
        for holder in holders:
            holder.kill()
            holder.wait()


def test_revive_previous_boot_missing_pane_revives(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", OLD_BOOT)
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    result = manager.revive("worker", expected_token=old.token)
    assert result["revived"] is True


def test_revive_same_boot_missing_pane_refuses_with_remedy(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager, fake, old = prepare_revive(tmp_path, monkeypatch, harness="claude")
    assert old.pane_id is not None and old.harness_anchor is not None
    object.__setattr__(old.harness_anchor, "boot_id", _current_boot())
    manager._save(old)
    fake.presentations = [item for item in fake.presentations if item.pane_id != old.pane_id]
    # Same boot and the harness process is still alive: pane loss alone proves nothing.
    monkeypatch.setattr(fake, "process_liveness", lambda _expected: "alive", raising=False)
    with pytest.raises(AgentDeliveryError, match="remedy"):
        manager.revive("worker", expected_token=old.token)


def test_half_stopped_native_retires_only_on_the_dead_proof(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    # #3050 stopping-recovery: a stop writes "stopping" before it ends
    # the harness and closes the pane, so a caller inside that pane (a
    # self-stop) or any crash there leaves this record with the lock
    # released. It takes the same dead-native proof as a running record,
    # no weaker: only the proved cases archive, and they close nothing.
    for case in ("gone", "previous-boot", "custom-shell", "live",
                 "same-boot-missing", "custom-busy", "unavailable"):
        root = tmp_path / case
        root.mkdir()
        manager, fake = setup(root, monkeypatch)
        manager.start("worker", cwd=str(root))
        record = manager.get("worker")
        assert record.pane_id is not None and record.harness_anchor is not None
        record.lifecycle = "stopping"
        if case in ("custom-shell", "custom-busy"):
            record.adapter = "herdr-pane"
            fake.custom_at_idle_shell = case == "custom-shell"
        if case == "previous-boot":
            object.__setattr__(record.harness_anchor, "boot_id", OLD_BOOT)
        if case == "same-boot-missing":
            object.__setattr__(record.harness_anchor, "boot_id", _current_boot())
        manager._save(record)
        if case in ("previous-boot", "same-boot-missing"):
            _make_pane_gone(fake, record.pane_id, monkeypatch)
        if case == "gone":
            def gone(_name: str) -> str:
                raise HerdrUnavailable(
                    'agent get: {"error":{"code":"agent_not_found"}}')

            monkeypatch.setattr(fake, "agent_pane", gone)
        if case == "unavailable":
            def down(_name: str) -> str:
                raise HerdrUnavailable("server unavailable")

            monkeypatch.setattr(fake, "agent_pane", down)
        path = manager._directory("worker") / "agent.json"
        raw = path.read_bytes()
        if case in ("gone", "previous-boot", "custom-shell"):
            result = _retire(manager)
            assert result["retired_dead_native"] is True, case
            assert result["pane_closed"] is False, case
            # Exact bytes: the archive still says what was proved.
            assert (Path(str(result["archive"])) / "agent.json").read_bytes() == raw
            assert not path.exists(), case
        else:
            with pytest.raises(AgentDeliveryError):
                _retire(manager)
            assert path.read_bytes() == raw, case
        assert fake.closed == [], case
