"""Verified prompt submission for terminal agent composers.

A terminal agent accepts a prompt in two separate steps: the text is staged in
its composer, and a submission key moves it into the conversation (or into the
agent's own queue while it is busy). Sending the key is not proof that the
second step happened. An agent can drop a key while it is redrawing or running
its own hooks, and the text then stays in the composer indefinitely.

This module drives both steps against the rendered screen and reports one of
three outcomes:

* nothing was typed (``PromptNotStaged``) -- the prompt is safe to retry;
* the text was staged but never left the composer
  (``PromptStagedNotSubmitted``) -- it is visible and unsubmitted, so it must
  not be typed again automatically;
* the text left the composer and the screen corroborates a submission
  (a ``SubmissionReceipt``).

Any other failure after typing began is ambiguous and is raised as
``HerdrUnavailable``, which callers treat as possibly submitted.
"""

from __future__ import annotations

import re
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from typing import Protocol

from agentctl.errors import HerdrUnavailable

__all__ = [
    "ComposerView",
    "PromptNotStaged",
    "PromptStagedNotSubmitted",
    "SubmissionReceipt",
    "VERIFIED_HARNESSES",
    "codex_idle_composer",
    "composer_view",
    "render_screen",
    "submit_verified",
]

#: Harnesses whose composer layout this module can read.
VERIFIED_HARNESSES = frozenset({"claude", "codex"})

_BRACKETED_PASTE_START = "\x1b[200~"
_BRACKETED_PASTE_END = "\x1b[201~"
#: Screen rows requested for every composer read.
SCREEN_LINES = 200
#: Maximum wait for pasted text to appear in the composer before any key is sent.
#:
#: The wait ends at the first read that shows the paste, about 0.1 s after it in the
#: usual case. It is long because giving up leaves the paste unsubmitted in the
#: composer, where the draft check then holds every later prompt, and a paste typed
#: into a busy agent's pane has gone unseen for 3 s and then been found in its composer.
#: A paste that shows late or never costs the rest of the wait: the queue drain that
#: typed it keeps its queue and pane locks meanwhile, so other agentctl senders to the
#: pane wait too, and any new paste placeholder drawn in that time, even another
#: sender's, counts as this paste.
STAGE_TIMEOUT_SECONDS = 60.0
#: Maximum time spent retrying the submission key and waiting for corroboration.
SUBMIT_TIMEOUT_SECONDS = 60.0
#: Maximum time spent waiting, before typing anything, for a recognisable composer.
#: Herdr can report a freshly launched harness ready before it has drawn its
#: composer; nothing is typed while waiting, so the wait cannot duplicate a prompt.
COMPOSER_WAIT_SECONDS = 15.0
#: First wait before a still-staged prompt receives another submission key.
FIRST_RETRY_SECONDS = 0.5
#: Upper bound on the doubling wait between submission keys.
MAX_RETRY_SECONDS = 4.0
#: Screen polling interval while waiting.
POLL_SECONDS = 0.1
SECOND_ENTER_DELAY_SECONDS = 1.0

_SGR = re.compile(r"\x1b\[([0-9;:]*)m")
_ESCAPE = re.compile(
    r"\x1b(?:\[[0-9;:?<=>]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[PX^_][^\x1b]*\x1b\\|[@-Z\\-_])"
)
_RULE_CHARACTERS = frozenset("─━═")
_PASTE_PLACEHOLDER = re.compile(r"\[Pasted (?:text #\d+|Content \d+ chars)")
_QUEUE_MARKERS = (
    "Press up to edit queued messages",
    "edit last queued message",
    "Queued follow-up inputs",
)
_WORKING_MARKER = "esc to interrupt"
_CODEX_QUEUE_HINT = "tab to queue message"
#: Glyphs Codex draws in column 0 of its composer's first row. Earlier releases
#: draw ``›``; v0.159.1 draws ``»``, and keeps ``›`` for selection lists such as
#: its folder-trust prompt.
_CODEX_COMPOSER_MARKERS = ("›", "»")
#: Codex's rotating composer placeholders (mirrors the Rust harness list).
_CODEX_PLACEHOLDERS = (
    "Ask Codex to do anything",
    "Explain this codebase",
    "Summarize recent commits",
    "Implement {feature}",
    "Find and fix a bug in @filename",
    "Write tests for @filename",
    "Improve documentation in @filename",
    "Run /review on my current changes",
    "Use /skills to list available skills",
)


def _is_braille_pattern(character: str) -> bool:
    """Whether ``character`` is a braille pattern cell (U+2800-U+28FF)."""
    return "\u2800" <= character <= "\u28ff"


def _without_braille_and_whitespace(text: str) -> str:
    return "".join(
        character for character in text
        if not character.isspace() and not _is_braille_pattern(character)
    )


def _is_subsequence(needle: str, haystack: str) -> bool:
    iterator = iter(haystack)
    return all(any(candidate == character for candidate in iterator) for character in needle)


def _codex_only_placeholder_and_braille(composer: str) -> bool:
    """Whether a Codex composer holds only a known placeholder, braille cells and whitespace.

    Codex draws an idle particle animation in braille-pattern cells over its
    placeholder line. Those cells are decoration, not a draft. The judgement
    uses the composer as drawn, never its solid rows alone (#3089
    codex-spinner-drain): solid rows blank faint and reverse-video cells, so
    they cannot tell a faint known placeholder from faint foreign text, an
    unknown faint spinner, or a placeholder with faint words beside it. Any
    other drawn content fails closed and reads as composer text.
    """
    if _PASTE_PLACEHOLDER.search(composer) is not None:
        return False
    drawn = _without_braille_and_whitespace(composer)
    if not drawn:
        return True
    for placeholder in _CODEX_PLACEHOLDERS:
        compact_placeholder = "".join(placeholder.split())
        if drawn == compact_placeholder:
            return True
        # Braille cells overlaid on a placeholder replace some of its
        # cells, leaving a long in-order fragment of the placeholder.
        if len(drawn) * 2 >= len(compact_placeholder) and _is_subsequence(drawn, compact_placeholder):
            return True
    return False


_CODEX_READY_BLOCKERS = (
    _WORKING_MARKER, _CODEX_QUEUE_HINT, *_QUEUE_MARKERS,
    "paste again to expand", "trust this folder?", "trust and continue",
    "approval required", "requires approval", "approve this", "would you like to run",
    "press enter to continue", "enter to confirm", "esc to cancel",
    " to interrupt", "messages to be submitted after next tool call",
    "messages to be submitted at end of turn", "enter to submit answer",
    "enter to submit all", "allow command?", "do you trust the contents of this directory?",
)
_CODEX_LIVE_TIMER = re.compile(
    r"^(?:[•◦][ \t]+)?[^\s›•◦■✗✓─][^\r\n]* "
    r"\((?:[0-9]+[hm] )*[0-9]+s(?: • [^\r\n]+? to interrupt)?\)"
    r"(?: · [^\r\n]*)?$"
)
_CODEX_QUEUED_ROWS = (
    "queued follow-up inputs", "messages to be submitted after next tool call",
    "messages to be submitted at end of turn",
)


#: Set while a queue drain types into a pane that is working: a prompt the agent then never
#: accepts is taken back out of the composer and reported as not typed, so it stays pending.
_WITHDRAW_UNACCEPTED: ContextVar[bool] = ContextVar("agentctl_withdraw_unaccepted", default=False)
_FOLLOWUP_KEY: ContextVar[str | None] = ContextVar("agentctl_followup_key", default=None)
#: Keys that move to the end of the composer's current row and delete back to its start.
CLEAR_ROW_KEYS = ("ctrl+e", "ctrl+u")
#: Sent when a pair of :data:`CLEAR_ROW_KEYS` changed nothing, as on an empty row.
CLEAR_CHARACTER_KEY = "backspace"
#: Most pairs of :data:`CLEAR_ROW_KEYS` one :func:`clear_composer` sends.
MAX_CLEAR_ROUNDS = 64


