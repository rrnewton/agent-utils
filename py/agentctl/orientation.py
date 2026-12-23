"""The one-time orientation for a fresh conversation (owner 358).

Every fresh conversation gets this text once, and ``agentctl
orientation`` prints it again on request. One renderer serves both,
so the injected text and the command can't drift apart, and the Rust
edition renders the same bytes for the same inputs (the cross
differential pins the literal). Resumed conversations, ordinary
sends, batches, and chat requests never repeat it.

This edition starts interactive and turn-runner lanes only, so the
cloud paragraph here is never injected by a Python start; the
renderer still carries it whole, because the text is one contract
rather than one per edition.
"""
from __future__ import annotations

from collections.abc import Sequence
from pathlib import Path

from agentctl.profiles import setting_value

#: The ``settings.json`` key that sets the verdict words a registry
#: teaches and watches for: a list of non-empty strings. With exactly
#: two, the order is finished, then blocked. Absent or unusable is
#: the ``DONE:`` / ``BLOCKED:`` default.
DONE_MARKERS_KEY = "done_markers"

#: The verdict words when the registry doesn't set its own.
DEFAULT_MARKERS: tuple[str, str] = ("DONE:", "BLOCKED:")


def markers(registry: Path) -> list[str]:
    """The registry's verdict words from ``settings.json``, read tolerantly.

    Anything that isn't a non-empty list of non-empty strings is the
    default, because a damaged settings file must never stop a start
    or a help command.
    """
    value = setting_value(registry, DONE_MARKERS_KEY)
    if not isinstance(value, list) or not value or any(
            not isinstance(item, str) or not item for item in value):
        return list(DEFAULT_MARKERS)
    return [item for item in value if isinstance(item, str)]


def render(
    name: str | None, manager: str | None, words: Sequence[str], cloud: bool = False,
) -> str:
    """The orientation for ``name``, who answers to ``manager``.

    Either name may be unknown; a cloud agent gets the paragraph that
    admits no watcher reads its verdict. Paragraphs joined by blank
    lines, no trailing newline, ASCII only.
    """
    if name is not None and manager is not None:
        opening = f"You are {name}, and you answer to {manager} through agentctl."
    elif name is not None:
        opening = f"You are {name}, an agent managed through agentctl."
    elif manager is not None:
        opening = f"You are an agent who answers to {manager} through agentctl."
    else:
        opening = "You are an agent managed through agentctl."
    if len(words) == 2:
        finished, blocked = words
        verdict = (
            "When you stop working on an assignment, open your reply with one of two "
            f"words. {finished} means the work is finished and someone can check it. "
            f"{blocked} means you can't go further, including when you're waiting on "
            "a test run, a review or a decision; say what you're waiting on in the "
            f"same line. Don't write {finished} for work that's merely paused, and "
            "don't invent other state words. Progress notes while you're still "
            "working need no such line."
        )
    else:
        verdict = (
            "When you stop working on an assignment, open your reply with one of "
            f"these exact prefixes: {', '.join(words)}. When you're waiting on a "
            "test run, a review or a decision, say what you're waiting on in the "
            "same line, and don't use a finished word for work that's merely "
            "paused. Don't invent other state words. Progress notes while you're "
            "still working need no such line."
        )
    if cloud:
        recipient = (f"messages to {manager}" if manager is not None
                     else "messages to your manager")
        messaging = (
            "No watcher reads a cloud agent's verdict, so your reply is what a "
            "person reads. Put the verdict word and the whole report in that reply, "
            "and don't assume anyone is notified until they look. Message other "
            "agents with agentctl send where it's available, never by typing into "
            f"their terminal; {recipient} use --queue-only unless you need proof of "
            "delivery in this turn. A successful send means the message arrived, "
            "not that anyone acted on it; agentctl adv delivery receipt NAME ID "
            "says where a message ended."
        )
    else:
        recipient = (f"Messages to {manager}" if manager is not None
                     else "Messages to your manager")
        messaging = (
            "Message other agents with agentctl send, never by typing into their "
            f"terminal. {recipient} use --queue-only unless you need proof of "
            "delivery in this turn. Where watch-agents runs, send no completion "
            "message: your verdict, reply, and handoff are the report, with the "
            "idle episode as backstop. Still send for a question, or when no "
            "watcher runs. A successful send means the message arrived, not that "
            "anyone acted on it; agentctl adv delivery receipt NAME ID says where "
            "a message ended."
        )
    return "\n\n".join((
        opening, verdict, messaging,
        "Run agentctl orientation to read this again.",
    ))


def with_brief(text: str, brief: str) -> str:
    """The orientation above a brief, the brief verbatim below it."""
    return f"{text}\n\n{brief}"


def slash_brief(brief: str) -> bool:
    """Whether a brief must travel bare, orientation following separately.

    A single-line slash command (a ``/goal`` brief included) is a
    command only while it stands alone: after any spaces or tabs, ``/``,
    an ASCII letter, then ASCII letters, digits, ``_``, ``:`` or ``-``,
    and then nothing or a space and arguments. A path such as
    ``/tmp/build.log`` or a second line is not one. The shape matches
    the Rust edition's ``is_slash_command`` over the trimmed brief.
    """
    line = brief.strip().lstrip(" \t")
    if "\n" in line or "\r" in line or not line.startswith("/"):
        return False
    command = line[1:]
    name = command.partition(" ")[0]
    return bool(name) and name[0].isascii() and name[0].isalpha() and all(
        value.isascii() and (value.isalnum() or value in "_:-") for value in name
    )
