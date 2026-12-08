"""Tab-gardening status mirror (#2878): fake systemctl, fixture health."""

import json
import os
import stat
import time
from pathlib import Path

import pytest

from agentctl.tab_gardening import OFF_WARNING, tab_hygiene_status


def _fake_systemctl(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    keeper: bool = False,
    timer: bool = False,
    registry: Path | None = None,
) -> None:
    script = tmp_path / "systemctl"
    keeper_active = "active" if keeper else "inactive"
    timer_active = "active" if timer else "inactive"
    script.write_text(
        "#!/bin/sh\n"
        'if [ "$2" = "is-active" ]; then\n'
        f'  case "$3" in agent-watch.service) echo {keeper_active};; *) echo {timer_active};; esac\n'
        "  exit 0\n"
        "fi\n"
        'if [ "$2" = "show" ] && [ "$3" = "agent-watch.service" ]; then\n'
        f'  echo "ExecStart={{ path=/bin/agentctl ; argv[]=/bin/agentctl --registry {registry} watch ; }}"\n'
        "  exit 0\n"
        "fi\n"
        'echo "Result=success"\n'
        'echo "ExecMainStatus=0"\n'
        'echo "ExecMainStartTimestamp=2026-12-08 00:00:00 UTC"\n'
    )
    script.chmod(script.stat().st_mode | stat.S_IEXEC)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(script))
    monkeypatch.delenv("AGENTCTL_TEST_HARNESS", raising=False)


def _registry(tmp_path: Path) -> Path:
    registry = tmp_path / ".agentctl"
    registry.mkdir()
    return registry


def test_no_runner_is_off_with_the_enable_fix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert status["via"] == "none"
    assert status["fix"] == "agentctl tabs enable"
    assert status["detail"] == "no keeper or timer is active"
    assert OFF_WARNING.endswith("agentctl tabs enable` to turn it on")


def test_healthy_keeper_is_on_via_watch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    state = tmp_path / "state"
    monkeypatch.setenv("XDG_STATE_HOME", str(state))
    health = state / "agentctl" / "watch" / "health.json"
    health.parent.mkdir(parents=True)
    boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
    health.write_text(json.dumps({
        "checked_at": time.time(),
        "boot_id": boot,
        "duties": {"tab_hygiene": True},
        "ok": True,
        "closed_bare_shells": ["w1:p9"],
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "on"
    assert status["via"] == "watch"
    assert status["unit"] == "agent-watch.service"
    last_pass = status["last_pass"]
    assert isinstance(last_pass, dict)
    assert last_pass["closed_bare_shells"] == 1
    assert status["fix"] is None


def test_pin_is_pinned_off_with_its_reason(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    (registry / "tab-hygiene.pin").write_text("manual layout\n")
    status = tab_hygiene_status(registry)
    assert status["state"] == "pinned-off"
    assert status["pin_reason"] == "manual layout"
    assert status["fix"] is None


def test_duty_off_in_watch_json(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    registry = _registry(tmp_path)
    _fake_systemctl(tmp_path, monkeypatch, keeper=True, registry=registry)
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    (registry / "watch.json").write_text(json.dumps({
        "schema": "agentctl-watch/v1",
        "duties": {"tab_hygiene": False},
    }))
    status = tab_hygiene_status(registry)
    assert status["state"] == "off"
    assert status["via"] == "watch"
    assert status["duty_tab_hygiene"] is False


def test_missing_systemctl_is_unknown_not_off(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    registry = _registry(tmp_path)
    monkeypatch.setenv("AGENTCTL_SYSTEMCTL", str(tmp_path / "absent-systemctl"))
    monkeypatch.setenv("XDG_STATE_HOME", str(tmp_path / "state"))
    status = tab_hygiene_status(registry)
    assert status["state"] == "unknown"
    assert status["fix"] is None
    assert os.path.basename(str(registry)) == ".agentctl"