@contextmanager
def withdrawing_unaccepted() -> Iterator[None]:
    """Within this block, :func:`submit_verified` takes back a prompt the agent never accepts."""
    token = _WITHDRAW_UNACCEPTED.set(True)
    try:
        yield
    finally:
        _WITHDRAW_UNACCEPTED.reset(token)


def withdraw_requested() -> bool:
    """Whether the current delivery types into a working pane (see :func:`withdrawing_unaccepted`)."""
    return _WITHDRAW_UNACCEPTED.get()


def followup_requested() -> bool:
    """Whether the current delivery submits a follow-up to a working pane (see :func:`working_followup`)."""
    return _FOLLOWUP_KEY.get() is not None


@contextmanager
def working_followup(key: str | None) -> Iterator[None]:
    """Use the harness adapter's follow-up key without changing ordinary submissions."""
    token = _FOLLOWUP_KEY.set(key)
    try:
        yield
    finally:
        _FOLLOWUP_KEY.reset(token)


#: Stamp fields for confirmed input effects (Rust parity, #2874/#2875).
INPUT_WRITTEN_FIELDS = {
    "paste": "paste_written_at",
    "key": "key_sent_at",
    "prompt": "prompt_written_at",
}


class InputStamps:
    """The first confirmed input effect of each kind during one typing (#2874/#2875).

    A queue drain installs one while it types, and the client records each
    effect Herdr confirmed: the paste written, a key sent, or a native
    prompt. The drain's reach verdict weighs these stamps, and ``on_stamp``
    records each one durably on the inflight item as it happens, so a crash
    mid-typing still leaves the evidence (a failed write loses only the
    evidence, never the prompt).
    """

    def __init__(self, on_stamp: Callable[[str, float], None] | None = None) -> None:
        self.stamps: dict[str, float] = {}
        self._on_stamp = on_stamp

    def record(self, field: str) -> None:
        """Stamp ``field`` with the current time, once, and persist it."""
        if field in self.stamps:
            return
        when = time.time()
        self.stamps[field] = when
        if self._on_stamp is not None:
            self._on_stamp(field, when)


_INPUT_STAMPS: ContextVar[InputStamps | None] = ContextVar(
    "agentctl_input_stamps", default=None)


@contextmanager
def recording_input(stamps: InputStamps) -> Iterator[None]:
    """Record confirmed input effects into ``stamps`` within this block."""
    token = _INPUT_STAMPS.set(stamps)
    try:
        yield
    finally:
        _INPUT_STAMPS.reset(token)


def note_input_started() -> None:
    """Record that typing began, before the first input effect (#2874/#2875)."""
    stamps = _INPUT_STAMPS.get()
    if stamps is not None:
        stamps.record("paste_started_at")


def note_input_written(kind: str) -> None:
    """Record one confirmed input effect: ``paste``, ``key``, or ``prompt``."""
    stamps = _INPUT_STAMPS.get()
    field = INPUT_WRITTEN_FIELDS.get(kind)
    if stamps is not None and field is not None:
        stamps.record(field)


class PromptNotStaged(HerdrUnavailable):
    """No prompt text was typed; the durable request remains safe to retry."""


class PromptStagedNotSubmitted(HerdrUnavailable):
    """Prompt text is visible in the composer and was not submitted."""


@dataclass(frozen=True)
class SubmissionReceipt:
    """Positive evidence that a staged prompt left the composer."""

    key: str
    key_presses: int
    elapsed_seconds: float
    evidence: str


@dataclass(frozen=True)
class ComposerView:
    """One screen split around the agent's composer."""

    transcript: str
    composer: str
    composer_solid: str
    footer: str


class PromptTerminal(Protocol):
    """Terminal operations used by :func:`submit_verified`."""

    def read_screen(self, pane_id: str) -> str:
        """Return visible rows with SGR styling retained."""

    def send_text(self, pane_id: str, text: str) -> None:
        """Insert literal bytes without a submission key."""

    def send_keys(self, pane_id: str, keys: str) -> None:
        """Send one named key."""


def render_screen(screen: str) -> list[tuple[str, str]]:
    """Return ``(plain, solid)`` per row; ``solid`` omits faint and reverse-video cells.

    Agents draw composer placeholders and the cursor cell in faint or reverse
    video. Omitting those cells lets an empty composer be told apart from one
    holding a typed draft without a list of placeholder sentences.
    """
    rows: list[tuple[str, str]] = []
    faint = False
    reverse = False
    for raw in screen.replace("\r", "").split("\n"):
        plain: list[str] = []
        solid: list[str] = []
        index = 0
        while index < len(raw):
            character = raw[index]
            if character == "\x1b":
                sgr = _SGR.match(raw, index)
                if sgr is not None:
                    faint, reverse = _apply_sgr(sgr.group(1), faint, reverse)
                    index = sgr.end()
                    continue
                escape = _ESCAPE.match(raw, index)
                index = escape.end() if escape is not None else index + 1
                continue
            if character < " " and character != "\t":
                index += 1
                continue
            plain.append(character)
            solid.append(" " if faint or reverse else character)
            index += 1
        rows.append(("".join(plain), "".join(solid)))
    return rows


def _apply_sgr(parameters: str, faint: bool, reverse: bool) -> tuple[bool, bool]:
    codes = [part.split(":")[0] for part in parameters.split(";")] if parameters else ["0"]
    index = 0
    while index < len(codes):
        code = codes[index]
        if code in ("", "0"):
            faint = reverse = False
        elif code == "2":
            faint = True
        elif code == "22":
            faint = False
        elif code == "7":
            reverse = True
        elif code == "27":
            reverse = False
        elif code in ("38", "48", "58") and index + 1 < len(codes):
            # Extended colours carry operands (5;N or 2;R;G;B) that are not attributes.
            index += 2 if codes[index + 1] == "5" else 4 if codes[index + 1] == "2" else 0
        index += 1
    return faint, reverse


def _is_rule(line: str) -> bool:
    stripped = line.strip()
    return len(stripped) >= 3 and all(character in _RULE_CHARACTERS for character in stripped)


def _is_labelled_rule(line: str) -> bool:
    """Return whether ``line`` is a rule, possibly with a label drawn into it.

    Claude can draw session state into the top border of its composer, as in
    ``──────── ultracode ─``. Such a row still starts and ends with rule
    characters; whatever lies between the two runs is the label.
    """
    stripped = line.strip()
    leading = len(stripped) - len(stripped.lstrip("".join(_RULE_CHARACTERS)))
    trailing = len(stripped) - len(stripped.rstrip("".join(_RULE_CHARACTERS)))
    return len(stripped) >= 3 and leading >= 1 and trailing >= 1 and leading + trailing >= 3


def _claude_view(rows: list[tuple[str, str]]) -> ComposerView | None:
    # A labelled top border is tried only when two plain rules do not already
    # frame a composer, so a draft row that happens to look like a labelled
    # rule cannot change how an unlabelled screen is split.
    view = _claude_view_framed(rows, _is_rule)
    if view is not None:
        return view
    view = _claude_view_framed(rows, _is_labelled_rule)
    return view if view is not None else _claude_view_unframed(rows)


