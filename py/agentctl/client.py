"""Direct typed adapter for Herdr pane and native harness commands.

Herdr owns its server and terminal lifecycle. This adapter invokes the public
CLI and does not start a server, select a broker, or execute shell jobs.
"""

from __future__ import annotations

import errno
import json
import os
import pwd
import re
import select
import shlex
import signal
import stat
import subprocess
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import Literal, Protocol, cast

from agentctl.errors import HerdrUnavailable, InputExpectationFailed
from agentctl.harness_tui import CLAUDE_TRUST_ACCEPT, CLAUDE_TRUST_QUESTION, CLAUDE_TRUST_REFUSE
from agentctl.jsonx import as_mapping, as_sequence, get_int, get_str, opt_str
from agentctl.pidns import PidNamespaceView, Translation, TranslationRefused, translate
from agentctl.procstat import ProcessStat, parse_process_stat
from agentctl.submission import (
    SCREEN_LINES as SUBMISSION_SCREEN_LINES,
    VERIFIED_HARNESSES,
    PromptNotStaged,
    SubmissionReceipt,
    codex_idle_composer,
    composer_view,
    note_input_started,
    note_input_written,
    render_screen,
    submit_verified,
)

__all__ = [
    "HerdrClient",
    "Pane",
    "ProcessInfo",
    "CustomProcessIdentity",
    "PaneShellProof",
    "Runner",
    "CONTROL_TIMEOUT_SECONDS",
    "AgentPaneInfo",
]

#: A ``subprocess.run``-shaped callable, injected so tests never spawn a real process.
Runner = Callable[[Sequence[str]], "subprocess.CompletedProcess[str]"]

#: Maximum wait for one Herdr control command, in seconds.
CONTROL_TIMEOUT_SECONDS = 30.0
_CONTROL_STDOUT_BYTES = 8 << 20
_CONTROL_STDERR_BYTES = 64 << 10
_CONTROL_READ_BURST = 256 << 10

# Linux exposes process IDs through the positive range of its signed ``pid_t``.  Keep this bound
# explicit so Python's arbitrary-precision integers cannot accept protocol values that the Rust
# implementation (or a Linux process API) cannot represent.
_MAX_PROCESS_ID = 2_147_483_647
_MAX_U64 = (1 << 64) - 1
#: Bound on one pinned process's /proc/PID/cmdline read for a launch spec.
_MAX_COMMAND_LINE_BYTES = 256 << 10
_SUPPORTED_PANE_SHELLS = frozenset(("bash", "zsh", "sh", "dash", "fish", "ksh"))
_MAX_SHELL_TASKS = 4096
_MAX_CHILDREN_BYTES = 64 << 10
_MAX_PROC_ENTRIES = 1 << 20
_MUSE_EFFORT = re.compile(r"[a-z0-9_-]{1,32}\Z")


def muse_effort_word(value: str) -> bool:
    """Whether ``value`` has the shape of an effort word; never a list of known efforts."""
    return _MUSE_EFFORT.fullmatch(value) is not None
_BOOT_ID = re.compile(
    r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\Z"
)


_HERDR_ERROR_CODE = re.compile(r'"code"\s*:\s*"([a-z_]+)"')


def herdr_error_code(detail: str) -> str | None:
    """The ``code`` of a Herdr error object quoted in ``detail``, such as ``pane_not_found``."""
    match = _HERDR_ERROR_CODE.search(detail)
    return match.group(1) if match else None


def _unique_response_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate Herdr response field")
        result[key] = value
    return result


def _is_codex_startup_timeout(completed: subprocess.CompletedProcess[str]) -> bool:
    """Recognize only Herdr's documented startup-timeout error envelope."""
    if completed.returncode != 1 or completed.stdout.strip():
        return False
    try:
        document = json.loads(completed.stderr, object_pairs_hook=_unique_response_object)
    except (TypeError, ValueError):
        return False
    return bool(document == {
        "id": "cli:agent:start",
        "error": {"code": "timeout", "message": "timed out waiting for agent startup"},
    })


# The longest a Codex launch is watched for readiness after Herdr's own startup wait timed
# out (never longer than the startup timeout itself), and how often it looks again.
CODEX_STARTUP_GRACE_SECONDS = 15.0
CODEX_STARTUP_POLL_SECONDS = 0.5
# How many of the last non-blank screen rows a startup timeout quotes.
STARTUP_SCREEN_ROWS = 6


def _quoted(value: str) -> str:
    """``value`` in double quotes, as the Rust edition's ``{:?}`` writes a plain name."""
    return json.dumps(value)


def _startup_screen_evidence(screen: str) -> str:
    """The startup screen rows a timeout quotes: the last ``STARTUP_SCREEN_ROWS`` non-blank
    rows, trimmed, each cut to 160 characters, joined with `` | ``."""
    rows = [row.strip() for row in screen.splitlines() if row.strip()]
    return " | ".join(
        row if len(row) <= 160 else row[:160] + "…" for row in rows[-STARTUP_SCREEN_ROWS:]
    )


def _explain_rule_summary(stdout: str) -> str:
    """``agent explain``'s matched rule and any fallback reason, as ``rule R, fallback F``."""
    fields: dict[str, str] = {}
    for line in stdout.splitlines():
        key, separator, value = line.partition(":")
        if separator and key.strip() not in fields:
            fields[key.strip()] = value.strip()
    summary = f"rule {fields.get('rule', 'none')}"
    if "fallback_reason" in fields:
        summary += f", fallback {fields['fallback_reason']}"
    return summary


def muse_startup_metadata(screen: str) -> tuple[str | None, str | None]:
    """Return a bounded Muse downgrade warning and its explicit effective effort.

    Launch arguments describe requested policy, not necessarily the policy the
    provider accepted.  Only Muse's narrow, human-visible downgrade sentence is
    persisted; arbitrary terminal text never becomes agent metadata.
    """
    for raw_line in screen.splitlines():
        line = raw_line.strip()
        if not line.isascii() or len(line) > 256:
            continue
        prefix = "reasoning effort "
        if not line.startswith(prefix) or "; using " not in line:
            continue
        unavailable, effective = line[len(prefix):].rsplit("; using ", 1)
        requested, marker, detail = unavailable.partition(" is not available")
        if (not marker or _MUSE_EFFORT.fullmatch(requested) is None
                or _MUSE_EFFORT.fullmatch(effective) is None):
            continue
        if detail and not (detail.startswith(" (") and detail.endswith(")")):
            continue
        return line, effective
    return None, None


def _trust_yes_no(label: str) -> bool:
    """Whether a lowercased option label opens with a yes/no word."""
    for prefix in ("yes", "no"):
        if label.startswith(prefix):
            rest = label[len(prefix):]
            if not rest or not (rest[0].isascii() and rest[0].isalpha()):
                return True
    return False


# The trust classifiers must classify the same screens in both
# editions, so the Python mirror uses the Rust edition's string
# semantics rather than Python's: lines split only on \n (with a
# trailing \r stripped), whitespace is the Unicode White_Space
# property Rust's char::is_whitespace uses (Python's set differs
# only by \x1c-\x1f), and case folding is ASCII-only (the Kelvin
# sign does not fold to k).
_RUST_WHITESPACE = (
    "\t\n\x0b\x0c\r \x85\xa0\u1680"
    "\u2000\u2001\u2002\u2003\u2004\u2005\u2006\u2007\u2008\u2009\u200a"
    "\u2028\u2029\u202f\u205f\u3000"
)


def _rust_lines(screen: str) -> list[str]:
    if not screen:
        return []
    # Rust lines(): \r is stripped only as part of a \r\n ending, so
    # a final \r with no following \n stays on its line.
    parts = screen.split("\n")
    terminated = parts[:-1]
    lines = [part[:-1] if part.endswith("\r") else part for part in terminated]
    if parts[-1] != "":
        lines.append(parts[-1])
    return lines


def _rust_strip(text: str) -> str:
    return text.strip(_RUST_WHITESPACE)


def _rust_lstrip(text: str) -> str:
    return text.lstrip(_RUST_WHITESPACE)


def _ascii_lower(text: str) -> str:
    return "".join(chr(ord(char) + 32) if "A" <= char <= "Z" else char for char in text)


def muse_trust_prompt(screen: str) -> bool:
    """Recognize only Muse's workspace-trust dialog.

    An explicit trust question with a selectable option block anchored
    at the screen bottom, drawn before any composer exists. Transcript
    prose mentioning trust — a review line, a quoted probe error, a
    quoted question — is not the dialog, however the words appear
    (#2969 muse-trust-prompt-false-positive).
    """
    if muse_verified_process_composer(screen) or muse_screen_has_composer(screen):
        return False
    lines = _rust_lines(screen)
    last = len(lines)
    while last > 0 and not _rust_strip(lines[last - 1]):
        last -= 1
    if last == 0:
        return False
    for index, line in enumerate(lines):
        # The question may wrap onto the next line.
        if index + 1 < len(lines):
            joined = f"{_rust_strip(line)} {_rust_strip(lines[index + 1])}"
        else:
            joined = _rust_strip(line)
        lowered = _ascii_lower(joined)
        if not (
            "trust this workspace" in lowered
            or "trust this folder" in lowered
            or ("do you trust" in lowered and ("workspace" in lowered or "folder" in lowered))
        ):
            continue
        # A turn marker on or above the question means a conversation
        # quoted it; the dialog is drawn on a fresh screen with no
        # transcript.
        own = _rust_lstrip(line)
        if own.startswith(("◆", "◇", "❯")):
            continue
        if any(
            "◆" in above or "◇" in above or _rust_lstrip(above).startswith("❯")
            for above in lines[:index]
        ):
            continue
        # The option block sits below the question, past any body
        # lines and blank padding: rows with an optional cursor and
        # optional numbering, contiguous once started, anchored at
        # the screen bottom with at most one footer line below. A
        # turn marker between the question and the block means a
        # conversation intervened, so the scan stops there.
        cursor_row: tuple[int | None, str] | None = None
        numbers: list[int] = []
        block_last = 0
        for offset, raw in enumerate(lines[index + 1:last]):
            row_index = index + 1 + offset
            text = _rust_strip(raw)
            if not text:
                continue
            if text.startswith(("◆", "◇")):
                break
            cursor = text[0] in "❯›⟩"
            rest = _rust_lstrip(text[1:]) if cursor else text
            split_at = [at for at in (rest.find("."), rest.find(")")) if at >= 0]
            number: int | None = None
            label = rest
            if split_at:
                at = min(split_at)
                digits, tail = rest[:at], rest[at + 1:]
                if (
                    digits
                    and digits.isascii()
                    and digits.isdigit()
                    and bool(tail)
                    and tail[0] in _RUST_WHITESPACE
                ):
                    # Mirror the Rust edition's u32 parse: leading
                    # zeros do not overflow, an overflowing value is
                    # no number, and the label still strips.
                    label = _rust_strip(tail)
                    normalized = digits.lstrip("0") or "0"
                    if len(normalized) <= 10 and int(normalized) <= 4294967295:
                        number = int(normalized)
            if cursor or number is not None:
                block_last = row_index
                if number is not None:
                    numbers.append(number)
                if cursor:
                    cursor_row = (number, _ascii_lower(label))
            elif _trust_yes_no(_ascii_lower(label)):
                # An unnumbered plain option row extends the block;
                # without this the row plus a footer reads as two
                # lines below the block and the dialog is missed.
                block_last = row_index
            elif cursor_row is not None or numbers:
                break
        if cursor_row is None:
            continue
        cursor_number, label = cursor_row
        # Anchored at the bottom: at most one nonblank line below
        # the block, and that line is a footer hint, never a turn
        # marker (a marker below means the dialog was quoted).
        below = [line for line in lines[block_last + 1:last] if _rust_strip(line)]
        if len(below) > 1:
            continue
        if below and _rust_lstrip(below[0]).startswith(("◆", "◇", "❯")):
            continue
        # A numbered block is a continuing sequence around the
        # cursor: some other row numbered one step away.
        numbered_block = (
            cursor_number is not None
            and len(numbers) >= 2
            and any(abs(other - cursor_number) == 1 for other in numbers)
        )
        if _trust_yes_no(label) or numbered_block:
            return True
    return False


def muse_hooks_trust_prompt(screen: str) -> bool:
    """Whether `screen` shows Muse 1.4.24's plugin-hooks trust dialog.

    "Review plugin hooks" with "Continue without trusting" (Esc continues
    without trusting) takes the pane before any composer exists (#1893
    agentctl-launch-failed-but-live). This loose match only names the
    state; answering takes the strict match in `muse_hooks_trust_dialog`.
    A screen with a composer is a live session, so scrollback prose
    quoting the dialog's words never names the state (#2969).
    """
    if muse_verified_process_composer(screen) or muse_screen_has_composer(screen):
        return False
    lowered = _ascii_lower(screen)
    return "review plugin hooks" in lowered and "continue without trusting" in lowered


_HOOKS_TRUST_OPTIONS = (
    "review hooks",
    "trust all and continue",
    "continue without trusting",
)
_HOOKS_TRUST_COUNT = re.compile(r"(\d+) new or changed hooks need your trust")
# The strict count line (#1949): ASCII digits only, as in the Rust
# edition -- `\d` would also take Unicode digits.
_HOOKS_TRUST_COUNT_LINE = re.compile(r"([0-9]+) new or changed hooks need your trust\.?")
_HOOKS_TRUST_MARKERS = ("❯", "›", "⟩")
_HOOKS_TRUST_BODY = (
    "hooks run commands on your machine when their event matches.",
    "approval follows the declaration, including after script updates.",
)
# Turn and prompt markers a transcript draws; one above the title means
# the dialog text is quoted in a conversation, not drawn by Muse.
_HOOKS_TRUST_TURN_MARKERS = ("❯", "›", "⟩", "◆", "◇")


def _hooks_trust_count_line(text: str) -> int | None:
    """The count on one ASCII-lowered hook-count line, or None (#1949).

    Mirrors the Rust edition's `u32` parse: a value over `u32` is no
    count line at all, while zero and leading zeros stay accepted.
    Normalizing first keeps a screenful of digits from reaching
    `int()` and its digit limit.
    """
    match = _HOOKS_TRUST_COUNT_LINE.fullmatch(text)
    if match is None:
        return None
    normalized = match.group(1).lstrip("0") or "0"
    if len(normalized) > 10 or int(normalized) > 4294967295:
        return None
    return int(normalized)


def _hooks_trust_block(screen: str) -> tuple[int, int] | None:
    """Parse Muse's plugin-hooks trust dialog anchored at the screen bottom.

    Returns (hook count, selected option index), or None (#1932). The
    choose/confirm footer must be the last nonblank line, the three
    option rows contiguous directly above it with exactly one cursor
    (`❯` or `›`) on one of them, the "Review plugin hooks" title
    within the block above, and exactly one hook-count line between
    the title and the options -- real Muse always draws it, so a
    shortened form without it is never answered (#1949). A composer
    frame anywhere on screen vetoes the match, so a working lane
    whose transcript quotes the dialog (which always has its composer
    below) never matches.
    """
    if muse_verified_process_composer(screen) or muse_screen_has_composer(screen):
        return None
    lines = screen.splitlines()
    footer = len(lines) - 1
    while footer >= 0 and not lines[footer].strip():
        footer -= 1
    if footer < 0 or "up/down to choose" not in lines[footer].lower():
        return None
    options_end = footer - 1
    if options_end >= 0 and not lines[options_end].strip():
        # One blank line may sit between the options and the footer.
        options_end -= 1
    first_option = options_end - 2
    if first_option < 0:
        return None
    selected: int | None = None
    for offset, expected in enumerate(_HOOKS_TRUST_OPTIONS):
        line = lines[first_option + offset].lstrip()
        marked = line[:1] in _HOOKS_TRUST_MARKERS
        if marked:
            if selected is not None:
                return None
            selected = offset
            line = line[1:].lstrip()
        text = line.strip().lower()
        numbered = f"{offset + 1}. "
        if text.startswith(numbered):
            text = text[len(numbered):]
        if text != expected:
            return None
    if selected is None:
        return None
    # Search for the title up to the top of the screen (the gap grows
    # with pane height): only blank lines, the dialog's own body
    # lines, and its one hook-count line may sit between the title
    # and the options. The count is parsed here, in the gap, never
    # searched for on the screen afterwards (#1949). ASCII lowering,
    # as in Rust: `str.lower` would fold the Kelvin sign to `k`.
    title = None
    count: int | None = None
    for index in range(first_option - 1, -1, -1):
        text = _ascii_lower(lines[index].strip())
        if text == "review plugin hooks":
            title = index
            break
        shown = _hooks_trust_count_line(text)
        if shown is not None:
            if count is not None:
                return None
            count = shown
        elif text and text not in _HOOKS_TRUST_BODY:
            return None
    if title is None or count is None:
        return None
    # A turn marker above the title means the text is a quote inside a
    # conversation (a scrolled working lane), not Muse's own dialog.
    if any(
        lines[index].lstrip()[:1] in _HOOKS_TRUST_TURN_MARKERS
        for index in range(title)
    ):
        return None
    return (count, selected)


def muse_hooks_trust_dialog(screen: str) -> bool:
    """Whether `screen` is exactly Muse's plugin-hooks trust dialog.

    Strict and bottom-anchored (#1932): see `_hooks_trust_block`.
    Anything else (a permission prompt, a different trust dialog, an
    approve-command prompt, the dialog quoted in a transcript) is never
    answered; if option 3's text is missing or reworded this is False
    and the caller refuses to act.
    """
    return _hooks_trust_block(screen) is not None


def muse_hooks_trust_count(screen: str) -> int | None:
    """The hook count the dialog shows ("N new or changed hooks"), if any."""
    match = _HOOKS_TRUST_COUNT.search(screen.lower())
    return int(match.group(1)) if match else None


@dataclass(frozen=True)
class MuseHookPretrust:
    """One plugin hook pre-trusted through Muse's own approve verb (#1972)."""

    plugin_id: str
    stable_id: str
    definition_hash: str


@dataclass(frozen=True)
class MusePretrustReport:
    """The outcome of one hook pre-trust pass (#1972): never an error."""

    approved: tuple[MuseHookPretrust, ...] = ()
    failures: tuple[str, ...] = ()


def _muse_pretrust_candidates(
    document: object, inspected_plugin: str,
) -> tuple[MuseHookPretrust, ...]:
    """Hooks one `muse plugins inspect` document says need trust (#1972).

    Only `review_needed` (never trusted) and `modified` (trusted hash no
    longer matches) hooks count; a hook rejected at its current hash and
    anything that is not a hook (skills, invocation preapprovals) is left
    exactly as it is. A candidate counts only when it demonstrably
    belongs to the plugin that was inspected: its `plugin_id` must name
    that plugin and its stable id must be that plugin's hook id
    (`plugin:<plugin>:hook:...`), never a bare plugin id — the blanket
    approval form, which would also trust skill preapprovals — and
    never an id that could be read as a command-line flag.
    """
    if not isinstance(document, dict):
        return ()
    capabilities = document.get("runtime_capabilities")
    if not isinstance(capabilities, list):
        return ()
    prefix = f"plugin:{inspected_plugin}:hook:"
    candidates: list[MuseHookPretrust] = []
    for entry in capabilities:
        if not isinstance(entry, dict):
            continue
        if entry.get("status") not in ("review_needed", "modified"):
            continue
        candidate = entry.get("candidate")
        if not isinstance(candidate, dict) or candidate.get("kind") != "hook":
            continue
        plugin_id = candidate.get("plugin_id")
        stable_id = candidate.get("stable_id")
        definition_hash = candidate.get("definition_hash")
        if not all(
            isinstance(value, str) and value
            for value in (plugin_id, stable_id, definition_hash)
        ):
            continue
        if plugin_id != inspected_plugin:
            continue
        if not cast(str, stable_id).startswith(prefix) or cast(str, stable_id).startswith("-"):
            continue
        candidates.append(MuseHookPretrust(
            inspected_plugin, cast(str, stable_id), cast(str, definition_hash),
        ))
    return tuple(candidates)


