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

import unicodedata
from collections.abc import Sequence
from pathlib import Path

from agentctl.profiles import setting_value

#: Rust's ``trim()`` set, the Unicode White_Space property, spelled
#: out because Python's ``strip()`` also removes ``\x1c``-``\x1f``:
#: ``"\x1c/goal foo"`` must classify the same in both editions, and a
#: marker's leading or trailing whitespace must mean the same thing.
RUST_WHITESPACE = (
    "\t\n\x0b\x0c\r \x85\xa0\u1680"
    "\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a"
    "\u2028\u2029\u202f\u205f\u3000"
)

#: The ``settings.json`` key that sets the verdict words a registry
#: teaches and watches for: 1 to 16 markers, each 1 to 64 bytes (see
#: :func:`validate_markers`). With exactly two, the order is finished,
#: then blocked. Absent or unusable is the ``DONE:`` / ``BLOCKED:``
#: default.
DONE_MARKERS_KEY = "done_markers"

#: Most verdict words a registry may set.
MAX_MARKERS = 16
#: Most bytes one verdict word may hold. Sixteen of these keep the
#: rendered orientation near a kilobyte, clear of both the typed
#: prompt limit and the turnover journal bound.
MAX_MARKER_BYTES = 64

#: The verdict words when the registry doesn't set its own.
DEFAULT_MARKERS: tuple[str, str] = ("DONE:", "BLOCKED:")


#: Unicode's ``Default_Ignorable_Code_Point`` ranges, plus the
#: interlinear-annotation format characters U+FFF9-U+FFFB that
#: Unicode leaves out of them, spelled out because neither edition's
#: standard library exposes the property and the rule has to mean
#: the same bytes in both.
_RENDERED_AWAY: tuple[tuple[int, int], ...] = (
    (0x00AD, 0x00AD), (0x034F, 0x034F), (0x061C, 0x061C),
    (0x115F, 0x1160), (0x17B4, 0x17B5), (0x180B, 0x180F),
    (0x200B, 0x200F), (0x202A, 0x202E), (0x2060, 0x206F),
    (0x3164, 0x3164), (0xFE00, 0xFE0F), (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0), (0xFFF0, 0xFFFB), (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A), (0xE0000, 0xE0FFF),
)


def _rendered_away(character: str) -> bool:
    return any(low <= ord(character) <= high for low, high in _RENDERED_AWAY)


def validate_markers(words: Sequence[str]) -> str | None:
    """Why ``words`` can't be verdict words, when they can't.

    The rule mirrors what the parsers strip, because a marker they
    strip away can never match: interactive verdicts strip leading
    whitespace and one reply bullet, the headless one also ``*``,
    ``_`` and ``#``, and the queue's text rule rewrites the taught
    text while a watcher would keep the raw bytes -- it escapes
    control and direction characters, and it types U+2028 and
    U+2029 as a line feed, so an interior separator would teach one
    word across two lines. Default-ignorable and
    interlinear-annotation characters go the same way, since a screen
    may render them away. So: 1 to 16 markers, no duplicates, each 1
    to 64 bytes with no leading or trailing whitespace, no control,
    direction, line-separator, default-ignorable or
    interlinear-annotation character anywhere (tabs and newlines
    included), and a first character that isn't whitespace, ``*``,
    ``_``, ``#``
    or a reply bullet. A marker that's a prefix of another still
    matches, so it isn't refused. The Rust edition holds the same
    rule in the same words, and its pinned ``--done-marker`` flag
    takes it too, as a usage error rather than a fallback; this
    edition has no watcher, so a Python start simply has to teach
    words that watcher can hear.
    """
    if not words or len(words) > MAX_MARKERS:
        return f"it must hold 1 to {MAX_MARKERS} markers, got {len(words)}"
    for index, marker in enumerate(words):
        at = f"marker {index + 1}"
        size = len(marker.encode("utf-8"))
        if not marker or size > MAX_MARKER_BYTES:
            return f"{at} must be 1 to {MAX_MARKER_BYTES} bytes, got {size}"
        if marker in words[:index]:
            return f"{at} duplicates an earlier marker"
        if marker.strip(RUST_WHITESPACE) != marker:
            return f"{at} has leading or trailing whitespace"
        if any(unicodedata.category(character) == "Cc"
               or "\u202a" <= character <= "\u202e"
               or "\u2066" <= character <= "\u2069"
               or character in "\u2028\u2029"
               or _rendered_away(character) for character in marker):
            return (f"{at} holds a control, direction, line-separator, "
                    "default-ignorable or interlinear-annotation character")
        # The whitespace test is redundant after the trim test above;
        # it stays so this list reads as the whole first-character
        # rule in one place.
        if marker[0] in RUST_WHITESPACE or marker[0] in "*_#\u25c6\u25cf\u23fa\u2022":
            return (f"{at} starts with whitespace, *, _, # or a reply bullet, "
                    "which the verdict parsers strip")
    return None


def markers(registry: Path) -> tuple[list[str], str | None]:
    """The registry's verdict words, with a warning for an unusable key.

    A missing file or key, and a damaged file too, is the default
    without comment -- :func:`agentctl.profiles.setting_value` can't
    tell damaged from absent, and the Rust edition stays silent
    there as well, which is what keeps the editions identical --
    because a damaged settings file must never stop a start or a
    help command. A value that's present but unusable (not a list of
    strings :func:`validate_markers` accepts) is the default whole,
    with the warning naming why, since teaching words nothing
    listens for must never fail silently. There's no silent wrapper,
    because a wrapper would invite a caller to drop the warning.
    """
    value = setting_value(registry, DONE_MARKERS_KEY)
    if value is None:
        return list(DEFAULT_MARKERS), None

    def unusable(problem: str) -> tuple[list[str], str]:
        return list(DEFAULT_MARKERS), (
            f"{DONE_MARKERS_KEY} in {registry / 'settings.json'} is unusable: "
            f"{problem}; using DONE: and BLOCKED:")

    if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
        return unusable("it must be a list of strings")
    words = [item for item in value if isinstance(item, str)]
    problem = validate_markers(words)
    return (words, None) if problem is None else unusable(problem)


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
    and then nothing or a space or tab and arguments. The tab matters,
    because the goal parser accepts ``/goal\\tfix it`` and a brief used
    to travel bare whatever it held, so prose above that form would
    turn a working goal into ordinary text. A path such as
    ``/tmp/build.log`` or a second line is not one. The shape matches
    the Rust edition's ``is_slash_command`` over the trimmed brief,
    trimmed with Rust's own set; widening that predicate didn't widen
    raw slash, whose control check still refuses a tab.
    """
    line = brief.strip(RUST_WHITESPACE).lstrip(" \t")
    if "\n" in line or "\r" in line or not line.startswith("/"):
        return False
    command = line[1:]
    ends = [at for at in (command.find(" "), command.find("\t")) if at >= 0]
    name = command[:min(ends)] if ends else command
    return bool(name) and name[0].isascii() and name[0].isalpha() and all(
        value.isascii() and (value.isalnum() or value in "_:-") for value in name
    )
