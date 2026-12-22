"""Strict disk invariants, as this edition can honour them (#3333).

The edition that enforces strict mode provisions a slot and boxes
the lane to it. This one can't, so it refuses every path that would
create or relaunch a lane in a strict workspace rather than launching
one unboxed. What it must not do differently is decide whether the
workspace is strict: the parsed three-state answer here is the same
one, read with the suite's own YAML parser and with the registry's
project winning over any config copy a lane wrote inside its slot.
"""

from __future__ import annotations

import json
from enum import Enum
from pathlib import Path

from agentctl import yamlconfig
from agentctl.errors import AgentDeliveryError


class Declaration(Enum):
    """What ``.wrkslots.yml`` says; absence and ``false`` differ."""

    ABSENT = "absent"
    OFF = "off"
    ON = "on"


def designated_coordinator(registry: Path) -> str | None:
    """The registry's designated top coordinator, by name."""
    try:
        value: object = json.loads(
            (registry / "coordinator.json").read_text(encoding="utf-8")
        )
    except (OSError, ValueError):
        return None
    if isinstance(value, dict) and isinstance(value.get("name"), str):
        return str(value["name"])
    return None


def project_root(registry: Path, cwd: Path) -> Path | None:
    """The project whose config decides, registry's project first.

    A lane can write a config copy inside its own slot, so the
    nearest file above the working directory proves nothing while
    the registry stands in a project of its own.
    """
    parent = registry.parent
    if (parent / ".wrkslots.yml").is_file():
        return parent
    for directory in (cwd, *cwd.parents):
        if (directory / ".wrkslots.yml").is_file():
            return directory
    return None


def declaration(registry: Path, cwd: Path) -> tuple[Path, Declaration] | None:
    """The one parsed strict answer, with the project that gave it.

    A config that can't be read, isn't a mapping, or names
    ``strict_disk`` as anything but a boolean refuses by name rather
    than reading as absent, because wrkslots itself refuses that
    file. An empty or comment-only file declares nothing.
    """
    project = project_root(registry, cwd)
    if project is None:
        return None
    path = project / ".wrkslots.yml"
    if path.is_symlink():
        raise AgentDeliveryError(
            f"strict disk mode couldn't be checked: {path} is a symlink, "
            "which wrkslots refuses"
        )
    try:
        text = path.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        raise AgentDeliveryError(
            f"strict disk mode couldn't be checked: {path} isn't valid UTF-8 ({exc})"
        ) from exc
    except OSError as exc:
        raise AgentDeliveryError(
            f"strict disk mode couldn't be checked: {exc}"
        ) from exc
    try:
        document, _format = yamlconfig.load_document(text)
    except yamlconfig.YamlError as exc:
        raise AgentDeliveryError(
            f"strict disk mode couldn't be checked: {exc}"
        ) from exc
    if document is None:
        return project, Declaration.ABSENT
    if not isinstance(document, dict):
        raise AgentDeliveryError(
            f"strict disk mode couldn't be checked: {path} must be a mapping"
        )
    if "strict_disk" not in document:
        return project, Declaration.ABSENT
    value = document["strict_disk"]
    if not isinstance(value, bool):
        raise AgentDeliveryError("strict_disk isn't a boolean")
    return project, Declaration.ON if value else Declaration.OFF


def refuse_strict(registry: Path, cwd: Path, name: str | None, *, action: str) -> None:
    """Refuse one lane creation or relaunch in a strict workspace.

    The designated top coordinator keeps the one named, temporary
    exception the enforcing edition gives it, since it owns the registry
    and bridges today; a bulk path that names no single lane gets no
    exception, because it would relaunch lanes beside the
    coordinator.
    """
    if name is not None and designated_coordinator(registry) == name:
        return
    found = declaration(registry, cwd)
    if found is None or found[1] is not Declaration.ON:
        return
    raise AgentDeliveryError(
        "this workspace declares strict_disk, which only the Rust edition "
        f"enforces; {action} with the Rust agentctl rather than launching "
        "it unboxed"
    )


def record_cwd(registry: Path, name: str) -> Path:
    """Where a recorded lane works, or the registry's project.

    Only the fallback matters: the registry's project wins whenever
    it has a config, so a record this edition can't read still can't
    hide strict mode from a relaunch refusal.
    """
    for path in (registry / "agents" / name / "agent.json",
                 registry / name / "agent.json"):
        try:
            value: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if isinstance(value, dict) and isinstance(value.get("cwd"), str):
            return Path(str(value["cwd"]))
    return registry.parent