# Placeholder hints Muse draws dim inside an empty composer (Muse 1.4.23,
# `crates/tui/src/state/prompt_hint.rs`; the installed Muse embeds exactly
# these 24 strings, both image-paste sentences included, since it chooses
# between the Ctrl+V wording and the clipboard-less one by whether the host
# has a desktop clipboard, #3412). One table, pinned to the same strings in
# both editions. A whole hint is a ghost, and so is a bounded truncation of
# one — ellipsis-ended, filling its row to the edge, word-clipped at a
# narrow frame's inner edge, or a bare prefix long enough under the floors
# below; shorter prefixes and any other text are a draft (#1773, #1888,
# #1902).
_MUSE_PROMPT_HINTS: tuple[str, ...] = (
    "Type @ to search and insert workspace file paths",
    "Start a message with ! to run a shell command yourself",
    "Paste an image with Ctrl+V — file paths and URLs work too",
    "Paste an image file path or URL into the prompt",
    "Press Alt+V to dictate instead of typing",
    "Tab queues or steers while a run is active",
    "Press ? on an empty composer to see keyboard shortcuts",
    "Press Ctrl+O to expand collapsed tool output",
    "/side asks a quick question without touching this thread",
    "/fork branches the conversation from the latest point",
    "/goal pins a session objective with a progress bar",
    "/resume reopens a past session (--last for the latest)",
    "Ask to 'use a workflow' to fan out parallel agents on big tasks",
    "Say 'use a workflow' to fan out agents on big tasks",
    "Ask to monitor a running build or log and get pinged on changes",
    "/agent opens the subagent command center",
    "/tasks shows workflows, subagents and terminals in one place",
    "/loop 10m <prompt> schedules a recurring prompt",
    "Ctrl+B sends the selected task to the background queue",
    "/skills browses ready-made skills for repeatable procedures",
    "/plugins marketplace installs new commands and skills",
    "/effort adjusts reasoning depth vs speed",
    "/usage shows this session's token usage",
    "/export saves the conversation to a text file",
)


def _muse_normalize(text: str) -> str:
    """Collapse whitespace runs to single spaces, as the Rust `normalize` does."""
    return " ".join(text.split())


_MUSE_HINT_PREFIX_MIN = 20

# Shortest hint prefix that proves a ghost without an ellipsis or a filled
# row edge (a hint captured mid-draw or clipped off-edge, #1888); it must
# also cover at least two-thirds of the hint it prefixes, so a person who
# typed a tip's opening words and stopped is still a draft.
_MUSE_HINT_BARE_PREFIX_MIN = 34


def _muse_is_hint_prefix(
    text: str, *, at_edge: bool, clip: tuple[int, int] | None = None
) -> bool:
    """Whether `text` is a truncated hint prefix (see the Rust reader)."""
    joined = _muse_normalize(text)
    core, ellipsis = joined, False
    for suffix in ("…", "..."):
        if joined.endswith(suffix):
            core, ellipsis = _muse_normalize(joined[: -len(suffix)]), True
            break
    if len(core) < _MUSE_HINT_PREFIX_MIN:
        return False

    def qualifies(hint: str) -> bool:
        if len(hint) <= len(core) or not hint.startswith(core):
            return False
        # A word-wrapped ghost stops at a word boundary because the next
        # word crosses the editor's inner edge (#1902; 33 of 58 chars on a
        # 42-column pane, the next word taking the row past it).
        wrapped = False
        if clip is not None:
            row, width = clip
            rest = hint[len(core):]
            following = rest[1:].split(" ", 1)[0] if rest.startswith(" ") else ""
            wrapped = bool(following) and row + 1 + len(following) > width - 2
        return bool(
            ellipsis
            or at_edge
            or wrapped
            or (len(core) >= _MUSE_HINT_BARE_PREFIX_MIN and len(core) * 3 >= len(hint) * 2)
        )

    return any(
        qualifies(hint) for hint in (_muse_normalize(hint) for hint in _MUSE_PROMPT_HINTS)
    )


def _muse_is_divider(line: str) -> bool:
    stripped = line.strip()
    # The label must start at column 0 (#3165), so quoted and indented
    # lookalikes refuse; trailing whitespace is harmless.
    plain = stripped.removeprefix("── ctrl+o to expand ")
    return (len(plain) >= 3 and set(plain) <= {"─", "━", "═"}
            and (plain == stripped or line.startswith("── ctrl+o to expand ")))


def _muse_divider_width(screen: str) -> int | None:
    """The frame's rule width in chars, or `None` without a ruled frame."""
    widths = [
        len(line.strip())
        for line in _muse_frame(screen).splitlines()
        if _muse_is_divider(line)
    ]
    return widths[-1] if widths else None


def _muse_editor_is_hint(editor: str, width: int | None = None) -> bool:
    """Whether `editor` holds exactly one placeholder hint and nothing else.

    The whole hint (wrapped rows joined either way) counts, and so does a
    bounded truncation: an ellipsis cut, a prefix filling its row to the
    pane edge (`width`), a word-clipped row, or a long bare prefix. Else a
    draft.
    """
    segments = _muse_editor_segments(editor)
    if not segments:
        return False
    spaced = _muse_normalize(" ".join(segments))
    tight = _muse_normalize("".join(segments))
    if any(_muse_normalize(hint) in (spaced, tight) for hint in _MUSE_PROMPT_HINTS):
        return True
    at_edge = width is not None and any(
        len(line.rstrip()) + 1 >= width for line in editor.splitlines()
    )
    # A word-wrapped ghost is a single row clipped at a word boundary:
    # hand the prefix check the row and the frame so it can tell that clip
    # from a person stopping mid-row (#1902).
    clip = None
    if width is not None and len(segments) == 1:
        row = max(len(line.rstrip()) for line in editor.splitlines())
        clip = (row, width)
    return _muse_is_hint_prefix(
        spaced, at_edge=at_edge, clip=clip
    ) or _muse_is_hint_prefix(tight, at_edge=at_edge, clip=clip)


def is_muse_placeholder_hint(text: str) -> bool:
    """Whether draft `text` is exactly one placeholder hint."""
    joined = _muse_normalize(text)
    return bool(joined) and any(_muse_normalize(hint) == joined for hint in _MUSE_PROMPT_HINTS)


def is_muse_hint_text(text: str) -> bool:
    """Whether draft `text` is one hint or a qualifying truncation of one.

    No pane width is known on that path, so an edge or word-clipped prefix
    can't qualify; an ellipsis cut and a long bare prefix still can.
    """
    return is_muse_placeholder_hint(text) or _muse_is_hint_prefix(text, at_edge=False)


# Markers of the progress row Muse 1.4 draws above its editor while a turn runs. The row
# animates through all three, so a reader that knows only some misreads a running turn as idle.
_MUSE_PROGRESS_MARKERS = ("◆", "◇", "◈")
# Transcript rows above the editor searched for Muse's running-turn row.
_MUSE_PROGRESS_ROWS = 16


def _muse_turn_running(transcript: str) -> bool:
    """Whether the rows above Muse's editor show its running-turn row near the bottom.

    Muse 1.4 keeps its editor empty and drawn while it works, with a progress row such as
    ``◇ Thinking (3s · esc to interrupt)`` above it, so that row, not the editor, says whether a
    turn is running. It is not always the last row: a foreground command's output and hint
    (``└ (ctrl+b to send to background)``) and a ``◆ Queued input`` block sit below it, and the
    post-turn ``◈ Double checking`` phase is a running turn too (#678 muse-bridge-latency).

    The row starts at the left edge and ends with ``esc to interrupt)``, so tool output, a
    quoted capture or an answer that mentions the phrase does not count.

    A trailing ``◆ Queued input`` block does not count toward the window: enough queued
    items below the progress row would otherwise push it out of the last rows and read a
    running turn as idle (#2838 agentctl-model-failure-idle). The block alone is not a
    running turn, since a stale queued block can sit above an idle editor, so only its
    rows are set aside and the window is read above it.
    """
    rows = [line.rstrip() for line in transcript.splitlines() if line.strip()]
    headings = [index for index, line in enumerate(rows)
                if line.startswith("◆ Queued input")]
    if headings and all(
        line.strip().startswith(("└", "├")) or line[:1].isspace()
        for line in rows[headings[-1] + 1:]
    ):
        rows = rows[:headings[-1]]
    return any(
        any(line == marker or line.startswith(marker + " ") for marker in _MUSE_PROGRESS_MARKERS)
        and line.endswith("esc to interrupt)")
        for line in rows[-_MUSE_PROGRESS_ROWS:]
    )


def _muse_editor_idle(
    regions: tuple[str, str] | None, width: int | None = None,
) -> bool:
    """An empty editor below a transcript that does not end in Muse's progress line.

    A composer holding only a placeholder hint is empty (#1773).
    """
    if regions is None:
        return False
    composer = regions[1]
    empty = composer.strip() in ("❯", "›") or _muse_editor_is_hint(composer, width)
    return empty and not _muse_turn_running(regions[0])


def muse_idle_composer(screen: str) -> bool:
    """Recognize Muse's idle composer without mistaking a choice prompt for it."""
    return _muse_editor_idle(
        _muse_composer_regions(screen, require_header=True), _muse_divider_width(screen))


def muse_auto_review_idle_composer(screen: str) -> bool:
    """Require the Auto-review footer on the active empty composer."""
    if not _muse_editor_idle(
            _muse_composer_regions(screen, require_header=True),
            _muse_divider_width(screen)):
        return False
    lines = _muse_frame(screen).splitlines()
    dividers = [
        index for index, line in enumerate(lines)
        if _muse_is_divider(line)
    ]
    modes = _muse_footer_modes(lines[dividers[-1] + 1:])
    return modes == ("Auto-review",)


def boxed_runtime(executable: str) -> str | None:
    """The runtime beside the ``muse`` launcher (``muse.real``), else ``None``."""
    if os.path.basename(executable) != "muse":
        return None
    return os.path.join(os.path.dirname(executable), "muse.real")


def boxed_arguments(arguments: Sequence[str]) -> tuple[str, ...]:
    """``arguments`` with Muse's shell sandbox disabled, unless already disabled.

    Inside a slot box the box is the sandbox; the launcher passes the same
    flag itself when it forks the runtime unboxed.
    """
    result = tuple(arguments)
    if not any(item == "--disable-sandbox" or item.startswith("--disable-sandbox=") for item in result):
        # An option: before any trailing `resume <id>` subcommand, never after.
        at = len(result) - 2 if len(result) >= 2 and result[-2] == "resume" else len(result)
        result = (*result[:at], "--disable-sandbox", *result[at:])
    return result


def muse_verified_process_idle_composer(screen: str) -> bool:
    """Recognize an idle editor after exact live-Muse process verification."""
    return _muse_editor_idle(
        _muse_composer_regions(screen, require_header=False), _muse_divider_width(screen))


def muse_verified_process_turn_running(screen: str) -> bool:
    """Recognize Muse's progress line above the editor after live-Muse process verification."""
    regions = _muse_composer_regions(screen, require_header=False)
    return regions is not None and _muse_turn_running(regions[0])


def muse_verified_process_composer(screen: str) -> bool:
    """Recognize a possibly nonempty editor after live-Muse process verification."""
    regions = _muse_composer_regions(screen, require_header=False)
    return regions is not None and _muse_editor_segments(regions[1]) is not None


def muse_verified_process_goal_paused(screen: str) -> bool:
    """Recognize Muse's explicit paused-goal state in a verified UI frame."""
    if _muse_composer_regions(screen, require_header=False) is None:
        return False
    lines = _muse_frame(screen).splitlines()
    bottom = max(
        index for index, line in enumerate(lines)
        if _muse_is_divider(line)
    )
    # Muse draws it on a line of its own; the same notice right-aligned on the footer line counts
    # too, so tolerating goal notices on the footer never turns a paused goal into an idle editor.
    # A long pause carries its elapsed duration (`Goal (paused · 1d 17h 40m)`) (#734
    # chat-status-disagreement); an active goal's notice (`Goal (45m) 47% …`) never matches.
    def paused(text: str) -> bool:
        return text == "Goal (paused)" or (
            text.startswith("Goal (paused")
            and text[len("Goal (paused"):][:1] in (")", " ", "·")
        )

    return any(
        paused(line.strip())
        or (_muse_status_mode(line.strip()) is not None
            and (notice := _muse_split_notice(line.strip())[1]) is not None
            and paused(notice))
        for line in lines[bottom + 1:]
    )


def muse_screen_has_composer(screen: str) -> bool:
    """Whether `screen` holds a Muse composer frame at all (its ruled editor and one
    status footer). A viewport scrolled away from the pane's bottom holds none, however
    idle the pane itself is (#734 chat-status-disagreement)."""
    return _muse_composer_regions(screen, require_header=False) is not None


# Muse can print this settings notice to the terminal outside its own
# drawing, at the cursor in an empty editor. The notice then stands where
# the editor text would be and wraps over the bottom rule, so the frame
# holds one recognisable rule and reads as no composer at all (#3412
# agentctl-muse-settings-notice).
_MUSE_SETTINGS_NOTICE_SUFFIX = (
    ": Permission denied (os error 13); continuing with optional network "
    "features and plugins disabled; settings changes will not be saved"
)


def _muse_settings_notice(text: str) -> tuple[str, str] | None:
    """The prompt marker and overwritten rule tail of an exact settings notice.

    Only the notice Muse prints when it cannot read its settings file
    counts: its fixed wording, a settings path with no whitespace, and
    nothing after it but the part of the bottom rule the notice did not
    reach. Any other text in the editor is a draft and fails closed.
    """
    text = text.rstrip()
    rules = ""
    while text and text[-1] in "─━═":
        rules = text[-1] + rules
        text = text[:-1]
    if not text.endswith(_MUSE_SETTINGS_NOTICE_SUFFIX):
        return None
    text = text[: -len(_MUSE_SETTINGS_NOTICE_SUFFIX)]
    for marker in ("❯", "›"):
        prefix = f"{marker} tbh: cannot read "
        if text.startswith(prefix):
            path = text[len(prefix):]
            if (
                path.endswith("/muse/settings.json")
                and len(path) > len("/muse/settings.json")
                and not any(character.isspace() for character in path)
            ):
                return marker, rules
            return None
    return None


def _muse_frame(screen: str) -> str:
    """`screen` with a live editor's exact settings notice set aside.

    The notice is repaired only where the live frame proves it: the top
    rule directly above it, one status footer below it, and no other rule
    in between except a bottom rule the notice never reached. A visible
    read keeps the wrapped rows apart while an unwrapped read joins them,
    so up to three rows may hold the one notice. A quoted capture above a
    real editor keeps that editor below it, so it never qualifies. The
    repaired editor is empty and a rule the notice wrapped over is drawn
    again at the top rule's width; a progress row above still says a turn
    is running, exactly as it does on an undamaged frame.
    """
    lines = screen.splitlines()
    for index in range(1, len(lines)):
        if not _muse_is_divider(lines[index - 1]):
            continue
        if not lines[index].startswith(("❯ tbh: cannot read ", "› tbh: cannot read ")):
            continue
        for span in (1, 2, 3):
            if index + span > len(lines):
                break
            joined = "".join(line.rstrip() for line in lines[index:index + span])
            notice = _muse_settings_notice(joined)
            if notice is None:
                continue
            marker, rules = notice
            after = lines[index + span:]
            intact = bool(after) and _muse_is_divider(after[0])
            if intact and rules:
                continue
            footer = after[1:] if intact else after
            if any(_muse_is_divider(line) for line in footer):
                continue
            if len(_muse_footer_modes(footer)) != 1:
                continue
            repaired = lines[:index] + [marker]
            if not intact:
                repaired.append("─" * len(lines[index - 1].strip()))
            return "\n".join(repaired + after)
    return screen


def muse_frame_needs_repair(screen: str) -> bool:
    """Whether reading ``screen`` set the settings notice aside, so nothing may
    type into the frame as drawn (#3412 agentctl-muse-settings-notice).

    Muse repaints only changed cells, so a paste into the damaged frame leaves
    notice remnants beside the paste and the composer unreadable; status may read
    the repair, but a typing baseline must force a redraw and paste only into a
    frame that no longer needs one. A real draft that happens to be the notice text
    also needs the repair here, and a redraw is what separates the two: damage
    clears, a draft survives. Styling is rendered away first.
    """
    if "\x1b" in screen:
        screen = "\n".join(plain for plain, _solid in render_screen(screen))
    return _muse_frame(screen) != screen


def _muse_composer_regions(
    screen: str, *, require_header: bool = True,
) -> tuple[str, str] | None:
    """Split transcript/composer using Muse's ruled editor and status footer."""
    lines = _muse_frame(screen).splitlines()
    dividers = [
        index for index, line in enumerate(lines)
        if _muse_is_divider(line)
    ]
    if len(dividers) < 2:
        return None
    top, bottom = dividers[-2:]
    footer = lines[bottom + 1:]
    versioned_header = any(
        re.fullmatch(r"Muse Code [0-9]+\.[0-9]+\.[0-9]+", line.strip())
        for line in lines[:top]
    )

    if not ((versioned_header or not require_header)
            and len(_muse_footer_modes(footer)) == 1):
        return None
    return "\n".join(lines[:top]), "\n".join(lines[top + 1:bottom])


def _muse_split_notice(line: str) -> tuple[str, str | None]:
    """Split one footer-region line into the footer and any notice Muse right-aligns on it.

    Muse right-aligns transient notices on the footer line, after a gap of three or more
    whitespace characters: ``Paste again to expand for editing`` after a paste, ``Hook ·
    UserPromptSubmit · ...`` after a submission, and ``Goal (4h 28m) 86% ████████▋░`` or
    ``Goal (blocked · 3m) 95% █████████▌`` while a goal is active. Whatever the notice says, the
    footer is the text before the gap; a line with no such gap is all footer.
    """
    start: int | None = None
    for index, character in enumerate(line):
        if character.isspace():
            if start is None:
                start = index
            continue
        if start is not None and index - start >= 3:
            return line[:start], line[index:]
        start = None
    return line, None


def _muse_status_mode(line: str) -> str | None:
    """Return the mode of one structurally valid Muse footer line, or ``None``.

    The footer is recognized by its structure alone: at least three non-empty ``·``-separated
    fields (``model · effort · dir``, then the approval mode when Muse shows one), optionally
    followed by a right-aligned notice. The model name, the effort and the approval mode are
    never checked against a list: the owner launches in YOLO as a matter of course, and an
    unknown model, effort or mode must not make an idle editor read as busy. The mode returned is
    the fourth field, or ``standard`` when Muse shows only three.

    A pane too narrow for three fields squeezes the footer instead (Muse 1.4.25 at 42
    columns): Muse keeps the model, truncated with `…`, and one tail field — the approval
    mode at 42 columns, the effort at 30 — and drops the rest, so a two-field line whose
    first field ends in `…` is the same footer with its mode read from the surviving tail
    field. Two fields without the truncation mark, or a single field, still refuse: a
    squeezed Muse footer always shows the cut (#1995 agentctl-muse-working-delivery).

    Rows of Muse's terminals panel (its ``main · ↓ to select`` header and its ``├``/``└`` tree
    rows, which list background shells and sub-agents) are never footers (#678
    muse-bridge-latency).
    """
    stripped = line.strip()
    if stripped.startswith(("├", "└", "│")) or "↓ to select" in stripped:
        return None
    # Startup lines Muse prints on a resumed session that can land in the
    # footer region while the frame draws are not status footers (#946).
    if (
        (stripped.startswith("Skills:") and " loaded ·" in stripped)
        or stripped.startswith("warning: the previous run of this session ended abnormally")
        or (stripped.startswith("reasoning effort ")
            and " is not available" in stripped and "; using " in stripped)
    ):
        return None
    footer, _notice = _muse_split_notice(stripped)
    fields = [field.strip() for field in footer.split("·")]
    if not all(fields):
        return None
    if len(fields) >= 3:
        return fields[3] if len(fields) > 3 else "standard"
    # Muse's squeezed narrow footer: truncated model plus one surviving tail field.
    if len(fields) == 2 and fields[0].endswith("…"):
        return fields[1]
    return None


def _muse_footer_modes(lines: list[str]) -> tuple[str, ...]:
    """Return all structurally valid footer modes; callers require one authority."""
    return tuple(
        mode for line in lines if line.strip()
        for mode in (_muse_status_mode(line.strip()),) if mode is not None
    )


def _muse_editor_segments(editor: str) -> tuple[str, ...] | None:
    """Return normalized editor lines after one leading Muse prompt marker."""
    lines = [" ".join(line.split()) for line in editor.splitlines()]
    lines = [line for line in lines if line]
    if not lines:
        return None
    first = lines[0]
    marker = next(
        (candidate for candidate in ("❯", "›")
         if first == candidate or first.startswith(candidate + " ")),
        None,
    )
    if marker is None:
        return None
    initial = first[len(marker):].strip()
    return tuple(([initial] if initial else []) + lines[1:])


