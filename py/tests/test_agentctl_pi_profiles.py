"""Pi profiles in the Python edition: listed and checked, launched by Rust."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest

from agentctl.errors import AgentDeliveryError
from agentctl.profiles import (
    LaunchProfile,
    blocking_question_warning,
    load_profiles,
    no_mcp_arguments,
    reasoning_arguments,
    validate_structured_harness_argument_conflicts,
)


def _profiles(tmp_path: Path, profiles: dict[str, object]) -> dict[str, LaunchProfile]:
    if not (tmp_path / ".git").exists():
        subprocess.run(["/usr/bin/git", "init", "-q", str(tmp_path)], check=True)
        (tmp_path / ".gitignore").write_text(".agentctl/\n", encoding="utf-8")
    directory = tmp_path / ".agentctl"
    directory.mkdir(parents=True, exist_ok=True)
    directory.chmod(0o700)
    path = directory / "profiles.json"
    path.write_text(
        json.dumps({"schema": "agentctl-profiles/v1", "profiles": profiles}),
        encoding="utf-8",
    )
    path.chmod(0o600)
    return load_profiles(tmp_path)[1]


def test_a_pi_profile_loads_beside_other_profiles_and_names_the_rust_edition(
    tmp_path: Path,
) -> None:
    profiles = _profiles(
        tmp_path,
        {
            "pi-lane": {
                "harness": "pi",
                "mode": "interactive",
                "model": "provider/model",
                "reasoning_effort": "none",
                "no_mcp_servers": True,
            },
            "cloud-pi": {
                "harness": "agentcloud",
                "mode": "interactive",
                "agentcloud": {"harness": "pi"},
            },
        },
    )
    lane = profiles["pi-lane"]
    assert lane.public()["requires_edition"] == "rust"
    # Pi asks nothing before tool calls, so no bypass flag is required;
    # its question tool is the thing that can still park a pane.
    warning = blocking_question_warning("pi", ())
    assert warning is not None and "ask_question" in warning
    assert blocking_question_warning("pi", ("--exclude-tools", "ask_question,bash")) is None
    cloud = profiles["cloud-pi"].agentcloud
    assert cloud is not None and cloud["harness"] == "pi"


def test_pi_effort_and_selectors_stay_structured(tmp_path: Path) -> None:
    assert reasoning_arguments("pi", "none") == ("--thinking", "off")
    assert reasoning_arguments("pi", "xhigh") == ("--thinking", "xhigh")
    assert no_mcp_arguments("pi", tmp_path) == ["--no-mcp"]
    with pytest.raises(AgentDeliveryError):
        validate_structured_harness_argument_conflicts(
            "pi", ["--fork"], label="pi launch", structured_resume=True
        )
    with pytest.raises(AgentDeliveryError):
        _profiles(
            tmp_path,
            {"bad": {"harness": "pi", "mode": "interactive", "argv": ["--thinking", "high"]}},
        )