def _claude_view_unframed(rows: list[tuple[str, str]]) -> ComposerView | None:
    """The composer when its top rule is not visible (#1546): a tall draft
    grows the composer upward until the top border leaves the visible
    frame, leaving only the `❯` row, its continuation rows, and the
    bottom rule."""
    bottom = next((index for index in range(len(rows) - 1, -1, -1) if _is_rule(rows[index][0])), None)
    if bottom is None:
        return None
    marker = next((index for index in range(bottom - 1, -1, -1)
                   if rows[index][0].lstrip().startswith("❯")), None)
    if marker is None or any(_is_rule(rows[index][0]) for index in range(marker + 1, bottom)):
        return None
    body = rows[marker:bottom]
    plain_lines = [plain for plain, _ in body]
    solid_lines = [solid for _, solid in body]
    marker_offset = len(body[0][0]) - len(body[0][0].lstrip())
    plain_lines[0] = plain_lines[0][marker_offset + 1:]
    solid_lines[0] = solid_lines[0][marker_offset + 1:]
    return ComposerView(
        transcript="\n".join(plain for plain, _ in rows[:marker]),
        composer="\n".join(plain_lines),
        composer_solid="\n".join(solid_lines),
        footer="\n".join(plain for plain, _ in rows[bottom + 1:]),
    )


def _claude_view_framed(
    rows: list[tuple[str, str]], is_top: Callable[[str], bool],
) -> ComposerView | None:
    """Split ``rows`` at the last plain rule and the nearest row above it accepted by ``is_top``."""
    bottom = next((index for index in range(len(rows) - 1, -1, -1) if _is_rule(rows[index][0])), None)
    if bottom is None:
        return None
    top = next((index for index in range(bottom - 1, -1, -1) if is_top(rows[index][0])), None)
    if top is None:
        return None
    body = rows[top + 1:bottom]
    if not body or not body[0][0].lstrip().startswith("❯"):
        return None
    plain_lines = [plain for plain, _ in body]
    solid_lines = [solid for _, solid in body]
    marker_offset = len(body[0][0]) - len(body[0][0].lstrip())
    plain_lines[0] = plain_lines[0][marker_offset + 1:]
    solid_lines[0] = solid_lines[0][marker_offset + 1:]
    return ComposerView(
        transcript="\n".join(plain for plain, _ in rows[:top]),
        composer="\n".join(plain_lines),
        composer_solid="\n".join(solid_lines),
        footer="\n".join(plain for plain, _ in rows[bottom + 1:]),
    )


def _codex_status_row(line: str) -> bool:
    """Whether ``line`` is Codex's status row, parsed by shape: an indented
    ``<model> <effort> · /path [· <thread title>]`` row. The field after the
    first `` · `` must name an absolute or home-relative path; model names
    and efforts are never enumerated, so new ones need no list here."""
    if not line.startswith("  "):
        return False
    fields = line.lstrip().split(" · ")
    if len(fields) < 2 or not fields[0]:
        return False
    path = fields[1].lstrip()
    return path.startswith("/") or path.startswith("~/")


def _codex_view(rows: list[tuple[str, str]]) -> ComposerView | None:
    populated = [index for index, (plain, _) in enumerate(rows) if plain.strip()]
    if len(populated) < 2:
        return None
    footer = populated[-1]
    if not rows[footer][0].startswith("  "):
        return None
    # Codex v0.169 draws two footer rows under the composer: the status row
    # (see _codex_status_row) and a hint row under it (`← for agents · ? for
    # shortcuts`, a queue hint, or a warning notice). The composer ends at
    # its own boundary — the blank row above the status row — so when the
    # row directly above the last row parses as the status row and a blank
    # row separates it from the composer, the footer starts there instead.
    if len(populated) >= 2:
        above = populated[-2]
        if (
            above + 1 == footer
            and above > 0
            and not rows[above - 1][0].strip()
            and _codex_status_row(rows[above][0])
        ):
            footer = above
    start = None
    for index in range(footer - 1, -1, -1):
        plain = rows[index][0]
        if plain.startswith(_CODEX_COMPOSER_MARKERS):
            start = index
            break
        if plain.strip() and not plain.startswith("  "):
            return None
    if start is None:
        return None
    # Populated rows below a blank row inside the candidate, under a
    # composer holding only its placeholder, are footer rows this reader
    # could not classify (a future layout). Reading them as composer text
    # would refuse a send over words nobody typed, so the composer is
    # unrecognisable instead: unknown never reads as a draft. Under a
    # composer holding real text they are its own later paragraphs, which
    # a multi-paragraph draft relies on, so they stay composer text.
    blank = next(
        (i for i in range(start + 1, footer) if not rows[i][0].strip()), None
    )
    if blank is not None and any(rows[i][0].strip() for i in range(blank + 1, footer)):
        head_plain = [plain for plain, _ in rows[start:blank]]
        head_plain[0] = head_plain[0][1:]
        if _codex_only_placeholder_and_braille("\n".join(head_plain)):
            return None
    body = rows[start:footer]
    plain_lines = [plain for plain, _ in body]
    solid_lines = [solid for _, solid in body]
    plain_lines[0] = plain_lines[0][1:]
    solid_lines[0] = solid_lines[0][1:]
    if _codex_only_placeholder_and_braille("\n".join(plain_lines)):
        solid_lines = ["" for _ in solid_lines]
    else:
        # Unknown drawn content is composer text, faint cells included
        # (#3089 codex-spinner-drain). Keeping the drawn rows as the solid
        # rows makes every generic gate agree: the baseline refuses to type,
        # the composer is neither empty nor idle, and a key path must
        # attribute the whole content before it presses anything.
        solid_lines = list(plain_lines)
    return ComposerView(
        transcript="\n".join(plain for plain, _ in rows[:start]),
        composer="\n".join(plain_lines),
        composer_solid="\n".join(solid_lines),
        footer="\n".join(plain for plain, _ in rows[footer:]),
    )


def composer_view(harness: str, screen: str) -> ComposerView | None:
    """Locate the composer of a supported harness, or ``None`` when it is not recognisable."""
    rows = render_screen(screen)
    if harness == "claude":
        return _claude_view(rows)
    if harness == "codex":
        return _codex_view(rows)
    return None


def codex_idle_composer(screen: str) -> bool:
    """Recognize an empty idle Codex editor; this is no proof of its recipient.

    Busy Codex screens retain their editor. A live elapsed timer without a later
    response, or an active queue or dialog in the final sixteen rows, refuses readiness.
    """
    view = composer_view("codex", screen)
    if view is None or not _codex_only_placeholder_and_braille(view.composer):
        return False
    footer = view.footer.strip()
    if not (
        ("·" in footer and re.search(r"(?:^|\s)(?:~/|/)(?:\S|$)", footer) is not None)
        or "? for shortcuts" in footer
        or re.search(r"\b\d+(?:\.\d+)?% context (?:left|remaining)\b", footer) is not None
    ):
        return False
    active_timer = False
    for row in view.transcript.splitlines():
        if _CODEX_LIVE_TIMER.fullmatch(row.rstrip()) is not None:
            active_timer = True
        elif (row.startswith(("•", "◦", "■", "✗", "✓"))
                and not any(label in row.casefold() for label in _CODEX_QUEUED_ROWS)):
            active_timer = False
    if active_timer:
        return False
    rows = [plain for plain, _solid in render_screen(screen)]
    while rows and not rows[-1].strip():
        rows.pop()
    active = "\n".join(
        row for row in rows[-16:] if _CODEX_LIVE_TIMER.fullmatch(row.rstrip()) is None
    ).casefold()
    if all(label in active for label in ("all results", "filesystem only", "plugins")):
        return False
    return not any(marker.casefold() in active for marker in _CODEX_READY_BLOCKERS)


def _compact(text: str) -> str:
    return "".join(text.split())


def _suffix(text: str, length: int) -> str:
    compact = _compact(text)
    return compact[-length:] if len(compact) > length else compact