def _muse_editor_matches(editor: str, text: str, *, exact: bool) -> bool:
    """Match a logical prompt against one conservatively rendered Muse editor."""
    wanted = " ".join(text.split())
    segments = _muse_editor_segments(editor)
    if not wanted or segments is None:
        return False
    prefixes = {""}
    for index, segment in enumerate(segments):
        # Muse 1.4.14 wraps at any character, inside a word or a path as well as after a
        # hyphen, so any row break may join with or without a space (#505).
        separators = ("",) if index == 0 else (" ", "")
        next_prefixes: set[str] = set()
        for prefix in prefixes:
            for separator in separators:
                rendered = prefix + separator + segment
                if not exact and (
                    rendered == wanted or rendered.startswith(wanted + " ")
                ):
                    return True
                if wanted.startswith(rendered):
                    next_prefixes.add(rendered)
        if not next_prefixes:
            return False
        prefixes = next_prefixes
    return wanted in prefixes


def _muse_prompt_in_composer(
    screen: str, text: str, *, require_header: bool, exact: bool,
) -> bool:
    regions = _muse_composer_regions(screen, require_header=require_header)
    return regions is not None and _muse_editor_matches(
        regions[1], text, exact=exact,
    )


def muse_prompt_in_composer(screen: str, text: str) -> bool:
    """Conservatively detect a prompt retained in Muse's bottom editor."""
    return _muse_prompt_in_composer(
        screen, text, require_header=True, exact=False,
    )


def muse_verified_process_prompt_in_composer(screen: str, text: str) -> bool:
    """Detect retained input after exact live-Muse process verification."""
    return _muse_prompt_in_composer(
        screen, text, require_header=False, exact=False,
    )


def muse_prompt_is_exact_composer(screen: str, text: str) -> bool:
    """Require the entire active Muse editor to be this literal prompt."""
    return _muse_prompt_in_composer(
        screen, text, require_header=True, exact=True,
    )


def muse_verified_process_prompt_is_exact_composer(screen: str, text: str) -> bool:
    """Require exact editor text after pinning the live Muse process."""
    return _muse_prompt_in_composer(
        screen, text, require_header=False, exact=True,
    )


# Muse's answer marker, its two prompt markers, and the progress markers Muse 1.4 draws below a
# submitted turn while it works (``◇ Thinking (0s · esc to interrupt)``, ``◈ Double checking``).
_MUSE_TURN_END_MARKERS = ("◆", "❯", "›", "◇", "◈")
# Muse 1.4 collapses a long paste into this one editor line, counting the pasted characters.
_MUSE_PASTE_PLACEHOLDER = re.compile(r"\[Pasted Content ([0-9]+) chars\]")


def _muse_paste_length(text: str) -> int:
    """The character count Muse shows for a paste of ``text``.

    Code points, CRLF as one, each tab as the four spaces Muse expands it to, and no other C0
    control or DEL, which Muse drops (measured on Muse 1.4.15, #1085
    muse-send-staged-unsubmitted).
    """
    counted = 0
    for value in text.replace("\r\n", "\n"):
        if value == "\t":
            counted += 4
        elif value in "\n\r":
            counted += 1
        elif value < " " or value == "\x7f":
            continue
        else:
            counted += 1
    return counted


def _muse_editor_holds_paste(editor: str, text: str) -> bool:
    """Whether the editor is exactly Muse's collapsed placeholder for a paste of ``text``."""
    segments = _muse_editor_segments(editor)
    if segments is None or len(segments) != 1:
        return False
    match = _MUSE_PASTE_PLACEHOLDER.fullmatch(segments[0])
    return match is not None and int(match.group(1)) == _muse_paste_length(text)


def _is_bare_slash_command(command: str) -> bool:
    """Whether ``command`` (already normalized) is one bare slash command.

    ``/``, an ASCII letter, then ASCII letters, digits, ``_``, ``:`` or ``-``, with no
    arguments. This only recognises what a composer already holds; it never decides
    attribution (#2838).
    """
    if " " in command or not command.startswith("/"):
        return False
    name = command[1:]
    return bool(name) and name[0].isascii() and name[0].isalpha() and all(
        value.isascii() and (value.isalnum() or value in "_:-") for value in name
    )


def _muse_editor_holds_slash_command(editor: str, text: str) -> bool:
    """Whether the editor holds a bare slash command under its open command menu.

    Measured live on Muse 1.4.16 (#1136 raw-message-bridge): a pasted bare slash command
    opens the command menu under the editor line (``❯ /help`` over ``/help  Show help``), so
    the editor is the command plus its slash-led menu rows, never the command alone, and
    Enter runs the menu's first row. Staged only when the first menu row is the typed
    command itself: a mere prefix, or a menu led by another command, would run something
    else, so it refuses. A command with arguments stages as literal text or as its
    placeholder, as before.
    """
    command = " ".join(text.split())
    if not _is_bare_slash_command(command):
        return False
    segments = _muse_editor_segments(editor)
    if segments is None or len(segments) < 2 or segments[0] != command:
        return False
    rows = segments[1:]
    return all(row.startswith("/") for row in rows) and (
        rows[0].split(" ")[0] == command
    )


def muse_verified_process_paste_is_exact_composer(screen: str, text: str) -> bool:
    """Require the whole editor to be this paste after pinning the live Muse process.

    The editor shows the literal text, or, for a long paste, only Muse's placeholder with the
    paste's exact character count, or a bare slash command under its open menu. Delivery
    proves the editor empty before its one paste.
    """
    regions = _muse_composer_regions(screen, require_header=False)
    return regions is not None and (
        _muse_editor_matches(regions[1], text, exact=True)
        or _muse_editor_holds_paste(regions[1], text)
        or _muse_editor_holds_slash_command(regions[1], text)
    )


def muse_verified_process_paste_in_composer(screen: str, text: str) -> bool:
    """Detect this paste retained in the editor, as text or as its placeholder."""
    regions = _muse_composer_regions(screen, require_header=False)
    return regions is not None and (
        _muse_editor_matches(regions[1], text, exact=False)
        or _muse_editor_holds_paste(regions[1], text)
    )


def _muse_prompt_transcript_count(transcript: str, text: str) -> int:
    """Count complete marker-delimited user turns, never prompt prefixes."""
    if not " ".join(text.split()):
        return 0
    lines = transcript.splitlines()
    count = 0
    index = 0
    while index < len(lines):
        stripped = lines[index].strip()
        if not any(
            stripped == marker or stripped.startswith(marker + " ")
            for marker in ("❯", "›")
        ):
            index += 1
            continue
        end = index + 1
        while end < len(lines):
            next_line = lines[end].strip()
            if any(
                next_line == marker or next_line.startswith(marker + " ")
                for marker in _MUSE_TURN_END_MARKERS
            ) or re.fullmatch(r"(?:Working|Thinking)(?:\.\.\.|\u2026)", next_line):
                break
            end += 1
        if _muse_editor_matches("\n".join(lines[index:end]), text, exact=True):
            count += 1
        index = end
    return count


def muse_prompt_in_transcript(screen: str, text: str) -> bool:
    """Require the exact prompt as a user turn above the active Muse editor."""
    return muse_prompt_transcript_count(screen, text) > 0


def muse_prompt_transcript_count(screen: str, text: str) -> int:
    """Count bounded prompt renderings above the composer for transition proofs."""
    regions = _muse_composer_regions(screen, require_header=True)
    return 0 if regions is None else _muse_prompt_transcript_count(regions[0], text)


def muse_verified_process_prompt_transcript_count(screen: str, text: str) -> int:
    """Count exact user turns after pinning the live Muse process."""
    regions = _muse_composer_regions(screen, require_header=False)
    return 0 if regions is None else _muse_prompt_transcript_count(regions[0], text)


def _get_process_id(mapping: dict[str, object], key: str, what: str) -> int:
    """Require one positive Linux ``pid_t``-compatible protocol value."""
    value = get_int(mapping, key, what)
    if not 1 <= value <= _MAX_PROCESS_ID:
        raise TypeError(
            f"{what}: field {key!r} is outside the positive Linux pid_t range"
        )
    return value


@dataclass(frozen=True)
class Pane:
    """One terminal pane and the tab/workspace it belongs to."""

    pane_id: str
    tab_id: str
    workspace_id: str


@dataclass(frozen=True)
class AgentEntry:
    """One recorded Herdr agent entry and its restore counters (#2662)."""

    pane_id: str
    revision: int
    state_change_seq: int


@dataclass(frozen=True)
class ProcessInfo:
    """A pane's live foreground-process state, as reported by ``herdr pane process-info``."""

    pane_id: str
    shell_pid: int
    foreground_pgid: int
    #: ``(pid, name, cmdline, argv0, reported_executable)``; unknown argv0 is empty.
    foreground: tuple[tuple[int, str, str, str, str | None], ...]


class _ProcessGoneError(Exception):
    """The recorded process exited while its stat record was being read."""


@dataclass(frozen=True)
class CustomProcessIdentity:
    """Kernel identity of one pane-owned process generation."""

    version: int
    boot_id: str
    pid: int
    starttime_ticks: int
    executable_device: int
    executable_inode: int


@dataclass(frozen=True)
class PaneShellProof:
    """Exact supported idle-shell process generation and kernel executable path."""

    identity: CustomProcessIdentity
    executable_path: str


def _native_harness_executable(harness: str, executable: str) -> bool:
    """Whether a kernel executable path is ``harness``'s native program.

    The Rust adapters' ``native_group_leader`` rules, wrapper excluded:
    Muse's launcher or runtime, the plain Codex or agy binary, and
    Claude's plain or versioned (``.../claude/versions/<version>``) one.
    """
    executable = executable.removesuffix(" (deleted)")
    name = os.path.basename(executable)
    if harness == "muse":
        return name in ("muse", "muse.real")
    if harness in ("codex", "agy"):
        return name == harness
    if harness == "claude":
        parent = os.path.dirname(executable)
        return name == "claude" or (
            os.path.basename(parent) == "versions"
            and os.path.basename(os.path.dirname(parent)) == "claude"
        )
    return False


def _orphaned_harness_pids(
    processes: Sequence[tuple[ProcessStat, str | None]], *,
    shell_session: int, foreground_pgid: int, pinned_pid: int, harness: str,
) -> tuple[int, ...]:
    """Live same-kind processes the pinned leader left behind (#1603).

    The strict group shape only: the pinned process led its job, so a
    child its launcher exited under keeps that process group and the
    pane shell's terminal session while the shell reclaims the
    foreground. A live leader, a foreground pinned group, another
    group or session, a zombie, and another program all prove nothing,
    so a live foreground harness is never reported and a background
    job the operator started later is never claimed as this record's.
    The caller proves the pinned generation itself dead first; an
    unanchored record, or one whose pin never led the group, stays
    unnamed rather than guessed at from a session id in an argument
    vector or an open file.
    """
    if foreground_pgid == pinned_pid or any(
            stat.pid == pinned_pid and stat.state not in "ZXx"
            for stat, _exe in processes):
        return ()
    return tuple(sorted(
        stat.pid for stat, executable in processes
        if stat.pid != pinned_pid and stat.pgrp == pinned_pid
        and stat.session == shell_session and stat.state not in "ZXx"
        and executable is not None
        and _native_harness_executable(harness, executable)
    ))


def _proc_stat(proc_root: str, pid: int) -> ProcessStat | None:
    try:
        with open(os.path.join(proc_root, str(pid), "stat"), "rb") as stream:
            raw = stream.read(8193)
    except OSError:
        return None
    parsed = parse_process_stat(raw) if len(raw) <= 8192 else None
    return parsed if parsed is not None and parsed.pid == pid else None


def _orphaned_harness_pids_in(
    proc_root: str, *, shell_pid: int, foreground_pgid: int,
    pinned_pid: int, harness: str,
) -> tuple[int, ...]:
    """[`_orphaned_harness_pids`] over one procfs root.

    Only a process in the pinned group has its executable read, and
    its stat is read again after, so a pid reused mid-scan cannot
    inherit another generation's image. Anything unreadable is
    absent, never a finding.
    """
    shell = _proc_stat(proc_root, shell_pid)
    if shell is None or shell.state in "ZXx":
        return ()
    try:
        entries = os.listdir(proc_root)
    except OSError:
        return ()
    if len(entries) > _MAX_PROC_ENTRIES:
        return ()
    processes: list[tuple[ProcessStat, str | None]] = []
    for entry in entries:
        if not entry.isascii() or not entry.isdigit():
            continue
        stat = _proc_stat(proc_root, int(entry))
        if stat is None:
            continue
        executable: str | None = None
        if stat.pgrp == pinned_pid and stat.pid != pinned_pid:
            try:
                executable = os.readlink(
                    os.path.join(proc_root, entry, "exe"))
            except OSError:
                executable = None
            again = _proc_stat(proc_root, stat.pid)
            if again is None or (
                    (again.starttime, again.pgrp, again.session)
                    != (stat.starttime, stat.pgrp, stat.session)):
                continue
            stat = again
        processes.append((stat, executable))
    return _orphaned_harness_pids(
        processes, shell_session=shell.session,
        foreground_pgid=foreground_pgid, pinned_pid=pinned_pid,
        harness=harness)


def _argv_session(harness: str, argv: Sequence[str]) -> str | None:
    """The session one harness argument vector resumes, or ``None`` when it does
    not name exactly one: Muse `... resume <id>`, Claude `--resume <id>` (or
    `--resume=<id>`), Codex leading `resume <id>` (#947).
    """
    def usable(value: str) -> bool:
        return bool(value) and not value.startswith("-")

    found: list[str] = []
    if harness == "muse":
        found = [b for a, b in zip(argv, argv[1:]) if a == "resume" and usable(b)]
    elif harness == "claude":
        for index, value in enumerate(argv):
            if value == "--resume" and index + 1 < len(argv) and usable(argv[index + 1]):
                found.append(argv[index + 1])
            elif value.startswith("--resume=") and usable(value[len("--resume="):]):
                found.append(value[len("--resume="):])
    elif harness == "codex":
        if len(argv) >= 3 and argv[1] == "resume" and usable(argv[2]):
            found = [argv[2]]
    return found[0] if len(found) == 1 else None


def _argv_names_session(argv: Sequence[str], session: str) -> bool:
    """Whether ``argv`` runs a harness on ``session``, as the Rust
    wrapper's ``argv_names_session`` judges it: the session id right after
    ``--resume``, ``-r``, ``--session-id`` or Pi's ``--session``, joined
    to them with ``=``, or right after Codex's ``resume`` subcommand
    (``codex resume <id>`` and ``codex exec resume <id>``).
    """
    return (
        any(
            flag in ("--resume", "-r", "--session-id", "--session") and value == session
            for flag, value in zip(argv, argv[1:])
        )
        or any(
            argument.startswith(prefix) and argument[len(prefix):] == session
            for argument in argv
            for prefix in ("--resume=", "--session-id=", "--session=")
        )
        or any(
            words[0] == "exec" and words[1] == "resume" and words[2] == session
            for words in zip(argv, argv[1:], argv[2:])
        )
        or (
            len(argv) >= 3
            and os.path.basename(argv[0]) in ("codex", "codex.real")
            and argv[1] == "resume"
            and argv[2] == session
        )
    )


def _session_writers(session: str) -> list[tuple[int, str]]:
    """Every process other than this one running Claude Code on ``session``,
    as ``(pid, program)``, from ``/proc/PID/cmdline`` (#3194
    headless-session-writers). This mirrors the Rust wrapper's
    ``session_writers`` rule exactly, agentctl's own commands included in
    the exclusion, because a stop that waited on a different rule than the
    wrapper refuses on would report a session clear that the wrapper then
    refuses. The broader live-holder scan in ``subagents`` is no substitute:
    it counts an environment or an open file naming the session, which is
    right for retiring a dead record and wrong here.
    """
    try:
        names = os.listdir("/proc")
    except OSError:
        return []
    found: list[tuple[int, str]] = []
    for name in names:
        if not name.isdigit() or int(name) == os.getpid():
            continue
        pid = int(name)
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as stream:
                cmdline = stream.read()
        except OSError:
            continue
        argv: list[str] = []
        for part in cmdline.split(b"\0"):
            try:
                argv.append(part.decode())
            except UnicodeDecodeError:
                continue
        # agentctl's own commands can name a session (`start --resume`)
        # without running it.
        if argv and os.path.basename(argv[0]).startswith("agentctl"):
            continue
        if _argv_names_session(argv, session):
            program = "".join(
                "?" if ord(letter) < 32 or ord(letter) == 127 else letter
                for letter in (argv[0] if argv else "")
            )[:256]
            found.append((pid, program or "unknown"))
    return sorted(found)


@dataclass(frozen=True)
class AgentPaneInfo:
    """Identity and readiness fields for one interactive-agent pane."""

    pane_id: str
    workspace_id: str
    cwd: str
    agent: str | None
    status: str
    session_agent: str | None
    session_value: str | None
    #: Herdr's terminal and tab for the pane, when ``pane get`` reported them.
    terminal_id: str | None = None
    tab_id: str | None = None
    #: Herdr's own status before agentctl's screen-derived override, when a managed
    #: client overrode it (#734 chat-status-disagreement).
    reported_status: str | None = None


class GuardedInput(Protocol):
    """A prompt terminal that runs each input effect between recipient checks."""

    def read_screen(self, pane_id: str) -> str:
        """Read the pane's visible rows; reading is not an input effect."""
        ...

    def send_text(self, pane_id: str, text: str) -> None:
        """Insert literal text between recipient checks."""
        ...

    def send_keys(self, pane_id: str, keys: str) -> None:
        """Send named keys between recipient checks."""
        ...

    def native_prompt(self, pane_id: str, text: str) -> None:
        """Submit through Herdr's native prompt primitive between recipient checks."""
        ...


@dataclass(frozen=True)
class AgentIdentity:
    """What ``agent get NAME`` reports about one named Herdr agent."""

    name: str
    pane_id: str
    tab_id: str | None
    terminal_id: str | None


def _bounded_control_command(
    command: Sequence[str],
    *,
    environ: Mapping[str, str] | None = None,
    timeout: float = CONTROL_TIMEOUT_SECONDS,
    cwd: str | None = None,
    stdin: int | None = None,
) -> "subprocess.CompletedProcess[str]":
    """Capture one control command and kill its whole process group on timeout.

    A Herdr control command may itself start helpers which inherit the captured pipes.
    Giving every control call a fresh session lets the timeout path terminate those descendants as
    well as the immediate child, then reap the child before returning.  Otherwise a timed-out call
    could leave an unbounded helper behind or block forever waiting for its inherited pipe ends.
    """
    argv = list(command)
    process = subprocess.Popen(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=None if environ is None else dict(environ),
        cwd=cwd,
        stdin=stdin,
        start_new_session=True,
    )
    assert process.stdout is not None and process.stderr is not None
    stdout_content = bytearray()
    stderr_content = bytearray()
    streams = {
        process.stdout.fileno(): (
            process.stdout, stdout_content, _CONTROL_STDOUT_BYTES, "stdout",
        ),
        process.stderr.fileno(): (
            process.stderr, stderr_content, _CONTROL_STDERR_BYTES, "stderr",
        ),
    }
    poller = select.poll()
    for descriptor in streams:
        os.set_blocking(descriptor, False)
        poller.register(descriptor, select.POLLIN | select.POLLHUP | select.POLLERR)
    deadline = time.monotonic() + timeout
    try:
        while streams:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(argv, timeout)
            events = poller.poll(max(1, min(10, int(remaining * 1000))))
            for descriptor, _event in events:
                stream = streams.get(descriptor)
                if stream is None:
                    continue
                pipe, content, limit, label = stream
                consumed = 0
                while consumed < _CONTROL_READ_BURST:
                    try:
                        block = os.read(
                            descriptor,
                            min(64 << 10, limit + 1 - len(content)),
                        )
                    except BlockingIOError:
                        break
                    if not block:
                        poller.unregister(descriptor)
                        pipe.close()
                        del streams[descriptor]
                        break
                    content.extend(block)
                    consumed += len(block)
                    if len(content) > limit:
                        raise OSError(
                            errno.EFBIG,
                            f"Herdr control {label} exceeds {limit} bytes",
                        )
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(argv, timeout)
        returncode = process.wait(timeout=remaining)
    except BaseException:
        # start_new_session=True makes the child's PID its process-group ID.  Kill the group even
        # when the immediate child happened to exit at the deadline: descendants may still own the
        # captured pipe ends and are precisely what this cleanup is intended to catch.
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        finally:
            process.kill()
            for pipe in (process.stdout, process.stderr):
                pipe.close()
            process.wait()
        raise
    return subprocess.CompletedProcess(
        argv,
        returncode,
        stdout_content.decode("utf-8", errors="replace"),
        stderr_content.decode("utf-8", errors="replace"),
    )


def default_runner(command: Sequence[str]) -> "subprocess.CompletedProcess[str]":
    """Run a command and capture its output. The real runner, replaced by tests."""
    return _bounded_control_command(command)


_PRODUCTION_RUNNER = default_runner


