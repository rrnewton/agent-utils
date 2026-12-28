"""A solo login: this edition refuses what the Rust edition refuses."""
from __future__ import annotations

import json
from pathlib import Path
from typing import cast

import pytest

from agentctl import solo
from agentctl.client import HerdrClient
from agentctl.errors import AgentRefused
from agentctl.subagents import ManagedAgents


def _write(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(value if isinstance(value, str) else json.dumps(value), encoding="utf-8")


def _setting(agent: str, registry: Path) -> dict[str, object]:
    return {"schema": solo.SCHEMA, "solo": {"agent": agent, "registry": str(registry)}}


@pytest.fixture
def home(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    monkeypatch.setenv("HOME", str(tmp_path / "home"))
    monkeypatch.delenv("XDG_CONFIG_HOME", raising=False)
    return tmp_path / "home/.config/agentctl/machine.json"


def test_only_the_one_agent_of_the_one_registry(home: Path, tmp_path: Path) -> None:
    registry = tmp_path / "registry"
    assert solo.refusal(registry, "other", "start") is None
    _write(home, _setting("only", registry))
    assert solo.refusal(registry, "only", "start") is None
    for where, name in ((registry, "other"), (tmp_path / "second", "only")):
        reason = solo.refusal(where, name, "start")
        assert reason is not None and "this login is solo" in reason
        assert "subagents inside its own session" in reason


@pytest.mark.parametrize("text", [
    "", "[]", "{}", "[" * 100_000, '{"schema": "agentctl-machine/v2"}',
    '{"schema": "agentctl-machine/v1", "solo": true}',
    '{"schema": "agentctl-machine/v1", "solo": {"agent": "a", "registry": "r"}}',
])
def test_an_unusable_setting_refuses_every_start(home: Path, tmp_path: Path, text: str) -> None:
    _write(home, text)
    reason = solo.refusal(tmp_path, "any", "start")
    assert reason is not None and "cannot be judged" in reason


def test_another_config_home_does_not_hide_the_setting(
    home: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _write(home, _setting("only", tmp_path))
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path / "elsewhere"))
    assert solo.refusal(tmp_path, "other", "start") is not None
    _write(tmp_path / "elsewhere/agentctl/machine.json", _setting("other", tmp_path))
    reason = solo.refusal(tmp_path, "other", "start")
    assert reason is not None and "different solo agents" in reason


def test_every_operation_that_brings_an_agent_up_asks_first(home: Path, tmp_path: Path) -> None:
    class Untouchable:
        """A terminal nobody may ask or change."""

        def __getattr__(self, name: str) -> object:
            raise AssertionError(f"the refusal came after client.{name}")

    manager = ManagedAgents.__new__(ManagedAgents)
    manager.registry = tmp_path / "registry"
    manager.client = cast(HerdrClient, Untouchable())
    _write(home, _setting("only", manager.registry))
    for operation in (
        lambda: manager._refuse_reserved_name("other", "start"),
        lambda: manager._refuse_reserved_name("other", "adopt"),
        lambda: manager.revive("other"),
        lambda: manager.restart("other"),
    ):
        with pytest.raises(AgentRefused, match="this login is solo"):
            operation()