def _staged(view: ComposerView, text: str, placeholders_before: int) -> bool:
    # Faint placeholder text is excluded so a short prompt is not "found" inside it.
    composer = _compact(view.composer_solid)
    wanted = _compact(text)
    if not wanted:
        return False
    if wanted in composer or _suffix(text, 80) in composer:
        return True
    return len(_PASTE_PLACEHOLDER.findall(view.composer)) > placeholders_before


def _transcript_count(view: ComposerView, text: str) -> int:
    return _compact(view.transcript).count(_suffix(text, 40))


#: Inline Markdown markup a harness may drop when it prints a submitted prompt (Claude
#: shows `code` without its backticks); read-back compares the prompt and the screen
#: with it removed from both.
_RENDERED_MARKUP = frozenset("`*_~\\")


def _readback_form(text: str) -> str:
    """Text as read-back compares it: no whitespace and no droppable inline markup."""
    return "".join(char for char in _compact(text) if char not in _RENDERED_MARKUP)


def _readback_tail(text: str) -> str:
    """The end of a prompt that read-back looks for in a pane."""
    return _readback_form(text)[-40:]


def _readback_head(text: str) -> str:
    """The first 40 characters of a prompt as read-back compares it: with its tail, the
    part that tells one prompt from another. The tail alone does not: every prompt a chat
    bridge types ends in the same boilerplate."""
    return _readback_form(text)[:40]