def relay_trust_prompt(screen: str) -> bool:
    """Whether a Claude or Codex workspace trust dialog is on screen."""
    return (
        (CLAUDE_TRUST_QUESTION in screen and CLAUDE_TRUST_ACCEPT in screen)
        or ("Trust this folder?" in screen and "Trust and continue" in screen)
    )


def _validated_executable(candidate: str, name: str) -> str:
    """Canonicalize and validate one fixed executable candidate."""
    resolved = os.path.realpath(os.path.abspath(candidate))
    try:
        metadata = os.stat(resolved)
    except OSError as exc:
        raise HerdrUnavailable(
            f"cannot inspect {name} executable {resolved}: {exc}"
        ) from exc
    if not stat.S_ISREG(metadata.st_mode) or not os.access(resolved, os.X_OK):
        raise HerdrUnavailable(
            f"{name} executable is not an executable regular file: {resolved}"
        )
    if metadata.st_mode & (stat.S_IWGRP | stat.S_IWOTH):
        raise HerdrUnavailable(
            f"refusing group/world-writable {name} executable for agent control: {resolved}"
        )
    return resolved


def _os_error(error: OSError) -> str:
    """An OS error in the Rust edition's words (`... (os error 2)`)."""
    reason = error.strerror or str(error)
    return f"{reason} (os error {error.errno})" if error.errno is not None else reason


def _safe_harness_file(path: str) -> bool:
    """Whether `path` is a harness agentctl may launch: a regular
    file, executable, and writable by nobody but its owner. Every
    route to a harness takes this check, so PATH can't name a weaker
    binary than the fixed locations could."""
    try:
        metadata = os.stat(path)
    except OSError:
        return False
    return (
        stat.S_ISREG(metadata.st_mode)
        and bool(metadata.st_mode & 0o111)
        and not metadata.st_mode & 0o022
    )


def _resolve_harness_executable_from(
    kind: str,
    path: str | None,
    home: str | None,
    account: str | None,
    system: Sequence[str],
) -> str | None:
    """Harness resolution past the explicit override, with the
    environment handed in so a test can name its own PATH and homes
    instead of the host's (#3402, the Rust function of this name).

    A PATH entry counts only when it's absolute and its directory
    isn't group- or other-writable. PATH itself is the caller's
    choice, which is the trust a shell already gives it, but a
    relative entry would let the working directory choose the harness
    and a writable directory would let somebody else plant one, and
    neither is a choice the caller visibly made. An entry that fails
    either check is skipped rather than refused, because the next
    entry or the fixed locations may hold the real install. `$HOME`'s
    own bin directories come before the account home's, so an
    environment that names its home isn't answered from somewhere
    else; the account home stays last for a unit that sets no HOME.
    """
    candidates: list[str] = []
    if path is not None:
        for directory in path.split(os.pathsep):
            try:
                metadata = os.stat(directory)
            except OSError:
                continue
            if (
                os.path.isabs(directory)
                and stat.S_ISDIR(metadata.st_mode)
                and not metadata.st_mode & 0o022
            ):
                candidates.append(os.path.join(directory, kind))
    candidates.extend(os.path.join(directory, kind) for directory in system)
    for named_home in (home, account):
        if named_home is None:
            continue
        for relative in (".local/bin", "bin", ".cargo/bin"):
            candidate = os.path.join(named_home, relative, kind)
            if candidate not in candidates:
                candidates.append(candidate)
    found = next((candidate for candidate in candidates if _safe_harness_file(candidate)), None)
    if found is None:
        return None
    resolved = os.path.realpath(found)
    try:
        os.stat(resolved)
    except OSError:
        return None
    return resolved


