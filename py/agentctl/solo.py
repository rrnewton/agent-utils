"""Solo: this login runs one named agent, and ``agentctl`` brings up no other.

``agentctl solo set NAME`` writes the setting for the whole login. This module
reads it and refuses what would bring up a second agent. A file that stands and
cannot be used refuses every start.
"""
from __future__ import annotations

import json
import os
import stat
from pathlib import Path

SCHEMA = "agentctl-machine/v1"
MAX_BYTES = 65536


def _files() -> list[Path]:
    """Both places that may hold the setting, once each."""
    files: list[Path] = []
    for name, below in (("HOME", ".config"), ("XDG_CONFIG_HOME", "")):
        value = os.environ.get(name, "")
        if value.startswith("/"):
            path = Path(value, below, "agentctl", "machine.json")
            if path not in files:
                files.append(path)
    return files


def _parse(path: Path) -> tuple[str, str] | None:
    try:
        found = path.stat()
    except FileNotFoundError:
        if path.is_symlink():
            raise ValueError(f"{path} is a link that leads nowhere") from None
        return None
    except OSError as exc:
        raise ValueError(f"{path} cannot be read: {exc}") from exc
    if not stat.S_ISREG(found.st_mode) or found.st_size > MAX_BYTES:
        raise ValueError(f"{path} is not a small regular file")
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError, RecursionError) as exc:
        raise ValueError(f"{path} cannot be read as JSON: {exc}") from exc
    if not isinstance(value, dict) or value.get("schema") != SCHEMA:
        raise ValueError(f"{path} does not say schema {SCHEMA!r}")
    solo = value.get("solo")
    if solo is None:
        return None
    if isinstance(solo, dict):
        agent, registry = solo.get("agent"), solo.get("registry")
        if isinstance(agent, str) and agent and isinstance(registry, str) and registry.startswith("/"):
            return agent, registry
    raise ValueError(f"{path} names no solo agent and absolute registry")


def load() -> tuple[str, str] | None:
    """The one agent and its registry; ``ValueError`` when unusable."""
    found: tuple[str, str] | None = None
    for path in _files():
        solo = _parse(path)
        if solo is not None:
            if found is not None and solo != found:
                raise ValueError(f"{path} and another machine.json name different solo agents")
            found = solo
    return found


def refusal(registry: Path, name: str, what: str) -> str | None:
    """Why ``what`` must not bring up ``name`` from ``registry``, or None."""
    try:
        solo = load()
    except ValueError as exc:
        return (f"{what} refused: the solo setting cannot be judged, because {exc}; "
                "repair or remove that file. Nothing was created")
    if solo is None:
        return None
    agent, home = solo
    if agent == name and os.path.realpath(home) == os.path.realpath(registry):
        return None
    return (f"{what} refused: this login is solo and runs only agent {json.dumps(agent)} of {home}; "
            "for helpers, that agent uses subagents inside its own session. Nothing was created")
