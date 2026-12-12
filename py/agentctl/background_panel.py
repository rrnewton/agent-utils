"""Muse's terminals panel, which a restart silently stops.

Muse draws the panel between the editor's bottom rule and the footer
while any item exists: ``main · ↓ to select``, then one row per item --
``├ ◈ Sleep 20 between steps  running   19s`` for a background shell,
``└ ◆ Watch a gate  watching  1h 00m 00s`` for a monitor, the
stateless ``└ ◇ counter ·3  shared · Run the shell command …  0s`` for
a live sub-agent, ``ran 18s, exit 0`` once a shell finished, and a
collapsed ``+N`` row for items it does not name. A row in no recorded
shape and not finished is kept as unrecognised, so restart fails
closed on it rather than exit past it. No resume re-arms any of them (#2838
agentctl-model-failure-idle), so restart captures the named items
before ``/exit`` and refuses naming each; only an explicit
``--stop-background-tasks`` proceeds, recorded by the caller in the
restart report and re-arm notice.

Only the live panel counts (#1942): the panel block must sit at the
bottom of the screen, under its ``main · `` header, with at most a few
footer or notice rows below it. A panel in scrollback is history, not
state. Claude Code's screen counts shells and
agents without naming them, so its own exit dialog stays the gate
there; Codex draws no panel this read knows.
"""
from __future__ import annotations

from dataclasses import dataclass

from agentctl.errors import AgentDeliveryError

_PANEL_GLYPHS = ("├", "└", "│")
_TITLE_GLYPHS = "◆◇◈●○"


@dataclass(frozen=True)
class BackgroundItem:
    """One panel row an exit would stop: kind is shell, monitor,
    subagent, unknown (no recorded shape, not finished), or unnamed
    (a collapsed ``+N`` row), and name is its title."""

    kind: str
    name: str

    def label(self) -> str:
        """The item as a refusal, report, or re-arm notice names it."""
        if self.kind == "shell":
            return f"{self.name} (running shell)"
        if self.kind == "monitor":
            return f"{self.name} (watching monitor)"
        if self.kind == "subagent":
            return f"{self.name} (live sub-agent)"
        if self.kind == "unknown":
            return f"{self.name} (unrecognised panel item, state not shown)"
        return self.name


def _duration(field: str) -> bool:
    """A panel row's trailing elapsed time: ``0s``, ``39h 14m 00s``."""
    return bool(field) and all(
        part[-1:] in "dhms"
        and part[:-1]
        and all(char.isdigit() and char.isascii() or char == "." for char in part[:-1])
        and any(char.isdigit() for char in part[:-1])
        for part in field.split()
    )


def _item(row: str) -> BackgroundItem | None:
    row = row.lstrip()
    if not row.startswith(_PANEL_GLYPHS):
        return None
    row = row[1:].lstrip()
    count = row[1:].strip() if row.startswith("+") else ""
    if count and count.isascii() and count.isdigit():
        return BackgroundItem(
            "unnamed",
            f"+{count} more panel item(s) the panel does not "
            "name (state not shown)",
        )
    # Read from the right: after the trailing duration, the last field
    # alone is the state, so a title carrying its own double-space
    # ``running`` field before a ``watching`` (or finished) state is a
    # title, not a shell. The recorded finished shape wins over every
    # other shape.
    fields = [field.strip() for field in row.split("  ") if field.strip()]
    elapsed = bool(fields) and _duration(fields[-1])
    if elapsed:
        fields.pop()
    if not fields:
        return None
    if fields[-1].startswith("ran ") and ", exit " in fields[-1]:
        return None

    def named(part: list[str]) -> str:
        return "  ".join(part).lstrip(_TITLE_GLYPHS).strip() or "(unnamed panel item)"

    # A sub-agent carries no state word: its first field ends in the
    # child index (``counter ·3``), the next names how it shares the
    # checkout before its objective (``shared · …``), and it shows an
    # elapsed time. Read before the state words, so an objective
    # ending in one is still the sub-agent's.
    head, dot, index = named(fields[:1]).rpartition(" ·")
    sharing, sep, _objective = (
        fields[1].partition(" · ") if len(fields) >= 2 else ("", "", ""))
    if (
        elapsed and dot and head.strip() and index.isascii() and index.isdigit()
        and sep and sharing and not any(char.isspace() for char in sharing)
    ):
        return BackgroundItem("subagent", named(fields))
    if fields[-1] in ("running", "watching"):
        return BackgroundItem(
            "shell" if fields[-1] == "running" else "monitor",
            named(fields[:-1]),
        )
    return BackgroundItem("unknown", named(fields))


def background_items(screen: str) -> list[BackgroundItem]:
    """The live panel's items, in panel order; finished rows excluded."""
    lines = screen.splitlines()
    # Find the last panel row, tolerating a wrapped footer or a notice
    # row below the panel (at most three non-blank rows under it).
    cursor = len(lines)
    below = 0
    while cursor > 0:
        line = lines[cursor - 1].strip()
        if not line:
            cursor -= 1
            continue
        if line.startswith(_PANEL_GLYPHS):
            break
        below += 1
        if below > 3:
            return []
        cursor -= 1
    rows: list[str] = []
    while cursor > 0 and lines[cursor - 1].lstrip().startswith(_PANEL_GLYPHS):
        rows.append(lines[cursor - 1])
        cursor -= 1
    if not rows or cursor == 0 or not lines[cursor - 1].lstrip().startswith("main · "):
        return []
    rows.reverse()
    return [item for row in rows if (item := _item(row)) is not None]


def check_background_panel(
    name: str, harness: str, screen: str, stop: bool
) -> list[str]:
    """Refuse a restart that would stop panel items unrecorded.

    Returns the items stopped under an explicit `stop`; raises naming
    every item otherwise. Only Muse draws the panel.
    """
    if harness != "muse":
        return []
    items = [item.label() for item in background_items(screen)]
    if not items:
        return []
    if stop:
        return items
    named = "\n".join(f"  - {item}" for item in items)
    raise AgentDeliveryError(
        f"{name!r} has background items in its Muse panel, and exiting "
        f"stops them:\n{named}\n"
        "Finish or stop them, or rerun with --stop-background-tasks when "
        "the agent confirms they are stale (what was stopped is then "
        "recorded in the restart report and re-arm notice); nothing was "
        "exited"
    )