class HerdrClient:
    """Command-level access to a Herdr session, with everything narrowed to concrete types."""

    def __init__(
        self,
        *,
        herdr_bin: str = "herdr",
        broker: str = "direct",
        run: Runner | None = None,
        environ: Mapping[str, str] | None = None,
        sleep: Callable[[float], None] = time.sleep,
        pid_namespace: PidNamespaceView | None = None,
    ) -> None:
        self._bin = herdr_bin
        # Herdr reports process IDs in the server's PID namespace. ``None`` probes the
        # real server once, on first use; injected protocol fakes are local by default.
        self._pid_namespace = pid_namespace
        # Injected runners are protocol fakes and intentionally receive the literal configured
        # command.  Production calls pin the executable to one canonical absolute path before
        # invoking the public control interface.
        self._resolve_executable = run is None
        selected_runner = default_runner if run is None else run
        # Keeping the production runner as an identity sentinel lets tests replace the module's
        # default runner while still exercising absolute-path resolution.  The real default is
        # the only path that may invoke subprocess directly with the scrubbed environment below.
        self._production_runner = selected_runner is _PRODUCTION_RUNNER
        self._resolved_bin: str | None = None
        self._input_expect: bool | None = None
        if broker != "direct":
            raise ValueError("agentctl uses direct Herdr control; server setup is external")
        self._run: Runner = selected_runner
        self._environ = dict(os.environ if environ is None else environ)
        self._sleep = sleep

    @property
    def herdr_bin(self) -> str:
        """The Herdr executable configured, exactly as given (#3000).

        A printed command pins it beside the registry, so a copy cannot
        resolve the default binary and prove death against the wrong
        Herdr.
        """
        return self._bin

    # ---- plumbing ---------------------------------------------------------------------------

    def _executable(self) -> str:
        """Return one canonical executable without trusting the caller's PATH ordering.

        This removes the easy ``PATH=$PWD:$PATH`` escalation into ``systemd-run``. It is a safety
        rail, not a same-UID trust boundary: normal per-user installations are owner-writable, as
        documented in the user guide.
        """
        if not self._resolve_executable:
            return self._bin
        if self._resolved_bin is not None:
            return self._resolved_bin
        candidate = self._bin
        if os.path.sep not in candidate:
            home = self._account_home()
            fixed_candidates = (
                os.path.join("/usr/local/bin", candidate),
                os.path.join("/usr/bin", candidate),
                os.path.join(home, ".local", "bin", candidate),
                os.path.join(home, "bin", candidate),
                os.path.join(home, ".cargo", "bin", candidate),
            )
            candidate = next(
                (
                    path
                    for path in fixed_candidates
                    if os.path.isfile(path) and os.access(path, os.X_OK)
                ),
                "",
            )
            if not candidate:
                searched = ", ".join(fixed_candidates)
                raise HerdrUnavailable(
                    f"Herdr executable not found in fixed install locations: {searched}"
                )
        resolved = _validated_executable(candidate, "Herdr")
        self._resolved_bin = resolved
        return resolved

    @staticmethod
    def _account_home() -> str:
        """Read HOME from the account database, not caller-controlled environment text."""
        try:
            home = pwd.getpwuid(os.getuid()).pw_dir
        except (KeyError, OSError) as exc:
            raise HerdrUnavailable(
                f"cannot resolve the current account's home directory: {exc}"
            ) from exc
        if not home:
            raise HerdrUnavailable("the current account has no home directory")
        return home


    def _execute(
        self,
        command: Sequence[str],
        *,
        timeout: float = CONTROL_TIMEOUT_SECONDS,
    ) -> "subprocess.CompletedProcess[str]":
        """Invoke one control command; production calls discard caller HOME/PATH."""
        try:
            if not self._production_runner:
                return self._run(command)
            environ = dict(self._environ)
            environ.pop("PATH", None)
            environ["HOME"] = self._account_home()
            return _bounded_control_command(command, environ=environ, timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            raise HerdrUnavailable(
                f"Herdr control command timed out after {timeout:g} seconds"
            ) from exc
        except (OSError, ValueError) as exc:
            raise HerdrUnavailable(f"cannot invoke Herdr: {exc}") from exc


    def _invoke(
        self,
        args: Sequence[str],
        *,
        timeout: float = CONTROL_TIMEOUT_SECONDS,
    ) -> "subprocess.CompletedProcess[str]":
        command = [self._executable(), *args]
        try:
            return self._execute(command, timeout=timeout)
        except (
            OSError
        ) as exc:  # pragma: no cover - _execute already narrows production failures
            raise HerdrUnavailable(f"cannot invoke Herdr: {exc}") from exc

    def _call(self, args: Sequence[str], purpose: str) -> dict[str, object]:
        """Invoke a socket-API subcommand and return its ``result`` object."""
        completed = self._invoke(args)
        if completed.returncode != 0:
            detail = (
                completed.stderr or completed.stdout or ""
            ).strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"{purpose}: {detail}")
        try:
            document: object = json.loads(completed.stdout)
        except json.JSONDecodeError as exc:
            preview = completed.stdout.strip()[:200]
            raise HerdrUnavailable(
                f"{purpose}: herdr returned non-JSON output: {preview!r}"
            ) from exc
        try:
            envelope = as_mapping(document, purpose)
            result = envelope.get("result")
            if not isinstance(result, dict):
                raise HerdrUnavailable(
                    f"{purpose}: herdr response has no result object"
                )
            return as_mapping(result, purpose)
        except TypeError as exc:
            raise HerdrUnavailable(f"{purpose}: invalid Herdr response: {exc}") from exc

    # ---- server -----------------------------------------------------------------------------




    # ---- workspaces / tabs / panes ------------------------------------------------------------

    def workspace_id_for_label(self, label: str) -> str | None:
        """Resolve a workspace LABEL to its id, or ``None`` when no workspace carries that label."""
        result = self._call(["workspace", "list"], "workspace list")
        try:
            matches: list[str] = []
            for entry in as_sequence(result.get("workspaces"), "workspace list"):
                workspace = as_mapping(entry, "workspace list entry")
                if opt_str(workspace, "label") == label:
                    matches.append(
                        get_str(workspace, "workspace_id", "workspace list entry")
                    )
        except TypeError as exc:
            raise HerdrUnavailable(
                f"workspace list: invalid Herdr response: {exc}"
            ) from exc
        if len(matches) > 1:
            raise HerdrUnavailable(
                f"workspace label {label!r} is ambiguous across ids: {', '.join(matches)}"
            )
        return matches[0] if matches else None

    def create_workspace(
        self, *, label: str, cwd: str, environment: Sequence[str] = (),
    ) -> tuple[str, str, str]:
        """Create a workspace. Returns ``(workspace_id, root_tab_id, root_pane_id)``.

        Herdr gives a new workspace one default tab (labelled ``"1"``); the caller renames it rather
        than creating a second tab, so a freshly created workspace has exactly one tab.
        """
        arguments = ["workspace", "create", "--label", label, "--cwd", cwd]
        for entry in environment:
            arguments.extend(("--env", entry))
        arguments.append("--no-focus")
        result = self._call(
            arguments,
            f"workspace create {label!r}",
        )
        try:
            workspace = as_mapping(result.get("workspace"), "workspace create")
            tab = as_mapping(result.get("tab"), "workspace create")
            pane = as_mapping(result.get("root_pane"), "workspace create")
            return (
                get_str(workspace, "workspace_id", "workspace create"),
                get_str(tab, "tab_id", "workspace create"),
                get_str(pane, "pane_id", "workspace create"),
            )
        except TypeError as exc:
            raise HerdrUnavailable(
                f"workspace create: invalid Herdr response: {exc}"
            ) from exc

    def tab_id_for_label(self, workspace_id: str, label: str) -> str | None:
        """Resolve a tab LABEL within one workspace to its id, or ``None`` when absent."""
        result = self._call(["tab", "list", "--workspace", workspace_id], "tab list")
        try:
            matches: list[str] = []
            for entry in as_sequence(result.get("tabs"), "tab list"):
                tab = as_mapping(entry, "tab list entry")
                if opt_str(tab, "label") == label:
                    matches.append(get_str(tab, "tab_id", "tab list entry"))
        except TypeError as exc:
            raise HerdrUnavailable(f"tab list: invalid Herdr response: {exc}") from exc
        if len(matches) > 1:
            raise HerdrUnavailable(
                f"tab label {label!r} is ambiguous in workspace {workspace_id}: "
                f"{', '.join(matches)}"
            )
        return matches[0] if matches else None

    def create_tab(self, *, workspace_id: str, label: str, cwd: str) -> str:
        """Create a labelled tab in an existing workspace and return its id. Never steals focus."""
        result = self._call(
            [
                "tab",
                "create",
                "--workspace",
                workspace_id,
                "--label",
                label,
                "--cwd",
                cwd,
                "--no-focus",
            ],
            f"tab create {label!r}",
        )
        try:
            tab = as_mapping(result.get("tab", result), "tab create")
            return get_str(tab, "tab_id", "tab create")
        except TypeError as exc:
            raise HerdrUnavailable(
                f"tab create: invalid Herdr response: {exc}"
            ) from exc

    def rename_tab(self, tab_id: str, label: str) -> None:
        """Relabel an existing tab."""
        self._call(["tab", "rename", tab_id, label], f"tab rename {tab_id}")

    def create_tab_with_pane(
        self, *, workspace_id: str, label: str, cwd: str,
        environment: Sequence[str] = (),
    ) -> tuple[str, str]:
        """Return the tab and original pane from the same allocation response."""
        arguments = ["tab", "create", "--workspace", workspace_id,
            "--label", label, "--cwd", cwd]
        for entry in environment:
            arguments.extend(("--env", entry))
        arguments.append("--no-focus")
        result = self._call(arguments, f"tab create {label!r}")
        try:
            tab = as_mapping(result.get("tab"), "created tab")
            pane = as_mapping(result.get("root_pane"), "created root pane")
            tab_id = get_str(tab, "tab_id", "created tab")
            if get_str(pane, "tab_id", "created pane") != tab_id or get_str(pane, "workspace_id", "created pane") != workspace_id:
                raise HerdrUnavailable("created pane does not belong to the allocated tab/workspace")
            return tab_id, get_str(pane, "pane_id", "created pane")
        except TypeError as exc:
            raise HerdrUnavailable(f"tab create: invalid allocation identity: {exc}") from exc

    def close_tab(self, tab_id: str) -> None:
        """Close one explicitly owned tab, without closing its shared workspace."""
        self._call_ok(["tab", "close", tab_id], f"tab close {tab_id}")

    def enter_slot_sandbox(self, pane_id: str, command_line: str, *, timeout: float = 30.0) -> int:
        """Replace a fresh pane's shell with a slot-boxed shell; return its PID.

        ``command_line`` comes from the slot manager's ``shell-command`` and execs
        at every step, so the boxed interactive shell keeps the pane's shell PID.
        Readiness is proven from kernel state, not screen text: the pane's own
        shell PID is the sole foreground process, it is a shell again, and its
        cgroup is a slot slice.
        """
        if not 0 < timeout <= 300:
            raise ValueError("slot sandbox timeout must be between 0 and 300 seconds")
        self._call_ok(["pane", "run", pane_id, command_line], f"pane run wrkslots sandbox {pane_id}")
        deadline = time.monotonic() + timeout
        shells = {"bash", "zsh", "sh", "fish", "dash", "ksh"}
        while time.monotonic() < deadline:
            try:
                info = self.process_info(pane_id)
            except HerdrUnavailable:
                # A process mid-exec can briefly report no argv; retry.
                self._sleep(0.05)
                continue
            pids = {entry[0] for entry in info.foreground}
            names = {os.path.basename(entry[3]).lstrip("-") for entry in info.foreground}
            if pids == {info.shell_pid} and names & shells:
                try:
                    with open(f"/proc/{info.shell_pid}/cgroup", encoding="utf-8") as stream:
                        cgroup = stream.read()
                except OSError:
                    cgroup = ""
                if "wrkslots" in cgroup:
                    self._sleep(0.3)  # let the new shell draw its prompt
                    return info.shell_pid
            self._sleep(min(0.1, max(0.0, deadline - time.monotonic())))
        raise HerdrUnavailable(
            f"pane {pane_id} did not return to a wrkslots-boxed shell within {timeout:g}s; "
            "inspect the pane for the wrkslots error"
        )

    def prepare_launch_shell(self, pane_id: str, command_line: str, *, timeout: float = 30.0) -> None:
        """Type the registry's launch-environment line into a pane's interactive shell.

        Waits until that shell is alone in the foreground again, so the harness line
        that follows starts from a prompt whose environment already holds it.
        """
        if not 0 < timeout <= 300:
            raise ValueError("launch environment timeout must be between 0 and 300 seconds")
        self._call_ok(["pane", "run", pane_id, command_line], f"pane run launch environment {pane_id}")
        deadline = time.monotonic() + timeout
        shells = {"bash", "zsh", "sh", "fish", "dash", "ksh"}
        while time.monotonic() < deadline:
            try:
                info = self.process_info(pane_id)
            except HerdrUnavailable:
                self._sleep(0.05)
                continue
            pids = {entry[0] for entry in info.foreground}
            names = {os.path.basename(entry[3]).lstrip("-") for entry in info.foreground}
            if pids == {info.shell_pid} and names & shells:
                self._sleep(0.3)  # let the shell redraw its prompt
                return
            self._sleep(min(0.1, max(0.0, deadline - time.monotonic())))
        raise HerdrUnavailable(
            f"pane {pane_id} did not return to its shell prompt within {timeout:g}s after the "
            "launch environment line; inspect the pane"
        )

    def start_agent(
        self, name: str, kind: str, pane_id: str, arguments: Sequence[str] = (),
        *, timeout: float = 30.0,
    ) -> None:
        """Start a visible harness in an existing shell pane (Herdr 0.8 or newer).

        Herdr selects the canonical executable for ``kind``. Arguments are passed
        literally; no shell command or permission-bypass option is synthesized.
        A failed readiness barrier leaves the pane available for inspection.
        """
        if not 0 < timeout <= 300:
            raise ValueError("agent startup timeout must be between 0 and 300 seconds")
        initial: AgentPaneInfo | None = None
        if kind == "codex":
            try:
                initial = self.pane_info(pane_id)
            except HerdrUnavailable:
                # Ordinary native success remains independent of the extra fallback proof.
                pass
        completed = self._invoke(
            ["agent", "start", name, "--kind", kind, "--pane", pane_id,
             "--timeout", str(max(1, int(timeout * 1000))), "--", *arguments],
            timeout=timeout + CONTROL_TIMEOUT_SECONDS,
        )
        if completed.returncode != 0:
            if kind == "codex" and initial is not None and _is_codex_startup_timeout(completed):
                resumed = (arguments[1] if len(arguments) >= 2 and arguments[0] == "resume"
                           and not arguments[1].startswith("-") else None)
                if self._codex_ready_after_startup_timeout(
                    name, initial, resumed, grace=min(timeout, CODEX_STARTUP_GRACE_SECONDS),
                ):
                    return
            detail = (completed.stderr or completed.stdout).strip() or f"exit {completed.returncode}"
            if herdr_error_code(completed.stderr or "") == "timeout":
                raise HerdrUnavailable(
                    f"agent start {name!r}: {detail}; {self._startup_observation(name, kind, pane_id)}"
                )
            raise HerdrUnavailable(f"agent start {name!r}: {detail}")

    def _codex_ready_after_startup_timeout(
        self, name: str, initial: AgentPaneInfo, resumed: str | None = None,
        *, grace: float = 0.0,
    ) -> bool:
        """Prove a Codex launch ready after Herdr's exact startup timeout, looking again until
        ``grace`` seconds have passed: Codex can still be drawing its composer (a startup hook,
        a slow gateway) when Herdr gives up.

        Herdr waits for an idle prompt. A fresh harness can instead sit at an unknown status
        with an idle composer. A harness resuming ``resumed`` with an active goal starts
        working at once and is never idle: it is ready when Herdr reports Codex working, any
        native session Herdr reports is the resumed one, and the same pinned harness process
        stays the pane's only foreground process across the observation.
        """
        if initial.agent is not None or not initial.terminal_id or "\0" in initial.terminal_id:
            return False
        deadline = time.monotonic() + grace
        while True:
            try:
                if self._codex_ready_once_after_startup_timeout(name, initial, resumed):
                    return True
            except HerdrUnavailable:
                # A failed or unavailable proof does not erase the launch failure.
                pass
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            self._sleep(min(CODEX_STARTUP_POLL_SECONDS, remaining))

    def _codex_ready_once_after_startup_timeout(
        self, name: str, initial: AgentPaneInfo, resumed: str | None,
    ) -> bool:
        """One observation for :meth:`_codex_ready_after_startup_timeout`.

        Herdr 0.9.3 drops the name of an agent whose startup wait timed out, and never applies
        it later, though the harness keeps running in the pane and Herdr still reports it
        there. When ``name`` resolves to no agent at all, the pane is proved ready exactly as
        for a named agent, then its agent is given ``name`` and the name must resolve to the
        same pane and terminal before the final re-confirmation.
        """
        info = self.pane_info(initial.pane_id)
        if ((info.pane_id, info.workspace_id, info.cwd, info.tab_id, info.terminal_id)
                != (initial.pane_id, initial.workspace_id, initial.cwd, initial.tab_id, initial.terminal_id)):
            return False
        presentation = (info.pane_id, info.tab_id, info.terminal_id)
        named: AgentIdentity | None
        try:
            named = self.agent_identity(name)
        except HerdrUnavailable as exc:
            if herdr_error_code(str(exc)) != "agent_not_found":
                raise
            named = None
        if named is not None and (named.pane_id, named.tab_id, named.terminal_id) != presentation:
            return False
        identity = self.harness_identity(info.pane_id, "codex")
        if identity is None:
            return False
        working = (resumed is not None and info.agent == "codex" and info.status == "working"
                   and info.session_agent in (None, "codex")
                   and info.session_value in (None, resumed)
                   and (info.session_agent is None) == (info.session_value is None))
        if not working and not self.codex_idle_ready(info):
            return False
        if named is None:
            self.rename_agent(info.pane_id, name)
            named = self.agent_identity(name)
            if (named.pane_id, named.tab_id, named.terminal_id) != presentation:
                return False
        return (self.agent_identity(name) == named and self.pane_info(info.pane_id) == info
                and self.verify_harness_identity(info.pane_id, identity))

    def _startup_observation(self, name: str, kind: str, pane_id: str) -> str:
        """What a timed-out ``agent start`` left in its pane, for the error: Herdr's agent kind
        and status, its screen-rule verdict, whether ``name`` was applied, and the last screen
        rows. Claude Code's folder-trust dialog is named with its remedy (#3088
        claude-folder-trust-answer): Herdr owns this wait, so the timeout is the first look
        agentctl gets, and the quoted rows alone left a routine first launch reading as a
        stall. Each part is best effort; one Herdr cannot answer is reported as unavailable."""
        try:
            info = self.pane_info(pane_id)
            pane = f"Herdr reports agent {info.agent or 'none'} with status {info.status}"
        except HerdrUnavailable as exc:
            pane = f"pane {pane_id} unavailable ({exc})"
        try:
            completed = self._invoke(["agent", "explain", pane_id])
            verdict = (_explain_rule_summary(completed.stdout) if completed.returncode == 0
                       else "no screen-rule verdict")
        except HerdrUnavailable:
            verdict = "no screen-rule verdict"
        try:
            named = self.agent_identity(name)
            naming = (f"named {_quoted(name)}" if named.pane_id == pane_id
                      else f"the name {_quoted(name)} belongs to pane {named.pane_id}")
        except HerdrUnavailable as exc:
            naming = (f"the name {_quoted(name)} was not applied"
                      if herdr_error_code(str(exc)) == "agent_not_found"
                      else f"the name {_quoted(name)} could not be checked")
        trust = ""
        try:
            raw = self.read(pane_id, source="visible")
            if kind == "claude" and all(
                phrase in raw
                for phrase in (CLAUDE_TRUST_QUESTION, CLAUDE_TRUST_ACCEPT, CLAUDE_TRUST_REFUSE)
            ):
                trust = (
                    "Claude Code's folder-trust dialog is showing for the launch directory, "
                    "and agentctl does not trust a folder on its own; inspect it with "
                    f"`agentctl prompts {name}` and, when that recognises it, choose an "
                    f"option with `agentctl answer {name} --option N`, otherwise answer it "
                    "in the pane; no brief was delivered, so recover the record "
                    f"(`agentctl promote {name}` when its proofs hold) before sending one; "
                )
            screen = _startup_screen_evidence(raw) or "blank"
        except HerdrUnavailable:
            screen = "unreadable"
        return f"{trust}observed: {pane} ({verdict}); {naming}; screen: {screen}"

    def _harness_executable(self, kind: str) -> str:
        if not kind or not (
            kind[0].isascii() and kind[0].islower()
        ) or any(
            not (character.isascii() and (character.islower() or character.isdigit() or character == "-"))
            for character in kind
        ):
            raise HerdrUnavailable(
                "custom harness name must contain lowercase ASCII letters, digits, or hyphens"
            )
        # An operator may name any harness's fixed install location
        # with `AGENTCTL_<KIND>_BIN` (kind uppercased, `-` as `_`);
        # a root-slot relay launches harnesses itself, so it needs
        # the same override Herdr's custom-pane path has long had for
        # Muse.
        override_name = f"AGENTCTL_{kind.upper().replace('-', '_')}_BIN"
        configured = self._environ.get(override_name)
        if configured is not None:
            if not os.path.isabs(configured):
                raise HerdrUnavailable(f"{override_name} must be an absolute path")
            try:
                os.stat(configured)
            except OSError as error:
                raise HerdrUnavailable(
                    f"cannot inspect {kind} executable {configured}: {_os_error(error)}"
                ) from error
            resolved = os.path.realpath(configured)
            try:
                metadata = os.stat(resolved)
            except OSError as error:
                raise HerdrUnavailable(
                    f"cannot inspect {kind} executable {resolved}: {_os_error(error)}"
                ) from error
            if (
                not stat.S_ISREG(metadata.st_mode)
                or not metadata.st_mode & 0o111
                or metadata.st_mode & 0o022
            ):
                raise HerdrUnavailable(
                    f"refusing unsafe {kind} executable: {resolved}")
            return resolved
        # PATH decides next, as it already does for a headless
        # harness and for a bare Herdr name in the Rust edition
        # (#3402). A harness somebody installed with npm, volta or a
        # package manager lives wherever their shell finds it, and
        # ignoring that left agentctl launching a different binary
        # from the one the same shell would run -- or, in a clean
        # environment, reaching past an empty HOME to the host's real
        # harness. The fixed locations stay as the fallback, so a
        # timer or a unit whose PATH names nothing still resolves
        # exactly what it resolved before.
        home = self._environ.get("HOME")
        if home is not None and not os.path.isabs(home):
            home = None
        try:
            account: str | None = self._account_home()
        except HerdrUnavailable:
            account = None
        resolved_from = _resolve_harness_executable_from(
            kind,
            self._environ.get("PATH"),
            home,
            account,
            ("/usr/local/bin", "/usr/bin"),
        )
        if resolved_from is None:
            raise HerdrUnavailable(
                f"custom harness executable {_quoted(kind)} was not found on PATH or in fixed "
                f"install locations; install it on PATH or set {override_name}"
            )
        return resolved_from

    def preflight_launch(self, harness: str) -> None:
        """Whether this backend could launch `harness` at all, asked
        before a start writes anything (#3402).

        A Herdr executable that isn't there refuses by name, and so
        does a pane harness nothing resolves: Herdr starts its native
        kinds by name, so their binaries are its business, while a
        Muse pane is agentctl's to resolve and learning that nothing
        resolves it after the record and tab exist helps nobody. Only
        presence is proved, through the same resolver the launch
        itself uses. A server that isn't answering still fails the
        launch, and that record is worth keeping, because a tab may
        exist. An injected runner is a protocol fake, so it answers
        yes, as the Rust edition's test doubles do.
        """
        if not self._resolve_executable:
            return
        self._executable()
        if harness == "muse":
            self._harness_executable(harness)

    def pretrust_muse_hooks(
        self, environment: Sequence[str] = (), *, cwd: str | None = None,
        timeout: float = 20.0,
    ) -> MusePretrustReport:
        """Pre-trust Muse plugin hooks through `muse plugins approve` (#1972).

        Muse persists hook trust in its own settings store, keyed by
        stable capability id with the trusted definition hash; the
        supported writer is the `muse plugins` CLI, so agentctl never
        edits Muse's files. Each enabled plugin is inspected, and each
        hook Muse reports as `review_needed` or `modified` is approved
        by its exact stable id — never a blanket plugin approval, which
        would also trust skill invocation preapprovals — and counted
        only when Muse's answer confirms the inspected hash. Changed
        hooks therefore still prompt (and #1932's dialog answer remains
        the fallback). This never raises: every failure is reported and
        the caller launches anyway.
        """
        try:
            executable = self._harness_executable("muse")
        except HerdrUnavailable as exc:
            return MusePretrustReport(failures=(str(exc),))
        environ = dict(self._environ)
        overlaid: set[str] = set()
        for entry in environment:
            key, separator, value = entry.partition("=")
            if separator and key:
                environ[key] = value
                overlaid.add(key)
        if self._production_runner:
            if "HOME" not in overlaid:
                try:
                    environ["HOME"] = self._account_home()
                except HerdrUnavailable as exc:
                    return MusePretrustReport(failures=(str(exc),))

        deadline = time.monotonic() + timeout

        def run_muse(
            args: Sequence[str],
        ) -> tuple[dict[str, object] | None, str | None, bool]:
            """One muse call: (document, failure, timed out).

            The whole pass shares one deadline (`timeout` seconds), so a
            hung muse cannot stall a launch or a restore; the first
            timeout stops the pass.
            """
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None, f"pre-trust timed out after {timeout:g}s; stopping", True
            command = [executable, *args]
            try:
                if self._production_runner:
                    completed = _bounded_control_command(
                        command, environ=environ, timeout=remaining,
                        cwd=cwd, stdin=subprocess.DEVNULL,
                    )
                else:
                    completed = self._run(command)
            except subprocess.TimeoutExpired:
                return None, f"pre-trust timed out after {timeout:g}s; stopping", True
            except Exception as exc:  # noqa: BLE001 - reported, never raised
                return None, f"cannot invoke muse: {exc}", False
            if completed.returncode != 0:
                detail = (completed.stderr or completed.stdout or "").strip()
                return None, detail or f"exit {completed.returncode}", False
            try:
                document: object = json.loads(completed.stdout)
            except json.JSONDecodeError:
                return None, "muse returned non-JSON output", False
            if not isinstance(document, dict):
                return None, "muse returned a non-object document", False
            error = document.get("error")
            if isinstance(error, dict):
                message = error.get("message")
                return None, message if isinstance(message, str) else "muse error", False
            return cast(dict[str, object], document), None, False

        listed, failure, _timed_out = run_muse(("plugins", "list", "--json"))
        if failure is not None or listed is None:
            return MusePretrustReport(
                failures=(f"muse plugins list: {failure}",),
            )
        plugin_ids: list[str] = []
        plugins = listed.get("plugins")
        if isinstance(plugins, list):
            for entry in plugins:
                if not isinstance(entry, dict):
                    continue
                record = entry.get("record")
                # Fail closed: only a record that says enabled exactly
                # is inspected, and never under a flag-like id.
                if not isinstance(record, dict) or record.get("enabled") is not True:
                    continue
                plugin = entry.get("plugin")
                plugin_id = plugin.get("id") if isinstance(plugin, dict) else None
                if not isinstance(plugin_id, str) or not plugin_id:
                    plugin_id = record.get("id")
                if (
                    isinstance(plugin_id, str) and plugin_id
                    and not plugin_id.startswith("-")
                ):
                    plugin_ids.append(plugin_id)
        approved: list[MuseHookPretrust] = []
        failures: list[str] = []
        for plugin_id in plugin_ids:
            inspected, failure, timed_out = run_muse(
                ("plugins", "inspect", plugin_id, "--json"),
            )
            if failure is not None or inspected is None:
                failures.append(f"muse plugins inspect {plugin_id}: {failure}")
                if timed_out:
                    break
                continue
            for candidate in _muse_pretrust_candidates(inspected, plugin_id):
                answer, failure, timed_out = run_muse(
                    ("plugins", "approve", candidate.stable_id, "--json"),
                )
                if failure is not None or answer is None:
                    failures.append(
                        f"muse plugins approve {candidate.stable_id}: {failure}",
                    )
                    if timed_out:
                        return MusePretrustReport(tuple(approved), tuple(failures))
                    continue
                raw_capabilities = answer.get("runtime_capabilities")
                items = raw_capabilities if isinstance(raw_capabilities, list) else []
                confirmed = next(
                    (
                        item for item in items
                        if isinstance(item, dict)
                        and item.get("stable_id") == candidate.stable_id
                    ),
                    None,
                )
                verified = (
                    answer.get("decision") == "approve"
                    and confirmed is not None
                    and confirmed.get("enabled") is True
                    and confirmed.get("trusted_definition_hash") == candidate.definition_hash
                )
                if verified:
                    approved.append(candidate)
                else:
                    now_trusted = (
                        confirmed.get("trusted_definition_hash")
                        if confirmed is not None else None
                    )
                    failures.append(
                        f"muse plugins approve {candidate.stable_id}: Muse now "
                        f"trusts {now_trusted if isinstance(now_trusted, str) else 'nothing'}"
                        f", not the inspected {candidate.definition_hash}",
                    )
        return MusePretrustReport(tuple(approved), tuple(failures))

    def report_pane_agent(self, pane_id: str, kind: str, state: str) -> None:
        """Label one exact custom-harness pane without registering an agent name."""
        self._call_ok(
            [
                "pane", "report-agent", pane_id, "--source", "agentctl",
                "--agent", kind, "--state", state,
                "--message", "agentctl custom harness",
            ],
            f"report custom agent {pane_id}",
        )

    @staticmethod
    def _process_executable(pid: int) -> str | None:
        """Resolve the kernel-owned executable identity, not spoofable argv text."""
        try:
            return os.path.realpath(os.readlink(f"/proc/{pid}/exe"))
        except OSError:
            return None

    def process_liveness(
        self, expected: CustomProcessIdentity,
    ) -> Literal["alive", "dead", "unknown"]:
        """Inspect a recorded local process without confusing probe failure with death.

        Only a changed boot or process generation, or a positive kernel exit
        indication, establishes death. A live process with a different image
        remains unknown. This proof authorizes no input or signal on its own.
        """
        numbers = (expected.version, expected.pid, expected.starttime_ticks,
                   expected.executable_device, expected.executable_inode)
        if (not hasattr(os, "pidfd_open")
                or any(type(value) is not int for value in numbers)
                or expected.version != 1
                or not isinstance(expected.boot_id, str)
                or _BOOT_ID.fullmatch(expected.boot_id) is None
                or not 1 <= expected.pid <= _MAX_PROCESS_ID
                or any(not 1 <= value <= _MAX_U64 for value in numbers[2:])):
            return "unknown"
        try:
            boot = self._liveness_boot_identity()
            if boot != expected.boot_id:
                return "dead" if self._liveness_boot_identity() == boot else "unknown"
            descriptor: int | None = None
            for _attempt in range(4):
                try:
                    descriptor = os.pidfd_open(expected.pid)
                    break
                except InterruptedError:
                    continue
                except OSError as exc:
                    if exc.errno == errno.ESRCH:
                        return "dead" if self._liveness_boot_identity() == boot else "unknown"
                    return "unknown"
            if descriptor is None:
                return "unknown"
            try:
                return self._pinned_process_liveness(expected, descriptor, boot)
            finally:
                os.close(descriptor)
        except (OSError, UnicodeError, ValueError, TypeError):
            return "unknown"

    @staticmethod
    def _liveness_boot_identity() -> str:
        with open("/proc/sys/kernel/random/boot_id", encoding="ascii") as stream:
            value = stream.read(129)
        boot = value.strip()
        if not value or len(value) > 128 or _BOOT_ID.fullmatch(boot) is None:
            raise ValueError("invalid Linux boot identity")
        return boot

    @staticmethod
    def _liveness_process_stat(pid: int) -> ProcessStat:
        # A record that cannot be opened, reads back empty, or vanishes on
        # the re-read a torn record gets is a process that exited, not a
        # malformed live process (#1495); only a record that stays readable
        # and unparseable is an invalid generation.
        for attempt in range(10):
            try:
                with open(f"/proc/{pid}/stat", "rb") as stream:
                    value = stream.read(8193)
            except (FileNotFoundError, ProcessLookupError):
                raise _ProcessGoneError(pid) from None
            if not value:
                raise _ProcessGoneError(pid)
            parsed = parse_process_stat(value)
            if (
                len(value) <= 8192
                and parsed is not None
                and parsed.pid == pid
                and parsed.starttime >= 1
            ):
                return parsed
            if attempt < 9:
                time.sleep(0.05)
                continue
            try:
                with open(f"/proc/{pid}/stat", "rb") as stream:
                    value = stream.read(8193)
            except (FileNotFoundError, ProcessLookupError):
                raise _ProcessGoneError(pid) from None
            if not value:
                raise _ProcessGoneError(pid)
            parsed = parse_process_stat(value)
            if (
                len(value) <= 8192
                and parsed is not None
                and parsed.pid == pid
                and parsed.starttime >= 1
            ):
                return parsed
            raise ValueError("invalid Linux process generation")
        raise AssertionError("unreachable")

    @staticmethod
    def _liveness_executable_identity(pid: int) -> tuple[int, int]:
        metadata = os.stat(f"/proc/{pid}/exe")
        if (not stat.S_ISREG(metadata.st_mode)
                or not 1 <= metadata.st_dev <= _MAX_U64
                or not 1 <= metadata.st_ino <= _MAX_U64):
            raise ValueError("invalid Linux executable identity")
        return metadata.st_dev, metadata.st_ino

    @staticmethod
    def _pidfd_exited(descriptor: int) -> bool:
        poller = select.poll()
        poller.register(descriptor, select.POLLIN)
        for _attempt in range(4):
            try:
                events = poller.poll(0)
                break
            except InterruptedError:
                continue
        else:
            raise InterruptedError("pidfd inspection interrupted repeatedly")
        if not events:
            return False
        if (len(events) != 1 or events[0][0] != descriptor
                or not events[0][1] & select.POLLIN
                or events[0][1] & ~(select.POLLIN | select.POLLHUP)):
            raise ValueError("invalid pidfd exit indication")
        return True

    def _gone_process_liveness(
        self, descriptor: int, boot: str,
    ) -> Literal["alive", "dead", "unknown"]:
        """Verdict for a stat record that vanished mid-probe (#1495).

        Death still needs the kernel's own exit indication under a stable
        boot; a vanished record alone proves nothing.
        """
        try:
            stable_boot = self._liveness_boot_identity() == boot
            exited = self._pidfd_exited(descriptor)
        except (OSError, UnicodeError, ValueError):
            return "unknown"
        return "dead" if stable_boot and exited else "unknown"

    def _pinned_process_liveness(
        self, expected: CustomProcessIdentity, descriptor: int, boot: str,
    ) -> Literal["alive", "dead", "unknown"]:
        if self._pidfd_exited(descriptor):
            return "dead" if self._liveness_boot_identity() == boot else "unknown"
        try:
            first = self._liveness_process_stat(expected.pid)
        except _ProcessGoneError:
            return self._gone_process_liveness(descriptor, boot)
        dead_states = ("Z", "X", "x")
        if first.starttime != expected.starttime_ticks or first.state in dead_states:
            try:
                second = self._liveness_process_stat(expected.pid)
            except _ProcessGoneError:
                return self._gone_process_liveness(descriptor, boot)
            stable_boot = self._liveness_boot_identity() == boot
            self._pidfd_exited(descriptor)
            if (stable_boot and first.starttime == second.starttime
                    and (first.starttime != expected.starttime_ticks
                         or second.state in dead_states)):
                return "dead"
            return "unknown"
        image_before = self._liveness_executable_identity(expected.pid)
        try:
            second = self._liveness_process_stat(expected.pid)
        except _ProcessGoneError:
            return self._gone_process_liveness(descriptor, boot)
        image_after = self._liveness_executable_identity(expected.pid)
        stable_boot = self._liveness_boot_identity() == boot
        exited = self._pidfd_exited(descriptor)
        if not stable_boot or first.starttime != second.starttime or image_before != image_after:
            return "unknown"
        if exited:
            return "dead"
        if second.state in dead_states:
            return "unknown"
        return "alive" if image_before == (expected.executable_device, expected.executable_inode) else "unknown"

    @staticmethod
    def _process_identity(
        pid: int,
    ) -> tuple[CustomProcessIdentity, int, str] | None:
        """Read a coherent Linux process/image identity and kernel executable link."""
        if not hasattr(os, "pidfd_open"):
            return None
        descriptor: int | None = None
        for _attempt in range(4):
            try:
                descriptor = os.pidfd_open(pid)
                break
            except InterruptedError:
                continue
            except OSError:
                return None
        if descriptor is None:
            return None
        try:
            poller = select.poll()
            poller.register(descriptor, select.POLLIN)
            if poller.poll(0):
                return None

            def boot_identity() -> str | None:
                with open("/proc/sys/kernel/random/boot_id", encoding="ascii") as stream:
                    boot_data = stream.read(129)
                if not boot_data or len(boot_data) > 128:
                    return None
                boot_id = boot_data.strip()
                return boot_id if _BOOT_ID.fullmatch(boot_id) is not None else None

            def process_stat() -> tuple[int, int] | None:
                with open(f"/proc/{pid}/stat", "rb") as stream:
                    raw = stream.read(8193)
                if not raw or len(raw) > 8192:
                    return None
                parsed = parse_process_stat(raw)
                if (
                    parsed is None
                    or parsed.pid != pid
                    or parsed.state == "Z"
                    or parsed.pgrp < 1
                    or parsed.starttime < 1
                ):
                    return None
                return parsed.pgrp, parsed.starttime

            boot_before = boot_identity()
            first = process_stat()
            executable_link_before = os.readlink(f"/proc/{pid}/exe")
            executable_before = os.stat(f"/proc/{pid}/exe")
            second = process_stat()
            executable_after = os.stat(f"/proc/{pid}/exe")
            executable_link_after = os.readlink(f"/proc/{pid}/exe")
            boot_after = boot_identity()
            if poller.poll(0):
                return None
        except (OSError, UnicodeError, ValueError):
            return None
        finally:
            try:
                os.close(descriptor)
            except OSError as exc:
                raise HerdrUnavailable(
                    f"cannot close pidfd after process identity proof: {exc}"
                ) from exc
        if (boot_before is None or boot_before != boot_after
                or first is None or second is None or first != second
                or executable_link_before != executable_link_after
                or not stat.S_ISREG(executable_before.st_mode)
                or not stat.S_ISREG(executable_after.st_mode)
                or executable_before.st_dev <= 0 or executable_before.st_ino <= 0
                or executable_before.st_dev > _MAX_U64
                or executable_before.st_ino > _MAX_U64
                or (executable_before.st_dev, executable_before.st_ino)
                != (executable_after.st_dev, executable_after.st_ino)):
            return None
        return (
            CustomProcessIdentity(
                version=1, boot_id=boot_before, pid=pid,
                starttime_ticks=first[1], executable_device=executable_before.st_dev,
                executable_inode=executable_before.st_ino,
            ),
            first[0],
            executable_link_before,
        )

    def process_command_line(
        self, expected: CustomProcessIdentity,
    ) -> tuple[str, ...] | None:
        """Read the argument vector of one pinned process generation, or ``None``.

        The identity is proved before and after ``/proc/PID/cmdline`` is read, so the
        vector cannot belong to a reused process ID. Only the command line is read,
        never the environment. A vector that is not NUL-separated UTF-8 text, exceeds
        256 KiB, or has an empty program name is ``None``.
        """
        before = self._process_identity(expected.pid)
        if before is None or before[0] != expected:
            return None
        try:
            with open(f"/proc/{expected.pid}/cmdline", "rb") as stream:
                raw = stream.read(_MAX_COMMAND_LINE_BYTES + 1)
        except OSError:
            return None
        after = self._process_identity(expected.pid)
        if after is None or after[0] != expected or not raw or len(raw) > _MAX_COMMAND_LINE_BYTES:
            return None
        if raw.endswith(b"\0"):
            raw = raw[:-1]
        try:
            argv = tuple(item.decode("utf-8") for item in raw.split(b"\0"))
        except UnicodeDecodeError:
            return None
        if not argv or not argv[0] or any(not item for item in argv):
            return None
        return argv

    @staticmethod
    def _supported_shell_name(executable: str) -> bool:
        """Recognize the bounded shell roles supported by Herdr's default policy."""
        name = os.path.basename(executable)
        if name.endswith(" (deleted)"):
            name = name.removesuffix(" (deleted)")
        return name in _SUPPORTED_PANE_SHELLS

    def _supported_shell_identity(
        self, pid: int,
    ) -> tuple[CustomProcessIdentity, int, str] | None:
        """Return one coherent generation only when the kernel image is a known shell."""
        observed = self._process_identity(pid)
        if observed is None or not self._supported_shell_name(observed[2]):
            return None
        return observed

    @staticmethod
    def _process_has_no_descendants(pid: int, proc_root: str = "/proc") -> bool:
        """Boundedly prove that no task in this shell currently has a child.

        Inconclusive is ``False`` (fail safe, #1506): a record that stays
        readable but unparseable may be a live descendant mis-read, so it
        refuses the proof, while a vanished or empty record is a process
        that exited. This matches the Rust edition's
        ``process_has_no_descendants_in``.
        """
        task_root = os.path.join(proc_root, str(pid), "task")

        def proc_parents() -> dict[int, int] | None:
            try:
                entries = tuple(os.listdir(proc_root))
            except OSError:
                return None
            numeric = tuple(
                entry for entry in entries
                if entry.isascii() and entry.isdigit()
            )
            if len(numeric) > _MAX_PROC_ENTRIES:
                return None
            parents: dict[int, int] = {}
            for entry in numeric:
                try:
                    process = int(entry)
                    with open(os.path.join(proc_root, entry, "stat"), "rb") as stream:
                        raw = stream.read(8193)
                except (FileNotFoundError, ProcessLookupError):
                    # Vanished mid-scan: a process that exited (#1506,
                    # reusing the #1495 classification); it is no live
                    # descendant at this scan's end.
                    continue
                except (OSError, UnicodeError, ValueError):
                    return None
                if not raw:
                    continue
                parsed = parse_process_stat(raw)
                if parsed is None or parsed.pid != process or len(raw) > 8192:
                    return None
                parents[process] = parsed.ppid
            return parents

        def has_descendant(parents: dict[int, int]) -> bool:
            children: dict[int, list[int]] = {}
            for process, parent in parents.items():
                children.setdefault(parent, []).append(process)
            pending = list(children.get(pid, ()))
            seen: set[int] = set()
            while pending:
                process = pending.pop()
                if process in seen:
                    continue
                seen.add(process)
                pending.extend(children.get(process, ()))
            return bool(seen)

        def task_ids() -> tuple[str, ...] | None:
            try:
                names = tuple(sorted(os.listdir(task_root)))
            except OSError:
                return None
            if (not names or len(names) > _MAX_SHELL_TASKS
                    or any(not name.isascii() or not name.isdigit() for name in names)):
                return None
            return names

        before = task_ids()
        if before is None:
            return False
        children_supported = True
        try:
            for task in before:
                with open(
                    os.path.join(task_root, task, "children"),
                    encoding="ascii",
                ) as stream:
                    children = stream.read(_MAX_CHILDREN_BYTES + 1)
                if len(children) > _MAX_CHILDREN_BYTES or children.split():
                    return False
        except (FileNotFoundError, ProcessLookupError):
            children_supported = False
        except (OSError, UnicodeError):
            return False
        if children_supported:
            return task_ids() == before
        # Rely only on complete scans (every live record classified):
        # a scan that met a malformed record is discarded, and two
        # consecutive complete scans with no descendant, under a stable
        # task set, prove the shell idle (#1506).
        clean_scans = 0
        attempts = 0
        while clean_scans < 2 and attempts < 16:
            attempts += 1
            parents = proc_parents()
            if parents is None:
                clean_scans = 0
                continue
            if has_descendant(parents):
                return False
            clean_scans += 1
        return clean_scans >= 2 and task_ids() == before

    def _idle_shell_proof(self, info: ProcessInfo) -> PaneShellProof | None:
        if (info.foreground_pgid != info.shell_pid or len(info.foreground) != 1
                or info.foreground[0][0] != info.shell_pid):
            return None
        _pid, _name, _command, argv0, _reported = info.foreground[0]
        if not argv0:
            return None
        observed = self._supported_shell_identity(info.shell_pid)
        if observed is None or observed[1] != info.foreground_pgid:
            return None
        executable_path = os.path.realpath(observed[2])
        if executable_path != os.path.realpath(argv0):
            return None
        if not self._process_has_no_descendants(info.shell_pid):
            return None
        confirmed = self._supported_shell_identity(info.shell_pid)
        if confirmed != observed:
            return None
        return PaneShellProof(observed[0], executable_path)

    def pane_idle_shell_identity(self, pane_id: str) -> PaneShellProof | None:
        """Return one stable idle-shell proof, including absence of descendants."""
        before = self.process_info(pane_id)
        proof = self._idle_shell_proof(before)
        if proof is None:
            return None
        after = self.process_info(pane_id)
        if after != before or self._idle_shell_proof(after) != proof:
            return None
        return proof

    def _pane_process_identity(
        self, info: ProcessInfo, executable: str | None,
        expected: CustomProcessIdentity | None = None,
        launch_image: tuple[int, int] | None = None,
    ) -> CustomProcessIdentity | None:
        matches: list[CustomProcessIdentity] = []
        for pid, _process_name, _command, argv0, reported_executable in info.foreground:
            if expected is not None and pid != expected.pid:
                continue
            if expected is None and (
                executable is None or (argv0 and os.path.realpath(argv0) != executable)
                or (not argv0 and launch_image is None)
            ):
                continue
            observed_path = self._process_executable(pid)
            observed = self._process_identity(pid)
            if (observed is None and observed_path is None
                    and not self._production_runner and argv0
                    and reported_executable is not None):
                try:
                    metadata = os.stat(reported_executable)
                except OSError:
                    continue
                observed = (
                    CustomProcessIdentity(
                        version=1, boot_id="00000000-0000-0000-0000-000000000000",
                        pid=pid, starttime_ticks=pid,
                        executable_device=metadata.st_dev, executable_inode=metadata.st_ino,
                    ),
                    info.foreground_pgid,
                    reported_executable,
                )
            if observed is None:
                continue
            identity, process_group_id, _observed_executable = observed
            if process_group_id != info.foreground_pgid:
                continue
            if expected is not None:
                if identity == expected:
                    matches.append(identity)
                continue
            if launch_image is not None and (
                identity.executable_device, identity.executable_inode
            ) != launch_image:
                continue
            if launch_image is not None or observed_path == executable or (
                not self._production_runner and reported_executable is not None
                and os.path.realpath(reported_executable) == executable
            ):
                matches.append(identity)
        return matches[0] if len(matches) == 1 else None

    def verify_custom_harness(
        self, pane_id: str, kind: str,
        expected_identity: CustomProcessIdentity | None = None,
    ) -> None:
        """Require the recorded custom process or strict current-path identity."""
        executable = None if expected_identity is not None else self._harness_executable(kind)
        if self._pane_process_identity(
            self.process_info(pane_id), executable, expected_identity
        ) is None:
            raise HerdrUnavailable(
                f"custom harness {kind!r} is not the foreground process in pane {pane_id}"
            )

    def end_harness(self, identity: CustomProcessIdentity, timeout: float) -> bool:
        """SIGTERM the pinned process and every process under it, deepest first, and wait.

        A wrapper that only launches the real runtime (as Muse's does) would otherwise die
        alone and orphan it, so the runtime is asked first, and the pinned process once the
        runtime has gone or half the time has passed. Returns whether they all exited within
        ``timeout`` seconds. Nothing is signalled unless ``identity`` is still the live process.
        """
        def pinned_alive() -> bool:
            observed = self._process_identity(identity.pid)
            return observed is not None and observed[0] == identity

        def alive(pid: int) -> bool:
            try:
                os.kill(pid, 0)
            except OSError:
                return False
            return True

        def terminate(pid: int) -> None:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass

        if not pinned_alive():
            return False
        children = self._process_children_map()
        tree = [identity.pid]
        for parent in tree:
            tree.extend(child for child in children.get(parent, ()) if child not in tree)
        descendants = tree[1:]
        for pid in reversed(descendants):
            terminate(pid)
        start = time.monotonic()
        pinned_asked = not descendants
        if pinned_asked:
            terminate(identity.pid)
        while True:
            if not pinned_asked and (
                not any(alive(pid) for pid in descendants)
                or time.monotonic() - start >= timeout / 2
            ):
                if pinned_alive():
                    terminate(identity.pid)
                pinned_asked = True
            if not pinned_alive() and not any(alive(pid) for pid in descendants):
                return True
            if time.monotonic() - start >= timeout:
                return False
            time.sleep(0.1)

    def wait_harness_exit(
        self, identity: CustomProcessIdentity | None,
        sessions: Sequence[str], timeout: float,
    ) -> bool:
        """Wait for a closed pane's Claude Code to be gone (#3194).

        The pinned process, when one was pinned, and every writer of
        ``sessions`` (``_session_writers``, the rule a headless
        wrapper's own guard applies) must both clear. The answer is what
        the kernel proves: a pinned generation it cannot judge is never
        reported exited, though it does not hold the wait open on its own.
        Nothing is signalled, because the pane close already asked, and a
        writer elsewhere on the host may belong to someone else. The first
        probe runs at once, so a harness that exited promptly costs one
        scan, and the wait ends on the event rather than a sleep budget.
        """
        start = time.monotonic()
        while True:
            pinned = None if identity is None else self.process_liveness(identity)
            writers = [
                writer for session in sessions
                for writer in _session_writers(session)
            ]
            if (pinned != "alive" and not writers) or time.monotonic() - start >= timeout:
                return pinned in (None, "dead") and not writers
            time.sleep(min(0.2, max(0.0, timeout - (time.monotonic() - start))))

    def pane_is_idle_shell(self, pane_id: str) -> bool:
        """Prove the pane has returned to Herdr's original shell process group."""
        return self.pane_idle_shell_identity(pane_id) is not None

    def pane_shell_identity(self, pane_id: str) -> CustomProcessIdentity:
        """Capture the kernel identity of the shell process Herdr owns for one pane."""
        info = self.process_info(pane_id)
        observed = self._supported_shell_identity(info.shell_pid)
        if observed is None or observed[1] != info.shell_pid:
            raise HerdrUnavailable(
                f"cannot capture a supported identity-bound shell process for pane {pane_id}"
            )
        return observed[0]

    def pane_is_same_idle_shell(
        self, pane_id: str, expected: CustomProcessIdentity,
    ) -> bool:
        """Prove both idle-shell state and the exact shell generation captured earlier."""
        proof = self.pane_idle_shell_identity(pane_id)
        return proof is not None and proof.identity == expected

    @staticmethod
    def _process_cgroup(pid: int) -> str | None:
        try:
            with open(f"/proc/{pid}/cgroup", encoding="utf-8") as stream:
                return stream.read(4097)
        except OSError:
            return None

    @staticmethod
    def _process_children_map() -> dict[int, list[int]]:
        """Parent -> children for every visible process, from world-readable stat files.

        A root-owned process's own task directory is not readable by the user,
        so descendants of sudo are found through their parent links instead.
        """
        children: dict[int, list[int]] = {}
        try:
            entries = [entry for entry in os.listdir("/proc") if entry.isascii() and entry.isdigit()]
        except OSError:
            return children
        for entry in entries[:_MAX_PROC_ENTRIES]:
            try:
                with open(f"/proc/{entry}/stat", "rb") as stream:
                    raw = stream.read(8193)
            except OSError:
                continue
            parsed = parse_process_stat(raw)
            if parsed is not None and parsed.pid == int(entry):
                children.setdefault(parsed.ppid, []).append(parsed.pid)
        return children

    def relay_process(self, pane_id: str) -> CustomProcessIdentity | None:
        """Identify the program a slot's root relay runs in one pane, or None.

        Under root slot isolation the pane's shell PID execs into sudo, which
        keeps the terminal and runs the boxed program on a private pty behind
        a monitor process. The program is the first process below the pane's
        shell PID that belongs to this user and shares its wrkslots slot scope.
        The pane lives exactly as long as that chain, so a later generation in
        the same pane cannot be mistaken for this one.
        """
        info = self.process_info(pane_id)
        if (len(info.foreground) != 1 or info.foreground[0][0] != info.shell_pid
                or info.foreground_pgid != info.shell_pid
                or os.path.basename(info.foreground[0][3]) != "sudo"):
            return None
        scope = self._process_cgroup(info.shell_pid)
        if scope is None or "wrkslots" not in scope:
            return None
        tree = self._process_children_map()
        frontier, seen = [info.shell_pid], {info.shell_pid}
        for _depth in range(4):
            following: list[int] = []
            for parent in frontier:
                for child in sorted(tree.get(parent, ())):
                    if child in seen:
                        continue
                    seen.add(child)
                    try:
                        owner = os.stat(f"/proc/{child}").st_uid
                    except OSError:
                        continue
                    if owner == os.getuid() and self._process_cgroup(child) == scope:
                        observed = self._process_identity(child)
                        return None if observed is None else observed[0]
                    following.append(child)
            frontier = following
        return None

    def verify_relay_harness(self, pane_id: str, expected: CustomProcessIdentity | None) -> None:
        """Require the recorded program to still run behind this pane's root relay."""
        observed = self.relay_process(pane_id)
        if observed is None or expected is None or observed != expected:
            raise HerdrUnavailable(
                f"the recorded program is not running behind the slot relay in pane {pane_id}"
            )

    def explain_agent(self, pane_id: str) -> tuple[str | None, str]:
        """Herdr's screen-rule verdict for one pane: (agent kind, state).

        Herdr keeps a reported pane state as reported; its bundled screen rules
        are evaluated live only by ``agent explain``.
        """
        completed = self._invoke(["agent", "explain", pane_id])
        if completed.returncode != 0:
            detail = (completed.stderr or completed.stdout or "").strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"agent explain {pane_id}: {detail}")
        fields: dict[str, str] = {}
        for line in completed.stdout.splitlines():
            key, separator, value = line.partition(":")
            if (separator and key.strip() in ("agent", "state", "rule", "fallback_reason")
                    and key.strip() not in fields):
                fields[key.strip()] = value.strip()
        state = fields.get("state", "unknown")
        # A default for a known agent with no matching rule is not screen evidence.
        if (state not in ("idle", "working", "blocked", "done", "unknown")
                or fields.get("rule", "none") == "none" or "fallback_reason" in fields):
            state = "unknown"
        return fields.get("agent") or None, state

    @staticmethod
    def relay_screen_state(kind: str, herdr_state: str, screen: str) -> str:
        """The state of a harness behind a root slot relay.

        ``herdr_state`` is Herdr's live screen-rule verdict and ``screen`` the pane's visible
        rows read with their styling. Herdr's bundled Codex rules recognise only working and
        blocked screens: an idle Codex matches no rule, and ``agent explain`` reports
        ``unknown`` with ``fallback_reason: codex_state_ambiguous``. That ambiguity is settled
        from the screen, as for a native Codex pane: an empty idle composer is idle. Any other
        verdict is returned unchanged.
        """
        if kind == "codex" and herdr_state == "unknown" and codex_idle_composer(screen):
            return "idle"
        return herdr_state

    def answer_hooks_trust_dialog(
        self, pane_id: str, decision: str, *, deadline: float,
    ) -> int | None:
        """Answer Muse's plugin-hooks trust dialog in this exact pane (#1932).

        `decision` is the caller's policy: "decline" selects option 3
        ("Continue without trusting"), "trust" option 2 ("Trust all and
        continue"). The option is selected explicitly (Down, then Enter;
        Esc is never the answer). The screen is re-read and the strict
        dialog re-verified right before every keypress, so a stale or
        changed screen is never answered. Returns the hook count from
        the final re-read before Enter, or None when nothing was
        confirmed; the strict dialog always shows a count (#1949).
        """
        if decision not in ("decline", "trust"):
            raise ValueError(f"unknown hooks-trust decision {decision!r}")
        target = 2 if decision == "decline" else 1

        def fresh() -> tuple[int, int] | None:
            return _hooks_trust_block(self.read(pane_id, source="visible", lines=200))

        parsed = fresh()
        if parsed is None:
            return None
        selected = parsed[1]
        if selected > target:
            # The cursor sits past the policy's option; never guess a
            # wrap-around, and never confirm the wrong option.
            return None
        while selected < target:
            # Re-read and re-verify right before this key: a dialog that
            # changed or went away stops the answer with no further keys.
            parsed = fresh()
            if parsed is None:
                return None
            now_selected = parsed[1]
            if now_selected != selected:
                selected = now_selected
                if selected > target:
                    return None
                continue
            self.send_keys(pane_id, "Down")
            # Wait until the cursor visibly advances one option; a
            # dialog that leaves, jumps, or does not move before the
            # deadline ends the answer with no Enter.
            moved = False
            while time.monotonic() < deadline:
                parsed = fresh()
                if parsed is None:
                    return None
                if parsed[1] == selected + 1:
                    selected = parsed[1]
                    moved = True
                    break
                if parsed[1] != selected:
                    return None
                self._sleep(min(0.05, max(0.0, deadline - time.monotonic())))
            if not moved:
                return None
        # Re-read right before confirming: the cursor must sit exactly
        # on the policy's option in the dialog's own rows, and the
        # logged count is this final read's (#1949).
        parsed = fresh()
        if parsed is None or parsed[1] != target:
            return None
        self.send_keys(pane_id, "Enter")
        return parsed[0]

    def start_relay_agent(
        self, kind: str, pane_id: str, command_line: str, *, timeout: float = 30.0,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        hooks_trust: str | None = None,
        on_hooks_trust: Callable[[str, int], None] | None = None,
        on_hooks_trust_refused: Callable[[], None] | None = None,
    ) -> CustomProcessIdentity:
        """Run a slot-boxed harness behind a root relay in a fresh pane and prove it ready.

        Herdr cannot start an agent there (sudo, not a shell, is the pane's
        foreground process), so the boxed harness line is run directly, the
        relayed program is pinned, and readiness comes from Herdr's live screen
        rules, which Herdr applies once the pane is reported as ``kind``.
        """
        if not 0 < timeout <= 300:
            raise ValueError("agent startup timeout must be between 0 and 300 seconds")
        self._call_ok(["pane", "run", pane_id, command_line], f"pane run slot relay {kind!r}")
        deadline = time.monotonic() + timeout
        observed: CustomProcessIdentity | None = None
        while time.monotonic() < deadline and observed is None:
            try:
                observed = self.relay_process(pane_id)
            except HerdrUnavailable as exc:
                if "pane_not_found" in str(exc):
                    # The pane shell exec'd into the relay line, so an
                    # instantly failing boxed command takes the pane with
                    # it (#1583).
                    raise HerdrUnavailable(
                        f"the slot relay pane {pane_id} exited during startup; "
                        f"the boxed command likely failed instantly (check the wrkslots line for {kind!r})"
                    ) from exc
                observed = None
            if observed is None:
                self._sleep(min(0.1, max(0.0, deadline - time.monotonic())))
        if observed is None:
            raise HerdrUnavailable(
                f"no slot relay program appeared in pane {pane_id}; inspect the pane for the wrkslots error"
            )
        if on_observed is not None:
            on_observed(observed)
        # Herdr evaluates screen rules only for a pane it knows as an agent.
        self.report_pane_agent(pane_id, kind, "unknown")
        state = "unknown"
        hooks_answered = False
        hooks_refused_noted = False
        while time.monotonic() < deadline:
            # The program may exec while it starts; any relay program still running counts.
            if self.relay_process(pane_id) is None:
                raise HerdrUnavailable(
                    f"the slot relay program in pane {pane_id} exited during startup"
                )
            if relay_trust_prompt(self.read(pane_id, source="visible", lines=200)):
                raise HerdrUnavailable(
                    f"{kind} workspace trust prompt requires human attention; no input was submitted"
                )
            agent_kind, state = self.explain_agent(pane_id)
            screen = self.read_screen(pane_id)
            state = self.relay_screen_state(kind, state, screen)
            plain = self.read(pane_id, source="visible", lines=200)
            # The exact hooks-trust dialog in a pane this launch just
            # started is answered per policy (#1932); anything looser
            # only names the wait, as before (#1893).
            if kind == "muse" and hooks_trust is not None:
                if muse_hooks_trust_dialog(plain):
                    if not hooks_answered:
                        count = self.answer_hooks_trust_dialog(
                            pane_id, hooks_trust, deadline=deadline,
                        )
                        if count is not None:
                            hooks_answered = True
                            if on_hooks_trust is not None:
                                on_hooks_trust(hooks_trust, count)
                elif muse_hooks_trust_prompt(plain) and not hooks_refused_noted:
                    hooks_refused_noted = True
                    if on_hooks_trust_refused is not None:
                        on_hooks_trust_refused()
            if muse_hooks_trust_prompt(plain):
                state = "waiting: hooks trust"
            # Herdr's title rule can read idle before the harness has drawn
            # anything; the verified composer on screen is the ready signal.
            # Muse has no composer view; its verified editor proof serves
            # instead (#1583 muse relay readiness), on the plain screen.
            composer_ready = composer_view(kind, screen) is not None or (
                kind == "muse"
                and muse_verified_process_idle_composer(
                    self.read(pane_id, source="visible", lines=200)
                )
            )
            if agent_kind == kind and state == "idle" and composer_ready:
                break
            if agent_kind == kind and state == "blocked":
                raise HerdrUnavailable(
                    f"{kind} is waiting for human attention (for example a workspace trust prompt); "
                    "no input was submitted"
                )
            self._sleep(min(0.2, max(0.0, deadline - time.monotonic())))
        else:
            raise HerdrUnavailable(
                f"{kind} behind the slot relay did not reach an idle screen in pane {pane_id} "
                f"within {timeout:g}s (last state {state})"
            )
        # A relayed program may exec more than once while it starts; pin the
        # generation that reached the idle screen.
        settled = self.relay_process(pane_id)
        if settled is None:
            raise HerdrUnavailable(f"the slot relay program in pane {pane_id} exited during startup")
        if on_observed is not None and settled != observed:
            on_observed(settled)
        self.report_pane_agent(pane_id, kind, "idle")
        return settled

    def start_pane_agent(
        self, name: str, kind: str, pane_id: str, arguments: Sequence[str] = (),
        *, timeout: float = 30.0,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        boxed: bool = False,
        hooks_trust: str | None = None,
        on_hooks_trust: Callable[[str, int], None] | None = None,
        on_hooks_trust_refused: Callable[[], None] | None = None,
    ) -> CustomProcessIdentity:
        """Launch and verify a custom TUI through one exact Herdr pane.

        Unknown harness kinds cannot use Herdr's native ``agent start`` path.
        With `hooks_trust` set (Muse launches), the exact plugin-hooks
        trust dialog is answered per that policy (#1932); no other
        trust-prompt input is synthesized by this adapter.
        """
        del name
        if not 0 < timeout <= 300:
            raise ValueError("agent startup timeout must be between 0 and 300 seconds")
        executable = self._harness_executable(kind)
        if boxed and kind == "muse":
            # The launcher dies on seteuid inside a userns box (#1583); run the
            # runtime beside it. The box is the sandbox.
            runtime = boxed_runtime(executable)
            if runtime is None or not os.path.isfile(runtime):
                raise HerdrUnavailable(
                    f"boxed muse launch needs its runtime at {runtime}, beside the "
                    f"launcher {executable}; the slot box replaces the harness "
                    "sandbox, so no launcher fallback is safe"
                )
            executable = runtime
            arguments = boxed_arguments(arguments)
        try:
            descriptor = os.open(executable, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        except OSError as exc:
            raise HerdrUnavailable(f"cannot pin {kind} executable {executable}: {exc}") from exc
        try:
            metadata = os.fstat(descriptor)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o111 == 0
                    or metadata.st_mode & (stat.S_IWGRP | stat.S_IWOTH)
                    or metadata.st_dev <= 0 or metadata.st_ino <= 0
                    or metadata.st_dev > _MAX_U64 or metadata.st_ino > _MAX_U64):
                raise HerdrUnavailable(
                    f"refusing unsafe {kind} executable after opening: {executable}"
                )
            if os.pread(descriptor, 4, 0) != b"\x7fELF":
                raise HerdrUnavailable(
                    f"custom harness {kind!r} must be a native ELF executable"
                )
            launch_image = (metadata.st_dev, metadata.st_ino)
            self._call_ok(
                ["pane", "run", pane_id, shlex.join([executable, *arguments])],
                f"pane run {kind!r}",
            )
            deadline = time.monotonic() + timeout
            observed: CustomProcessIdentity | None = None
            last_failure: HerdrUnavailable | None = None
            while time.monotonic() < deadline:
                # A process mid-exec and a torn terminal-host snapshot
                # both yield one incoherent look (#3087
                # muse-identity-launch-failed, as enter_slot_sandbox
                # already assumes); only the bound ends the wait.
                try:
                    observed = self._pane_process_identity(
                        self.process_info(pane_id), executable,
                        launch_image=launch_image,
                    )
                    last_failure = None
                except HerdrUnavailable as exc:
                    observed, last_failure = None, exc
                if observed is not None:
                    break
                self._sleep(min(0.05, max(0.0, deadline - time.monotonic())))
            if observed is None:
                if last_failure is not None:
                    raise last_failure
                raise HerdrUnavailable(
                    f"custom harness {kind!r} was not the foreground process in pane {pane_id}"
                )
            if on_observed is not None:
                on_observed(observed)
        finally:
            os.close(descriptor)
        assert observed is not None
        ready = False
        hooks_waiting = False
        hooks_answered = False
        hooks_refused_noted = False
        last_failure = None

        def unsettled(exc: HerdrUnavailable) -> None:
            # One look that did not settle (#3087). A pinned process
            # the kernel proves dead is the exception: no later look
            # revives it, so that failure stands at once. Anything
            # else waits, and the bound reports this last look.
            nonlocal last_failure
            if self.process_liveness(observed) == "dead":
                raise exc
            last_failure = exc
            self._sleep(min(0.05, max(0.0, deadline - time.monotonic())))

        while time.monotonic() < deadline:
            try:
                self.verify_custom_harness(pane_id, kind, observed)
                screen = self.read(pane_id, source="visible", lines=200)
            except HerdrUnavailable as exc:
                unsettled(exc)
                continue
            if muse_trust_prompt(screen) and "--trust-workspace" not in arguments:
                raise HerdrUnavailable(
                    f"{kind} workspace trust prompt requires human attention; no input was submitted"
                )
            # The exact hooks-trust dialog in a pane this launch just
            # started is answered per policy (#1932): select the policy's
            # option, confirm, then keep waiting for the composer. A
            # looser match only names the wait, as before (#1893), and a
            # near-miss is reported once and never answered. The answer
            # re-reads the strict dialog before every key, so a failed
            # look inside it may simply be taken again (#3087).
            answered_now = False
            if kind == "muse" and hooks_trust is not None:
                if muse_hooks_trust_dialog(screen):
                    if not hooks_answered:
                        try:
                            count = self.answer_hooks_trust_dialog(
                                pane_id, hooks_trust, deadline=deadline,
                            )
                        except HerdrUnavailable as exc:
                            unsettled(exc)
                            continue
                        if count is not None:
                            hooks_answered = True
                            answered_now = True
                            if on_hooks_trust is not None:
                                on_hooks_trust(hooks_trust, count)
                elif muse_hooks_trust_prompt(screen) and not hooks_refused_noted:
                    hooks_refused_noted = True
                    if on_hooks_trust_refused is not None:
                        on_hooks_trust_refused()
            if answered_now:
                last_failure = None
                continue
            hooks_waiting = muse_hooks_trust_prompt(screen)
            # An arrow alone is also used by choice dialogs. Muse's idle screen couples its
            # composer marker with exactly one status footer, whatever its mode says.
            # The process generation is pinned and re-verified around every
            # read, so the headerless verified-process proof applies: a
            # resumed Muse scrolls its version header off screen (#946).
            last_failure = None
            ready = muse_verified_process_idle_composer(screen)
            if ready:
                try:
                    self.verify_custom_harness(pane_id, kind, observed)
                except HerdrUnavailable as exc:
                    ready = False
                    unsettled(exc)
                    continue
                break
            self._sleep(min(0.05, max(0.0, deadline - time.monotonic())))
        if not ready:
            if last_failure is not None:
                raise last_failure
            if hooks_waiting:
                raise HerdrUnavailable(
                    f"pane {pane_id} is waiting: hooks trust ({kind} plugin-hooks trust prompt "
                    "requires human attention; no input was submitted)"
                )
            raise HerdrUnavailable(
                f"custom harness {kind!r} did not reach a verified idle composer in pane {pane_id}"
            )
        while True:
            try:
                self.report_pane_agent(pane_id, kind, "idle")
                break
            except HerdrUnavailable as exc:
                if time.monotonic() >= deadline:
                    raise exc
                unsettled(exc)
        return observed

    def start_pane_agent_in_box(
        self, name: str, kind: str, pane_id: str, arguments: Sequence[str] = (),
        *, timeout: float = 30.0,
        on_observed: Callable[[CustomProcessIdentity], None] | None = None,
        hooks_trust: str | None = None,
        on_hooks_trust: Callable[[str, int], None] | None = None,
        on_hooks_trust_refused: Callable[[], None] | None = None,
    ) -> CustomProcessIdentity:
        """[`start_pane_agent`] inside a slot box (the box is the sandbox)."""
        return self.start_pane_agent(
            name, kind, pane_id, arguments,
            timeout=timeout, on_observed=on_observed, boxed=True,
            hooks_trust=hooks_trust, on_hooks_trust=on_hooks_trust,
            on_hooks_trust_refused=on_hooks_trust_refused,
        )

    def agent_prompt(
        self, pane_id: str, text: str, *, expect_terminal: str | None = None,
    ) -> None:
        """Submit text plus Enter through Herdr's native prompt primitive."""
        note_input_started()
        self._input_ok(
            ["agent", "prompt", pane_id, text], f"agent prompt {pane_id}", expect_terminal,
        )
        note_input_written("prompt")

    def agent_identity(self, name: str) -> AgentIdentity:
        """Resolve an exact live Herdr agent name to its pane, tab and terminal."""
        result = self._call(["agent", "get", name], f"agent get {name!r}")
        try:
            info = as_mapping(result.get("agent"), "agent get")
            if get_str(info, "name", "agent get") != name:
                raise HerdrUnavailable(f"agent get: returned a different agent name for {name!r}")
            return AgentIdentity(
                name=name,
                pane_id=get_str(info, "pane_id", "agent get"),
                tab_id=opt_str(info, "tab_id"),
                terminal_id=opt_str(info, "terminal_id"),
            )
        except TypeError as exc:
            raise HerdrUnavailable(f"agent get: invalid Herdr response: {exc}") from exc

    def rename_agent(self, pane_id: str, name: str) -> None:
        """Give the agent in one exact pane a new Herdr agent name."""
        self._call_ok(["agent", "rename", pane_id, name], f"agent rename {pane_id}")

    def agent_names(self) -> dict[str, str]:
        """Every named Herdr agent, mapped to its pane."""
        result = self._call(["agent", "list"], "agent list")
        names: dict[str, str] = {}
        try:
            for entry in as_sequence(result.get("agents"), "agent list"):
                item = as_mapping(entry, "agent list entry")
                name = opt_str(item, "name")
                if name is not None:
                    names[name] = get_str(item, "pane_id", "agent list entry")
        except TypeError as exc:
            raise HerdrUnavailable(f"agent list: invalid Herdr response: {exc}") from exc
        return names

    def tab_labels(self, workspace_id: str) -> dict[str, str]:
        """Every tab of one workspace, mapped to its label."""
        result = self._call(["tab", "list", "--workspace", workspace_id], "tab list")
        labels: dict[str, str] = {}
        try:
            for entry in as_sequence(result.get("tabs"), "tab list"):
                tab = as_mapping(entry, "tab list entry")
                labels[get_str(tab, "tab_id", "tab list entry")] = get_str(
                    tab, "label", "tab list entry"
                )
        except TypeError as exc:
            raise HerdrUnavailable(f"tab list: invalid Herdr response: {exc}") from exc
        return labels

    def tab_label(self, tab_id: str) -> str:
        """Return the label of one exact tab."""
        result = self._call(["tab", "get", tab_id], f"tab get {tab_id}")
        try:
            tab = as_mapping(result.get("tab"), "tab get")
            if get_str(tab, "tab_id", "tab get") != tab_id:
                raise HerdrUnavailable(f"tab get: returned a different tab for {tab_id!r}")
            return get_str(tab, "label", "tab get")
        except TypeError as exc:
            raise HerdrUnavailable(f"tab get: invalid Herdr response: {exc}") from exc

    def harness_identity(self, pane_id: str, kind: str) -> CustomProcessIdentity | None:
        """Pin the pane's harness process when it is the only foreground process.

        A foreground group with several processes (a launcher and the program it
        started, or the harness running a foreground child) is ambiguous: the pinned
        process could be a launcher that outlives the harness. ``None`` then, and when
        the kernel identity cannot be read coherently. ``kind`` is the expected harness.
        """
        del kind
        info = self.process_info(pane_id)
        if info.foreground_pgid == info.shell_pid or len(info.foreground) != 1:
            return None
        pid = info.foreground[0][0]
        observed = self._process_identity(pid)
        if observed is None or observed[1] != info.foreground_pgid:
            return None
        return observed[0]

    def verify_harness_identity(
        self, pane_id: str, expected: CustomProcessIdentity,
    ) -> bool:
        """Is the pinned harness process, the same kernel lifetime, still the pane's only
        foreground process? (An anchor pinned to a launcher therefore fails.)"""
        info = self.process_info(pane_id)
        if len(info.foreground) != 1:
            return False
        return self._pane_process_identity(info, None, expected) is not None

    def redraw_harness_process(self, identity: CustomProcessIdentity) -> None:
        """Force the pinned harness to repaint its whole frame, and give it a
        moment to do so: SIGWINCH works with no resize at all.

        The signal goes to the pinned process's whole process group, the
        way a terminal resize reaches a pane's foreground group, because
        the pin often names a launcher rather than the TUI under it.
        Muse's launcher doesn't catch SIGWINCH at all, so signalling the
        pinned pid alone repainted nothing on a live lane and the typing
        baseline read the surviving settings notice as a possible draft
        (#3412 agentctl-muse-settings-notice). A disposable Muse TUI
        settled the shapes: the group signal cleared cells an outside
        writer had damaged, while the same words pasted as a real draft
        stayed in the editor, wrapped inside its rules.

        Nothing is signalled unless the pin is still the live process
        generation it names, so a reused pid can't hand its group to this
        call, and a pin in the caller's own group refuses rather than
        repainting the caller and everything beside it. A typing baseline
        asks for this when the frame repair set a settings notice aside,
        because Muse repaints only changed cells and a paste into the
        damaged frame would leave notice remnants beside it.
        """
        observed = self._process_identity(identity.pid)
        if observed is None or observed[0] != identity:
            raise HerdrUnavailable(
                f"harness pid {identity.pid} is no longer the pinned process, "
                "so nothing was signalled to redraw it"
            )
        group = observed[1]
        if group <= 1 or group == os.getpgrp():
            raise HerdrUnavailable(
                f"harness pid {identity.pid} runs in process group {group}, which "
                "is agentctl's own process group or no group a redraw may signal"
            )
        try:
            os.killpg(group, signal.SIGWINCH)
        except OSError as exc:
            raise HerdrUnavailable(
                f"SIGWINCH to harness process group {group} "
                f"(pinned pid {identity.pid}) failed: {exc}"
            ) from exc
        time.sleep(0.3)

    def orphaned_harness_processes(
        self, pane_id: str, harness: str, pinned: CustomProcessIdentity,
    ) -> tuple[int, ...]:
        """Same-kind processes a dead pinned leader left in this pane (#1603).

        Empty unless the pinned generation is positively dead in this
        boot (a previous boot's group number names another job now)
        and the pane's shell and foreground stand through the scan.
        A pane that cannot be read, a foreign PID namespace included,
        proves nothing: this names a finding, never a failure.
        """
        try:
            if (self._liveness_boot_identity() != pinned.boot_id
                    or self.process_liveness(pinned) != "dead"):
                return ()
            info = self.process_info(pane_id)
            pids = _orphaned_harness_pids_in(
                "/proc", shell_pid=info.shell_pid,
                foreground_pgid=info.foreground_pgid,
                pinned_pid=pinned.pid, harness=harness)
            if not pids:
                return ()
            again = self.process_info(pane_id)
            if ((again.shell_pid, again.foreground_pgid)
                    != (info.shell_pid, info.foreground_pgid)
                    or self.process_liveness(pinned) != "dead"):
                return ()
            return pids
        except (HerdrUnavailable, OSError, UnicodeError, ValueError):
            return ()

    def codex_idle_ready(self, info: AgentPaneInfo) -> bool:
        """Prove unknown Codex readiness with one stable foreground generation.

        Reported idle/done states keep their existing readiness behavior. This
        additional proof never changes the reported status or authorizes input.
        """
        if (info.agent != "codex" or info.status != "unknown"
                or not info.terminal_id or "\0" in info.terminal_id
                or (info.session_agent is None) != (info.session_value is None)
                or (info.session_agent is not None and (
                    info.session_agent != "codex" or not info.session_value
                    or "\0" in info.session_value
                ))):
            return False
        identity = self.harness_identity(info.pane_id, "codex")
        if identity is None or not codex_idle_composer(self.read_screen(info.pane_id)):
            return False
        return (self.pane_info(info.pane_id) == info
                and self.verify_harness_identity(info.pane_id, identity))

    def agent_pane(self, name: str) -> str:
        """Resolve an exact live Herdr agent name, rejecting a stale pane occupant."""
        result = self._call(["agent", "get", name], f"agent get {name!r}")
        try:
            info = as_mapping(result.get("agent"), "agent get")
            if get_str(info, "name", "agent get") != name:
                raise HerdrUnavailable(f"agent get: returned a different agent name for {name!r}")
            return get_str(info, "pane_id", "agent get")
        except TypeError as exc:
            raise HerdrUnavailable(f"agent get: invalid Herdr response: {exc}") from exc

    def agent_entry(self, name: str) -> AgentEntry:
        """The recorded Herdr agent entry for ``name``, with restore counters (#2662).

        Unlike :meth:`agent_pane`, the counters are required: a Herdr that
        does not report them proves nothing here.
        """
        result = self._call(["agent", "get", name], f"agent get {name!r}")
        try:
            info = as_mapping(result.get("agent"), "agent get")
            if get_str(info, "name", "agent get") != name:
                raise HerdrUnavailable(f"agent get: returned a different agent name for {name!r}")
            return AgentEntry(
                pane_id=get_str(info, "pane_id", "agent get"),
                revision=get_int(info, "revision", "agent get"),
                state_change_seq=get_int(info, "state_change_seq", "agent get"),
            )
        except TypeError as exc:
            raise HerdrUnavailable(f"agent get: invalid Herdr response: {exc}") from exc

    def pane_process_missing(self, pane_id: str) -> bool:
        """Whether Herdr's process lookup positively answers ``pane_not_found`` (#2662)."""
        try:
            self._call(
                ["pane", "process-info", "--pane", pane_id],
                f"pane process-info {pane_id}",
            )
        except HerdrUnavailable as exc:
            return herdr_error_code(str(exc)) == "pane_not_found"
        except Exception:
            return False
        return False

    def agent_entry_gone(self, name: str, pane_id: str) -> bool:
        """Whether Herdr proves the named entry never restored (#2662)."""
        try:
            entry = self.agent_entry(name)
        except Exception:
            return False
        return (
            entry.pane_id == pane_id
            and entry.revision == 0
            and entry.state_change_seq == 0
            and self.pane_process_missing(pane_id)
        )

    def report_agent_session(self, name: str, pane_id: str, kind: str, session_id: str) -> None:
        """Publish an explicitly supplied native session identity on its named pane."""
        if self.agent_pane(name) != pane_id:
            raise HerdrUnavailable("cannot bind a session to a different named agent pane")
        self._call_ok(
            ["pane", "report-agent-session", pane_id, "--source", "herdr-agent",
             "--agent", kind, "--agent-session-id", session_id],
            "report managed agent session",
        )

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        """Every pane, optionally restricted to one workspace."""
        args = ["pane", "list"]
        if workspace_id is not None:
            args += ["--workspace", workspace_id]
        result = self._call(args, "pane list")
        out: list[Pane] = []
        try:
            for entry in as_sequence(result.get("panes"), "pane list"):
                pane = as_mapping(entry, "pane list entry")
                parsed = Pane(
                    pane_id=get_str(pane, "pane_id", "pane list entry"),
                    tab_id=get_str(pane, "tab_id", "pane list entry"),
                    workspace_id=get_str(pane, "workspace_id", "pane list entry"),
                )
                if workspace_id is not None and parsed.workspace_id != workspace_id:
                    raise HerdrUnavailable(
                        f"pane list: returned pane {parsed.pane_id!r} from workspace "
                        f"{parsed.workspace_id!r}, expected {workspace_id!r}"
                    )
                out.append(parsed)
        except TypeError as exc:
            raise HerdrUnavailable(f"pane list: invalid Herdr response: {exc}") from exc
        return tuple(out)

    def move_pane_to_new_tab(
        self, pane_id: str, *, workspace_id: str, tab_label: str,
    ) -> Pane:
        """Move one pane into a fresh labelled tab without stealing focus."""
        result = self._call(
            [
                "pane", "move", pane_id, "--new-tab", "--workspace",
                workspace_id, "--label", tab_label, "--no-focus",
            ],
            f"pane move {pane_id}",
        )
        try:
            moved = as_mapping(result.get("move_result"), "pane move")
            if moved.get("changed") is not True:
                raise HerdrUnavailable(
                    "pane move: Herdr reported that no move occurred"
                )
            if get_str(moved, "previous_pane_id", "pane move") != pane_id:
                raise HerdrUnavailable(
                    "pane move: previous pane identity did not match the request"
                )
            raw = as_mapping(moved.get("pane"), "pane move")
            pane = Pane(
                pane_id=get_str(raw, "pane_id", "pane move"),
                tab_id=get_str(raw, "tab_id", "pane move"),
                workspace_id=get_str(raw, "workspace_id", "pane move"),
            )
        except TypeError as exc:
            raise HerdrUnavailable(
                f"pane move: invalid Herdr response: {exc}"
            ) from exc
        if pane.workspace_id != workspace_id:
            raise HerdrUnavailable(
                f"pane move: returned workspace {pane.workspace_id!r}, "
                f"expected {workspace_id!r}"
            )
        return pane

    def pane_exists(self, pane_id: str) -> bool:
        """Is this pane id still live? Used to invalidate a cached id rather than trust it."""
        try:
            self._call(["pane", "get", pane_id], f"pane get {pane_id}")
        except HerdrUnavailable:
            return False
        return True

    def pid_namespace(self) -> PidNamespaceView:
        """Where the server's process IDs live, probed once per client.

        A server outside this PID namespace (for example, on the host while this
        manager runs in a container) reports numbers that name unrelated local
        processes; ``process_info`` then translates or refuses.
        """
        if self._pid_namespace is None:
            if not self._production_runner:
                self._pid_namespace = PidNamespaceView(foreign=False)
            else:
                try:
                    path = self.event_socket()
                except HerdrUnavailable:
                    return PidNamespaceView(foreign=False)
                self._pid_namespace = PidNamespaceView.probe(path)
        return self._pid_namespace

    def _translate(
        self, pane_id: str, raw: AgentPaneInfo,
        argvs: tuple[tuple[str, ...], ...] | None = None,
    ) -> Translation:
        """Map a foreign-namespace pane onto local processes, or raise ``TranslationRefused``."""
        view = self.pid_namespace()
        if argvs is None:
            argvs = self._reported_process_info(pane_id)[1]
        return translate(
            reported_foreground=argvs, session_agent=raw.session_agent,
            session_value=raw.session_value, container_id=view.container_id,
            table=view.table,
        )

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        """Return validated identity/readiness data for an interactive pane.

        For a pane translated out of a foreign PID namespace, ``cwd`` is the local
        foreground leader's working directory, and an undetected agent is reported as
        the native session's harness when that harness is the local foreground.
        """
        raw = self._raw_pane_info(pane_id)
        if not self.pid_namespace().foreign:
            return raw
        try:
            translation = self._translate(pane_id, raw)
        except TranslationRefused:
            return raw
        agent_kind = raw.agent
        harness_name = os.path.basename(
            (translation.harness_executable or "").removesuffix(" (deleted)")
        )
        if (agent_kind is None and raw.session_agent is not None
                and harness_name == raw.session_agent
                and any(entry[0] == translation.harness_pid
                        for entry in translation.foreground)):
            agent_kind = raw.session_agent
        return AgentPaneInfo(
            pane_id=raw.pane_id, workspace_id=raw.workspace_id,
            cwd=raw.cwd if translation.cwd is None else translation.cwd,
            agent=agent_kind, status=raw.status, session_agent=raw.session_agent,
            session_value=raw.session_value, terminal_id=raw.terminal_id,
            tab_id=raw.tab_id,
        )

    def _raw_pane_info(self, pane_id: str) -> AgentPaneInfo:
        """``pane get`` exactly as the server reported it."""
        result = self._call(["pane", "get", pane_id], f"pane get {pane_id}")
        try:
            pane = as_mapping(result.get("pane"), "pane get")
            returned = get_str(pane, "pane_id", "pane get")
            if returned != pane_id:
                raise HerdrUnavailable(
                    f"pane get: returned pane {returned!r}, expected {pane_id!r}"
                )
            session_raw = pane.get("agent_session")
            session_agent: str | None = None
            session_value: str | None = None
            if session_raw is not None:
                session = as_mapping(session_raw, "pane agent_session")
                session_agent = opt_str(session, "agent")
                session_value = opt_str(session, "value")
            return AgentPaneInfo(
                pane_id=returned,
                workspace_id=get_str(pane, "workspace_id", "pane get"),
                cwd=get_str(pane, "cwd", "pane get"),
                agent=opt_str(pane, "agent"),
                status=opt_str(pane, "agent_status") or "unknown",
                session_agent=session_agent,
                session_value=session_value,
                terminal_id=opt_str(pane, "terminal_id"),
                tab_id=opt_str(pane, "tab_id"),
            )
        except TypeError as exc:
            raise HerdrUnavailable(f"pane get: invalid Herdr response: {exc}") from exc

    def workspace_label(self, workspace_id: str) -> str:
        """Return the label for one exact workspace id."""
        result = self._call(["workspace", "get", workspace_id], "workspace get")
        try:
            workspace = as_mapping(result.get("workspace"), "workspace get")
            returned = get_str(workspace, "workspace_id", "workspace get")
            if returned != workspace_id:
                raise HerdrUnavailable(
                    f"workspace get: returned workspace {returned!r}, expected {workspace_id!r}"
                )
            return get_str(workspace, "label", "workspace get")
        except TypeError as exc:
            raise HerdrUnavailable(f"workspace get: invalid Herdr response: {exc}") from exc

    def working_wait_proves_printed(self) -> bool:
        """Whether this client's ``working`` wait proves on screen that the pane
        took the prompt. Herdr's lifecycle state alone proves nothing about it."""
        return False

    def wait_agent_status(self, pane_id: str, status: str, timeout_ms: int) -> None:
        """Wait for a native Herdr agent-state transition."""
        purpose = f"wait for pane {pane_id} status {status}"
        completed = self._invoke(
            ["agent", "wait", pane_id, "--until", status, "--timeout", str(timeout_ms)],
            timeout=max(CONTROL_TIMEOUT_SECONDS, timeout_ms / 1000.0 + 5.0),
        )
        if completed.returncode != 0:
            detail = (completed.stderr or completed.stdout or "").strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"{purpose}: {detail}")
        try:
            envelope = as_mapping(json.loads(completed.stdout), purpose)
            result = as_mapping(envelope.get("result"), purpose)
            data = as_mapping(result.get("agent"), purpose)
            returned_pane = get_str(data, "pane_id", purpose)
            returned_status = get_str(data, "agent_status", purpose)
        except (json.JSONDecodeError, TypeError) as exc:
            raise HerdrUnavailable(f"{purpose}: invalid Herdr event response: {exc}") from exc
        if returned_pane != pane_id or returned_status != status:
            raise HerdrUnavailable(
                f"{purpose}: event reported pane={returned_pane!r} status={returned_status!r}"
            )

    def event_socket(self) -> str:
        """Resolve the running server's event socket through Herdr's own discovery."""
        completed = self._invoke(["status", "server", "--json"])
        if completed.returncode:
            raise HerdrUnavailable("cannot discover the running Herdr server for output subscriptions")
        try:
            document = as_mapping(json.loads(completed.stdout), "Herdr server status")
            path = get_str(document, "socket", "Herdr server status")
            if document.get("running") is not True or document.get("compatible") is not True:
                raise HerdrUnavailable("output subscriptions require a running, compatible Herdr server")
            if not os.path.isabs(path) or "\0" in path:
                raise ValueError("event socket must be an absolute path")
            return path
        except (TypeError, ValueError) as exc:
            raise HerdrUnavailable(f"invalid Herdr server status: {exc}") from exc

    def foreground_session(self, pane_id: str, harness: str) -> str | None:
        """The session the pane's single foreground `harness` process resumes in
        its argv, when exactly one such process names exactly one (#947).
        """
        sessions: list[str] = []
        for entry in self.process_info(pane_id).foreground:
            cmdline = entry[2] if len(entry) > 2 else ""
            argv0 = entry[3] if len(entry) > 3 else ""
            name = os.path.basename(argv0).removesuffix(" (deleted)")
            if name != harness:
                continue
            argv = cmdline.split() if cmdline else ([argv0] if argv0 else [])
            value = _argv_session(harness, argv)
            if value is not None:
                sessions.append(value)
        return sessions[0] if len(sessions) == 1 else None

    def process_info(self, pane_id: str) -> ProcessInfo:
        """The pane's live shell pid and foreground process group — the readiness signal.

        Process IDs are always local. When the server is in another PID namespace the
        pane is translated (see ``agentctl.pidns``); a pane that cannot be translated
        raises ``HerdrUnavailable`` instead of returning numbers that name unrelated
        local processes.
        """
        reported, argvs = self._reported_process_info(pane_id)
        if not self.pid_namespace().foreign:
            return reported
        try:
            translation = self._translate(pane_id, self._raw_pane_info(pane_id), argvs)
        except TranslationRefused as exc:
            raise HerdrUnavailable(
                f"pane {pane_id} runs outside this PID namespace and cannot be mapped "
                f"onto local processes: {exc}"
            ) from exc
        return ProcessInfo(
            pane_id=pane_id, shell_pid=translation.shell_pid,
            foreground_pgid=translation.foreground_pgid,
            foreground=translation.foreground,
        )

    def _reported_process_info(
        self, pane_id: str,
    ) -> tuple[ProcessInfo, tuple[tuple[str, ...], ...]]:
        """``pane process-info`` in the server's namespace, with each foreground argv."""
        result = self._call(
            ["pane", "process-info", "--pane", pane_id], f"pane process-info {pane_id}"
        )
        try:
            info = as_mapping(result.get("process_info"), "pane process-info")
            foreground: list[tuple[int, str, str, str, str | None]] = []
            argvs: list[tuple[str, ...]] = []
            for entry in as_sequence(
                info.get("foreground_processes"), "foreground_processes"
            ):
                process = as_mapping(entry, "foreground process")
                raw_argv = process.get("argv")
                argv = () if raw_argv is None else as_sequence(raw_argv, "foreground process argv")
                if argv and (
                    any(not isinstance(argument, str) for argument in argv)
                    or not argv[0] or "\0" in str(argv[0])
                ):
                    raise TypeError("foreground process argv must have string entries and a nonempty NUL-free argv[0]")
                argvs.append(tuple(str(argument) for argument in argv))
                foreground.append(
                    (
                        _get_process_id(process, "pid", "foreground process"),
                        opt_str(process, "name") or "",
                        opt_str(process, "cmdline") or "",
                        str(argv[0]) if argv else "",
                        opt_str(process, "executable"),
                    )
                )
            parsed = ProcessInfo(
                pane_id=get_str(info, "pane_id", "pane process-info"),
                shell_pid=_get_process_id(info, "shell_pid", "pane process-info"),
                foreground_pgid=_get_process_id(
                    info, "foreground_process_group_id", "pane process-info"
                ),
                foreground=tuple(foreground),
            )
            if parsed.pane_id != pane_id:
                raise HerdrUnavailable(
                    f"pane process-info: returned pane {parsed.pane_id!r}, expected {pane_id!r}"
                )
            return parsed, tuple(argvs)
        except TypeError as exc:
            raise HerdrUnavailable(
                f"pane process-info: invalid Herdr response: {exc}"
            ) from exc

    def read(
        self,
        pane_id: str,
        *,
        source: str = "recent-unwrapped",
        lines: int | None = None,
    ) -> str:
        """Read the pane's rendered text. ANSI is stripped (no ``--raw``); Herdr 0.9.5 text reads strip trailing spaces, so row widths here are content widths, never the pane width.

        Note this returns PLAIN TEXT, not JSON: ``herdr pane read`` writes the terminal contents to
        stdout directly, which is why it does not go through :meth:`_call`.
        """
        args = ["pane", "read", pane_id, "--source", source]
        if lines is not None:
            args += ["--lines", str(lines)]
        completed = self._invoke(args)
        if completed.returncode != 0:
            detail = (completed.stderr or "").strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"pane read {pane_id}: {detail}")
        return completed.stdout

    def _call_ok(self, args: Sequence[str], purpose: str) -> None:
        """Invoke a subcommand that reports success only through its exit status.

        ``pane run`` and ``pane send-keys`` write NOTHING on success — they are input-injection
        calls, not queries — so requiring a JSON envelope here would fail every successful call.
        """
        completed = self._invoke(args)
        if completed.returncode != 0:
            detail = (
                completed.stderr or completed.stdout or ""
            ).strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"{purpose}: {detail}")


    def prompt_agent(
        self, pane_id: str, text: str, *, terminal: GuardedInput | None = None,
    ) -> SubmissionReceipt | None:
        """Submit one prompt, proving the submission from the screen when the harness allows it.

        For harnesses with a known composer layout the text is pasted into an
        empty composer, the harness's submission key is sent and repeated with
        bounded backoff while the text stays staged, and a receipt is returned
        only once the text has left the composer with corroborating screen
        evidence. ``PromptNotStaged`` means nothing was typed.

        Slash commands open harness menus and confirmation dialogs rather than
        submitting through the composer, and other harnesses have no composer
        model, so both use the native ``agent prompt`` primitive and return
        ``None``: the caller must then confirm submission some other way.

        ``terminal``, when given, performs every input effect, so a caller can
        verify the recipient immediately around each one.
        """
        try:
            harness = self.pane_info(pane_id).agent or ""
        except HerdrUnavailable as exc:
            raise PromptNotStaged(
                f"pane {pane_id}: harness lookup failed before typing: {exc}"
            ) from exc
        if harness in VERIFIED_HARNESSES and not text.lstrip().startswith("/"):
            return submit_verified(terminal or self, pane_id, harness, text, second_enter=True)
        if terminal is None:
            self.agent_prompt(pane_id, text)
        else:
            terminal.native_prompt(pane_id, text)
        return None

    def read_scrollback(self, pane_id: str) -> str:
        """Read recent scrollback without wrapping, to find text a prompt left there."""
        return self.read(pane_id, source="recent-unwrapped", lines=400)

    def read_screen(self, pane_id: str) -> str:
        """Read the visible rows with SGR styling retained for composer inspection."""
        args = [
            "pane", "read", pane_id, "--source", "visible",
            "--lines", str(SUBMISSION_SCREEN_LINES), "--format", "ansi",
        ]
        completed = self._invoke(args)
        if completed.returncode != 0:
            detail = (completed.stderr or "").strip() or f"exit {completed.returncode}"
            raise HerdrUnavailable(f"pane read {pane_id}: {detail}")
        return completed.stdout

    def input_expect_supported(self) -> bool:
        """Does the running server refuse input whose expected terminal does not match?

        Read once from the ``capabilities`` line of ``herdr status server``. The protocol
        number cannot answer this: a server without the capability ignores the field.
        """
        if self._input_expect is None:
            completed = self._invoke(["status", "server"])
            supported = False
            if completed.returncode == 0:
                for line in completed.stdout.splitlines():
                    key, _, value = line.partition(":")
                    if key.strip() == "capabilities":
                        supported = "input-expect" in value.replace(",", " ").split()
            self._input_expect = supported
        return self._input_expect

    def _input_ok(
        self, args: list[str], purpose: str, expect_terminal: str | None,
    ) -> None:
        if expect_terminal is not None:
            args[2:2] = ["--expect-terminal", expect_terminal]
        completed = self._invoke(args)
        if completed.returncode != 0:
            detail = (
                completed.stderr or completed.stdout or ""
            ).strip() or f"exit {completed.returncode}"
            if expect_terminal is not None and '"code":"expectation_failed"' in detail.replace(" ", ""):
                raise InputExpectationFailed(f"{purpose}: {detail}")
            raise HerdrUnavailable(f"{purpose}: {detail}")

    def send_text(
        self, pane_id: str, text: str, *, expect_terminal: str | None = None,
    ) -> None:
        """Insert literal text without synthesizing a submission keystroke.

        With ``expect_terminal`` the server writes nothing unless the pane still holds
        that terminal; refusal raises ``InputExpectationFailed``.
        """
        note_input_started()
        self._input_ok(
            ["pane", "send-text", pane_id, text], f"pane send-text {pane_id}", expect_terminal,
        )
        note_input_written("paste")

    def send_keys(
        self, pane_id: str, keys: str, *, expect_terminal: str | None = None,
    ) -> None:
        """Send named key presses (for example ``ctrl+u``) to a pane."""
        note_input_started()
        self._input_ok(
            ["pane", "send-keys", pane_id, keys], f"pane send-keys {pane_id}", expect_terminal,
        )
        note_input_written("key")

    def close_pane(self, pane_id: str) -> None:
        """Close one exact pane, preserving any other panes added to its tab."""
        self._call_ok(["pane", "close", pane_id], f"pane close {pane_id}")

    def focus_tab(self, tab_id: str) -> None:
        """Focus an exact tab, including headless presentations without a detected agent."""
        self._call_ok(["tab", "focus", tab_id], f"tab focus {tab_id}")

    def focus_pane(self, pane_id: str) -> None:
        """Focus an existing verified pane for direct human interaction."""
        self._call_ok(["agent", "focus", pane_id], f"agent focus {pane_id}")