def _readback_mid(text: str) -> str:
    """The middle 40 characters of a prompt as read-back compares it. Head and tail
    together still cannot tell two long briefs by one sender apart: both open with the
    same sender header and close with the same boilerplate, so an earlier brief in a
    pane matched a later one's head and tail and counted as its old copy (#1427
    agentctl-misroute-false-positive). The middle is the brief's own work, so a screen
    counts as showing a long prompt only when it shows the middle as well as the ends:
    a robust fingerprint of head, middle, and tail, never a full-text match against a
    rendered screen, which wrapping, paste placeholders, and redraws defeat."""
    form = _readback_form(text)
    start = max(0, (len(form) - 40) // 2)
    return form[start:start + 40]


def _fingerprint_shows(screen: str, text: str) -> bool:
    """Whether ``screen`` shows the prompt ``text``: its fingerprint (see
    ``_readback_mid``) shows, compared as read-back compares it."""
    form = _readback_form(screen)
    return (_readback_head(text) in form and _readback_mid(text) in form
            and _readback_tail(text) in form)


def _shows_outside_tool_output(screen: str, text: str) -> bool:
    """Whether ``screen`` shows the prompt ``text`` anywhere but in tool output rows
    (``⎿`` or ``└``): words a command printed, such as a coordinator reading another
    pane, are no evidence that a paste landed in this pane."""
    kept = [line for line in screen.splitlines()
            if not line.lstrip().startswith(("⎿", "└"))]
    return _fingerprint_shows("\n".join(kept), text)


# Markers that start the rows where typed input lands in a harness pane: the composer and the
# user turns above it. Claude Code and Muse draw both after ``❯``; Codex draws a user turn after
# ``›``, input it holds for a running turn after ``↳``, and its input box after ``»``.
_INPUT_MARKERS = ("❯", "›", "↳", "»")


def _input_occurrences(screen: str, text: str) -> int:
    """How often ``text`` shows, compared as read-back compares it, only where typed input lands
    in another agent's pane: in a run of rows that starts with an input-marker row and goes on
    over the blank and indented rows under it, up to a row at the left edge, a rule, or a tool
    output row (``⎿`` or ``└``). The same words printed anywhere else, such as in the output of
    a command that read this target's screen, were not typed into that pane.

    One input region counts only when it holds the text's head, middle, and tail: a peer
    that received a different prompt ending in the same words, or an earlier brief by
    the same sender, alike at both ends, shows less than the fingerprint and counts
    nothing."""
    tail = _readback_tail(text)
    if not tail:
        return 0
    head = _readback_head(text)
    mid = _readback_mid(text)
    regions: list[list[str]] = []
    open_region = False
    for line in screen.splitlines():
        stripped = line.lstrip()
        if any(stripped == marker or stripped.startswith((marker + " ", marker + "\u00a0"))
               for marker in _INPUT_MARKERS):
            regions.append([])
            open_region = True
        elif not stripped:
            continue
        elif (not open_region or len(stripped) == len(line) or stripped.startswith(("⎿", "└"))
              or set(stripped) <= {"─", "━", "═"}):
            open_region = False
            continue
        if regions:
            regions[-1].append(line)
    total = 0
    for region in regions:
        form = _readback_form("\n".join(region))
        if head in form and mid in form:
            total += form.count(tail)
    return total


def transcript_input_count(view: ComposerView, text: str) -> int:
    """Copies of ``text`` where typed input lands above the composer (#2874/#2875).

    The definite-state screen proof counts these, not raw text matches: words
    a command printed into tool output are no evidence a paste landed.
    """
    return _input_occurrences(view.transcript, text)


#: Headings, lowercased, under which Codex lists the messages it holds while a turn runs: a
#: prompt submitted with Enter mid-turn waits for the next tool call, one sent with Tab for the
#: end of the turn.
_CODEX_PENDING_HEADINGS = (
    "messages to be submitted after next tool call", "messages to be submitted at end of turn",
    "queued follow-up inputs", "queued follow-up messages",
)
#: Shortest pending-message preview, without blanks, that counts as the start of a longer prompt.
_CODEX_PREVIEW_MIN_CHARS = 12
#: Receipt evidence that Codex shows the prompt among the messages it holds for its turn.
HELD_PROMPT_EVIDENCE = "Codex lists the prompt among the messages it holds for its turn"


def codex_pending_previews(transcript: str) -> list[str]:
    """The messages Codex lists as held in ``transcript``, each without blanks or its ``↳``.

    Codex draws each held message as ``  ↳ `` and its first row, then up to two more wrapped
    rows indented by four columns, and a ``    …`` row when it cut the rest, so a preview is
    the start of the message and a long prompt held this way never shows its end.
    """
    previews: list[str] = []
    current: str | None = None
    in_block = False
    for line in transcript.splitlines():
        trimmed = line.lstrip()
        if trimmed.startswith("•") and any(h in trimmed.lower() for h in _CODEX_PENDING_HEADINGS):
            if current is not None:
                previews.append(current)
            current, in_block = None, True
            continue
        if not in_block:
            continue
        if line.startswith(" "):
            if trimmed.startswith("↳"):
                if current is not None:
                    previews.append(current)
                current = _compact(trimmed[1:])
                continue
            if line.startswith("    ") and trimmed and current is not None:
                if trimmed == "…":
                    previews.append(current)
                    current = None
                else:
                    current += _compact(trimmed)
                continue
        if current is not None:
            previews.append(current)
        current, in_block = None, False
    if current is not None:
        previews.append(current)
    return [preview for preview in previews if preview]


def _codex_pending_copies(transcript: str, text: str) -> int:
    prompt = _compact(text)
    if not prompt:
        return 0
    return sum(
        1 for preview in codex_pending_previews(transcript)
        if preview == prompt
        or (len(preview) >= _CODEX_PREVIEW_MIN_CHARS and prompt.startswith(preview))
    )


def _corroborated(before: ComposerView, after: ComposerView, text: str) -> str | None:
    if _transcript_count(after, text) > _transcript_count(before, text):
        return "prompt text appeared above the composer"
    if (len(_PASTE_PLACEHOLDER.findall(after.transcript))
            > len(_PASTE_PLACEHOLDER.findall(before.transcript))):
        return "pasted prompt appeared above the composer"
    if _codex_pending_copies(after.transcript, text) > _codex_pending_copies(before.transcript, text):
        return HELD_PROMPT_EVIDENCE
    screen = f"{after.transcript}\n{after.footer}"
    for marker in _QUEUE_MARKERS:
        if marker in screen:
            return f"agent queue marker is visible ({marker!r})"
    if _WORKING_MARKER in screen:
        return "agent reports an active turn"
    return None


def _printed(before: ComposerView, after: ComposerView, text: str) -> str | None:
    """Evidence that the prompt itself reached the agent, unlike an active turn the pane
    already showed before typing; used when a prompt is taken back out of a working pane."""
    if _transcript_count(after, text) > _transcript_count(before, text):
        return "prompt text appeared above the composer"
    if (len(_PASTE_PLACEHOLDER.findall(after.transcript))
            > len(_PASTE_PLACEHOLDER.findall(before.transcript))):
        return "pasted prompt appeared above the composer"
    previous = f"{before.transcript}\n{before.footer}"
    current = f"{after.transcript}\n{after.footer}"
    for marker in _QUEUE_MARKERS:
        if marker in current and marker not in previous:
            return f"agent queue marker appeared ({marker!r})"
    return None


def _submit_key(harness: str, view: ComposerView) -> str:
    followup_key = _FOLLOWUP_KEY.get()
    if followup_key is not None:
        return followup_key
    # A busy Codex steers the active turn on Enter and queues on Tab. It shows
    # the Tab hint only while it is busy and holds staged text.
    if harness == "codex" and _CODEX_QUEUE_HINT in view.footer:
        return "Tab"
    return "Enter"


# The pane's lower region, for matching a typed prompt no composer reader
# can see (#1683): the last rows of the screen, normalised by dropping
# box-drawing and prompt glyphs and removing every whitespace character,
# the same normalisation the watcher backstop uses. A short prompt
# matches whole; a longer one matches when its
# first and last _REGION_ANCHOR characters both appear, in order, or —
# when a tall prompt in a narrow pane has scrolled its head out of the
# visible frame (#1897) — when a long exact run of its tail (at least
# _REGION_TAIL_RUN_MIN characters, the prompt's own ending) appears.
# Foreign text cannot contain that exact run of a delivered prompt.
# The match must end within _REGION_TAIL_ROWS content rows of the
# bottom, so a submitted prompt echoed into the transcript never counts.
_RECHECK_DELAY_SECONDS = 1.0
_RECHECK_VERIFY_SECONDS = 3.0
_REGION_ROWS = 24
_REGION_ANCHOR = 40
_REGION_SHORT_MAX = 80
_REGION_TAIL_ROWS = 4
_REGION_TAIL_RUN_MIN = 48
_REGION_TAIL_RUNS = (160, 128, 96, 80, 64, _REGION_TAIL_RUN_MIN)
_REGION_PRESSES = 3
_REGION_SETTLE_SECONDS = 3.0


def _is_box_drawing(character: str) -> bool:
    return "─" <= character <= "╿" or "▀" <= character <= "▟"


def _normalise_region(text: str) -> str:
    rows = []
    for row in text.splitlines():
        body = row.lstrip(" \t❯›>◆●⏺")
        rows.append(
            "".join(
                character
                for character in body
                if not character.isspace() and not _is_box_drawing(character)
            )
        )
    return "".join(rows)


def _region_match(text: str, screen: str) -> bool:
    """Whether `text` shows in the screen's lower region, still unsubmitted."""
    rows = screen.splitlines()[-_REGION_ROWS:]
    if not rows:
        return False
    normalised = [_normalise_region(row) for row in rows]
    joined = "".join(normalised)
    needle = _normalise_region(text)
    if not needle:
        return False
    if len(needle) <= _REGION_SHORT_MAX:
        at = joined.find(needle)
        if at < 0:
            return False
        end = at + len(needle)
    else:
        head_at = joined.find(needle[:_REGION_ANCHOR])
        tail_at = (
            joined.find(needle[-_REGION_ANCHOR:], head_at + _REGION_ANCHOR)
            if head_at >= 0
            else -1
        )
        if tail_at >= 0:
            end = tail_at + _REGION_ANCHOR
        else:
            # The head has scrolled out of the frame (#1897): match the
            # prompt's own ending, as much of it as the pane shows. The
            # last occurrence counts, so an echoed copy higher up cannot
            # shadow the composer's.
            end = -1
            for run in _REGION_TAIL_RUNS:
                run = min(run, len(needle))
                if run <= _REGION_ANCHOR:
                    continue
                at = joined.rfind(needle[-run:])
                if at >= 0:
                    end = at + run
                    break
            if end < 0:
                return False
    offsets = []
    position = 0
    for row in normalised:
        offsets.append((position, position + len(row)))
        position += len(row)
    end_row = max(index for index, (start, _) in enumerate(offsets) if start < end)
    # Chrome below the composer's bottom rule (Muse's terminals panel,
    # then its footer) is not content after a stuck paste, as in Rust's
    # last_content_row; counting to the footer made a tail-only paste
    # above a monitor panel miss by several rows.
    last = len(rows)
    while last > 0 and not rows[last - 1].strip():
        last -= 1
    if last == 0:
        return False
    last_content = last - 1
    for index in range(last - 1, -1, -1):
        row = rows[index]
        if index + 1 < last and (
            not row
            or all(_is_box_drawing(ch) or ch in "-=_" for ch in row)
        ):
            above = index
            while above > 0 and not rows[above - 1].strip():
                above -= 1
            if above == 0:
                return False
            last_content = above - 1
            break
    return end_row <= last_content and last_content - end_row <= _REGION_TAIL_ROWS


def _region_static(screen: str) -> str:
    """The lower region with timers and animated markers neutralised.

    Muse's terminals panel animates monitor rows through ◆/◇/◈ and ticks
    their clocks below a stuck paste; neither is new output, and an exact
    screen comparison would never see the paste sit still.
    """
    rows = []
    for row in screen.splitlines()[-_REGION_ROWS:]:
        stable = ""
        previous_digit = False
        for character in row:
            if "\u2800" <= character <= "\u28ff" or character in "◐◑◒◓◔◕◆◇◈":
                continue
            if character.isascii() and character.isdigit():
                if not previous_digit:
                    stable += "0"
                previous_digit = True
            else:
                previous_digit = False
                stable += character
        rows.append(stable)
    return _normalise_region("\n".join(rows))


def _flush_region_draft(
    terminal: PromptTerminal,
    pane_id: str,
    text: str,
    *,
    sleep: Callable[[float], None],
    monotonic: Callable[[], float],
    deadline: float,
) -> SubmissionReceipt | None:
    """Submit our own prompt visible only in the pane's lower region.

    The composer will not parse, so no composer-shaped match can see the
    draft (#1683). It is ours — it is this very prompt, typed by an
    earlier pass — so it gets Enter, never a retype, and counts as
    submitted once the match has left the region and stayed gone.
    `None` when the draft is still there at `deadline`.
    """
    started = monotonic()
    terminal.send_keys(pane_id, "Enter")
    presses = 1
    wait = FIRST_RETRY_SECONDS
    next_press = monotonic() + wait
    gone_since: float | None = None
    while True:
        sleep(POLL_SECONDS)
        now = monotonic()
        if now >= deadline:
            return None
        if not _region_match(text, terminal.read_screen(pane_id)):
            if gone_since is None:
                gone_since = now
            if now - gone_since >= _REGION_SETTLE_SECONDS:
                return SubmissionReceipt(
                    "Enter",
                    presses,
                    round(now - started, 3),
                    "stranded prompt flushed with Enter; the composer was not "
                    "recognisable, matched in the pane's lower region",
                )
            continue
        gone_since = None
        if presses < _REGION_PRESSES and now >= next_press:
            terminal.send_keys(pane_id, "Enter")
            presses += 1
            wait = min(wait * 2, MAX_RETRY_SECONDS)
            next_press = now + wait


def _text_fragment_of(solid: str, wanted: str, min_fragment: int) -> bool:
    """Whether compact `solid` is compact `wanted` or a fragment of it, raw
    or with braille decoration dropped from both (#3089 codex-spinner-drain).
    Dropping braille only ignores the known spinner range; every other drawn
    character still has to belong to the prompt."""

    def matches(solid: str, wanted: str) -> bool:
        return bool(solid and wanted) and (
            solid == wanted or (len(solid) >= min_fragment and solid in wanted)
        )

    return matches(solid, wanted) or matches(
        _without_braille_and_whitespace(solid),
        _without_braille_and_whitespace(wanted),
    )


def _holds_only_ours(view: ComposerView, text: str, placeholders_before: int) -> bool:
    """Whether the composer holds only our paste (no human interleave): the
    whole drawn content, braille decoration aside, is our text or a fragment
    of it, or paste placeholders with nothing beside them. A new placeholder
    alone does not vouch for words next to it, and our text as a substring of
    a longer draft is merged text (#3089). An empty composer holds nothing
    foreign."""
    solid = "".join(view.composer_solid.split()).lower()
    if not solid:
        return True
    if _text_fragment_of(solid, "".join(text.split()).lower(), 0):
        return True
    placeholders = len(_PASTE_PLACEHOLDER.findall(view.composer))
    rest = re.sub(r"\[Pasted [^\]]*\]", "", view.composer_solid)
    return (
        placeholders > 0
        and (placeholders > placeholders_before or _composer_is_this_text(view, text))
        and not _without_braille_and_whitespace(rest)
    )


def _holds_exactly(view: ComposerView, text: str) -> bool:
    """Whether the composer holds exactly `text`, or its paste placeholder.
    A placeholder of this size beside other words still answers true here,
    because this is an observation; a path that presses a key also requires
    `_holds_only_ours`, which those words fail."""
    solid = _compact(view.composer_solid)
    wanted = _compact(text)
    if _text_fragment_of(solid, wanted, 16):
        return True
    match = re.search(r"\[Pasted text #\d+ \+(\d+) lines\]", view.composer)
    if match and int(match.group(1)) in {
        max(0, len(text.splitlines()) - 1),
        text.count("\n"),
        len(text.splitlines()),
    }:
        return True
    return f"[Pasted Content {len(text)} chars]" in view.composer


def _recheck_after_verify(
    terminal: PromptTerminal,
    pane_id: str,
    harness: str,
    text: str,
    *,
    sleep: Callable[[float], None],
    monotonic: Callable[[], float],
) -> None:
    """One delayed re-check after a verified submission (#1683).

    A harness can take a prompt, prove the submission, and then put the
    text back in its composer, where it would hold every later prompt.
    After a short delay, if the composer still holds exactly the prompt
    just sent — composer-shaped when a reader parses the screen, a
    lower-region match when none does — press the submission key once
    and watch it leave. Anything else is left exactly as it is: never a
    blind Enter, and the verified outcome stands whatever is found.
    """
    sleep(_RECHECK_DELAY_SECONDS)
    try:
        screen = terminal.read_screen(pane_id)
    except HerdrUnavailable:
        return
    view = composer_view(harness, screen)
    if view is not None:
        if composer_is_empty(view) or not _holds_exactly(view, text) or not _holds_only_ours(view, text, 0):
            return
        terminal.send_keys(pane_id, _submit_key(harness, view))
    elif _region_match(text, screen):
        terminal.send_keys(pane_id, "Enter")
    else:
        return
    deadline = monotonic() + _RECHECK_VERIFY_SECONDS
    while True:
        sleep(POLL_SECONDS)
        if monotonic() >= deadline:
            return
        try:
            screen = terminal.read_screen(pane_id)
        except HerdrUnavailable:
            return
        view = composer_view(harness, screen)
        staged = (
            _holds_exactly(view, text)
            if view is not None
            else _region_match(text, screen)
        )
        if not staged:
            return



def _second_enter(terminal: PromptTerminal, pane_id: str, harness: str, text: str, placeholders_before: int, *, sleep: Callable[[float], None], monotonic: Callable[[], float], on_second_enter: Callable[[], None] | None = None, on_skipped: Callable[[str], None] | None = None) -> SubmissionReceipt | None:
    """One extra Enter ~1s after a typing attempt (#1691 agentctl-second-enter).

    Presses only on an empty composer or on our own staged text/placeholder;
    skips blocked dialogs and foreign drafts. Returns a receipt when the press
    flushed our paste, else None.
    """
    def skipped(reason: str) -> SubmissionReceipt | None:
        if on_skipped is not None: on_skipped(reason)
        return None
    sleep(SECOND_ENTER_DELAY_SECONDS)
    try:
        screen = terminal.read_screen(pane_id)
    except Exception:
        return skipped("composer read failed")
    from agentctl.harness_tui import State, harness_tui
    adapter = harness_tui(harness)
    if adapter is not None and adapter.classify(screen).state in (State.QUESTION, State.MENU):
        return skipped("approval, permission, picker or dialog showing")
    view = composer_view(harness, screen)
    if view is None:
        return skipped("composer not recognisable")
    if composer_is_empty(view):
        terminal.send_keys(pane_id, "Enter")
        if on_second_enter is not None: on_second_enter()
        return None
    if (_staged(view, text, placeholders_before) or _composer_is_this_text(view, text)) and _holds_only_ours(view, text, placeholders_before):
        key = _submit_key(harness, view)
        terminal.send_keys(pane_id, key)
        if on_second_enter is not None: on_second_enter()
        deadline = monotonic() + 2.0
        while True:
            sleep(POLL_SECONDS)
            current = composer_view(harness, terminal.read_screen(pane_id))
            if current is not None and not _staged(current, text, placeholders_before) and composer_is_empty(current):
                return SubmissionReceipt("Enter", 1, SECOND_ENTER_DELAY_SECONDS, "submitted by second_enter")
            if monotonic() >= deadline:
                return None
    return skipped("composer holds text that is not ours")


def _composer_is_this_text(view: ComposerView, text: str) -> bool:
    solid = "".join(view.composer_solid.split()).lower()
    wanted = "".join(text.split()).lower()
    if _text_fragment_of(solid, wanted, 16):
        return True
    # Newest placeholder wins (#1691), as in the Rust edition.
    labels = re.findall(r"\[Pasted text #\d+ \+(\d+) lines\]", view.composer)
    if labels and int(labels[-1]) in {
        max(0, len(text.splitlines()) - 1), text.count("\n"), len(text.splitlines())
    }:
        return True
    return f"[Pasted Content {len(text)} chars]" in view.composer


def hold_bound_seconds(
    *, composer_timeout: float, stage_timeout: float, submit_timeout: float
) -> float:
    """The longest one submission may hold the pane's locks (#1683):
    the composer wait, the stage window and the submit window, summed,
    plus the delayed re-check after a verified submission. This edition
    has no draft-recovery sequences, so none are counted."""
    return (
        composer_timeout
        + stage_timeout
        + submit_timeout
        + _RECHECK_DELAY_SECONDS
        + _RECHECK_VERIFY_SECONDS
    )



def submit_verified(
    terminal: PromptTerminal,
    pane_id: str,
    harness: str,
    text: str,
    *,
    stage_timeout: float | None = None,
    submit_timeout: float | None = None,
    composer_timeout: float | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
    second_enter: bool = False,
) -> SubmissionReceipt:
    """Typed submission plus the second Enter on every typing outcome (#1691)."""
    import os
    if os.environ.get("AGENTCTL_SECOND_ENTER") in ("0", "false", "off"):
        second_enter = False
    placeholders_before = 0
    try:
        before_view = composer_view(harness, terminal.read_screen(pane_id))
        if before_view is not None:
            placeholders_before = len(_PASTE_PLACEHOLDER.findall(before_view.composer))
    except Exception:
        pass
    result = None
    error = None
    try:
        result = _submit_verified_typed(
            terminal, pane_id, harness, text,
            stage_timeout=stage_timeout, submit_timeout=submit_timeout,
            composer_timeout=composer_timeout, sleep=sleep, monotonic=monotonic,
        )
    except Exception as exc:  # second Enter runs on unverified/stranded outcomes too
        error = exc
    if second_enter:
        # The second Enter runs only when typing may have begun (the Rust
        # edition's gate): a transport failure on the submission key itself
        # leaves the outcome to the delivery verdict, and no extra key is
        # pressed on the empty composer it left behind.
        if result is not None:
            typed = True
        elif isinstance(error, PromptNotStaged):
            typed = any(marker in str(error) for marker in
                        ("stranded", "late_paste", "still staged", "not observed"))
        else:
            typed = any(marker in str(error) for marker in
                        ("past", "key press", "composer"))
        if not typed:
            try:
                view = composer_view(harness, terminal.read_screen(pane_id))
            except Exception:
                view = None
            typed = view is not None and (
                _staged(view, text, placeholders_before)
                or _composer_is_this_text(view, text))
        if typed:
            flushed = _second_enter(terminal, pane_id, harness, text, placeholders_before, sleep=sleep, monotonic=monotonic)
            if flushed is not None:
                return flushed
    if error is not None:
        raise error
    assert result is not None
    return result


def _submit_verified_typed(
    terminal: PromptTerminal,
    pane_id: str,
    harness: str,
    text: str,
    *,
    stage_timeout: float | None = None,
    submit_timeout: float | None = None,
    composer_timeout: float | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
) -> SubmissionReceipt:
    """Stage ``text`` in an empty composer, submit it, and prove that it left the composer.

    The submission key is repeated with a doubling wait while the exact text is
    still staged, so a key the agent dropped is retried without typing the
    prompt twice. A key is never repeated once the text has left the composer.
    Before typing, it waits up to ``composer_timeout`` for a recognisable composer,
    because a freshly launched harness can be reported ready before it draws one.
    Omitted timeouts use the module defaults at call time.
    """
    stage_timeout = STAGE_TIMEOUT_SECONDS if stage_timeout is None else stage_timeout
    submit_timeout = SUBMIT_TIMEOUT_SECONDS if submit_timeout is None else submit_timeout
    composer_timeout = COMPOSER_WAIT_SECONDS if composer_timeout is None else composer_timeout
    if harness not in VERIFIED_HARNESSES:
        raise PromptNotStaged(f"no composer model for harness {harness!r}; nothing was typed")
    if not text.strip():
        raise PromptNotStaged("prompt text is empty; nothing was typed")
    if "\x1b" in text or "\0" in text:
        raise PromptNotStaged(
            "prompt text contains NUL or terminal escape characters; nothing was typed"
        )
    # No admission holds the pane lock past this, whatever phase stalls
    # (#1683); see hold_bound_seconds.
    hold_deadline = monotonic() + hold_bound_seconds(
        composer_timeout=composer_timeout,
        stage_timeout=stage_timeout,
        submit_timeout=submit_timeout,
    )
    composer_deadline = monotonic() + composer_timeout
    region_tried = False
    while True:
        try:
            screen = terminal.read_screen(pane_id)
        except HerdrUnavailable as exc:
            raise PromptNotStaged(
                f"pane {pane_id}: composer read failed before typing: {exc}"
            ) from exc
        from agentctl.harness_tui import State, harness_tui
        from agentctl.tui_prompts import blocked_hint
        adapter = harness_tui(harness)
        if adapter is not None:
            tui_view = adapter.classify(screen)
            if tui_view.state in (State.QUESTION, State.MENU):
                raise PromptNotStaged(f"pane {pane_id} is blocked; {blocked_hint(tui_view)}; nothing was typed")
        before = composer_view(harness, screen)
        if before is not None:
            break
        # No composer reader recognises this screen. Our own prompt, typed
        # by an earlier pass, may still show in the lower region: submit
        # it from there instead of refusing every later delivery (#1683).
        if not region_tried and _region_match(text, screen):
            region_tried = True
            receipt = _flush_region_draft(
                terminal,
                pane_id,
                text,
                sleep=sleep,
                monotonic=monotonic,
                deadline=min(hold_deadline, monotonic() + submit_timeout),
            )
            if receipt is not None:
                return receipt
        if monotonic() >= hold_deadline:
            raise PromptNotStaged(
                f"pane {pane_id}: submission exceeded the admission hold bound; "
                "nothing was typed"
            )
        if monotonic() >= composer_deadline:
            raise PromptNotStaged(
                f"pane {pane_id} composer is occupied by an unattributed draft; nothing was typed" if "[Pasted " in screen else f"pane {pane_id} does not show a recognisable {harness} composer "
                f"after {composer_timeout:g}s (a dialog or menu may be open); nothing was typed" if "[Pasted " not in screen else ""
            )
        sleep(POLL_SECONDS)
    draft = before.composer_solid.strip()
    if harness == "codex" and _codex_only_placeholder_and_braille(before.composer):
        draft = ""
    # A harness that draws a paste placeholder faint (some Codex builds do) shows no solid text
    # for a paste left unsent; a new paste would join it, and the key would submit both.
    if not draft and _PASTE_PLACEHOLDER.search(before.composer):
        draft = before.composer.strip()
    if draft:
        preview = " ".join(draft.split())[:120]
        raise PromptNotStaged(
            f"pane {pane_id} composer already holds unsubmitted text {preview!r}; "
            "refusing to append to it; nothing was typed"
        )
    placeholders_before = len(_PASTE_PLACEHOLDER.findall(before.composer))
    terminal.send_text(pane_id, f"{_BRACKETED_PASTE_START}{text}{_BRACKETED_PASTE_END}")

    started = monotonic()
    stage_deadline = started + stage_timeout
    prev_region_screen: str | None = None
    while True:
        screen = terminal.read_screen(pane_id)
        view = composer_view(harness, screen)
        if view is not None and _staged(view, text, placeholders_before):
            break
        if view is None and _region_match(text, screen):
            # No composer reader parses this screen, but our just-typed
            # paste is visible in the lower region — at a narrow width
            # only its tail shows (#1897). Once the screen is unchanged
            # across two reads it is sitting there, not mid-redraw:
            # submit it from the region instead of stranding it.
            from agentctl.harness_tui import State as _State
            from agentctl.harness_tui import harness_tui as _harness_tui

            _adapter = _harness_tui(harness)
            _blocked = _adapter is not None and _adapter.classify(screen).state in (
                _State.QUESTION,
                _State.MENU,
            )
            if prev_region_screen == _region_static(screen) and not _blocked:
                receipt = _flush_region_draft(
                    terminal,
                    pane_id,
                    text,
                    sleep=sleep,
                    monotonic=monotonic,
                    deadline=min(hold_deadline, monotonic() + submit_timeout),
                )
                if receipt is not None:
                    return receipt
            prev_region_screen = _region_static(screen)
        else:
            prev_region_screen = None
        if monotonic() >= hold_deadline:
            raise HerdrUnavailable(
                f"pane {pane_id}: submission exceeded the admission hold bound "
                "after typing; outcome is unknown"
            )
        if monotonic() >= stage_deadline:
            raise HerdrUnavailable(
                f"pane {pane_id}: pasted prompt was not observed in the {harness} composer "
                f"within {stage_timeout:g}s; no submission key was sent"
            )
        sleep(POLL_SECONDS)

    # Human-race guard, as in Rust (#3089): re-read immediately before the
    # key. A prompt the harness already consumed needs no key; otherwise
    # the whole composer has to be ours, braille decoration aside, so words
    # that joined our text or chip are never submitted as merged text. A
    # blocked form keeps the earlier behaviour, because our own prompt can
    # quote a dialog.
    current_screen = terminal.read_screen(pane_id)
    current = composer_view(harness, current_screen)
    if current is not None:
        if not _staged(current, text, placeholders_before) and _transcript_count(current, text) > _transcript_count(before, text):
            return SubmissionReceipt("Enter", 0, round(monotonic() - started, 3), "prompt text appeared above the composer")
        from agentctl.harness_tui import State as _GuardState, harness_tui as _guard_tui
        _guard = _guard_tui(harness)
        _blocked = _guard is not None and _guard.classify(current_screen).state in (_GuardState.QUESTION, _GuardState.MENU)
        if not _blocked and not _holds_only_ours(current, text, placeholders_before):
            raise HerdrUnavailable(
                f"pane {pane_id}: composer changed after our paste (possible human typing); "
                "no submission key was sent; delivery deferred"
            )
        view = current
    key = _submit_key(harness, view)
    terminal.send_keys(pane_id, key)
    presses = 1
    wait = FIRST_RETRY_SECONDS
    next_press = monotonic() + wait
    submit_deadline = monotonic() + submit_timeout
    left_composer = False
    while True:
        sleep(POLL_SECONDS)
        now = monotonic()
        if now >= hold_deadline:
            raise HerdrUnavailable(
                f"pane {pane_id}: submission exceeded the admission hold bound; "
                "outcome is unknown"
            )
        view = composer_view(harness, terminal.read_screen(pane_id))
        if view is not None and _staged(view, text, placeholders_before):
            left_composer = False
            if now >= submit_deadline and _WITHDRAW_UNACCEPTED.get() and _holds_only_ours(view, text, placeholders_before):
                _withdraw_unaccepted(
                    terminal, pane_id, harness, text, before, presses, key, now - started, sleep,
                )
            if now >= submit_deadline:
                raise PromptStagedNotSubmitted(
                    f"pane {pane_id}: prompt is still staged in the {harness} composer after "
                    f"{presses} {key} key press(es) over {now - started:.1f}s; it was NOT "
                    "submitted and is left visible so it is never typed twice"
                )
            if not _holds_only_ours(view, text, placeholders_before):
                raise HerdrUnavailable(
                    f"pane {pane_id}: composer changed after our paste (possible human typing); "
                    "no further submission key was sent; delivery deferred"
                )
            if now >= next_press:
                key = _submit_key(harness, view)
                terminal.send_keys(pane_id, key)
                presses += 1
                wait = min(wait * 2, MAX_RETRY_SECONDS)
                next_press = now + wait
            continue
        if view is not None:
            left_composer = True
            evidence = _corroborated(before, view, text)
            if evidence is not None:
                _recheck_after_verify(
                    terminal, pane_id, harness, text, sleep=sleep, monotonic=monotonic
                )
                return SubmissionReceipt(key, presses, round(now - started, 3), evidence)
        if now >= submit_deadline:
            state = (
                "left the composer without visible submission evidence"
                if left_composer else "is no longer in a recognisable composer"
            )
            raise HerdrUnavailable(
                f"pane {pane_id}: prompt {state} after {presses} {key} key press(es); "
                "outcome is unknown"
            )


def composer_is_empty(view: ComposerView) -> bool:
    """No solid text and no paste placeholder.

    Claude Code's faint hints and the cursor cell do not count. A Codex
    composer is empty only when its drawn content is a known placeholder,
    braille decoration (U+2800-U+28FF) and whitespace, because the Codex
    reader keeps any other drawn content as solid text (#3089); text mixing
    braille with letters counts, faint or not.
    """
    if _PASTE_PLACEHOLDER.findall(view.composer):
        return False
    if _codex_only_placeholder_and_braille(view.composer):
        return True
    return not _without_braille_and_whitespace(view.composer_solid)


def _composer_content(view: ComposerView) -> str:
    return "\n".join(line.rstrip() for line in view.composer.splitlines())


def clear_composer(
    terminal: PromptTerminal, pane_id: str, harness: str,
    *, sleep: Callable[[float], None] = time.sleep,
) -> int:
    """Delete everything in the composer without submitting it, and prove it empty.

    Sends the :data:`CLEAR_ROW_KEYS` pair and rereads the screen while text remains and the
    last pair changed it, at most :data:`MAX_CLEAR_ROUNDS` times; a pair that changed nothing
    is followed by one :data:`CLEAR_CHARACTER_KEY`, and if that changes nothing either the
    clear fails. No key that submits, interrupts or opens a menu is sent. Returns the number
    of keys sent; raises :class:`HerdrUnavailable` saying what was left.
    """
    def read() -> ComposerView:
        view = composer_view(harness, terminal.read_screen(pane_id))
        if view is None:
            raise HerdrUnavailable(f"pane {pane_id} no longer shows a recognisable {harness} composer")
        return view

    view = read()
    keys = 0
    for _round in range(MAX_CLEAR_ROUNDS):
        if composer_is_empty(view):
            return keys
        before = _composer_content(view)
        for key in CLEAR_ROW_KEYS:
            terminal.send_keys(pane_id, key)
            keys += 1
        sleep(POLL_SECONDS)
        view = read()
        if composer_is_empty(view):
            return keys
        if _composer_content(view) == before:
            terminal.send_keys(pane_id, CLEAR_CHARACTER_KEY)
            keys += 1
            sleep(POLL_SECONDS)
            view = read()
            if not composer_is_empty(view) and _composer_content(view) == before:
                raise HerdrUnavailable(
                    f"pane {pane_id}: the {harness} composer did not change after {keys} "
                    "clearing key(s); it still holds text"
                )
    if composer_is_empty(view):
        return keys
    raise HerdrUnavailable(
        f"pane {pane_id}: the {harness} composer still holds text after {keys} clearing key(s)"
    )


def _withdraw_unaccepted(
    terminal: PromptTerminal, pane_id: str, harness: str, text: str, before: ComposerView,
    presses: int, key: str, elapsed: float, sleep: Callable[[float], None],
) -> None:
    """Take a prompt the agent never accepted back out; always raises.

    :class:`PromptNotStaged` when the composer is proved empty and the screen shows nothing
    the prompt left behind, so the prompt stays pending; otherwise an error the caller treats
    as possibly submitted, as it treats a prompt left staged.
    """
    def left(detail: str) -> HerdrUnavailable:
        return HerdrUnavailable(
            f"pane {pane_id}: prompt is still staged in the {harness} composer after {presses} "
            f"{key} key press(es) over {elapsed:.1f}s; taking it back out failed, so it is left "
            f"there and treated as possibly submitted: {detail}"
        )

    try:
        clear_composer(terminal, pane_id, harness, sleep=sleep)
        view = composer_view(harness, terminal.read_screen(pane_id))
    except HerdrUnavailable as exc:
        raise left(str(exc)) from exc
    if view is None:
        raise left(f"pane {pane_id} no longer shows a recognisable {harness} composer")
    if not composer_is_empty(view):
        raise left("the composer is not empty after the clear")
    evidence = _printed(before, view, text)
    if evidence is not None:
        raise HerdrUnavailable(
            f"pane {pane_id}: the prompt may have been accepted while it was taken back out of "
            f"the {harness} composer ({evidence}); outcome is unknown"
        )
    raise PromptNotStaged(
        f"pane {pane_id}: the {harness} agent did not accept the prompt after {presses} {key} "
        f"key press(es) over {elapsed:.1f}s; it was taken back out of the composer, which is "
        "empty again, so nothing was submitted"
    )
