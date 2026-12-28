"""Named, long-lived interactive agents sharing a Herdr workspace.

Herdr owns the terminal and harness process; this module owns durable names,
launch intent, queue routing, output snapshots, and conservative tab teardown.
It never closes a workspace, silently restarts a conversation, or changes the
harness's permission settings. Coordinators and humans see the same terminal.
"""
from __future__ import annotations

import copy
import builtins
import fcntl
import hashlib
import ctypes
import errno
import json
import math
import os
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager, nullcontext
from dataclasses import asdict, dataclass, field, replace
from datetime import datetime
from pathlib import Path
from typing import NoReturn, TypeVar, cast

from agentctl import __version__, _chat_skill_links, agent, launch_spec, orientation, registry_layout
from agentctl.client import (
    AgentPaneInfo,
    CustomProcessIdentity,
    HerdrClient,
    Pane,
    PaneShellProof,
    boxed_arguments,
    herdr_error_code,
    muse_effort_word,
    muse_frame_needs_repair,
    muse_hooks_trust_prompt,
    muse_idle_composer,
    muse_screen_has_composer,
    muse_startup_metadata,
    muse_trust_prompt,
    muse_verified_process_composer,
    muse_verified_process_goal_paused,
    muse_verified_process_idle_composer,
    muse_verified_process_paste_in_composer,
    muse_verified_process_paste_is_exact_composer,
    muse_verified_process_prompt_transcript_count,
    muse_verified_process_turn_running,
    relay_trust_prompt,
)
from agentctl.errors import (
    AgentDeliveryError, AgentPending, AgentRefused, HerdrRunError, HerdrUnavailable, InputExpectationFailed,
    MisrouteRecovered, ProbableMisroute, RecipientChanged, RecoveryAction, _with_recovery,
    launch_failure_class,
)
from agentctl.profiles import (
    DIRECT_REPORT_TREE_WARNING_EXCESS,
    DIRECT_REPORT_WARNING_AT,
    blocking_question_warning,
    check_required_env,
    check_stored_override,
    check_strict_mcp_file,
    configuration_root,
    direct_report_cap,
    effective_environment,
    enforce_safety_arguments,
    hooks_trust_policy,
    load_profiles,
    no_mcp_arguments,
    reasoning_arguments,
    required_env_for_launch,
    strip_codex_mcp_disables,
    strip_mcp_config,
    with_strict_mcp,
    raw_resume_selector,
    validate_structured_harness_argument_conflicts,
    LaunchEnv,
    launch_env_for_registry,
    workspace_for_registry,
    wrkslots_for_registry,
    _serde_json,
)
from agentctl.prompt_time import _civil_from_days
from agentctl.submission import (
    HELD_PROMPT_EVIDENCE, PromptNotStaged, SubmissionReceipt, _compact, _fingerprint_shows,
    _input_occurrences, _readback_form, _readback_head, _readback_mid, _readback_tail,
    _shows_outside_tool_output, composer_view, followup_requested, submit_verified,
    withdraw_requested,
)

_T = TypeVar("_T")

# How many agents one `list` probes at once, and how long one probe may
# run before its row reports the timeout (#2573 agentctl-list-fast; the
# Rust edition uses the same bounds and builds the same timeout string).
LIST_PROBE_WORKERS = 8
LIST_PROBE_TIMEOUT = 15.0


probe_timeout_message = agent.probe_timeout_message

_MARKER = re.compile(r"sha256:[0-9a-f]{12}\Z")
_TOKEN_SHAPE = re.compile(r"[a-z0-9-]{1,80}\Z")


def printed_herdr_bin(herdr_bin: str) -> str:
    """The Herdr an exact printed command pins (#3000).

    A caller who typed `-C` is still standing where they typed it, so a
    relative path with a directory in it names a different program
    there, or none, and an `agent_not_found` from the wrong Herdr is
    how a possibly live lane gets archived. The path goes absolute
    against the directory the command runs in, which is the same
    lexical reading this edition opened it with. A bare name stays a
    PATH lookup, because turning it into a path here would name a
    different program altogether.
    """
    if os.sep not in herdr_bin:
        return herdr_bin
    try:
        return os.path.abspath(herdr_bin)
    except OSError:
        return herdr_bin  # a deleted working directory decides nothing


def token_marker(token: str) -> str:
    """Non-reversible marker for a record token in printed output (#2743)."""
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()[:12]


def token_matches(expected: str, actual: str) -> bool:
    """Whether an expected-token argument names ``actual``: raw, or marker form."""
    if _MARKER.fullmatch(expected):
        return token_marker(actual) == expected
    return expected == actual


def display_token_shapes(name: str) -> str:
    """A directory or file name as it may be shown: token-shaped segments become markers."""
    return agent.display_token_shapes(name)


def token_display(value: str) -> str:
    """How a token value may be shown: its marker, or itself when already one."""
    return value if _MARKER.fullmatch(value) else token_marker(value)


def _masked_journal_filename(file: bytes) -> str:
    """One token-bearing filename, from its bytes (#3492).

    A known ending stays when something precedes it, and
    everything before it -- or the whole name, when no known
    ending does -- becomes that byte string's marker. Bytes rather
    than text, because a non-UTF-8 stray isn't a name a shape scan
    or a lossy display can be trusted with, and ``Path.suffix``
    would print whatever follows the last dot. Rust's
    ``shown_custody_path`` runs this rule.
    """
    token, suffix = file, b""
    for known in (b".unrestored.json", b".json"):
        if file.endswith(known) and len(file) > len(known):
            token, suffix = file[:-len(known)], known
            break
    try:
        shown = token_display(token.decode("utf-8"))
    except UnicodeDecodeError:
        shown = "sha256:" + hashlib.sha256(token).hexdigest()[:12]
    return shown + suffix.decode("ascii")


def expected_token_shape(value: str) -> bool:
    """Whether an expected-token argument is a raw token or the marker form."""
    return bool(_MARKER.fullmatch(value) or _TOKEN_SHAPE.fullmatch(value))


_ID_KEYS = frozenset({"message_id", "session", "session_id", "request_id", "goal_message_id"})


def _normalized_key(key: str) -> str:
    return "".join(c.lower() for c in key if c.isascii() and c.isalnum())


def _loader_valid(value: str) -> bool:
    return (bool(value) and len(value) <= 80 and not value.startswith("sha256:")
            and all(c in "abcdefghijklmnopqrstuvwxyz0123456789-" for c in value))


def _is_token_key(key: str) -> bool:
    return _normalized_key(key).endswith("token")


def _is_token_list_key(key: str) -> bool:
    return _normalized_key(key).endswith("tokens")


_STORED_ERROR_KEYS = frozenset({"error", "detail", "message", "delivery_error", "last_error", "reason", "warning", "startup_warning"})


def _collect_tokens(value: object, parent: str, tokens: list[str], ids: list[str]) -> None:
    # Classification is by meaning, not by an enumerated key list
    # (#2743 r6): a key ending in token holds a token, one ending in
    # tokens a token list, a revive chain list holds generation
    # tokens, and any other key naming a token holds one when its
    # value has the loader-valid token charset. The takeover nonce
    # is a token value like any other: nothing needs it printed.
    if isinstance(value, dict):
        for key, item in value.items():
            if _is_token_key(key):
                # A value already in marker form (#2874 recipient stamps, receipts)
                # is public by construction: collecting it as a token would mark
                # the marker itself and break idempotence.
                if isinstance(item, str) and item and not _MARKER.fullmatch(item):
                    tokens.append(item)
            elif _is_token_list_key(key) and isinstance(item, list):
                tokens.extend(
                    v for v in item if isinstance(v, str) and not _MARKER.fullmatch(v))
            elif key == "chain" and isinstance(item, list):
                tokens.extend(v for v in item if isinstance(v, str) and _loader_valid(v))
            elif "token" in _normalized_key(key):
                if isinstance(item, str) and _loader_valid(item):
                    tokens.append(item)
                if isinstance(item, list):
                    tokens.extend(v for v in item if isinstance(v, str) and _loader_valid(v))
            if key in _ID_KEYS and isinstance(item, str) and len(item) >= 8:
                ids.append(item)
            _collect_tokens(item, key, tokens, ids)
    elif isinstance(value, list):
        for item in value:
            _collect_tokens(item, parent, tokens, ids)


def _replace_known(text: str, token: str) -> str:
    """Replace boundary-delimited occurrences of a known token (#2743 r7).

    Whatever its length: a short generation like 200-2 is a token
    when the document carries it. Boundaries keep substring
    collisions (x200-2) readable.
    """
    if not token or token not in text:
        return text
    out = ""
    rest = text
    while True:
        at = rest.find(token)
        if at < 0:
            return out + rest
        before = rest[at - 1] if at > 0 else ""
        after = rest[at + len(token)] if at + len(token) < len(rest) else ""
        out += rest[:at]
        # '-' delimits (worker-<token> replaces); alphanumerics do not.
        if (not before or before not in "abcdefghijklmnopqrstuvwxyz0123456789") and (not after or after not in "abcdefghijklmnopqrstuvwxyz0123456789"):
            out += token_marker(token)
        else:
            out += token
        rest = rest[at + len(token):]


def _scrub_string(text: str, tokens: list[str], name: object) -> str:
    out = text
    for token in tokens:
        out = _replace_known(out, token)
    # An archive component NAME-<token> in archive context (a path
    # through archive/, a registry-relative archive/ row, or an
    # "archived as" evidence entry): the segment after the agent's
    # own name is a token by construction and masks regardless of
    # shape, except NAME-stale-<record sha256>, which holds a digest.
    if isinstance(name, str) and name:
        prefix = name + "-"
        rebuilt = ""
        rest = out
        while True:
            at = rest.find(prefix)
            if at < 0:
                rebuilt += rest
                break
            before = rest[:at]
            after = rest[at + len(prefix):]
            end_match = re.search(r"[\s/\)\]\"']", after)
            token_len = end_match.start() if end_match else len(after)
            candidate = after[:token_len]
            archive_context = (before == "archive/" or before.endswith("/archive/")
                               or before.endswith("archived as "))
            stale_digest = (candidate.startswith("stale-")
                            and len(candidate) == len("stale-") + 64
                            and all(c in "0123456789abcdef" for c in candidate[len("stale-"):]))
            token, suffix = (candidate[:-len("-adopt-failed")], "-adopt-failed") if candidate.endswith("-adopt-failed") else (candidate, "")
            if archive_context and not stale_digest and token and not token.startswith("sha256:"):
                rebuilt += before + prefix + token_marker(token) + suffix
                rest = after[token_len:]
            else:
                rebuilt += before + prefix
                rest = after
        out = rebuilt
    # Token-bearing path contexts anywhere in the string (stored
    # error text naming .revives/<token>/new, journal paths, and the
    # like) mask fail-closed through the shared scan.
    if any(needle in out for needle in (".revives/", ".renames/", ".abandoned/", "archive/", "archived as ")):
        out = display_token_shapes(out)
    return out


def redact_token_values(value: object) -> object:
    """Copy a printed result with every record-token value replaced by its marker."""
    tokens: list[str] = []
    ids: list[str] = []
    _collect_tokens(value, "", tokens, ids)
    unique = sorted(set(tokens), key=lambda t: (-len(t), t))
    unique_ids = sorted(set(ids), key=lambda t: (-len(t), t))

    def shape_scanned(scrubbed: str) -> str:
        # Prose can embed a token value, so the shared scan masks
        # token-shaped runs there. Identifier values from the same
        # document stay exact: a message id is not a token, whatever
        # its shape.
        protected = scrubbed
        for index, identifier in enumerate(unique_ids):
            protected = protected.replace(identifier, f"\ue000{index}\ue001")
        scanned = display_token_shapes(protected)
        for index, identifier in enumerate(unique_ids):
            scanned = scanned.replace(f"\ue000{index}\ue001", identifier)
        return scanned

    def walk(item: object, parent: str, name: object) -> object:
        if isinstance(item, dict):
            own = item.get("name") if isinstance(item.get("name"), str) else (
                item.get("agent") if isinstance(item.get("agent"), str) else name)
            out: dict[str, object] = {}
            for key, sub in item.items():
                if _is_token_key(key) and isinstance(sub, str) and sub:
                    # token_display, never token_marker: a value already in
                    # marker form (a printed recipient_token stamp) stays itself,
                    # so redaction is idempotent and the printed marker still
                    # matches its token (#2874 G2).
                    out[key] = token_display(sub)
                elif (_is_token_list_key(key) or key == "chain" or "token" in _normalized_key(key)) and isinstance(sub, list):
                    out[key] = [
                        token_display(v) if isinstance(v, str) and (_is_token_list_key(key) or _loader_valid(v))
                        else walk(v, key, own)
                        for v in sub
                    ]
                elif "token" in _normalized_key(key) and isinstance(sub, str) and _loader_valid(sub):
                    out[key] = token_display(sub)
                elif key == "archive" and isinstance(sub, str):
                    out[key] = _redact_archive(_scrub_string(sub, unique, own), own, unique)
                elif (key == "text" and isinstance(sub, str)
                      and item.get("schema") == "agentctl-read/v1"):
                    # A read document carries no token key for the
                    # collector to learn from, and plain terminal text
                    # is exactly where a token sits in prose. Only this
                    # document's text is shape-scanned: an MCP result
                    # carries a whole rendered document under `text`,
                    # and a message id inside it isn't a token.
                    out[key] = shape_scanned(_scrub_string(sub, unique, own))
                else:
                    out[key] = walk(sub, key, own)
            return out
        if isinstance(item, list):
            return [walk(sub, parent, name) for sub in item]
        if isinstance(item, str) and parent not in _ID_KEYS:
            scrubbed = _scrub_string(item, unique, name)
            return shape_scanned(scrubbed) if parent in _STORED_ERROR_KEYS else scrubbed
        return item

    return walk(value, "", None)


def _redact_archive(path: str, name: object = None, tokens: list[str] | None = None) -> str:
    # Archive directories are named NAME-<token>: with the result's own
    # name known, the segment after it is a token by construction and
    # masks regardless of shape (a NAME-stale-<digest> segment holds
    # no token and stays readable).
    directory, sep, base = path.rpartition("/")
    if isinstance(name, str) and name and base.startswith(name + "-"):
        token = base[len(name) + 1:]
        stale_digest = (token.startswith("stale-") and len(token) == len("stale-") + 64
                        and all(c in "0123456789abcdef" for c in token[len("stale-"):]))
        token_part, suffix = (token[:-len("-adopt-failed")], "-adopt-failed") if token.endswith("-adopt-failed") else (token, "")
        if token_part and not stale_digest and not token_part.startswith("sha256:"):
            return directory + sep + name + "-" + token_marker(token_part) + suffix
        return path
    return display_token_shapes(path)


_NAME = re.compile(r"[a-z][a-z0-9-]{0,31}\Z")
_JOURNAL_ID = re.compile(r"[0-9a-f]{32}\Z")
#: Earlier names one record keeps; rename refuses rather than exceed it.
_MAX_NAME_HISTORY = 256
#: Names evicted from the history that a record still remembers for liveness lookups.
_MAX_FORMER_NAMES = 4096
#: The harness pinning rule: the harness must be the pane's only foreground process.
#: Anchors written under an earlier rule (none, or a launcher-capable one) do not count.
ANCHOR_RULE = 2
#: Seconds ``stop`` waits for a Muse runtime it asked to exit before closing its pane.
_HARNESS_END_GRACE = 10.0
#: Seconds ``stop`` waits, after closing a Claude Code pane, for the pinned
#: harness and every writer of its session to exit (#3194
#: headless-session-writers), as the Rust edition's ``CLAUDE_EXIT_WAIT``.
#: The native process runs in its own systemd scope and catches the hangup
#: the pane close sends, so an idle TUI doing graceful cleanup held its
#: session well past twenty seconds in the incident this fixes.
_CLAUDE_EXIT_WAIT = 60.0
_KIND = re.compile(r"[a-z][a-z0-9-]{0,63}\Z")
_ENVIRONMENT_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")
_BRACKETED_PASTE_START = "\x1b[200~"
_BRACKETED_PASTE_END = "\x1b[201~"
_MAX_U64 = (1 << 64) - 1
_MAX_AGENT_RECORD_BYTES = 1 << 20
_MAX_SNAPSHOT_BYTES = 16 << 20
_SHA256 = re.compile(r"[0-9a-f]{64}\Z")
_NESTED_SESSION_SCHEMAS = frozenset({
    "agentctl-session/v2", "agentctl-session/v3",
})
_NESTED_LAUNCH_SCHEMAS = frozenset({
    "agentctl-launch/v1", "agentctl-launch/v2",
})


#: Herdr error codes for a target that no longer exists, as doctor reports them.
_MISSING_TARGETS = {
    "workspace_not_found": "workspace-missing",
    "tab_not_found": "tab-missing",
    "pane_not_found": "pane-missing",
}


def _missing_target(exc: Exception) -> str | None:
    """The doctor finding for a Herdr refusal naming a closed workspace, tab, or pane."""
    code = herdr_error_code(str(exc))
    return _MISSING_TARGETS.get(code) if code is not None else None


def _session_matches(record: AgentRecord, info: AgentPaneInfo) -> bool:
    """Does the pane still report the observed native session, provider and id, this
    record holds? A record without one has nothing to compare."""
    if record.session_value is None or record._session_source == "asserted":
        return True
    return (info.session_value == record.session_value
            and info.session_agent == (record.session_agent or record.harness))


def _format_age(seconds: float) -> str:
    """An age for a one-line notice: ``2 h 5 m``, ``40 min``, ``45 s``."""
    whole = int(max(seconds, 0.0))
    if whole >= 3600:
        return f"{whole // 3600} h {whole % 3600 // 60} m"
    if whole >= 60:
        return f"{whole // 60} min"
    return f"{whole} s"


def _native_session(agent_kind: str, value: str, source: str) -> dict[str, str]:
    """Recovery provenance, separate from the pane's observed routing anchor."""
    return {"schema": "agentctl-native-session/v1", "agent": agent_kind,
            "value": value, "source": source}


def _spec_native_session(record: AgentRecord) -> str | None:
    """The native session the launch spec recorded, when it names one."""
    spec = record.launch_spec
    native = None if spec is None else spec.get("native_session")
    value = native.get("value") if isinstance(native, dict) else None
    return value if isinstance(value, str) else None


def _spec_native_source(record: AgentRecord) -> str | None:
    """Where the launch spec's native session came from, when valid."""
    spec = record.launch_spec
    native = None if spec is None else spec.get("native_session")
    source = native.get("source") if isinstance(native, dict) else None
    return (source if isinstance(source, str)
            and source in launch_spec.NATIVE_SOURCES else None)


def _effective_native_session(record: AgentRecord) -> str | None:
    """The record's native session, or the one its launch spec recorded
    when the top-level field is empty, as the Rust edition's
    ``effective_native_session``: anchor wrote only the spec, so a
    reader that stops at the top-level field calls a recorded session
    none."""
    if record.native_session is not None:
        return record.native_session.get("value")
    return _spec_native_session(record)


def _recorded_session_selectors(record: AgentRecord) -> list[tuple[str, str]]:
    """Every conversation the record names, by field (#1603
    agentctl-orphaned-harness). The launch spec counts even for a
    writer replacing it: it may hold the sole recorded conversation,
    and replacing that conversation is the explicit new-conversation
    rebind, never a side effect of capture or a hand-resume re-pin.
    A real wrapper's ``headless.session`` (#2731
    agentctl-native-session-every-harness) is the last selector, in
    this one list only: stop, back-fill, ownership, duplicate guards
    and disagreement all read it here, so no second census can count
    a form another misses. It is the wrapper's operational session,
    never one an interactive revive selects."""
    selectors: list[tuple[str, str | None]] = [
        ("native_session",
         None if record.native_session is None else record.native_session.get("value")),
        ("session_value", record.session_value),
        ("resume", record.resume),
        ("goal_session_id", record.goal_session_id),
        ("launch_spec.native_session", _spec_native_session(record)),
        ("headless.session", _headless_session(record)),
    ]
    return [(field, value) for field, value in selectors if value is not None]


def _differing_session_selectors(
    record: AgentRecord, value: str,
) -> list[tuple[str, str]]:
    """The recorded selectors naming a conversation other than ``value``."""
    return [(field, held) for field, held in _recorded_session_selectors(record)
            if held != value]


def _selector_provider(record: AgentRecord, field: str) -> str | None:
    """The provider one census field binds under (#1603, #2731): the
    plain fields under ``session_agent``, the top field under the
    agent it names, and the launch spec and wrapper session under
    the record's harness."""
    if field in ("session_value", "resume", "goal_session_id"):
        return record.session_agent or record.harness
    if field == "native_session":
        return None if record.native_session is None else record.native_session.get("agent")
    return record.harness


def _clear_session_selectors_naming(
    record: AgentRecord, session_agent: str, value: str,
) -> None:
    """Drop every selector binding one provider-local session, and no other.

    Each form binds under its own provider, as
    ``ManagedAgents._record_binds_session`` reads it (#1603
    agentctl-orphaned-harness): the plain fields under ``session_agent``,
    the top field under the agent it names, and the launch spec and
    a wrapper's ``headless.session`` under the record's harness
    (#2731). Clearing by id alone would erase another
    provider's same string, and clearing every field would free
    unrelated conversations. ``session_agent`` stays while a plain
    selector left behind still needs it as its provider.
    """
    if (record.session_agent or record.harness) == session_agent:
        cleared = value in (record.session_value, record.resume, record.goal_session_id)
        if record.session_value == value:
            record.session_value = None
        if record.resume == value:
            record.resume = None
        if record.goal_session_id == value:
            record.goal_session_id = None
        if (cleared and record.session_value is None and record.resume is None
                and record.goal_session_id is None):
            record.session_agent = None
    top = record.native_session
    if top is not None and top.get("agent") == session_agent and top.get("value") == value:
        record.native_session = None
    spec = record.launch_spec
    if (spec is not None and record.harness == session_agent
            and _spec_native_session(record) == value):
        spec["native_session"] = None
    if record.harness == session_agent and _headless_session(record) == value:
        _clear_headless_session(record)


def _refuse_native_session_disagreement(record: AgentRecord) -> None:
    """Refuse a relaunch whose record names two conversations (#1603
    agentctl-orphaned-harness). Readers have preferred different fields
    -- the top field, ``session_value`` and ``resume``, or the spec --
    so every recorded selector must agree, including
    ``goal_session_id``, the asserted form binding and ownership
    already count: with the top field absent, a spec naming another
    conversation would otherwise win silently. Loading holds the top
    field and the two beside it together, but neither the goal field
    nor the spec, and no caller may rely on that here.

    The goal field is veto-only: no relaunch selects it, but a differing
    one still refuses even as the sole dissenting selector. Writers that
    change the conversation align or clear it, and on disk a copy left
    stale by an older writer is the same shape as other fields rewritten
    wrongly, so there is no majority heal. A live interactive record
    heals by repeating the explicit new-conversation rebind.
    ``headless.session`` (#2731) is named the same way when this
    check reads it; the named-record revive stops a wrapper before
    choosing a conversation, without naming that session,
    and anchor does not apply to it, so the remedy below qualifies
    the rebind."""
    recorded = _recorded_session_selectors(record)
    if len({value for _field, value in recorded}) > 1:
        raise AgentDeliveryError(
            f"agent {record.name!r} native session disagreement: "
            + ", ".join(f"{field} is {value!r}" for field, value in recorded)
            + "; refusing to choose a conversation to resume: for a live "
            "interactive record, rebind it explicitly while it runs "
            "(anchor --replace --session-id ID --new-conversation), or "
            "correct the record so every field names the intended "
            "conversation")


def _record_checked_session(
    record: AgentRecord, session: str | None, source: str = "asserted",
) -> None:
    """Record a checked conversation on the record, not its spec alone.

    Capture has already refused a session contradicting any selector
    (#1603 agentctl-orphaned-harness), so present selectors name this
    conversation and absent ones gain no invented pin. The top field
    still needs a caller session and the session of a spec being
    dropped alike: a changed, unreadable harness drops the stale spec
    that would otherwise be its sole selectable copy, caller or not.
    The top field's vocabulary is observed or asserted.
    """
    if session is None:
        return
    if record.native_session is None:
        record.native_session = _native_session(
            record.harness, session, "observed" if source == "observed" else "asserted")
    record.session_agent = record.harness if record.session_value is not None else None


def _sync_launch_spec_native_session(record: AgentRecord) -> None:
    """Fill the launch spec's native session from the record's own (#2731)."""
    if record.native_session is None:
        return
    spec = record.launch_spec
    if spec is None or spec.get("native_session") is not None:
        return
    filled = dict(spec)
    filled["native_session"] = {
        "agent": record.native_session["agent"],
        "value": record.native_session["value"],
        "source": record.native_session["source"],
    }
    try:
        record.set_launch_spec(filled)
    except AgentDeliveryError:
        pass


def _headless_spec_session(record: AgentRecord) -> str | None:
    """A real wrapper record's session (#2731): the harness-wrapper
    adapter and its own schema, never a stray ``headless`` key.
    Validity is the Rust census's: every headless adapter and its
    unknown-harness fallback accept only a hyphenated UUID (ASCII
    hex, either case), so a string Rust ignores binds, disputes,
    and applies nothing here either."""
    if record.adapter != "harness-wrapper":
        return None
    headless = record._unknown.get("headless")
    # Both wrapper schemas (#3328 review): a slotted lane carries
    # v2-slot so a Rust build without headless slots refuses it, and
    # the census still has to see its session here, or this edition
    # could hand that session to another lane.
    if not isinstance(headless, dict) or headless.get("schema") not in (
            "agentctl-headless/v1", "agentctl-headless/v2-slot"):
        return None
    session = headless.get("session")
    if not isinstance(session, str) or re.fullmatch(
            r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-"
            r"[0-9a-fA-F]{4}-[0-9a-fA-F]{12}", session) is None:
        return None
    return session


def _headless_session_pending(record: AgentRecord) -> bool:
    """Whether a wrapper record's session is still pending (#1233):
    Codex hasn't named its thread yet, so the spec's session is only a
    placeholder agentctl minted, exactly as the Rust census reads it."""
    if record.adapter != "harness-wrapper":
        return False
    headless = record._unknown.get("headless")
    return isinstance(headless, dict) and headless.get("session_pending") is True


def _headless_session(record: AgentRecord) -> str | None:
    """The wrapper session the census counts (#2731, #1233).

    A pending placeholder counts for nothing here: feeding it to the
    census, to doctor's detail or to the native-session mirror would
    bind, name or persist a conversation that doesn't exist, and the
    Rust edition already refuses all three. Doctor alone reads the raw
    spec session, and only to tell a missing session from a pending
    one."""
    if _headless_session_pending(record):
        return None
    return _headless_spec_session(record)


def _configuration_root_for_record(
        record: AgentRecord, registry: Path, *, absent_ok: bool = False) -> Path:
    """The directory whose profile file governs ``record`` (#3328 review),
    as the Rust edition settles it. A headless start records the root it
    chose before a slot could move the lane, and that root comes back
    here as it stands; a slotted wrapper record written before the field
    reads the registry's project, never its slot. Everything else keeps
    the ordinary search, so a pane in another project still finds that
    project's profiles. This edition drives no wrapper, but its status
    shouldn't report masks or arguments from a file in a lane's slot
    either."""
    if record.configuration_root is not None:
        return Path(record.configuration_root)
    if record.adapter == "harness-wrapper" and record.slot:
        resolved = registry.expanduser().resolve()
        return resolved.parent if resolved.name == ".agentctl" else registry
    return configuration_root(record.cwd, registry, absent_ok=absent_ok)


def _clear_headless_session(record: AgentRecord) -> None:
    """Drop a wrapper's session, keeping its spec's shape (#2731)."""
    headless = dict(cast(dict[str, object], record._unknown["headless"]))
    headless["session"] = None
    record._unknown["headless"] = headless


def _spec_native(record: AgentRecord) -> dict[str, object] | None:
    spec = record.launch_spec
    native = None if spec is None else spec.get("native_session")
    return native if isinstance(native, dict) else None


def _session_bindings(record: AgentRecord) -> list[str]:
    """The distinct usable sessions in the one census (#2731).

    A projection of ``_recorded_session_selectors``, never a second
    list of forms: empty or NUL values a selector may carry on a
    scan-read row bind nothing, and a session only the goal or the
    wrapper names still binds capture, stop and back-fill. Which
    selector a relaunch may select stays #1603's rule, not this.
    """
    values: list[str] = []
    for _field, value in _recorded_session_selectors(record):
        if value and "\0" not in value and value not in values:
            values.append(value)
    return values


def _sessions_with_writers(record: AgentRecord) -> list[str]:
    """Every session whose writers ``stop`` waits for (#3194): the census,
    plus the conversation the recorded arguments select when the census
    missed it. A launch can carry ``--session-id`` in its arguments before
    any capture fills a census field, and that is exactly the session a
    lingering native process still names. Arguments that select nothing
    usable add nothing, because stop judges no replay here.
    """
    sessions = _session_bindings(record)
    try:
        selected = launch_spec.argv_conversation(record.harness, record.arguments)
    except AgentDeliveryError:
        selected = None
    if selected and "\0" not in selected and selected not in sessions:
        sessions.append(selected)
    return sessions


def _one_recorded_session(record: AgentRecord) -> str | None:
    """The one recorded session, refusing a conflicting census (#2731)."""
    values = _session_bindings(record)
    if len(values) > 1:
        raise AgentDeliveryError("recorded native conversation identities conflict")
    return values[0] if values else None


def _recorded_session(record: AgentRecord) -> tuple[str, str] | None:
    """The one session a record names in any form, with its source.

    ``None`` when it names none or several. An observed form (the pane
    pair, an observed native or spec session, the wrapper) makes it
    observed; a goal or resume alone stays asserted.
    """
    values = _session_bindings(record)
    if len(values) != 1:
        return None
    spec = _spec_native(record)
    observed = (
        (record.native_session is not None
         and record.native_session.get("source") == "observed")
        or (record.session_value is not None and record._session_source != "asserted")
        or (spec is not None and spec.get("source") == "observed")
        or _headless_session(record) is not None
    )
    return values[0], "observed" if observed else "asserted"


def _set_observed_native_session(record: AgentRecord, value: str) -> bool:
    """Record one observed native session in every form the record carries (#2731).

    Refused when any recorded form (goal and wrapper included) names a
    different session, so a capture can never create the conflict a
    nested row then refuses to read.
    """
    if record.native_session is not None:
        return record.native_session.get("value") == value and _session_bindings(record) == [value]
    if not value or "\0" in value or _session_bindings(record) not in ([], [value]):
        return False
    if record.session_agent is not None and record.session_agent != record.harness:
        return False
    record.native_session = _native_session(record.harness, value, "observed")
    record.session_agent = record.harness
    record.session_value = value
    record._session_source = "observed"
    record._unknown.pop("native_session_unknown", None)
    if record._nested_storage is not None:
        record._nested_storage.pop("native_session_unknown", None)
    _sync_launch_spec_native_session(record)
    return True


def _fill_recorded_native_session(record: AgentRecord) -> bool:
    """Fill the uniform native field from the record's one recorded form.

    An asserted session keeps its source and is never pinned as routing
    on a flat row; a v3 row stores its native session through the pair,
    so there the pair carries it as asserted.
    """
    if record.native_session is not None:
        return _session_bindings(record) == [record.native_session["value"]]
    recorded = _recorded_session(record)
    if recorded is None:
        return False
    value, source = recorded
    if source == "observed":
        return _set_observed_native_session(record, value)
    if record.session_agent is not None and record.session_agent != record.harness:
        return False
    record.native_session = _native_session(record.harness, value, "asserted")
    if (record._nested_storage is not None
            and record._nested_storage.get("schema") == "agentctl-session/v3"):
        record.session_agent = record.harness
        record.session_value = value
        record.goal_session_id = value
        record._session_source = "asserted"
    record._unknown.pop("native_session_unknown", None)
    _sync_launch_spec_native_session(record)
    return True


def _migrate_nested_to_flat(record: AgentRecord) -> None:
    """Rewrite a nested row as flat schema 1, asserted stays asserted."""
    if record._nested_storage is None:
        return
    if record._session_source == "asserted":
        record.goal_session_id = record.session_value or record.goal_session_id
        record.session_agent = record.session_value = None
    record._nested_storage = None
    record._session_source = None


def _clear_session_copies(record: AgentRecord, session_agent: str, value: str) -> None:
    """Clear a rejected capture in every form binding it (#2731).

    The landed provider-aware clearing (#1603), wrapper session
    included, never clearing by id alone: another provider's same
    string and an unrelated selector stay. A nested launch intent
    encodes the resume, so a row whose resume is the rejected
    session migrates to flat schema 1 first, as a bind transfer
    does, and a cleared pair keeps no session source.
    """
    if (record.resume == value
            and (record.session_agent or record.harness) == session_agent):
        _migrate_nested_to_flat(record)
    paired = record.session_value == value
    _clear_session_selectors_naming(record, session_agent, value)
    if paired and record.session_value is None:
        record._session_source = None


def _restore_session_forms(record: AgentRecord, before: AgentRecord) -> None:
    """Undo one refused fill or capture (#2731).

    Every session form, the nested write-back state, and the model
    that capture read return to ``before``, so an unreadable claim
    cannot erase a session the record already named.
    """
    record.native_session = copy.deepcopy(before.native_session)
    record.session_agent = before.session_agent
    record.session_value = before.session_value
    record.goal_session_id = before.goal_session_id
    record.resume = before.resume
    record.resolved_model = before.resolved_model
    record._nested_storage = copy.deepcopy(before._nested_storage)
    record._session_source = before._session_source
    for key in (launch_spec.FIELD, "headless", "native_session_unknown"):
        if key in before._unknown:
            record._unknown[key] = copy.deepcopy(before._unknown[key])
        else:
            record._unknown.pop(key, None)



def _generation(record: AgentRecord) -> tuple[str, str]:
    """One record generation's identity: name and token (#2731)."""
    return (record.name, record.token)


def _recorded_native_value(record: AgentRecord) -> str | None:
    """The record's native session value, when one is recorded (#2731)."""
    return None if record.native_session is None else record.native_session["value"]


def _session_fingerprint(session: str) -> str:
    """A truncated session fingerprint for reports (#2731), never the resumable id."""
    head = session[:8] if len(session) > 8 else session[:2]
    return f"{head}…(len {len(session)})"


def _mirror_headless_native_session(record: AgentRecord) -> bool:
    """Mirror a wrapper-owned session into the native field (#2731)."""
    if record.native_session is not None:
        return True
    session = _headless_session(record)
    return session is not None and _set_observed_native_session(record, session)

def _head_timestamp(head: str) -> float | None:
    """The first timestamp a journal/transcript head names (#2731): an RFC 3339
    string or a numeric epoch, nested ``record_json`` frames included."""
    def search(value: object) -> float | None:
        if isinstance(value, dict):
            for key in ("timestamp", "ts"):
                item = value.get(key)
                if isinstance(item, str):
                    try:
                        parsed = datetime.fromisoformat(item.replace("Z", "+00:00"))
                    except (ValueError, RecursionError):
                        pass
                    else:
                        if parsed.tzinfo is not None:
                            return parsed.timestamp()
                elif isinstance(item, (int, float)) and not isinstance(item, bool):
                    seconds = float(item) / 1000.0 if item > 1e11 else float(item)
                    if 1e9 <= seconds < 4e9:
                        return seconds
            for key, item in value.items():
                if key == "record_json" and isinstance(item, str):
                    try:
                        found = search(json.loads(item))
                    except (ValueError, RecursionError):
                        found = None
                    if found is not None:
                        return found
                found = search(item)
                if found is not None:
                    return found
        elif isinstance(value, list):
            for item in value:
                found = search(item)
                if found is not None:
                    return found
        return None

    for line in head.splitlines():
        try:
            found = search(json.loads(line))
        except (ValueError, RecursionError):
            continue
        if found is not None:
            return found
    return None


def _head_cwd(head: str) -> str | None:
    """The first structured cwd a journal head names (#2731): a ``cwd`` or
    ``workspace_root`` field, never a substring mention."""
    def search(value: object) -> str | None:
        if isinstance(value, dict):
            for key in ("cwd", "workspace_root"):
                item = value.get(key)
                if isinstance(item, str) and item:
                    return item
            for key, item in value.items():
                if key == "record_json" and isinstance(item, str):
                    try:
                        found = search(json.loads(item))
                    except (ValueError, RecursionError):
                        found = None
                    if found is not None:
                        return found
                found = search(item)
                if found is not None:
                    return found
        elif isinstance(value, list):
            for item in value:
                found = search(item)
                if found is not None:
                    return found
        return None

    for line in head.splitlines():
        try:
            found = search(json.loads(line))
        except (ValueError, RecursionError):
            continue
        if found is not None:
            return found
    return None


def _store_head(path: Path) -> tuple[str, float] | None:
    """One store file's bounded head and activity time (#2731).

    Only a regular file is opened, and only its first 64 KiB are read,
    so a full-store pass never reads a whole transcript or blocks on a
    special file.
    """
    try:
        info = path.stat()
        if not stat.S_ISREG(info.st_mode):
            return None
        with path.open("rb") as stream:
            return stream.read(65536).decode("utf-8", "replace"), info.st_mtime
    except OSError:
        return None


class _ArchivedStoreScan:
    """One explicit back-fill run's store evidence (#2731).

    The full Codex and Muse stores are scanned in one heads-only pass
    each, and each distinct Claude project directory once. There is no
    file cap: a cap can hide an old match, or hide a second candidate
    and make a false exactly-one. Agy, cloud, and unknown records get
    no store match.
    """

    def __init__(self, records: Sequence[AgentRecord]) -> None:
        # Session id, store start time, and last activity, by cwd.
        self._claude: dict[str, list[tuple[str, float | None, float]]] = {}
        self._codex: dict[str, list[tuple[str, float | None, float]]] = {}
        self._muse: dict[str, list[tuple[str, float | None, float]]] = {}
        claude_cwds = {record.cwd for record in records if record.harness == "claude"}
        codex_cwds = {
            os.path.realpath(record.cwd) for record in records if record.harness == "codex"
        }
        muse_cwds = {
            os.path.realpath(record.cwd) for record in records if record.harness == "muse"
        }
        home = Path.home()

        def add(
            buckets: dict[str, list[tuple[str, float | None, float]]],
            key: str, session: str, started: float | None, activity: float,
        ) -> None:
            bucket = buckets.setdefault(key, [])
            if all(seen != session for seen, _started, _activity in bucket):
                bucket.append((session, started, activity))

        if codex_cwds:
            base = Path(os.environ.get("CODEX_HOME") or home / ".codex") / "sessions"
            # The whole store at any depth, symlinks never followed, as
            # the Rust walk: a dated layout is the store's habit, not a
            # contract a second candidate may hide behind.
            paths = []
            for directory, _subdirs, names in os.walk(base):
                for name in names:
                    path = Path(directory) / name
                    if (name.startswith("rollout-") and name.endswith(".jsonl")
                            and not path.is_symlink()):
                        paths.append(path)
            for path in sorted(paths):
                found = _store_head(path)
                if found is None:
                    continue
                head, activity = found
                lines = head.splitlines()
                if not lines:
                    continue
                try:
                    first = json.loads(lines[0])
                except (ValueError, RecursionError):
                    continue
                if not isinstance(first, dict):
                    continue
                # As the Rust reader: the id from the session meta's
                # payload or the meta itself, the cwd from the payload
                # or the first structured cwd in the head. Requiring
                # both payload fields drops rollouts Rust can read and
                # can make a false exactly-one here.
                raw_payload = first.get("payload")
                payload = raw_payload if isinstance(raw_payload, dict) else {}
                session = payload.get("id", first.get("id"))
                cwd = payload.get("cwd")
                if not isinstance(cwd, str) or not cwd:
                    cwd = _head_cwd(head)
                if not isinstance(session, str) or not session or not isinstance(cwd, str):
                    continue
                key = os.path.realpath(cwd)
                if key not in codex_cwds:
                    continue
                started = None
                for stamp in (payload.get("timestamp"), first.get("timestamp")):
                    if isinstance(stamp, str):
                        try:
                            parsed = datetime.fromisoformat(stamp.replace("Z", "+00:00"))
                        except (ValueError, RecursionError):
                            continue
                        if parsed.tzinfo is not None:
                            started = parsed.timestamp()
                            break
                add(self._codex, key, session, started, activity)
        if claude_cwds:
            # Both roots the Rust edition scans: $CLAUDE_CONFIG_DIR,
            # then the home root. One root alone can miss a second
            # candidate and make a false exactly-one.
            roots: list[Path] = []
            if os.environ.get("CLAUDE_CONFIG_DIR"):
                roots.append(Path(os.environ["CLAUDE_CONFIG_DIR"]))
            roots.append(home / ".claude")
            for record_cwd in sorted(claude_cwds):
                for config in roots:
                    project = config / "projects" / _chat_project_name(record_cwd)
                    try:
                        paths = sorted(project.glob("*.jsonl"))
                    except OSError:
                        continue
                    for path in paths:
                        found = _store_head(path)
                        if found is None:
                            continue
                        head, activity = found
                        cwd = _head_cwd(head)
                        if cwd is None or os.path.realpath(cwd) != os.path.realpath(record_cwd):
                            continue
                        add(self._claude, record_cwd, path.stem,
                            _head_timestamp(head), activity)
        if muse_cwds:
            data = Path(os.environ.get("XDG_DATA_HOME") or home / ".local" / "share")
            try:
                paths = sorted((data / "muse" / "sessions").glob("*/*/*/*/session.jsonl"))
            except OSError:
                paths = []
            for path in paths:
                found = _store_head(path)
                if found is None:
                    continue
                head, activity = found
                cwd = _head_cwd(head)
                if cwd is None:
                    continue
                key = os.path.realpath(cwd)
                if key in muse_cwds:
                    add(self._muse, key, path.parent.name,
                        _head_timestamp(head), activity)

    def candidates(self, record: AgentRecord, ended_at: float) -> list[str]:
        """Store sessions naming the record's cwd inside its lifetime.

        A session must have started no earlier than the record's
        creation and no later than its archive/stop time (300 s of
        clock skew at each end), judged by the store's own start time
        so an older still-active session is refused. A session the
        record itself names in any form (pair, goal, resume, spec, or
        wrapper) is its own whatever its start; any other session is
        refused while the record names one, and conflicting forms
        name no candidate at all.
        """
        bucket = (
            self._claude.get(record.cwd, []) if record.harness == "claude"
            else self._codex.get(os.path.realpath(record.cwd), [])
            if record.harness == "codex"
            else self._muse.get(os.path.realpath(record.cwd), [])
            if record.harness == "muse"
            else []
        )
        own = _session_bindings(record)
        if len(own) > 1:
            return []
        earliest = record.created_at - 300.0
        latest = ended_at + 300.0
        found: list[str] = []
        for session, started, activity in bucket:
            if own:
                if session == own[0]:
                    found.append(session)
                continue
            moment = activity if started is None else started
            if earliest <= moment <= latest:
                found.append(session)
        return found

def _archived_store_candidates(record: AgentRecord, ended_at: float) -> list[str]:
    """One record's archived store candidates, scanning for it alone (#2731)."""
    return _ArchivedStoreScan([record]).candidates(record, ended_at)

def _capture_native_session(record: AgentRecord, info: AgentPaneInfo) -> None:
    """Keep a supplied conversation and reject contradictory harness reports."""
    if (info.session_agent is None) != (info.session_value is None):
        raise AgentDeliveryError("started agent reported an incomplete native session identity")
    if any(value is not None and (not value or "\0" in value)
           for value in (info.session_agent, info.session_value)):
        raise AgentDeliveryError("started agent reported an invalid native session identity")
    if info.session_value is None:
        return
    provider = info.session_agent or record.harness
    if provider != record.harness:
        raise AgentDeliveryError("started agent reported a different native session provider")
    # Every selector, not the top field alone (#1603
    # agentctl-orphaned-harness): filling it over a goal session or
    # spec naming another conversation would manufacture the
    # disagreement a relaunch refuses.
    if any(value != info.session_value
           for _field, value in _recorded_session_selectors(record)):
        raise AgentDeliveryError("started agent reported a different native conversation")
    if record.native_session is None:
        record.native_session = _native_session(provider, info.session_value, "observed")
        record._session_source = "observed"
    _sync_launch_spec_native_session(record)
    _capture_resolved_model(record)


def _chat_project_name(cwd: str) -> str:
    """The directory name Claude Code gives the project at ``cwd``."""
    return "".join(character if character.isascii() and character.isalnum() else "-" for character in cwd)


def _transcript_model(harness: str, lines: list[bytes]) -> str | None:
    """The model a harness recorded in its transcript, first mention wins
    (#1340 agent-model-unknown), mirroring the Rust `transcript_model`."""
    for raw in lines:
        try:
            entry = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(entry, dict):
            continue
        candidates: list[object] = []
        if harness == "claude":
            message = entry.get("message")
            candidates.append(message.get("model") if isinstance(message, dict) else None)
        elif harness == "codex":
            payload = entry.get("payload")
            candidates.append(payload.get("model") if isinstance(payload, dict) else None)
            candidates.append(entry.get("model"))
        elif harness == "muse":
            frames: list[object] = [entry]
            children = entry.get("children")
            if isinstance(children, list):
                for child in children:
                    if isinstance(child, dict) and isinstance(child.get("record_json"), str):
                        try:
                            frames.append(json.loads(child["record_json"]))
                        except ValueError:
                            pass
            for frame in frames:
                if not isinstance(frame, dict):
                    continue
                payload = frame.get("payload")
                payload = payload if isinstance(payload, dict) else {}
                inner = payload.get("record")
                candidates.append(inner.get("model_id") if isinstance(inner, dict) else None)
                nested = payload.get("payload")
                metadata = nested.get("session_metadata") if isinstance(nested, dict) else None
                candidates.append(metadata.get("model_id") if isinstance(metadata, dict) else None)
                metadata = payload.get("session_metadata")
                candidates.append(metadata.get("model_id") if isinstance(metadata, dict) else None)
                candidates.append(frame.get("model_id"))
        for candidate in candidates:
            if isinstance(candidate, str) and candidate and "\0" not in candidate and len(candidate) <= 256:
                return candidate
    return None


def _latest_transcript_model(harness: str, lines: list[bytes]) -> str | None:
    """The newest model a transcript tail names (#2838
    agentctl-model-failure-idle), mirroring the Rust Activity readers:
    Muse's last per-run model configuration, Claude Code's last
    non-sidechain, non-synthetic assistant model, Codex's last
    turn-context model. Launch capture's first model is unchanged."""
    latest: str | None = None

    def note(candidate: object) -> None:
        nonlocal latest
        if (isinstance(candidate, str) and candidate and "\0" not in candidate
                and len(candidate) <= 256):
            latest = candidate

    for raw in lines:
        try:
            entry = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(entry, dict):
            continue
        if harness == "muse":
            records: list[object] = []
            children = entry.get("children")
            if isinstance(children, list):
                for child in children:
                    if isinstance(child, dict) and isinstance(child.get("record_json"), str):
                        try:
                            records.append(json.loads(child["record_json"]))
                        except ValueError:
                            pass
            if "payload_type" in entry:
                records.append(entry)
            for record in records:
                if not isinstance(record, dict):
                    continue
                at = record.get("recorded_at")
                if not isinstance(at, (int, float)) or isinstance(at, bool):
                    continue
                if record.get("payload_type") != "run.model.configured":
                    continue
                payload = record.get("payload")
                inner = payload.get("record") if isinstance(payload, dict) else None
                note(inner.get("model_id") if isinstance(inner, dict) else None)
        elif not isinstance(entry.get("timestamp"), str):
            continue
        elif harness == "claude":
            if (entry.get("type") == "assistant" and entry.get("isSidechain") is not True
                    and entry.get("isApiErrorMessage") is not True):
                message = entry.get("message")
                model = message.get("model") if isinstance(message, dict) else None
                if model != "<synthetic>":
                    note(model)
        elif harness == "codex" and entry.get("type") == "turn_context":
            payload = entry.get("payload")
            note(payload.get("model") if isinstance(payload, dict) else None)
    return latest


#: Most bytes read from the end of a transcript, as the Rust edition.
_TRANSCRIPT_TAIL_BYTES = 4 * 1024 * 1024


def _transcript_tail_lines(path: Path, limit: int = _TRANSCRIPT_TAIL_BYTES) -> list[bytes]:
    """The complete lines of the last ``limit`` bytes of ``path``: a first
    line cut by the limit is dropped, and so is an unfinished last one."""
    with path.open("rb") as handle:
        length = handle.seek(0, os.SEEK_END)
        start = max(0, length - limit - 1)
        handle.seek(start)
        data = handle.read(length - start)
    if start:
        cut = data.find(b"\n")
        data = b"" if cut < 0 else data[cut + 1:]
    end = data.rfind(b"\n")
    return [line for line in data[:end + 1].split(b"\n") if line] if end >= 0 else []


def _transcript_path(record: AgentRecord, session: str, home: Path,
                     *, use_env: bool) -> Path | None:
    """The transcript of ``record``'s own ``session`` under ``home``;
    environment roots count only without a recorded runtime home."""
    if not session or any(c in session for c in "/*?["):
        return None
    env = os.environ.get if use_env else lambda _key: None
    if record.harness == "claude":
        config = Path(env("CLAUDE_CONFIG_DIR") or home / ".claude")
        direct = config / "projects" / _chat_project_name(record.cwd) / f"{session}.jsonl"
        if direct.is_file():
            return direct
        return next(iter(sorted((config / "projects").glob(f"*/{session}.jsonl"))), None)
    if record.harness == "codex":
        base = Path(env("CODEX_HOME") or home / ".codex") / "sessions"
        return next(iter(sorted(base.glob(f"*/*/*/*-{session}.jsonl"))), None)
    if record.harness == "muse":
        data = Path(env("XDG_DATA_HOME") or home / ".local" / "share")
        return next(iter(sorted(
            (data / "muse" / "sessions").glob(f"*/*/*/{session}/session.jsonl"))), None)
    return None


def _with_model_override(arguments: list[str], model: str) -> list[str]:
    """``arguments`` with a recorded model override applied (#2838): the
    first ``--model`` substituted in place, later ones dropped, and a
    vector naming no model gains one before a trailing ``resume <id>``."""
    out: list[str] = []
    seen = False
    items = iter(arguments)
    for argument in items:
        if argument == "--model":
            next(items, None)
            if not seen:
                out.extend(["--model", model])
                seen = True
        elif argument.startswith("--model="):
            if not seen:
                out.append(f"--model={model}")
                seen = True
        else:
            out.append(argument)
    if not seen:
        at = len(out) - 2 if len(out) >= 2 and out[-2] == "resume" else len(out)
        out[at:at] = ["--model", model]
    return out


def _declared_headless_arguments(record: AgentRecord) -> list[str]:
    """The headless wrapper relaunch's declared vector, as the Rust
    edition composes it: recorded effort, then model, each replacing
    any setting already present."""
    arguments = list(record.arguments)
    for flag, value in (("--effort", record.reasoning_effort),
                        ("--model", record.model_override or record.model)):
        if value is None:
            continue
        kept: list[str] = []
        items = iter(arguments)
        for argument in items:
            if argument == flag:
                next(items, None)
            elif not argument.startswith(f"{flag}="):
                kept.append(argument)
        arguments = [*kept, flag, value]
    return arguments


def _capture_resolved_model(record: AgentRecord) -> None:
    """Read the model the harness recorded in its own transcript, once
    (#1340): best-effort, never re-read once held, never a launch refusal."""
    if record.resolved_model is not None:
        return
    session = None
    if record.native_session is not None:
        session = record.native_session.get("value")
    session = session or record.session_value
    if not session:
        return
    try:
        path = _transcript_path(record, session, Path.home(), use_env=True)
        if path is None:
            return
        with path.open("rb") as handle:
            lines = handle.read(1 << 20).split(b"\n")
    except OSError:
        return
    model = _transcript_model(record.harness, lines)
    if model is not None:
        record.resolved_model = model


_NESTED_COMMON_FIELDS = frozenset({
    "schema", "name", "token", "created_at", "lifecycle", "launch",
    "workspace_id", "tab_id", "pane_id", "startup_warning",
    "effective_reasoning_effort", "resolved_model", "model_override", "args_override", "user_args",
    "masked_paths", "masked_paths_override", "error", "paused",
    "pane_reported_by_agentctl", "foreign_shell_identity",
    "runner_identity", "extensions",
})
_NESTED_V2_FIELDS = frozenset({
    "session_agent", "session_value", "goal", "goal_delivery",
    "goal_session_id", "goal_command", "goal_messages",
    "goal_message_id", "custom_process_identity",
})
_NESTED_V3_FIELDS = frozenset({"native_session", "goal", "custom_process_identity"})
_NESTED_LAUNCH_FIELDS = frozenset({
    "schema", "harness", "cwd", "adapter", "mode", "backend",
    "model", "resume", "profile", "argv", "environment_names",
    "runtime_home", "runtime_ownership", "executable",
})
_NATIVE_FIELDS = frozenset({"schema", "agent", "value", "source"})
_GOAL_FIELDS = frozenset({"schema", "objective", "message_id", "native_command"})


def _nested_expected(schema: object) -> frozenset[str]:
    """Every key a nested row of ``schema`` must carry."""
    return _NESTED_COMMON_FIELDS | (
        _NESTED_V2_FIELDS if schema == "agentctl-session/v2" else _NESTED_V3_FIELDS
    )


def _keep_unknown(
    written: dict[str, object] | None, read: object, fields: frozenset[str],
) -> dict[str, object] | None:
    """``written`` plus ``read``'s keys beyond ``fields``, when every field is unchanged."""
    if written is None or not isinstance(read, dict):
        return written
    if any(read.get(key) != written.get(key) for key in fields):
        return written
    for key, value in read.items():
        if key not in fields:
            written.setdefault(key, copy.deepcopy(value))
    return written


def _validate_rename_journal(value: object, path: Path) -> dict[str, object]:
    """Validate one rename journal written by either edition.

    A key a newer agentctl added is ignored (#813 agent-record-schema-forward-compat): a journal
    is written once, finished with the fields this build knows, and removed, never rewritten.
    """
    keys = {"schema", "token", "old", "new", "adapter", "pane_id", "tab_id",
            "terminal_id", "workspace_id", "journal_id", "started_at"}
    if not isinstance(value, dict) or not keys <= set(value):
        raise AgentDeliveryError(f"invalid rename journal: {display_token_shapes(str(path))}")
    journal = cast(dict[str, object], value)
    started = journal["started_at"]
    if (journal["schema"] != "agentctl-rename/v1"
            or not isinstance(journal["token"], str) or path.name != f"{journal['token']}.json"
            or re.fullmatch(r"[a-z0-9-]{1,80}", journal["token"]) is None
            or not isinstance(journal["old"], str) or not _NAME.fullmatch(journal["old"])
            or not isinstance(journal["new"], str) or not _NAME.fullmatch(journal["new"])
            or journal["old"] == journal["new"]
            or journal["adapter"] not in ("herdr", "herdr-foreign", "herdr-pane")
            or not isinstance(journal["pane_id"], str) or not journal["pane_id"]
            or not isinstance(journal["tab_id"], str) or not journal["tab_id"]
            or (journal["terminal_id"] is not None and not isinstance(journal["terminal_id"], str))
            or (journal["workspace_id"] is not None and not isinstance(journal["workspace_id"], str))
            or not isinstance(journal["journal_id"], str)
            or not _JOURNAL_ID.fullmatch(journal["journal_id"])
            or isinstance(started, bool) or not isinstance(started, (int, float))
            or not math.isfinite(started)):
        raise AgentDeliveryError(f"invalid rename journal: {display_token_shapes(str(path))}")
    # The binding keys (#2818 agentctl-rename-binding-guard) are optional:
    # absent on a plain rename's journal, and ignored by a build that
    # predates them. When present they must have the shape both editions
    # write, so completion never guesses at the scanned bridges.
    action = journal.get("bindings_action")
    if action is not None and action not in ("move", "end"):
        raise AgentDeliveryError(f"invalid rename journal: {display_token_shapes(str(path))}")
    for key in ("binding_bridges", "bindings_unchecked"):
        paths = journal.get(key)
        if paths is not None and (not isinstance(paths, list)
                                  or not all(isinstance(item, str) for item in paths)):
            raise AgentDeliveryError(
                f"invalid rename journal: {display_token_shapes(str(path))}")
    targets = journal.get("binding_targets")
    if targets is not None and (
            not isinstance(targets, list)
            or not all(
                isinstance(row, dict)
                and all(isinstance(row.get(key), str) and bool(row.get(key))
                        for key in ("bridge", "channel_id", "thread_id", "root_message_id"))
                and isinstance(row.get("opened_at_millis"), int)
                and not isinstance(row.get("opened_at_millis"), bool)
                and 0 <= cast(int, row["opened_at_millis"]) <= 2**64 - 1
                for row in targets)):
        raise AgentDeliveryError(f"invalid rename journal: {display_token_shapes(str(path))}")
    return journal


@dataclass
class _RenameBindingScan:
    """One rename binding scan (#2818 agentctl-rename-binding-guard):
    the bridges checked, the bridges that could not be checked, and
    the active bindings that match, in bridge then file order."""

    bridges: list[Path]
    unchecked: list[Path]
    matched: list[tuple[Path, dict[str, object]]]


def _rfc3339_from_millis(millis: int) -> str:
    """One instant as an RFC 3339 UTC string, milliseconds kept, as
    the Rust edition's ``rfc3339_from_millis`` renders it."""
    seconds = millis // 1_000
    year, month, day = _civil_from_days(seconds // 86_400)
    second_of_day = seconds % 86_400
    return (f"{year:04}-{month:02}-{day:02}T{second_of_day // 3_600:02}:"
            f"{second_of_day % 3_600 // 60:02}:{second_of_day % 60:02}."
            f"{millis % 1_000:03}Z")


def _rename_binding_operation_id(
    channel_id: str, thread_id: str, root_message_id: str, journal_id: str, body: str,
) -> str:
    """The Rust bridge's rename-notice operation id, byte for byte.
    The journal is part of the identity, not only the row and the
    body: a thread moved A to B, B to A, then A to B again is owed
    the first wording a second time, and an identity of row and body
    alone would let the helper's ledger absorb that notice as the
    first. A crash rerun carries the same journal, so neither
    edition posts one rename's notice twice."""
    digest = hashlib.sha256(
        b"agentctl-rename-binding-notice\0"
        + b"\0".join(part.encode("utf-8") for part in
                      (channel_id, thread_id, root_message_id, journal_id, body))).digest()
    raw = bytearray(digest[:16])
    raw[6] = (raw[6] & 0x0F) | 0x40
    raw[8] = (raw[8] & 0x3F) | 0x80
    shown = raw.hex()
    return f"{shown[:8]}-{shown[8:12]}-{shown[12:16]}-{shown[16:20]}-{shown[20:]}"


#: The string fields every chat binding row carries (the Rust
#: ``ThreadBinding``), and its optional string fields.
_CHAT_BINDING_STRINGS = (
    "channel_id", "thread_id", "agent_name", "agent_token",
    "root_message_id", "state", "parent_notice_id",
)
_CHAT_BINDING_OPTIONAL = ("ended_reason", "replaced_by", "replaced_notice_body", "opened_by",
                          "superseded_by_thread_id")


def _chat_bindings_document(bridge: Path) -> dict[str, object] | None:
    """One bridge's ``thread-bindings.json``, validated; ``None`` when
    absent. A document that cannot be read or is not a bindings
    document refuses, never reports empty. Keys this build does not
    know stay in the document and its rows, so a rewrite keeps them."""
    path = bridge / "thread-bindings.json"
    if not os.path.lexists(path):
        return None
    try:
        value = agent._read_queue_json(str(path), "thread bindings", require_private=False)
    except AgentDeliveryError as exc:
        if isinstance(exc.__cause__, FileNotFoundError):
            return None
        raise
    if not isinstance(value, dict):
        raise AgentDeliveryError("thread bindings: document is not an object")
    document = cast(dict[str, object], value)
    bindings = document.get("bindings")
    if not isinstance(bindings, list):
        raise AgentDeliveryError("thread bindings: bindings is not a list")
    for binding in bindings:
        opened = binding.get("opened_at_millis") if isinstance(binding, dict) else None
        ended = binding.get("ended_at_millis") if isinstance(binding, dict) else None
        pending = binding.get("pending_notice") if isinstance(binding, dict) else None
        if (not isinstance(binding, dict)
                or (pending is not None and not (
                    isinstance(pending, dict)
                    and all(isinstance(pending.get(key), str)
                            for key in ("key", "operation_id", "body"))))
                or any(not isinstance(binding.get(key), str)
                       for key in _CHAT_BINDING_STRINGS)
                or isinstance(opened, bool) or not isinstance(opened, int)
                or not 0 <= opened <= 2**64 - 1
                or (ended is not None and (isinstance(ended, bool)
                                           or not isinstance(ended, int)
                                           or not 0 <= ended <= 2**64 - 1))
                or not isinstance(binding.get("parent_notified"), bool)
                or any(binding.get(key) is not None
                       and not isinstance(binding.get(key), str)
                       for key in _CHAT_BINDING_OPTIONAL)):
            raise AgentDeliveryError("thread bindings: a binding row is not a chat binding")
    return document


def _chat_binding_rows(document: dict[str, object]) -> list[dict[str, object]]:
    return cast(list[dict[str, object]], document["bindings"])


def _chat_binding_matches(binding: dict[str, object], name: str, tokens: set[str]) -> bool:
    """Whether a rename of ``name``/``tokens`` owns ``binding``, as the
    Rust edition decides it: a nonempty generation token is the
    binding's identity, so a binding naming the old name under another
    or an unknown generation is never claimed; only a legacy
    empty-token binding is matched by its stored name."""
    token = binding["agent_token"]
    if isinstance(token, str) and token:
        return token in tokens
    return binding["agent_name"] == name


def _binding_target(binding: dict[str, object]) -> dict[str, object]:
    """The exact row one binding is, for a rename journal."""
    return {key: binding[key] for key in
            ("channel_id", "thread_id", "root_message_id", "opened_at_millis")}


def _binding_is_target(binding: dict[str, object], target: dict[str, object]) -> bool:
    return all(binding.get(key) == target.get(key) for key in
               ("channel_id", "thread_id", "root_message_id", "opened_at_millis"))


def _rename_bindings_refusal(old: str, new: str, scan: _RenameBindingScan) -> str:
    """The rename refusal for matched bindings, word for word as the
    Rust edition prints it: every thread, the unchecked bridges
    prominently, and the two flags that carry the rename through."""
    count = len(scan.matched)
    noun = "binding" if count == 1 else "bindings"
    text = f"rename refused: agent '{old}' has {count} active chat {noun}:"
    for bridge, binding in scan.matched:
        opened_by = binding.get("opened_by")
        text += (
            f"\n  thread {binding['thread_id']} "
            f"(bridge {agent.display_path(str(bridge))}), "
            f"opened {_rfc3339_from_millis(cast(int, binding['opened_at_millis']))}, "
            f"opened_by: {opened_by if isinstance(opened_by, str) else 'not recorded'}")
    if scan.unchecked:
        named = ", ".join(agent.display_path(str(path)) for path in scan.unchecked)
        text += f"\nUnchecked bridges (bindings not checked there): {named}"
    text += (
        f"\nRenaming {old} to {new} would strand those threads on the old name.\n"
        "Re-run with one of:\n"
        f"  agentctl rename {old} {new} --move-bindings    threads follow to {new}; each "
        "thread gets an [agentctl chat bridge] rename notice\n"
        f"  agentctl rename {old} {new} --end-bindings     bindings end; each thread gets "
        "an [agentctl chat bridge] notice and later messages there go to the coordinator")
    return text


_MAX_DEREGISTRATION_JOURNAL_BYTES = 8 * 1024 * 1024


def _deregistration_hex(value: object, length: int) -> bool:
    return (isinstance(value, str)
            and re.fullmatch(rf"[0-9a-f]{{{length}}}", value) is not None)


def _deregistration_u64(value: object) -> bool:
    return (isinstance(value, int) and not isinstance(value, bool)
            and 0 <= value < 2**64)


def _deregistration_decimal_u64(value: object) -> int | None:
    """One Rust ``u64`` in decimal text, or ``None``: digits with an
    optional leading ``+`` only, never the spaces or underscores
    Python's ``int`` would also take."""
    if not isinstance(value, str) or re.fullmatch(r"\+?[0-9]+", value) is None:
        return None
    digits = value.removeprefix("+").lstrip("0") or "0"
    if len(digits) > 20:
        return None
    number = int(digits)
    return number if number < 2**64 else None


def _contains_float(value: object) -> bool:
    pending: list[object] = [value]
    while pending:
        current = pending.pop()
        if isinstance(current, float):
            return True
        if isinstance(current, dict):
            pending.extend(current.values())
        elif isinstance(current, list):
            pending.extend(current)
    return False


def _deregistration_evidence(state: Path) -> tuple[str, str] | None:
    """A deregistration journal's closed code and stage (#3085), or None.

    Any standing journal fences mutations; only a valid v1 journal
    is complete or incomplete, and everything else is unreadable.
    Validity is the Rust edition's: one bounded private regular
    file, no link followed, strict JSON with duplicate keys
    refused, every field its recorded type, the plan digest, and
    the recorded device, inode, and canonical place. A plan
    holding a float is unreadable here -- a real plan holds none,
    and the two editions spell some floats differently in the
    digest, so this edition is stricter rather than calling a
    journal valid that the other refuses.
    """
    path = state / "deregistration.json"
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    except OSError:
        return ("deregistration_unreadable", "unreadable")
    try:
        descriptor = os.open(path, os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                             | getattr(os, "O_NOFOLLOW", 0)
                             | getattr(os, "O_NONBLOCK", 0))
        try:
            metadata = os.fstat(descriptor)
            if (not stat.S_ISREG(metadata.st_mode)
                    or metadata.st_uid != os.geteuid()
                    or metadata.st_nlink > 1
                    or stat.S_IMODE(metadata.st_mode) & 0o077
                    or metadata.st_size > _MAX_DEREGISTRATION_JOURNAL_BYTES):
                return ("deregistration_unreadable", "unreadable")
            chunks: list[bytes] = []
            remaining = metadata.st_size + 1
            while remaining > 0:
                chunk = os.read(descriptor, remaining)
                if not chunk:
                    break
                chunks.append(chunk)
                remaining -= len(chunk)
            raw = b"".join(chunks)
            if len(raw) != metadata.st_size:
                return ("deregistration_unreadable", "unreadable")
        finally:
            os.close(descriptor)
        document = _serde_json(raw.decode("utf-8"), agent._reject_duplicate_json_keys)
        if not isinstance(document, dict):
            return ("deregistration_unreadable", "unreadable")
        journal = cast(dict[str, object], document)
        plan_value = journal.get("plan")
        if not isinstance(plan_value, dict) or _contains_float(plan_value):
            return ("deregistration_unreadable", "unreadable")
        plan = cast(dict[str, object], plan_value)
        stage = journal.get("stage")
        completed = journal.get("completed_at_millis")
        blocked = journal.get("blocked_reason")
        old_value = plan.get("state")
        destination_value = plan.get("destination")
        device = _deregistration_decimal_u64(plan.get("device"))
        inode = _deregistration_decimal_u64(plan.get("inode"))
        digest = hashlib.sha256(json.dumps(
            plan, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
        ).encode("utf-8")).hexdigest()
        if (journal.get("schema") != "agentctl-chat-deregistration/v1"
                or not isinstance(stage, str)
                or stage not in ("planned", "queues_done", "renamed",
                                 "claims_removed", "complete")
                or not _deregistration_hex(journal.get("deregistration_id"), 32)
                or journal.get("plan_sha256") != digest
                or not isinstance(journal.get("reason"), str)
                or not isinstance(journal.get("author"), str)
                or not isinstance(journal.get("write_off_open_work"), bool)
                or not isinstance(journal.get("requires_write_off"), bool)
                or not (isinstance(journal.get("queue_rows"), list)
                        and all(isinstance(row, dict)
                                for row in cast(list[object], journal["queue_rows"])))
                or not (isinstance(journal.get("claim_outcomes"), list)
                        and all(isinstance(row, dict)
                                for row in cast(list[object], journal["claim_outcomes"])))
                or not _deregistration_u64(journal.get("started_at_millis"))
                or not _deregistration_u64(journal.get("updated_at_millis"))
                or not (completed is None or _deregistration_u64(completed))
                or (stage == "complete" and not _deregistration_u64(completed))
                or not (blocked is None or isinstance(blocked, str))
                or not _deregistration_hex(plan.get("bridge_id"), 16)
                # The whole plan the Rust command writes, not only the
                # fields read here, so a minimal forged journal is
                # unreadable in both editions. Unknown v1 fields
                # still stand, and a missing successor reads as the
                # null serde indexing gives it.
                or not isinstance(plan.get("registry"), str)
                or not isinstance(plan.get("target_agent"), str)
                or not _deregistration_hex(plan.get("bridge_json_sha256"), 64)
                or not isinstance(plan.get("claims"), list)
                or not (plan.get("successor") is None
                        or isinstance(plan.get("successor"), dict))
                or not isinstance(plan.get("open_work"), dict)
                or not isinstance(plan.get("inert_evidence"), dict)
                or not isinstance(plan.get("open_requests"), list)
                or not isinstance(plan.get("discovery"), dict)
                or not isinstance(plan.get("restore_units"), dict)
                or not isinstance(plan.get("bridge_alerts_opt_out"), list)
                or not _deregistration_u64(plan.get("unknown_state_entries"))
                or device is None or inode is None
                or not isinstance(old_value, str)
                or not isinstance(destination_value, str)):
            return ("deregistration_unreadable", "unreadable")
        old = Path(old_value)
        destination = Path(destination_value)
        canonical = state.resolve(strict=True)
        standing = canonical.stat()
        if (not old.is_absolute() or not destination.is_absolute()
                or old == destination
                or canonical not in (old, destination)
                or (standing.st_dev, standing.st_ino) != (device, inode)):
            return ("deregistration_unreadable", "unreadable")
    except (OSError, RuntimeError, ValueError):
        return ("deregistration_unreadable", "unreadable")
    code = "deregistered" if stage == "complete" else "deregistration_incomplete"
    return (code, stage)


def _deregistration_code(state: Path) -> str | None:
    evidence = _deregistration_evidence(state)
    return evidence[0] if evidence is not None else None


def _check_mutation_fence(state: Path) -> None:
    if _deregistration_code(state) is not None:
        raise AgentDeliveryError(
            f"{state} holds a deregistration journal; it is not a live bridge")


_MUTATION_GATES: dict[tuple[int, int], list[int]] = {}
_MUTATION_GATES_GUARD = threading.Lock()


@contextmanager
def _mutation_gate(state: Path) -> Iterator[None]:
    """Hold ``.mutation.lock`` shared for one whole chat operation.

    The same gate the Rust bridge holds (#3085), provider and
    helper calls and unlinks included, so a deregistration --
    the only exclusive holder, and try-only -- either refuses or
    journals before this operation can write. Reentrant in this
    process, threads included, by lock-file device and inode, so
    an operation gate covers its writers and a state named by
    another spelling is the same gate; the registry guard is
    never held across the flock. The fence is checked before and
    after the flock, and the file held must still stand at that
    path: a writer that blocked through a deregistration wakes
    holding the archived directory's gate, where the old path is
    gone or is a new bridge. State that does not stand as a
    directory is fenced only, keeping the caller's own error for
    it; a first mutation on old state creates the gate file.
    """
    _check_mutation_fence(state)
    if not state.is_dir():
        yield
        return
    descriptor = agent._open_private_lock(
        str(state / ".mutation.lock"), "chat mutation lock")
    metadata = os.fstat(descriptor)
    key = (metadata.st_dev, metadata.st_ino)
    held = False
    try:
        with _MUTATION_GATES_GUARD:
            current = _MUTATION_GATES.get(key)
            if current is not None:
                current[1] += 1
                held = True
        if held:
            os.close(descriptor)
            descriptor = -1
        else:
            fcntl.flock(descriptor, fcntl.LOCK_SH)
            _check_mutation_fence(state)
            try:
                standing = (state / ".mutation.lock").lstat()
            except OSError:
                raise AgentDeliveryError(
                    f"{state} moved while its mutation gate was taken; "
                    "it is not a live bridge") from None
            if (standing.st_dev, standing.st_ino) != key:
                raise AgentDeliveryError(
                    f"{state} moved while its mutation gate was taken; "
                    "it is not a live bridge")
            with _MUTATION_GATES_GUARD:
                current = _MUTATION_GATES.get(key)
                if current is None:
                    _MUTATION_GATES[key] = [descriptor, 1]
                else:
                    current[1] += 1
                    os.close(descriptor)
            descriptor = -1
            held = True
        yield
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        if held:
            closing = -1
            with _MUTATION_GATES_GUARD:
                registered = _MUTATION_GATES[key]
                registered[1] -= 1
                if registered[1] == 0:
                    closing = registered[0]
                    del _MUTATION_GATES[key]
            if closing >= 0:
                os.close(closing)


@contextmanager
def _chat_state_lock(bridge: Path) -> Iterator[None]:
    """Hold one bridge's shared mutation gate and ``.state.lock``
    exclusively, as the Rust bridge holds them around every
    bindings rewrite; a deregistration journal fences it (#3085)."""
    with _mutation_gate(bridge):
        descriptor = agent._open_private_lock(str(bridge / ".state.lock"), "chat state lock")
        try:
            took = agent._acquire_flock(descriptor)
            try:
                yield
            finally:
                agent._release_flock(descriptor, took)
        finally:
            os.close(descriptor)


@contextmanager
def _chat_state_read_lock(bridge: Path) -> Iterator[None]:
    """Read one bridge's bindings without creating a lock file.

    The standing ``.state.lock`` is tried shared, as the Rust scan
    tries it, because every bindings rewrite holds it exclusively;
    where it does not stand, the atomic document is still whole
    either way and the caller rechecks the fence after reading. A
    read never creates ``.mutation.lock`` or ``.state.lock``, and
    contention past a short retry refuses rather than waiting
    through a deregistration (#3085). The lock file's identity is
    rechecked after the try, so a bridge that moved meanwhile
    refuses instead of being read as the bridge it set out to scan.
    """
    path = bridge / ".state.lock"
    try:
        descriptor = os.open(
            path, os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    except FileNotFoundError:
        yield
        return
    except OSError as exc:
        raise AgentRefused(
            f"rename refused: unchecked chat bridge {agent.display_path(str(bridge))}: "
            f"its state lock cannot be opened: {agent._os_error_text(exc)}") from exc
    try:
        metadata = os.fstat(descriptor)
        if (not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != os.geteuid()
                or metadata.st_nlink != 1
                or stat.S_IMODE(metadata.st_mode) & 0o077):
            raise AgentRefused(
                f"rename refused: unchecked chat bridge {agent.display_path(str(bridge))}: "
                "its state lock is not a private owner-only regular file")
        for _attempt in range(25):
            try:
                fcntl.flock(descriptor, fcntl.LOCK_SH | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                time.sleep(0.02)
            except OSError as exc:
                raise AgentRefused(
                    f"rename refused: unchecked chat bridge "
                    f"{agent.display_path(str(bridge))}: {agent._os_error_text(exc)}") from exc
        else:
            raise AgentRefused(
                f"rename refused: unchecked chat bridge {agent.display_path(str(bridge))}: "
                "a writer holds its state lock, so its bindings were not judged; "
                "try the rename again")
        try:
            standing = path.lstat()
        except OSError:
            raise AgentRefused(
                f"rename refused: unchecked chat bridge {agent.display_path(str(bridge))}: "
                "it moved while its state lock was taken") from None
        if (standing.st_dev, standing.st_ino) != (metadata.st_dev, metadata.st_ino):
            raise AgentRefused(
                f"rename refused: unchecked chat bridge {agent.display_path(str(bridge))}: "
                "it moved while its state lock was taken")
        yield
    finally:
        os.close(descriptor)

def _queue_bang_post(bridge: Path, post: dict[str, object]) -> None:
    """Queue one deterministic bridge notice, create-only: a notice
    already queued under its operation id stays exactly as it is."""
    # A backstop door (#3085): the rename already holds this
    # bridge's gate, and a caller without one still cannot create
    # the directory or notice inside an archive.
    with _mutation_gate(bridge):
        directory = bridge / "bang-posts"
        path = directory / f"{post['operation_id']}.json"
        if os.path.lexists(path):
            return
        try:
            directory.mkdir(mode=0o700)
        except FileExistsError:
            pass
        agent._validate_private_directory(
            str(directory), "chat bang post directory", tighten=True)
        try:
            agent._atomic_json_create(str(path), post)
        except FileExistsError:
            pass


def _journal_strings(journal: dict[str, object], key: str) -> list[str]:
    value = journal.get(key)
    if not isinstance(value, list):
        return []
    return [item for item in value if isinstance(item, str)]


def _name_history(value: object, path: Path) -> list[dict[str, object]]:
    """Validate a record's earlier names: each a valid name with a time and journal id."""
    shown = agent.display_path(str(path))
    if not isinstance(value, list) or len(value) > _MAX_NAME_HISTORY:
        raise AgentDeliveryError(f"invalid name history in {shown}")
    history: list[dict[str, object]] = []
    journals: set[str] = set()
    for entry in value:
        # A key a newer agentctl added is kept (#809 chat-bridge-json-forward-compat).
        if not isinstance(entry, dict) or not {"name", "renamed_at", "journal_id"} <= set(entry):
            raise AgentDeliveryError(f"invalid name history in {shown}")
        name, renamed_at, journal_id = entry["name"], entry["renamed_at"], entry["journal_id"]
        if (not isinstance(name, str) or not _NAME.fullmatch(name)
                or isinstance(renamed_at, bool) or not isinstance(renamed_at, (int, float))
                or not math.isfinite(renamed_at)
                or not isinstance(journal_id, str) or not _JOURNAL_ID.fullmatch(journal_id)
                or journal_id in journals):
            raise AgentDeliveryError(f"invalid name history in {shown}")
        journals.add(journal_id)
        history.append(dict(entry))
    return history


def _display_archive_destination(source_name: str, destination_name: str) -> str:
    """An archive destination name (``NAME-<token>``) as it may be shown.

    The part after the agent's own name is a token by construction and
    masks regardless of shape; a ``stale-<record sha256>`` destination
    holds a digest and stays readable.
    """
    prefix = source_name + "-"
    if not destination_name.startswith(prefix):
        return display_token_shapes(destination_name)
    rest = destination_name[len(prefix):]
    if rest.startswith("stale-"):
        digest = rest[len("stale-"):]
        if len(digest) == 64 and all(c in "0123456789abcdef" for c in digest):
            return destination_name
    token, suffix = (rest[:-len("-adopt-failed")], "-adopt-failed") if rest.endswith("-adopt-failed") else (rest, "")
    if not token or token.startswith("sha256:"):
        return destination_name
    return f"{source_name}-{token_marker(token)}{suffix}"


def _rename_directory_noreplace_at(
    source_parent: int,
    source_name: str,
    destination_parent: int,
    destination_name: str,
) -> None:
    """Atomically move one entry between pinned directories without replacement."""
    try:
        renameat2 = ctypes.CDLL(None, use_errno=True).renameat2
    except AttributeError as exc:
        raise AgentDeliveryError(
            "cannot archive agent: atomic no-replace rename is unavailable"
        ) from exc
    renameat2.argtypes = [
        ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint,
    ]
    renameat2.restype = ctypes.c_int
    ctypes.set_errno(0)
    if renameat2(
        source_parent,
        os.fsencode(source_name),
        destination_parent,
        os.fsencode(destination_name),
        1,
    ) == 0:
        return
    number = ctypes.get_errno()
    if number == errno.EEXIST:
        raise AgentDeliveryError(
            f"refusing to replace existing agent archive {_display_archive_destination(source_name, destination_name)}"
        )
    if number in (errno.ENOSYS, errno.EINVAL, errno.EOPNOTSUPP):
        raise AgentDeliveryError(
            "cannot archive agent: filesystem lacks atomic no-replace rename support"
        )
    raise AgentDeliveryError(
        f"cannot archive agent {display_token_shapes(source_name)} as {_display_archive_destination(source_name, destination_name)}: {os.strerror(number)}"
    )


def _fsync_pinned_directory(descriptor: int, label: str) -> None:
    """Durably order one already-pinned directory; ``label`` is diagnostic only."""
    del label
    os.fsync(descriptor)


def _snapshot_json_bytes(document: dict[str, object]) -> bytes:
    """Encode retained terminal text as UTF-8 without ASCII escape expansion."""
    return (
        json.dumps(
            document,
            indent=2,
            sort_keys=True,
            allow_nan=False,
            ensure_ascii=False,
        )
        + "\n"
    ).encode("utf-8")


def _close_descriptor(
    descriptor: int, label: str, *, primary: BaseException | None,
) -> None:
    """Close one recovery fd without leaking a raw OS error or hiding its cause."""
    try:
        os.close(descriptor)
    except OSError as exc:
        if primary is not None:
            error_type = (
                _ArchivePublicationUncertainError
                if isinstance(primary, _ArchivePublicationUncertainError)
                else AgentDeliveryError
            )
            raise error_type(
                f"{primary}; additionally could not close {label}: {exc}"
            ) from primary
        raise AgentDeliveryError(f"cannot close {label}: {exc}") from exc


def _name(value: str) -> str:
    if not _NAME.fullmatch(value) or value in registry_layout.RESERVED_NAMES:
        raise AgentDeliveryError("agent name must start with a lowercase letter and contain 1-32 lowercase letters, digits or hyphens; registry directory names ('archive', 'agents', 'locks', 'bridges', 'aliases', 'turnover-pins', 'restore', 'restore-reports') are reserved")
    return value


#: Schema tag of an alias record in ``REGISTRY/aliases/<old>.json`` (#1777).
ALIAS_SCHEMA = "agentctl-alias/v1"


def parse_alias_duration(value: str) -> float:
    """Parse a ``--keep-alias`` duration (``14d``, ``48h``, ``30m``, ``90s``) into seconds."""
    factors = {"s": 1, "m": 60, "h": 3_600, "d": 86_400}
    if len(value) < 2 or value[-1] not in factors or not value[:-1].isdigit() or int(value[:-1]) == 0:
        raise AgentDeliveryError(
            f"invalid --keep-alias duration {value!r}; use a count and a unit, "
            "for example 14d, 48h, 30m or 90s"
        )
    return float(int(value[:-1]) * factors[value[-1]])


def _alias_time(alias: dict[str, object], key: str) -> float:
    """One validated numeric time field of an alias record."""
    value = alias[key]
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise AgentDeliveryError(f"invalid alias record: {key} is not a time")
    return float(value)


def format_et(unix: float) -> str:
    """``2026-12-01 09:30 ET`` for a unix time (America/New_York wall time)."""
    from datetime import datetime, timezone
    from zoneinfo import ZoneInfo

    return datetime.fromtimestamp(unix, timezone.utc).astimezone(
        ZoneInfo("America/New_York")
    ).strftime("%Y-%m-%d %H:%M ET")


def harness_arguments(
    harness: str, *, model: str | None = None, resume: str | None = None,
    extra: Sequence[str] = (),
) -> tuple[str, ...]:
    """Build harness-specific arguments; explicit extras retain user configuration."""
    if not _KIND.fullmatch(harness):
        raise AgentDeliveryError("harness must be a Herdr agent kind")
    if any(not value or "\0" in value for value in extra):
        raise AgentDeliveryError("harness arguments must be nonempty and contain no NUL")
    args: list[str] = []
    if harness == "codex":
        if resume:
            args.extend(("resume", resume))
        args.append("--no-alt-screen")
        if model:
            args.extend(("--model", model))
    elif harness == "claude":
        if resume:
            args.extend(("--resume", resume))
        if model:
            args.extend(("--model", model))
    elif harness == "muse":
        if model:
            args.extend(("--model", model))
        if resume is not None:
            args.extend(extra)
            args.extend(("resume", resume))
            extra = ()
    elif model is not None or resume is not None:
        raise AgentDeliveryError("model and resume presets support codex/claude/muse; use harness arguments for other kinds")
    if any("\0" in value for value in args):
        raise AgentDeliveryError("harness arguments must contain no NUL")
    return tuple((*args, *extra))


def environment_entries(values: Sequence[str]) -> tuple[str, ...]:
    """Validate literal ``KEY=VALUE`` entries for a newly created terminal."""
    entries: list[str] = []
    for entry in values:
        name, separator, value = entry.partition("=")
        if not separator:
            raise AgentDeliveryError("environment entry must use KEY=VALUE")
        if "\0" in name or _ENVIRONMENT_NAME.fullmatch(name) is None:
            raise AgentDeliveryError(
                "environment variable name must match [A-Za-z_][A-Za-z0-9_]*"
            )
        if "\0" in value:
            raise AgentDeliveryError("environment variable value must contain no NUL")
        entries.append(entry)
    return tuple(entries)


#: Seconds after the newest confirmed prompt delivery during which an idle agent counts as ready
#: only once `wait` has seen it busy. A delivery is confirmed when the prompt has left the composer,
#: which can precede the harness visibly starting its turn.
DELIVERY_SETTLE_SECONDS = 10.0

#: A status row's ``effective_args_error`` without ``--show-argv`` (#2558):
#: the reason itself can quote a launch value.
EFFECTIVE_ARGS_REFUSED = (
    "the next launch would refuse these launch arguments; status --show-argv names the reason"
)

#: Record key for the one-line purpose (#1342 agent-purpose-line), an
#: extension key like ``standing``: display-only, never sent to the harness.
PURPOSE = "purpose"
#: Longest purpose line, in characters.
PURPOSE_MAX_CHARS = 200
#: Extension key for a slot-owner bind that still refused after its
#: retries (#1604 start-bind-retry-loud): the last refusal reason only,
#: as the Rust edition stores it. The slot is the record's own and the
#: remedy is derived from the current name; a successful bind removes
#: the key. Not ``startup_warning`` (the harness's own startup note) or
#: ``error`` (a failed launch's), so both keep their meanings.
SLOT_OWNER_OWED = "slot_owner_owed"
#: Longest owed-bind reason kept, in characters.
SLOT_OWNER_OWED_MAX_CHARS = 2000


def validated_purpose(text: str) -> str:
    """Validate a purpose the caller typed: nonempty, single line, bounded."""
    text = text.strip()
    if not text or "\n" in text or "\r" in text:
        raise AgentDeliveryError("purpose must be a nonempty single line")
    if len(text) > PURPOSE_MAX_CHARS:
        raise AgentDeliveryError(f"purpose must be at most {PURPOSE_MAX_CHARS} characters")
    return text


def _cleaned_purpose(text: str) -> str | None:
    collapsed = " ".join(text.split())
    try:
        return validated_purpose(collapsed)
    except AgentDeliveryError:
        try:
            return validated_purpose(collapsed[:PURPOSE_MAX_CHARS])
        except AgentDeliveryError:
            return None


def purpose_from_brief(brief: str) -> str | None:
    """The brief's first meaningful line, as a purpose."""
    for line in brief.splitlines():
        candidate = line.strip().lstrip("#-*> ")
        if not candidate or candidate.startswith("```"):
            continue
        if candidate.startswith("[from "):
            continue
        purpose = _cleaned_purpose(candidate)
        if purpose is not None:
            return purpose
    return None


def resolve_purpose(
    explicit: str | None, slot: str | None, brief: str | None,
) -> str | None:
    """Explicit ``--purpose``, then the slot's purpose, then the brief's."""
    if explicit is not None:
        return explicit
    if slot is not None:
        purpose = _cleaned_purpose(slot)
        if purpose is not None:
            return purpose
    return purpose_from_brief(brief) if brief is not None else None


def _latest_confirmed_delivery(queue: Path) -> float | None:
    """Return the newest `confirmed_at` among processed queue entries, or None."""
    latest: float | None = None
    try:
        entries = list((queue / "processed").iterdir())
    except OSError:
        return None
    for entry in entries:
        if entry.suffix != ".json":
            continue
        try:
            document = json.loads(entry.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        value = document.get("confirmed_at") if isinstance(document, dict) else None
        if isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value):
            latest = float(value) if latest is None else max(latest, float(value))
    return latest

@dataclass
class AgentRecord:
    """Versioned launch identity for managed interactive agents."""
    name: str
    token: str
    harness: str
    cwd: str
    created_at: float
    schema: int = 1
    lifecycle: str = "starting"
    workspace_id: str | None = None
    tab_id: str | None = None
    pane_id: str | None = None
    session_agent: str | None = None
    session_value: str | None = None
    model: str | None = None
    model_override: str | None = None
    args_override: list[str] | None = None
    user_args: list[str] | None = None
    resolved_model: str | None = None
    resume: str | None = None
    arguments: list[str] = field(default_factory=list)
    startup_warning: str | None = None
    effective_reasoning_effort: str | None = None
    error: str | None = None
    goal: str | None = None
    goal_delivery: str | None = None
    goal_session_id: str | None = None
    goal_command: list[str] | None = None
    goal_messages: dict[str, str] = field(default_factory=dict)
    goal_message_id: str | None = None
    adapter: str = "herdr"
    mode: str = "interactive"
    backend: str = "herdr"
    paused: bool = False
    runtime_home: str | None = None
    pane_reported_by_agentctl: bool = False
    custom_process_identity: CustomProcessIdentity | None = None
    foreign_shell_identity: CustomProcessIdentity | None = None
    #: Herdr terminal the pane held when agentctl anchored this record.
    terminal_id: str | None = None
    #: Kernel identity of the harness process anchored at start, adopt or anchor.
    harness_identity: CustomProcessIdentity | None = None
    #: Earlier names, oldest first: ``{"name", "renamed_at", "journal_id"}``.
    name_history: list[dict[str, object]] = field(default_factory=list)
    #: Which pinning rule produced ``harness_identity``; only ``ANCHOR_RULE`` anchors count.
    anchor_rule: int | None = None
    #: Earlier names evicted from the capped ``name_history``, kept for liveness lookups.
    former_names: list[str] = field(default_factory=list)
    #: A reported or explicitly selected native conversation; never a routing anchor.
    native_session: dict[str, str] | None = None
    profile: str | None = None
    #: The directory whose profile file governs a headless lane, settled
    #: at its Rust start before a slot could move it (#3328 review).
    #: This edition only carries and validates it; it drives no wrapper.
    configuration_root: str | None = None
    reasoning_effort: str | None = None
    #: Effective owner-declared off-limits paths at the last launch (#2163).
    masked_paths: list[str] = field(default_factory=list)
    #: Per-agent masked-path override winning over the profile (#2163).
    masked_paths_override: list[str] | None = None
    slot: str | None = None
    slot_project: str | None = None
    slot_isolation: str | None = None
    #: The slot directory (#3195); an Eden cwd is its mount outside it.
    slot_path: str | None = None
    slot_checkout_alias: str | None = None
    #: Names only; environment values stay in the owner's private profile.
    environment_names: list[str] = field(default_factory=list)

    @property
    def harness_anchor(self) -> CustomProcessIdentity | None:
        """The pinned harness process, if the current pinning rule produced it."""
        return self.harness_identity if self.anchor_rule == ANCHOR_RULE else None

    @property
    def launch_spec(self) -> dict[str, object] | None:
        """The replayable launch spec, when start, adopt, anchor or revive captured one."""
        value = self._unknown.get(launch_spec.FIELD)
        return cast(dict[str, object], value) if isinstance(value, dict) else None

    def set_launch_spec(self, spec: dict[str, object] | None) -> None:
        """Store or drop the spec; it is kept beside unknown keys so absent stays absent."""
        if spec is None:
            self._unknown.pop(launch_spec.FIELD, None)
        else:
            self._unknown[launch_spec.FIELD] = launch_spec.validate(
                spec, harness=self.harness, label=f"agent {self.name!r}",
            )
    @property
    def purpose(self) -> str | None:
        """What this agent is for (#1342), when a purpose is recorded."""
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            if isinstance(extensions, dict):
                value = extensions.get(PURPOSE)
                return value if isinstance(value, str) else None
            return None
        value = self._unknown.get(PURPOSE)
        return value if isinstance(value, str) else None

    @property
    def pinned_explicit(self) -> bool | None:
        """The explicit pinned flag (#917), when the record carries
        one: the flat record's, or a nested row's extensions. Only a
        boolean is a pin, so a number or a string leaves it unset."""
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            value = extensions.get("pinned") if isinstance(extensions, dict) else None
        else:
            value = self._unknown.get("pinned")
        return value if type(value) is bool else None

    @property
    def viewer_tab(self) -> str | None:
        """The Herdr tab viewing this agent (#3091), when one is named:
        a headless console lives here, never in ``pane_id``."""
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            if isinstance(extensions, dict):
                value = extensions.get("viewer_tab_id")
                return value if isinstance(value, str) and value else None
            return None
        value = self._unknown.get("viewer_tab_id")
        return value if isinstance(value, str) and value else None

    def set_purpose(self, purpose: str | None) -> None:
        """Record or clear the purpose; no purpose carries no key."""
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            if not isinstance(extensions, dict):
                extensions = {}
                self._nested_storage["extensions"] = extensions
            if purpose is None:
                extensions.pop(PURPOSE, None)
            else:
                extensions[PURPOSE] = purpose
        elif purpose is None:
            self._unknown.pop(PURPOSE, None)
        else:
            self._unknown[PURPOSE] = purpose

    @property
    def slot_owner_owed(self) -> str | None:
        """Why this running agent's slot-owner bind is still owed (#1604).

        Only a running slotted record owes one: a stopped or failed lane
        has no live harness to bind, whatever an older write left.
        """
        if self.lifecycle != "running" or self.slot is None:
            return None
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            value = extensions.get(SLOT_OWNER_OWED) if isinstance(extensions, dict) else None
        else:
            value = self._unknown.get(SLOT_OWNER_OWED)
        return value if isinstance(value, str) and value else None

    def slot_owner_owed_row(self) -> dict[str, object] | None:
        """``slot_owner_owed`` as status and doctor report it, with the
        exact remedy for the agent's current name."""
        reason = self.slot_owner_owed
        if reason is None:
            return None
        return {"slot": self.slot, "reason": reason,
                "remedy": f"agentctl rebind-slot {self.name}"}

    def set_slot_owner_owed(self, reason: str | None) -> None:
        """Record the owed bind's last reason, or clear it; no key when bound."""
        kept = None if reason is None else reason[:SLOT_OWNER_OWED_MAX_CHARS]
        if self._nested_storage is not None:
            extensions = self._nested_storage.get("extensions")
            if not isinstance(extensions, dict):
                extensions = {}
                self._nested_storage["extensions"] = extensions
            if kept is None:
                extensions.pop(SLOT_OWNER_OWED, None)
            else:
                extensions[SLOT_OWNER_OWED] = kept
        elif kept is None:
            self._unknown.pop(SLOT_OWNER_OWED, None)
        else:
            self._unknown[SLOT_OWNER_OWED] = kept

    _unknown: dict[str, object] = field(default_factory=dict, init=False, repr=False)
    _nested_storage: dict[str, object] | None = field(
        default=None, init=False, repr=False,
    )
    _session_source: str | None = field(default=None, init=False, repr=False)
    # A revive candidate is saved through its pinned directory, never through NAME.
    _storage: tuple[Path, int, int] | None = field(default=None, init=False, repr=False)

    def to_document(self) -> dict[str, object]:
        """Serialize in the decoded row's schema without duplicating launch intent."""
        if self._nested_storage is not None:
            return self._nested_document()
        document = asdict(self)
        document.pop("_unknown")
        document.pop("_nested_storage")
        document.pop("_session_source")
        document.pop("_storage")
        if self._unknown.keys() & document.keys():
            raise AgentDeliveryError("unknown agent metadata conflicts with a known schema field")
        # Rust skips the key when unset (#2558); a null here would change
        # every stored row's shape for older readers.
        if document.get("args_override") is None:
            document.pop("args_override", None)
        if document.get("user_args") is None:
            document.pop("user_args", None)
        if document.get("configuration_root") is None:
            document.pop("configuration_root", None)
        document.update(self._unknown)
        return document

    def _nested_document(self) -> dict[str, object]:
        """Update mutable fields while retaining one canonical nested LaunchSpec."""
        assert self._nested_storage is not None
        document = copy.deepcopy(self._nested_storage)
        launch_value = document.get("launch")
        if not isinstance(launch_value, dict):  # pragma: no cover - decode invariant
            raise AgentDeliveryError("nested agent record lost its launch specification")
        launch = cast(dict[str, object], launch_value)
        argv = launch.get("argv")
        projection = {
            "harness": self.harness,
            "cwd": self.cwd,
            "adapter": self.adapter,
            "mode": self.mode,
            "backend": self.backend,
            "model": self.model,
            "resume": self.resume,
            "runtime_home": self.runtime_home,
        }
        if any(launch.get(key) != value for key, value in projection.items()) or (
            not isinstance(argv, list) or list(argv[1:]) != self.arguments
        ):
            raise AgentDeliveryError(
                "decoded nested launch intent changed; migrate through a canonical writer"
            )
        document.update({
            "name": self.name,
            "token": self.token,
            "created_at": self.created_at,
            "lifecycle": self.lifecycle,
            "workspace_id": self.workspace_id,
            "tab_id": self.tab_id,
            "pane_id": self.pane_id,
            "startup_warning": self.startup_warning,
            "effective_reasoning_effort": self.effective_reasoning_effort,
            "error": self.error,
            "paused": self.paused,
            "pane_reported_by_agentctl": self.pane_reported_by_agentctl,
            "foreign_shell_identity": (
                None if self.foreign_shell_identity is None
                else asdict(self.foreign_shell_identity)
            ),
        })
        # A captured model joins the row; an uncaptured one adds no key, so a
        # row written before #1340 round-trips byte-identically.
        if self.resolved_model is not None:
            document["resolved_model"] = self.resolved_model
        if self.model_override is not None:
            document["model_override"] = self.model_override
        if self.args_override is not None:
            document["args_override"] = list(self.args_override)
        else:
            document.pop("args_override", None)
        if self.user_args is not None:
            document["user_args"] = list(self.user_args)
        else:
            document.pop("user_args", None)
        if self.masked_paths:
            document["masked_paths"] = list(self.masked_paths)
        if self.masked_paths_override is not None:
            document["masked_paths_override"] = list(self.masked_paths_override)
        custom_identity = (
            None if self.custom_process_identity is None
            else asdict(self.custom_process_identity)
        )
        if document["schema"] == "agentctl-session/v2":
            document.update({
                "session_agent": self.session_agent,
                "session_value": self.session_value,
                "goal": self.goal,
                "goal_delivery": self.goal_delivery,
                "goal_session_id": self.goal_session_id,
                "goal_command": self.goal_command,
                "goal_messages": dict(self.goal_messages),
                "goal_message_id": self.goal_message_id,
                "custom_process_identity": custom_identity,
            })
        else:
            native: dict[str, object] | None = (
                None if self.session_value is None else {
                    "schema": "agentctl-native-session/v1",
                    "agent": self.session_agent or self.harness,
                    "value": self.session_value,
                    "source": self._session_source or "observed",
                }
            )
            goal: dict[str, object] = {
                "schema": "agentctl-goal/v1",
                "objective": self.goal,
                "message_id": self.goal_message_id,
                "native_command": self.goal_command,
            }
            # Keys a newer agentctl added to these objects stay while the object's own fields
            # are unchanged; a new session or goal drops them (#813).
            document["native_session"] = _keep_unknown(
                native, self._nested_storage.get("native_session"), _NATIVE_FIELDS,
            )
            document["goal"] = _keep_unknown(
                goal, self._nested_storage.get("goal"), _GOAL_FIELDS,
            )
            document["custom_process_identity"] = custom_identity
        return document

    @classmethod
    def load(cls, path: Path, name: str) -> AgentRecord:
        """Reject malformed or non-private state before using any recorded identity."""
        value = agent._read_queue_json(str(path), "agent record", require_private=True)
        return cls._from_value(value, path, name)

    @classmethod
    def _load_for_scan(cls, path: Path, name: str) -> AgentRecord:
        """Read one record for a registry-wide session scan (#2731).

        This edition drives Herdr only, so the ordinary loader refuses
        wrapper, cloud, and tmux records; a scan that skipped them
        could hand their session to another lane and never show their
        own row. A scan reader accepts exactly those real adapters
        (nested tmux included) and nothing else the loader refuses.
        Never use it to drive a runtime.
        """
        value = agent._read_queue_json(str(path), "agent record", require_private=True)
        return cls._from_value(value, path, name, registry_scan=True)

    @classmethod
    def _from_value(cls, value: object, path: Path, name: str, *, registry_scan: bool = False) -> AgentRecord:
        """Validate an already identity-bound record value."""
        # Errors name the record path as it may be shown: revive reads
        # records from token-bearing paths (.revives/<token>/new, archive).
        shown = agent.display_path(str(path))
        if not isinstance(value, dict):
            raise AgentDeliveryError(f"invalid agent record: {shown}")
        source = cast(dict[str, object], value)
        nested_storage: dict[str, object] | None = None
        nested_session_source: str | None = None
        if source.get("schema") in _NESTED_SESSION_SCHEMAS:
            nested_storage = copy.deepcopy(source)
            if source.get("schema") == "agentctl-session/v3":
                native = source.get("native_session")
                if isinstance(native, dict):
                    candidate = native.get("source")
                    if isinstance(candidate, str):
                        nested_session_source = candidate
            else:
                nested_session_source = (
                    "observed" if source.get("session_value") is not None
                    else "asserted" if source.get("goal_session_id") is not None
                    else None
                )
            document = cls._normalize_nested_storage(source, path, registry_scan=registry_scan)
        else:
            document = source
        for key in ("name", "token", "harness", "cwd", "lifecycle"):
            if not isinstance(document.get(key), str) or not document[key]:
                raise AgentDeliveryError(f"invalid agent record field {key}: {shown}")
        for key in ("workspace_id", "tab_id", "pane_id", "session_agent", "session_value", "model", "model_override", "resolved_model", "resume", "startup_warning", "effective_reasoning_effort", "error", "goal", "goal_delivery", "goal_session_id", "goal_message_id", "profile", "reasoning_effort", "slot", "slot_project", "slot_isolation", "slot_path", "slot_checkout_alias", "configuration_root"):
            if document.get(key) is not None and not isinstance(document[key], str):
                raise AgentDeliveryError(f"invalid agent record field {key}: {shown}")
        created = document.get("created_at")
        args = document.get("arguments")
        goal_command = document.get("goal_command")
        if (document.get("schema") != 1 or isinstance(document.get("schema"), bool)
            or document["name"] != name or not isinstance(created, (int, float))
            or isinstance(created, bool) or not math.isfinite(created)
            or re.fullmatch(r"[a-z0-9-]{1,80}", str(document["token"])) is None
            or not isinstance(args, list) or any(not isinstance(item, str) for item in args)):
            raise AgentDeliveryError(f"invalid agent record: {shown}")
        if goal_command is not None and (not isinstance(goal_command, list) or not goal_command
            or any(not isinstance(item, str) or not item or "\0" in item for item in goal_command)):
            raise AgentDeliveryError(f"invalid goal command in agent record: {shown}")
        goals = document.get("goal_messages", {})
        if not isinstance(goals, dict) or any(not isinstance(key, str) or agent._MESSAGE_ID.fullmatch(key) is None
            or not isinstance(value, str) or not value for key, value in goals.items()):
            raise AgentDeliveryError(f"invalid goal messages in agent record: {shown}")
        goal_message_id = document.get("goal_message_id")
        if goal_message_id is not None and (not isinstance(goal_message_id, str) or agent._MESSAGE_ID.fullmatch(goal_message_id) is None):
            raise AgentDeliveryError(f"invalid goal message id in agent record: {shown}")
        warning = document.get("startup_warning")
        effective_effort = document.get("effective_reasoning_effort")
        if (isinstance(warning, str)
                and (len(warning) > 256 or not warning.isascii()
                     or any(character in warning for character in "\r\n\0"))):
            raise AgentDeliveryError(f"invalid startup warning in agent record: {shown}")
        # The effort Muse said it fell back to: only its shape is checked, as when it was read
        # from the screen, so an effort agentctl does not know never makes the record unreadable.
        if isinstance(effective_effort, str) and not muse_effort_word(effective_effort):
            raise AgentDeliveryError(f"invalid effective reasoning effort in agent record: {shown}")
        # The model the harness recorded (#1340): only its shape is checked,
        # as when it was captured, so an unknown model never makes the record
        # unreadable.
        resolved_model = document.get("resolved_model")
        if isinstance(resolved_model, str) and (
            not resolved_model or len(resolved_model) > 256 or "\0" in resolved_model
        ):
            raise AgentDeliveryError(f"invalid resolved model in agent record: {shown}")
        for key in ("args_override", "user_args"):
            value = document.get(key)
            if value is not None and (
                not isinstance(value, list)
                or any(not isinstance(item, str) for item in value)
            ):
                raise AgentDeliveryError(f"invalid {key} in agent record: {shown}")
        override = document.get("args_override")
        if override is not None and (
            not isinstance(override, list)
            or any(not isinstance(item, str) for item in override)
        ):
            raise AgentDeliveryError(f"invalid args override in agent record: {shown}")
        known = {key for key, field_info in cls.__dataclass_fields__.items() if field_info.init}
        fields = {key: document[key] for key in known if key in document}
        adapters: tuple[str, ...] = ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay", "turn-runner")
        if registry_scan:
            adapters += ("tmux", "tmux-foreign", "harness-wrapper", "agentcloud")
        if document.get("adapter", "herdr") not in adapters:
            raise AgentDeliveryError(f"unsupported runtime adapter in {shown}")
        if document.get("mode", "interactive") not in ("interactive", "headless"):
            raise AgentDeliveryError(f"invalid execution mode in {shown}")
        if document.get("backend", "herdr") not in (("herdr", "tmux", "none") if registry_scan else ("herdr", "tmux")):
            raise AgentDeliveryError(f"invalid terminal backend in {shown}")
        if not isinstance(document.get("paused", False), bool):
            raise AgentDeliveryError(f"invalid pause state in {shown}")
        if not isinstance(document.get("pane_reported_by_agentctl", False), bool):
            raise AgentDeliveryError(f"invalid pane report ownership in {shown}")
        def process_identity(key: str) -> CustomProcessIdentity | None:
            raw_identity = document.get(key)
            if raw_identity is None:
                return None
            # A key a newer agentctl added is ignored: an identity is compared with one observed
            # afresh (#809 chat-bridge-json-forward-compat).
            if (not isinstance(raw_identity, dict)
                    or not {
                        "version", "boot_id", "pid", "starttime_ticks",
                        "executable_device", "executable_inode",
                    } <= set(raw_identity)):
                raise AgentDeliveryError(f"invalid {key.replace('_', ' ')} in {shown}")
            identity = cast(dict[str, object], raw_identity)
            integers = [
                identity.get("version"), identity.get("pid"),
                identity.get("starttime_ticks"), identity.get("executable_device"),
                identity.get("executable_inode"),
            ]
            boot_id = identity.get("boot_id")
            if (any(not isinstance(value, int) or isinstance(value, bool) for value in integers)
                    or identity.get("version") != 1
                    or not isinstance(boot_id, str)
                    or re.fullmatch(
                        r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
                        boot_id,
                    ) is None
                    or not 1 <= cast(int, identity["pid"]) <= 2_147_483_647
                    or not 1 <= cast(int, identity["starttime_ticks"]) <= _MAX_U64
                    or not 1 <= cast(int, identity["executable_device"]) <= _MAX_U64
                    or not 1 <= cast(int, identity["executable_inode"]) <= _MAX_U64):
                raise AgentDeliveryError(f"invalid {key.replace('_', ' ')} in {shown}")
            return CustomProcessIdentity(
                version=1, boot_id=boot_id, pid=cast(int, identity["pid"]),
                starttime_ticks=cast(int, identity["starttime_ticks"]),
                executable_device=cast(int, identity["executable_device"]),
                executable_inode=cast(int, identity["executable_inode"]),
            )
        custom_identity = process_identity("custom_process_identity")
        foreign_shell_identity = process_identity("foreign_shell_identity")
        harness_identity = process_identity("harness_identity")
        if custom_identity is not None:
            fields["custom_process_identity"] = custom_identity
        if foreign_shell_identity is not None:
            fields["foreign_shell_identity"] = foreign_shell_identity
        if harness_identity is not None:
            fields["harness_identity"] = harness_identity
        terminal_id = document.get("terminal_id")
        if terminal_id is not None and (
                not isinstance(terminal_id, str) or not terminal_id
                or len(terminal_id) > 128 or not terminal_id.isascii()):
            raise AgentDeliveryError(f"invalid terminal id in {shown}")
        fields["name_history"] = _name_history(document.get("name_history", []), path)
        anchor_rule = document.get("anchor_rule")
        if anchor_rule is not None and (isinstance(anchor_rule, bool) or not isinstance(anchor_rule, int)):
            raise AgentDeliveryError(f"invalid anchor rule in {shown}")
        fields["anchor_rule"] = anchor_rule
        former = document.get("former_names", [])
        if (not isinstance(former, list) or len(former) > _MAX_FORMER_NAMES
                or any(not isinstance(item, str) or not _NAME.fullmatch(item) for item in former)
                or len(set(former)) != len(former)):
            raise AgentDeliveryError(f"invalid former names in {shown}")
        fields["former_names"] = list(former)
        selected_profile = document.get("profile")
        if selected_profile is not None and (not isinstance(selected_profile, str) or not _NAME.fullmatch(selected_profile)):
            raise AgentDeliveryError(f"invalid profile in {shown}")
        slot_name = document.get("slot")
        if slot_name is not None and (not isinstance(slot_name, str) or not slot_name or "\0" in slot_name):
            raise AgentDeliveryError(f"invalid slot in {shown}")
        project = document.get("slot_project")
        if project is not None and (not isinstance(project, str) or not Path(project).is_absolute() or "\0" in project):
            raise AgentDeliveryError(f"invalid slot project in {shown}")
        if document.get("slot_isolation") not in (None, "userns", "cgroup", "root"):
            raise AgentDeliveryError(f"invalid slot isolation in {shown}")
        for key in ("slot_path", "slot_checkout_alias", "configuration_root"):
            held = document.get(key)
            if held is not None and (not isinstance(held, str) or not Path(held).is_absolute() or "\0" in held):
                raise AgentDeliveryError(f"invalid {key} in {shown}")
        if document.get("reasoning_effort") not in (None, "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"):
            raise AgentDeliveryError(f"invalid reasoning effort in {shown}")
        names = document.get("environment_names", [])
        if (not isinstance(names, list) or any(not isinstance(item, str) or not _ENVIRONMENT_NAME.fullmatch(item) for item in names)
                or len(set(names)) != len(names)):
            raise AgentDeliveryError(f"invalid environment names in {shown}")
        fields["environment_names"] = list(names)
        native = document.get("native_session")
        if native is not None:
            if (not isinstance(native, dict) or not {"schema", "agent", "value", "source"} <= set(native)
                    or native.get("schema") != "agentctl-native-session/v1"
                    or native.get("agent") != document["harness"]
                    or native.get("source") not in ("observed", "asserted")
                    or not isinstance(native.get("value"), str) or not native["value"] or "\0" in native["value"]):
                raise AgentDeliveryError(f"invalid native session in {shown}")
            if (document.get("resume") not in (None, native["value"])
                    or document.get("session_value") not in (None, native["value"])
                    or document.get("session_agent") not in (None, document["harness"])):
                raise AgentDeliveryError(f"conflicting native session in {shown}")
            fields["native_session"] = dict(native)
        if (custom_identity is not None
                and ((document.get("adapter", "herdr"), document.get("harness"))
                     not in (("herdr-pane", "muse"), ("herdr-relay", "claude"), ("herdr-relay", "codex"), ("herdr-relay", "muse"))
                     or not isinstance(document.get("pane_id"), str)
                     or not document["pane_id"])):
            raise AgentDeliveryError(
                f"custom process identity requires a Muse herdr-pane or a herdr-relay in {shown}"
            )
        if (foreign_shell_identity is not None
                and (document.get("adapter", "herdr") not in (("herdr-foreign", "tmux-foreign") if registry_scan else ("herdr-foreign",))
                     or not isinstance(document.get("pane_id"), str)
                     or not document["pane_id"])):
            raise AgentDeliveryError(
                f"foreign shell identity requires a herdr-foreign pane in {shown}"
            )
        home = document.get("runtime_home")
        if home is not None and (not isinstance(home, str) or not Path(home).is_absolute()):
            raise AgentDeliveryError(f"invalid runtime directory in {shown}")
        spec = document.get(launch_spec.FIELD)
        if spec is not None:
            launch_spec.validate(spec, harness=cast(str, document["harness"]), label=str(path))
        record = cls(**fields)  # type: ignore[arg-type]
        record._unknown = {key: value for key, value in document.items() if key not in known}
        record._nested_storage = nested_storage
        record._session_source = nested_session_source
        return record

    @classmethod
    def _normalize_nested_storage(
        cls, document: dict[str, object], path: Path, *, registry_scan: bool = False,
    ) -> dict[str, object]:
        """Decode v2/v3 rows at the boundary while leaving launch data canonical.

        A key a newer agentctl added (#813 agent-record-schema-forward-compat) is read around:
        it stays out of the flat record and is written back from the nested storage. A second
        launch or session authority at the top is refused, never kept.
        """
        schema = document.get("schema")
        expected = _nested_expected(schema)
        second_authority = {
            key for key in document
            if key not in expected and key in (
                _NESTED_LAUNCH_FIELDS | {"permission_mode", "arguments"}
                | _NESTED_V2_FIELDS | _NESTED_V3_FIELDS
            )
        }
        # `resolved_model` (#1340) is the one common key a row written before
        # it may lack; every other common key is required as before.
        if not (expected - {"resolved_model", "model_override", "args_override", "user_args", "masked_paths", "masked_paths_override"}) <= set(document) or second_authority:
            raise AgentDeliveryError(f"invalid agent record {schema} fields: {agent.display_path(str(path))}")
        launch_value = document.get("launch")
        if not isinstance(launch_value, dict):
            raise AgentDeliveryError(f"invalid agent record launch specification: {agent.display_path(str(path))}")
        launch = cast(dict[str, object], launch_value)
        launch_fields = set(_NESTED_LAUNCH_FIELDS)
        if launch.get("schema") == "agentctl-launch/v2":
            launch_fields.add("permission_mode")
        elif launch.get("schema") not in _NESTED_LAUNCH_SCHEMAS:
            raise AgentDeliveryError(f"invalid agent record launch schema: {agent.display_path(str(path))}")
        if not launch_fields <= set(launch):
            raise AgentDeliveryError(f"invalid agent record launch fields: {agent.display_path(str(path))}")
        lifecycle = document.get("lifecycle")
        if lifecycle not in {
            "starting", "running", "stopping", "stopped",
            "launch_failed", "adopt_failed",
        }:
            raise AgentDeliveryError(f"invalid agent record lifecycle: {agent.display_path(str(path))}")
        harness = launch.get("harness")
        cwd = launch.get("cwd")
        adapter = launch.get("adapter")
        mode = launch.get("mode")
        backend = launch.get("backend")
        ownership = launch.get("runtime_ownership")
        profile = launch.get("profile")
        permission_mode = launch.get("permission_mode")
        # Nested tmux rows are real Rust records; only a registry scan
        # reads them here, with the Rust backend-matches-adapter rule.
        backend_matches = (
            backend == "tmux" if adapter in ("tmux", "tmux-foreign") and registry_scan
            else adapter in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay")
            and backend == "herdr")
        foreign = adapter in ("herdr-foreign", "tmux-foreign")
        if (not isinstance(harness, str) or _KIND.fullmatch(harness) is None
                or not isinstance(cwd, str) or not Path(cwd).is_absolute()
                or not backend_matches or mode != "interactive"
                or profile is not None
                    and (not isinstance(profile, str) or not profile or "\0" in profile)
                or permission_mode is not None
                or launch.get("runtime_home") is not None):
            raise AgentDeliveryError(
                f"invalid nested interactive launch contract: {agent.display_path(str(path))}"
            )
        if ((foreign and ownership != "foreign")
                or (not foreign and ownership != "owned")
                or (adapter == "herdr-pane" and harness != "muse")
                or (adapter == "herdr-relay" and harness not in RELAY_HARNESSES)):
            raise AgentDeliveryError(
                f"inconsistent launch ownership or adapter: {agent.display_path(str(path))}"
            )
        for field_name in ("model", "resume"):
            field_value = launch.get(field_name)
            if (field_value is not None
                    and (not isinstance(field_value, str)
                         or not field_value or "\0" in field_value)):
                raise AgentDeliveryError(
                    f"invalid agent record launch {field_name}: {agent.display_path(str(path))}"
                )
        argv = launch.get("argv")
        environment_names = launch.get("environment_names")
        if (not isinstance(argv, list)
                or any(not isinstance(item, str) or not item or "\0" in item for item in argv)
                or not isinstance(environment_names, list)
                or any(not isinstance(item, str)
                       or _ENVIRONMENT_NAME.fullmatch(item) is None
                       for item in environment_names)):
            raise AgentDeliveryError(f"invalid agent record launch vector: {agent.display_path(str(path))}")
        executable = launch.get("executable")
        if executable is not None and (
            not isinstance(executable, dict)
            or not {"path", "device", "inode"} <= set(executable)
            or not isinstance(executable.get("path"), str)
            or not os.path.isabs(cast(str, executable["path"]))
            or any(not isinstance(executable.get(key), int)
                   or isinstance(executable.get(key), bool)
                   or cast(int, executable[key]) <= 0
                   for key in ("device", "inode"))
        ):
            raise AgentDeliveryError(
                f"invalid agent record launch executable identity: {agent.display_path(str(path))}"
            )
        expected_program = (
            cast(dict[str, object], executable).get("path")
            if isinstance(executable, dict) else harness
        )
        if ((foreign and argv)
                or (not foreign and (not argv or argv[0] != expected_program))):
            raise AgentDeliveryError(f"invalid agent record launch argv: {agent.display_path(str(path))}")
        if adapter in ("herdr", "herdr-pane", "herdr-relay", "tmux"):
            try:
                structured = harness_arguments(
                    harness,
                    model=cast(str | None, launch.get("model")),
                    resume=cast(str | None, launch.get("resume")),
                )
            except AgentDeliveryError as exc:
                raise AgentDeliveryError(
                    f"invalid nested launch presets in {agent.display_path(str(path))}: {exc}"
                ) from exc
            if tuple(argv[1:1 + len(structured)]) != structured:
                raise AgentDeliveryError(
                    f"nested launch argv contradicts model or resume: {agent.display_path(str(path))}"
                )
        if document.get("runner_identity") is not None:
            raise AgentDeliveryError(
                f"interactive nested record cannot contain runner identity: {agent.display_path(str(path))}"
            )
        if (adapter in ("herdr-pane", "herdr-relay")
                and lifecycle in {"running", "stopping", "stopped"}
                and document.get("custom_process_identity") is None):
            raise AgentDeliveryError(
                f"active nested Muse record has no runtime process identity: {agent.display_path(str(path))}"
            )
        extensions = document.get("extensions")
        if not isinstance(extensions, dict) or any(
            not isinstance(key, str) or key in expected or key in launch_fields
            for key in extensions
        ):
            raise AgentDeliveryError(f"invalid agent record extensions: {agent.display_path(str(path))}")
        normalized = {
            key: value for key, value in document.items()
            if key in expected
            and key not in {"schema", "launch", "extensions", "native_session"}
        }
        normalized.update({
            "schema": 1,
            "harness": launch.get("harness"),
            "cwd": launch.get("cwd"),
            "adapter": launch.get("adapter"),
            "mode": launch.get("mode"),
            "backend": launch.get("backend"),
            "model": launch.get("model"),
            "resume": launch.get("resume"),
            "arguments": list(argv[1:]),
            "runtime_home": launch.get("runtime_home"),
            "profile": launch.get("profile"),
            "environment_names": list(environment_names),
        })
        if schema == "agentctl-session/v3":
            native = document.get("native_session")
            if native is None:
                normalized.update({
                    "session_agent": None,
                    "session_value": None,
                    "goal_session_id": None,
                })
            elif (isinstance(native, dict)
                    and _NATIVE_FIELDS <= set(native)
                    and native.get("schema") == "agentctl-native-session/v1"
                    and native.get("source") in ("observed", "asserted")
                    and native.get("agent") == harness
                    and isinstance(native.get("value"), str)
                    and bool(native.get("value"))):
                normalized.update({
                    "session_agent": native.get("agent"),
                    "session_value": native.get("value"),
                    "goal_session_id": native.get("value"),
                    "native_session": dict(native),
                })
            else:
                raise AgentDeliveryError(f"invalid agent record native session: {agent.display_path(str(path))}")
            goal = document.get("goal")
            if (not isinstance(goal, dict)
                    or not _GOAL_FIELDS <= set(goal)
                    or goal.get("schema") != "agentctl-goal/v1"):
                raise AgentDeliveryError(f"invalid agent record goal state: {agent.display_path(str(path))}")
            normalized.update({
                "goal": goal.get("objective"),
                "goal_delivery": None,
                "goal_command": goal.get("native_command"),
                "goal_messages": {},
                "goal_message_id": goal.get("message_id"),
            })
        else:
            observed = normalized.get("session_value")
            asserted = normalized.get("goal_session_id")
            session_agent = normalized.get("session_agent")
            if (observed is not None and asserted is not None
                    and observed != asserted):
                raise AgentDeliveryError(
                    f"contradictory native session identities in {agent.display_path(str(path))}"
                )
            if (observed is not None
                    and (session_agent != harness
                         or not isinstance(observed, str) or not observed)):
                raise AgentDeliveryError(
                    f"invalid native session identity in {agent.display_path(str(path))}"
                )
        return normalized

    def target(self, expected_workspace: str | None = None) -> agent.Target:
        """Pin the exact pane and, when available at launch, its durable session."""
        if not self.pane_id:
            raise AgentDeliveryError(f"agent {self.name!r} has no confirmed pane; inspect its launch error")
        return agent.Target(
            pane_id=self.pane_id,
            session_agent=(
                self.session_agent if self._session_source != "asserted" else None
            ),
            session_value=(
                self.session_value if self._session_source != "asserted" else None
            ),
            expected_agent=self.harness,
            expected_cwd=self.cwd,
            expected_workspace=expected_workspace,
        )


@dataclass(frozen=True)
class _DeadPaneProof:
    """One exact absent-agent, one-pane-tab, idle-shell observation."""

    info: AgentPaneInfo
    presentation: Pane
    shell: PaneShellProof


@dataclass(frozen=True)
class _LegacyRecordSnapshot:
    """Exact record bytes, parsed meaning, and containing directory generation."""

    record: AgentRecord
    content: bytes
    digest: str
    directory_device: int
    directory_inode: int


@dataclass(frozen=True)
class _ManagedRecordSnapshot:
    """Parsed managed record and its containing directory generation."""

    record: AgentRecord
    content: bytes
    directory_device: int
    directory_inode: int


@dataclass(frozen=True)
class _PinnedAgentDirectory:
    """Open directory generation held from first proof through publication."""

    name: str
    path: Path
    descriptor: int
    device: int
    inode: int


@dataclass(frozen=True)
class _PinnedParentDirectory:
    """Open parent-directory generation used by one namespace transaction."""

    path: Path
    descriptor: int
    device: int
    inode: int


@dataclass(frozen=True)
class _InstalledArtifact:
    """Exact private file generation installed under a pinned directory."""

    name: str
    device: int
    inode: int
    size: int
    digest: str


class _ArchivePublicationUncertainError(AgentDeliveryError):
    """The held directory cannot safely be restored through the active name."""


class _ArtifactNotInstalledError(AgentDeliveryError):
    """An artifact write failed while the prior named generation stayed intact."""


class _ArtifactInstalledError(AgentDeliveryError):
    """An exact artifact was installed before a later bounded operation failed."""

    def __init__(self, message: str, installed: _InstalledArtifact) -> None:
        super().__init__(message)
        self.installed = installed


class _ArtifactPublicationUncertainError(_ArchivePublicationUncertainError):
    """An artifact name no longer has a safely reversible generation."""


def _goal_replacement_offered(screen: str, objective: str) -> bool:
    # Strict, like the hooks trust dialog (#1939): the whole recorded
    # picker must show and the offered objective must be the one sent
    # (a cut showing must be its prefix), whatever is highlighted.
    from agentctl.harness_tui.codex import read_replace_goal_picker

    picker = read_replace_goal_picker(screen)
    if picker is None:
        return False
    shown, cut, _selected, _replace, _cancel = picker
    shown_words, wanted_words = shown.split(), objective.split()
    if not cut:
        return shown_words == wanted_words
    # Cut: whole words must agree except a cut last word, and the
    # whole-word agreement must reach 3 words or 16 characters, so a
    # short prefix never confirms a different longer goal (#1939 D3).
    whole = 0
    while (whole < len(shown_words) and whole < len(wanted_words)
           and shown_words[whole] == wanted_words[whole]):
        whole += 1
    if whole < 3 and sum(len(word) for word in shown_words[:whole]) < 16:
        return False
    return (whole == len(shown_words)
            or (whole + 1 == len(shown_words) and whole < len(wanted_words)
                and wanted_words[whole].startswith(shown_words[whole])))


def _goal_replacement_selected(screen: str, objective: str) -> bool:
    # The offered picker with Replace highlighted: the only
    # auto-answer authority, on goal delivery paths (#1939).
    from agentctl.harness_tui.codex import read_replace_goal_picker

    picker = read_replace_goal_picker(screen)
    return (picker is not None and picker[2] == 1
            and _goal_replacement_offered(screen, objective))


def _goal_answer_taken(before: str, after: str, objective: str) -> bool:
    """Whether ``after`` newly answers ``/goal OBJECTIVE``, against ``before``.

    The Rust edition's ``goal_command::taken``, as a verdict: Codex
    echoes no goal command as a user turn, it prints ``• Goal active
    Objective: OBJECTIVE`` (read from live sessions for that proof),
    so a new objective needs one more such confirmation than
    ``before`` showed and a subcommand a new goal answer row. An
    echoed or still-staged command is none of those.
    """
    def rows(screen: str) -> list[str]:
        found = []
        for line in screen.splitlines():
            trimmed = line.strip()
            if trimmed[:1] in ("◆", "⎿", "•") and trimmed[1:2] == " ":
                row = trimmed[1:].strip()
                if row and "goal" in row.lower():
                    found.append(row)
        return found

    words = objective.split()
    if words and words[0] in ("clear", "cancel", "stop", "pause", "resume", "edit"):
        old, new = rows(before), rows(after)
        return len(new) > len(old) or bool(new and new[-1] != (old[-1] if old else None))

    def confirmations(screen: str) -> int:
        compact = _compact(screen)
        return sum(compact.count(_compact(phrase + objective))
                   for phrase in ("Goal set — ", "Goal set: ", "Goal active Objective: "))

    return confirmations(after) > confirmations(before)


#: Longest wait for a sent prompt to appear in the target pane's scrollback.
READBACK_SECONDS = 5.0
#: Shorter prompts are too common to attribute to another pane by their text.
_ATTRIBUTABLE = 12
#: Inline Markdown markup a harness may drop when it prints a submitted prompt (Claude
#: shows `code` without its backticks); read-back compares the prompt and the scrollback
#: with it removed from both.
#: Lines of scrollback each read-back reads; a read this long may have lost old lines.
SCROLLBACK_LINES = 400
#: Opt-in for countermanding a misroute; by default a misroute is only quarantined.
COUNTERMAND_ENV = "AGENTCTL_MISROUTE_COUNTERMAND"
#: Longest wait for another pane's input lock before a countermand gives up.
_COUNTERMAND_LOCK_SECONDS = 2.0
#: Receipt evidence that already shows the prompt text in the target pane itself.
_PRINTED_EVIDENCE = ("prompt text appeared above the composer",
                     "pasted prompt appeared above the composer",
                     HELD_PROMPT_EVIDENCE)
#: What a program that received someone else's prompt is told after being interrupted.
MISROUTE_NOTE = "Ignore the previous message: it was sent to the wrong agent by agentctl."
_NOTE_HARNESSES = ("claude", "codex", "muse")


class RecipientUnanchored(RecipientChanged):
    """The record pins no harness process or observed session, so input is refused."""


class _GuardedTerminal:
    """Verify the recipient immediately before and immediately after every input effect.

    When the server advertises ``input-expect`` and the record pins a terminal, each
    write also carries that terminal, and Herdr refuses it atomically if the pane
    holds another terminal. Without that capability Herdr writes by pane id alone: a
    replacement that takes the pane between the last check and Herdr's write still
    receives that one effect. Either way a program exiting or exec-ing inside the
    same terminal is outside Herdr's pane table, so the process check runs before
    and after every effect, and a mismatch after a write becomes a quarantined
    probable misroute.
    """

    def __init__(
        self, client: HerdrClient, verify: Callable[[str], None],
        expect_terminal: str | None = None,
    ) -> None:
        self.client, self.verify = client, verify
        self.expect_terminal = expect_terminal
        self.effects = 0

    def read_screen(self, pane_id: str) -> str:
        return self.client.read_screen(pane_id)

    def effect(self, pane_id: str, action: Callable[[], _T]) -> _T:
        try:
            self.verify(pane_id)
        except (HerdrUnavailable, AgentDeliveryError) as exc:
            if self.effects == 0:
                raise PromptNotStaged(f"{exc}; nothing was typed") from exc
            raise RecipientChanged(
                f"{exc}; input already typed into pane {pane_id} stopped here"
            ) from exc
        try:
            result = action()
        except InputExpectationFailed as exc:
            if self.effects == 0:
                raise PromptNotStaged(f"{exc}; nothing was typed") from exc
            raise RecipientChanged(
                f"{exc}; input already typed into pane {pane_id} stopped here"
            ) from exc
        except Exception as exc:
            # The write may have been accepted before the transport failed: check where
            # it could have gone before reporting an ambiguous outcome.
            self.effects += 1
            try:
                self.verify(pane_id)
            except RecipientChanged as check:
                raise ProbableMisroute(
                    f"pane {pane_id} failed its recipient check after an input whose "
                    f"outcome is unknown ({exc}): {check}"
                ) from exc
            raise
        self.effects += 1
        try:
            self.verify(pane_id)
        except RecipientChanged as exc:
            raise ProbableMisroute(
                f"pane {pane_id} failed its recipient check immediately after input: {exc}"
            ) from exc
        return result

    def send_text(self, pane_id: str, text: str) -> None:
        if self.expect_terminal is None:
            self.effect(pane_id, lambda: self.client.send_text(pane_id, text))
        else:
            self.effect(pane_id, lambda: self.client.send_text(
                pane_id, text, expect_terminal=self.expect_terminal))

    def send_keys(self, pane_id: str, keys: str) -> None:
        if self.expect_terminal is None:
            self.effect(pane_id, lambda: self.client.send_keys(pane_id, keys))
        else:
            self.effect(pane_id, lambda: self.client.send_keys(
                pane_id, keys, expect_terminal=self.expect_terminal))

    def native_prompt(self, pane_id: str, text: str) -> None:
        self.effect(pane_id, lambda: self.client.agent_prompt(
            pane_id, text, expect_terminal=self.expect_terminal))


class _WorkspaceClient:
    """Add exact workspace checks to every queue readiness probe, after enqueue."""

    #: Every input effect and confirmation already verifies the recorded
    #: recipient, so the shared drain adds no plain claim-time pin (#1596
    #: readback-composer-raw-clients).
    recipient_guarded = True

    def __init__(
        self, client: HerdrClient, record: AgentRecord, *,
        queue: str | None = None, check_prompt: bool = True,
        expected_workspace: str | None = None,
        peer_panes: Callable[[], builtins.list[str]] | None = None,
        claims: Callable[[], builtins.list[tuple[str, str, str | None]]] | None = None,
        readback_seconds: float | None = None,
    ) -> None:
        self.client, self.record = client, record
        self.goal_objective: str | None = None
        #: The picker-free visible screen just before a registered goal
        #: was typed, which its picker or answer is proved against.
        self.goal_before: str | None = None
        self.queue = queue
        self.check_prompt = check_prompt
        self.expected_workspace = expected_workspace
        self.custom_submission: tuple[str, str, int] | None = None
        #: Panes of the other agents in this registry, searched when a prompt is missing.
        self.peer_panes = peer_panes
        #: Other registered agents' pane and terminal claims, checked before input.
        self.claims = claims
        #: Whether a misroute is countermanded (Esc and a note) instead of only quarantined.
        self.countermand_enabled = os.environ.get(COUNTERMAND_ENV) == "1"
        #: A longer read-back limit than ``READBACK_SECONDS``, for a just-started harness.
        self.readback_seconds = readback_seconds

    # The key, never a pane ID, under which a read-back baseline keeps how often the prompt
    # showed where typed input lands in the target itself (#704 misroute-shared-text).
    _TARGET_INPUT = "\0target-input"

    def _snapshot(self, pane_id: str, text: str) -> dict[str, int]:
        """Before sending: how often the prompt shows in the target and, for a prompt long
        enough to attribute, in every other registered agent's pane. Only occurrences beyond these are evidence about this send.

        A failure here happens before anything is typed, so it leaves the message pending.
        A peer pane Herdr reports as not found cannot receive the prompt: it is logged and
        skipped. Any other failure, for the target or a peer, is a failure.
        """
        panes = [pane_id]
        if len(_readback_tail(text)) >= _ATTRIBUTABLE and self.peer_panes is not None:
            panes += [peer for peer in self.peer_panes() if peer != pane_id]
        windows: dict[str, int] = {}
        for pane in panes:
            try:
                # Another agent's pane counts the prompt only where typed input lands in it,
                # composer included: a prompt staged in a peer is misroute evidence. The
                # target counts only its transcript (#1596 readback-composer-raw-clients),
                # except that an unrecognisable baseline stays whole (``_target_baseline``).
                target = pane == pane_id
                windows[pane] = self._window(
                    pane, text, peer=not target,
                    transcript_harness=self.record.harness if target else None,
                    baseline=target)
                if target:
                    # The target is also counted where typed input lands above its
                    # composer, which decides attribution when another pane shows
                    # the same text (#704).
                    windows[self._TARGET_INPUT] = self._window(
                        pane, text, peer=True,
                        transcript_harness=self.record.harness, baseline=True)
            except (HerdrUnavailable, AgentDeliveryError) as exc:
                missing = _missing_target(exc) if pane != pane_id else None
                if missing is None:
                    raise PromptNotStaged(
                        f"cannot read scrollback before sending: {exc}; nothing was typed"
                    ) from exc
                self._log_readback(pane_id, text, "peer-skipped", {
                    "peer": pane, "finding": missing, "detail": str(exc),
                })
        return windows

    def _target_transcript(self, screen: str, harness: str | None = None) -> str | None:
        """The target screen read-back may count (#1596 readback-composer-raw-clients).

        Claude and Codex count only the transcript above the composer, so
        staged text is never delivery evidence; an unrecognised composer
        counts nothing fresh. Managed Muse bypasses this read-back for its
        custom transcript proof, and a harness with no composer model
        keeps its whole screen, printed receipts included. ``harness`` is
        this record's, unless a countermand names the wrong pane's occupant;
        a Muse occupant's note never comes here (``_countermand_note_count``).
        """
        harness = self.record.harness if harness is None else harness
        if harness not in ("claude", "codex"):
            return screen
        view = composer_view(harness, screen)
        return None if view is None else view.transcript

    def _target_baseline(self, screen: str, harness: str | None = None) -> str:
        """``_target_transcript`` for a pre-send baseline. A Claude or Codex
        screen with no recognisable composer keeps its whole text, an upper
        bound on what it held: a later transcript copy counts fresh only
        beyond every copy that screen showed anywhere, so an old copy cannot
        become fresh when a frame returns."""
        transcript = self._target_transcript(screen, harness)
        return screen if transcript is None else transcript

    def _window(
        self, pane: str, text: str, *, peer: bool = False,
        transcript_harness: str | None = None, baseline: bool = False,
    ) -> int:
        """How often the text shows in the pane's scrollback: its ending, counted only
        in a screen that also shows its head and middle (its fingerprint, see
        ``_readback_mid``); where typed input lands when ``peer``, and in the
        transcript of ``transcript_harness`` alone when it is named (its whole
        screen when ``baseline`` and no composer is recognisable)."""
        tail = _readback_tail(text)
        if not tail:
            return 0
        screen = self.client.read_scrollback(pane)
        if transcript_harness is not None:
            if baseline:
                screen = self._target_baseline(screen, transcript_harness)
            else:
                transcript = self._target_transcript(screen, transcript_harness)
                if transcript is None:
                    return 0
                screen = transcript
        if peer:
            return _input_occurrences(screen, text)
        form = _readback_form(screen)
        if _readback_head(text) not in form or _readback_mid(text) not in form:
            return 0
        return form.count(tail)

    def _observe(
        self, pane: str, text: str, before: dict[str, int], *, peer: bool = False,
        transcript_harness: str | None = None,
    ) -> str:
        """``fresh`` when the text shows more often than before. When it does not, a pane
        that already showed it is ``uncertain``: an old occurrence may have scrolled or
        redrawn out as a new one came in, which equal counts cannot tell apart, whatever
        the window's length and even when the bytes read are unchanged. Otherwise
        ``absent``."""
        count = self._window(pane, text, peer=peer, transcript_harness=transcript_harness)
        old_count = before.get(pane, 0)
        if count > old_count:
            return "fresh"
        if old_count > 0:
            return "uncertain"
        return "absent"

    def _countermand_note_count(
        self, pane: str, harness: str, *, baseline: bool = False,
    ) -> int | None:
        """Copies of the countermand note taken in the wrong pane, or ``None``.

        The note sighting only (#1596 readback-composer-raw-clients):
        managed Muse delivery keeps its own editor proof, and no
        other sighting changes. A Muse wrong pane counts the note
        only as an exact user turn above its
        editor, the managed proof's transcript count, read for the
        occupant process the countermand pins and rechecks. ``None``
        when no editor frame is recognisable, baseline included: a
        frame returning around an old copy must not look fresh, so an
        unreadable baseline confirms nothing. Claude and Codex count
        the transcript above the composer, as before.
        """
        if harness != "muse":
            return self._window(
                pane, MISROUTE_NOTE, transcript_harness=harness, baseline=baseline)
        screen = self.client.read_scrollback(pane)
        if not muse_screen_has_composer(screen):
            return None
        return muse_verified_process_prompt_transcript_count(screen, MISROUTE_NOTE)

    def _readback_seconds(self) -> float:
        """How long the target has to show a sent prompt."""
        return max(READBACK_SECONDS, self.readback_seconds or 0.0)

    def _goal_taken(self, pane_id: str, text: str) -> bool:
        """Whether Codex now shows this registered goal taken
        (#1596 readback-composer-raw-clients).

        Only the exact inflight goal this delivery registered, against
        the picker-free screen read just before typing: the strict
        Replace-goal picker offering that objective (no composer
        stands under it, so transcript read-back can never see it), or
        a new goal answer row. Neither is staged composer text, and
        an unregistered or ordinary prompt gets no such proof. The
        picker itself is still confirmed only in ``wait_agent_status``,
        with Replace highlighted.
        """
        objective, before = self.goal_objective, self.goal_before
        if (objective is None or before is None or self.record.harness != "codex"
                or text != f"/goal {objective}"):
            return False
        try:
            screen = self.client.read(pane_id, source="visible", lines=200)
        except Exception:
            return False
        return (_goal_replacement_offered(screen, objective)
                or _goal_answer_taken(before, screen, objective))

    def _seen_in_target(self, pane_id: str, text: str, before: dict[str, int]) -> str | None:
        """Wait for the prompt to appear newly in the target transcript
        (``"transcript"``), or for a registered goal to show taken
        (``"goal"``, see ``_goal_taken``). The read-back
        limit is the earliest a verdict may be reached, never the verdict itself: past
        it, the wait ends only when the prompt shows or when the target screen has
        settled (two successive reads alike), because a paste on a hot machine may not
        have rendered yet while its screen keeps changing (#1427
        agentctl-misroute-false-positive)."""
        deadline = time.monotonic() + self._readback_seconds()
        previous: str | None = None
        while True:
            screen = self.client.read_scrollback(pane_id)
            transcript = self._target_transcript(screen)
            tail = _readback_tail(text)
            form = _readback_form(transcript) if transcript is not None else ""
            count = (form.count(tail) if tail and _readback_head(text) in form
                     and _readback_mid(text) in form else 0)
            old_count = before.get(pane_id, 0)
            if count > old_count:
                return "transcript"
            if self._goal_taken(pane_id, text):
                return "goal"
            now = time.monotonic()
            if now >= deadline and previous == screen:
                return None
            previous = screen
            time.sleep(0.25 if now >= deadline
                       else min(0.25, max(0.0, deadline - now)))

    def _peer_states(self, pane_id: str, text: str, before: dict[str, int]) -> dict[str, str]:
        """Every peer pane's read-back state (#2875).

        A peer Herdr positively reports gone counts ``absent``: a vanished pane
        cannot hold this paste. A peer that stays unreadable past the read-back
        deadline is ``unreadable`` evidence, not an error: it may downgrade a
        weak target sighting to unproven, but it never creates a misroute and
        never overrides receipt or typed-in-target proof, which the caller
        judges before it reads peers at all.
        """
        deadline = time.monotonic() + self._readback_seconds()
        states: dict[str, str] = {}
        for peer in before:
            if peer in (pane_id, self._TARGET_INPUT):
                continue
            while True:
                try:
                    states[peer] = self._observe(peer, text, before, peer=True)
                    break
                except Exception as exc:
                    if _missing_target(exc):
                        states[peer] = "absent"
                        break
                    if time.monotonic() >= deadline:
                        states[peer] = "unreadable"
                        break
                    time.sleep(0.05)
        return states

    def _deliver_checked(
        self, pane_id: str, command: str, guarded: _GuardedTerminal,
        submit: Callable[[], SubmissionReceipt | None],
    ) -> SubmissionReceipt | None:
        """Submit, then attribute the prompt to where it actually appeared."""
        before = self._snapshot(pane_id, command)
        try:
            receipt = submit()
        except ProbableMisroute as exc:
            self._countermand(pane_id, command, "identity-changed-after-write", str(exc))
        except PromptNotStaged:
            raise
        except Exception as exc:
            if guarded.effects == 0:
                raise
            # The outcome of a write is unknown (lost acknowledgement, composer
            # failure). Text in the target is no proof of submission (an unsubmitted
            # paste shows in the composer), so it stays possibly submitted; the read-back
            # only looks for the prompt in another agent's pane.
            self._located(pane_id, command, before, str(exc))
            raise
        self._read_back(pane_id, command, receipt, before)
        return receipt

    def _located(
        self, pane_id: str, text: str, before: dict[str, int], detail: str,
    ) -> None:
        """After an unknown outcome: countermand a prompt that newly shows in exactly one
        other agent's pane and not in the target; otherwise only record what was seen.
        The caller reports the write as possibly submitted either way."""
        in_target = self._seen_in_target(pane_id, text, before) is not None
        states = self._peer_states(pane_id, text, before)
        fresh = [peer for peer, state in states.items() if state == "fresh"]
        if len(fresh) == 1 and not in_target:
            self._countermand(fresh[0], text, "prompt-in-another-pane", detail)
        self._log_readback(pane_id, text, "unknown-outcome", {
            "in_target": in_target, "peers": states, "detail": detail,
        })

    def _read_back(
        self, pane_id: str, text: str, receipt: SubmissionReceipt | None,
        before: dict[str, int],
    ) -> None:
        """Prove the prompt reached this record's pane, or quarantine it.

        Evidence for the target: a receipt that saw the prompt printed there, the
        prompt newly in its transcript, or a registered goal's picker or answer
        (``_goal_taken``), waited for as ``_seen_in_target`` describes
        (``READBACK_SECONDS``, or the working timeout for a start brief), each followed by a
        passing recipient check. Every other registered agent's pane is inspected as
        well. The prompt newly in exactly one of them, and not in the target, is a
        misroute (quarantined; countermanded only when that is enabled). A target that
        printed the prompt, or newly shows it where typed input lands, received it whatever
        the peers show (#704 misroute-shared-text), and a target that newly shows its
        fingerprint outside tool output received it over peers that are only
        ``uncertain`` (#1427 agentctl-misroute-false-positive). Otherwise a prompt newly in
        several peers, or newly in a peer while the target also shows it: quarantined without
        a note. A peer that only held the text before the send (``uncertain``) is no misroute
        evidence (#2875 agentctl-misroute-quarantine-busy-target). A prompt the target never
        shows is unproven and quarantined, whatever confirmed the submission.
        """
        try:
            self.verify_recipient(pane_id)
        except RecipientChanged as exc:
            self._countermand(pane_id, text, "identity-changed-after-write", str(exc))
        printed = receipt is not None and receipt.evidence in _PRINTED_EVIDENCE
        sighting = None if printed else self._seen_in_target(pane_id, text, before)
        in_target = printed or sighting is not None
        try:
            self.verify_recipient(pane_id)
        except RecipientChanged as exc:
            self._countermand(pane_id, text, "identity-changed-after-write", str(exc))
        # Typed-in-target proof is judged before any peer is read (#2875): one
        # paste lands in one pane, so a target that printed the prompt, or
        # newly shows it where typed input lands, received it whatever another
        # pane shows or fails to show: the same words sent there too, or a peer
        # that vanished or cannot be read, are no evidence against that, and
        # quarantining a delivered prompt invites a duplicate on retry (#704
        # misroute-shared-text). Peers are still read for the record, but
        # cannot downgrade this proof.
        # A goal picker or answer in the target is typed-in-target
        # proof likewise: one command lands in one pane, and no peer
        # holding the same words before the send downgrades it.
        typed_in_target = printed or sighting == "goal"
        if not typed_in_target and in_target:
            try:
                typed_in_target = (self._window(
                    pane_id, text, peer=True, transcript_harness=self.record.harness)
                    > before.get(self._TARGET_INPUT, 0))
            except (HerdrUnavailable, AgentDeliveryError):
                typed_in_target = False
        states = self._peer_states(pane_id, text, before)
        fresh = [peer for peer, state in states.items() if state == "fresh"]
        uncertain = [peer for peer, state in states.items() if state == "uncertain"]
        unreadable = [peer for peer, state in states.items() if state == "unreadable"]
        if typed_in_target:
            if any(state != "absent" for state in states.values()):
                self._log_readback(pane_id, text, "attributed",
                                   {"in_target": True, "typed_in_target": True, "peers": states})
            return
        if len(fresh) == 1 and not in_target:
            self._countermand(fresh[0], text, "prompt-in-another-pane",
                              f"not newly in pane {pane_id} after {self._readback_seconds():g}s")
        # A positive sighting in the target itself, outside tool output, wins over
        # ``uncertain`` peers (#1427 agentctl-misroute-false-positive): uncertain only
        # means a peer already held matching text before this send, which is no
        # evidence about where this paste landed, while the target newly showing the
        # prompt's fingerprint is. Only a peer newly showing it (``fresh``) rivals
        # the target.
        if in_target and not fresh and (uncertain or unreadable):
            try:
                transcript = self._target_transcript(self.client.read_scrollback(pane_id))
            except (HerdrUnavailable, AgentDeliveryError):
                transcript = None
            shows = (transcript is not None
                     and _shows_outside_tool_output(transcript, text))
            if shows:
                self._log_readback(
                    pane_id, text, "attributed",
                    {"in_target": True, "typed_in_target": False, "peers": states})
                return
        # Only a peer that NEWLY shows the prompt is evidence that this paste went astray. A
        # peer that held the same text before the send (``uncertain``), as the earlier
        # recipient of a copy sent to several agents does, is none (#2875
        # agentctl-misroute-quarantine-busy-target): the write went to this pane, whose
        # program was verified before and after it, so with no fresh peer the prompt reached
        # the target and at most its submission is unproven.
        if fresh:
            self._log_readback(pane_id, text, "ambiguous", {"in_target": in_target, "peers": states})
            raise ProbableMisroute(
                f"prompt for agent {self.record.name!r} cannot be attributed: target "
                f"{'shows' if in_target else 'does not show'} it, other panes {states}; "
                "quarantined without a note"
            )
        # An uncertain or unreadable peer still keeps words the target shows only in a
        # tool's output from counting as delivery (#704 misroute-shared-text, #2875):
        # such a send is unproven, never a misroute.
        if in_target and not uncertain and not unreadable:
            return
        # A confirmation without target evidence proves nothing about the recipient.
        logged = self._log_readback(pane_id, text, "not-seen",
                                    {"receipt": receipt is not None, "peers": states})
        held_before = (
            f"; pane(s) {', '.join(uncertain)} held the same text before this send and show "
            "nothing new, which is no sign of a misroute" if uncertain else "")
        if unreadable:
            held_before += (
                f"; pane(s) {', '.join(unreadable)} could not be read, which downgrades "
                "this verdict to unproven and is no sign of a misroute")
        raise AgentDeliveryError(
            f"prompt for agent {self.record.name!r} was submitted but never showed in pane "
            f"{pane_id} within {self._readback_seconds():g}s; delivery is unproven{held_before}"
            + ("" if logged else " (the read-back log could not be written)")
        )

    def _occupant(self, pane: str) -> tuple[str | None, str | None, CustomProcessIdentity | None]:
        info = self.client.pane_info(pane)
        harness = (self.client.harness_identity(pane, info.agent)
                   if info.agent in _NOTE_HARNESSES else None)
        return info.agent, info.terminal_id, harness

    def _countermand(self, wrong_pane: str, text: str, detection: str, detail: str) -> NoReturn:
        """Interrupt the program that got this prompt and tell it to ignore it, once.

        The wrong pane's input lock is taken (within a bounded wait; this sender already
        holds its own target's lock) so no other agentctl input interleaves. The occupant
        seen now (terminal and harness process) is re-verified before the interrupt,
        before the note, and after it, and the note must newly show in that pane's
        transcript.
        ``MisrouteRecovered`` (one retry) needs all of that; anything less raises
        ``ProbableMisroute`` (quarantine, no retry).
        """
        observed_agent = observed_terminal = None
        occupant: CustomProcessIdentity | None = None
        interrupted = note_sent = note_confirmed = False
        skipped: str | None = None
        lock = None
        if not self.countermand_enabled:
            logged = self._log_misroute({
                "at": time.time(), "agent": self.record.name, "token": self.record.token,
                "detection": detection, "detail": detail,
                "intended_pane": self.record.pane_id, "intended_terminal": self.record.terminal_id,
                "observed_pane": wrong_pane, "interrupted": False, "note_sent": False,
                "note_confirmed": False,
                "skipped": f"automatic countermand is off ({COUNTERMAND_ENV}=1 enables it); nothing typed",
                "message_id": self._inflight_message_id(text),
            })
            raise ProbableMisroute(
                f"prompt for agent {self.record.name!r} probably reached pane {wrong_pane} "
                f"({detection}); quarantined, nothing typed into any pane: {detail}"
                + ("" if logged else " (the misroute log could not be written)")
            )
        if wrong_pane != self.record.pane_id:
            try:
                lock = agent._lock_target_within(wrong_pane, "pane input lock", _COUNTERMAND_LOCK_SECONDS)
            except AgentDeliveryError as exc:
                skipped = f"{exc}; nothing typed"
        try:
            if skipped is None:
                try:
                    observed_agent, observed_terminal, occupant = self._occupant(wrong_pane)
                except HerdrUnavailable as exc:
                    skipped = f"pane unavailable: {exc}"
            if skipped is None and occupant is None:
                skipped = (f"pane shows {observed_agent!r} without one verifiable harness "
                           "process; nothing typed")
            expect = (observed_terminal
                      if observed_terminal is not None and self.client.input_expect_supported()
                      else None)

            def same_occupant() -> bool:
                try:
                    return self._occupant(wrong_pane)[1:] == (observed_terminal, occupant)
                except HerdrUnavailable:
                    return False

            if skipped is None:
                try:
                    if not same_occupant():
                        skipped = "occupant changed before the interrupt; nothing typed"
                    else:
                        self.client.send_keys(wrong_pane, "esc", expect_terminal=expect)
                        interrupted = True
                        time.sleep(0.5)
                        # The note counts only above the wrong pane's composer too,
                        # by that occupant's harness: a note still staged there
                        # confirms no recovery (#1596 readback-composer-raw-clients).
                        note_harness = observed_agent or ""
                        note_before = self._countermand_note_count(
                            wrong_pane, note_harness, baseline=True)
                        if not same_occupant():
                            skipped = "occupant changed after the interrupt; note not sent"
                        else:
                            self.client.agent_prompt(wrong_pane, MISROUTE_NOTE, expect_terminal=expect)
                            note_sent = True
                            deadline = time.monotonic() + READBACK_SECONDS
                            while not note_confirmed:
                                note_now = self._countermand_note_count(
                                    wrong_pane, note_harness)
                                note_confirmed = (
                                    note_before is not None and note_now is not None
                                    and note_now > note_before and same_occupant())
                                if note_confirmed or time.monotonic() >= deadline:
                                    break
                                time.sleep(0.25)
                            if not note_confirmed:
                                skipped = ("the note did not show in that pane for the same "
                                           "occupant; its recipient is unproven")
                except (HerdrUnavailable, AgentDeliveryError) as exc:
                    skipped = f"recovery input failed: {exc}"
        finally:
            if lock is not None:
                lock.close()
        logged = self._log_misroute({
            "at": time.time(), "agent": self.record.name, "token": self.record.token,
            "detection": detection, "detail": detail,
            "intended_pane": self.record.pane_id, "intended_terminal": self.record.terminal_id,
            "observed_pane": wrong_pane, "observed_terminal": observed_terminal,
            "observed_agent": observed_agent, "interrupted": interrupted,
            "note_sent": note_sent, "note_confirmed": note_confirmed, "skipped": skipped,
            "message_id": self._inflight_message_id(text),
        })
        suffix = "" if logged else " (the misroute log could not be written)"
        if note_confirmed and logged:
            raise MisrouteRecovered(
                f"prompt for agent {self.record.name!r} reached pane {wrong_pane} "
                f"({detection}); that program was interrupted and told to ignore it: {detail}"
            )
        raise ProbableMisroute(
            f"prompt for agent {self.record.name!r} probably reached pane {wrong_pane} "
            f"({detection}) and was not proven countermanded ({skipped}): {detail}{suffix}"
        )

    def _inflight_message_id(self, text: str) -> str | None:
        """The message being delivered: its inflight file, matched by text or, since
        the inflight barrier holds one message at a time, the only one present."""
        if self.queue is None:
            return None
        paths = sorted((Path(self.queue) / "inflight").glob("*.json"))
        for path in paths:
            try:
                document = agent._read_queue_json(str(path), "queued message", require_private=True)
            except AgentDeliveryError:
                continue
            if isinstance(document, dict) and document.get("text") == text:
                return path.name[:-5]
        return paths[0].name[:-5] if len(paths) == 1 else None

    def _append_log(self, filename: str, entry: dict[str, object]) -> bool:
        """Append one fsynced line to a log beside the queue; False when it failed."""
        if self.queue is None:
            return False
        try:
            descriptor = os.open(
                Path(self.queue).parent / filename,
                os.O_WRONLY | os.O_CREAT | os.O_APPEND | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600,
            )
            try:
                os.write(descriptor, (json.dumps(entry, sort_keys=True) + "\n").encode("utf-8"))
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
        except OSError:
            return False
        return True

    def _log_misroute(self, entry: dict[str, object]) -> bool:
        return self._append_log("misroutes.jsonl", entry)

    def _log_readback(
        self, pane_id: str, text: str, result: str, evidence: dict[str, object],
    ) -> bool:
        return self._append_log("readback.jsonl", {
            "at": time.time(), "agent": self.record.name, "pane": pane_id,
            "result": result, "evidence": evidence,
            "message_id": self._inflight_message_id(text),
        })

    def _guarded(self) -> _GuardedTerminal:
        expect = None
        if self.record.terminal_id is not None:
            try:
                supported = self.client.input_expect_supported()
            except HerdrUnavailable as exc:
                raise PromptNotStaged(
                    f"cannot read the Herdr server's input capabilities: {exc}; nothing was typed"
                ) from exc
            expect = self.record.terminal_id if supported else None
        return _GuardedTerminal(self.client, self.verify_recipient, expect)

    def verify_recipient(self, pane_id: str, *, presentation: bool = True) -> None:
        """Prove that the pane still holds this record's recipient; called around each effect.

        A definite mismatch raises ``RecipientChanged``; a check that cannot be made
        raises another error, so a post-write check never mistakes an outage for a
        misroute. ``presentation=False`` skips only the tab label and Herdr name, for
        repairing them.
        """
        record = self.record
        if pane_id != record.pane_id:
            raise RecipientChanged(f"refusing input to pane {pane_id}: agent {record.name!r} owns {record.pane_id}")
        failures: list[str] = []
        if record.adapter == "herdr" and presentation:
            identity = self.client.agent_identity(record.name)
            if identity.pane_id != record.pane_id:
                failures.append(f"Herdr agent {record.name!r} is in pane {identity.pane_id}")
        info = self.client.pane_info(pane_id)
        if info.workspace_id != record.workspace_id:
            failures.append(f"workspace is {info.workspace_id!r}, recorded {record.workspace_id!r}")
        if os.path.realpath(info.cwd) != os.path.realpath(record.cwd):
            failures.append(f"cwd is {info.cwd!r}, recorded {record.cwd!r}")
        if record.terminal_id is not None and info.terminal_id != record.terminal_id:
            failures.append(f"terminal is {info.terminal_id!r}, recorded {record.terminal_id!r}")
        if record.adapter != "herdr-foreign" and record.tab_id is not None:
            if info.tab_id is not None and info.tab_id != record.tab_id:
                failures.append(f"tab is {info.tab_id!r}, recorded {record.tab_id!r}")
            label = self.client.tab_label(record.tab_id) if presentation else record.name
            if label != record.name:
                failures.append(f"tab label is {label!r}, expected {record.name!r}")
        if not _session_matches(record, info):
            failures.append(
                f"native session is {info.session_agent!r}/{info.session_value!r}, recorded "
                f"{record.session_agent or record.harness!r}/{record.session_value!r}"
            )
        if record._session_source == "asserted" and (
            info.session_value != record.session_value
            or info.session_agent != (record.session_agent or record.harness)
        ):
            failures.append(
                f"native session is {info.session_agent!r}/{info.session_value!r}, asserted "
                f"{record.session_agent or record.harness!r}/{record.session_value!r}"
            )
        if failures:
            raise RecipientChanged(
                f"refusing input to agent {record.name!r}: " + "; ".join(failures)
                + "; run `agentctl doctor`"
            )
        if self.claims is not None:
            for name, pane, terminal in self.claims():
                if pane == pane_id or (terminal is not None and terminal == info.terminal_id):
                    raise RecipientChanged(
                        f"refusing input to agent {record.name!r}: registered agent {name!r} "
                        f"also claims pane {pane_id}; run `agentctl doctor`"
                    )
        if record.adapter == "herdr-pane":
            self.client.verify_custom_harness(
                pane_id, record.harness, record.custom_process_identity
            )
            return
        if record.adapter == "herdr-relay":
            if (record.custom_process_identity is None
                    or self.client.relay_process(pane_id) != record.custom_process_identity):
                raise RecipientChanged(
                    f"refusing input to agent {record.name!r}: its relayed harness process changed"
                )
            return
        if record.adapter == "herdr-foreign" and record.harness == "muse":
            self._verify_muse_harness(pane_id)
            return
        if record.harness_anchor is not None:
            if not self.client.verify_harness_identity(pane_id, record.harness_anchor):
                raise RecipientChanged(
                    f"refusing input to agent {record.name!r}: the anchored {record.harness} "
                    f"process (pid {record.harness_anchor.pid}) is no longer a foreground "
                    f"process of pane {pane_id}; run `agentctl doctor`"
                )
            return
        if record.session_value is not None and record._session_source != "asserted":
            return
        if record._session_source == "asserted":
            return
        raise RecipientUnanchored(
            f"refusing input to agent {record.name!r}: its record pins no harness process or "
            "observed native session, so a replacement in the same pane could not be told "
            f"apart; check that pane {pane_id} runs the intended agent, then run "
            f"`agentctl anchor {record.name}`"
        )

    def pane_info(self, pane_id: str) -> AgentPaneInfo:
        # Sessions started by this manager have a second lifecycle identity in
        # Herdr's named-agent registry.  Adopted sessions deliberately do not:
        # assigning or replacing a native name would mutate a runtime this
        # registry does not own.  Their exact pane/session/workspace/cwd/harness
        # assertions remain the authority instead.
        if pane_id != self.record.pane_id:
            # Enumeration evidence only (#1593 existing-tab-adoption): the
            # resolver reads every pane to judge provider-local native-session
            # uniqueness, so another workspace's pane must be reportable. It
            # gains no authority: the resolver still refuses unless the one
            # match is the recorded exact pane, checked in full below.
            return self.client.pane_info(pane_id)
        if (self.record.adapter == "herdr"
                and self.client.agent_pane(self.record.name) != self.record.pane_id):
            raise HerdrUnavailable(f"agent {self.record.name!r} no longer owns its recorded pane")
        info = self.client.pane_info(pane_id)
        if info.workspace_id != self.record.workspace_id:
            raise HerdrUnavailable(f"agent {self.record.name!r} workspace identity changed")
        if (self.expected_workspace is not None
                and self.client.workspace_label(info.workspace_id)
                != self.expected_workspace):
            raise HerdrUnavailable(
                f"refusing pane {pane_id}: workspace is "
                f"{self.client.workspace_label(info.workspace_id)!r}, expected "
                f"{self.expected_workspace!r}"
            )
        if pane_id == self.record.pane_id:
            if self.record.goal_session_id is not None and info.session_value is not None and info.session_value != self.record.goal_session_id:
                raise HerdrUnavailable(f"agent {self.record.name!r} native session identity changed")
            if self.check_prompt and info.status in ("idle", "done") and info.agent == "claude":
                # Best-effort (#2874): a screen that cannot be read cannot
                # clear the trust check, so it blocks as unavailable
                # instead of raising its raw shape out of a drain.
                try:
                    screen = self.client.read(pane_id, source="visible", lines=200)
                except HerdrUnavailable:
                    raise
                except Exception as exc:
                    raise HerdrUnavailable(
                        f"pane {pane_id} screen could not be read to clear the "
                        f"workspace trust check: {exc}"
                    ) from exc
                if ("Quick safety check: Is this a project you created or one you trust?" in screen
                    and "No, exit" in screen and "Yes, I trust this folder" in screen):
                    raise HerdrUnavailable("Claude workspace trust prompt requires human attention; no input was submitted")
            if self.record.adapter == "herdr-relay":
                return self._relay_pane_info(info)
            if self._uses_muse_composer():
                self._verify_muse_harness(pane_id)
                reported_status = info.status
                screen = self._muse_status_screen(pane_id)
                self._verify_muse_harness(pane_id)
                if muse_trust_prompt(screen):
                    raise HerdrUnavailable(
                        "Muse workspace trust prompt requires human attention; no input was submitted"
                    )
                info = AgentPaneInfo(
                    pane_id=info.pane_id,
                    workspace_id=info.workspace_id,
                    cwd=info.cwd,
                    agent=info.agent,
                    # A paused Muse goal is a planning state, not a hold (#734
                    # chat-status-disagreement): an empty editor reads idle.
                    # The plugin-hooks trust dialog is a pane waiting on a
                    # person, named as itself (#1893); nothing answers it.
                    # The verified screen proof decides idle and staged (#2838
                    # agentctl-model-failure-idle): callers verify the pinned
                    # process around the read, so a headerless idle frame is
                    # idle evidence whatever Herdr reports; a screen with no
                    # composer frame stays working, fail-closed.
                    status=(
                        "waiting: hooks trust"
                        if muse_hooks_trust_prompt(screen)
                        else "idle"
                        if (
                            muse_idle_composer(screen)
                            or muse_verified_process_idle_composer(screen)
                        )
                        else "staged"
                        if (muse_verified_process_composer(screen)
                            and not muse_verified_process_turn_running(screen))
                        else "working"
                    ),
                    session_agent=info.session_agent,
                    session_value=info.session_value,
                    terminal_id=info.terminal_id,
                    tab_id=info.tab_id,
                    reported_status=reported_status,
                )
                if info.status == reported_status:
                    info = AgentPaneInfo(
                        pane_id=info.pane_id,
                        workspace_id=info.workspace_id,
                        cwd=info.cwd,
                        agent=info.agent,
                        status=info.status,
                        session_agent=info.session_agent,
                        session_value=info.session_value,
                        terminal_id=info.terminal_id,
                        tab_id=info.tab_id,
                    )
        return info

    def _muse_status_screen(self, pane_id: str) -> str:
        """The screen a Muse status is read from (#734 chat-status-disagreement): the
        visible rows, unless they hold no composer frame — a viewport scrolled away
        from the pane's bottom shows neither editor nor footer. Then the pane's bottom
        (`recent-unwrapped`) is read instead, and used when it does hold a frame."""
        # Best-effort (#2874): an unreadable screen blocks as unavailable
        # rather than raising its raw shape out of a drain or verdict.
        try:
            visible = self.client.read(pane_id, source="visible", lines=200)
        except HerdrUnavailable:
            raise
        except Exception as exc:
            raise HerdrUnavailable(
                f"pane {pane_id} screen could not be read: {exc}"
            ) from exc
        if muse_screen_has_composer(visible):
            return visible
        try:
            bottom = self.client.read(pane_id, source="recent-unwrapped", lines=200)
        except Exception:
            return visible
        return bottom if muse_screen_has_composer(bottom) else visible

    def _uses_muse_composer(self) -> bool:
        """Foreign Muse retains its ownership class and shares guarded editor input."""
        return (self.record.harness == "muse"
                and self.record.adapter in ("herdr-pane", "herdr-foreign"))

    def _verify_muse_harness(self, pane_id: str) -> None:
        """Check the appropriate stored process pin without acquiring a new one."""
        if self.record.adapter == "herdr-pane":
            self.client.verify_custom_harness(
                pane_id, self.record.harness, self.record.custom_process_identity
            )
        else:
            if (self.record.foreign_shell_identity is None
                    or self.client.pane_shell_identity(pane_id) != self.record.foreign_shell_identity):
                raise RecipientChanged(
                    f"adopted Muse in pane {pane_id} no longer holds its pinned shell process"
                )
            if (self.record.harness_anchor is None
                    or not self.client.verify_harness_identity(pane_id, self.record.harness_anchor)):
                raise RecipientChanged(
                    f"adopted Muse in pane {pane_id} no longer holds its pinned foreground process"
                )

    def codex_idle_ready(self, info: AgentPaneInfo) -> bool:
        """Add Codex readiness only between existing record recipient checks."""
        if (self.record.harness != "codex" or info.agent != "codex"
                or info.status != "unknown" or info.pane_id != self.record.pane_id):
            return False
        checker = getattr(self.client, "codex_idle_ready", None)
        if not callable(checker):
            return False
        self.verify_recipient(info.pane_id)
        if not checker(info):
            return False
        self.verify_recipient(info.pane_id)
        return True

    def _relay_pane_info(self, info: AgentPaneInfo) -> AgentPaneInfo:
        """State of a harness behind a root slot relay, from Herdr's live screen rules.

        Herdr reports the state agentctl last reported for such a pane, so the
        live verdict comes from ``agent explain``, and a changed verdict is
        reported back so Herdr's own listing stays current.
        """
        self.client.verify_relay_harness(info.pane_id, self.record.custom_process_identity)
        agent_kind, state = self.client.explain_agent(info.pane_id)
        if agent_kind != self.record.harness:
            raise HerdrUnavailable(
                f"pane {info.pane_id} no longer shows a {self.record.harness} screen"
            )
        if state == "blocked":
            raise HerdrUnavailable(
                f"{self.record.harness} behind the slot relay is waiting for human attention; "
                "no input was submitted"
            )
        if state != "working":
            # Claude keeps its prompt box on screen while it works, and Herdr's
            # rules then read that box as idle; the interrupt hint is the tell.
            screen = self.client.read(info.pane_id, source="visible", lines=200)
            if relay_trust_prompt(screen):
                raise HerdrUnavailable(
                    f"{self.record.harness} workspace trust prompt requires human attention; "
                    "no input was submitted"
                )
            if RELAY_WORKING_MARKER in screen:
                state = "working"
        if state == "unknown":
            # Herdr's Codex rules have no idle verdict; the screen settles it.
            state = HerdrClient.relay_screen_state(
                self.record.harness, state, self.client.read_screen(info.pane_id),
            )
        if (state != info.status and not (state == "idle" and info.status == "done")
                and state in ("idle", "working", "unknown")):
            self.client.report_pane_agent(info.pane_id, self.record.harness, state)
        return AgentPaneInfo(
            pane_id=info.pane_id, workspace_id=info.workspace_id, cwd=info.cwd,
            agent=self.record.harness, status=state,
            session_agent=info.session_agent, session_value=info.session_value,
            terminal_id=info.terminal_id, tab_id=info.tab_id,
        )

    def panes(self, workspace_id: str | None = None) -> tuple[Pane, ...]:
        # No workspace named means every pane, as the raw observation client
        # enumerates (#1593 existing-tab-adoption): a duplicate native
        # session in another workspace must block submission too, not only
        # observation. An explicit workspace is honoured as given.
        return self.client.panes(workspace_id)

    def workspace_label(self, workspace_id: str) -> str:
        return self.client.workspace_label(workspace_id)

    def foreground_session(self, pane_id: str, harness: str) -> str | None:
        # Enumeration evidence, like another pane's ``pane_info`` above
        # (#1593 existing-tab-adoption): the resolver probes this only
        # through ``getattr``, so without the delegate a session-less pane
        # whose foreground argv resumes the session (#947) escapes the
        # uniqueness census on submission, though the raw client counts it.
        return self.client.foreground_session(pane_id, harness)

    def _native_goal_unchanged(self) -> SubmissionReceipt | None:
        """The receipt for a registered goal Codex already holds (#3180
        codex-goal-pending-retype), or None to deliver it as before.

        Only the exact inflight message ``agentctl goal`` registered is
        ever checked, and only an objective the native goal equals
        exactly counts, whatever its status: retyping it would open the
        Replace picker over the whole queue behind it, and keeping it
        preserves its progress, as Muse's Keep choice does. Any doubt
        falls through to the ordinary delivery, because nothing has
        proved the goal is already there: no session, a transport that
        fails or times out, an absent goal, or a different objective.
        """
        objective = self.goal_objective
        session = self.record.goal_session_id or self.record.session_value
        if objective is None or self.record.harness != "codex" or not session:
            return None
        from agentctl.codex_goal import CodexGoalError, get_goal

        try:
            native = get_goal(session, self.record.goal_command, timeout=10.0)
        except CodexGoalError:
            return None
        if native is None or native.get("objective") != objective:
            return None
        status = native.get("status")
        self.goal_objective = self.goal_before = None
        return SubmissionReceipt(
            "Enter", 0, 0.0,
            f"goal unchanged (native {status if isinstance(status, str) and status else 'set'})")

    def prompt_agent(self, pane_id: str, command: str) -> SubmissionReceipt | None:
        self.goal_objective = self.goal_before = None
        if self.queue is not None:
            for identifier, objective in self.record.goal_messages.items():
                path = Path(self.queue) / "inflight" / f"{identifier}.json"
                if command == f"/goal {objective}" and os.path.lexists(path):
                    document = agent._read_queue_json(str(path), "goal message", require_private=True)
                    if isinstance(document, dict) and document.get("text") == command:
                        self.goal_objective = objective
                        break
        # Never type any goal command over a picker already open
        # (#1939 D4): its Enter would answer the other goal's picker.
        # Any delivery whose text parses as a goal command refuses,
        # registered or not; ordinary non-goal text is refused by
        # the verified-submission baseline instead. This edition
        # never cancels a picker; it only ever confirms its own
        # registered goal in wait_agent_status below.
        stripped = command.lstrip()
        is_goal = (stripped.startswith("/goal") and len(stripped) > 5
                   and stripped[5] in (" ", "\t"))
        if self.record.harness == "codex" and is_goal:
            from agentctl.harness_tui.codex import read_replace_goal_picker

            screen = self.client.read(pane_id, source="visible", lines=200)
            if read_replace_goal_picker(screen) is not None:
                self.goal_objective = None
                raise PromptNotStaged(
                    "a Codex Replace-goal picker is already open; nothing was typed; "
                    "answer it with `agentctl answer` or in the pane, then resend the goal"
                )
            if self.goal_objective is not None:
                self.goal_before = screen
                # The goal Codex already holds is done, never retyped
                # (#3180): the receipt files the pending message
                # delivered, so no picker opens over the queue behind it.
                unchanged = self._native_goal_unchanged()
                if unchanged is not None:
                    return unchanged
        if self.record.adapter == "herdr-relay":
            if command.lstrip().startswith("/"):
                raise HerdrUnavailable(
                    "slash commands cannot be delivered to a harness behind a root slot relay"
                )
            status = self.pane_info(pane_id).status
            # A drain types into a working pane only when the caller allowed it, and then asks
            # the submission to withdraw a prompt Claude Code never queues.
            queue_behind_turn = (status == "working" and self.record.harness == "claude"
                                 and withdraw_requested())
            # A working Codex takes a follow-up as a native Codex pane does: the drain passes
            # its follow-up key (Enter), which steers the running turn. The submission still
            # refuses a composer that holds text.
            steer_turn = (status == "working" and self.record.harness == "codex"
                          and followup_requested())
            if status != "idle" and not queue_behind_turn and not steer_turn:
                raise PromptNotStaged(
                    f"relayed {self.record.harness} in pane {pane_id} is {status}, not idle"
                )
            relay = self._guarded()
            return self._deliver_checked(
                pane_id, command, relay,
                lambda: submit_verified(relay, pane_id, self.record.harness, command),
            )
        if not self._uses_muse_composer():
            native = self._guarded()
            return self._deliver_checked(
                pane_id, command, native,
                lambda: self.client.prompt_agent(pane_id, command, terminal=native),
            )
        before = self._muse_paste_baseline(pane_id, command)
        guarded = self._guarded()
        guarded.send_text(
            pane_id, f"{_BRACKETED_PASTE_START}{command}{_BRACKETED_PASTE_END}"
        )
        deadline = time.monotonic() + 2.0
        staged = ""
        while time.monotonic() < deadline:
            self._verify_muse_harness(pane_id)
            staged = self._muse_status_screen(pane_id)
            self._verify_muse_harness(pane_id)
            if staged != before and muse_verified_process_paste_is_exact_composer(staged, command):
                break
            time.sleep(min(0.05, max(0.0, deadline - time.monotonic())))
        else:
            raise HerdrUnavailable(
                "literal text insertion did not produce exact visible Muse editor evidence; Enter was not sent"
            )
        guarded.send_keys(pane_id, "Enter")
        self.custom_submission = (
            staged, command, muse_verified_process_prompt_transcript_count(staged, command),
        )
        return None

    def _muse_screen_ready_to_type(self, pane_id: str, screen: str) -> str:
        """``screen`` as a frame something may type into: itself, unless the frame
        repair set a settings notice aside to read it.

        Muse repaints only changed cells, so a paste into that damaged frame leaves
        notice remnants beside the paste, the composer unreadable, and the prompt
        quarantined as possibly submitted (#3412 agentctl-muse-settings-notice;
        the cell-diff shape was simulated in review, and a disposable TUI
        later proved the redraw). The baseline forces a redraw of the pinned
        process instead, re-verifies it around every re-read, and types only into a
        frame that no longer needs repair. A real draft that happens to be the notice
        text survives the redraw, so the re-read separates it from damage and the
        refusal leaves the prompt pending, exactly as a redraw or a re-read that
        fails does. Status keeps reading the repair; nothing types on the repair alone.
        """
        if not muse_frame_needs_repair(screen):
            return screen
        # The process the verification just proved, by the same pin the
        # verification read: a custom pane's identity, else the anchor.
        self._verify_muse_harness(pane_id)
        identity = (self.record.custom_process_identity
                    if self.record.adapter == "herdr-pane"
                    else self.record.harness_anchor)
        redraw = getattr(self.client, "redraw_harness_process", None)
        if identity is None or not callable(redraw):
            raise HerdrUnavailable(
                f"pane {pane_id} holds Muse's settings notice over its editor rule and "
                "pins no harness process to redraw"
            )
        redraw(identity)
        # The redraw usually lands within the settle the signal already waited
        # out; a hot host can starve the repaint past it, so the re-read polls
        # briefly rather than judging one early look.
        deadline = time.monotonic() + 2.0
        while True:
            self._verify_muse_harness(pane_id)
            clean = self._muse_status_screen(pane_id)
            self._verify_muse_harness(pane_id)
            if not muse_frame_needs_repair(clean):
                return clean
            if time.monotonic() >= deadline:
                raise HerdrUnavailable(
                    f"pane {pane_id} still holds Muse's settings notice over its editor "
                    "rule after a redraw, so it may be a draft rather than damage"
                )
            time.sleep(0.1)

    def _muse_paste_baseline(self, pane_id: str, command: str) -> str:
        """Prove that the pinned Muse pane may take one literal paste now, and return the
        screen that the paste must change.

        The pane must show Muse's empty editor with exactly one status footer, read between two
        checks of the pinned process. Muse 1.4 scrolls its versioned header away, so the process
        pin, not the header, says the screen is Muse's. Any recognized footer mode will do:
        ``YOLO``, ``Auto-review``, the three-field standard footer, or ``Launch overrides``
        (#382 muse-approval-never-ready). That holds for an adopted pane too: the owner directed
        that an adopted Muse coordinator running in ``YOLO``, which cannot be cycled to
        ``Auto-review``, still take delivered messages, so the approval mode no longer gates
        input. The mode never limited where a misroute lands: a program that replaces the pinned
        one between a check and a write is not the one whose footer was read, so the process
        checks around every effect, not the footer, are the misroute defense (#395
        muse-launch-overrides-input).

        Nothing has been typed when this returns, so every refusal is ``PromptNotStaged``: the
        prompt stays pending instead of being quarantined as possibly submitted.
        """
        try:
            if "\0" in command or "\x1b" in command:
                raise HerdrUnavailable(
                    "Muse pane prompts cannot contain NUL or terminal escape characters"
                )
            info = self.pane_info(pane_id)
            if info.status != "idle":
                raise HerdrUnavailable(
                    f"custom pane {pane_id} is not at a verified idle Muse composer "
                    f"(status {info.status})"
                )
            self._verify_muse_harness(pane_id)
            before = self._muse_status_screen(pane_id)
            self._verify_muse_harness(pane_id)
            # A repaired frame redraws first, and only the clean re-read may
            # prove the empty editor this paste needs (#3412).
            before = self._muse_screen_ready_to_type(pane_id, before)
            if not muse_verified_process_idle_composer(before):
                raise HerdrUnavailable(
                    f"pane {pane_id} does not show an empty Muse editor with one status footer"
                )
        except PromptNotStaged:
            raise
        except (HerdrUnavailable, AgentDeliveryError) as exc:
            raise PromptNotStaged(f"{exc}; nothing was typed") from exc
        return before

    def working_wait_proves_printed(self) -> bool:
        """The Muse ``working`` wait reads the screen for the submitted prompt,
        never Herdr's state alone (#2615 chat-receipt-reaction-missing)."""
        return self._uses_muse_composer()

    def wait_agent_status(self, pane_id: str, status: str, timeout_ms: int) -> None:
        """Wait for ``status``; a delivery confirmation ("working") also needs the pinned
        recipient to hold afterwards, so a replacement's state never confirms delivery."""
        self._wait_agent_status_unchecked(pane_id, status, timeout_ms)
        if status == "working":
            self.verify_recipient(pane_id)

    def _wait_agent_status_unchecked(self, pane_id: str, status: str, timeout_ms: int) -> None:
        if self.record.adapter == "herdr-relay":
            deadline = time.monotonic() + timeout_ms / 1000
            while True:
                observed = self.pane_info(pane_id).status
                if observed == status:
                    return
                if time.monotonic() >= deadline:
                    raise HerdrUnavailable(
                        f"relayed {self.record.harness} in pane {pane_id} did not become {status} "
                        f"within {timeout_ms} ms (last {observed})"
                    )
                time.sleep(min(0.2, max(0.0, deadline - time.monotonic())))
        if self._uses_muse_composer() and status == "working":
            if self.custom_submission is None:
                raise HerdrUnavailable(
                    "custom pane harness has no pending submission receipt"
                )
            staged, command, prior_count = self.custom_submission
            deadline = time.monotonic() + timeout_ms / 1000
            while time.monotonic() < deadline:
                self._verify_muse_harness(pane_id)
                screen = self._muse_status_screen(pane_id)
                self._verify_muse_harness(pane_id)
                if (screen != staged
                        and muse_verified_process_prompt_transcript_count(screen, command)
                        > prior_count
                        and not muse_verified_process_paste_in_composer(screen, command)):
                    self.custom_submission = None
                    return
                time.sleep(min(0.05, max(0.0, deadline - time.monotonic())))
            raise HerdrUnavailable(
                "Muse did not show a verified post-Enter screen transition"
            )
        if self.goal_objective is None or status != "working":
            self.client.wait_agent_status(pane_id, status, timeout_ms)
            return
        started = time.monotonic()
        working = True
        try:
            self.client.wait_agent_status(pane_id, status, min(1000, timeout_ms))
        except HerdrUnavailable:
            working = False
        # The picker is looked for either way (#3180): a lane already
        # pursuing a goal reports working with its Replace picker
        # standing open, and a wait that took that at face value left
        # the picker blocking every prompt behind it. Only this
        # delivery's own strict picker, Replace highlighted, is
        # confirmed; anything else keeps the wait's own verdict.
        self.pane_info(pane_id)
        screen = self.client.read(pane_id, source="visible", lines=200)
        if _goal_replacement_selected(screen, self.goal_objective):
            try:
                self._guarded().send_keys(pane_id, "Enter")
            except ProbableMisroute as exc:
                self._countermand(pane_id, "Enter", "identity-changed-after-write",
                                  f"goal confirmation: {exc}")
            working = False
        if working:
            return
        remaining = max(1, timeout_ms - int((time.monotonic() - started) * 1000))
        self.client.wait_agent_status(pane_id, status, remaining)

    def read(self, pane_id: str, *, source: str, lines: int) -> str:
        return self.client.read(pane_id, source=source, lines=lines)

    def read_screen(self, pane_id: str) -> str:
        return self.client.read_screen(pane_id)


def _proc_pids() -> list[int]:
    """Every process id /proc lists: the processes the live-holder scan
    inspects. One function, so a test can hand the scan its own process
    tree instead of every same-uid process on a shared host."""
    return [int(name) for name in os.listdir("/proc") if name.isdigit()]


# --- The role-effective tree, read-only -------------------------------
#
# The manager, park, and departure commands are the Rust edition's,
# and a lane this edition creates records no edge; the one
# coordination field it writes is the deliberate-unowned marker on
# its own starts, so a lane it creates keeps counting instead of
# spending a span only in its own check. It must also read the tree
# the Rust edition recorded: the cap, the
# children counts, and the list ordering all derive from the one
# tree below, mirroring the Rust `effective_tree`/`edge_authority`
# and its coordination-field validators. A recorded edge alone
# never creates authority: the designated coordinator needs no
# grant, a creation edge authorizes exactly the helper it created,
# and every other real manager holds a current explicit grant.

_PROOF_ANCESTRY = "harness-ancestry"
_PROOF_ASSIGNED = "assigned"
_MAX_PARK_SECONDS = 7.0 * 86_400.0
_FINISHED_VERDICT_CHARS = 160
_ABSENT = object()
def _journal_sources(sources: Sequence[str]) -> str:
    """The lanes standing restart journals name, as a refusal spells
    them. A refused name may stand only as a replace's `new_name`,
    where a rerun of that name finds no record and no archive, so
    the source lane is the one every remedy has to send the
    operator to."""
    return " or ".join(repr(source) for source in sorted(set(sources)))


def _rust_loser_remedy(sources: Sequence[str] = ()) -> str:
    """The conditional remedy every restart-journal refusal carries
    (#3437 loser retirement). This edition has no token lineage to
    attribute a switch or replace copy strictly, so it retires
    nothing and names no custody ids; a Rust owner route on the
    lane the journal names makes that judgement. Guidance hands
    over no sources, because it's infallible and the names it
    prints may be every counted lane an unreadable journal pinned
    rather than lanes any journal named; the journal's own lane
    is the honest answer there, exactly as the Rust edition
    spells its constant."""
    lane = _journal_sources(sources) if sources else "its own lane"
    return (
        "if it's a superseded switch or replace copy no operation can "
        f"finish, a Rust revive, restart, or switch rerun of {lane} "
        "retires it into `.restarts/custody/retired/` and reports it, "
        "and if it's an exited restart journal whose lane no longer "
        "stands, the Rust edition's `agentctl doctor` names it and "
        "`doctor --repair-orphan-restart-journals` retires it on the "
        "same terms; this edition won't retire it")


@dataclass(frozen=True)
class _ControlEdge:
    agent: str
    registry: str
    token: str
    proof: str


@dataclass(frozen=True)
class _ManagerRole:
    state: str
    root_registry: str | None
    root_token: str | None
    proof_token: str | None


@dataclass(frozen=True)
class _ControlNode:
    name: str
    token: str
    former_tokens: tuple[str, ...]
    managed_by: _ControlEdge | None
    created_by: _ControlEdge | None
    lifecycle: str
    manager_role: _ManagerRole | None
    parked_review_at: float | None  # the park's review, when parked
    unowned: bool
    finished: bool
    departing: bool
    standing: bool
    now: float

    def answers_to(self, token: str) -> bool:
        return self.token == token or token in self.former_tokens

    def live(self) -> bool:
        return self.lifecycle in ("running", "starting")

    def terminal(self) -> bool:
        return self.lifecycle in ("stopping", "stopped", "launch_failed")

    def park_overdue(self) -> bool:
        return self.parked_review_at is not None and self.now >= self.parked_review_at

    def finished_for(self, designated: str | None) -> bool:
        """Finished as the tree judges it: designation wins over a
        stamp, though never over a terminal lifecycle."""
        return self.terminal() or (
            self.finished and not self.standing and self.name != designated)

    def holds_nothing(self, designated: str | None) -> str | None:
        """Why this lane can't hold reports, when it can't.

        Designation wins over a declined or revoked role as it wins
        over a finished stamp, because a root that held nothing
        would leave its rewired reports unclassified with no remedy:
        `manage --by` would refuse it and `manager grant` refuses
        the coordinator itself. The state stays on the record rather
        than clearing, so a later root move finds a declined
        previous coordinator still declined. Departing, parked, and
        terminal still hold nothing, root included, and a standing
        agent's stamp finishes nothing."""
        if self.departing:
            return "departing"
        if self.parked_review_at is not None:
            return "parked"
        if self.finished_for(designated):
            return "finished"
        if self.name == designated:
            return None
        if self.manager_role is not None and self.manager_role.state in (
                "declined", "revoked"):
            return self.manager_role.state
        return None


@dataclass(frozen=True)
class _EffectiveTree:
    raw: dict[str, str | None]
    parents: dict[str, str | None]
    notes: dict[str, str]
    counting: dict[str, bool]
    departing: dict[str, bool]
    authority: dict[str, str | None]
    # The snapshot's nodes themselves, because guidance built from
    # names alone can't tell a movable lane from an overdue park.
    nodes: tuple[_ControlNode, ...] = ()


@dataclass(frozen=True)
class _Departures:
    tokens: tuple[str, ...]  # exact current tokens the markers name
    malformed: tuple[str, ...]

    def require_clean(self) -> None:
        if self.malformed:
            raise AgentDeliveryError(
                f"malformed departure marker(s) {', '.join(self.malformed)}: a corrupt "
                "marker can't be told from a departure, so tree reads and writes stop "
                "until an operator removes it; `agentctl org audit` still lists what stands")


@dataclass(frozen=True)
class _RestartJournal:
    """One standing `.restarts/` journal the strict reader judged:
    the lane its document names, every name it reserves (a
    replace's `new_name` included), its phase, and the exact path
    and document, so a refusal can name the source lane and resume
    can judge a handoff pair whole rather than by phase alone."""

    name: str
    names: frozenset[str]
    phase: str
    path: Path
    document: dict[str, object]


def _json_strict_equal(left: object, right: object) -> bool:
    """Whole-document JSON equality on the Rust reader's terms,
    where `1`, `1.0` and `true` are three different values.
    Python's `==` folds all three together, so a clone that
    changed a term's kind would otherwise read as the original."""
    if type(left) is not type(right):
        return False
    if isinstance(left, dict) and isinstance(right, dict):
        return (left.keys() == right.keys()
                and all(_json_strict_equal(left[key], right[key])
                        for key in left))
    if isinstance(left, list) and isinstance(right, list):
        return (len(left) == len(right)
                and all(_json_strict_equal(one, other)
                        for one, other in zip(left, right)))
    return bool(left == right)


def _byte_len(value: str) -> int:
    """A string's UTF-8 length, as the Rust validators' `len()` reads
    it; a lone surrogate this edition's loader let through is longer
    than any bound, never a crash."""
    try:
        return len(value.encode("utf-8"))
    except UnicodeEncodeError:
        return 1 << 30


def _f64(value: object) -> float | None:
    """One JSON number as an f64 field decodes it, else None: a
    boolean, a string, and an integer past the f64 range are no
    number here."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    try:
        return float(value)
    except OverflowError:
        return None


def _finite_time(value: float) -> bool:
    return math.isfinite(value) and value >= 0.0


def _optional(document: dict[str, object], key: str) -> object:
    """An optional field's value: _ABSENT for absent or null, as a
    serde `Option` decodes both."""
    value = document.get(key, _ABSENT)
    return _ABSENT if value is None else value


def _optional_string(document: dict[str, object], key: str) -> str | None | object:
    """An `Option<String>`: the string, None when absent, _ABSENT
    when the stored type is no string at all (the whole field then
    fails to decode)."""
    value = _optional(document, key)
    if value is _ABSENT:
        return None
    return value if isinstance(value, str) else _ABSENT


def _optional_time(document: dict[str, object], key: str) -> float | None | object:
    value = _optional(document, key)
    if value is _ABSENT:
        return None
    number = _f64(value)
    return number if number is not None else _ABSENT


def _proof_kind(proof: object) -> str | None:
    if isinstance(proof, dict):
        kind = proof.get("kind")
        return kind if isinstance(kind, str) else None
    return None


def _valid_proof(proof: object) -> bool:
    """Whether a proof object has the shape its kind promises. Agent
    proofs name a generation; the owner console names a user, and
    tool-written markers name the operation that settled them."""
    kind = _proof_kind(proof)
    if not isinstance(proof, dict):
        return False
    if kind in ("designated-coordinator", "manager", "previous-coordinator",
                "self", "agent"):
        agent_name, token = proof.get("agent"), proof.get("token")
        return (isinstance(agent_name, str) and registry_layout.is_agent_name(agent_name)
                and isinstance(token, str) and bool(token) and _byte_len(token) <= 512)
    if kind == "owner-console":
        user = proof.get("user")
        return (isinstance(user, str) and bool(user) and _byte_len(user) <= 128
                and "\n" not in user)
    return kind in ("unproved", "departure", "revive", "coordinator-replacement", "stop")


def _decode_edge(value: object) -> _ControlEdge | None:
    """The well-formed edge `value` carries, else None: four strings,
    a valid agent name, and a nonempty token, as the Rust edge
    decode reads it (an empty registry is still an edge; it just
    resolves in no registry)."""
    if not isinstance(value, dict):
        return None
    named = value.get("agent")
    edge_registry = value.get("registry")
    token = value.get("token")
    proof = value.get("proof")
    if not (isinstance(named, str) and registry_layout.is_agent_name(named)
            and isinstance(edge_registry, str)
            and isinstance(token, str) and token
            and isinstance(proof, str)):
        return None
    return _ControlEdge(named, edge_registry, token, proof)


def _valid_edge(edge: _ControlEdge) -> bool:
    """An edge a writer promises to restore from: absolute registry
    and one of the two proofs, beyond the plain decode."""
    return (registry_layout.is_agent_name(edge.agent) and bool(edge.token)
            and edge.registry.startswith("/")
            and edge.proof in (_PROOF_ANCESTRY, _PROOF_ASSIGNED))


def _decoded_manager_role(value: object) -> _ManagerRole | None:
    """The well-formed manager role a record carries, else None: a
    malformed or newer-schema value reads as no authority this build
    can judge. The stored types must decode first (a grant id that
    isn't a string fails the whole field, unknown keys don't), then
    the state's own proof and grant facts must hold."""
    if not isinstance(value, dict):
        return None
    schema, state = value.get("schema"), value.get("state")
    changed_at = _f64(value.get("changed_at"))
    if "proof" not in value or not isinstance(schema, str) \
            or not isinstance(state, str) or changed_at is None:
        return None
    grant_id = _optional_string(value, "grant_id")
    charter_message_id = _optional_string(value, "charter_message_id")
    brief_sha256 = _optional_string(value, "brief_sha256")
    attempt = _optional(value, "charter_attempt")
    if _ABSENT in (grant_id, charter_message_id, brief_sha256):
        return None
    if attempt is not _ABSENT and (
            isinstance(attempt, bool) or not isinstance(attempt, int)
            or not 0 <= attempt < 2**64):
        return None
    root = _optional(value, "root")
    root_name = root_registry = root_token = None
    if root is not _ABSENT:
        if not isinstance(root, dict):
            return None
        root_name, root_registry, root_token = (
            root.get("name"), root.get("registry"), root.get("token"))
        if not all(isinstance(item, str)
                   for item in (root_name, root_registry, root_token)):
            return None
    root_ok = root is _ABSENT or (
        isinstance(root_name, str) and registry_layout.is_agent_name(root_name)
        and isinstance(root_token, str) and bool(root_token)
        and isinstance(root_registry, str) and root_registry.startswith("/"))
    proof = value.get("proof")
    kind = _proof_kind(proof)
    proof_ok = _valid_proof(proof) and (
        (state == "granted" and kind in (
            "designated-coordinator", "manager", "owner-console",
            "previous-coordinator"))
        or (state == "declined" and kind == "self")
        or (state == "revoked" and kind in (
            "designated-coordinator", "manager", "owner-console")))
    def journal_id(item: object) -> bool:
        return isinstance(item, str) and _JOURNAL_ID.fullmatch(item) is not None

    granted_ok = state != "granted" or (journal_id(grant_id) and root is not _ABSENT and root_ok)
    if not (schema == "agentctl-manager-role/v1"
            and state in ("granted", "declined", "revoked")
            and _finite_time(changed_at) and proof_ok and granted_ok
            and (grant_id is None or journal_id(grant_id)) and root_ok
            and (attempt is _ABSENT or (isinstance(attempt, int) and attempt >= 1))
            and (charter_message_id is None or (isinstance(charter_message_id, str)
                 and bool(charter_message_id) and _byte_len(charter_message_id) <= 255))
            and (brief_sha256 is None or (isinstance(brief_sha256, str)
                 and _byte_len(brief_sha256) == 64
                 and all(character in "0123456789abcdefABCDEF"
                         for character in brief_sha256)))):
        return None
    proof_token = proof.get("token") if isinstance(proof, dict) else None
    return _ManagerRole(
        state,
        root_registry if isinstance(root_registry, str) else None,
        root_token if isinstance(root_token, str) else None,
        proof_token if isinstance(proof_token, str) else None)


def _decoded_parked_review(value: object) -> float | None:
    """The review time of the park a record carries, only when it's
    the park the writer promises: a review after the park and at
    most seven days on, one bounded reason line, and a coordinator
    or owner proof. Anything else reads as not parked."""
    if not isinstance(value, dict):
        return None
    parked_at, review_at = _f64(value.get("parked_at")), _f64(value.get("review_at"))
    reason = value.get("reason")
    previous = _optional(value, "previous_managed_by")
    previous_edge = None if previous is _ABSENT else _decode_edge(previous)
    if previous is not _ABSENT and (
            not isinstance(previous, dict)
            or any(not isinstance(previous.get(key), str)
                   for key in ("agent", "registry", "token", "proof"))):
        return None  # the stored edge doesn't even decode
    if parked_at is None or review_at is None or not isinstance(reason, str) \
            or "parked_by" not in value:
        return None
    try:
        reason_ok = validated_purpose(reason) == reason
    except AgentDeliveryError:
        reason_ok = False
    if not (value.get("schema") == "agentctl-parked/v1"
            and _finite_time(parked_at) and _finite_time(review_at)
            and review_at > parked_at
            and review_at - parked_at <= _MAX_PARK_SECONDS
            and reason_ok
            and _valid_proof(value.get("parked_by"))
            and _proof_kind(value.get("parked_by")) in (
                "designated-coordinator", "owner-console")
            and (previous is _ABSENT
                 or (previous_edge is not None and _valid_edge(previous_edge)))):
        return None
    return review_at


def _has_unowned_marker(value: object) -> bool:
    if not isinstance(value, dict) or "proof" not in value:
        return False
    unowned_at = _f64(value.get("unowned_at"))
    reason = _optional_string(value, "reason")
    return (value.get("schema") == "agentctl-unowned/v1"
            and unowned_at is not None and _finite_time(unowned_at)
            and _valid_proof(value.get("proof"))
            and reason is not _ABSENT
            and (reason is None or (isinstance(reason, str) and bool(reason)
                 and _byte_len(reason) <= 64 and "\n" not in reason)))


def _has_finished_stamp(value: object) -> bool:
    if not isinstance(value, dict):
        return False
    kind, since = value.get("kind"), _f64(value.get("since"))
    turn_stamp = _optional_time(value, "turn_stamp")
    turn_end = _optional_time(value, "turn_end")
    verdict = _optional_string(value, "verdict")
    if _ABSENT in (turn_stamp, turn_end, verdict) or since is None:
        return False
    if kind in ("done", "blocked", "child-done"):
        verdict_ok = (isinstance(verdict, str) and bool(verdict)
                      and len(verdict) <= _FINISHED_VERDICT_CHARS
                      and "\n" not in verdict and "\r" not in verdict)
    else:
        verdict_ok = kind == "dead"
    return (value.get("schema") == "agentctl-finished/v1"
            and isinstance(kind, str) and _finite_time(since)
            and (turn_stamp is None
                 or (isinstance(turn_stamp, float) and math.isfinite(turn_stamp)))
            and (turn_end is None
                 or (isinstance(turn_end, float) and _finite_time(turn_end)))
            and verdict_ok)


@dataclass(frozen=True)
class _DirectReportAssessment:
    """One direct-report snapshot (#3015): the configured cap and its
    settings warning, the designated root when one resolves, every
    readable manager's live effective direct reports in name order,
    the live tree children beside them and the root's stranded lanes
    (#3129), the unreadable records that count for nobody, and
    whether a designation file exists that resolves to nobody."""

    cap: int
    settings_warning: str | None
    root: str | None
    reports: dict[str, tuple[str, ...]]
    tree_children: dict[str, tuple[str, ...]]
    stranded: tuple[str, ...]
    corrupt: tuple[str, ...]
    designation_unresolved: bool
    nodes: tuple[_ControlNode, ...] = ()


class ManagedAgents:
    """Registry-backed API for a coordinator's visible foreign-harness workers."""

    def __init__(self, client: HerdrClient, registry: str | Path = ".herdr-agents") -> None:
        self.client = client
        self.registry = Path(os.path.abspath(registry))
        # Tests may set this explicit override. Production policy is read for
        # each operation that needs it, so a long-running manager cannot retain
        # a stale placement label.
        self.project_workspace: str | None = None
        # Tests may set this explicit launch environment override (``None`` reads
        # ``profiles.json``; use ``False`` for an explicit absence).
        self.launch_env_override: LaunchEnv | None | bool = None
        # Alias note state: one note per process, and the alias resolved
        # through, for JSON output (#1777 agentctl-rename-keep-alias).
        self._alias_noted = False
        self.alias_used: dict[str, object] | None = None
        # Latest transcript models by path, stamp-cached (#2838): a pass
        # rereads only transcripts whose length or mtime changed.
        self._latest_models: dict[Path, tuple[tuple[int, int], str | None]] = {}
        self._latest_models_lock = threading.Lock()
        # Journal-bearing bridges the last ordering could not judge
        # (#3085), as unchecked rows for the listing to render.
        self.unchecked_bridges: list[str] = []

    def _project_launch_env(self) -> LaunchEnv | None:
        """The registry's ``launch_env``, refusing one whose file or directories are missing."""
        if self.launch_env_override is False:
            return None
        if isinstance(self.launch_env_override, LaunchEnv):
            return self.launch_env_override
        launch_env = launch_env_for_registry(self.registry)
        if launch_env is not None:
            launch_env.check_present()
        return launch_env

    def _project_workspace(self) -> str | None:
        return self.project_workspace or workspace_for_registry(self.registry)

    def _target(self, record: AgentRecord) -> agent.Target:
        return record.target()

    def _policy_target(self, record: AgentRecord) -> agent.Target:
        return record.target(self._project_workspace())

    def _prepare(self) -> None:
        self.registry.mkdir(mode=0o700, parents=True, exist_ok=True)
        agent._validate_private_directory(str(self.registry), "agent registry", tighten=True)

    @contextmanager
    def _lock(self, name: str, *, note_alias: bool = True) -> Iterator[None]:
        self._prepare()
        _name(name)
        # The lifecycle lock belongs to the agent: locking by a kept old
        # name locks the renamed agent (#1777).
        name = self._resolve_alias(name, note=note_alias)
        registry_layout.prepare_locks(self.registry)
        # Locks live outside agent directories, so stop/reuse cannot replace a held inode. The
        # lock follows the agent's directory (#593 registry-agents-subdir). A layout-1 agent is
        # locked where older builds lock it, so they still exclude each other, and where
        # layout 2 locks it, so an operation that moves it between layouts still excludes
        # every new build -- both locks in one ordinary acquisition (#2834
        # agentctl-delivery-lag), checking both layouts' urgent and watcher gates at once
        # and holding neither lock while it sleeps. This edition has no urgent or watcher
        # sender, no waiter record, and no deadline here: the wait is 10 ms
        # polling with no total bound (the 300 s cap bounds deference only), and a holder
        # never yields between probes, which the guarantee allows -- it binds new waiters,
        # not holders. A migration that moved the agent while this waited therefore
        # leaves the layout-2 lock already held, with no retake a lower waiter could
        # slip into; only a set no
        # lock of which still guards the agent is taken again. A set this thread already
        # holds whole is one more counted hold, gates unchecked (#1723), so a nested hold
        # never defers to the ranked waiter waiting for the outer one.
        for _ in range(8):
            location = registry_layout.locate(self.registry, name)
            files: list[registry_layout._LifecycleLockFiles] = []
            try:
                files = registry_layout._open_lifecycle_locks(self.registry, name, location)
                if not registry_layout._acquire_lifecycle_locks(files, counted=True):
                    continue
                current = registry_layout._current_lifecycle_locks(self.registry, name, files)
                if current is None:
                    continue
                files = current
                yield
                return
            finally:
                registry_layout._close_lifecycle_locks(files, counted=True)
        raise AgentDeliveryError(
            f"agent {name!r} kept moving between registry layouts while its lifecycle lock was taken"
        )

    @contextmanager
    def _operation_lock(self, name: str, what: str) -> Iterator[None]:
        """The one fresh or restart operation a lane can have running,
        on the Rust edition's terms and lock file (#3437 review).

        Python's restart took no such lock, so it could enter during
        a Rust restart's idle wait, where its strict reader skips a
        planned ordinary journal just as Rust's does. The standing
        proofs caught the moved generation before anything wrote by
        name, but the claim that one operation runs at a time wasn't
        true across editions. Nobody waits for this lock, which is
        why it can't deadlock the global order, and it isn't
        counted as a reentrant hold: a second attempt in this
        process contends rather than reading as the first one's."""
        self._prepare()
        _name(name)
        registry_layout.prepare_locks(self.registry)
        descriptor = agent._open_private_lock(
            str(registry_layout.locks_directory(self.registry)
                / f"{name}.operation.lock"),
            "agent operation lock",
        )
        try:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise AgentDeliveryError(
                    f"another restart, harness switch or replace of {name!r} is "
                    f"already running, so {what} refused before it settled, "
                    "cancelled, exited or recycled anything; rerun it once that "
                    "operation finishes, and it will judge the journal that "
                    "operation leaves"
                ) from None
            yield
        finally:
            os.close(descriptor)

    @contextmanager
    def _chat_binding_lock(self) -> Iterator[None]:
        """Hold the registry's chat-binding lock (#2818, #2839), the
        same flock the Rust binds and rename hold, and its
        dead-binding sweep tries. Lock order, everywhere: this lock
        first; then, in a rename only, the sorted agent name locks,
        the identity lock, and the queue and pane locks; then one
        bridge state lock at a time. No path takes them in the other
        order, so the order cannot cycle. The underscore is
        load-bearing: no agent name holds one, so this fixed lock can
        never be a layout-1 agent's ``.<name>.lock``."""
        self._prepare()
        descriptor = agent._open_private_lock(
            str(self.registry / ".chat_binding.lock"), "chat binding lock"
        )
        took = False
        try:
            took = agent._acquire_flock(descriptor)
            yield
        finally:
            agent._release_flock(descriptor, took)
            os.close(descriptor)

    @contextmanager
    def _identity_transaction(self) -> Iterator[None]:
        """Serialize live native-session claims across start and adoption."""
        self._prepare()
        descriptor = agent._open_private_lock(
            str(self.registry / ".identity.lock"), "agent identity lock"
        )
        took = False
        try:
            took = agent._acquire_flock(descriptor)
            yield
        finally:
            agent._release_flock(descriptor, took)
            os.close(descriptor)

    @contextmanager
    def _direct_reports_lock(self) -> Iterator[None]:
        """Hold the registry's direct-report cap lock (#3015), the same
        ``.direct_reports.lock`` flock the Rust edition holds. It is a
        leaf: taken only after any lifecycle locks and the identity
        lock a path already holds, and no lifecycle, identity, queue,
        pane, or designation lock is taken inside it; the Rust
        edition's coordinator replacement, repair apply, and org write
        hold the designation lock before it (#3129, #3135), and no path here waits
        for that lock at all. A start drops it
        after its first record save, before launch and brief, so the
        check and the record creation are serialised across editions
        without serialising launches. The underscore is load-bearing:
        no agent name holds one."""
        self._prepare()
        descriptor = agent._open_private_lock(
            str(self.registry / ".direct_reports.lock"), "direct-report cap lock"
        )
        took = False
        try:
            took = agent._acquire_flock(descriptor)
            yield
        finally:
            agent._release_flock(descriptor, took)
            os.close(descriptor)

    def _read_departures(self) -> _Departures:
        """`REGISTRY/departures/` without creating anything, as the
        Rust `read_departures` reads it. An absent directory is no
        departures, while an unreadable one — a file standing where
        the directory belongs, permissions that won't open it, an
        entry the scan itself can't read — is a malformed finding,
        because a permissions problem shouldn't fail open where a
        malformed marker fails closed: the reader can't tell either
        from a departure it couldn't see. A `.json` file that
        doesn't decode as a well-formed private marker naming its
        own nonce is malformed too. Exact current-token matching is
        load-bearing, since a revived successor answers to the old
        token only through its former tokens."""
        directory = self.registry / "departures"
        malformed: list[str] = []
        try:
            scan = os.scandir(directory)
        except FileNotFoundError:
            return _Departures((), ())
        except OSError:
            return _Departures((), (str(directory),))
        paths: list[Path] = []
        with scan:
            while True:
                try:
                    entry = next(scan)
                except StopIteration:
                    break
                except OSError:
                    malformed.append(str(directory))
                    continue
                paths.append(Path(entry.path))
        paths.sort()
        tokens: list[str] = []
        for path in paths:
            if path.suffix != ".json":
                continue
            try:
                value = agent._read_queue_json(
                    str(path), "departure marker", require_private=True)
            except Exception:
                value = None
            marker = value if isinstance(value, dict) else {}
            nonce, named, token = (marker.get("nonce"), marker.get("agent"),
                                   marker.get("token"))
            began_at = _f64(marker.get("began_at"))
            if (marker.get("schema") == "agentctl-departure/v1"
                    and isinstance(nonce, str) and _JOURNAL_ID.fullmatch(nonce)
                    and path.stem == nonce
                    and isinstance(named, str) and registry_layout.is_agent_name(named)
                    and isinstance(token, str) and token
                    and began_at is not None and _finite_time(began_at)):
                tokens.append(token)
            else:
                malformed.append(str(path))
        return _Departures(tuple(tokens), tuple(malformed))

    def _control_nodes(
            self, documents: dict[str, dict[str, object]],
            departures: _Departures, now: float) -> list[_ControlNode]:
        """Every readable document as a control node at one snapshot
        instant, in name order. Coordination fields come from where
        the record kind keeps them (`_record_field`), a malformed one
        reads as absent, and only an exact current token departs."""
        nodes = []
        for name in sorted(documents):
            document = documents[name]
            token = document.get("token")
            former = self._record_field(document, "former_tokens")
            lifecycle = document.get("lifecycle")
            nodes.append(_ControlNode(
                name=name,
                token=token if isinstance(token, str) else "",
                former_tokens=tuple(
                    item for item in former if isinstance(item, str))
                if isinstance(former, list) else (),
                managed_by=_decode_edge(self._record_field(document, "managed_by")),
                created_by=_decode_edge(self._record_field(document, "created_by")),
                lifecycle=lifecycle if isinstance(lifecycle, str) else "",
                manager_role=_decoded_manager_role(
                    self._record_field(document, "manager_role")),
                parked_review_at=_decoded_parked_review(
                    self._record_field(document, "parked")),
                unowned=_has_unowned_marker(self._record_field(document, "unowned")),
                finished=_has_finished_stamp(self._record_field(document, "finished")),
                departing=isinstance(token, str) and token in departures.tokens,
                standing=self._record_field(document, "standing") is True,
                now=now,
            ))
        return nodes

    def _current_grant(
            self, nodes: Sequence[_ControlNode], manager: _ControlNode) -> bool:
        """Whether `manager` holds a current explicit grant here. The
        recorded root is provenance, so a changed coordinator
        doesn't stale a grant; another registry's grant, or root or
        granter tokens two records answer to, isn't current."""
        role = manager.manager_role
        registry_components = self._path_components(
            self._realpath_or_spelled(self.registry))
        if role is None or role.state != "granted" \
                or role.root_registry is None or role.root_token is None \
                or self._path_components(role.root_registry) != registry_components:
            return False

        def ambiguous(token: str) -> bool:
            return sum(node.answers_to(token) for node in nodes) > 1

        return not ambiguous(role.root_token) and not (
            role.proof_token is not None and ambiguous(role.proof_token))

    def _effective_tree(
            self, documents: dict[str, dict[str, object]],
            designated: str | None, *,
            departures: _Departures | None = None,
            now: float | None = None) -> _EffectiveTree:
        """The one role-effective tree every reader here derives.

        `raw` keeps the recorded resolved parents as annotations.
        `parents` is the shape: the coordinator has none, a parked
        lane sits on the coordinator's list, and everyone else walks
        the recorded chain skipping unauthorized edges to the first
        authorized manager not already on the walk. A seen set ends
        that walk, never a depth bound, so a nominal chain reaches
        a granted ancestor however far away it stands while a cycle
        still finds nobody. A walk that ends, leaves the
        registry, or closes on itself leaves the lane parentless; a
        deterministic cut then settles a cycle the authorized edges
        themselves form, at the first walked member on it, and every
        remaining parentless agent hangs under the coordinator.
        Counting is a fact about the lane, not about where display
        hung it: a live lane counts when its edge resolves, when a
        deliberate-unowned marker stands, or when its park's review
        has passed, and the coordinator never counts. One `now`
        judges every park in the snapshot. Callers that must fail
        closed on malformed departure markers (the cap) read them
        first and pass them in; ordering and children counts stay
        best-effort, as the Rust readers do."""
        if departures is None:
            departures = self._read_departures()
        nodes = self._control_nodes(
            documents, departures, time.time() if now is None else now)
        by_name = {node.name: node for node in nodes}
        # A designation naming no node roots nothing.
        designated = designated if designated in by_name else None
        registry_components = self._path_components(
            self._realpath_or_spelled(self.registry))

        def here(text: str) -> bool:
            return self._path_components(text) == registry_components

        def resolve(edge: _ControlEdge) -> _ControlNode | None:
            if not here(edge.registry):
                return None
            named = by_name.get(edge.agent)
            if named is not None and named.answers_to(edge.token):
                return named
            return next((node for node in nodes if node.answers_to(edge.token)), None)

        def tree_parent(node: _ControlNode) -> _ControlNode | None:
            if node.managed_by is None:
                return None
            parent = resolve(node.managed_by)
            return parent if parent is not None and parent.name != node.name else None

        def edge_authority(node: _ControlNode, manager: _ControlNode) -> str | None:
            if manager.holds_nothing(designated) is not None:
                return None
            if manager.name == designated:
                return "coordinator"
            if self._current_grant(nodes, manager):
                return "grant"
            # Creation authority is edge-scoped: ancestry proof, and a
            # `created_by` in this registry naming a token that same
            # manager record answers to.
            if node.managed_by is not None and node.managed_by.proof == _PROOF_ANCESTRY \
                    and node.created_by is not None \
                    and here(node.created_by.registry) \
                    and manager.answers_to(node.created_by.token):
                return "creation"
            return None

        raw: dict[str, str | None] = {}
        recorded_authority: dict[str, str | None] = {}
        for node in nodes:
            parent = tree_parent(node)
            raw[node.name] = parent.name if parent is not None else None
            recorded_authority[node.name] = (
                edge_authority(node, parent) if parent is not None else None)
        parents: dict[str, str | None] = {}
        authority: dict[str, str | None] = {}
        notes: dict[str, str] = {}
        counting: dict[str, bool] = {}
        departing: dict[str, bool] = {}
        for node in nodes:
            departing[node.name] = node.departing
            resolved = raw[node.name] is not None
            if node.parked_review_at is not None:
                notes[node.name] = "parked-overdue" if node.park_overdue() else "parked"
            elif resolved:
                notes[node.name] = (
                    "managed" if recorded_authority[node.name] else "unclassified")
            elif node.unowned:
                notes[node.name] = "unowned"
            elif node.managed_by is not None:
                notes[node.name] = "manager-not-here"
            else:
                notes[node.name] = "unmanaged"
            counting[node.name] = node.live() and node.name != designated and (
                # Expiry changes the counting, not the ownership.
                node.park_overdue() if node.parked_review_at is not None
                else resolved or node.unowned)
            if node.name == designated:
                parents[node.name] = None
                authority[node.name] = None
                continue
            if node.parked_review_at is not None:
                # Parking wins over an edge an older build may have
                # written beside the park.
                parents[node.name] = designated
                authority[node.name] = "coordinator" if designated else None
                continue
            # The roll-up walks until an authorized manager, the end
            # of the recorded chain, or a name this walk has already
            # seen. That last case is a nominal cycle, and it finds
            # nobody, so the coordinator fallback below claims the
            # lane for display under its standing note.
            seen = {node.name}
            current = node
            found: tuple[str, str] | None = None
            while True:
                manager = tree_parent(current)
                if manager is None or manager.name in seen:
                    break
                kind = edge_authority(current, manager)
                if kind is not None:
                    found = (manager.name, kind)
                    break
                seen.add(manager.name)
                current = manager
            parents[node.name] = found[0] if found else None
            authority[node.name] = found[1] if found else None
        # A cycle the authorized edges themselves form, cut only at a
        # walked node that's itself on it. One that merely leads into
        # a cycle keeps its parent, and the note keeps explaining the
        # counting for a parked lane.
        for node in nodes:
            seen = {node.name}
            current_name = parents[node.name]
            while current_name is not None:
                if current_name in seen:
                    if current_name == node.name:
                        parents[node.name] = None
                        if node.parked_review_at is None:
                            notes[node.name] = "cycle"
                    break
                seen.add(current_name)
                current_name = parents.get(current_name)
        if designated is not None:
            parents[designated] = None
            for name, standing_parent in parents.items():
                if standing_parent is None and name != designated:
                    parents[name] = designated
        return _EffectiveTree(
            raw, parents, notes, counting, departing, authority, tuple(nodes))

    def _direct_report_assessment(self) -> _DirectReportAssessment:
        """The effective control tree's live direct reports (#3015).

        The scan accepts every record class a registry scan reads
        (tmux, wrapper, and cloud records included, which the ordering
        documents drop). Names and reads follow the Rust snapshot
        (``registry::names``, then ``registry::directory`` and its
        one record read): a name is corrupt only when a record entry
        exists and cannot be read as one agent, so a layout-1 record
        beside a layout-2 queue-only directory, a file obstructing
        the other layout's record, a loose or unsafe directory, and
        an invalid record are all unreadable, while a layout-1 stray
        beside a layout-2 record still reads that record. A
        queue-only directory or a lone file is no agent. The
        role-effective tree (`_effective_tree`) then decides the
        parents and the counting over all readable lifecycles in name
        order, so a nominal, finished, parked, departing, declined,
        or revoked manager relieves nobody's span, an unexpired park
        spends none, and an overdue park or a deliberate-unowned
        marker counts at the root; lanes that were already
        free-floating still count for nobody. Departure markers are
        read first and a malformed one stops the cap, cap off
        included, because a corrupt marker can't be told from a
        departure; one snapshot time judges every park. Only live
        counted reports are kept, so stopped, stopping, and
        launch-failed records count nowhere."""
        departures = self._read_departures()
        departures.require_clean()
        now = time.time()
        cap, settings_warning = direct_report_cap(self.registry)
        documents, corrupt = self._coordination_documents()
        root = self._designated_name(documents)
        tree = self._effective_tree(documents, root, departures=departures, now=now)
        parents = tree.parents
        reports = {
            manager: tuple(sorted(
                child for child, parent in parents.items()
                if tree.counting.get(child) and parent == manager
                and child != manager
            ))
            for manager in sorted(documents)
        }
        # #3129: the tree beside the counted span. Only the root can
        # hold a child the cap doesn't count (a free-floating lane, an
        # unexpired park), and a stranded lane
        # is the narrow part of that load a repair may claim: it
        # names the root and this registry, with a token no readable
        # record here answers to, the lane itself included. A corrupt
        # record might answer to it, which is why the Rust repair
        # refuses --apply while one stands unreadable.
        live = {
            child for child, document in documents.items()
            if document.get("lifecycle") in ("running", "starting")
        }
        tree_children = {
            manager: tuple(sorted(
                child for child, parent in parents.items()
                if parent == manager and child != manager and child in live
            ))
            for manager in sorted(documents)
        }
        stranded: tuple[str, ...] = ()
        if root is not None:
            registry_components = self._path_components(
                self._realpath_or_spelled(self.registry))
            tokens: set[str] = set()
            for document in documents.values():
                tokens.update(self._record_tokens(document))
            stranded = tuple(sorted(
                child for child in live
                if child != root
                and (edge := self._managed_by_edge(documents[child])) is not None
                and edge[0] == root
                and self._path_components(edge[1]) == registry_components
                and edge[2] not in tokens
            ))
        return _DirectReportAssessment(
            cap=cap, settings_warning=settings_warning, root=root,
            reports=reports, tree_children=tree_children,
            stranded=stranded, corrupt=tuple(sorted(corrupt)),
            designation_unresolved=root is None
            and os.path.lexists(self.registry / "coordinator.json"),
            nodes=tree.nodes,
        )

    @staticmethod
    def _direct_report_snapshot_warnings(
            assessment: _DirectReportAssessment) -> list[str]:
        """Settings, corrupt-record, and unresolved-designation warnings
        of one snapshot, whenever the cap is enabled (#3015): a corrupt
        record or a designation that resolves to nobody is named even
        when there is no root to cap."""
        if assessment.cap == 0:
            return []
        warnings: list[str] = []
        if assessment.settings_warning is not None:
            warnings.append(assessment.settings_warning)
        if assessment.corrupt:
            warnings.append(
                "direct reports: unreadable records count for nobody and "
                f"were not guessed: {', '.join(assessment.corrupt)}")
        if assessment.designation_unresolved:
            warnings.append(
                "direct reports: the designated coordinator does not resolve "
                "to a readable record, so free-floating agents have no root "
                "to count under")
        return warnings

    def _caller_may_park(self, designated: str | None) -> bool:
        """Whether guidance may tell this process to park in its own
        voice, as the Rust `caller_may_park` judges it. Parking
        belongs to the designated coordinator or the owner at a
        console, so the answer keys on who's calling, never on
        whose span the guidance is about. A proved registered
        caller that isn't the coordinator generation gets the
        command attributed to who can run it, and so does an
        ambiguous or stale caller, because guidance shouldn't hand
        out a command on a guess. No registered caller at all keeps
        the direct voice: that's the owner or an unregistered
        operator process, and nobody proved a lane is reading."""
        from agentctl import relay, sender_header

        try:
            records = []
            for other in registry_layout.recorded_names(self.registry):
                try:
                    directory = registry_layout.directory(self.registry, other)
                    agent._validate_private_directory(str(directory), "agent directory")
                    records.append(AgentRecord._load_for_scan(
                        directory / "agent.json", other))
                except Exception:
                    continue
        except Exception:
            return False

        def acting(record: AgentRecord) -> CustomProcessIdentity | None:
            return record.harness_identity or record.custom_process_identity

        proof = relay.current_proof()
        if proof is not None:
            caller = (proof.sender, proof.sender_token)
        else:
            try:
                boot = sender_header.boot_id()
            except OSError:
                return True  # no ancestry proves nobody, as in Rust
            links = sender_header.ancestry()
            pins: list[tuple[int, AgentRecord]] = []
            for record in records:
                identity = acting(record)
                if (identity is None or identity.version != 1
                        or identity.boot_id != boot or identity.pid <= 0
                        or identity.starttime_ticks <= 0
                        or identity.executable_device <= 0
                        or identity.executable_inode <= 0):
                    continue
                depth = next((index for index, link in enumerate(links)
                              if link == (identity.pid, identity.starttime_ticks)), None)
                if depth is not None:
                    pins.append((depth, record))
            if not pins:
                return True
            nearest = min(depth for depth, _record in pins)
            at_nearest = [record for depth, record in pins if depth == nearest]
            if len(at_nearest) != 1:
                return False
            caller = (at_nearest[0].name, at_nearest[0].token)
        name, token = caller
        if name != designated:
            return False
        # Revalidate the proved caller against this scan: its exact
        # current token, answered to by nobody else, its pinned
        # process its alone, and a live lifecycle.
        if sum(token in self._record_tokens(record.to_document()) for record in records) > 1:
            return False
        caller_record = next((item for item in records if item.name == name), None)
        if caller_record is None or caller_record.token != token \
                or caller_record.lifecycle not in ("running", "starting"):
            return False
        identity = acting(caller_record)
        return identity is None or not any(
            other.name != name and (other_identity := acting(other)) is not None
            and other_identity.boot_id == identity.boot_id
            and other_identity.pid == identity.pid
            and other_identity.starttime_ticks == identity.starttime_ticks
            for other in records)

    def _pending_journal_names(self) -> set[str]:
        """Every name a pending revive, rename, or restart journal reserves.
        Only a revive journal pins exact record bytes by digest,
        while the others still owe their operation, so guidance
        names none of these lanes in a subset or a park command; an
        unreadable journal raises, and the caller pins every name
        instead."""
        from agentctl.revive import journals

        names = {str(journal["name"]) for journal in journals(self)}
        for journal in self._rename_journals():
            names.add(str(journal["old"]))
            names.add(str(journal["new"]))
        return names | self._restart_journal_names()

    def _restart_journal_names(self) -> set[str]:
        return {name for journal in self._restart_journals()
                for name in journal.names}

    def _restart_journals(self) -> list[_RestartJournal]:
        """The standing restart journals, each keeping the lane its document names beside the names it reserves, as the Rust reader judges
        them. Two shapes share the directory: an ordinary restart
        names `old_token`, and a `planned` one pins nobody, since
        nothing has been typed and the route's own reader ignores
        the phase; a harness switch or replace carries a
        `harness_switch` object and pins in every phase, its
        `replace.new_name` included. Another generation's ordinary
        journal is one `restart` drops on sight, so a readable live
        record under another token proves it stale here too, while
        an absent or unreadable record proves nothing. A document
        that isn't a well-formed journal raises, as the revive and
        rename readers do, because nobody can say which record it
        pins; the file itself reads at any mode, as a restart's own
        readers take it."""
        directory = self.registry / ".restarts"
        if not os.path.lexists(directory):
            return []
        agent._validate_private_directory(str(directory), "restart journal directory")
        journals: list[_RestartJournal] = []
        for path in sorted(directory.iterdir()):
            if path.name.startswith("."):
                continue

            def invalid() -> AgentDeliveryError:
                # A journal file is named for a generation, so it
                # masks where the path is still data; `custody`
                # stays literal, since that name is the finding.
                shown = (agent.display_path(str(path))
                         if path.name == "custody" else
                         f"{agent.display_path(str(path.parent))}/"
                         f"{_masked_journal_filename(os.fsencode(path.name))}")
                return AgentDeliveryError(
                    f"invalid restart journal: {shown}; "
                    "nobody can say which record it pins")
            if path.name == "custody":
                # Saved queue files a replace set aside, in their
                # own collection beside the journals. Only the real
                # private directory's exempt, as in Rust: a file, a
                # symlink or a world-readable directory at that name
                # isn't one this suite wrote.
                try:
                    agent._validate_private_directory(
                        str(path), "replace custody directory")
                except Exception:
                    raise invalid() from None
                continue

            if not (path.suffix == ".json" and _TOKEN_SHAPE.fullmatch(path.stem)
                    and path.is_file() and not path.is_symlink()):
                raise invalid()
            try:
                document = json.loads(path.read_bytes())
            except (OSError, ValueError):
                raise invalid() from None
            if not isinstance(document, dict):
                raise invalid()
            switch = isinstance(document.get("harness_switch"), dict)
            replace = document.get("replace")
            new_name = replace.get("new_name") if isinstance(replace, dict) else None
            name, phase = document.get("name"), document.get("phase")
            token = document.get("token" if switch else "old_token")
            if not (document.get("schema") == "agentctl-restart/v1"
                    and isinstance(name, str) and _NAME.fullmatch(name)
                    and phase in ("planned", "exiting", "exited", "handoff")
                    and not (phase == "handoff" and not switch)
                    and isinstance(token, str) and _TOKEN_SHAPE.fullmatch(token)
                    and (document.get("harness_switch") is None or switch)):
                raise invalid()
            if replace is not None and not isinstance(replace, dict):
                raise invalid()
            if new_name is not None and not (
                    isinstance(new_name, str) and _NAME.fullmatch(new_name)):
                raise invalid()
            if "started_at" in document and not (
                    (started := _f64(document["started_at"])) is not None
                    and _finite_time(started)):
                raise invalid()
            if not switch:
                if phase == "planned":
                    continue
                try:
                    record = AgentRecord._load_for_scan(
                        registry_layout.directory(self.registry, name) / "agent.json",
                        name)
                except Exception:
                    record = None
                if record is not None and record.token != token \
                        and path != directory / f"{record.token}.json":
                    continue
            names = {name}
            if isinstance(new_name, str):
                names.add(new_name)
            journals.append(_RestartJournal(
                name, frozenset(names), str(phase), path, document))
        return journals

    def _direct_report_split_guidance(
            self, assessment: _DirectReportAssessment, manager: str,
            counted: tuple[str, ...]) -> str:
        """The split a warning or refusal prints (#3129), as the Rust
        edition spells it, nodes and all. A ``--takes-reports``
        start adds the sub-coordinator to the manager it relieves,
        so taking k of n counted reports leaves n - k + 1 and k,
        with k at least two; the count named here also leaves a
        slot when one start can, because guidance that only returns
        a full manager to exactly the cap sends the refused start
        back to the same refusal. The commands are the Rust
        edition's, which is the edition that offers them, and the
        start names its manager explicitly so it works from any
        caller. Launch choices only the operator can make stay
        placeholders, because agentctl invents no profile. Where no
        single start can fit both managers it says so instead of
        printing one the cap would refuse again. Widening an
        existing lane rides beside the split, because related work
        whose context already matches a lane needs no new span at
        all; only Muse and Codex have an agentctl ``ultra`` level,
        so no Claude Code ultracode switch is printed while #2924
        is open.

        The nodes decide what may be named, because counted isn't
        movable. An overdue park and a departing lane both count,
        and delegate and ``--takes-reports`` refuse both by name,
        so a span of overdue parks gets the re-park that relieves
        it rather than a subset that supposedly fits. A finished
        lane is named in the park command itself, a lane no node
        answers to moves nowhere, and parking names who may
        actually do it: the parked set is the coordinator's list,
        so a caller who isn't the coordinator or the owner is told
        to ask rather than handed a command `park` would refuse
        it, whoever holds the span. The cap here only ever judges
        the root, so the fallback pool a Rust delegate brings and
        its creation-only manager are the same code judged on the
        root alone: a parked or departing root still gets no
        ``--managed-by`` start, since an explicit destination must
        hold reports at all."""
        cap, designated = assessment.cap, assessment.root
        nodes = {node.name: node for node in assessment.nodes}

        def command(*words: str) -> str:
            return shlex.join(["agentctl", "--registry", str(self.registry), *words])

        def park_command(names: Sequence[str]) -> str:
            return command("park", *names, "--reason",
                           "finished; awaiting retirement", "--review-in", "2")

        # Guidance is infallible, so an unreadable journal pins
        # every name here rather than printing a subset or a park
        # command a writer would refuse for a reason nobody can see.
        try:
            journals = self._pending_journal_names()
        except Exception:
            journals = set(counted)
        journalled = [name for name in counted if name in journals]
        departing = [name for name in counted if name not in journals
                     and (node := nodes.get(name)) is not None and node.departing]
        overdue = [name for name in counted if name not in journals
                   and (node := nodes.get(name)) is not None
                   and not node.departing and node.parked_review_at is not None]
        movable = [name for name in counted if name not in journals
                   and (node := nodes.get(name)) is not None
                   and node.parked_review_at is None and not node.departing]
        finished = [name for name in movable
                    if nodes[name].finished_for(designated)]
        active = [name for name in movable if name not in finished]
        park_who = ("park" if self._caller_may_park(designated)
                    else "have the coordinator or the owner park")
        first_steps: list[str] = []
        if overdue:
            first_steps.append(
                f"{park_who} the overdue parked lanes again "
                f"({', '.join(overdue)}) with '{park_command(overdue)}', or "
                "retire them, because an overdue park counts until somebody "
                "looks at it and no delegate or split start may take a "
                "parked lane")
        if finished:
            first_steps.append(
                f"{park_who} finished reports first ({', '.join(finished)}) "
                f"with '{park_command(finished)}' or retire them "
                f"('{command('stop', finished[0])}'), because finished work "
                "needs no sub-coordinator")
        if not first_steps:
            # No lane here is finished that the nodes can prove, so
            # the command keeps its placeholder and no stop command
            # names a live lane as retireable.
            first_steps.append(
                f"{park_who} finished reports first "
                f"('{park_command(['NAME'])}', swapping in the finished "
                "names) or retire them, because finished work needs no "
                "sub-coordinator")
        if departing:
            first_steps.append(
                f"{', '.join(departing)} "
                f"{'is' if len(departing) == 1 else 'are'} departing and "
                "can't move or park until the departure settles")
        if journalled:
            # The conditional remedy every journal refusal
            # carries, worded for a list: a superseded copy has
            # no completion, so that sentence alone would
            # leave the operator waiting for an event that won't
            # come, and guidance never asks the loser judgement
            # that could say which of these journals is one.
            first_steps.append(
                f"{', '.join(journalled)} "
                f"{'carries' if len(journalled) == 1 else 'carry'} a "
                "pending revive, rename, or restart journal and can't move "
                "or park until completion rejudges the carried record; "
                f"for each such journal, {_rust_loser_remedy()}")
        if len(counted) > cap * 2:
            first_steps.append(
                "this span sits far past the cap, so several moves or parks "
                "will be needed")
        # The arithmetic reads every counted report, an overdue park
        # included, while the names may only come from lanes a
        # delegate or a takes-reports start would actually accept.
        least = max(2, len(counted) + 1 - cap)
        most = min(cap, len(active))
        if counted and least <= most:
            wanted = max(2, len(counted) + 2 - cap)
            subset, fits = active[:min(wanted, most)], True
        else:
            subset, fits = active[:cap], False
        if not subset:
            return (f"{'; '.join(first_steps)}; no counted report can move "
                    "yet, so no delegate or split start is printed here")
        delegate = command("delegate", "--to", "SUB", *subset,
                           "--brief-file", "BRIEF_FILE")
        manager_node = nodes.get(manager)
        real_manager = manager_node is not None \
            and manager_node.holds_nothing(designated) is None \
            and (manager == designated
                 or self._current_grant(assessment.nodes, manager_node))
        if fits and real_manager:
            start = command(
                "start", "SUB", "--cwd", "DIR", "--profile", "PROFILE",
                "--managed-by", manager, "--file", "BRIEF_FILE",
                "--takes-reports", ",".join(subset))
            split = (
                "create a sub-coordinator that takes a subset in one start "
                f"('{start}', choosing SUB, DIR, an existing PROFILE and a "
                "nonempty BRIEF_FILE), or delegate that subset to an "
                f"existing live sub-coordinator with room ('{delegate}'); "
                "the names are a counted subset that fits, so swap in one "
                "area's reports at the same count")
        elif fits:
            # The arithmetic fits and the start still wouldn't run.
            # This edition's manager is always the root, and a root
            # that isn't real is parked, departing, finished, or
            # terminal, so a grant would refuse it; guidance mustn't
            # print one, in any voice.
            why = (manager_node.holds_nothing(designated)
                   if manager_node is not None else None) or "unavailable"
            split = (
                "delegate that subset to an existing live sub-coordinator "
                f"with room ('{delegate}'); the names are a counted subset "
                f"that fits, but no sub-coordinator start can name "
                f'"{manager}" with --managed-by and it can\'t take a grant '
                f"while it's {why}, so settle that first")
        else:
            split = (
                "no single sub-coordinator start can leave both managers "
                f"inside direct_report_cap {cap}, so delegate a subset to "
                f"an existing live sub-coordinator with room ('{delegate}') "
                "first")
        return (
            f"{'; '.join(first_steps)}; if live work still fills the span, "
            f"{split}; or widen an existing lane (LANE) where its context "
            "matches, rather than adding load to this span, with "
            f"('{command('set-effort', 'LANE', 'ultra')}') for a Muse or "
            "Codex lane (Claude Code has no agentctl ultra or ultracode "
            "switch yet, and the change is recorded, not forced mid-turn), "
            f"then ('{command('send', 'LANE', '--file', 'LANE_BRIEF_FILE')}') "
            "bundling the related work and telling it to use its own "
            "internal subagents or dynamic workflows and report one summary")

    def _direct_report_warnings(
            self, assessment: _DirectReportAssessment, after: int | None,
            *, adopt: bool = False, subject: str | None = None,
            subject_counts: bool = False) -> list[str]:
        """Snapshot warnings plus the span warning (#3015): at six or
        more effective direct reports after the change, whatever enabled
        cap is configured, and for an adopt also when it leaves the
        manager over a smaller cap. Both carry the fitted split
        (#3129), named from the reports counted before the change, so
        the guidance never suggests parking the lane just created. A
        tree materially wider than the counted span warns beside
        them, spelled as the Rust edition spells it: at least three
        live tree children the cap does not count, because the cap
        will not refuse for that load and only a warning can name it.
        A start's subject isn't that load -- its marker makes it
        count -- while an adopt records neither edge nor marker, so
        its subject still is. The
        commands are the Rust edition's, which is the edition that
        offers them."""
        warnings = self._direct_report_snapshot_warnings(assessment)
        if assessment.cap == 0 or assessment.root is None or after is None:
            return warnings
        counted = assessment.reports.get(assessment.root, ())
        if adopt and after > assessment.cap:
            warnings.append(
                f'direct reports: adopt leaves manager "{assessment.root}" '
                f"with {after} effective direct reports, over "
                f"direct_report_cap {assessment.cap}; split the span now: "
                f"{self._direct_report_split_guidance(assessment, assessment.root, counted)}")
        elif after >= DIRECT_REPORT_WARNING_AT:
            warnings.append(
                f'direct reports: manager "{assessment.root}" now has {after} '
                f"effective direct reports (direct_report_cap {assessment.cap}); "
                "plan a sub-coordinator split before the cap forces one: "
                f"{self._direct_report_split_guidance(assessment, assessment.root, counted)}")
        children = list(assessment.tree_children.get(assessment.root, ()))
        if subject is not None and subject not in children:
            children = sorted([*children, subject])
        counted_after = set(counted)
        if subject is not None and subject_counts:
            counted_after.add(subject)
        uncounted = [lane for lane in children if lane not in counted_after]
        if len(uncounted) >= DIRECT_REPORT_TREE_WARNING_EXCESS:
            registry = shlex.quote(str(self.registry))
            warning = (
                f'direct reports: manager "{assessment.root}" has '
                f"{len(children)} live tree children, but the cap counts "
                f"only {len(counted_after)} direct reports; "
                f"{len(uncounted)} lanes hang there in the tree without "
                f"counting ({', '.join(uncounted)}), because free-floating, "
                "stale-token, other-registry and unexpired-parked lanes count for nobody "
                "and the cap will not refuse for them. Record a manager "
                "for lanes this team owns "
                f"('agentctl --registry {registry} manage NAME --by MANAGER')")
            stranded = [lane for lane in assessment.stranded if lane in uncounted]
            if stranded:
                verb = "names" if len(stranded) == 1 else "name"
                warning += (
                    f"; {len(stranded)} of them {verb} this coordinator "
                    "and this registry with a stale token "
                    f"({', '.join(stranded)}), and "
                    f"'agentctl --registry {registry} coordinator "
                    "repair-reports' audits that stranded set without "
                    f"writing, while 'agentctl --registry {registry} "
                    "coordinator repair-reports --apply' rewires it to "
                    "the designated coordinator")
            warnings.append(warning)
        return warnings

    def _check_direct_report_cap(self, name: str) -> list[str]:
        """Refuse a new agent over the cap, else its success warnings.

        This edition records no manager edge and never consults caller
        ancestry for the cap, so the effective manager is always the
        designated coordinator; with no root there is nobody to cap.
        The start stamps the deliberate-unowned marker before its
        first save, under the same cap leaf as this check, so the lane
        it creates counts at the root in every later check too and
        concurrent starts at the boundary count each other. An
        already-registered name is no create at all, so the caller's
        own already-registered error stands. Callers run this unlocked
        before slot or settings effects where feasible and again under
        `_direct_reports_lock` before the directory and record."""
        if name in self._registered_names():
            return []
        assessment = self._direct_report_assessment()
        if assessment.cap == 0 or assessment.root is None:
            return self._direct_report_warnings(assessment, None)
        reports = assessment.reports.get(assessment.root, ())
        after = len(reports) + 1
        if after <= assessment.cap:
            return self._direct_report_warnings(
                assessment, after, subject=name, subject_counts=True)
        settings = self.registry / "settings.json"
        registry = shlex.quote(str(self.registry))
        guidance = self._direct_report_split_guidance(
            assessment, assessment.root, reports)
        refusal = (
            f'direct-report cap refused start of "{name}": manager '
            f'"{assessment.root}" has {len(reports)} effective direct reports '
            f"({', '.join(reports)}); this start would make {after}, over "
            f"direct_report_cap {assessment.cap} in {settings}. Split the "
            f"span: {guidance}. Retire a report that is no longer needed "
            f"('agentctl --registry {registry} stop {reports[0]}', or another "
            "name above), or deliberately change direct_report_cap in "
            f"{settings}. Python records no manager "
            "edge, so this start counts at the designated coordinator; a "
            f"manager is recorded with the Rust 'agentctl --registry "
            f"{registry} manage {name} --by MANAGER'. A lane Python does "
            "create carries the deliberate-unowned marker, so it keeps "
            "counting at the designated coordinator until a manager is "
            "recorded or it is parked."
        )
        for warning in self._direct_report_snapshot_warnings(assessment):
            refusal += f" Warning: {warning}."
        raise AgentRefused(refusal)

    def _coordination_documents(
            self) -> tuple[dict[str, dict[str, object]], list[str]]:
        """Every readable record as a document, plus the unreadable
        names, by the cap snapshot's scan (`_direct_report_assessment`
        spells the layout rules). Tmux, wrapper and cloud records count
        here even though this edition can't drive them, since a headless
        coordinator is the common manager and a cloud caller still needs
        its own orientation paragraph. The lifecycle refusal and the
        orientation read the same scan, so a report the cap can see is a report a stop here can
        see too; an unreadable record is named to the cap and judged
        by nobody, exactly as the Rust departure plans over it."""
        documents: dict[str, dict[str, object]] = {}
        corrupt: list[str] = []
        for other in registry_layout.recorded_names(self.registry):
            try:
                directory = registry_layout.directory(self.registry, other)
                agent._validate_private_directory(str(directory), "agent directory")
                documents[other] = AgentRecord._load_for_scan(
                    directory / "agent.json", other).to_document()
            except Exception:
                corrupt.append(other)
        return documents, corrupt

    def _stamp_unowned_start(self, record: AgentRecord) -> None:
        """The deliberate-unowned marker one start here stamps, before
        its first save and under the cap leaf its check held. This
        edition records no manager edge, so without the marker the
        lane would count for its own check and then stay
        free-floating, and a cap of 1 would admit starts without
        limit. The marker is the Rust `no-edges` one -- schema, when,
        and who un-owned it as far as this process can prove it -- so
        both editions count the lane at the designated coordinator in
        every later check, cap off and no root included, until a
        manager is recorded or the lane is parked. Adopt stamps
        nothing: it recovers a live pane, warns instead of refusing,
        and this edition offers no `adopt --no-edges` to choose."""
        from agentctl import sender_header

        caller = self._agent_token_for_links(sender_header.ancestry())
        proof: dict[str, object] = (
            {"kind": "agent", "agent": caller[0], "token": caller[1]}
            if caller is not None else {"kind": "unproved"})
        record._unknown["unowned"] = {
            "schema": "agentctl-unowned/v1",
            "unowned_at": record.created_at,
            "proof": proof,
            "reason": "no-edges",
        }

    def _revive_debt_reason(self, tokens: set[str]) -> str | None:
        """Why the revive debts send a command to Rust, when they do.

        The Rust `revive_debts` fails closed on every shape it
        can't judge, and this probe mirrors it: an absent directory
        is no debts, while a directory that isn't private or won't
        scan, and any standing entry that doesn't decode as a
        well-formed debt, each refuse by name rather than reading
        as no debt at all. Reading an unreadable directory as empty
        was the bug — a permissions problem shouldn't fail open
        where a malformed marker fails closed. A well-formed debt
        refuses only when it names one of `tokens`, by published
        token or by the old token set it carries."""
        directory = self.registry / ".revive-debts"
        if not directory.exists():
            return None
        try:
            agent._validate_private_directory(str(directory), "revive debt directory")
            paths = sorted(directory.iterdir())
        except Exception as error:
            return f"the revive debts can't be judged ({error})"
        for path in paths:
            if path.name.startswith("."):
                continue
            try:
                value = agent._read_queue_json(
                    str(path), "revive debt", require_private=True)
            except Exception as error:
                return f"the revive debts can't be judged ({error})"
            debt = value if isinstance(value, dict) else {}
            old = debt.get("old_tokens")
            if not (debt.get("schema") == "agentctl-revive-debt/v1"
                    and all(isinstance(debt.get(key), str) for key in (
                        "name", "journal", "published_token", "archive_identity"))
                    and _TOKEN_SHAPE.fullmatch(str(debt.get("published_token")))
                    and isinstance(old, list) and old
                    and all(isinstance(item, str) for item in old)
                    and debt.get("archive_identity") in old
                    and _f64(debt.get("owed_at")) is not None):
                return ("the revive debts can't be judged (malformed revive "
                        f"debt {agent.display_path(str(path))}: it doesn't name "
                        "a schema, a published token and the old generation's "
                        "token set this build can judge)")
            # The queue half is additive (#3437 replace-custody,
            # class 2): a marker an older build wrote has none,
            # which means nobody recorded the queue rather than that
            # none is owed, and this edition still sends the lane to
            # Rust either way. A queue half that stands gets judged
            # as strictly here as the Rust reader judges it, since
            # a state neither build knows can't say whether an
            # archived queue is still owed.
            queue = debt.get("queue")
            if queue is not None:
                cleanup = queue.get("cleanup") if isinstance(queue, dict) else None
                brief = queue.get("brief") if isinstance(queue, dict) else None
                def ids(key: str) -> bool:
                    rows = queue.get(key) if isinstance(queue, dict) else None
                    return (isinstance(rows, list)
                            and all(isinstance(item, str)
                                    and agent._MESSAGE_ID.fullmatch(item)
                                    for item in rows))
                journal = cleanup.get("journal") if isinstance(cleanup, dict) else None
                finishing = (cleanup.get("finishing")
                             if isinstance(cleanup, dict) else None)
                # A finishing cleanup (#3437 review) is a licence
                # to remove the journals it lists and strip the
                # marker it names, so it gets the Rust reader's
                # whole judgement here too rather than passing as
                # an additive key nobody looked at.
                def journal_name(value: object) -> bool:
                    return (isinstance(value, str)
                            and value.endswith(".json")
                            and _TOKEN_SHAPE.fullmatch(value[:-5]) is not None)
                finishing_ok = finishing is None or (
                    isinstance(finishing, dict)
                    and isinstance(cleanup, dict)
                    and cleanup.get("state") == "owed"
                    and isinstance(queue, dict)
                    and queue.get("operation") in ("replace", "harness-switch")
                    and isinstance(finishing.get("session"), str)
                    and finishing["session"]
                    and not any(ch in finishing["session"] for ch in "\0\n\r")
                    and (finishing.get("profile") is None
                         or (isinstance(finishing.get("profile"), str)
                             and finishing["profile"]
                             and "\0" not in finishing["profile"]))
                    and isinstance(finishing.get("journals"), list)
                    and bool(finishing["journals"])
                    and all(journal_name(item) for item in finishing["journals"])
                    and len(set(finishing["journals"])) == len(finishing["journals"]))
                if not (isinstance(queue, dict)
                        and isinstance(queue.get("archive"), str)
                        and queue["archive"]
                        and "/" not in queue["archive"]
                        and "\\" not in queue["archive"]
                        and queue.get("operation") in (
                            "revive", "restart", "replace", "harness-switch")
                        and (queue.get("operation_id") is None
                             or (isinstance(queue["operation_id"], str)
                                 and re.fullmatch(r"[0-9a-f]{32}",
                                                  queue["operation_id"])))
                        and ids("processed_ids")
                        and ("uncertain_ids" not in queue or ids("uncertain_ids"))
                        and (brief is None
                             or (isinstance(brief, dict)
                                 and isinstance(brief.get("id"), str)
                                 and agent._MESSAGE_ID.fullmatch(brief["id"])))
                        and queue.get("carry") in ("owed", "done")
                        and isinstance(cleanup, dict)
                        and cleanup.get("state") in ("none", "owed", "done")
                        and (journal is None
                             or (isinstance(journal, str)
                                 and journal.endswith(".json")
                                 and _TOKEN_SHAPE.fullmatch(journal[:-5])))
                        and finishing_ok
                        and not (cleanup.get("state") == "owed" and journal is None)):
                    return ("the revive debts can't be judged (malformed revive "
                            f"debt {agent.display_path(str(path))}: its queue half "
                            "doesn't name an archive, an operation and carry and "
                            "cleanup states this build can judge)")
            if {debt["published_token"], *old} & tokens:
                return ("a revive debt still owes its amendment or its "
                        "archived queue")
        return None

    def _coordination_refusal(
            self, action: str, document: dict[str, object]) -> str | None:
        """Why `action` on this lane is the Rust edition's, when it is.

        This edition prepares no departure for a stop and rejudges no
        carried edge, stamp, or designation for a revive, so a lane
        that holds recorded reports, carries coordination fields, or
        stands departing would strand its span exactly as an older
        build did. The judgement is deliberately blunt where the Rust
        transactions are precise: any of `managed_by`, `created_by`,
        `manager_role`, `parked`, `finished`, `standing`, or
        `former_tokens` standing on the record (a malformed one
        included, since this edition can't prove what it meant), a
        recorded report naming the lane's current or former token in
        this registry (a parked lane's remembered edge included),
        the designation itself, a departure marker for its exact
        current token, a malformed departure marker anywhere, or a
        standing revive debt each send the command to Rust.

        A valid deliberate-unowned marker alone doesn't. It carries
        no edge to rejudge: archiving the lane spends no span, and a
        revive candidate copies the marker, so the revived lane keeps
        counting at the coordinator -- which is what lets this
        edition stop and revive the lanes its own starts create. An
        unreadable neighbour doesn't refuse either, because the Rust
        departure names what it couldn't judge and proceeds; a
        refusal here would only be stricter than the route it names.
        No lock is taken and nothing is created, so a dry plan can ask.
        """
        name = str(document.get("name") or "")
        token = document.get("token")
        tokens = self._record_tokens(document)
        reasons: list[str] = []
        departures = self._read_departures()
        if departures.malformed:
            reasons.append(
                f"malformed departure marker(s) {', '.join(departures.malformed)} "
                "stand in this registry (`agentctl org audit` lists them)")
        if isinstance(token, str) and token in departures.tokens:
            reasons.append("a departure marker stands for its current token")
        if (debt := self._revive_debt_reason(tokens)) is not None:
            reasons.append(debt)
        documents, _corrupt = self._coordination_documents()
        registry_components = self._path_components(
            self._realpath_or_spelled(self.registry))

        def names_subject(value: object) -> bool:
            edge = _decode_edge(value)
            return (edge is not None and edge.token in tokens
                    and self._path_components(edge.registry) == registry_components)

        reports = []
        for other, held in documents.items():
            if other == name:
                continue
            parked = self._record_field(held, "parked")
            remembered = (parked.get("previous_managed_by")
                          if isinstance(parked, dict) else None)
            if names_subject(self._record_field(held, "managed_by")) \
                    or names_subject(remembered):
                reports.append(other)
        if reports:
            reasons.append(
                f"recorded reports ({', '.join(sorted(reports))}) name it")
        # The subject may be archived behind a journal, or replaced by
        # its own candidate, so designation judges it in its own place.
        designated = dict(documents)
        designated[name] = document
        if self._designated_name(designated) == name:
            reasons.append("it is the designated coordinator")
        fields = [field for field in (
            "managed_by", "created_by", "manager_role", "parked", "finished")
            if self._record_field(document, field) is not None]
        standing = self._record_field(document, "standing")
        if standing is not None and standing is not False:
            fields.append("standing")
        if self._record_field(document, "former_tokens"):
            fields.append("former_tokens")
        marker = self._record_field(document, "unowned")
        if marker is not None and not _has_unowned_marker(marker):
            fields.append("a malformed unowned marker")
        if fields:
            reasons.append(f"it carries {', '.join(fields)}")
        if not reasons:
            return None
        registry = shlex.quote(str(self.registry))
        return (
            f'{action} refused: "{name}" carries coordination this edition '
            f"can't settle ({'; '.join(reasons)}). Python prepares no "
            "departure, rejudges no carried edge, and drops no finished "
            "stamp, so running it here would strand the span or revive a "
            "stale edge; nothing was changed. Run it with the Rust "
            f"agentctl: 'DAGRUN_ENGINE=rust agentctl --registry {registry} "
            f"{action} {name}', keeping any flags this command was given")

    def _refuse_coordinated_lifecycle(self, action: str, record: AgentRecord) -> None:
        """Refuse one real stop, revive, or restart the Rust edition
        owns (`_coordination_refusal`), judged under the cap leaf so a
        coordination writer can't land a grant, edge, park, stamp, or
        marker in the middle of the reading. Callers hold at most the
        lane's lifecycle and identity locks, which keeps the leaf a
        leaf, and they drop it before any pane, queue, or slot work.
        That leaves one honest race: a report recorded after the leaf
        drops, while a long stop runs, isn't seen here, because only
        the Rust departure marker closes that window."""
        with self._direct_reports_lock():
            refusal = self._coordination_refusal(action, record.to_document())
        if refusal is not None:
            raise AgentRefused(refusal)

    @staticmethod
    def _publish_direct_report_warnings(
            result: dict[str, object], warnings: list[str]) -> None:
        """Print success warnings and carry them in the result (#3015)."""
        if not warnings:
            return
        for warning in warnings:
            print(f"agentctl: warning: {warning}", file=sys.stderr)
        result["direct_report_warnings"] = list(warnings)

    def _directory(self, name: str) -> Path:
        """The agent's directory in whichever registry layout holds it; a new agent's is in layout 2."""
        return registry_layout.directory(self.registry, _name(name))

    def caller_agent(self) -> str | None:
        """The registered agent this process acts for: the one whose pinned harness (else pinned
        runtime process) is the nearest ancestor of this process. ``None`` for a human at a shell,
        a timer, or a process whose ancestry cannot be read."""
        from agentctl import sender_header

        return self._agent_for_links(sender_header.ancestry())

    def _orientation_documents(self) -> dict[str, dict[str, object]]:
        """Readable records for an orientation, or none where the registry can't be listed.

        The cap's full scan: tmux, wrapper and cloud records count
        there, where a narrower loader would leave a headless
        coordinator unnameable as anyone's manager and the cloud
        paragraph dead.
        """
        try:
            return self._coordination_documents()[0]
        except Exception:
            return {}

    def _orientation_markers(self) -> list[str]:
        """The verdict words, with an unusable key warned about on stderr.

        The one helper every orientation this manager renders reads
        through, so no caller can drop the warning. The wording is
        the Rust edition's, prefix included.
        """
        words, warning = orientation.markers(self.registry)
        if warning is not None:
            print(f"agentctl: {warning}", file=sys.stderr)
        return words

    def _orientation_designated(
            self, name: str, documents: dict[str, dict[str, object]]) -> str | None:
        """The designated coordinator, when it's someone else and reachable.

        A watcher notice has to go somewhere, while an orientation
        can honestly name no one, so a dead coordinator yields nobody
        rather than a name nothing can reach.
        """
        designated = self._designated_name(documents)
        if designated is None or designated == name:
            return None
        return designated if documents[designated].get("lifecycle") in (
            "running", "starting") else None

    def _orientation_manager(
            self, name: str, documents: dict[str, dict[str, object]]) -> str | None:
        """Whom an orientation says ``name`` answers to (owner 358).

        The nearest reachable manager on the role-effective tree
        (`_effective_tree`), else the designated coordinator when it's
        reachable too, else nobody. The tree, not the raw recorded
        chain, because this text tells a lane where its reports go:
        an edge nobody authorized, a finished, departing or parked
        manager, parking itself, a cycle and deliberate un-owning
        have all been judged there already, and naming the raw edge
        would hand the span back to whoever 0.50.0 relieved of it.
        Reachable means the record says running or starting, because
        naming a launch-failed root the fallback hung the lane under
        teaches it to message an agent that can't be messaged, while
        a paused manager is still the organizational truth and stays
        named. The agent itself and any cycle end the walk, though
        the tree's own cycle cut and root fallback mean neither
        should stand. This edition has no replace, so no record here
        teaches under a new name while carrying the old one, which is
        why the name alone is enough where Rust also compares tokens.
        Best-effort, as the ordering readers are: a malformed
        departure marker doesn't fail a help text.
        """
        designated = self._designated_name(documents)
        parents = self._effective_tree(documents, designated).parents
        seen: set[str] = set()
        node = parents.get(name)
        while node is not None and node != name and node not in seen:
            seen.add(node)
            if documents[node].get("lifecycle") in ("running", "starting"):
                return node
            node = parents.get(node)
        return self._orientation_designated(name, documents)

    def _start_orientation(self, name: str) -> str:
        """The one-time orientation a fresh brief carries (owner 358).

        This edition records no manager edge, so the manager is the
        ancestry-proved caller, else the designated coordinator where
        it's reachable and isn't the new agent itself, else nobody.
        The proved caller stays unfiltered: a pinned process that's an
        ancestor of this one is running, whatever its lifecycle field
        claims. Compose this after the cap check, since purpose
        derivation and the direct-report cap read the brief and
        registry as the caller left them, never the framed text.
        """
        try:
            manager = self.caller_agent()
        except Exception:
            manager = None
        if manager is None or manager == name:
            manager = self._orientation_designated(name, self._orientation_documents())
        return orientation.render(name, manager, self._orientation_markers())

    def orientation_text(self) -> str:
        """``agentctl orientation`` for the calling agent, blanks where unknown.

        Identity is the ancestry-proved caller, else
        ``AGENTCTL_AGENT`` where a record answers to it. The manager
        is the nearest reachable manager on the role-effective tree,
        else the designated coordinator where it's reachable too,
        and a cloud record gets the cloud paragraph even though this
        edition can't start one. The command never
        fails for an unknown caller and reads only: it migrates and
        writes nothing, so a registry that doesn't exist yet still
        gets the blank form.
        """
        documents = self._orientation_documents()
        try:
            name = self.caller_agent()
        except Exception:
            name = None
        if name is None:
            environment = os.environ.get("AGENTCTL_AGENT")
            if environment is not None and registry_layout.is_agent_name(environment) \
                    and environment in documents:
                name = environment
        if name is None:
            return orientation.render(None, None, self._orientation_markers())
        manager = self._orientation_manager(name, documents)
        document = documents.get(name, {})
        launch = document.get("launch")
        adapter = (launch.get("adapter") if isinstance(launch, dict)
                   else document.get("adapter"))
        return orientation.render(name, manager, self._orientation_markers(),
                                  adapter == "agentcloud")

    def agent_for_holder_pid(self, pid: int) -> str | None:
        """The registered agent a proof-pipe holder acts for (#2935 relay)."""
        from agentctl import sender_header

        return self._agent_for_links(sender_header.ancestry(pid=pid))

    def _agent_for_links(self, links: list[tuple[int, int]]) -> str | None:
        caller = self._agent_token_for_links(links)
        return None if caller is None else caller[0]

    def _agent_token_for_links(
            self, links: list[tuple[int, int]]) -> tuple[str, str] | None:
        """The registered agent whose pinned process is the nearest of
        ``links``, as (name, current token) read in one scan so a proof
        never pairs one generation's name with a successor's token.

        This deliberately reads every record class, not the ordinary
        loader's subset, because the proof doesn't drive a runtime:
        a headless wrapper's pinned harness ancestors its children
        exactly as a Herdr pane's does, and the Rust edition already
        proves callers over every readable record. The wider scan
        therefore also fixes sender-header attribution for wrapper,
        tmux and cloud callers, which is the same fact rather than a
        second decision. A name an incomplete rename or revive
        reserves stays unprovable, and two records pinned at the
        nearest depth prove nobody, as they do in Rust, instead of
        whichever sorted first.
        """
        from agentctl import sender_header

        try:
            boot = sender_header.boot_id()
            names = registry_layout.recorded_names(self.registry) \
                if self.registry.exists() else []
        except (AgentDeliveryError, OSError):
            return None
        best: tuple[int, str, str] | None = None
        ambiguous = False
        for name in names:
            try:
                self._refuse_pending_rename(name)
                directory = registry_layout.directory(self.registry, name)
                agent._validate_private_directory(str(directory), "agent directory")
                record = AgentRecord._load_for_scan(directory / "agent.json", name)
            except Exception:
                continue
            identity = record.harness_identity or record.custom_process_identity
            if (identity is None or identity.version != 1 or identity.boot_id != boot
                    or identity.pid <= 0 or identity.starttime_ticks <= 0
                    or identity.executable_device <= 0 or identity.executable_inode <= 0):
                continue
            depth = next((index for index, link in enumerate(links)
                          if link == (identity.pid, identity.starttime_ticks)), None)
            if depth is None:
                continue
            if best is None or depth < best[0]:
                best, ambiguous = (depth, record.name, record.token), False
            elif depth == best[0]:
                ambiguous = True
        return None if best is None or ambiguous else (best[1], best[2])

    def _assert_relay_sender_current(self) -> None:
        """Re-assert a relay proof under the lifecycle lock (#2935)."""
        from agentctl import relay

        proof = relay.current_proof()
        if proof is None:
            return
        relay.assert_current(proof)
        record = self._load(proof.sender)
        identity = record.harness_identity or record.custom_process_identity
        if (
            record.token != proof.sender_token
            or identity is None
            or (identity.pid, identity.starttime_ticks) != proof.sender_identity
            or record.slot != proof.slot
        ):
            raise AgentDeliveryError(
                "relay sender record changed since proof capture; the send was not run"
            )

    def _registered_names(self) -> builtins.list[str]:
        """Every agent name in either registry layout, sorted."""
        return registry_layout.names(self.registry)

    def _create_agent_directory(self, directory: Path) -> None:
        """Create a new agent's directory, privately, and publish its entry."""
        if directory.parent != self.registry:
            registry_layout.prepare(self.registry)
        directory.mkdir(mode=0o700)
        agent._fsync_dir(str(directory.parent))

    def _move_to_archive(self, name: str, destination: Path, archive: Path) -> None:
        """Move the agent's directory, from either layout, into the archive and publish both entries."""
        source = self._directory(name)
        try:
            os.rename(source, destination)
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot archive agent {display_token_shapes(str(source))} as "
                f"{display_token_shapes(str(destination))}: {exc.strerror or f'errno {exc.errno}'}"
            ) from exc
        agent._fsync_dir(str(archive))
        agent._fsync_dir(str(source.parent))
        self._raise_archived_stranded(name, destination / "queue")

    def _raise_archived_at(self, destination: Path) -> None:
        """Raise stranded items for an archive just published at destination (#2028)."""
        try:
            record = json.loads((destination / "agent.json").read_text(encoding="utf-8"))
            name = record.get("name") if isinstance(record, dict) else None
        except (OSError, ValueError, RecursionError):
            return
        if isinstance(name, str):
            self._raise_archived_stranded(name, destination / "queue")

    def _raise_archived_stranded(self, name: str, queue: Path) -> None:
        """Set aside or quarantine the archived queue's items and raise them (#2028 v2)."""
        items = _set_aside_archived_queue(queue)
        if not items:
            return
        try:
            self._file_archived_notice(name, items)
        except (AgentDeliveryError, OSError, ValueError, RecursionError):
            # The rename has already published the archive, so the
            # notice is best-effort, as both of Rust's notice writes
            # are: a file, a directory or a read-only directory in
            # the way of `.stranded-notices` or the coordinator's inbox
            # loses the notice rather than taking the whole stop down
            # after the pane has closed, where a retry couldn't find
            # the source. `ValueError` covers a designated or archived
            # name no filesystem path can hold -- serde refuses a lone
            # surrogate before Rust sees one -- and a designation that
            # resolves to no one directory answers nothing here, as
            # Rust's failed lookup does.
            return

    def _file_archived_notice(self, name: str, items: list[dict[str, str]]) -> None:
        """File the stranded notice; the caller lets a failure go."""
        try:
            designation = json.loads((self.registry / "coordinator.json").read_text(encoding="utf-8"))
            designated = designation.get("name") if isinstance(designation, dict) else None
        except (OSError, ValueError, RecursionError):
            return
        if not isinstance(designated, str):
            return
        if designated == name:
            notices = self.registry / ".stranded-notices"
            notices.mkdir(mode=0o700, parents=True, exist_ok=True)
            agent._atomic_json(str(notices / f"{name}-{int(time.time())}.json"),
                               {"agent": name, "items": items})
            return
        directory = registry_layout.directory(self.registry, designated)
        if not (directory / "agent.json").exists():
            return
        # Per item, never one verdict for the sweep (#2838): a
        # possibly_submitted item may have been delivered, so the notice
        # must not raise it "not delivered" beside the stranded ones a
        # human safely re-sends.
        lines = [f"stranded by archive of {name}: {len(items)} item(s) were set aside or quarantined, "
                 "each with its outcome (possibly_submitted may have been delivered; do not "
                 "re-send it under a new id):"]
        for item in items:
            lines.append(f"- [{item['outcome']}] {item['id']} from {item['sender']} "
                         f"first queued {item['queued_et']}: {item['first_line']}")
        target = directory / "queue" / "inbox"
        target.mkdir(mode=0o700, parents=True, exist_ok=True)
        # Written straight into the inbox rather than through
        # `_enqueue`, which refuses a queue holding lanes this
        # edition can't honour: archiving a lane must still raise
        # its stranded prompts beside a coordinator queue like that.
        # The stamp is the same validated one the choke point writes.
        notice = {"id": f"stranded-{name}-{int(time.time())}", "text": "\n".join(lines) + "\n",
                  "queued_at": time.time(), "delivery_attempts": 0,
                  "send_kind": agent._validated_send_kind("bridge-notice")}
        path = target / f"{notice['id']}.json"
        if not os.path.lexists(path):
            agent._atomic_json(str(path), notice)

    def _read_alias(self, old: str) -> dict[str, object] | None:
        """The alias record for ``old``, when one is on disk (live or expired)."""
        path = registry_layout.alias_path(self.registry, old)
        if not os.path.lexists(path):
            return None
        document = agent._read_queue_json(str(path), "alias record", require_private=True)
        if (
            not isinstance(document, dict)
            or document.get("schema") != ALIAS_SCHEMA
            or document.get("old") != old
            or not isinstance(document.get("new"), str)
            or not isinstance(document.get("token"), str)
            or not document.get("token")
            or not isinstance(document.get("created"), (int, float))
            or not isinstance(document.get("expires"), (int, float))
            or not _alias_time(document, "expires") > _alias_time(document, "created")
        ):
            raise AgentDeliveryError(f"invalid alias record: {agent.display_path(str(path))}")
        return document

    def _prune_alias(self, old: str) -> None:
        """Delete an alias record and publish the directory (lazy pruning)."""
        try:
            os.unlink(registry_layout.alias_path(self.registry, old))
        except FileNotFoundError:
            return
        agent._fsync_dir(str(registry_layout.aliases_directory(self.registry)))

    def _resolve_alias(self, requested: str, *, note: bool = True) -> str:
        """Follow ``requested`` through live aliases to the current agent name.

        An alias resolves only to the record carrying its token: a replaced
        agent and an expired alias both refuse, naming the new name. Expired
        aliases are pruned here. ``note=False`` resolves quietly, printing
        nothing and recording no alias for the result (redact, #3040).
        """
        try:
            _name(requested)
        except AgentDeliveryError:
            return requested
        now = time.time()
        current = requested
        first: dict[str, object] | None = None
        for _ in range(8):
            alias = self._read_alias(current)
            if alias is None:
                break
            if now >= _alias_time(alias, "expires"):
                target = str(alias["new"])
                self._prune_alias(str(alias["old"]))
                raise AgentDeliveryError(
                    f"{requested!r} was an alias of {target!r} until "
                    f"{format_et(_alias_time(alias, 'expires'))}; the alias has expired — use {target}"
                )
            if first is None:
                first = alias
            elif first["token"] != alias["token"]:
                raise AgentDeliveryError(
                    f"{requested!r} is an alias of {alias['new']!r}, but the alias "
                    f"chain changes generation; use {alias['new']}"
                )
            current = str(alias["new"])
        if first is None or current == requested:
            return requested
        directory = self._directory(current)
        if not directory.exists():
            raise AgentDeliveryError(
                f"{requested!r} is an alias of {current!r}, but no agent is registered "
                f"as {current!r}; use {current} once it is registered, or remove the "
                f"alias with `agentctl alias rm {requested}`"
            )
        record = AgentRecord.load(directory / "agent.json", current)
        if record.token != first["token"]:
            raise AgentDeliveryError(
                f"{requested!r} is an alias of {current!r}, but the agent now registered "
                f"as {current!r} is a different generation; use {current} directly, or "
                f"remove the alias with `agentctl alias rm {requested}`"
            )
        kept = dict(first)
        kept["new"] = current
        if note:
            self._note_alias(requested, kept)
        return current

    def _note_alias(self, requested: str, alias: dict[str, object]) -> None:
        """Print the one alias note for this process and remember it for JSON."""
        self.alias_used = {
            "old": alias["old"],
            "new": alias["new"],
            "until": alias["expires"],
            "until_et": format_et(_alias_time(alias, "expires")),
        }
        if not self._alias_noted:
            self._alias_noted = True
            print(
                f"agentctl: {requested!r} is an alias of {alias['new']!r} until "
                f"{format_et(_alias_time(alias, 'expires'))}; use {alias['new']}",
                file=sys.stderr,
            )

    def _refuse_live_alias(self, name: str) -> None:
        """Refuse to register a new agent under a name a live alias still owns."""
        alias = self._read_alias(name)
        if alias is None:
            return
        if time.time() >= _alias_time(alias, "expires"):
            self._prune_alias(name)
            return
        raise AgentDeliveryError(
            f"{name!r} is an alias of {alias['new']!r} until "
            f"{format_et(_alias_time(alias, 'expires'))}; registering a new agent as {name!r} "
            f"is refused while the alias lives — use {alias['new']}, or remove the "
            f"alias with `agentctl alias rm {name}`"
        )

    def _repoint_aliases(self, token: str, source: str, target: str) -> None:
        """Point every alias for generation ``token`` naming ``source`` at ``target``.

        A chained rename (A renamed to B, then B to C) keeps A's alias
        reaching the agent (#1777).
        """
        directory = registry_layout.aliases_directory(self.registry)
        if not directory.exists():
            return
        for entry in sorted(os.listdir(directory)):
            if not entry.endswith(".json"):
                continue
            alias = self._read_alias(entry[: -len(".json")])
            if alias is not None and alias["token"] == token and alias["new"] == source:
                alias["new"] = target
                agent._atomic_json(
                    str(registry_layout.alias_path(self.registry, str(alias["old"]))), alias
                )

    def alias_list(self) -> list[dict[str, object]]:
        """Every live alias, sorted by old name; expired ones are pruned."""
        directory = registry_layout.aliases_directory(self.registry)
        aliases: list[dict[str, object]] = []
        for entry in sorted(os.listdir(directory) if directory.exists() else []):
            if not entry.endswith(".json"):
                continue
            alias = self._read_alias(entry[: -len(".json")])
            if alias is None:
                continue
            if time.time() >= _alias_time(alias, "expires"):
                self._prune_alias(str(alias["old"]))
                continue
            aliases.append({
                "old": alias["old"], "new": alias["new"], "token": alias["token"],
                "created": alias["created"], "expires": alias["expires"],
                "until_et": format_et(_alias_time(alias, "expires")),
            })
        return aliases

    def alias_remove(self, old: str) -> dict[str, object]:
        """Remove one alias; afterwards the old name is unknown again."""
        _name(old)
        alias = self._read_alias(old)
        if alias is None:
            raise AgentDeliveryError(f"no alias for {old!r}")
        self._prune_alias(old)
        return {"old": alias["old"], "new": alias["new"], "removed": True}

    def _load(self, name: str, *, note_alias: bool = True) -> AgentRecord:
        # Every name-taking command funnels through here, so alias resolution
        # lives here rather than in each command (#1777).
        name = self._resolve_alias(name, note=note_alias)
        directory = self._directory(name)
        agent._validate_private_directory(str(self.registry), "agent registry")
        self._refuse_pending_rename(name)
        if not directory.exists():
            raise AgentDeliveryError(f"unknown agent {name!r}; use list to inspect the registry")
        agent._validate_private_directory(str(directory), "agent directory")
        return AgentRecord.load(directory / "agent.json", name)

    def _load_expected(self, name: str, expected_token: str | None = None) -> AgentRecord:
        record = self._load(name)
        if expected_token is not None and not token_matches(expected_token, record.token):
            raise AgentDeliveryError(f"agent {name!r} was replaced before this operation")
        return record

    @contextmanager
    def _pinned_agent_directory(self, name: str) -> Iterator[_PinnedAgentDirectory]:
        """Hold one private agent-directory inode across proof and publication."""
        path = self._directory(name)
        agent._validate_private_directory(str(path), "agent directory")
        try:
            before = os.stat(path, follow_symlinks=False)
            if (not stat.S_ISDIR(before.st_mode) or before.st_uid != os.getuid()
                    or stat.S_IMODE(before.st_mode) & 0o077):
                raise AgentDeliveryError("agent directory is not a private directory")
            descriptor = os.open(
                path,
                os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
            )
        except AgentDeliveryError:
            raise
        except OSError as exc:
            raise AgentDeliveryError(f"cannot pin agent directory: {exc}") from exc
        try:
            try:
                opened = os.fstat(descriptor)
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot inspect pinned agent directory: {exc}"
                ) from exc
            if (not stat.S_ISDIR(opened.st_mode) or opened.st_uid != os.getuid()
                    or stat.S_IMODE(opened.st_mode) & 0o077
                    or (opened.st_dev, opened.st_ino)
                    != (before.st_dev, before.st_ino)):
                raise AgentDeliveryError(
                    "agent directory changed or is not private while being pinned"
                )
            pinned = _PinnedAgentDirectory(
                name=name,
                path=path,
                descriptor=descriptor,
                device=before.st_dev,
                inode=before.st_ino,
            )
            self._verify_pinned_agent_directory(pinned)
            yield pinned
        finally:
            _close_descriptor(
                descriptor, "pinned agent directory", primary=sys.exc_info()[1],
            )

    @staticmethod
    def _verify_pinned_agent_directory(pinned: _PinnedAgentDirectory) -> None:
        """Require the registry pathname to name the held directory generation."""
        try:
            path = os.stat(pinned.path, follow_symlinks=False)
            opened = os.fstat(pinned.descriptor)
        except OSError as exc:
            raise AgentDeliveryError(
                f"agent {pinned.name!r} registry directory changed: {exc}"
            ) from exc
        if (not stat.S_ISDIR(path.st_mode) or path.st_uid != os.getuid()
                or stat.S_IMODE(path.st_mode) & 0o077
                or not stat.S_ISDIR(opened.st_mode) or opened.st_uid != os.getuid()
                or stat.S_IMODE(opened.st_mode) & 0o077
                or (path.st_dev, path.st_ino) != (pinned.device, pinned.inode)
                or (opened.st_dev, opened.st_ino) != (pinned.device, pinned.inode)):
            raise AgentDeliveryError(
                f"agent {pinned.name!r} registry directory changed"
            )

    @staticmethod
    @contextmanager
    def _pinned_parent_directory(
        path: Path, *, label: str,
    ) -> Iterator[_PinnedParentDirectory]:
        agent._validate_private_directory(str(path), label)
        try:
            before = os.stat(path, follow_symlinks=False)
            if (not stat.S_ISDIR(before.st_mode) or before.st_uid != os.getuid()
                    or stat.S_IMODE(before.st_mode) & 0o077):
                raise AgentDeliveryError(f"{label} is not a private directory")
            descriptor = os.open(
                path,
                os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0),
            )
        except AgentDeliveryError:
            raise
        except OSError as exc:
            raise AgentDeliveryError(f"cannot pin {label}: {exc}") from exc
        try:
            try:
                opened = os.fstat(descriptor)
            except OSError as exc:
                raise AgentDeliveryError(f"cannot inspect pinned {label}: {exc}") from exc
            if (not stat.S_ISDIR(opened.st_mode) or opened.st_uid != os.getuid()
                    or stat.S_IMODE(opened.st_mode) & 0o077
                    or (opened.st_dev, opened.st_ino)
                    != (before.st_dev, before.st_ino)):
                raise AgentDeliveryError(
                    f"{label} changed or is not private while being pinned"
                )
            pinned = _PinnedParentDirectory(
                path=path,
                descriptor=descriptor,
                device=before.st_dev,
                inode=before.st_ino,
            )
            ManagedAgents._verify_pinned_parent_directory(pinned, label=label)
            yield pinned
        finally:
            _close_descriptor(
                descriptor, f"pinned {label}", primary=sys.exc_info()[1],
            )

    @staticmethod
    def _verify_pinned_parent_directory(
        pinned: _PinnedParentDirectory, *, label: str,
    ) -> None:
        try:
            path = os.stat(pinned.path, follow_symlinks=False)
            opened = os.fstat(pinned.descriptor)
        except OSError as exc:
            raise AgentDeliveryError(f"{label} directory changed: {exc}") from exc
        if (not stat.S_ISDIR(path.st_mode) or path.st_uid != os.getuid()
                or stat.S_IMODE(path.st_mode) & 0o077
                or not stat.S_ISDIR(opened.st_mode) or opened.st_uid != os.getuid()
                or stat.S_IMODE(opened.st_mode) & 0o077
                or (path.st_dev, path.st_ino) != (pinned.device, pinned.inode)
                or (opened.st_dev, opened.st_ino) != (pinned.device, pinned.inode)):
            raise AgentDeliveryError(f"{label} directory changed")

    def _record_bytes(
        self, pinned: _PinnedAgentDirectory, *, require_active_name: bool = True,
        file_name: str = "agent.json",
    ) -> bytes:
        """Read one bounded record relative to the held directory generation."""
        if file_name not in ("agent.json", "stopped.json") and re.fullmatch(r"[a-z0-9-]{1,80}\.json", file_name) is None:
            raise AgentDeliveryError("unsupported pinned record artifact")
        path = pinned.path / file_name
        if require_active_name:
            self._verify_pinned_agent_directory(pinned)
        flags = (
            os.O_RDONLY
            | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0)
            | getattr(os, "O_NONBLOCK", 0)
        )
        descriptor = -1
        try:
            descriptor = os.open(file_name, flags, dir_fd=pinned.descriptor)
            before = os.fstat(descriptor)
            if (not stat.S_ISREG(before.st_mode) or before.st_uid != os.getuid()
                    or stat.S_IMODE(before.st_mode) & 0o077 or before.st_nlink != 1
                    or before.st_size > _MAX_AGENT_RECORD_BYTES):
                raise AgentDeliveryError(f"unsafe agent record for recovery: {agent.display_path(str(path))}")
            content = bytearray()
            while True:
                remaining = _MAX_AGENT_RECORD_BYTES + 1 - len(content)
                if remaining <= 0:
                    raise AgentDeliveryError(
                        f"agent record exceeds {_MAX_AGENT_RECORD_BYTES} bytes: {agent.display_path(str(path))}"
                    )
                block = os.read(descriptor, min(64 << 10, remaining))
                if not block:
                    break
                content.extend(block)
            after = os.fstat(descriptor)
            named = os.stat(file_name, dir_fd=pinned.descriptor, follow_symlinks=False)
            if (before.st_size != len(content)
                    or (named.st_dev, named.st_ino) != (before.st_dev, before.st_ino)
                    or (after.st_dev, after.st_ino, after.st_mode, after.st_uid,
                        after.st_nlink, after.st_size, after.st_mtime_ns,
                        after.st_ctime_ns) != (
                            before.st_dev, before.st_ino, before.st_mode, before.st_uid,
                            before.st_nlink, before.st_size, before.st_mtime_ns,
                            before.st_ctime_ns,
                        )):
                raise AgentDeliveryError(f"agent record changed while hashing: {agent.display_path(str(path))}")
            if require_active_name:
                self._verify_pinned_agent_directory(pinned)
            return bytes(content)
        except AgentDeliveryError:
            raise
        except OSError as exc:
            raise AgentDeliveryError(f"cannot hash agent record {agent.display_path(str(path))}: {exc}") from exc
        finally:
            if descriptor >= 0:
                _close_descriptor(
                    descriptor, "agent record", primary=sys.exc_info()[1],
                )

    def _legacy_record_snapshot(
        self, pinned: _PinnedAgentDirectory, *, expected_token: str,
        expected_digest: str,
    ) -> _LegacyRecordSnapshot:
        """Bind exact recovery bytes, meaning, digest, and directory generation."""
        name = pinned.name
        path = self._directory(name) / "agent.json"
        if _SHA256.fullmatch(expected_digest) is None:
            raise AgentDeliveryError(
                "expected-record-sha256 must be exactly 64 lowercase hexadecimal characters"
            )
        content = self._record_bytes(pinned)
        digest = hashlib.sha256(content).hexdigest()
        try:
            document = json.loads(content)
        except (UnicodeError, json.JSONDecodeError) as exc:
            raise AgentDeliveryError(
                f"cannot inspect legacy agent record {agent.display_path(str(path))}: {exc}"
            ) from exc
        if not isinstance(document, dict):
            raise AgentDeliveryError(f"invalid legacy agent record: {agent.display_path(str(path))}")
        if "foreign_shell_identity" in document:
            raise AgentDeliveryError(
                "--recover-legacy-adoption requires foreign_shell_identity to be absent, "
                "not null or populated"
            )
        record = AgentRecord._from_value(document, path, name)
        if not token_matches(expected_token, record.token) or digest != expected_digest:
            raise AgentDeliveryError(
                f"agent {name!r} record changed before adoption recovery"
            )
        return _LegacyRecordSnapshot(
            record=record,
            content=content,
            digest=digest,
            directory_device=pinned.device,
            directory_inode=pinned.inode,
        )

    def _managed_record_snapshot(
        self, pinned: _PinnedAgentDirectory, *, expected_token: str,
    ) -> _ManagedRecordSnapshot:
        """Bind a managed record read to one containing directory generation."""
        content = self._record_bytes(pinned)
        path = pinned.path / "agent.json"
        try:
            document = json.loads(content)
        except (UnicodeError, json.JSONDecodeError) as exc:
            raise AgentDeliveryError(f"cannot inspect agent record {agent.display_path(str(path))}: {exc}") from exc
        record = AgentRecord._from_value(document, path, pinned.name)
        if not token_matches(expected_token, record.token):
            raise AgentDeliveryError(
                f"agent {pinned.name!r} was replaced before this operation"
            )
        return _ManagedRecordSnapshot(
            record=record,
            content=content,
            directory_device=pinned.device,
            directory_inode=pinned.inode,
        )

    @staticmethod
    def _dead_adoption_eligible(record: AgentRecord) -> bool:
        """Only an anchored running local adoption has kernel retirement authority."""
        return (record.adapter == "herdr-foreign" and record.lifecycle == "running"
                and record.mode == "interactive" and record.backend == "herdr"
                and record.harness_anchor is not None)

    @staticmethod
    def _liveness_identity(record: AgentRecord) -> CustomProcessIdentity | None:
        """The one identity selector (#1944 F3): boot proof and liveness agree."""
        if record.adapter in ("herdr", "herdr-foreign"):
            return record.harness_anchor
        if record.adapter == "harness-wrapper":
            return record.harness_identity
        return record.custom_process_identity

    @staticmethod
    def _previous_boot_proven_dead(record: AgentRecord) -> bool:
        """Proven dead by boot change (#1944); fail closed on any unreadable boot."""
        identity = ManagedAgents._liveness_identity(record)
        if identity is None:
            return False
        try:
            with open("/proc/sys/kernel/random/boot_id", encoding="ascii") as stream:
                current = stream.read(129).strip()
        except (OSError, UnicodeError, ValueError):
            return False
        if re.fullmatch(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", current) is None:
            return False
        return identity.boot_id != current

    def _recorded_pane_missing(self, record: AgentRecord) -> bool:
        if not record.pane_id:
            return False
        try:
            return all(pane.pane_id != record.pane_id for pane in self.client.panes())
        except Exception:
            return False

    def _recorded_pane_gone_entry(self, record: AgentRecord) -> bool:
        """Herdr restored the recorded entry with no process behind it (#2662)."""
        if not record.pane_id:
            return False
        try:
            return bool(self.client.agent_entry_gone(record.name, record.pane_id))
        except Exception:
            return False

    def _recorded_pane_proven_missing(self, record: AgentRecord) -> bool:
        census_missing = False
        if self._recorded_pane_missing(record):
            try:
                self.client.pane_info(record.pane_id)  # type: ignore[arg-type]
            except HerdrUnavailable as exc:
                census_missing = _missing_target(exc) in (
                    "pane-missing", "workspace-missing", "tab-missing")
            except Exception:
                census_missing = False
        return census_missing or self._recorded_pane_gone_entry(record)

    def _boot_override(self, record: AgentRecord) -> tuple[str, str | None]:
        """Previous-boot override (#1944 F1): (applies|not|refuse, message)."""
        if not self._previous_boot_proven_dead(record) or not self._recorded_pane_proven_missing(record):
            return ("not", None)
        try:
            pane = self.client.agent_pane(record.name)
        except Exception as exc:
            # Any other Herdr failure is unproven, never an override.
            if isinstance(exc, HerdrUnavailable) and herdr_error_code(str(exc)) == "agent_not_found":
                return ("applies", None)
            return ("not", None)
        if pane == record.pane_id:
            return ("applies", None)
        try:
            in_census = any(item.pane_id == pane for item in self.client.panes())
        except Exception:
            return ("not", None)
        if in_census:
            return ("refuse", (
                f"the recorded Herdr agent name points at live pane {pane}, not the recorded pane {record.pane_id!r}; "
                "refusing to retire or revive over it — remedy: stop that pane's agent first, or rename it, then retry"
            ))
        return ("applies", None)

    @staticmethod
    def _live_session_holder_refusal(record: AgentRecord) -> str | None:
        """Refusal when a live process holds the recorded session (#1944 F2)."""
        session = None
        if record.native_session is not None:
            session = record.native_session.get("value")
        session = session or record.session_value
        if not isinstance(session, str) or not session:
            return None
        # Short ids are matched exactly as recorded (the full string).
        needle = session.encode()
        uid = os.getuid()
        try:
            pids = _proc_pids()
        except OSError:
            return ("cannot scan /proc for a live holder of the recorded session; "
                    "refusing (fail closed) — remedy: retry where /proc is readable")
        for pid in pids:
            if pid == os.getpid():
                continue
            base = f"/proc/{pid}"
            try:
                if os.stat(base).st_uid != uid:
                    continue
            except OSError:
                continue

            def unreadable(what: str) -> str:
                return (f"cannot inspect {what} of same-uid process {pid} while proving no live holder "
                        "of the recorded session; refusing (fail closed) — remedy: retry once that process "
                        "exits or is inspectable")
            cmdline = b""
            def matches(data: bytes) -> bool:
                if len(needle) >= 16:
                    return needle in data
                for field in data.split(b"\0"):
                    if field == needle or field.endswith(b"=" + needle):
                        return True
                    name = field.rsplit(b"/", 1)[-1]
                    if name == needle or name.startswith(needle + b"."):
                        return True
                return False

            for what in ("cmdline", "environ"):
                try:
                    with open(f"{base}/{what}", "rb") as stream:
                        data = stream.read()
                except OSError:
                    if what == "cmdline":
                        # A process that vanished mid-scan is not a holder.
                        if os.path.exists(base):
                            return unreadable(what)
                        break
                    # Fail closed on an unreadable environ only for a harness
                    # candidate (see the Rust edition): a readable non-harness
                    # cmdline such as systemd --user cannot be the harness.
                    try:
                        with open(f"{base}/cmdline", "rb") as stream:
                            same = stream.read() == cmdline
                    except OSError:
                        same = False
                    if same and any(name in cmdline.lower() for name in (b"claude", b"codex", b"muse")):
                        return unreadable(what)
                    break
                if what == "cmdline":
                    cmdline = data
                if matches(data):
                    return (f"live process {pid} holds the recorded native session (its {what} carries it); "
                            f"refusing to retire or revive over it — remedy: stop process {pid} first")
            try:
                fds = os.listdir(f"{base}/fd")
            except OSError:
                # Fail closed only if still this same generation at refusal.
                try:
                    with open(f"{base}/cmdline", "rb") as stream:
                        same = stream.read() == cmdline
                except OSError:
                    same = False
                if same and any(name in cmdline.lower() for name in (b"claude", b"codex", b"muse")):
                    return unreadable("fd directory")
                fds = []
            for fd in fds:
                try:
                    target = os.readlink(f"{base}/fd/{fd}")
                except OSError:
                    continue
                if matches(target.encode()):
                    return (f"live process {pid} holds the recorded native session (an open file names it); "
                            f"refusing to retire or revive over it — remedy: stop process {pid} first")
        return None

    @staticmethod
    def _dead_native_eligible(record: AgentRecord) -> bool:
        # "stopping" is a stop that died after its durable write and
        # before archival (#3050 stopping-recovery): its lifecycle lock
        # is released, so the same death proof decides, no weaker.
        # "launch_failed" never produced a Herdr agent either.
        return (record.lifecycle in ("running", "stopping", "launch_failed")
                and record.mode == "interactive" and record.backend == "herdr"
                and record.adapter in ("herdr", "herdr-pane", "herdr-relay"))

    def _require_dead_native(
        self, record: AgentRecord, *, record_sha256: str, keep_slot: bool,
    ) -> None:
        """A native agent is gone only when Herdr says so, or boot proof (#1944) applies.

        Herdr offers no agent-object deletion, so a stale object naming a gone
        pane is ignored when the previous-boot proof holds.
        """
        if not self._dead_native_eligible(record):
            raise AgentDeliveryError(
                "--retire-dead-native applies only to a running, stopping, or launch-failed interactive herdr record"
            )
        override, message = self._boot_override(record)
        if override == "refuse":
            raise AgentDeliveryError(message or "the recorded Herdr agent name points at a live pane")
        if override == "applies":
            refusal = self._live_session_holder_refusal(record)
            if refusal is not None:
                raise AgentDeliveryError(refusal)
            return
        try:
            self.client.agent_pane(record.name)
        except HerdrUnavailable as exc:
            if herdr_error_code(str(exc)) == "agent_not_found":
                return
            raise AgentDeliveryError(f"cannot prove the recorded Herdr agent is gone: {exc}") from exc
        if record.adapter != "herdr" and record.pane_id:
            # Herdr restored a custom pane as a plain shell (#744), as
            # the Rust edition proves it: the shell occupying it is
            # proof the harness exited, not that the agent lives.
            try:
                if self.client.pane_is_idle_shell(record.pane_id):
                    return
            except Exception:
                pass
        if self._recorded_pane_missing(record) or self._recorded_pane_gone_entry(record):
            # This caller's exact command -- registry, the Herdr probed,
            # the digest already proved, and --keep-slot when asserted
            # -- never a bare spelling with a placeholder digest that
            # could re-hit the slot gate or another Herdr (#3000). When
            # no faithful command can be printed, rerun the one that was.
            command = self._dead_native_command(record, record_sha256, keep_slot)
            retry = (f"retry `{command}`" if command is not None
                     else "retry the same --retire-dead-native command")
            prefix = self._printed_prefix()
            revive = ("" if prefix is None else ", or revive it with `"
                      + shlex.join([*prefix, "revive", record.name,
                                    f"--expected-token={token_marker(record.token)}"])
                      + "`")
            raise _with_recovery(AgentDeliveryError(
                f"the recorded Herdr agent still exists; a missing pane in the current boot is not proof of death (no previous-boot identity proof) — remedy: prove the recorded harness process is gone, then {retry}{revive} once its process is gone"
            ), RecoveryAction("retire-dead-native", name=record.name,
                              token=record.token, record_sha256=record_sha256,
                              keep_slot=keep_slot))
        raise AgentDeliveryError("the recorded Herdr agent still exists")

    def _retire_dead_native(
        self, record: AgentRecord, *, expected_token: str,
        expected_record_sha256: str, keep_slot: bool = False,
    ) -> dict[str, object]:
        """Archive a native record whose Herdr agent is gone; closes nothing."""
        with self._identity_transaction():
            self._dead_adoption_pending(record)
            with self._pinned_agent_directory(record.name) as pinned:
                with self._dead_adoption_queue_locks(pinned) as verify_queue:
                    initial = self._managed_record_snapshot(pinned, expected_token=expected_token)
                    digest = hashlib.sha256(initial.content).hexdigest()
                    if (initial.record.to_document() != record.to_document()
                            or digest != expected_record_sha256):
                        raise AgentDeliveryError(
                            f"agent {record.name!r} record changed before dead-native retirement"
                        )
                    self._require_dead_native(initial.record, record_sha256=expected_record_sha256,
                                              keep_slot=keep_slot)
                    _archive, destination = self._archive_destination(initial.record)

                    def before_publish() -> None:
                        self._dead_adoption_pending(initial.record)
                        verify_queue()
                        final = self._managed_record_snapshot(pinned, expected_token=expected_token)
                        if final != initial:
                            raise AgentDeliveryError(
                                f"agent {record.name!r} record changed before dead-native publication"
                            )
                        self._require_dead_native(final.record, record_sha256=expected_record_sha256,
                                          keep_slot=keep_slot)
                        if self._record_bytes(pinned) != initial.content:
                            raise AgentDeliveryError(
                                f"agent {record.name!r} record changed during final death proof"
                            )
                        verify_queue()

                    self._publish_pinned_directory(
                        pinned, destination, expected_record=initial.content,
                        before_publish=before_publish,
                    )
        self._raise_archived_at(destination)
        return {
            "name": record.name, "archive": str(destination), "pane_closed": False,
            "tab_closed": False, "runtime_preserved": True, "retired_dead_native": True,
            "record_sha256": digest,
        }

    def _require_dead_adoption(self, record: AgentRecord) -> None:
        """Prove the stored harness generation dead without querying Herdr."""
        if not self._dead_adoption_eligible(record):
            raise AgentDeliveryError(
                "--retire-dead-adoption requires a running interactive herdr-foreign "
                "record with a current harness process anchor"
            )
        anchor = record.harness_anchor
        assert anchor is not None
        checker = getattr(self.client, "process_liveness", None)
        if not callable(checker):
            raise AgentDeliveryError("cannot prove the recorded adopted harness process dead")
        try:
            liveness = checker(anchor)
        except (HerdrRunError, OSError, TypeError, ValueError) as exc:
            raise AgentDeliveryError(
                f"cannot prove the recorded adopted harness process dead: {exc}"
            ) from exc
        if liveness != "dead":
            observed = "alive" if liveness == "alive" else "unknown"
            raise AgentDeliveryError(
                f"refusing dead-adoption retirement: recorded harness process is {observed}"
            )

    def _dead_adoption_pending(self, record: AgentRecord) -> None:
        """Preserve existing transaction authority before registry retirement."""
        try:
            self._refuse_pending_rename(record.name)
            if self._pending_move_destination(record) is not None:
                raise _with_recovery(AgentDeliveryError(
                    f"refusing to stop {record.name!r}: move is incomplete"
                ), RecoveryAction("move", name=record.name, token=record.token))
        except HerdrRunError as exc:
            if exc.recovery_action is None:
                _with_recovery(exc, RecoveryAction("doctor"))
            raise

    def _dead_adoption_stop_recovery(self, record: AgentRecord) -> RecoveryAction | None:
        """Capture supplemental recovery before probing the ordinary foreign runtime."""
        if not self._dead_adoption_eligible(record):
            return None
        try:
            with self._identity_transaction():
                self._dead_adoption_pending(record)
                with self._pinned_agent_directory(record.name) as pinned:
                    with self._dead_adoption_queue_locks(pinned) as verify_queue:
                        snapshot = self._managed_record_snapshot(pinned, expected_token=record.token)
                        if snapshot.record.to_document() != record.to_document():
                            return None
                        self._require_dead_adoption(snapshot.record)
                        verify_queue()
                        if self._record_bytes(pinned) != snapshot.content:
                            return None
                        return RecoveryAction(
                            "retire-dead-adoption", name=record.name, token=record.token,
                            record_sha256=hashlib.sha256(snapshot.content).hexdigest(),
                        )
        except (HerdrRunError, OSError, TypeError, ValueError) as exc:
            if isinstance(exc, HerdrRunError) and exc.recovery_action is not None:
                # A pending transaction has its own captured authority.
                raise
            # Supplemental proof must not change ordinary stop's result or reason.
            return None

    @contextmanager
    def _dead_adoption_queue_locks(
        self, pinned: _PinnedAgentDirectory,
    ) -> Iterator[Callable[[], None]]:
        """Hold generation-checked queue locks without preparing delivery artifacts."""
        self._verify_pinned_agent_directory(pinned)
        try:
            before = os.stat("queue", dir_fd=pinned.descriptor, follow_symlinks=False)
        except FileNotFoundError:
            def verify_absent() -> None:
                self._verify_pinned_agent_directory(pinned)
                try:
                    os.stat("queue", dir_fd=pinned.descriptor, follow_symlinks=False)
                except FileNotFoundError:
                    return
                except OSError as exc:
                    raise AgentDeliveryError(f"cannot verify absent adopted queue: {exc}") from exc
                raise AgentDeliveryError("adopted queue appeared during retirement")

            verify_absent()
            yield verify_absent
            return
        except OSError as exc:
            raise AgentDeliveryError(f"cannot inspect adopted queue: {exc}") from exc
        queue = pinned.path / "queue"
        with self._pinned_parent_directory(queue, label="adopted queue") as held:
            if (before.st_dev, before.st_ino) != (held.device, held.inode):
                raise AgentDeliveryError("adopted queue changed while being pinned")
            descriptors: list[tuple[str, int]] = []

            def verify_queue() -> None:
                self._verify_pinned_agent_directory(pinned)
                self._verify_pinned_parent_directory(held, label="adopted queue")
                try:
                    current = os.stat("queue", dir_fd=pinned.descriptor, follow_symlinks=False)
                    if (current.st_dev, current.st_ino) != (held.device, held.inode):
                        raise AgentDeliveryError("adopted queue directory changed")
                    for lock_name, descriptor in descriptors:
                        agent._verify_queue_lock(
                            str(queue), (held.device, held.inode),
                            str(queue / lock_name), descriptor, "adopted queue lock",
                        )
                        named = os.stat(lock_name, dir_fd=held.descriptor, follow_symlinks=False)
                        opened = os.fstat(descriptor)
                        if (named.st_nlink != 1 or opened.st_nlink != 1
                                or (named.st_dev, named.st_ino) != (opened.st_dev, opened.st_ino)):
                            raise AgentDeliveryError("adopted queue lock generation changed")
                except OSError as exc:
                    raise AgentDeliveryError(f"cannot verify adopted queue locks: {exc}") from exc

            try:
                verify_queue()
                for lock_name in (".delivery.lock", ".binding.lock"):
                    # Valid queues acquire these coordination files lazily. Open
                    # only in the pinned queue; never prepare or bind its messages.
                    descriptor = os.open(
                        lock_name,
                        os.O_RDWR | os.O_CREAT | getattr(os, "O_CLOEXEC", 0)
                        | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
                        0o600, dir_fd=held.descriptor,
                    )
                    descriptors.append((lock_name, descriptor))
                    verify_queue()
                    fcntl.flock(descriptor, fcntl.LOCK_EX)
                    verify_queue()
                yield verify_queue
            except OSError as exc:
                raise AgentDeliveryError(f"cannot lock adopted queue: {exc}") from exc
            finally:
                primary = sys.exc_info()[1]
                cleanup: HerdrRunError | None = None
                for _lock_name, descriptor in reversed(descriptors):
                    try:
                        _close_descriptor(descriptor, "adopted queue lock", primary=primary)
                    except HerdrRunError as exc:
                        if cleanup is None:
                            cleanup = exc
                if cleanup is not None:
                    raise cleanup

    def _retire_dead_adoption(
        self, record: AgentRecord, *, expected_token: str,
        expected_record_sha256: str,
    ) -> dict[str, object]:
        """Archive exact adopted registry artifacts using only a stored dead process pin."""
        with self._identity_transaction():
            self._dead_adoption_pending(record)
            with self._pinned_agent_directory(record.name) as pinned:
                with self._dead_adoption_queue_locks(pinned) as verify_queue:
                    initial = self._managed_record_snapshot(pinned, expected_token=expected_token)
                    digest = hashlib.sha256(initial.content).hexdigest()
                    if (initial.record.to_document() != record.to_document()
                            or digest != expected_record_sha256):
                        raise AgentDeliveryError(
                            f"agent {record.name!r} record changed before dead-adoption retirement"
                        )
                    self._require_dead_adoption(initial.record)
                    _archive, destination = self._archive_destination(initial.record)

                    def before_publish() -> None:
                        self._dead_adoption_pending(initial.record)
                        verify_queue()
                        final = self._managed_record_snapshot(pinned, expected_token=expected_token)
                        if final != initial:
                            raise AgentDeliveryError(
                                f"agent {record.name!r} record changed before dead-adoption publication"
                            )
                        self._require_dead_adoption(final.record)
                        if self._record_bytes(pinned) != initial.content:
                            raise AgentDeliveryError(
                                f"agent {record.name!r} record changed during final dead-harness proof"
                            )
                        verify_queue()

                    self._publish_pinned_directory(
                        pinned, destination, expected_record=initial.content,
                        before_publish=before_publish,
                    )
        self._raise_archived_at(destination)
        return {
            "name": record.name, "archive": str(destination), "pane_closed": False,
            "tab_closed": False, "runtime_preserved": True, "retired_dead_adoption": True,
            "record_sha256": digest,
        }

    def _legacy_stop_recovery(self, record: AgentRecord) -> RecoveryAction | None:
        """Offer legacy retirement only for exact bytes and a proved dead pane."""
        if (record.adapter != "herdr-foreign" or record.lifecycle != "running"
                or record.mode != "interactive" or record.backend != "herdr"):
            return None
        try:
            self._dead_pane_proof(record, operation="inspect legacy adoption recovery")
        except HerdrRunError:
            return None
        with self._pinned_agent_directory(record.name) as pinned:
            snapshot = self._managed_record_snapshot(pinned, expected_token=record.token)
            if snapshot.record.to_document() != record.to_document():
                raise AgentDeliveryError(
                    f"agent {record.name!r} record changed before adoption recovery advice"
                )
            document = json.loads(snapshot.content)
            if "foreign_shell_identity" in document:
                return None
            return RecoveryAction(
                "stop", name=record.name, token=snapshot.record.token,
                record_sha256=hashlib.sha256(snapshot.content).hexdigest(),
            )

    @contextmanager
    def _pane_lock(self, pane_id: str) -> Iterator[None]:
        """Serialize cooperative control across registries for one exact pane."""
        with agent._lock_target(pane_id, "host-wide target lock"):
            yield

    def _record_write_pin(self, name: str, token: str) -> str | None:
        """Why a non-owner route may not rewrite `name`'s record.

        A pending revive, rename, or restart journal reserves the
        name (both names of a rename or a replace included). Only
        the revive journal pins exact record bytes by digest. A
        rename, restart, switch or replace journal carries no such
        digest, but it still owes its operation — the move it
        recorded, or a restart's target, queue policy, slot plan,
        departure and tail — and the record belongs to that
        operation until it finishes. A departure marker owns the
        record for only the exact current token, so an old token's
        marker pins no successor and an empty token asks about
        journals alone.
        Malformed markers and unreadable journals raise, because
        neither can be told from a pin on this record. This edition
        has no automatic writer to turn that into a reported skip
        for: watching is Rust-only, chat writes no record, and
        doctor's repair and the backfill read their own pins, so
        there's no skipping save here to keep for symmetry.
        """
        departures = self._read_departures()
        departures.require_clean()
        if (reason := self._journal_write_pin(name)) is not None:
            return reason
        if token and token in departures.tokens:
            return (
                f"{name!r} is departing under a departure marker for its "
                "current token, so its record is the one a stop route "
                "pinned; let the departure settle first (rerun its stop "
                "in the Rust edition, or clear the marker with "
                f"`agentctl org departure cancel {name}`)")
        return None

    def _journal_write_pin(self, name: str) -> str | None:
        """The journal half of `_record_write_pin`, naming each kind
        that reserves `name` and the rerun that finishes it. Stop
        asks this half alone beside its coordination refusal, which
        already sends a departure to the Rust edition."""
        if name not in self._pending_journal_names():
            return None
        from agentctl.revive import journals

        reasons: list[str] = []
        if any(journal["name"] == name for journal in journals(self)):
            reasons.append(
                f"{name!r} carries a pending revive journal, which pins "
                f"its exact record bytes; rerun `agentctl revive {name}` "
                "to finish it first, because rewriting the record would "
                "make completion refuse bytes it can no longer prove")
        for journal in self._rename_journals():
            if name in (journal["old"], journal["new"]):
                reasons.append(
                    f"{name!r} carries a pending rename journal "
                    f"({journal['old']!r} to {journal['new']!r}), which "
                    "reserves both names and still owes its rename; rerun "
                    f"`agentctl rename {journal['old']} {journal['new']}` "
                    "to finish it first")
        if reserving := [journal for journal in self._restart_journals()
                          if name in journal.names]:
            sources = [journal.name for journal in reserving]
            reasons.append(
                f"{name!r} carries a pending restart journal (an "
                "interrupted restart, harness switch, or replace), which "
                "reserves the name and still owes its operation (its "
                "target, queue policy, slot plan, departure and tail); "
                f"rerun that restart, switch, or replace for "
                f"{_journal_sources(sources)} with the same flags in the "
                f"Rust edition to finish it first; "
                f"{_rust_loser_remedy(sources)}")
        return "; also ".join(reasons) or (
            f"{name!r} carries a pending revive, rename, or restart "
            "journal, which reserves the name and still owes its "
            "operation; finish that journal first")

    def _refuse_pinned_record(self, what: str, record: AgentRecord) -> None:
        """Refuse `what` before its side effects while a pin stands."""
        if (reason := self._record_write_pin(record.name, record.token)) is not None:
            raise AgentRefused(f"{what} refused: {reason}; nothing was changed")

    def _refuse_journal_pin(self, what: str, name: str) -> None:
        if (reason := self._journal_write_pin(name)) is not None:
            raise AgentRefused(f"{what} refused: {reason}; nothing was changed")

    def _refuse_revive_neighbours(self, name: str, old_token: str) -> None:
        """Refuse finishing `name`'s revive journal beside a pin it
        doesn't own, judged under the lane's lifecycle and identity
        locks. A rename journal naming the lane on either side, a
        restart journal naming it each reserve the name for an
        operation completion would publish over, a departure for
        the journal's old token owns the record, and malformed
        markers fail closed. This edition writes no `.restarts/`
        journal and prepares no
        departure, so it owns neither kind and needs no exception:
        a switch's revive journal standing beside its own restart
        journal belongs to the Rust route that wrote both. The
        check runs whether or not the old record still reads,
        because a record nobody can read is no proof its neighbours
        are quiet."""
        for journal in self._rename_journals():
            if name in (journal["old"], journal["new"]):
                raise AgentRefused(
                    f"revive refused: {name!r} also carries a pending "
                    f"rename journal ({journal['old']!r} to "
                    f"{journal['new']!r}); rerun `agentctl rename "
                    f"{journal['old']} {journal['new']}` first; "
                    "nothing was changed")
        if reserving := [journal for journal in self._restart_journals()
                          if name in journal.names]:
            sources = [journal.name for journal in reserving]
            raise AgentRefused(
                f"revive refused: {name!r} also carries a pending "
                "restart journal (an interrupted restart, harness "
                f"switch, or replace); rerun that restart, switch, or "
                f"replace for {_journal_sources(sources)} with the same "
                f"flags in the Rust edition first; "
                f"{_rust_loser_remedy(sources)}; nothing was changed")
        departures = self._read_departures()
        departures.require_clean()
        if old_token in departures.tokens:
            raise AgentRefused(
                f"revive refused: {name!r} is departing under a "
                "departure marker for the token its revive journal "
                "pins; let the departure settle first (rerun its stop "
                "in the Rust edition, or clear the marker with "
                f"`agentctl org departure cancel {name}`); nothing "
                "was changed")

    def _handoff_pair_proved(
            self, name: str, handoff: _RestartJournal,
            original: _RestartJournal) -> bool:
        """Whether `handoff` and `original` are the pair a handoff
        leaves, on the Rust claim's whole-document terms (#3437).

        Production copies the original document whole and changes
        only its phase, so this asks for that shape rather than a
        checklist a new journal field could outdate. Later writes
        can move five things — the claim's attempt stamp (and the
        operation id on a legacy journal), an owed brief on the
        copy, the departure account a re-prepared severing patches
        into the current copy alone, and the unrestored set an
        orphan settle extends or an adoption clears file by file —
        and those are the only
        differences allowed. Names, every replace term or no
        replace on either side, the session and the starting token
        therefore all have to agree, which is what stops a clone
        vouching for itself through its own filename. This edition
        judges no token lineage, so the proof it can make is
        exactly this one: two documents in hand, no attribution
        by name alone.
        """
        switch = handoff.document.get("harness_switch")
        if not (isinstance(switch, dict)
                and isinstance(switch.get("session"), str)
                and switch["session"]):
            return False
        # The original stands under the starting token its document
        # names, in a phase the copy can leave behind: `exited`
        # ordinarily, `planned` for a dead lane's switch, `exiting`
        # in the published-archive shapes. The caller has already
        # required exactly one handoff. Rust's cleanup finishes an
        # exact second copy prompts-first, which is what lets its
        # claim and resume carry one; this edition deletes nothing,
        # so its limit stays strict and a second handoff fences
        # here until a Rust rerun finishes it.
        if handoff.phase != "handoff" or original.phase not in (
                "planned", "exiting", "exited"):
            return False
        if original.document.get("token") != original.path.stem \
                or not _TOKEN_SHAPE.fullmatch(original.path.stem):
            return False
        # The same operation id where one stands. A legacy original
        # has none and the claim stamps the copy, so absence on one
        # side passes; a malformed one isn't a shape production
        # writes.
        def operation(document: dict[str, object]) -> tuple[bool, str | None]:
            value = document.get("operation_id")
            if value is None:
                return True, None
            if isinstance(value, str) and _JOURNAL_ID.fullmatch(value):
                return True, value
            return False, None

        left, right = operation(handoff.document), operation(original.document)
        if not (left[0] and right[0]
                and (left[1] is None or right[1] is None
                     or left[1] == right[1])):
            return False

        def normalised(document: dict[str, object]) -> dict[str, object]:
            copied = copy.deepcopy(document)
            for key in ("phase", "attempt_id", "operation_id",
                        "orphan_custody_unrestored"):
                copied.pop(key, None)
            if isinstance((replace := copied.get("replace")), dict):
                replace.pop("brief_owed", None)
                replace.pop("departure", None)
            return copied

        if not _json_strict_equal(normalised(handoff.document),
                                  normalised(original.document)):
            return False
        # Custody is discarded long before the copy lands, and
        # creation refuses a reserved target, so either one
        # standing means this isn't a pair anyone may write beside
        # or delete. Any custody entry counts as standing, a
        # dangling link included; only proved absence passes.
        for journal in (handoff, original):
            try:
                os.lstat(journal.path.parent / "custody" / journal.path.name)
            except FileNotFoundError:
                continue
            except OSError:
                return False
            return False
        return self._replace_target_unheld(name, original.document)

    def _replace_target_unheld(
            self, name: str, document: dict[str, object]) -> bool:
        """Whether no live lane holds a journal's replace target, as
        the Rust judgement reads it: no replace, this lane itself
        and a reserved name no lane can take all pass, a queue-only
        directory passes, and a record that stands, or won't read,
        is a live lane this journal may still name."""
        replace = document.get("replace")
        new_name = replace.get("new_name") if isinstance(replace, dict) else None
        if not isinstance(new_name, str) or new_name == name \
                or new_name in registry_layout.RESERVED_NAMES:
            return True
        try:
            directory = self._directory(new_name)
        except Exception:
            return False
        try:
            os.lstat(directory)
        except FileNotFoundError:
            return True
        except OSError:
            return False
        try:
            agent._validate_private_directory(str(directory), "agent directory")
        except Exception:
            return False
        try:
            os.lstat(directory / "agent.json")
        except FileNotFoundError:
            return True
        except OSError:
            return False
        return False

    def _only_handoff_pin(self, name: str, token: str) -> bool:
        """Whether a handoff journal is the only pin on `name`.

        This is the one pin `resume` may write beside, in both
        editions: by `handoff` the revive has published the live
        harness and the journal owes only work beside it, none of
        which judges the live record by digest. A kill between the
        handoff copy and the original's removal leaves the proved
        pair standing, and requiring handoff of every file
        deadlocked resume against the rerun that needs the lane
        unpaused, so resume is a second place a marker-matched
        copy doesn't fence its own operation. The allowance stays
        exact all the same: exactly one handoff, alone or beside
        the one original `_handoff_pair_proved` proves whole, so a
        second handoff, a clone with different terms, or custody
        beside either file refuses like any other earlier journal.
        A revive journal pins exact bytes by digest, a rename
        journal reserves both names and still owes its move, and a
        departure marker owns the record.
        """
        from agentctl.revive import journals

        departures = self._read_departures()
        departures.require_clean()
        if token in departures.tokens:
            return False
        if any(journal["name"] == name for journal in journals(self)):
            return False
        if any(name in (journal["old"], journal["new"])
               for journal in self._rename_journals()):
            return False
        reserving = [journal for journal in self._restart_journals()
                     if name in journal.names]
        handoffs = [journal for journal in reserving
                    if journal.phase == "handoff"]
        if len(handoffs) != 1:
            return False
        earlier = [journal for journal in reserving
                   if journal.phase != "handoff"]
        return not earlier or (
            len(earlier) == 1
            and self._handoff_pair_proved(name, handoffs[0], earlier[0]))

    def _refuse_reserved_name(self, name: str, what: str) -> None:
        """Refuse creating `name` while a journal reserves it, before
        any side effect. A replace's new name, a rename's new name,
        and a revive journal's name are all names a standing
        operation built its target around. Malformed markers fail
        closed here too, adopt included, as they do in Rust: a new
        token isn't the one a departure owns, but adopt still
        writes an edge and identity claims into a tree nobody can
        judge while a corrupt marker stands, and the refusal names
        the operator action that clears it."""
        if (reason := self._record_write_pin(name, "")) is not None:
            raise AgentRefused(
                f"{what} refused: the name is reserved, because {reason}; "
                "nothing was created")

    def _save(self, record: AgentRecord) -> None:
        """Write `record`, refusing while a journal or a departure
        pins it. The guarded form is the default in both editions:
        this edition prepares no departure of its own, so its stop
        stays guarded too, and only a journal's own staged or
        renamed record writes as owner. The check binds while the
        writer holds the lane's lifecycle lock, which every journal
        owner takes before writing a pin; an unlocked writer still
        refuses a standing pin, but one written between its check
        and its write isn't excluded."""
        if (reason := self._record_write_pin(record.name, record.token)) is not None:
            raise AgentRefused(
                f"record write refused: {reason}; nothing was changed")
        self._write_record(record)


    def _save_as_owner(self, record: AgentRecord) -> None:
        """Write with no pin check, for the route that owns the pin:
        revive's staged candidate and rename's own record, each
        after fencing the journals it doesn't own."""
        self._write_record(record)

    def _save_launching(self, record: AgentRecord) -> None:
        """Save a record a launch is building. A staged revive
        candidate is its journal's own record, in the journal's
        directory rather than over the live bytes it pins; a live
        start refused a reserved name and saves guarded."""
        if record._storage is not None:
            self._save_as_owner(record)
        else:
            self._save(record)

    def _write_record(self, record: AgentRecord) -> None:
        if record._storage is None:
            document = record.to_document()
            # The v2-set stamp follows the override on every write
            # (#2558), as the Rust edition's save does.
            spec = document.get(launch_spec.FIELD)
            if isinstance(spec, dict):
                copied = dict(spec)
                copied["schema"] = (
                    launch_spec.SCHEMA_SET if record.args_override is not None
                    else launch_spec.SCHEMA
                )
                document[launch_spec.FIELD] = copied
            agent._atomic_json(str(self._directory(record.name) / "agent.json"), document)
            return
        path, device, inode = record._storage
        with self._pinned_parent_directory(path, label="revive candidate") as parent:
            if (parent.device, parent.inode) != (device, inode):
                raise AgentDeliveryError("revive candidate directory changed")
            pinned = _PinnedAgentDirectory(record.name, path, parent.descriptor, device, inode)
            document = record.to_document()
            spec = document.get(launch_spec.FIELD)
            if isinstance(spec, dict):
                copied = dict(spec)
                copied["schema"] = (
                    launch_spec.SCHEMA_SET if record.args_override is not None
                    else launch_spec.SCHEMA
                )
                document[launch_spec.FIELD] = copied
            self._atomic_snapshot_bytes(
                pinned, agent._json_text(document).encode("utf-8"), name="agent.json",
            )
            self._verify_pinned_parent_directory(parent, label="revive candidate")

    def _queue(self, name: str) -> str:
        # A queue belongs to the agent: addressing it by a kept old name
        # finds the renamed agent's queue (#1777).
        return str(self._directory(self._resolve_alias(name)) / "queue")

    def _move_intent_path(self, name: str) -> Path:
        return self._directory(name) / "move.json"

    def _write_move_intent(self, record: AgentRecord, destination: str) -> None:
        agent._atomic_json(
            str(self._move_intent_path(record.name)),
            {
                "schema": "agentctl-move/v1",
                "token": record.token,
                "source_pane_id": record.pane_id,
                "source_tab_id": record.tab_id,
                "source_workspace_id": record.workspace_id,
                "destination_workspace_id": destination,
                "harness": record.harness,
                "cwd": record.cwd,
                "session_agent": record.session_agent,
                "session_value": record.session_value,
            },
        )

    def _require_move_intent(self, record: AgentRecord, destination: str) -> None:
        actual = self._read_move_intent(record)
        if actual is None:
            raise AgentDeliveryError(
                f"refusing to recover move of {record.name!r}: no durable move intent"
            )
        expected = {
            "schema": "agentctl-move/v1",
            "token": record.token,
            "source_pane_id": record.pane_id,
            "source_tab_id": record.tab_id,
            "source_workspace_id": record.workspace_id,
            "destination_workspace_id": destination,
            "harness": record.harness,
            "cwd": record.cwd,
            "session_agent": record.session_agent,
            "session_value": record.session_value,
        }
        if actual != expected:
            raise AgentDeliveryError(
                f"refusing to recover move of {record.name!r}: durable move intent "
                f"changed; rerun `agentctl move {record.name}`"
            )

    def _read_move_intent(self, record: AgentRecord) -> dict[str, object] | None:
        """Read and validate the record-independent authority in a move intent."""
        path = self._move_intent_path(record.name)
        if not path.exists():
            return None
        try:
            actual = agent._read_queue_json(
                str(path), "move intent", require_private=True,
            )
        except HerdrRunError as exc:
            raise _with_recovery(AgentDeliveryError(
                f"move of {record.name!r} has an unreadable durable intent; "
                f"rerun `agentctl move {record.name}`: {exc}"
            ), RecoveryAction("doctor"), stop_reason=(
                f"move of {record.name!r} has an unreadable durable intent: {exc}"
            )) from exc
        invariant = {
            "schema": "agentctl-move/v1",
            "token": record.token,
            "harness": record.harness,
            "cwd": record.cwd,
            "session_agent": record.session_agent,
            "session_value": record.session_value,
        }
        if (not isinstance(actual, dict)
                or any(actual.get(key) != value for key, value in invariant.items())
                or not all(isinstance(actual.get(key), str) for key in (
                    "source_pane_id", "source_tab_id", "source_workspace_id",
                    "destination_workspace_id",
                ))):
            raise _with_recovery(AgentDeliveryError(
                f"move of {record.name!r} has an invalid durable intent; "
                f"rerun `agentctl move {record.name}`"
            ), RecoveryAction("doctor"), stop_reason=(
                f"move of {record.name!r} has an invalid durable intent"
            ))
        return actual

    def _pending_move_destination(self, record: AgentRecord) -> str | None:
        """Return a valid pending destination, refusing ambiguous intent state."""
        actual = self._read_move_intent(record)
        if actual is None:
            return None
        destination = cast(str, actual["destination_workspace_id"])
        expected = {
            "schema": "agentctl-move/v1",
            "token": record.token,
            "source_pane_id": record.pane_id,
            "source_tab_id": record.tab_id,
            "source_workspace_id": record.workspace_id,
            "destination_workspace_id": destination,
            "harness": record.harness,
            "cwd": record.cwd,
            "session_agent": record.session_agent,
            "session_value": record.session_value,
        }
        completed = (record.workspace_id == destination
                     and actual["source_workspace_id"] != destination)
        if actual != expected and not completed:
            raise _with_recovery(AgentDeliveryError(
                f"move of {record.name!r} has a durable intent that does not match "
                f"its record; rerun `agentctl move {record.name}`"
            ), RecoveryAction("doctor"), stop_reason=(
                f"move of {record.name!r} has a durable intent that does not match its record"
            ))
        return destination

    def _source_unchanged_after_failed_move(self, record: AgentRecord) -> bool:
        """Prove a failed Herdr move made no externally visible placement change."""
        if record.pane_id is None or self.client.agent_pane(record.name) != record.pane_id:
            return False
        presentations = [
            pane for pane in self.client.panes()
            if pane.pane_id == record.pane_id
        ]
        if (len(presentations) != 1
                or presentations[0].tab_id != record.tab_id
                or presentations[0].workspace_id != record.workspace_id):
            return False
        info = self.client.pane_info(record.pane_id)
        return (info.pane_id == record.pane_id
                and info.workspace_id == record.workspace_id
                and os.path.realpath(info.cwd) == os.path.realpath(record.cwd))

    def _clear_move_intent(self, name: str) -> None:
        path = self._move_intent_path(name)
        try:
            path.unlink()
        except FileNotFoundError:
            return
        agent._fsync_dir(str(path.parent))

    def get(self, name: str) -> AgentRecord:
        """Read durable metadata without requiring Herdr to be reachable."""
        return self._load(name)

    def _anchor_fresh(self, record: AgentRecord, info: AgentPaneInfo) -> None:
        """Pin the terminal and harness process of a pane this command just verified.

        Used only where agentctl itself launched or explicitly adopted the program, so
        the pinned identity is the intended recipient rather than whatever is visible now.
        """
        record.terminal_id = info.terminal_id
        if record.adapter in ("herdr", "herdr-foreign") and record.pane_id is not None:
            record.harness_identity = self.client.harness_identity(record.pane_id, record.harness)
            record.anchor_rule = ANCHOR_RULE if record.harness_identity is not None else None
        if record.pane_id is not None:
            owner = self._claim_owner(record.pane_id, record.terminal_id, exclude=record.name)
            if owner is not None:
                raise AgentDeliveryError(
                    f"pane {record.pane_id} is already registered as {owner!r}"
                )

    def _captured_launch_spec(
        self, record: AgentRecord, identity: CustomProcessIdentity | None, *,
        source: str, workspace_label: str | None, session: str | None = None,
    ) -> dict[str, object] | None:
        """Read a spec from the pinned harness's own command line, or ``None``.

        The conversation is, in order: one the caller names, the one Herdr reports, the
        one agentctl recorded at start, the one the command line selects,
        and the one every recorded selector already names. A caller's
        conversation that contradicts Herdr's report is refused, as is any
        chosen conversation contradicting a selector the record already
        holds, the old spec's included (#1603
        agentctl-orphaned-harness): changing conversations is the
        explicit new-conversation rebind, with its queue safeguards,
        never a spec written over the rest of the record.
        """
        selectors = _recorded_session_selectors(record)

        def refuse_differing(value: str) -> None:
            differing = [(field, held) for field, held in selectors if held != value]
            if differing:
                raise AgentDeliveryError(
                    f"session {value!r} contradicts the recorded session "
                    f"for {record.name!r} ("
                    + ", ".join(f"{field} is {held!r}" for field, held in differing)
                    + "); rebind a new conversation with anchor --replace "
                    "--session-id ID --new-conversation instead")

        reported = record.session_value if record._session_source != "asserted" else None
        if session is not None and reported is not None and session != reported:
            raise AgentDeliveryError(
                f"session {session!r} contradicts the session Herdr reports for {record.name!r}"
            )
        # Before the command line: a changed, unreadable harness drops
        # the stale spec, so its session must veto while it still sits
        # there, and a disagreement is never healed by that drop.
        if session is not None:
            refuse_differing(session)
        _refuse_native_session_disagreement(record)
        if identity is None:
            return None
        argv = self.client.process_command_line(identity)
        if argv is None or not launch_spec._bounded_arguments(list(argv[1:])):
            return None
        selected: str | None = None
        if record.harness in ("claude", "codex", "muse"):
            try:
                selected = launch_spec.argv_conversation(record.harness, argv[1:])
            except AgentDeliveryError:
                selected = None
        recorded = None if record.native_session is None else record.native_session["value"]
        native = (
            (session, "caller") if session is not None
            else (reported, "observed") if reported is not None
            else (recorded, "asserted") if recorded is not None
            else (selected, "argv") if selected is not None
            else None
        )
        if native is not None:
            refuse_differing(native[0])
        elif selectors:
            # No caller, report, top field or argv selector: a goal,
            # resume, spec or wrapper copy is still the recorded one,
            # and capture must not erase its sole copy. They agree, or
            # the disagreement check above refused.
            native = (selectors[0][1], _spec_native_source(record) or "asserted")
        return launch_spec.build(
            source=source, captured_at=time.time(), harness=record.harness,
            executable=argv[0], argv=argv[1:], cwd=record.cwd, profile=record.profile,
            environment_names=record.environment_names, slot=record.slot,
            slot_project=record.slot_project, slot_isolation=record.slot_isolation,
                        slot_path=record.slot_path, slot_checkout_alias=record.slot_checkout_alias,
            workspace_label=workspace_label, native_session=native,
        )

    def _peer_claims(
        self, name: str,
    ) -> Callable[[], builtins.list[tuple[str, str, str | None]]]:
        """Pane and terminal claims of every other active record, read conservatively.

        Each record is read as plain JSON, so a record either edition cannot fully
        decode still counts; one that is not readable JSON refuses input outright.
        """
        def claims() -> builtins.list[tuple[str, str, str | None]]:
            found: builtins.list[tuple[str, str, str | None]] = []
            for other_name, path in (
                (other_name, path) for other_name in self._registered_names() if other_name != name
                # A name in both registry layouts claims whatever either copy claims: one
                # conflicted name must not stop input to every other agent.
                for path in registry_layout.record_directories(self.registry, other_name)
            ):
                try:
                    raw = json.loads((path / "agent.json").read_text(encoding="utf-8"))
                except FileNotFoundError:
                    continue
                except (OSError, ValueError, RecursionError) as exc:
                    raise AgentDeliveryError(
                        f"cannot prove that pane ownership is unique: record {other_name!r} "
                        f"is unreadable ({exc}); run `agentctl doctor`"
                    ) from exc
                if not isinstance(raw, dict):
                    raise AgentDeliveryError(
                        f"cannot prove that pane ownership is unique: record {other_name!r} "
                        "is not a JSON object; run `agentctl doctor`"
                    )
                if raw.get("lifecycle") in ("stopped", "launch_failed"):
                    continue
                pane, terminal = raw.get("pane_id"), raw.get("terminal_id")
                if isinstance(pane, str):
                    found.append((other_name, pane, terminal if isinstance(terminal, str) else None))
            from agentctl.revive import candidate_records
            for candidate in candidate_records(self, registry_scan=True):
                if candidate.name != name and candidate.pane_id is not None:
                    found.append((candidate.name, candidate.pane_id, candidate.terminal_id))
            return found
        return claims

    def _peer_panes(self, name: str) -> Callable[[], builtins.list[str]]:
        """Panes of every other readable record, for locating a misrouted prompt."""
        def panes() -> builtins.list[str]:
            found: builtins.list[str] = []
            for other_name in self._registered_names():
                if other_name == name:
                    continue
                try:
                    other = AgentRecord.load(self._directory(other_name) / "agent.json", other_name)
                except AgentDeliveryError:
                    continue
                if other.pane_id is not None and other.lifecycle == "running":
                    found.append(other.pane_id)
            return found
        return panes

    def _repin_moved_terminal(self, record: AgentRecord) -> None:
        """After a verified move, keep the terminal anchor only while the harness still matches.

        A cross-workspace move may give the pane a new terminal id. The move itself
        proved the managed name followed the pane; the pinned harness process must
        also still be its foreground program before the new terminal is recorded.
        """
        if record.pane_id is None or record.terminal_id is None:
            return
        terminal = self.client.pane_info(record.pane_id).terminal_id
        if terminal == record.terminal_id:
            return
        if (record.harness_anchor is None
                or not self.client.verify_harness_identity(record.pane_id, record.harness_anchor)):
            record.terminal_id = None
            return
        record.terminal_id = terminal

    def _claim_owner(
        self, pane_id: str, terminal_id: str | None, *, exclude: str | None = None,
    ) -> str | None:
        """Name another active record that claims this pane or terminal.

        Read conservatively: an unreadable record refuses rather than being skipped.
        """
        if not self.registry.exists():
            return None
        for name, pane, terminal in self._peer_claims(exclude or "")():
            if pane == pane_id or (terminal_id is not None and terminal == terminal_id):
                return name
        return None

    @staticmethod
    def _canonical_directory(path: str) -> str:
        """Canonical path when it exists, else the literal string.

        Mirrors the Rust edition's canonicalize-with-literal-fallback:
        a nonexistent path containing ``..`` stays literal rather
        than resolving lexically.
        """
        return os.path.realpath(path) if os.path.exists(path) else path

    @staticmethod
    def _record_binds_session(
        other: AgentRecord, session_agent: str, session_value: str,
    ) -> bool:
        """Whether `other` binds this exact provider-local session.

        Each census field binds under its own provider, as the Rust
        edition's ``record_binds_session``: the plain fields under
        ``session_agent``, the top field under the agent it names, and
        the launch spec (#1603 agentctl-orphaned-harness) and a
        wrapper's ``headless.session`` (#2731) under the record's
        harness, from which a flat record with no top field may have
        ``session_agent`` differ.
        """
        return any(
            held == session_value
            and _selector_provider(other, field) == session_agent
            for field, held in _recorded_session_selectors(other))

    def _live_identity_owner(
        self, session_agent: str, session_value: str, *, exclude: str | None = None,
    ) -> AgentRecord | None:
        """Return a live or pending-claim record holding this session.

        These are the owners no path may override (#928
        native-session-collision), mirroring the Rust edition's
        live scan.
        """
        if not self.registry.exists():
            return None
        agent._validate_private_directory(str(self.registry), "agent registry")
        for other_name in self._registered_names():
            if other_name == exclude:
                continue
            path = self._directory(other_name)
            if not os.path.lexists(path / "agent.json"):
                continue  # a queue-by-path leftover owns nothing
            agent._validate_private_directory(str(path), "agent directory")
            other = AgentRecord._load_for_scan(path / "agent.json", other_name)
            if self._record_binds_session(other, session_agent, session_value):
                return other
        from agentctl.revive import candidate_records
        for other in candidate_records(self, registry_scan=True):
            if (other.name != exclude
                    and self._record_binds_session(other, session_agent, session_value)):
                return other
        return None

    def _archived_identity_owners(
        self, session_agent: str, session_value: str, *, exclude: str | None = None,
    ) -> list[tuple[Path, AgentRecord]]:
        """Archived generations binding this session, with record paths.

        Archived generations bind too (#2124): a seat stopped and
        archived still owns its native session. Rows this build
        cannot decode own nothing and are skipped. An explicit bind
        may transfer that ownership to a same-seat live successor
        (#2981); see `bind_session`.
        """
        archive = self.registry / "archive"
        if not archive.is_dir():
            return []
        owners: list[tuple[Path, AgentRecord]] = []
        for path in sorted(archive.glob("*/agent.json")):
            try:
                # The archive directory is name-token and tokens may
                # themselves contain dashes, so the record's own name
                # comes from its document, never the directory name.
                document = json.loads(path.read_bytes())
                other = AgentRecord._load_for_scan(path, document["name"])
            except Exception:
                continue
            if (other.name != exclude
                    and self._record_binds_session(other, session_agent, session_value)):
                owners.append((path, other))
        return owners

    def _identity_owner(
        self, session_agent: str, session_value: str, *, exclude: str | None = None,
    ) -> AgentRecord | None:
        """Return an active record holding this exact provider-local session."""
        owner = self._live_identity_owner(session_agent, session_value, exclude=exclude)
        if owner is not None:
            return owner
        archived = self._archived_identity_owners(
            session_agent, session_value, exclude=exclude)
        return archived[0][1] if archived else None

    def _append_lineage(self, name: str, entry: dict[str, object]) -> None:
        """Append one lineage entry, mirroring the Rust edition's writer.

        Advisory: callers warn and continue on failure. The entry
        gains the schema, next sequence, time, name, line, and
        writing build; an entry already recording the same
        generation change is not duplicated.
        """
        directory = self.registry / ".lineage" / name
        directory.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        directory.mkdir(mode=0o700, exist_ok=True)
        path = directory / "entries.jsonl"
        descriptor = os.open(
            path,
            os.O_RDWR | os.O_APPEND | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0),
            0o600,
        )
        try:
            deadline = time.monotonic() + 5.0
            while True:
                try:
                    fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise AgentDeliveryError(
                            f"{path} stayed locked for 5 s") from None
                    time.sleep(0.05)
            with os.fdopen(os.dup(descriptor), "rb") as reader:
                raw = reader.read()
            entries: list[dict[str, object]] = []
            for line in raw.splitlines():
                if not line.strip():
                    continue
                try:
                    value = json.loads(line)
                except ValueError:
                    continue
                if isinstance(value, dict):
                    schema = value.get("schema")
                    if (isinstance(schema, str)
                            and schema.startswith("agentctl-lineage/")
                            and schema != "agentctl-lineage/v1"):
                        raise AgentDeliveryError(
                            f"{path} holds {schema} entries, which this build "
                            "does not write beside; upgrade agentctl")
                    entries.append(value)
            keys = ("kind", "relation", "token", "session")
            for existing in reversed(entries):
                if all(existing.get(key) == entry.get(key) for key in keys):
                    return
            seq = max(
                (int(cast(int, e["seq"])) for e in entries
                 if isinstance(e.get("seq"), int)),
                default=0,
            ) + 1
            line_id = next(
                (str(e["line"]) for e in reversed(entries)
                 if isinstance(e.get("line"), str)),
                f"ln-{os.urandom(6).hex()}",
            )
            entry = dict(entry)
            entry.update({
                "schema": "agentctl-lineage/v1",
                "seq": seq,
                "at": time.time(),
                "name": name,
                "line": line_id,
                "by": f"agentctl {__version__}",
            })
            text = json.dumps(entry, separators=(",", ":")) + "\n"
            if raw and not raw.endswith(b"\n"):
                text = "\n" + text
            os.write(descriptor, text.encode())
            os.fsync(descriptor)
        finally:
            os.close(descriptor)

    def revive(
        self, name: str, *, dry_run: bool = False,
        expected_token: str | None = None, startup_timeout: float = 30.0,
        _planned_conversation: str | None = None,
    ) -> dict[str, object]:
        """Resume one positively dead owned harness in a fresh tab."""
        from agentctl.revive import _deliver_carried, revive
        result = revive(self, name, dry_run=dry_run, expected_token=expected_token,
                        startup_timeout=startup_timeout,
                        planned_conversation=_planned_conversation)
        if not dry_run and result.get("revived") is True:
            _deliver_carried(self, name, result)
        return result

    def restart(
        self, name: str, *, when_idle: bool = False,
        wait_timeout: float = 3600.0, startup_timeout: float = 30.0,
        stop_background_tasks: bool = False,
        discard_queued_input: bool = False,
    ) -> dict[str, object]:
        """Restart one live agent in its own pane with its recorded session."""
        from agentctl.revive import restart
        _name(name)
        name = self._resolve_alias(name)
        with self._operation_lock(name, "the restart"):
            return restart(self, name, when_idle=when_idle, wait_timeout=wait_timeout,
                           startup_timeout=startup_timeout,
                           stop_background_tasks=stop_background_tasks,
                           discard_queued_input=discard_queued_input)

    def restart_team(
        self, caller: str, *, when_idle: bool = False,
        wait_timeout: float = 3600.0, startup_timeout: float = 30.0,
    ) -> dict[str, object]:
        """Restart every agent managed by `caller`, workers first."""
        from agentctl.revive import restart_team
        return restart_team(self, caller, when_idle=when_idle, wait_timeout=wait_timeout,
                            startup_timeout=startup_timeout)

    def revive_all(
        self, *, dry_run: bool = False, startup_timeout: float = 30.0,
    ) -> dict[str, object]:
        """Plan or resume each recoverable generation, preserving failed plans."""
        from agentctl.revive import revive_all
        return revive_all(self, dry_run=dry_run, startup_timeout=startup_timeout)

    def promote(self, name: str, *, expected_token: str | None = None) -> dict[str, object]:
        """Mark a ``launch_failed`` record running when its harness is in fact live and ours.

        A readiness barrier can time out while the harness runs fine, for example a resumed
        Codex that starts working on its goal at once. This pins the live harness and terminal
        without touching the tab, the pane, or the process. Every identity the launch recorded
        must still hold: the pane, tab, workspace and working directory, the Herdr agent name,
        the harness kind as the pane's only foreground process, and any native session.

        Promote launches and resumes nothing, but it rewrites the record,
        and a journal pins that record's exact bytes until the operation
        that wrote it completes. The pin therefore wins here as it does
        for every other non-owner writer: promoting behind a switch
        journal would make its rerun refuse bytes it can no longer
        prove. The refusal names the owed handoff and the rerun that
        finishes it, since neither verb is available here.
        """
        from agentctl.revive import _switch_journal_refusal, refuse_pending
        _name(name)
        with self._lock(name), self._identity_transaction():
            refuse_pending(self, (name,))
            self._refuse_pending_rename(name)
            record = self._load_expected(name, expected_token)
            # The switch wording sits beside the pin rather than after
            # it: the strict reader decides whether one stands,
            # malformed journals included, and the pin below still
            # catches an ordinary restart journal and a departure.
            if (refusal := _switch_journal_refusal(self, record, "promote it")) is not None:
                raise AgentRefused(f"promote refused: {refusal}; nothing was changed")
            self._refuse_pinned_record("promote", record)
            if record.lifecycle != "launch_failed":
                raise AgentDeliveryError(
                    f"promote applies to a launch_failed record; {name!r} is {record.lifecycle}"
                )
            if (record.adapter not in ("herdr", "herdr-relay", "herdr-pane") or record.mode != "interactive"
                    or record.backend != "herdr" or record._nested_storage is not None):
                raise AgentDeliveryError(
                    "promote applies to native and root-slot-relay interactive Herdr launches"
                )
            if record.adapter == "herdr-relay":
                return self._promote_relay(record)
            if not record.pane_id or not record.tab_id or not record.workspace_id:
                raise AgentDeliveryError(f"agent {name!r} has no recorded pane, tab, or workspace")
            pane_id = record.pane_id
            with self._pane_lock(pane_id):
                info = self.client.pane_info(pane_id)
                presentations = [pane for pane in self.client.panes() if pane.pane_id == pane_id]
                if (len(presentations) != 1 or presentations[0].tab_id != record.tab_id
                        or presentations[0].workspace_id != record.workspace_id
                        or info.workspace_id != record.workspace_id
                        or os.path.realpath(info.cwd) != os.path.realpath(record.cwd)):
                    raise AgentDeliveryError(f"agent {name!r} pane, tab, workspace, or cwd changed")
                if info.agent != record.harness:
                    raise AgentDeliveryError(
                        f"pane {pane_id} reports agent {info.agent!r}, not the launched {record.harness!r}"
                    )
                # A custom ("herdr-pane") pane is reported to Herdr under its
                # harness kind, not the agent's name, so no name lookup can
                # find it: the recorded pane, its presentation and the pinned
                # process below are its identity (#1893).
                if record.adapter != "herdr-pane" and self.client.agent_pane(name) != pane_id:
                    raise AgentDeliveryError(f"Herdr agent name {name!r} points to another pane")
                identity = self.client.harness_identity(pane_id, record.harness)
                if identity is None:
                    raise AgentDeliveryError(
                        f"cannot pin the {record.harness} process of pane {pane_id}: it must be the "
                        "pane's only foreground process; wait for a quiet moment and rerun promote"
                    )
                owner = self._claim_owner(pane_id, info.terminal_id, exclude=name)
                if owner is not None:
                    raise AgentDeliveryError(f"pane {pane_id} is already registered as {owner!r}")
                promoted = copy.copy(record)
                _capture_native_session(promoted, info)
                if info.session_agent is not None and info.session_value is not None:
                    session_owner = self._identity_owner(info.session_agent, info.session_value, exclude=name)
                    if session_owner is not None:
                        raise AgentDeliveryError(
                            f"native session is already registered as {session_owner.name!r}"
                        )
                if info.session_value is not None:
                    # A report naming none learns nothing (#1603
                    # agentctl-orphaned-harness): it must not clear a
                    # sole observed selector.
                    promoted.session_agent = info.session_agent
                    promoted.session_value = info.session_value
                promoted.terminal_id = info.terminal_id
                promoted.harness_identity, promoted.anchor_rule = identity, ANCHOR_RULE
                promoted.lifecycle, promoted.error = "running", None
                if (self.client.pane_info(pane_id) != info
                        or not self.client.verify_harness_identity(pane_id, identity)):
                    raise AgentDeliveryError(f"pane {pane_id} changed while it was being promoted")
                self._save(promoted)
                result = self._status_record(promoted)
                result["promoted"] = True
                return result

    def start(
        self, name: str, *, cwd: str, workspace_id: str | None = None,
        harness: str = "codex", model: str | None = None, resume: str | None = None,
        reasoning_effort: str | None = None,
        harness_args: Sequence[str] = (), environment: Sequence[str] = (),
        brief: str | None = None, purpose: str | None = None,
        startup_timeout: float = 30.0, ready_timeout: float = 900.0,
        working_timeout: float = 30.0, max_attempts: int = 3,
        slot: str | None = None, slot_isolation: str | None = None,
        slot_project: str | None = None, slot_checkout_alias: str | None = None,
        profile: str | None = None,
        deliver_while_working: bool = False,
    ) -> dict[str, object]:
        """Create one new tab and start its interactive harness without stealing focus.

        With ``slot``, the new pane's shell is first replaced by a shell boxed
        to that slot (per-slot resource limits and, unless the isolation is
        ``cgroup``, a confined file-system view), so the harness and everything
        it runs stay inside the slot's box. The lane works where wrkslots
        says the slot lands -- an Eden slot's mount, or its
        ``slot_checkout_alias`` in a userns box -- and ``slot_isolation``
        None uses the project's configured isolation.

        A backend or pane harness that isn't there refuses before any
        record stands (#3402). A launch that starts and then fails
        retains its record and terminal for diagnosis; stop the named
        agent after inspecting it to archive its artifacts and release
        its name.
        """
        _name(name)
        self._refuse_reserved_name(name, "start")
        root = str(Path(cwd).expanduser().resolve())
        if not Path(root).is_dir():
            raise AgentDeliveryError(f"cwd is not a directory: {root}")
        if not math.isfinite(startup_timeout) or not 0 < startup_timeout <= 300:
            raise AgentDeliveryError("startup timeout must be between 0 and 300 seconds")
        if profile is not None and not _NAME.fullmatch(profile):
            raise AgentDeliveryError("invalid launch profile name")
        if resume is not None and (not resume or "\0" in resume):
            raise AgentDeliveryError("native session id must be nonempty and contain no NUL")
        if isinstance(harness_args, (str, bytes)) or any(
            not isinstance(item, str) or not item or "\0" in item
            for item in harness_args
        ):
            raise AgentDeliveryError(
                "harness arguments must be a sequence of nonempty NUL-free strings"
            )
        if harness == "claude" and any(
            item.split("=", 1)[0] in ("--session-id", "--resume", "--continue", "--fork-session", "-r", "-c")
            or item.startswith(("-r", "-c")) and not item.startswith("--")
            for item in harness_args
        ):
            raise AgentDeliveryError(
                "Claude conversation selectors must use --resume; agentctl assigns --session-id for new conversations"
            )
        if harness in ("codex", "claude", "muse"):
            validate_structured_harness_argument_conflicts(
                harness, list(harness_args), label=f"{harness} launch",
                structured_model=model is not None,
                structured_effort=reasoning_effort is not None,
                structured_resume=resume is not None,
            )
        structured_effort = reasoning_arguments(harness, reasoning_effort)
        # #1158: a launch that can park on an in-TUI question says so at once,
        # while someone is still watching the start.
        if (warning := blocking_question_warning(
                harness, (*structured_effort, *harness_args))) is not None:
            print(f"agentctl: warning: {name}: this launch {warning}", file=sys.stderr)
        # Load the launch environment before the name is taken, so a missing team
        # file or directory refuses the start cleanly.
        launch_env = self._project_launch_env()
        login_shell: tuple[str, ...] = ()
        if (harness == "codex" and launch_env is not None
                and launch_env.codex_needs_non_login_shell()
                and not any("allow_login_shell" in item for item in harness_args)):
            login_shell = ("-c", "allow_login_shell=false")
        arguments = harness_arguments(
            harness, model=model, resume=resume,
            extra=(*structured_effort, *harness_args, *login_shell),
        )
        conversation = resume
        if harness == "claude" and resume is None:
            conversation = str(uuid.uuid4())
            arguments = ("--session-id", conversation, *arguments)
        # Muse ultra is env-gated (#1216): an explicit ultra effort carries
        # the gate, as the muse-ultra profile does, unless the caller set it.
        if (harness == "muse" and reasoning_effort == "ultra"
                and not any(entry.startswith("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT=")
                            for entry in environment)):
            environment = (*environment, "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT=on")
        environment = environment_entries(environment)
        # #1429: a registry or profile required variable must be present and
        # nonempty in the launched environment; never fall back silently.
        _req_registry, _req_profile, _req_profiles = required_env_for_launch(root, self.registry, profile)
        check_required_env(harness, effective_environment(environment),
                           registry_required=_req_registry, profile=_req_profile, profiles=_req_profiles)
        # The pristine brief, before any orientation can make a
        # blank one look like work (owner 358 review).
        if brief is not None and not brief.strip(orientation.RUST_WHITESPACE):
            raise AgentDeliveryError("brief must not be empty or blank (white space only)")
        if purpose is not None:
            purpose = validated_purpose(purpose)
        # #3015: an unlocked cap preflight before the workspace probe and
        # any wrkslots shell-command query, so an over-cap start has no
        # slot, pane, record, or brief effect; the authoritative check
        # runs again under the cap lock below.
        self._check_direct_report_cap(name)
        # #3402: a backend or harness that isn't there refuses before
        # any slot query, workspace probe, pane or record, in the
        # Rust edition's order past the cap preflight. This edition
        # renders no settings file, so there's no render to precede.
        # Retaining a record earns its keep when a launch may have
        # created a tab; here nothing could have started, and the
        # retained record only poisoned list and doctor until somebody
        # found the dead-record command. A client that doesn't model
        # a backend answers yes, as the Rust test doubles do.
        preflight_launch = getattr(self.client, "preflight_launch", None)
        if preflight_launch is not None:
            try:
                preflight_launch(harness)
            except HerdrRunError as exc:
                raise AgentDeliveryError(str(exc)) from exc
        project_workspace = self._project_workspace()
        if project_workspace is not None and workspace_id is not None:
            actual_label = self.client.workspace_label(workspace_id)
            if actual_label != project_workspace:
                raise AgentDeliveryError(
                    f"workspace {workspace_id!r} is labelled {actual_label!r}, "
                    f"but project configuration requires {project_workspace!r}"
                )
        slot_command: str | None = None
        relay_command: str | None = None
        relay_executable: str | None = None
        launch_project: str | None = None
        effective_isolation: str | None = None
        slot_path_recorded: str | None = None
        if slot is not None:
            # The agent works where wrkslots says the slot lands (#3195):
            # the slot directory, or an Eden slot's mount (its alias in a
            # userns box). The slot directory rides beside it in the
            # record, since an Eden cwd sits outside the slot.
            project = slot_project or root
            launch_project = str(Path(project).expanduser().resolve())
            if slot_checkout_alias is not None and _alias_below_tmp(slot_checkout_alias):
                raise AgentDeliveryError(
                    "--slot-checkout-alias below /tmp isn't supported for an agent lane (#3195): "
                    "the box creates that mount point in its own tmpfs, while the pane, revive "
                    "and restart need the recorded directory on the host. Use an existing empty host directory")
            slot_command, held_slot, effective_isolation, root, eden_checkout, _slot_type = _slot_shell_command(
                slot, isolation=slot_isolation, project=project,
                explicit_project=slot_project is not None, registry=self.registry,
                checkout_alias=slot_checkout_alias,
            )
            if eden_checkout is not None and effective_isolation == "root":
                raise AgentDeliveryError(
                    f"--slot {slot!r} is an Eden slot, and root isolation can't enter one (#3195): "
                    "the relay can't reach the checkout through the root view, and Sapling's "
                    "shared store isn't bound. Use --slot-isolation cgroup for monorepo work, "
                    "or userns for the confined view")
            # As the Rust edition's canonicalisation (#3195 review): a
            # landing directory, slot or Eden mount that isn't there --
            # a dead FUSE mount included -- refuses here, before a
            # record or a tab exists. The mount gets its own check,
            # because an alias can stand empty on the host while the
            # checkout behind it is gone.
            root = _existing_slot_directory(root, "the slot's landing directory")
            slot_path_recorded = _existing_slot_directory(held_slot, "slot directory")
            if eden_checkout is not None:
                _existing_slot_directory(
                    eden_checkout, "the Eden checkout",
                    "; its mount is missing or dead, so restore the mount and retry")
            # The recorded project must be the root holding the slot, never
            # the slot directory itself (#1140): revive forces the recorded
            # root, so a self-referential record reads the slot's own config
            # copy and double-nests. An explicit --slot-project is recorded
            # as given; a defaulted one records the discovered root.
            resolved_slot = slot_path_recorded
            if slot_project is None:
                launch_project = discovered_slot_project(resolved_slot) or launch_project
            if launch_project == resolved_slot:
                raise AgentDeliveryError(
                    f"--slot-project must name the project root holding slot {slot!r}, not "
                    f"the slot directory itself ({resolved_slot}); pass --slot-project with "
                    "the directory holding .wrkslots.yml"
                )
            if effective_isolation == "root":
                # sudo stays the pane's foreground process under root isolation,
                # so Herdr cannot start the harness; the boxed harness line runs
                # in the pane directly and agentctl owns its lifecycle state.
                if harness not in RELAY_HARNESSES:
                    raise AgentDeliveryError(
                        f"--slot with root isolation supports {', '.join(RELAY_HARNESSES)}, not {harness!r}"
                    )
                try:
                    executable = self.client._harness_executable(harness)
                except HerdrRunError as exc:
                    raise AgentDeliveryError(str(exc)) from exc
                relay_command, _path, _isolation, _cwd, _eden, _relay_type = _slot_shell_command(
                    slot, isolation=slot_isolation, project=project,
                    explicit_project=slot_project is not None,
                    command=(executable, *arguments), registry=self.registry,
                )
                relay_executable = executable
                slot_command = None
            elif effective_isolation == "userns" and harness == "muse":
                # Record the boxed arguments (#1583: the box is the sandbox).
                arguments = boxed_arguments(arguments)
        if launch_env is not None and relay_command is not None:
            raise AgentDeliveryError(_LAUNCH_ENV_RELAY_REFUSAL)
        with self._lock(name):
            with self._identity_transaction():
                if resume is not None:
                    owner = self._identity_owner(harness, resume, exclude=name)
                    if owner is not None:
                        raise AgentDeliveryError(
                            f"native session is already registered as {owner.name!r}"
                        )
                directory = self._directory(name)
                self._refuse_reserved_name(name, "start")
                self._refuse_live_alias(name)
                if os.path.lexists(directory):
                    raise AgentDeliveryError(f"agent {name!r} already registered; stop it before reusing the name")
                # #3015: lifecycle, then identity, then the cap leaf;
                # dropped after the first save, before launch and brief.
                with self._direct_reports_lock():
                    direct_report_warnings = self._check_direct_report_cap(name)
                    # Owner 358, composed between the cap check and
                    # the directory: purpose below still reads the
                    # caller's own brief, and no record is needed to
                    # name who the lane answers to. The exact refusal
                    # the enqueue would apply runs here, on the exact
                    # bytes that will queue, so a near-limit brief
                    # refuses while the name is still free instead of
                    # after the lane is running with nothing queued.
                    # That size refusal is new in this edition, for
                    # parity: its enqueue never had a typed limit, so
                    # a Python start used to queue a prompt a Rust
                    # drain later refused. It's scoped to start
                    # briefs, resumed ones included, because chat and
                    # ordinary sends carry their own bounds and this
                    # change shouldn't reopen them. The orientation
                    # therefore reflects the manager and settings as of
                    # the cap check rather than as of the launch.
                    composed: tuple[str, str | None, str | None] | None = None
                    if brief is not None:
                        # A raw selector resumes just as resume does
                        # (owner 358 review), so it teaches nothing.
                        taught = (None if resume is not None
                                  or raw_resume_selector(harness, list(harness_args))
                                  else self._start_orientation(name))
                        slash = taught is not None and orientation.slash_brief(brief)
                        composed = (
                            brief if taught is None or slash
                            else orientation.with_brief(taught, brief),
                            taught if slash else None,
                            # From the pristine brief, because framing
                            # can push a hand-written header off the
                            # first line.
                            agent.header_sender(brief),
                        )
                        for text in (composed[0], composed[1]):
                            refusal = None if text is None else agent.enqueue_refusal(text)
                            if refusal is not None:
                                raise AgentDeliveryError(refusal)
                    self._create_agent_directory(directory)
                    record = AgentRecord(name, uuid.uuid4().hex, harness, root, time.time(),
                                         model=model, resume=resume, arguments=list(arguments),
                                         user_args=list(harness_args),
                                         native_session=None if conversation is None else _native_session(harness, conversation, "asserted"),
                                         profile=profile, reasoning_effort=reasoning_effort,
                                         slot=slot, slot_project=launch_project,
                                         slot_isolation=effective_isolation, slot_path=slot_path_recorded,
                                         slot_checkout_alias=slot_checkout_alias,
                                         environment_names=sorted({entry.partition("=")[0] for entry in environment}),
                                         adapter="herdr-relay" if relay_command is not None
                                         else "herdr-pane" if harness == "muse" else "herdr")
                    # #1342: what this agent is for, display-only. Explicit and
                    # brief-derived purposes are recorded now; the slot's purpose
                    # (from the owner bind below) outranks the brief line.
                    resolved_purpose = resolve_purpose(purpose, None, brief)
                    if resolved_purpose is not None:
                        record.set_purpose(resolved_purpose)
                    # The marker rides the first save under the cap leaf,
                    # so the next start's check already counts this lane.
                    self._stamp_unowned_start(record)
                    # The spec is durable before Herdr starts anything, so a launch that never
                    # reports back can still be replayed exactly.
                    record.set_launch_spec(launch_spec.build(
                        source="start", captured_at=record.created_at, harness=harness,
                        executable=relay_executable, argv=arguments, cwd=root, profile=profile,
                        environment_names=record.environment_names, slot=slot,
                        slot_project=launch_project, slot_isolation=effective_isolation,
                        slot_path=slot_path_recorded, slot_checkout_alias=slot_checkout_alias,
                        workspace_label=project_workspace,
                        native_session=None if conversation is None else (conversation, "asserted"),
                    ))
                    self._save(record)
                try:
                    self._launch_interactive(
                        record, workspace_id, environment, project_workspace,
                        startup_timeout, slot_command, relay_command,
                    )
                except (HerdrRunError, ValueError, OSError) as exc:
                    record.lifecycle = "launch_failed"
                    record.error = (
                        "launch failed with caller-supplied environment "
                        f"({launch_failure_class(str(exc))}); "
                        "details omitted from status"
                        if environment else str(exc)
                    )
                    self._save(record)
                    raise AgentDeliveryError(
                        f"launch of {name!r} failed: {exc}; record and any created "
                        f"tab retained at {directory}"
                    ) from exc
            # A coordinator usually creates the slot with no owner bound, so wrkslots
            # could judge it only by agent name. Bind the harness just pinned, so ordinary
            # owner death detection covers the slot; a refusal is reported and
            # recorded owed below (#1604), not raised.
            slot_owner, slot_purpose = (
                (None, None) if slot is None or launch_project is None
                else _bind_launched_slot_owner(record, slot, launch_project, self.registry)
            )
            # A harness that died during startup can still look ready to
            # the terminal host; a kernel-dead pinned process fails the
            # launch, whatever was reported (#1583).
            if slot is not None and launch_project is not None:
                pinned = record.harness_identity or record.custom_process_identity
                liveness = getattr(self.client, "process_liveness", None)
                if (pinned is not None and liveness is not None
                        and liveness(pinned) == "dead"):
                    record.lifecycle = "launch_failed"
                    record.error = (
                        f"launched {record.harness} process {pinned.pid} died during startup"
                    )
                    self._save(record)
                    raise AgentDeliveryError(
                        f"launch of {name!r} failed: {record.error}; record and any "
                        f"created tab retained at {directory}"
                    )
            # #1604: a bind that still refused after its retries is owed,
            # recorded on the running agent (already saved by the launch,
            # brief still delivered below) so status and doctor keep naming
            # it, instead of failing a start whose agent is up. In memory,
            # so the saves below cannot clobber it; a failed note warns.
            if slot_owner is not None and slot_owner.get("action") == "refused":
                reason = slot_owner.get("reason")
                record.set_slot_owner_owed(
                    reason if isinstance(reason, str) else "slot-owner bind refused")
                try:
                    self._save(record)
                except (AgentDeliveryError, HerdrRunError, OSError) as exc:
                    print(f"agentctl: warning: could not record the owed slot-owner "
                          f"bind for {name}: {exc}", file=sys.stderr)
            # #1342: the slot's recorded purpose outranks the brief line, but
            # never an explicit purpose; the bind already read the status row.
            if purpose is None and slot_purpose is not None and record.purpose != slot_purpose:
                record.set_purpose(slot_purpose)
                self._save(record)
            if brief is not None:
                client = cast(HerdrClient, _WorkspaceClient(
                    self.client, record, queue=self._queue(name),
                    expected_workspace=project_workspace,
                    peer_panes=self._peer_panes(name), claims=self._peer_claims(name),
                    # A just-started harness may take longer than READBACK_SECONDS to print
                    # its first prompt; it gets as long as it has to start working.
                    readback_seconds=working_timeout,
                ))
                assert composed is not None  # a brief composed its prompt above
                prompt, slash_orientation, header_sender = composed
                if slash_orientation is None:
                    # One item carries both texts, and it gets no
                    # barrier: an owner prompt landing ahead of a fresh
                    # brief is how starts have always behaved.
                    # Above the brief, the teaching rides the brief's
                    # kind; a resumed brief is a brief just the same.
                    agent._send_kind(client, self._target(record), self._queue(name), prompt,
                               send_kind="brief",
                               ready_timeout=ready_timeout, working_timeout=working_timeout,
                               max_attempts=max_attempts,
                               deliver_while_working=deliver_while_working,
                               allow_legacy_workspace_binding=True,
                               recipient_agent=record.name, recipient_token=record.token,
                               sender_agent=header_sender)
                else:
                    # A single-line slash brief travels bare, since the
                    # harness acts on it only alone, so its teaching is
                    # a second item ordered after it. Both queue before
                    # anything drains, the teaching first under one
                    # delivery lock: a crash then leaves a visible
                    # orientation whose missing dependency releases it,
                    # never a slash goal that silently lost its
                    # teaching. A write error on the brief keeps the
                    # teaching and says the brief didn't queue, for the
                    # same reason. This edition registers no goal, so
                    # there's no goal-policy preflight the pair could
                    # jump; a picker refusal inside delivery files the
                    # brief, which releases the teaching rather than
                    # wedging the lane. The identifiers derive from
                    # this generation's token, in the Rust edition's
                    # spelling, so they're known before either write.
                    suffix = agent.token_marker(record.token).removeprefix("sha256:")
                    brief_id = f"brief-{suffix}"
                    orientation_id = f"orientation-{suffix}"
                    try:
                        agent.queue_internal_items(
                            self._queue(name), self._target(record), (
                                # On its own the lesson isn't work, so it
                                # carries its own kind rather than
                                # cancelling a finished stamp where the
                                # brief beside it files. The brief stays
                                # a brief: travelling bare doesn't make
                                # a start brief a raw command or a goal.
                                agent.InternalQueueItem(
                                    orientation_id, slash_orientation,
                                    send_kind="orientation",
                                    delivery_order=agent.DeliveryAfter(brief_id),
                                    sender_agent=header_sender, no_derived_sender=True),
                                agent.InternalQueueItem(
                                    brief_id, prompt, send_kind="brief",
                                    sender_agent=header_sender),
                            ),
                            recipient_agent=record.name, recipient_token=record.token)
                    except AgentDeliveryError as error:
                        raise AgentDeliveryError(
                            f"the start's slash pair didn't finish queueing (brief "
                            f"{brief_id}, orientation {orientation_id}): {error}. A "
                            "teaching that stands is kept rather than withdrawn, "
                            "since a taught lane with no work beats an untaught one"
                        ) from error
                    # Then only the brief drains, so this start's timing
                    # and outcome stay what they were.
                    agent.drain_queued(
                        client, self._target(record), self._queue(name), brief_id,
                        ready_timeout=ready_timeout, working_timeout=working_timeout,
                        max_attempts=max_attempts,
                        deliver_while_working=deliver_while_working,
                        allow_legacy_workspace_binding=True)
            # Keep the generation lock until its initial instruction and result
            # are captured; a replacement must never receive this launch's brief.
            status = self.status(name)
            if slot_owner is not None:
                status["slot_owner"] = slot_owner
            self._publish_direct_report_warnings(status, direct_report_warnings)
            return status

    def _pretrust_muse_hooks(
        self, record: AgentRecord, environment: Sequence[str],
        hooks_source: str, launch_env: LaunchEnv | None,
    ) -> None:
        """Pre-trust plugin hooks for one Muse launch (#1972).

        Runs with the launch's real environment (tab entries, then the
        registry launch_env's BASH_ENV/PATH prefix, exactly the prefix
        `prepare_launch_shell` types) and in the record's cwd, so the
        approval lands in the settings store the agent will read.
        Logged per hook (plugin, stable id, definition hash, setting
        source), never persisted in the record. Any failure is a warning
        only: the launch proceeds, and a hooks dialog, if one appears,
        is answered per #1932's policy.
        """
        name = record.name
        pretrust = getattr(self.client, "pretrust_muse_hooks", None)
        if pretrust is None:
            return
        entries = list(environment)
        if launch_env is not None:
            if launch_env.env_file is not None:
                entries.append(f"BASH_ENV={launch_env.env_file}")
            if launch_env.path_prepend:
                entries.append(
                    "PATH=" + ":".join(launch_env.path_prepend)
                    + ":" + os.environ.get("PATH", ""),
                )
        try:
            report = pretrust(tuple(entries), cwd=record.cwd)
        except Exception as exc:  # noqa: BLE001 - a warning, never a block
            print(
                f"agentctl: warning: {name}: hook pre-trust failed: {exc}; "
                f"continuing the launch, and any hooks dialog will be "
                f"answered per {hooks_source}",
                file=sys.stderr,
            )
            return
        for entry in report.approved:
            print(
                f"agentctl: {name}: pre-trusted {entry.stable_id} "
                f"({entry.definition_hash}) per {hooks_source}",
                file=sys.stderr,
            )
        for failure in report.failures:
            print(
                f"agentctl: warning: {name}: hook pre-trust failed: {failure}; "
                f"continuing the launch, and any hooks dialog will be "
                f"answered per {hooks_source}",
                file=sys.stderr,
            )

    def _launch_interactive(
        self, record: AgentRecord, workspace_id: str | None,
        environment: Sequence[str], project_workspace: str | None,
        startup_timeout: float, slot_command: str | None, relay_command: str | None,
    ) -> None:
        """Launch into the record's storage destination and capture independent anchors."""
        name, harness, arguments = record.name, record.harness, tuple(record.arguments)
        # Muse's plugin-hooks trust dialog answer for this launch
        # (#1932): resolved from profiles.json (profile, then registry
        # default, then built-in decline); logged, never persisted.
        hooks_trust: str | None = None
        hooks_source = ""
        if harness == "muse":
            hooks_trust, hooks_source = hooks_trust_policy(
                record.cwd, self.registry, record.profile,
            )


        def note_hooks_trust(decision: str, count: int) -> None:
            verb = "trusted all hooks" if decision == "trust" else "declined hook trust"
            print(
                f"agentctl: {name}: {verb} ({count} hooks) per {hooks_source}",
                file=sys.stderr,
            )

        def note_hooks_trust_refused() -> None:
            print(
                f"agentctl: warning: {name}: a hooks dialog in pane {record.pane_id} "
                "is not the exact plugin-hooks trust dialog; not answering it",
                file=sys.stderr,
            )

        launch_env = self._project_launch_env()
        if launch_env is not None and relay_command is not None:
            raise HerdrUnavailable(_LAUNCH_ENV_RELAY_REFUSAL)
        if harness == "muse" and hooks_trust == "trust":
            # Pre-trust our plugin hooks through Muse's supported
            # approve verb so the dialog never appears (#1972). Only
            # under an explicit trust policy; failure never blocks the
            # launch, and #1932's dialog answer remains the fallback.
            self._pretrust_muse_hooks(record, environment, hooks_source, launch_env)
        self._create_presentation(
            record, workspace_id, environment, project_workspace
        )
        assert record.pane_id is not None
        if slot_command is not None:
            self.client.enter_slot_sandbox(
                record.pane_id, slot_command, timeout=startup_timeout
            )
        if launch_env is not None:
            # After the pane's (and any slot box's) interactive shell has run its
            # startup files, so the prefix stays first for the harness started next.
            self.client.prepare_launch_shell(
                record.pane_id, launch_env.shell_line(), timeout=startup_timeout
            )
        if relay_command is not None:
            def persist_relay(identity: CustomProcessIdentity) -> None:
                record.custom_process_identity = identity
                self._save_launching(record)

            self.client.start_relay_agent(
                harness, record.pane_id, relay_command,
                timeout=startup_timeout, on_observed=persist_relay,
                hooks_trust=hooks_trust, on_hooks_trust=note_hooks_trust,
                on_hooks_trust_refused=note_hooks_trust_refused,
            )
            record.pane_reported_by_agentctl = True
            self._save_launching(record)
        elif record.adapter == "herdr-pane":
            def persist_identity(identity: CustomProcessIdentity) -> None:
                record.custom_process_identity = identity
                self._save_launching(record)

            if slot_command is not None and record.slot_isolation == "userns":
                # Mirrors the Rust trait default: clients without a boxed
                # launch keep the plain one (the arguments already carry
                # the boxed form recorded at start).
                start_in_box = getattr(self.client, "start_pane_agent_in_box", None)
                if start_in_box is not None:
                    start_in_box(
                        name, harness, record.pane_id, arguments,
                        timeout=startup_timeout, on_observed=persist_identity,
                        hooks_trust=hooks_trust, on_hooks_trust=note_hooks_trust,
                        on_hooks_trust_refused=note_hooks_trust_refused,
                    )
                else:
                    self.client.start_pane_agent(
                        name, harness, record.pane_id, arguments,
                        timeout=startup_timeout, on_observed=persist_identity,
                        hooks_trust=hooks_trust, on_hooks_trust=note_hooks_trust,
                        on_hooks_trust_refused=note_hooks_trust_refused,
                    )
            else:
                self.client.start_pane_agent(
                    name, harness, record.pane_id, arguments,
                    timeout=startup_timeout, on_observed=persist_identity,
                    hooks_trust=hooks_trust, on_hooks_trust=note_hooks_trust,
                    on_hooks_trust_refused=note_hooks_trust_refused,
                )
            record.pane_reported_by_agentctl = True
            self._save_launching(record)
            screen = self.client.read(
                record.pane_id, source="visible", lines=200
            )
            (record.startup_warning,
             record.effective_reasoning_effort) = muse_startup_metadata(screen)
        else:
            self.client.start_agent(name, harness, record.pane_id, arguments, timeout=startup_timeout)
        info = self._checked(record, ready=True, enforce_policy=True)
        if info.workspace_id != record.workspace_id:
            raise AgentDeliveryError("started agent moved to another workspace")
        _capture_native_session(record, info)
        record.session_agent = info.session_agent
        record.session_value = info.session_value
        if info.session_agent is not None and info.session_value is not None:
            owner = self._identity_owner(
                info.session_agent, info.session_value, exclude=name
            )
            if owner is not None:
                # A registered owner is definitive (#1603
                # agentctl-orphaned-harness): capture may have filled the
                # top field, and a resume names it in resume and the spec
                # too, so the failed record binds it in no form, whether
                # the pane closes or remains for stop. The ambiguity
                # below keeps the recorded conversation for inspection.
                _clear_session_selectors_naming(
                    record, info.session_agent, info.session_value)
                try:
                    self.client.close_pane(record.pane_id)
                except HerdrRunError as close_error:
                    raise AgentDeliveryError(
                        f"native session is already registered as {owner.name!r}; "
                        f"could not close the conflicting new pane: {close_error}"
                    ) from close_error
                raise AgentDeliveryError(
                    f"native session is already registered as {owner.name!r}; "
                    "closed the conflicting new pane"
                )
            try:
                agent.resolve_target(self.client, self._target(record))
            except HerdrRunError as identity_error:
                record.session_agent = record.session_value = None
                raise AgentDeliveryError(
                    "started native session is not globally unique; "
                    "the failed owned pane remains available for stop"
                ) from identity_error
        self._anchor_fresh(record, info)
        record.lifecycle = "running"
        self._save_launching(record)
        try:
            agent.resolve_target(self.client, self._target(record))
            final_info = self._checked(record, ready=True)
        except HerdrRunError:
            record.session_agent = record.session_value = None
            raise
        if (final_info.session_agent != record.session_agent
                or final_info.session_value != record.session_value):
            record.session_agent = record.session_value = None
            raise AgentDeliveryError(
                "started agent native session changed during identity commit"
            )
        _capture_native_session(record, final_info)

    def _validate_attach_profile(self, cwd: str, profile_name: str, harness: str, mode: str) -> None:
        """Validate an attachable launch profile (#1993): it must exist in the project's
        profiles.json and name the same harness kind and mode."""
        root = configuration_root(cwd, self.registry)
        path, profiles = load_profiles(root)
        profile = profiles.get(profile_name)
        if profile is None:
            raise AgentDeliveryError(f"launch profile {profile_name!r} is not defined in {agent.display_path(str(path))}")
        if profile.harness != harness:
            raise AgentDeliveryError(
                f"launch profile {profile_name!r} names harness {profile.harness!r}, not {harness!r}: refusing to attach it"
            )
        if profile.mode != mode:
            raise AgentDeliveryError(
                f"launch profile {profile_name!r} names mode {profile.mode!r}, not {mode!r}: refusing to attach it"
            )

    def adopt(
        self, name: str, *, pane_id: str, expected_workspace: str,
        expected_cwd: str, harness: str, session: str | None = None,
        profile: str | None = None,
    ) -> dict[str, object]:
        """Register an existing interactive Herdr agent without owning its runtime.

        Adoption is intentionally narrower than startup: every live identity
        assertion is explicit, no pane/name/process is changed, and the saved
        adapter marks the runtime as foreign so retirement cannot close it.
        """
        _name(name)
        self._refuse_reserved_name(name, "adopt")
        if not pane_id or "\0" in pane_id:
            raise AgentDeliveryError("adopt needs a nonempty pane id without NUL")
        if not expected_workspace or "\0" in expected_workspace:
            raise AgentDeliveryError("adopt needs a nonempty expected workspace label without NUL")
        project_workspace = self._project_workspace()
        if (project_workspace is not None
                and expected_workspace != project_workspace):
            raise AgentDeliveryError(
                f"adopt workspace {expected_workspace!r} does not match project "
                f"workspace {project_workspace!r}"
            )
        if not _KIND.fullmatch(harness):
            raise AgentDeliveryError("harness must be a Herdr agent kind")
        root = str(Path(expected_cwd).expanduser().resolve())
        if not Path(root).is_dir():
            raise AgentDeliveryError(f"cwd is not a directory: {root}")
        if session is not None and (not session or "\0" in session):
            raise AgentDeliveryError("native session id must be nonempty and contain no NUL")
        target = agent.Target(
            pane_id=pane_id,
            session_agent=harness if session is not None else None,
            session_value=session,
            expected_agent=harness,
            expected_workspace=expected_workspace,
            expected_cwd=root,
        )
        with self._lock(name):
            directory = self._directory(name)
            self._refuse_live_alias(name)
            if os.path.lexists(directory):
                raise AgentDeliveryError(
                    f"agent {name!r} already registered; stop it before reusing the name"
                )
            # Names have independent lifecycle locks.  Serialize adoption as a
            # registry-wide identity transaction as well, so two callers cannot
            # register different panes that report the same native session.
            with self._identity_transaction():
                self._refuse_reserved_name(name, "adopt")
                if profile is not None:
                    if not profile or "\0" in profile:
                        raise AgentDeliveryError("launch profile name must be nonempty and contain no NUL")
                    self._validate_attach_profile(root, profile, harness, "interactive")
                # #3015: adopt warns rather than refusing, because it is
                # often recovery of a live pane. The snapshot runs under
                # lifecycle, identity, then the cap leaf, dropped before
                # the pane lock; its warnings publish only on success.
                try:
                    with self._direct_reports_lock():
                        assessment = self._direct_report_assessment()
                except Exception:
                    # The warnings stay best-effort, as in Rust:
                    # a snapshot they can't read means no warnings.
                    # The record write itself doesn't share that
                    # softness, and a malformed departure marker
                    # has already refused above.
                    assessment = None
                direct_report_warnings = [] if assessment is None else \
                    self._direct_report_warnings(
                        assessment,
                        None if assessment.root is None
                        else len(assessment.reports.get(assessment.root, ())) + 1,
                        adopt=True, subject=name)
                target_lock, _locked_pane, info = agent._lock_resolved_target(self.client, target)
                try:
                    result = self._adopt_locked(
                        name, directory, root, harness, pane_id, info,
                        expected_workspace, profile=profile,
                    )
                finally:
                    target_lock.close()
                self._publish_direct_report_warnings(result, direct_report_warnings)
                return result

    def _adopt_locked(
        self, name: str, directory: Path, root: str, harness: str,
        pane_id: str, info: AgentPaneInfo, workspace_label: str | None = None,
        *,
        profile: str | None = None,
    ) -> dict[str, object]:
        """Commit one adoption while its registry and live pane are locked."""
        if info.agent is None:
            raise AgentDeliveryError(f"refusing pane {pane_id}: no live agent is detected")
        if (info.session_agent is None) != (info.session_value is None):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: native session identity is incomplete"
            )
        if (info.session_agent is not None
                and (not info.session_agent or not info.session_value
                     or "\0" in info.session_agent or "\0" in info.session_value)):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: native session identity is invalid"
            )
        if info.session_agent is not None and info.session_agent != harness:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: native session agent is "
                f"{info.session_agent!r}, expected {harness!r}"
            )
        if harness == "muse" and (not info.terminal_id or "\0" in info.terminal_id):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: adopting Muse requires a terminal identity"
            )
        muse_identity = self.client.harness_identity(info.pane_id, harness) if harness == "muse" else None
        if harness == "muse" and muse_identity is None:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: cannot pin the existing Muse foreground process"
            )
        if info.session_value is not None:
            # A reported native session becomes the durable queue authority.
            # Prove now that it resolves uniquely back to this exact pane.
            agent.resolve_target(self.client, agent.Target(
                pane_id=info.pane_id, session_agent=info.session_agent,
                session_value=info.session_value, expected_agent=harness,
                expected_cwd=root,
            ))
        presentations = [pane for pane in self.client.panes()
                         if pane.pane_id == info.pane_id]
        if len(presentations) != 1:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: expected one live presentation, "
                f"found {len(presentations)}"
            )
        presentation = presentations[0]
        if presentation.workspace_id != info.workspace_id:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: presentation workspace identity changed"
            )
        shell_identity = self.client.pane_shell_identity(info.pane_id)
        owner = self._claim_owner(info.pane_id, info.terminal_id)
        if owner is not None:
            raise AgentDeliveryError(f"pane {pane_id!r} is already registered as {owner!r}")
        if info.session_agent is not None and info.session_value is not None:
            session_owner = self._identity_owner(info.session_agent, info.session_value)
            if session_owner is not None:
                raise AgentDeliveryError(f"pane {pane_id!r} is already registered as {session_owner.name!r}")
        if self.registry.exists():
            agent._validate_private_directory(str(self.registry), "agent registry")
            for other_name in self._registered_names():
                path = self._directory(other_name)
                if not os.path.lexists(path / "agent.json"):
                    continue
                agent._validate_private_directory(str(path), "agent directory")
                other = AgentRecord._load_for_scan(path / "agent.json", other_name)
                same_session = (info.session_agent is not None
                                and info.session_value is not None
                                and self._record_binds_session(
                                    other, info.session_agent, info.session_value))
                same_terminal = (info.terminal_id is not None
                                 and other.terminal_id == info.terminal_id)
                if other.pane_id == info.pane_id or same_session or same_terminal:
                    raise AgentDeliveryError(
                        f"pane {pane_id!r} is already registered as {other.name!r}"
                    )
        confirmed = agent.resolve_target(self.client, agent.Target(
            pane_id=info.pane_id, session_agent=info.session_agent,
            session_value=info.session_value, expected_agent=harness,
            expected_cwd=root,
        ))
        if (confirmed.workspace_id != info.workspace_id
                or confirmed.session_agent != info.session_agent
                or confirmed.session_value != info.session_value):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: live identity changed before adoption"
            )
        final_presentations = [pane for pane in self.client.panes()
                               if pane.pane_id == confirmed.pane_id]
        if (len(final_presentations) != 1
                or final_presentations[0].tab_id != presentation.tab_id
                or final_presentations[0].workspace_id != presentation.workspace_id):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: live presentation changed before adoption"
            )
        if self.client.pane_shell_identity(confirmed.pane_id) != shell_identity:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: pane shell process changed before adoption"
            )
        # Adoption is the operator's explicit assertion about this program, so its
        # harness process and terminal become the record's anchors.
        harness_identity = (muse_identity if harness == "muse"
                            else self.client.harness_identity(confirmed.pane_id, harness))
        if (muse_identity is not None
                and not self.client.verify_harness_identity(confirmed.pane_id, muse_identity)):
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: Muse foreground process changed before adoption"
            )
        if confirmed.terminal_id != info.terminal_id:
            raise AgentDeliveryError(
                f"refusing pane {pane_id}: terminal changed before adoption"
            )
        self._create_agent_directory(directory)
        record = AgentRecord(
            name, uuid.uuid4().hex, harness, root, time.time(), profile=profile,
            lifecycle="running", workspace_id=info.workspace_id,
            tab_id=presentation.tab_id, pane_id=info.pane_id,
            session_agent=info.session_agent,
            session_value=info.session_value,
            native_session=None if info.session_value is None else _native_session(harness, info.session_value, "observed"),
            adapter="herdr-foreign", mode="interactive", backend="herdr",
            foreign_shell_identity=shell_identity,
            terminal_id=info.terminal_id, harness_identity=harness_identity,
            anchor_rule=ANCHOR_RULE if harness_identity is not None else None,
        )
        record.set_launch_spec(self._captured_launch_spec(
            record, harness_identity, source="adopt", workspace_label=workspace_label,
        ))
        self._save(record)
        try:
            result = self._status_record(record)
            if result.get("probe_error") is not None:
                raise AgentDeliveryError(
                    f"final live-identity verification failed: {result['probe_error']}"
                )
            final_info = self._checked(record)
            if (final_info.session_agent != record.session_agent
                    or final_info.session_value != record.session_value):
                raise AgentDeliveryError(
                    "final live native-session identity changed"
                )
            live = [pane for pane in self.client.panes()
                    if pane.pane_id == record.pane_id]
            if (len(live) != 1 or live[0].tab_id != record.tab_id
                    or live[0].workspace_id != record.workspace_id):
                raise AgentDeliveryError("final live-presentation verification failed")
            if self.client.pane_shell_identity(confirmed.pane_id) != shell_identity:
                raise AgentDeliveryError("final pane shell process identity changed")
            if (muse_identity is not None
                    and not self.client.verify_harness_identity(confirmed.pane_id, muse_identity)):
                raise AgentDeliveryError("final Muse foreground process identity changed")
            return result
        except (HerdrRunError, OSError) as exc:
            try:
                failed = self._archive_failed_adoption(record, str(exc))
            except (HerdrRunError, OSError) as cleanup:
                raise AgentDeliveryError(
                    f"adoption failed final verification ({exc}); could not finish "
                    f"failed-record archival from {directory}: {cleanup}"
                ) from exc
            raise AgentDeliveryError(
                f"adoption failed final verification and was not registered; "
                f"diagnostic record archived at {failed.with_name(f'{record.name}-{token_marker(record.token)}-adopt-failed')}: {exc}"
            ) from exc

    def _archive_failed_adoption(self, record: AgentRecord, error: str) -> Path:
        """Atomically remove a failed generation from the active namespace."""
        archive = self.registry / "archive"
        archive.mkdir(mode=0o700, exist_ok=True)
        agent._validate_private_directory(str(archive), "agent archive")
        destination = archive / f"{record.name}-{record.token}-adopt-failed"
        self._move_to_archive(record.name, destination, archive)
        record.lifecycle = "adopt_failed"
        record.error = error
        agent._atomic_json(str(destination / "agent.json"), record.to_document())
        return destination

    def _create_presentation(
        self, record: AgentRecord, workspace_id: str | None,
        environment: Sequence[str], project_workspace: str | None,
    ) -> None:
        # Independent registries can share the default workspace. Serialize label
        # resolution and creation host-wide, releasing before any harness startup.
        default_label = project_workspace or "subagents"
        lock = agent._lock_target(
            f"managed-workspace:{default_label}", "workspace allocation lock"
        )
        try:
            selected = workspace_id
            if selected is None and project_workspace is None:
                selected = os.environ.get("HERDR_WORKSPACE_ID")
            if selected:
                actual_label = self.client.workspace_label(selected)
                if (project_workspace is not None
                        and actual_label != project_workspace):
                    raise AgentDeliveryError(
                        f"workspace {selected!r} is labelled {actual_label!r}, "
                        f"but project configuration requires {default_label!r}"
                    )
            else:
                selected = self.client.workspace_id_for_label(default_label)
            if selected is None:
                selected, tab, pane = self.client.create_workspace(
                    label=default_label, cwd=record.cwd, environment=environment
                )
                record.workspace_id, record.tab_id, record.pane_id = selected, tab, pane
                self._save_launching(record)
                self.client.rename_tab(tab, record.name)
            else:
                record.workspace_id = selected
                record.tab_id, record.pane_id = self.client.create_tab_with_pane(
                    workspace_id=selected, label=record.name, cwd=record.cwd,
                    environment=environment,
                )
                self._save_launching(record)
        finally:
            lock.close()

    def _checked(
        self, record: AgentRecord, *, ready: bool = False,
        enforce_policy: bool = False,
    ) -> AgentPaneInfo:
        if record.adapter not in ("herdr", "herdr-pane", "herdr-foreign", "herdr-relay"):
            raise AgentDeliveryError("this operation requires the interactive Herdr adapter")
        client = cast(HerdrClient, _WorkspaceClient(self.client, record, check_prompt=ready))
        target = self._policy_target(record) if enforce_policy else self._target(record)
        info = agent.resolve_target(client, target)
        if info.workspace_id != record.workspace_id:
            raise AgentDeliveryError(f"agent {record.name!r} workspace identity changed")
        return info

    def _require_policy(self, record: AgentRecord) -> None:
        agent.resolve_target(self.client, self._policy_target(record))

    def _checked_or_failed_pane_report(self, record: AgentRecord, pane_id: str) -> None:
        """Prove a failed custom launch is still ours or has returned to its shell."""
        if (record.lifecycle in ("starting", "launch_failed")
                and record.adapter == "herdr-relay"):
            # The pane is the one agentctl created; its shell exec'd into the
            # slot relay agentctl ran. A relay still running there with the
            # slot as its cwd is that launch, pinned or not.
            info = self.client.pane_info(pane_id)
            if (info.pane_id == pane_id and info.workspace_id == record.workspace_id
                    and os.path.realpath(info.cwd) == os.path.realpath(record.cwd)):
                observed = self.client.relay_process(pane_id)
                if observed is not None and record.custom_process_identity in (None, observed):
                    return
        if (record.lifecycle in ("starting", "launch_failed")
                and record.adapter == "herdr-pane"
                and record.custom_process_identity is not None):
            info = self.client.pane_info(pane_id)
            if (info.pane_id == pane_id and info.workspace_id == record.workspace_id
                    and os.path.realpath(info.cwd) == os.path.realpath(record.cwd)):
                try:
                    self.client.verify_custom_harness(
                        pane_id, record.harness, record.custom_process_identity
                    )
                    return
                except HerdrUnavailable:
                    pass
        # A launch_failed record whose pinned process is kernel-dead and
        # whose pane is back at its idle shell is provably this failed
        # launch (#1583): retire without foreground proof of the dead pid.
        if (record.lifecycle == "launch_failed"
                and record.adapter == "herdr-pane"
                and record.custom_process_identity is not None):
            info = self.client.pane_info(pane_id)
            liveness = getattr(self.client, "process_liveness", None)
            if (info.pane_id == pane_id and info.workspace_id == record.workspace_id
                    and os.path.realpath(info.cwd) == os.path.realpath(record.cwd)
                    and liveness is not None
                    and liveness(record.custom_process_identity) == "dead"
                    and self.client.pane_is_idle_shell(pane_id)):
                return
        # Preserve the original failed-launch fallback exactly. A stale report plus
        # return to the original shell is sufficient only after agentctl itself
        # reported that pane; an unreported pre-readiness pane remains unowned.
        if (record.lifecycle == "launch_failed" and record.adapter == "herdr-pane"
                and record.pane_reported_by_agentctl):
            info = self.client.pane_info(pane_id)
            if (info.pane_id == pane_id and info.workspace_id == record.workspace_id
                    and os.path.realpath(info.cwd) == os.path.realpath(record.cwd)
                    and info.agent == record.harness
                    and self.client.pane_is_idle_shell(pane_id)):
                return
        if (record.lifecycle == "starting" and record.adapter == "herdr-pane"
                and record.custom_process_identity is None):
            raise HerdrUnavailable(
                f"cannot prove starting custom harness ownership in pane {pane_id}"
            )
        self._checked(record)

    def _profile_drift(self, record: AgentRecord) -> dict[str, object] | None:
        """Fields in which a record's launch policy differs from its profile.

        The changed-field computation of the Rust edition's refreshed-profile
        comparison (#1023), for status only; a record with no profile, or a
        profile that cannot be read, reports no drift. The explicit
        refresh command stays with the Rust edition for now (#1412); a
        revive, restart or restore in either edition rebuilds the launch
        from the current profile (#1928).
        """
        if record.profile is None:
            return None
        try:
            _path, profiles = load_profiles(_configuration_root_for_record(record, self.registry))
            profile = profiles.get(record.profile)
            if profile is None:
                return None
            if (profile.harness != record.harness or profile.mode != record.mode
                    or profile.agentcloud is not None):
                return None
            validate_structured_harness_argument_conflicts(
                record.harness, list(profile.argv), label="refreshed profile",
                structured_model=profile.model is not None,
                structured_effort=profile.reasoning_effort is not None,
                structured_resume=True,
            )
            structured = (*reasoning_arguments(record.harness, profile.reasoning_effort),
                          *profile.argv)
            launch_env = self._project_launch_env()
            if (record.harness == "codex" and launch_env is not None
                    and launch_env.codex_needs_non_login_shell()
                    and not any("allow_login_shell" in item for item in profile.argv)):
                structured = (*structured, "-c", "allow_login_shell=false")
            argv = harness_arguments(record.harness, model=profile.model, extra=structured)
            names = sorted({entry.partition("=")[0] for entry in profile.environment
                            if "=" in entry})
            # As start does (#1216): an ultra Muse profile carries its synthesized
            # gate name, even when the profile's env does not declare it.
            if (record.harness == "muse" and profile.reasoning_effort == "ultra"
                    and "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT" not in names):
                names = sorted([*names, "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT"])
            recorded: list[str] = []
            if record.launch_spec is not None:
                spec_argv = record.launch_spec.get("argv")
                if isinstance(spec_argv, list):
                    recorded = [value for value in spec_argv if isinstance(value, str)]
            if not recorded:
                recorded = list(record.arguments)
            changed: list[str] = []
            if record.model != profile.model:
                changed.append("model")
            if record.reasoning_effort != profile.reasoning_effort:
                changed.append("reasoning_effort")
            if list(record.environment_names) != names:
                changed.append("environment_names")
            if not launch_spec.same_launch_rest(record.harness, recorded, list(argv)):
                changed.append("argv")
            if not changed:
                return None
            return {"fields": changed,
                    "fix": f"agentctl restart {record.name} --refresh-profile"}
        except Exception:
            return None

    def _orphaned_harness_row(
        self, record: AgentRecord,
    ) -> dict[str, object] | None:
        """A live harness orphaned by its pinned leader, with its remedy.

        One row for status and doctor (#1603
        agentctl-orphaned-harness). The pin is the one identity
        selector, so a Muse pane's custom launcher counts beside a
        native anchor; a relay's boxed process, a wrapper, and a
        record with no pin prove no group here. The client proves
        the pin dead in this boot and the group outside the pane's
        foreground, so a live foreground harness never earns it.
        """
        if (record.lifecycle != "running" or record.mode != "interactive"
                or record.pane_id is None
                or record.adapter not in (
                    "herdr", "herdr-foreign", "herdr-pane")):
            return None
        pinned = self._liveness_identity(record)
        probe = getattr(self.client, "orphaned_harness_processes", None)
        if pinned is None or probe is None:
            return None
        pids = probe(record.pane_id, record.harness, pinned)
        if not pids:
            return None
        return {
            "pids": list(pids),
            "pinned_pid": pinned.pid,
            "problem": (
                "the pinned harness process is gone and its process "
                "group still holds a live same-kind process in the "
                "pane shell's session, outside the foreground"),
            "remedy": (
                f"stop process(es) {', '.join(str(pid) for pid in pids)} "
                f"first, then `agentctl revive {record.name}`; do not "
                "revive while the orphaned process group lives"),
        }

    def status(self, name: str, *, show_argv: bool = False,
               children: int | None = None,
               deadline: float | None = None,
               timeout: float = LIST_PROBE_TIMEOUT) -> dict[str, object]:
        """Report live state or a visible probe error, preserving every durable record."""
        record = self._load(name)
        result = self._status_record(
            record, show_argv=show_argv, children=children,
            deadline=deadline, timeout=timeout)
        # Name a terminal another registry also records (#1683): two registries
        # driving one pane is easy to miss from either side.
        # Display only (#2987 owner-principal-marker): the designated
        # coordinator names its principal; no record or edge is created.
        if self._designated_name(self._ordering_documents()) == name:
            result["owner_principal"] = "owner"
        shared_terminals = self._shared_terminal_findings([record])
        if shared_terminals:
            result["shared_terminals"] = shared_terminals
        # A live lane whose conversation was never captured cannot be
        # revived after a reboot; flag it while it can still be bound (#948).
        if (record.lifecycle == "running"
                and record.harness in ("muse", "codex")
                and result.get("native_session") is None):
            result["native_session_missing"] = True
        # Reading the profile can run git, so only a single agent's status
        # checks it (#1023).
        if (drift := self._profile_drift(record)) is not None:
            result["profile_drift"] = drift
        self._add_dead_native_recovery(record, result)
        # A process-table scan is a single agent's status only, never
        # a fleet listing's per row (#1603 agentctl-orphaned-harness).
        if deadline is None and (
                orphaned := self._orphaned_harness_row(record)) is not None:
            result["orphaned_harness"] = orphaned
        return result

    def _printed_prefix(self) -> list[str] | None:
        """``agentctl --registry=... --herdr-bin=...``, or ``None`` (#3000).

        As stop recovery renders it: the Herdr this client probed
        through is pinned beside the registry, because a copied bare
        command could resolve the default binary and an
        ``agent_not_found`` from the wrong Herdr would archive a
        possibly live lane. A non-UTF-8, empty or NUL path, or a client
        with no Herdr binary, prints nothing rather than a lossy or bare
        approximation.
        """
        herdr_bin = getattr(self.client, "herdr_bin", None)
        if not isinstance(herdr_bin, str):
            return None
        registry = os.path.abspath(self.registry)
        herdr_bin = printed_herdr_bin(herdr_bin)
        for value in (registry, herdr_bin):
            if not value or "\0" in value:
                return None
            try:
                value.encode("utf-8")
            except UnicodeEncodeError:
                return None
        return ["agentctl", f"--registry={registry}", f"--herdr-bin={herdr_bin}"]

    def _dead_native_command(
        self, record: AgentRecord, digest: str, keep_slot: bool,
    ) -> str | None:
        prefix = self._printed_prefix()
        if prefix is None:
            return None
        argv = [*prefix, "stop", record.name, "--retire-dead-native",
                f"--expected-token={token_marker(record.token)}",
                f"--expected-record-sha256={digest}"]
        if keep_slot:
            argv.append("--keep-slot")
        return shlex.join(argv)

    def _add_dead_native_recovery(
        self, record: AgentRecord, result: dict[str, object],
    ) -> None:
        """Print the exact dead-native command for an unknown native (#3000).

        ``--retire-dead-native`` demands a token marker and the raw
        ``agent.json`` digest, and neither was printed anywhere a
        coordinator could copy them from. A single agent's status now
        carries both plus the whole command (``--keep-slot`` included
        when the record holds a slot) whenever the probe could not
        judge the agent. The command is not proof of death: it
        re-proves Herdr reports the agent gone (or the previous-boot
        proof) and refuses, closing nothing, when it cannot. Any
        record rewrite after this status invalidates the digest, so
        rerun status rather than editing the command.
        """
        if (result.get("agent_status") != "unknown" or result.get("move_pending")
                or not self._dead_native_eligible(record)):
            return
        try:
            path = self._directory(record.name) / "agent.json"
            content = path.read_bytes()
            # The digest must pin the record that was probed, not
            # whatever holds the name now: the full loaded document
            # must still equal the probed one (a same-token rewrite of
            # slot, adapter or pane is a different record), and the
            # bytes must still be the bytes digested (#3000).
            if (self._load(record.name).to_document() != record.to_document()
                    or path.read_bytes() != content):
                return
        except (OSError, HerdrRunError):
            return
        marker = token_marker(record.token)
        digest = hashlib.sha256(content).hexdigest()
        command = self._dead_native_command(record, digest, bool(record.slot))
        if command is None:
            return
        result["dead_native_recovery"] = {
            "expected_token": marker,
            "expected_record_sha256": digest,
            "command": command,
            "note": ("succeeds only when Herdr reports the agent gone or the "
                     "previous-boot proof holds; it archives the record and "
                     "closes no pane"),
        }

    def _pending_expiry(self) -> float:
        """The registry's pending bound in seconds (#2874)."""
        from agentctl.profiles import pending_expiry_seconds

        return pending_expiry_seconds(self.registry)

    @staticmethod
    def _receipt_refusal(record: AgentRecord) -> AgentRefused | None:
        """Why this edition can't receipt ``record``, when it can't.

        A refusal naming the Rust edition is worth more than a
        confident wrong answer now that every lane is taught this
        command, and the turn-runner gets a different one because its
        remedy isn't another edition. Tmux records hold a queue
        directory, so they keep the ordinary reader.
        """
        if record.adapter in ("harness-wrapper", "agentcloud"):
            return AgentRefused(
                f"agent {record.name!r} is a {record.adapter} lane, whose journal "
                "isn't an interactive queue directory this edition reads; read its "
                "receipt with the Rust agentctl (for example DAGRUN_ENGINE=rust)")
        if record.adapter == "turn-runner":
            return AgentRefused(
                f"agent {record.name!r} is a turn-runner lane, whose turns are "
                "numbered and carry no message id, so no receipt can name one; "
                f"use `agentctl status {record.name}` and `agentctl read "
                f"{record.name}` instead")
        return None

    def receipt(self, name: str, message_id: str) -> tuple[dict[str, object], int]:
        """Where one sent prompt ended, as one definite state (#2874).

        ``agentctl adv delivery receipt NAME ID`` and ``agentctl
        status NAME --message ID`` share this reader, with the same
        document and exit statuses both ways. It reads an interactive
        queue directory, and it refuses the records that don't hold
        one by name rather than answering ``unknown``. A prompt a
        delivery order or an incomplete rename or revive holds reads
        ``held``. A stopped agent's prompts answer from its archive
        record.
        """
        name = self._resolve_alias(name)
        directory = self._directory(name)
        # The journal check comes first, because both journals live
        # at the registry level and outlive the directory. Between a
        # revive's archive and its publication the rerun is about to
        # carry that archived queue forward, so archived words would
        # invite a duplicate, and a rename's missing name could
        # answer from an older archive that reused it. A held
        # document isn't the honest alternative either: the queue
        # isn't under this name, so it would invent the prompt.
        try:
            self._refuse_pending_rename(name)
            hold = None
        except AgentDeliveryError as error:
            hold = str(error)
        if not directory.exists() and hold is not None:
            raise AgentDeliveryError(
                f"cannot receipt prompt {message_id} for {name}: {hold}; its "
                "directory isn't live while that journal stands, so an archived "
                "copy can't answer for it; complete the rerun, then read the "
                "receipt again")
        if directory.exists():
            # Read-only, and readable while an incomplete rename or
            # revive holds the agent: the record is read without the
            # load's refusal, which is what the hold reports, and a
            # record the rename left mid-rewrite isn't needed to read
            # the queue. The scan loader accepts every record class,
            # so the refusal below can name the adapter instead of
            # the loader refusing it first.
            record: AgentRecord | None
            try:
                agent._validate_private_directory(str(self.registry), "agent registry")
                agent._validate_private_directory(str(directory), "agent directory")
                record = AgentRecord._load_for_scan(directory / "agent.json", name)
            except Exception:
                if hold is None:
                    raise
                record = None
            if record is not None and (refusal := self._receipt_refusal(record)) is not None:
                raise refusal
            document, code, needs = agent._receipt_document(
                str(directory / "queue"), message_id,
                pending_expiry_seconds=self._pending_expiry(),
                context="journal" if hold is not None else "pane",
            )
            document["agent"] = record.name if record is not None else name
            # A queued prompt of an agent whose generation is unsure
            # is held, not typed until the rename or revive completes.
            # The journal comes first in the reason, since an unsure
            # generation is the larger fact, and the order stands
            # beside it: winning by erasure lost the failed barrier
            # and its cancel, and left a promise that a drain would
            # deliver work nothing could type. In-flight and failed
            # copies name the journal too, without pretending they are
            # held untyped, and the sentences are the Rust edition's
            # whole.
            if hold is not None:
                state = document.get("state")
                # The queue reader's own reason survives where it
                # recorded one: a gate, or a filing's error. A
                # gate-free pending item's delivery_error yields, as
                # it did.
                beside = (document.get("reason")
                          if state in ("pending", "held", "inflight", "failed")
                          and not (state in ("pending", "held") and needs is None)
                          else None)
                if state in ("pending", "held", "inflight", "failed"):
                    document["reason"] = (
                        f"{hold}; {beside}" if isinstance(beside, str) else hold)
                if state in ("pending", "held"):
                    document["state"] = "held"
                    # An ordering item, and ordinary work an order
                    # holds or has held, are exempt from the pending
                    # bound on purpose, so the ordinary sentence would
                    # promise an ending they deliberately don't have.
                    # A deadline that survives here is a valid
                    # not_after, and what follows the journal depends
                    # on what the order still needs: the Rust cancel
                    # in the reason works beside the journal, though
                    # an operation that's actually running may defer
                    # it, while typing and any same-id recheck wait.
                    ordered = needs is not None
                    held = False
                    record_path = document.get("record")
                    if isinstance(record_path, str):
                        try:
                            item = agent._load(record_path)
                            ordered = ordered or agent.DELIVERY_ORDER in item
                            # The stamp or settled-barrier question
                            # the queue reader and expiry ask, whole.
                            held = agent._barrier_has_held(
                                str(directory / "queue"), item)
                        except Exception:
                            pass

                    def exempt(ending: str) -> str:
                        if isinstance(document.get("deadline"), (int, float)):
                            return ("no: it is held untyped until that completes; "
                                    "the pending bound won't set it aside, though "
                                    f"its own not_after may, and {ending}")
                        return ("no: it is held untyped until that completes, and "
                                f"the pending bound won't set it aside; {ending}")

                    document["resend"] = (
                        exempt({
                            None: "a drain then delivers it under its delivery order",
                            "waits": ("a drain then types it when its delivery "
                                      "order allows; the reason names what has to "
                                      "change first"),
                            "operator": ("its delivery order still holds it, and "
                                         "it needs an operator before a drain can "
                                         "type it; the reason names what's in the "
                                         "way"),
                            "malformed": ("the next drain after that files its "
                                          "malformed delivery_order invalid rather "
                                          "than typing it, and the filing keeps "
                                          "holding the queue until an operator "
                                          "cancels it"),
                        }[needs]) if ordered
                        else exempt("a drain then delivers it") if held
                        else ("no: it is held untyped until that completes, then "
                              "delivered, or set aside at the pending bound and told"))
                elif state == "inflight":
                    # Claimed and possibly typed, so no new drain
                    # starting is all this can claim: typing runs
                    # unlocked beside the claim, and what settles the
                    # copy depends on the operation — recovery after a
                    # rename, the carry's quarantine in a revive.
                    document["resend"] = (
                        "no: it's already in flight, so it may have typed, and no "
                        "new drain starts until that completes; the rerun or the "
                        "drain after it settles this copy, so read the receipt "
                        "again then")
            if record is not None:
                if document.get("recipient_agent") is None:
                    document["recipient_agent"] = record.name
                if document.get("recipient_token") is None:
                    document["recipient_token"] = agent.token_marker(record.token)
                if document.get("pane") is None and record.pane_id:
                    document["pane"] = record.pane_id
                    document["pane_source"] = "agent record"
            return document, code
        archived = self._archived_receipt(name, message_id)
        if archived is not None:
            return archived
        raise AgentDeliveryError(f"unknown agent {name!r}; use list to inspect the registry")

    def _archived_receipt(
        self, name: str, message_id: str,
    ) -> tuple[dict[str, object], int] | None:
        """The receipt from ``name``'s newest archived generation (#2874)."""
        archive = self.registry / "archive"
        if not archive.is_dir():
            return None
        candidates: list[tuple[float, Path, AgentRecord]] = []
        for entry in sorted(archive.iterdir()):
            try:
                # Every record class, so the newest generation is the
                # one judged: skipping a wrapper archive could answer
                # from an older interactive one for an agent that's
                # since become a wrapper lane.
                record = AgentRecord._load_for_scan(entry / "agent.json", name)
            except Exception:
                continue
            if record.name == name:
                candidates.append((record.created_at, entry, record))
        if not candidates:
            return None
        _created, directory, record = max(candidates, key=lambda item: item[0])
        if (refusal := self._receipt_refusal(record)) is not None:
            raise refusal
        document, code = agent.receipt_document(
            str(directory / "queue"), message_id,
            pending_expiry_seconds=self._pending_expiry(), context="archived",
        )
        document["agent"] = record.name
        document["archived"] = True
        if document.get("recipient_agent") is None:
            document["recipient_agent"] = record.name
        if document.get("recipient_token") is None:
            document["recipient_token"] = agent.token_marker(record.token)
        if document.get("pane") is None and record.pane_id:
            document["pane"] = record.pane_id
            document["pane_source"] = "archived agent record"
        # A held copy keeps the order it waited on, in archived
        # words the reader rendered for this context, since the
        # gate's own string offered a cancel and a recheck against
        # an agent that no longer exists. The
        # same goes for every other live promise the queue reader
        # made -- a drain typing an in-flight copy now, a cancel or
        # a same-id recheck against an agent that no longer exists,
        # and a deadline no drain will enforce -- so each state that
        # carried one gets archived words, in the Rust edition's
        # spelling whole.
        if "deadline" in document:
            document["deadline"] = None
        state = document.get("state")
        if state == "pending":
            document["resend"] = (
                "yes, if still wanted: the recipient was archived and this copy "
                "was never typed by a live drain"
            )
        elif state == "held":
            document["resend"] = (
                "yes, if still wanted: the recipient was archived while a "
                "delivery order held this copy, so no live drain will settle "
                "that order or type it"
            )
        elif state == "inflight":
            document["resend"] = (
                "not yet: the recipient was archived while this copy was in "
                "flight, so no live drain will settle it and whether it typed "
                "is unknown; inspect the archived record before sending it again"
            )
        elif state == "failed":
            document["resend"] = {
                "yes": ("no: it reached the target pane before the recipient was "
                        "archived, so sending it again would duplicate it"),
                "no": ("yes, if still wanted, to a live agent: it never reached "
                       "the target pane, and the recipient was archived, so "
                       "there's no queue left to cancel or recheck against"),
                "unproven": ("not yet: whether it reached the target pane is "
                             "unproven, and the recipient was archived, so no "
                             "cancel or same-id recheck can run against it; "
                             "inspect the archived record before sending it again"),
            }.get(str(document.get("reached_pane")), (
                "not yet: this filing records no reach verdict, and the "
                "recipient was archived, so no cancel or same-id recheck can "
                "run against it; inspect the archived record before sending "
                "it again"))
        elif state == "cancelled":
            document["resend"] = (
                "yes, if still wanted, to a live agent: the recipient was "
                "archived and this copy was set aside untyped"
            )
        return document, code

    def move_to_project_workspace(self, name: str) -> dict[str, object]:
        """Move one owned interactive pane to the configured project workspace.

        A cross-workspace Herdr move changes the public pane id. If that move
        completed before the registry write, a repeat invocation recovers the
        new identity through the globally unique managed agent name.
        """
        with self._lock(name):
            record = self._load(name)
            # The pane moves and the queue rebinds before the record
            # saves, so the pin refuses before either.
            self._refuse_pinned_record("move", record)
            if (record.adapter != "herdr" or record.lifecycle != "running"
                    or record.mode != "interactive" or record.backend != "herdr"):
                raise AgentDeliveryError(
                    "move supports only a running agentctl-owned native Herdr agent"
                )
            expected_workspace = self._project_workspace()
            if expected_workspace is None:
                pending_destination = self._pending_move_destination(record)
                if pending_destination is None:
                    raise AgentDeliveryError(
                        "move requires a workspace field in .agentctl/profiles.json "
                        "or a durable pending move"
                    )
                destination = pending_destination
                expected_workspace = self.client.workspace_label(destination)
            else:
                resolved_destination = self.client.workspace_id_for_label(expected_workspace)
                if resolved_destination is None:
                    raise AgentDeliveryError(
                        f"configured project workspace {expected_workspace!r} does not exist"
                    )
                destination = resolved_destination
                if self.client.workspace_label(destination) != expected_workspace:
                    raise AgentDeliveryError(
                        "configured project workspace changed during resolution"
                    )
            if record.pane_id is None:
                raise AgentDeliveryError(f"agent {name!r} has no confirmed pane")
            recorded_pane = record.pane_id
            previous_target = record.target()
            named_pane = self.client.agent_pane(name)
            if named_pane != recorded_pane:
                self._require_move_intent(record, destination)
                if any(pane.pane_id == recorded_pane for pane in self.client.panes()):
                    raise AgentDeliveryError(
                        f"refusing to recover move of {name!r}: both recorded and named panes are live"
                    )
                target = agent.Target(
                    pane_id=named_pane,
                    session_agent=record.session_agent,
                    session_value=record.session_value,
                    expected_agent=record.harness,
                    expected_workspace=expected_workspace,
                    expected_cwd=record.cwd,
                )
                binding_target = replace(record.target(), pane_id=named_pane)
                def recover() -> tuple[agent.Target, object]:
                    with self._pane_lock(named_pane):
                        if self.client.agent_pane(name) != named_pane:
                            raise AgentDeliveryError(
                                f"refusing to recover move of {name!r}: managed name changed panes"
                            )
                        if any(pane.pane_id == recorded_pane for pane in self.client.panes()):
                            raise AgentDeliveryError(
                                f"refusing to recover move of {name!r}: both recorded and named panes are live"
                            )
                        info = agent.resolve_target(self.client, target)
                        presentations = [
                            pane for pane in self.client.panes(destination)
                            if pane.pane_id == info.pane_id
                        ]
                        if len(presentations) != 1:
                            raise AgentDeliveryError(
                                f"refusing to recover move of {name!r}: expected one "
                                f"destination presentation, found {len(presentations)}"
                            )
                        presentation = presentations[0]
                        if sum(
                            pane.tab_id == presentation.tab_id
                            for pane in self.client.panes(destination)
                        ) != 1:
                            raise AgentDeliveryError(
                                f"refusing to recover move of {name!r}: its tab contains another pane"
                            )
                        return binding_target, (info, presentation)

                recovered = agent.rebind_queue_after(
                    self._queue(name), previous_target, recover,
                    already_replacement=binding_target,
                    allow_legacy_workspace_binding=True,
                )
                assert isinstance(recovered, tuple)
                info, presentation = recovered
                record.workspace_id = destination
                record.tab_id = presentation.tab_id
                record.pane_id = info.pane_id
                self._repin_moved_terminal(record)
                self._save(record)
                self._clear_move_intent(name)
                result = self._status_record(record)
                result.update({
                    "moved": True,
                    "recovered": True,
                    "previous_pane_id": recorded_pane,
                })
                return result

            def perform() -> tuple[agent.Target, object]:
                with self._pane_lock(recorded_pane):
                    client = cast(HerdrClient, _WorkspaceClient(self.client, record))
                    source_info = agent.resolve_target(client, previous_target)
                    if self.client.agent_pane(name) != source_info.pane_id:
                        raise AgentDeliveryError(
                            f"refusing to move {name!r}: managed agent name changed panes"
                        )
                    presentations = [
                        pane for pane in self.client.panes(source_info.workspace_id)
                        if pane.pane_id == source_info.pane_id
                    ]
                    if len(presentations) != 1:
                        raise AgentDeliveryError(
                            f"refusing to move {name!r}: expected one source "
                            f"presentation, found {len(presentations)}"
                        )
                    source = presentations[0]
                    if (source.tab_id != record.tab_id
                            or source.workspace_id != record.workspace_id):
                        raise AgentDeliveryError(
                            f"refusing to move {name!r}: recorded tab or workspace "
                            "identity changed"
                        )
                    if sum(
                        pane.tab_id == source.tab_id
                        for pane in self.client.panes(source.workspace_id)
                    ) != 1:
                        raise AgentDeliveryError(
                            f"refusing to move {name!r}: its tab contains another pane"
                        )
                    if source.workspace_id == destination:
                        target = agent.Target(
                            pane_id=source.pane_id,
                            session_agent=record.session_agent,
                            session_value=record.session_value,
                            expected_agent=record.harness,
                            expected_workspace=expected_workspace,
                            expected_cwd=record.cwd,
                        )
                        return replace(target, expected_workspace=None), (False, None)
                    self._write_move_intent(record, destination)
                    try:
                        moved = self.client.move_pane_to_new_tab(
                            source.pane_id,
                            workspace_id=destination,
                            tab_label=name,
                        )
                    except HerdrRunError:
                        try:
                            unchanged = self._source_unchanged_after_failed_move(record)
                        except HerdrRunError:
                            unchanged = False
                        if unchanged:
                            self._clear_move_intent(name)
                        raise
                    if self.client.agent_pane(name) != moved.pane_id:
                        raise AgentDeliveryError(
                            f"move of {name!r} completed but the managed name did not "
                            "follow it; rerun move only after inspecting Herdr"
                        )
                    target = agent.Target(
                        pane_id=moved.pane_id,
                        session_agent=record.session_agent,
                        session_value=record.session_value,
                        expected_agent=record.harness,
                        expected_workspace=expected_workspace,
                        expected_cwd=record.cwd,
                    )
                    info = agent.resolve_target(self.client, target)
                    final_presentations = [
                        pane for pane in self.client.panes(destination)
                        if pane.pane_id == info.pane_id
                    ]
                    if (len(final_presentations) != 1
                            or final_presentations[0].tab_id != moved.tab_id
                            or final_presentations[0].workspace_id != moved.workspace_id):
                        raise AgentDeliveryError(
                            f"move of {name!r} completed but final presentation "
                            "verification failed; rerun move to recover"
                        )
                    return replace(target, expected_workspace=None), (True, moved)

            outcome = agent.rebind_queue_after(
                self._queue(name), previous_target, perform,
                allow_legacy_workspace_binding=True,
            )
            assert isinstance(outcome, tuple)
            did_move, moved = outcome
            if not did_move:
                self._clear_move_intent(name)
                result = self._status_record(record)
                result.update({"moved": False, "recovered": False})
                return result
            assert moved is not None
            record.workspace_id = moved.workspace_id
            record.tab_id = moved.tab_id
            record.pane_id = moved.pane_id
            self._repin_moved_terminal(record)
            self._save(record)
            self._clear_move_intent(name)
            result = self._status_record(record)
            result.update({
                "moved": True,
                "recovered": False,
                "previous_pane_id": recorded_pane,
            })
            return result

    def _launch_env_keys(self, record: AgentRecord) -> list[str]:
        """Names only, never values: the effective launch environment keys a relaunch
        of ``record`` would apply (#1412 revive-profile-env)."""
        keys = set(record.environment_names)
        if record.harness == "muse" and record.reasoning_effort == "ultra":
            keys.add("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT")
        try:
            launch_env = self._project_launch_env()
        except (AgentDeliveryError, HerdrUnavailable):
            launch_env = None
        if launch_env is not None:
            if launch_env.env_file is not None:
                keys.add("BASH_ENV")
            if launch_env.path_prepend:
                keys.add("PATH")
        return sorted(keys)

    def _queued_archived_undelivered(self, name: str) -> int:
        """Queued items a revive archived undelivered (#1413): set aside in ``cancelled/``
        with their reason, or quarantined in ``failed/`` with an ``archived by revive`` sidecar."""
        queue = Path(self._queue(name))
        count = 0
        cancelled = queue / "cancelled"
        if cancelled.is_dir():
            count += sum(1 for _ in cancelled.glob("*.json"))
        failed = queue / "failed"
        if failed.is_dir():
            for sidecar in failed.glob("*.json.error"):
                try:
                    if "archived by revive" in sidecar.read_text(encoding="utf-8"):
                        count += 1
                except (OSError, ValueError):
                    # The carry copies a sidecar as its exact bytes,
                    # so one that isn't UTF-8 can stand here now;
                    # Rust's counter doesn't count what it can't
                    # decode, and a status row isn't worth crashing
                    # for a file nobody was meant to read.
                    continue
        return count

    def _children_count(self, name: str) -> int:
        """Direct children of `name` in this registry (#1904): its
        role-effective direct children, every lifecycle included,
        from the ordering documents, so a corrupt record counts for
        nobody and a lane under a nominal manager counts where the
        walk landed it. Best-effort: a malformed departure marker
        doesn't fail a listing, and an unreadable designation means
        a tree with no root rather than counts of zero."""
        documents = self._ordering_documents()
        if name not in documents:
            return 0
        tree = self._effective_tree(documents, self._designated_name(documents))
        return sum(1 for child, parent in tree.parents.items()
                   if parent == name and child != name)

    def _children_counts(self) -> dict[str, int]:
        """Every readable agent's direct-children count from one
        registry pass and one tree derivation (#2573
        agentctl-list-fast): `_children_count` per agent re-read
        every record per agent, which made `list` quadratic."""
        documents = self._ordering_documents()
        tree = self._effective_tree(documents, self._designated_name(documents))
        counts = {name: 0 for name in documents}
        for child, parent in tree.parents.items():
            if parent is not None and parent != child:
                counts[parent] += 1
        return counts

    # The owner ordering policy (#2950 agentctl-tab-ordering-policy),
    # mirrored from the Rust edition's tab_order key so both editions
    # list agents in the same order: lead (designated coordinator and
    # liaison seats), coordinators by transitive report count
    # descending, thread-pinned workers, then workers; ties by name
    # ascending. Computed per pass, never stored.

    @staticmethod
    def _record_field(document: dict[str, object], key: str) -> object:
        """A control field (`managed_by`, `former_tokens`, `role`) from
        where its record kind keeps it, as the Rust edition reads it:
        a nested row's extensions only (a top-level copy, malformed or
        not, neither counts nor shadows the extensions value), a flat
        record's top level only (an `extensions` copy counts for
        nobody)."""
        if document.get("schema") in _NESTED_SESSION_SCHEMAS:
            extensions = document.get("extensions")
            return extensions.get(key) if isinstance(extensions, dict) else None
        return document.get(key)

    @staticmethod
    def _path_components(value: str) -> tuple[str, ...]:
        """`value`'s path components under the Rust edition's `Path`
        equality: repeated separators and interior `.` components are
        normalised away (a leading `./` keeps its `.`), while `..`
        components and symlinks are never resolved, so a differently
        spelled path to the same directory compares unequal."""
        components: list[str] = []
        if value.startswith("/"):
            components.append("/")
        for part in value.split("/"):
            if not part:
                continue
            if part == ".":
                if not components:
                    components.append(part)
                continue
            components.append(part)
        return tuple(components)

    @staticmethod
    def _realpath_or_spelled(value: str | Path) -> str:
        """`os.path.realpath(value)`, or the spelled path when it
        cannot be computed (an embedded NUL byte raises `ValueError`):
        the Rust edition's canonicalise-or-spelled fallback."""
        try:
            return os.path.realpath(value)
        except (OSError, ValueError):
            return str(value)

    def _ordering_documents(self) -> dict[str, dict[str, object]]:
        """Readable registry records by name, as documents: the Rust
        edition's `readable_records` mirror, through the same scan
        the cap reads. The ordinary loader refuses cloud, tmux, and
        wrapper records this edition can't drive, and a listing
        that skipped them would count a cloud lane in its own cap
        while hanging it under nobody; a corrupt record still
        orders and counts for nobody."""
        documents, _corrupt = self._coordination_documents()
        return documents

    @staticmethod
    def _record_tokens(document: dict[str, object]) -> set[str]:
        """The tokens a record answers to: its own token and its
        former tokens, strings only as the Rust edition reads them."""
        token = document.get("token")
        tokens = {token} if isinstance(token, str) and token else set()
        former = ManagedAgents._record_field(document, "former_tokens")
        if isinstance(former, list):
            tokens.update(
                former_token for former_token in former
                if isinstance(former_token, str))
        return tokens

    @classmethod
    def _managed_by_edge(
            cls, document: dict[str, object]) -> tuple[str, str, str] | None:
        """The well-formed `managed_by` edge as (agent, registry,
        token), else None, by `_decode_edge`."""
        edge = _decode_edge(cls._record_field(document, "managed_by"))
        return (edge.agent, edge.registry, edge.token) if edge is not None else None

    def _order_parents(
            self, documents: dict[str, dict[str, object]]) -> dict[str, str]:
        """Child -> resolved parent in the live managed_by tree, resolved
        by name and token as the Rust control tree resolves edges. An
        edge that is not well-formed reads as absent, as the Rust
        edition's edge decode reads it: `agent`, `registry`, `token`
        and `proof` must all be strings, the named agent must be a
        valid agent name, and the token must be nonempty — a
        proof-less edge, an invalid named agent, or a numeric token
        resolves to no parent, with no token fallback. The edge's
        registry must name this registry under the Rust edition's
        component-wise `Path` equality against its canonical path
        ([`_path_components`]): a symlink, `..`, or relative spelling
        of the same directory resolves to no parent, and a registry
        string carrying a NUL byte is simply unequal, never a crash."""
        registry = self._realpath_or_spelled(self.registry)
        registry_components = self._path_components(registry)
        parents: dict[str, str] = {}
        for name, document in documents.items():
            edge = self._managed_by_edge(document)
            if edge is None:
                continue
            named, edge_registry, token = edge
            if self._path_components(edge_registry) != registry_components:
                continue
            parent: str | None
            if named in documents \
                    and token in self._record_tokens(documents[named]):
                parent = named
            else:
                parent = next(
                    (other for other, target in documents.items()
                     if token in self._record_tokens(target)), None)
            if parent is not None and parent != name:
                parents[name] = parent
        return parents

    @staticmethod
    def _report_counts(
            parents: dict[str, str]) -> dict[str, tuple[int, int]]:
        """(direct, transitive) report counts per agent; cycle-safe."""
        children: dict[str, list[str]] = {}
        for child, parent in parents.items():
            children.setdefault(child, [])
            if child != parent:
                children.setdefault(parent, []).append(child)
        counts: dict[str, tuple[int, int]] = {}
        for name, direct in children.items():
            seen: set[str] = set()
            stack = list(direct)
            while stack:
                next_name = stack.pop()
                if next_name not in seen:
                    seen.add(next_name)
                    stack.extend(children.get(next_name, ()))
            seen.discard(name)
            counts[name] = (len(direct), len(seen))
        return counts

    def _designated_name(
            self, documents: dict[str, dict[str, object]]) -> str | None:
        """The designated coordinator's current name, resolved by token
        so a rename or revive keeps it. The designation must pass the
        Rust edition's `read_designation`: a private file carrying
        schema `agentctl-coordinator/v1`, a valid agent name (a
        reserved registry name is no agent name), a token string, a
        finite numeric `set_at`, and a well-formed `set_by` edge
        when present; anything else designates nobody."""
        try:
            designation = agent._read_queue_json(
                str(self.registry / "coordinator.json"),
                "coordinator designation", require_private=True)
        except Exception:
            return None
        if not isinstance(designation, dict) \
                or designation.get("schema") != "agentctl-coordinator/v1":
            return None
        name, token = designation.get("name"), designation.get("token")
        set_at = designation.get("set_at")
        try:
            set_at_finite = isinstance(set_at, (int, float)) \
                and not isinstance(set_at, bool) \
                and math.isfinite(float(set_at))
        except OverflowError:
            # An integer beyond the f64 range: the Rust edition's
            # designation parse rejects it as out of range.
            set_at_finite = False
        if not isinstance(name, str) or not registry_layout.is_agent_name(name) \
                or not isinstance(token, str) \
                or not set_at_finite:
            return None
        set_by = designation.get("set_by")
        if set_by is not None and (
                not isinstance(set_by, dict)
                or any(not isinstance(set_by.get(key), str)
                       for key in ("agent", "registry", "token", "proof"))):
            return None
        if not token:
            return None
        if name in documents and token in self._record_tokens(documents[name]):
            return name
        return next(
            (other for other, target in documents.items()
             if token in self._record_tokens(target)), None)

    def _profile_roles(self) -> dict[str, str]:
        """Each launch profile's role in the registry's profiles.json."""
        try:
            document = json.loads(
                (self.registry / "profiles.json").read_text(encoding="utf-8"))
        except Exception:
            return {}
        profiles = document.get("profiles") if isinstance(document, dict) else None
        if not isinstance(profiles, dict):
            return {}
        return {
            str(name): str(profile["role"])
            for name, profile in profiles.items()
            if isinstance(profile, dict) and isinstance(profile.get("role"), str)
        }

    @staticmethod
    def _bridge_index_directory() -> Path | None:
        """The chat-bridge index directory, as the Rust lookup resolves
        it: a derived index needs an absolute base, so an empty or
        relative HOME is no home (#3049)."""
        value = os.environ.get("AGENTCTL_CHAT_BRIDGE_INDEX")
        if value is not None:
            return None if value in ("off", "") else Path(value)
        xdg = os.environ.get("XDG_STATE_HOME")
        home = os.environ.get("HOME")
        if xdg and Path(xdg).is_absolute():
            state = Path(xdg)
        elif home and Path(home).is_absolute():
            state = Path(home) / ".local" / "state"
        else:
            return None
        return state / "agentctl" / "chat-bridges"

    @staticmethod
    def _bridge_config_agent(document: object) -> str | None:
        """The target agent of a `bridge.json` document, when the
        document passes the Rust edition's `BridgeState::inspect`
        configuration validation (`BridgeConfiguration::validate`
        and its subscription request); `None` for anything the Rust
        edition rejects."""
        import unicodedata

        def is_u64(value: object) -> bool:
            return isinstance(value, int) and not isinstance(value, bool) \
                and 0 <= value <= 2**64 - 1

        def byte_len(value: str) -> int:
            return len(value.encode("utf-8"))

        def valid_slug(value: object, maximum: int) -> bool:
            if not isinstance(value, str):
                return False
            raw = value.encode("utf-8")
            return 1 <= len(raw) <= maximum \
                and 0x61 <= raw[0] <= 0x7A \
                and all(0x61 <= byte <= 0x7A or 0x30 <= byte <= 0x39
                        or byte == 0x2D for byte in raw)

        def valid_single_line(value: object, maximum: int) -> bool:
            if not isinstance(value, str) or not value.strip() \
                    or byte_len(value) > maximum \
                    or any(char in value for char in "\n\r\0"):
                return False
            return not any(
                (char < " " and char not in "\t\n\r")
                or "\x7f" <= char <= "\x9f" for char in value)

        def valid_env_name(value: object) -> bool:
            return isinstance(value, str) and _ENVIRONMENT_NAME.fullmatch(value) is not None

        def reaction(value: object, present: bool) -> tuple[str, str] | None:
            """(kind, emoji): kind `inherit`, `disabled` or `emoji`;
            None rejects."""
            if not present:
                return ("inherit", "")
            if value is None or value is False or value == "":
                return ("disabled", "")
            return ("emoji", value) if isinstance(value, str) else None

        if not isinstance(document, dict) \
                or not is_u64(document.get("version")) \
                or document.get("version") != 1:
            return None
        config = document.get("config")
        if not isinstance(config, dict):
            return None
        if not valid_slug(config.get("subscription_plugin"), 128) \
                or not valid_slug(config.get("agent_name"), 32) \
                or not valid_single_line(config.get("agent_label"), 400):
            return None
        environment = config.get("subscription_environment", [])
        if not isinstance(environment, list) or len(environment) > 64 \
                or any(not valid_env_name(name) or byte_len(name) > 128
                       for name in environment) \
                or len(set(environment)) != len(environment):
            return None
        max_grant = config.get("max_grant_seconds", 30 * 24 * 60 * 60)
        if not is_u64(max_grant) or not 1 <= max_grant <= (2**64 - 1) // 1000:
            return None
        channels = config.get("channel_ids")
        senders = config.get("allowed_senders")
        if not isinstance(channels, list) or not isinstance(senders, list) \
                or any(not isinstance(item, str) for item in channels) \
                or any(not isinstance(item, str) for item in senders) \
                or not 1 <= len(channels) <= 32 \
                or not 1 <= len(senders) <= 256 \
                or len(set(channels)) != len(channels) \
                or len(set(senders)) != len(senders) \
                or any(not 1 <= byte_len(item) <= 2048 for item in channels) \
                or any(not 1 <= byte_len(item) <= 256 for item in senders):
            return None
        outbound = config.get("outbound_enabled", True)
        if not isinstance(outbound, bool):
            return None
        reactions = {}
        for key in ("ack_reaction", "receipt_reaction", "reject_reaction"):
            setting = reaction(config.get(key), key in config)
            if setting is None:
                return None
            if setting[0] == "emoji" and not valid_single_line(setting[1], 64):
                return None
            reactions[key] = setting[0]
        if not outbound and (reactions["ack_reaction"] != "disabled"
                             or reactions["receipt_reaction"] == "emoji"
                             or reactions["reject_reaction"] == "emoji"
                             or config.get("outbound_command") is not None):
            return None
        command = config.get("outbound_command")
        if command is not None:
            if not isinstance(command, dict) \
                    or not isinstance(command.get("executable"), str) \
                    or not Path(command["executable"]).is_absolute():
                return None
            arguments = command.get("arguments", [])
            cmd_environment = command.get("environment", [])
            timeout = command.get("timeout_millis", 5000)
            grace = command.get("shutdown_grace_millis", 1000)
            if not isinstance(arguments, list) or len(arguments) > 128 \
                    or any(not isinstance(item, str) or not item or "\0" in item
                           for item in arguments) \
                    or not isinstance(cmd_environment, list) \
                    or len(cmd_environment) > 64 \
                    or any(not valid_env_name(item) for item in cmd_environment) \
                    or len(set(cmd_environment)) != len(cmd_environment) \
                    or not is_u64(timeout) or not 1 <= timeout <= 30_000 \
                    or not is_u64(grace) or grace > 30_000:
                return None
        labels = config.get("labels")
        if labels is not None:
            if not isinstance(labels, dict):
                return None
            label_senders = labels.get("senders", {})
            label_channels = labels.get("channels", {})
            if not isinstance(label_senders, dict) \
                    or not isinstance(label_channels, dict):
                return None
            for label in label_senders.values():
                if not isinstance(label, str) or byte_len(label) > 64 \
                        or any(unicodedata.category(char) == "Cc" for char in label) \
                        or not label or " via " in label \
                        or any(not word or any(char.isspace() or char in "·]"
                                               for char in word)
                               for word in label.split(" ")):
                    return None
            for label in label_channels.values():
                if not isinstance(label, str) or not label.strip() \
                        or label.strip() != label or byte_len(label) > 64 \
                        or any(unicodedata.category(char) == "Cc" or char in "·]"
                               for char in label):
                    return None
        windows = config.get("reply_windows")
        if windows is not None:
            if not isinstance(windows, dict):
                return None
            for key in ("answered_quiet_seconds", "unanswered_max_age_seconds",
                        "pressure_unanswered_age_seconds"):
                value = windows.get(key)
                if value is not None and (
                        not is_u64(value) or not 60 <= value <= 366 * 24 * 60 * 60):
                    return None
            high = windows.get("high_water_percent", 90)
            low = windows.get("low_water_percent", 80)
            if high is None:
                high = 90
            if low is None:
                low = 80
            if not is_u64(high) or not is_u64(low) \
                    or not 1 <= high <= 100 or low >= high:
                return None

        def workspace_origin(url: object) -> bool:
            if not isinstance(url, str):
                return False
            rest = url.strip()
            if not rest.startswith("https://"):
                return False
            authority = re.split(r"[/?#]", rest[len("https://"):], maxsplit=1)[0]
            if not authority or byte_len(authority) > 253 \
                    or any(char.isspace() or unicodedata.category(char) == "Cc"
                           or char == "@" for char in authority):
                return False
            if ":" in authority:
                host, _sep, port = authority.rpartition(":")
                if not host or not port or not port.isascii() or not port.isdigit():
                    return False
            return True

        workspace_url = config.get("slack_workspace_url")
        if workspace_url is not None and not workspace_origin(workspace_url):
            return None
        template = config.get("issue_url_template")
        if template is not None and (
                not isinstance(template, str) or byte_len(template) > 512
                or not workspace_origin(template)
                or template.count("{n}") != 1
                or any(char.isspace() or unicodedata.category(char) == "Cc"
                       for char in template)
                or "{" in template.replace("{n}", "")
                or "}" in template.replace("{n}", "")):
            return None
        if config.get("delivery_latency_reaction") is not None \
                and not isinstance(config.get("delivery_latency_reaction"), bool):
            return None
        for key in ("delivery_latency_test_override", "long_markdown_route"):
            if not isinstance(config.get(key, False), bool):
                return None
        slack_format = config.get("slack_format")
        if slack_format is not None and slack_format not in ("markdown", "converted"):
            return None
        by_channel = config.get("slack_format_by_channel", {})
        if not isinstance(by_channel, dict) or any(
                value not in ("markdown", "converted")
                for value in by_channel.values()):
            return None
        alias_range = config.get("reply_alias_range")
        if alias_range is not None and (
                not isinstance(alias_range, dict)
                or not is_u64(alias_range.get("first"))
                or not is_u64(alias_range.get("last"))
                or not 1 <= alias_range["first"] <= alias_range["last"]):
            return None
        backend = config.get("backend_configuration")
        backend_data: dict[str, object] = {}
        if backend is not None:
            if not isinstance(backend, dict) \
                    or not isinstance(backend.get("schema"), str) \
                    or not isinstance(backend.get("data"), dict):
                return None
            schema = backend["schema"]
            segments = schema.split(".")
            if byte_len(schema) > 128 or len(segments) < 2 or any(
                    not valid_slug(segment, 128) for segment in segments):
                return None
            backend_data = backend["data"]
            nodes = len(backend_data)
            pending = [(value, 1) for value in backend_data.values()]
            valid_backend = nodes <= 64 * 1024
            while valid_backend and pending:
                value, depth = pending.pop()
                if depth > 64:
                    valid_backend = False
                elif isinstance(value, list):
                    nodes += len(value)
                    valid_backend = nodes <= 64 * 1024
                    pending.extend((item, depth + 1) for item in value)
                elif isinstance(value, dict):
                    nodes += len(value)
                    valid_backend = nodes <= 64 * 1024
                    pending.extend((item, depth + 1) for item in value.values())
            if not valid_backend:
                return None
            encoded = len(json.dumps(
                backend_data, separators=(",", ":"), ensure_ascii=False,
            ).encode("utf-8"))
            if 21 + byte_len(schema) + encoded > 64 * 1024:
                return None
        relays = config.get("relay_channels", [])
        if not isinstance(relays, list):
            return None
        team_by_sender: dict[str, str] = {}
        relay_senders: set[str] = set()
        for entry in relays:
            if not isinstance(entry, dict) \
                    or not valid_single_line(entry.get("channel"), 400) \
                    or entry.get("channel") not in channels:
                return None
            peers = entry.get("peer_senders", {})
            relay_command = entry.get("command")
            if not isinstance(peers, dict) or not peers \
                    or not isinstance(relay_command, list) or not relay_command \
                    or any(not isinstance(word, str) or not word
                           for word in relay_command):
                return None
            for sender, team in peers.items():
                if not valid_single_line(sender, 400) \
                        or not valid_single_line(team, 400) \
                        or sender in senders \
                        or not 1 <= byte_len(sender) <= 256:
                    return None
                if team_by_sender.setdefault(sender, cast(str, team)) != team:
                    return None
                relay_senders.add(sender)
        if len(relay_senders) > 256:
            return None
        # The system class (#3454), as the Rust edition judges it: one
        # bot per subscribed channel, never an owner, a relay peer, or
        # a speaker in a relay channel, and only with outbound on.
        systems = config.get("system_senders", [])
        if not isinstance(systems, list) or (systems and not outbound):
            return None
        relay_channel_ids = {entry.get("channel") for entry in relays}
        system_channels: set[str] = set()
        for entry in systems:
            if not isinstance(entry, dict):
                return None
            channel = entry.get("channel")
            sender = entry.get("sender")
            cap = entry.get("daily_request_cap", 16)
            if not valid_single_line(channel, 400) or channel not in channels \
                    or channel in system_channels or channel in relay_channel_ids \
                    or not valid_single_line(sender, 400) \
                    or not 1 <= byte_len(cast(str, sender)) <= 256 \
                    or sender in senders or sender in relay_senders \
                    or not is_u64(cap) or not 1 <= cap <= 32:
                return None
            system_channels.add(cast(str, channel))
        if relays and backend is not None and "relay_channels" not in backend_data:
            return None
        backend_relays = backend_data.get("relay_channels")
        if isinstance(backend_relays, list):
            for item in backend_relays:
                channel = item.get("channel") if isinstance(item, dict) else None
                bridge_peers = {
                    sender for entry in relays if entry.get("channel") == channel
                    for sender in entry.get("peer_senders", {})}
                listed = item.get("peer_senders") if isinstance(item, dict) else None
                backend_peers = {
                    peer for peer in listed if isinstance(peer, str)
                } if isinstance(listed, list) else set()
                if bridge_peers != backend_peers:
                    return None
        return cast(str, config["agent_name"])

    def _bridge_agent(self, state_dir: Path) -> str | None:
        """One bridge state's target agent under the Rust edition's
        `BridgeState::inspect`: private state, request and reply
        directories (and the optional private directories when
        present), then a private bounded `bridge.json` passing
        configuration validation."""
        try:
            for directory in (state_dir, state_dir / "requests",
                              state_dir / "replies"):
                agent._validate_private_directory(str(directory), "chat state directory")
            for name in ("commit-receipts", "tombstones", "retirements",
                         "retirement-receipts", "receipt-reactions",
                         "definition-requests"):
                directory = state_dir / name
                if os.path.lexists(directory):
                    agent._validate_private_directory(
                        str(directory), "chat state directory")
            document = agent._read_queue_json(
                str(state_dir / "bridge.json"), "bridge configuration",
                require_private=True, max_artifact_bytes=1 << 20)
        except Exception:
            return None
        return self._bridge_config_agent(document)

    @staticmethod
    def _bridge_path_key(path: Path) -> tuple[str, int, int, str]:
        """Physical identity, as the Rust lookup's: a present path is
        its (device, inode), so bind-mount and link spellings are one
        thing; an absent path is its longest present ancestor and the
        rest below it, after links resolve lexically (#3049)."""
        try:
            found = os.stat(path)
            return ("present", found.st_dev, found.st_ino, "")
        except (OSError, ValueError):
            pass
        try:
            resolved = Path(os.path.realpath(path))
        except (OSError, ValueError):
            resolved = path
        try:
            found = os.stat(resolved)
            return ("present", found.st_dev, found.st_ino, "")
        except (OSError, ValueError):
            pass
        for ancestor in resolved.parents:
            try:
                found = os.stat(ancestor)
            except (OSError, ValueError):
                continue
            return ("absent", found.st_dev, found.st_ino,
                    str(resolved.relative_to(ancestor)))
        return ("absent", -1, -1, str(resolved))

    @staticmethod
    def _bridge_listed_names(
            directory: Path, private: bool,
            attribution: tuple[Path, ...] | None,
            unchecked: list[tuple[Path, tuple[Path, ...] | None]],
    ) -> list[str] | None:
        """Sorted names in one evidence directory. Absence is empty; a
        link, file, damaged or unreadable directory is one unchecked
        path, and private also requires this user's own directory."""
        try:
            found = os.lstat(directory)
        except FileNotFoundError:
            return []
        except (OSError, ValueError):
            unchecked.append((directory, attribution))
            return None
        if not stat.S_ISDIR(found.st_mode) or (private and (
                found.st_uid != os.geteuid() or found.st_mode & 0o077)):
            unchecked.append((directory, attribution))
            return None
        names: list[str] = []
        try:
            with os.scandir(directory) as listing:
                while True:
                    try:
                        entry = next(listing)
                    except StopIteration:
                        break
                    except OSError:
                        unchecked.append((directory, attribution))
                        break
                    names.append(entry.name)
        except (OSError, ValueError):
            unchecked.append((directory, attribution))
            return None
        return sorted(names, key=os.fsencode)

    @staticmethod
    def _bridge_index_entry(path: Path) -> tuple[Path, Path] | None:
        """One proved index entry, as (state, registry): this user's
        private regular file whole at most the bound, strict JSON as
        the Rust edition's serde reads it with no duplicate key at any
        depth, this schema, absolute paths with no NUL, and a u64
        time."""
        try:
            descriptor = os.open(
                path, os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
            try:
                before = os.fstat(descriptor)
                if not stat.S_ISREG(before.st_mode) \
                        or before.st_uid != os.geteuid() \
                        or before.st_mode & 0o077 \
                        or before.st_size > 16 * 1024:
                    return None
                chunks: list[bytes] = []
                while chunk := os.read(descriptor, 16 * 1024 + 1):
                    chunks.append(chunk)
                    if sum(len(part) for part in chunks) > 16 * 1024:
                        return None
                after = os.fstat(descriptor)
            finally:
                os.close(descriptor)
            raw = b"".join(chunks)
            if len(raw) != before.st_size or after.st_size != before.st_size \
                    or (after.st_dev, after.st_ino) != (before.st_dev, before.st_ino):
                return None

            def strict(pairs: list[tuple[str, object]]) -> dict[str, object]:
                if len({key for key, _ in pairs}) != len(pairs):
                    raise ValueError("duplicate key")
                return dict(pairs)

            entry = _serde_json(raw.decode("utf-8"), object_pairs_hook=strict)
        except Exception:
            return None
        if not isinstance(entry, dict) \
                or entry.get("schema") != "agentctl-chat-bridge-index/v1":
            return None
        state, registry = entry.get("state"), entry.get("registry")
        updated = entry.get("updated_at_millis")
        if not isinstance(state, str) or not isinstance(registry, str) \
                or not isinstance(updated, int) or isinstance(updated, bool) \
                or not 0 <= updated <= 2**64 - 1 \
                or any(not Path(value).is_absolute() or "\0" in value
                       for value in (state, registry)):
            return None
        return (Path(state), Path(registry))

    def _bridge_candidates(self) -> list[tuple[Path, str]]:
        return self._bridge_discovery()[0]

    def _bridge_discovery(self) -> tuple[list[tuple[Path, str]], list[Path]]:
        candidates, unchecked, _journaled = self._bridge_discovery_evidence()
        return candidates, unchecked

    def _bridge_discovery_evidence(
        self,
    ) -> tuple[list[tuple[Path, str]], list[Path], list[tuple[Path, str, str, bool]]]:
        """Discovered bridges serving this registry, as (state
        directory, target agent), with the evidence discovery could
        not check for it, exactly as the Rust lookup (#2818, #3049):
        absence is empty, but a sealed, linked, file or crowded
        bridges/ or index, a corrupt, public, linked, pipe or
        oversize entry, a gone or unreadable state and one physical
        state claimed for two registries are unchecked, never empty
        and never raised. A claimed deregistration journal is
        unchecked too, a valid complete one included (#3085).
        Names sort before either 256 cap, every
        bridges/ entry is evidence, index temporary names are noise,
        and an unattributable entry is every registry's. Only bridges
        whose registry is this one by physical identity count, so a
        foreign bridge cannot mark or pin a same-named agent."""
        claims: list[tuple[Path, Path]] = []
        evidence: list[tuple[Path, tuple[Path, ...] | None]] = []
        journaled: list[tuple[Path, tuple[Path, ...], str, str]] = []
        bridges = self.registry / "bridges"
        names = self._bridge_listed_names(
            bridges, False, (self.registry,), evidence)
        if names is not None:
            if len(names) > 256:
                evidence.append((bridges, (self.registry,)))
            claims.extend((bridges / name, self.registry) for name in names[:256])
        index = self._bridge_index_directory()
        if index is not None:
            listed = self._bridge_listed_names(index, True, None, evidence)
            if listed is not None:
                listed = [name for name in listed if name.endswith(".json")]
                if len(listed) > 256:
                    evidence.append((index, None))
                for name in listed[:256]:
                    claim = self._bridge_index_entry(index / name)
                    if claim is None:
                        evidence.append((index / name, None))
                    else:
                        claims.append(claim)
        groups: list[tuple[tuple[str, int, int, str], list[tuple[Path, Path]]]] = []
        for claim in claims:
            key = self._bridge_path_key(claim[0])
            for known, group in groups:
                if known == key:
                    group.append(claim)
                    break
            else:
                groups.append((key, [claim]))
        found: list[tuple[Path, str, Path]] = []
        for _key, group in groups:
            registries: list[Path] = []
            for _state, registry in group:
                if all(self._bridge_path_key(known) != self._bridge_path_key(registry)
                       for known in registries):
                    registries.append(registry)
            spelling = next(
                (state for state, _registry in group if os.path.exists(state)),
                group[0][0])
            try:
                canonical = Path(os.path.realpath(spelling))
            except (OSError, ValueError):
                canonical = spelling
            # A claim still stands here, so even a valid complete
            # archive is unchecked evidence (#3085): only a
            # completed, unclaimed archive earns silence, and
            # discovery never sees one to be silent about.
            journal = _deregistration_evidence(canonical)
            if journal is not None:
                # The journal is judged before the conflict, as the
                # Rust edition judges it: claims naming this
                # registry and another still leave this edition an
                # unchecked journal row, never plain scope damage
                # with the bridge itself silent (#3085).
                evidence.append((canonical, tuple(registries)))
                journaled.append((canonical, tuple(registries), journal[0], journal[1]))
                continue
            if len(registries) > 1:
                evidence.append((group[0][0], tuple(registries)))
                continue
            target = self._bridge_agent(canonical)
            if target is None:
                evidence.append((group[0][0], tuple(registries)))
            else:
                found.append((canonical, target, group[0][1]))
        own = self._bridge_path_key(self.registry)
        unchecked: list[Path] = []
        for path, attribution in evidence:
            if (attribution is None or any(
                    self._bridge_path_key(known) == own for known in attribution)) \
                    and path not in unchecked:
                unchecked.append(path)
        return (
            [(state, target) for state, target, registry in found
             if self._bridge_path_key(registry) == own],
            unchecked,
            [(path, code, stage, len(attribution) > 1)
             for path, attribution, code, stage in journaled
             if any(self._bridge_path_key(known) == own for known in attribution)],
        )

    def _thread_pinned_names(
            self, states: list[Path],
            documents: dict[str, dict[str, object]]) -> set[str]:
        """Workers pinned to a live chat thread: active bindings in the
        discovered bridges' thread-bindings.json, resolved by token
        through rename/revive edges as the bridge resolves them; ended
        bindings do not pin. The name fallback applies only to an
        empty-token binding: a token no live agent answers to belongs
        to an archived generation and does not pin a new agent that
        reused its name."""
        pinned: set[str] = set()
        for state in states:
            try:
                document = json.loads(
                    (state / "thread-bindings.json").read_text(encoding="utf-8"))
            except Exception:
                continue
            bindings = document.get("bindings") if isinstance(document, dict) else None
            if not isinstance(bindings, list):
                continue
            for binding in bindings:
                if not isinstance(binding, dict) or binding.get("state") != "active":
                    continue
                agent_name, agent_token = binding.get("agent_name"), binding.get("agent_token")
                if not isinstance(agent_name, str) or not isinstance(agent_token, str):
                    continue
                if agent_token:
                    resolved = next(
                        (other for other, target in documents.items()
                         if agent_token in self._record_tokens(target)), None)
                else:
                    resolved = agent_name if agent_name in documents else None
                if resolved is not None:
                    pinned.add(resolved)
        return pinned

    def _ordered_names(self, names: list[str]) -> list[str]:
        """`names` in canonical order under the owner ordering policy:
        (class, transitive count descending, lead seat, name ascending)
        — the Rust edition's tab_order key."""
        documents = self._ordering_documents()
        designated = self._designated_name(documents)
        # The role-effective parents, best-effort as the Rust ordering
        # facts read them: a nominal manager ranks as the worker it
        # is, and parentless lanes hang under the root.
        parents = {
            name: parent
            for name, parent in self._effective_tree(documents, designated).parents.items()
            if parent is not None
        }
        counts = self._report_counts(parents)
        roles = self._profile_roles()
        # Discovery whole, never candidates alone (#3085): a
        # journal-bearing bridge ranks nobody here, and its
        # unchecked row stands on the manager for the listing to
        # render instead of vanishing with the candidates. A
        # conflict-scoped journal is named as one.
        candidates, _unchecked, journaled = self._bridge_discovery_evidence()
        self.unchecked_bridges = [
            f"{agent.display_path(str(path))} ({code} stage {stage}"
            f"{', conflict claims' if conflict else ''})"
            for path, code, stage, conflict in journaled]
        bridge_targets = {agent for _state, agent in candidates}
        pinned = self._thread_pinned_names(
            [state for state, _agent in candidates], documents)

        def liaison_marked(document: dict[str, object]) -> bool:
            launch = document.get("launch")
            profile = launch.get("profile") if isinstance(launch, dict) \
                else document.get("profile")
            return (
                self._record_field(document, "role") == "liaison"
                or (isinstance(profile, str) and roles.get(profile) == "liaison")
                or (isinstance(profile, str)
                    and (profile == "liaison" or profile.endswith("-liaison"))))

        marked = {name for name, document in documents.items()
                  if liaison_marked(document)}

        def key(name: str) -> tuple[int, int, int, str]:
            direct, transitive = counts.get(name, (0, 0))
            if name == designated or name in bridge_targets or name in marked:
                seat = 0 if name in bridge_targets else 1 if name in marked else 2
                return (0, -transitive, seat, name)
            if direct > 0:
                return (1, -transitive, 0, name)
            if name in pinned:
                return (2, 0, 0, name)
            return (3, 0, 0, name)

        return sorted(names, key=key)

    def _next_launch_args(self, record: AgentRecord) -> list[str]:
        """The vector the next launch of ``record`` runs (#2558), composed
        and rendered as the Rust edition's relaunch paths do: the base (the
        override, else the recorded vector) with structured effort/model,
        the stored override re-checked, no-MCP and strict-MCP rendering and
        the safety arguments last. Lean settings are launch-time files and
        are not rendered here. Raises when the next launch would refuse."""
        profile = None
        if record.profile is not None:
            # As the Rust edition's profile lookup: a profile file that
            # does not load means no profile, never a failed status.
            try:
                _path, available = load_profiles(_configuration_root_for_record(record, self.registry))
                profile = available.get(record.profile)
            except (AgentDeliveryError, OSError, ValueError):
                profile = None
        if record.mode == "headless":
            # The wrapper relaunch's own declared vector (#2838).
            arguments = _declared_headless_arguments(record)
        elif record.args_override is None:
            # #2838: set-model records the override alone, so the stored
            # vector still names the launched model.
            arguments = (list(record.arguments) if record.model_override is None
                         or record.adapter == "agentcloud"
                         else _with_model_override(list(record.arguments),
                                                   record.model_override))
        else:
            effort = record.reasoning_effort or (
                profile.reasoning_effort if profile is not None else None)
            model = record.model_override or record.model or (
                profile.model if profile is not None else None)
            arguments = list(harness_arguments(
                record.harness, model=model, resume=None,
                extra=(*reasoning_arguments(record.harness, effort), *record.args_override),
            ))
        if record.args_override is not None:
            base = (
                list(profile.argv) if profile is not None
                else list(record.user_args) if record.user_args is not None
                else list(record.arguments)
            )
            check_stored_override(record.name, record.harness, base, record.args_override)
        no_mcp = profile is not None and profile.no_mcp_servers
        lean = profile is not None and profile.coordinator_lean
        if no_mcp or lean:
            arguments = strip_mcp_config(arguments)
        if no_mcp and record.harness == "codex":
            arguments = strip_codex_mcp_disables(arguments)
        if no_mcp:
            arguments.extend(no_mcp_arguments(record.harness, self.registry))
        if profile is not None and profile.strict_mcp_config is not None:
            check_strict_mcp_file(profile.name, profile.strict_mcp_config)
            arguments = with_strict_mcp(arguments, profile.strict_mcp_config)
        # Only a Codex launch reads the launch environment, as in a launch.
        launch_env = self._project_launch_env() if record.harness == "codex" else None
        return enforce_safety_arguments(
            record.harness,
            arguments,
            codex_non_login_shell=bool(
                launch_env is not None and launch_env.codex_needs_non_login_shell()
            ),
        )

    def _record_row(self, record: AgentRecord, *, show_argv: bool = False,
                    children: int | None = None) -> dict[str, object]:
        """A `list` row's fields that need no live check: the record,
        its edges, queue and goal."""
        name = record.name
        result: dict[str, object] = record.to_document()
        if not show_argv:
            # Human-facing rows never carry launch values (#1937); the
            # persisted record and revive replay keep the exact vector.
            result = launch_spec.redact_document(result)
        result["children_count"] = (
            self._children_count(name) if children is None else children)
        result["launch_env_keys"] = self._launch_env_keys(record)
        result["queue"] = self._queue(name)
        result["output"] = str(self._directory(name) / "output.json")
        result["goal_source"] = "requested" if record.goal is not None else None
        result["goal_delivery"] = self._goal_delivery(record)
        # #2990: measurement is Rust-only; this edition names it unknown
        # rather than omitting the fields or fabricating a clock.
        result.update({"last_turn_end_at": None, "last_turn_end_outcome": None,
                       "idle_seconds": None, "idle_source": "unknown"})
        # A nested row stores a captured model only; the status row names it
        # either way, as the flat row and the Rust edition do (#1340).
        if "resolved_model" not in result:
            result["resolved_model"] = record.resolved_model
        if record.purpose is not None:
            result["purpose"] = record.purpose
        # An explicit pin reads the same in every mode and record
        # shape (#3402); a nested record keeps it in extensions,
        # where the document alone wouldn't show it.
        if record.pinned_explicit is not None:
            result["pinned"] = record.pinned_explicit
        # #1604: the stored key is only the reason; the row names the slot
        # and the current remedy, and only while the agent runs.
        result.pop(SLOT_OWNER_OWED, None)
        owed = record.slot_owner_owed_row()
        if owed is not None:
            result[SLOT_OWNER_OWED] = owed
        result["queued_archived_undelivered"] = self._queued_archived_undelivered(name)
        declared_model = record.model_override if record.model_override is not None else record.model
        result["declared_effort"] = record.reasoning_effort
        result["effective_effort"] = record.effective_reasoning_effort or record.reasoning_effort
        result["effort_source"] = "override" if record.reasoning_effort is not None else "none"
        result["declared_model"] = declared_model
        result["effective_model"] = record.resolved_model or declared_model
        result["model_source"] = (
            "override" if record.model_override is not None
            else "profile" if record.model is not None else "none"
        )
        result["model_override"] = record.model_override
        # Inserted after the row's redaction above, so redact here too:
        # human-facing rows never carry launch values (#1937). Composed
        # and rendered as the Rust edition's relaunch paths do (#2558).
        try:
            effective = self._next_launch_args(record)
        except AgentDeliveryError as error:
            # The reason can quote a launch value (an MCP config path),
            # so only --show-argv rows carry it (#1937).
            result["effective_args"] = None
            result["effective_args_error"] = (
                str(error) if show_argv else EFFECTIVE_ARGS_REFUSED)
        else:
            result["effective_args"] = (
                effective if show_argv else launch_spec.redacted_argv(effective))
        result["args_override"] = (
            list(record.args_override) if record.args_override is None or show_argv
            else launch_spec.redacted_argv(list(record.args_override))
        ) if record.args_override is not None else None
        # Declared vs effective masks (#2163), as the Rust edition reports.
        declared_masks = list(record.masked_paths)
        if record.profile is not None:
            try:
                from agentctl import profiles as _profiles_mod
                _root = _configuration_root_for_record(record, self.registry)
                _path, _available = _profiles_mod.load_profiles(_root)
                if record.profile in _available:
                    declared_masks = list(_available[record.profile].masked_paths)
            except Exception:
                pass
        effective_masks = (
            list(record.masked_paths_override)
            if record.masked_paths_override is not None else declared_masks
        )
        result["declared_masked_paths"] = declared_masks
        result["effective_masked_paths"] = effective_masks
        result["masked_paths_source"] = (
            "record" if record.masked_paths_override is not None
            else "profile" if record.profile is not None
            else "none" if not record.masked_paths else "record"
        )
        result["masked_paths_override"] = record.masked_paths_override
        return result

    def _latest_model(self, record: AgentRecord, live_session: str | None) -> str | None:
        """The latest model the bounded tail of the record's own pinned
        session names (#2838), stamp-cached on this manager. ``None``
        for headless, agentcloud, an unknown harness, no session, or
        no readable transcript; the caller keeps the stored fields
        then. The session is the verified pane's, else the record's
        effective native session (its launch spec's when the
        top-level field is empty), else its recorded session, as the
        Rust edition."""
        if (record.mode != "interactive" or record.adapter == "agentcloud"
                or record.harness not in ("claude", "codex", "muse")):
            return None
        session = live_session or _effective_native_session(record) or record.session_value
        if not session:
            return None
        try:
            path = _transcript_path(
                record, session,
                Path(record.runtime_home) if record.runtime_home else Path.home(),
                use_env=record.runtime_home is None)
            if path is None:
                return None
            info = path.stat()
            stamp = (info.st_size, info.st_mtime_ns)
            with self._latest_models_lock:
                cached = self._latest_models.get(path)
            if cached is not None and cached[0] == stamp:
                return cached[1]
            model = _latest_transcript_model(record.harness, _transcript_tail_lines(path))
        except OSError:
            return None
        with self._latest_models_lock:
            self._latest_models[path] = (stamp, model)
        return model

    def _status_record(self, record: AgentRecord, *, show_argv: bool = False,
                       children: int | None = None,
                       deadline: float | None = None,
                       timeout: float = LIST_PROBE_TIMEOUT) -> dict[str, object]:
        """Probe one pinned record without resolving its name a second time.

        Under a fleet listing (`deadline` set, #2573), the deadline is
        checked between the probe's Herdr stages and the resolve is
        reused instead of resolved again inside the status read.
        """
        name = record.name
        result = self._record_row(record, show_argv=show_argv, children=children)
        try:
            destination = self._pending_move_destination(record)
            if destination is not None:
                result.update({
                    "agent_status": "unknown",
                    "move_pending": True,
                    "move_destination_workspace_id": destination,
                    "probe_error": (
                        f"move of {name!r} is incomplete; rerun `agentctl move {name}`"
                    ),
                })
                return result
            client = cast(
                HerdrClient,
                _WorkspaceClient(self.client, record, check_prompt=False),
            )
            if deadline is not None and time.monotonic() >= deadline:
                raise HerdrRunError(probe_timeout_message(timeout))
            resolved = agent.resolve_target(
                client, self._target(record), deadline=deadline, timeout=timeout)
            if deadline is not None and time.monotonic() >= deadline:
                raise HerdrRunError(probe_timeout_message(timeout))
            result.update(agent.status(
                client, self._target(record), self._queue(name),
                allow_legacy_workspace_binding=True, resolved=resolved,
            ))
            if result.get("herdr_agent_status") not in (None, result.get("agent_status")):
                result["status_disagreement"] = True
            result["probe_error"] = None
            # #2838: the transcript tail's latest model, only on a probe
            # inside its deadline, in the row only -- no record write,
            # model_source still names the declared model's source, and
            # no readable latest model keeps the stored fields.
            if deadline is None or time.monotonic() < deadline:
                live = result.get("session_value")
                model = self._latest_model(record, live if isinstance(live, str) and live
                    and result.get("session_agent") in (None, record.harness) else None)
                if model is not None:
                    result["resolved_model"] = model
                    result["effective_model"] = model
        except HerdrRunError as exc:
            result["agent_status"], result["probe_error"] = "unknown", str(exc)
        problem = self._queue_binding_problem(record)
        if problem is not None:
            result["queue_binding_mismatch"] = problem
        return result

    def _queue_binding_problem(self, record: AgentRecord) -> dict[str, object] | None:
        """The record's target and its queue's binding when they disagree, which refuses every
        send and drain, with the command that rebinds them (#1020); None while they agree."""
        try:
            mismatch = agent.queue_binding_mismatch(self._queue(record.name), self._target(record))
        except HerdrRunError:
            return None
        if mismatch is None:
            return None
        session = "SESSION" if record.native_session is None else record.native_session["value"]
        return {
            "queue": mismatch[0], "record": mismatch[1],
            "problem": ("the queue is bound to another target than the record's, so every send "
                        "and drain is refused"),
            "fix": (f"agentctl anchor {record.name} --replace --session-id {session} "
                    "--new-conversation (add --deliver-pending or --cancel-pending if prompts wait)"),
        }

    def list(self, *, show_argv: bool = False, no_probe: bool = False,
             workers: int = LIST_PROBE_WORKERS,
             timeout: float = LIST_PROBE_TIMEOUT) -> list[dict[str, object]]:
        """List each row independently; one malformed row cannot hide the fleet.

        Live probes run on `workers` threads, each bounded by `timeout`
        (#2573 agentctl-list-fast); before this they ran one agent at a
        time, so a registry of ~175 agents took ~150 s. A probe that
        passes its deadline is reported as its record row with
        `agent_status: "unknown"` and a `probe_error` naming the timeout,
        never as a hang: the probe holds no lifecycle lock (it only reads
        panes and queue files), and every Herdr call it makes is a
        subprocess the client itself bounds. With `no_probe`, every row
        is its record row only and no Herdr call is made.
        """
        if not self.registry.exists():
            return []
        agent._validate_private_directory(str(self.registry), "agent registry")
        # A directory under agents/ with no record (restore's old report
        # directory, #1359) is not an agent and is skipped; a record that
        # exists but cannot be read still gets its own error row below.
        # Display order is the owner ordering policy (#2950
        # agentctl-tab-ordering-policy), the Rust edition's tab_order
        # key: lead, coordinators by transitive report count,
        # thread-pinned workers, then workers by name.
        names = self._ordered_names([
            other_name for other_name in self._registered_names()
            if registry_layout.record_directories(self.registry, other_name)
        ])
        counts = self._children_counts()
        if no_probe:
            rows: list[dict[str, object]] = []
            for other_name in names:
                try:
                    row = self._record_row(
                        self._load(other_name), show_argv=show_argv,
                        children=counts.get(other_name, 0))
                except HerdrRunError as exc:
                    row = {
                        "name": other_name,
                        "agent_status": "unknown",
                        "probe_error": str(exc),
                        "record_error": True,
                        "children_count": counts.get(other_name, 0), "last_turn_end_at": None,
                        "last_turn_end_outcome": None, "idle_seconds": None,
                        "idle_source": "unknown",
                    }
                row["probe"] = "skipped"
                row["unchecked_bridges"] = list(self.unchecked_bridges)
                rows.append(row)
            return rows

        from concurrent.futures import TimeoutError as FuturesTimeoutError

        def probe(other_name: str) -> dict[str, object]:
            deadline = time.monotonic() + timeout
            try:
                row = self.status(
                    other_name, show_argv=show_argv,
                    children=counts.get(other_name, 0),
                    deadline=deadline, timeout=timeout)
                # The missing-session flag belongs to a single status,
                # not to fleet rows (the Rust list omits it too) (#948).
                row.pop("native_session_missing", None)
                row.pop("dead_native_recovery", None)
                # Likewise the owner principal (#2987): a single status
                # names it, the Rust list rows do not carry it.
                row.pop("owner_principal", None)
                if row.get("probe_error") == probe_timeout_message(timeout):
                    row["probe_timed_out"] = True
                elif time.monotonic() > deadline and row.get("probe_error") is None:
                    # Finished late: keep the real answer, marked.
                    row["probe_late"] = True
                return row
            except FuturesTimeoutError:
                # The futures timeout class (a distinct class before
                # Python 3.11) becomes this agent's timeout row, never
                # an exception out of the listing.
                return self._list_timeout_row(
                    other_name, counts, show_argv, timeout)
            except HerdrRunError as exc:
                return {
                    "name": other_name,
                    "agent_status": "unknown",
                    "probe_error": str(exc),
                    "record_error": True,
                    # As the Rust list adds to every row (#1904).
                    "children_count": counts.get(other_name, 0), "last_turn_end_at": None,
                    "last_turn_end_outcome": None, "idle_seconds": None,
                    "idle_source": "unknown",
                }

        from concurrent.futures import ThreadPoolExecutor
        executor = ThreadPoolExecutor(max_workers=max(1, workers))
        try:
            futures = {name: executor.submit(probe, name) for name in names}
            rows = []
            for other_name in names:
                # Collection joins each probe, as the Rust listing's
                # scoped workers do: the probe's own stage checks turn
                # a stuck probe into its timeout row, a late finisher
                # keeps its answer marked late, and one Herdr call in
                # flight is bounded by the client itself. A futures
                # timeout escaping a probe is converted, never raised.
                try:
                    rows.append(futures[other_name].result())
                except (TimeoutError, FuturesTimeoutError):
                    rows.append(self._list_timeout_row(
                        other_name, counts, show_argv, timeout))
            for row in rows:
                row["unchecked_bridges"] = list(self.unchecked_bridges)
            return rows
        finally:
            # Every submitted probe was joined above, so no probe
            # outlives the listing; shutdown only releases the pool's
            # idle threads and cancels futures never submitted to a
            # worker (none, once the loop has run).
            executor.shutdown(wait=False, cancel_futures=True)

    def _list_timeout_row(self, name: str, counts: dict[str, int],
                          show_argv: bool, timeout: float) -> dict[str, object]:
        """The `list` row of an agent whose probe passed its deadline:
        the record row (or the bare unknown row when the record cannot
        be read), marked unknown with the timeout named."""
        message = probe_timeout_message(timeout)
        try:
            record = self._load(name)
        except HerdrRunError:
            record = None
        if record is None:
            row: dict[str, object] = {
                "name": name, "agent_status": "unknown",
                "children_count": counts.get(name, 0), "last_turn_end_at": None,
                "last_turn_end_outcome": None, "idle_seconds": None,
                "idle_source": "unknown"}
        else:
            row = self._record_row(
                record, show_argv=show_argv,
                children=counts.get(name, 0))
            problem = self._queue_binding_problem(record)
            if problem is not None:
                row["queue_binding_mismatch"] = problem
            if (drift := self._profile_drift(record)) is not None:
                row["profile_drift"] = drift
        row["agent_status"] = "unknown"
        row["probe_error"] = message
        row["probe_timed_out"] = True
        return row

    def _auto_repin_resumed(self, name: str) -> None:
        """Re-pin a hand-restarted harness without an operator (R1b): only when
        the recorded pane and terminal still match and the foreground argv
        resumes the record's own session. Anything else keeps refusing.
        """
        try:
            record = self._load(name)
            if record.pane_id is None:
                return
            identity = record.custom_process_identity or record.harness_identity
            if identity is None or self.client.process_liveness(identity) == "alive":
                return
        except Exception:
            return
        try:
            info = self.client.pane_info(record.pane_id)
        except Exception:
            return
        if record.terminal_id is not None and info.terminal_id != record.terminal_id:
            return
        # The sole census session (#2731), goal included only because
        # the foreground argv below must resume exactly it.
        try:
            recorded = _one_recorded_session(record)
        except AgentDeliveryError:
            return
        if recorded is None:
            return
        foreground = getattr(self.client, "foreground_session", None)
        if foreground is None:
            return
        try:
            derived = foreground(record.pane_id, record.harness)
        except Exception:
            return
        if derived != recorded:
            return
        try:
            reason = self._record_write_pin(record.name, record.token)
        except AgentDeliveryError as error:
            reason = str(error)
        if reason is not None:
            print(f"agentctl: warning: session re-pin skipped, because {reason}",
                  file=sys.stderr)
            return
        try:
            self.anchor(name, replace=True, session=recorded)
        except Exception:
            pass

    # How often a probe loop looks at a not-ready pane lock-free, which is
    # also the lock-free gap the gate sleeps before its first look (the one
    # final attempt, when less than that much budget is left, runs at
    # once), and how long it may go without a locked attempt while nothing changes. Recovery,
    # pending expiry, tombstones, and reclassification live in the locked
    # attempt; 30 s is far inside every bound those duties answer to while
    # keeping locked attempts far below poll frequency. The gate can't see
    # every change a locked attempt would act on — a staged pane recovering
    # our own draft, a Codex draft appearing later, or a prompt arriving in
    # the queue — and housekeeping bounds those at 30 s (#3412).
    _PROBE_INTERVAL = 0.5
    _PROBE_HOUSEKEEPING = 30.0

    def _delivery_client(self, record: AgentRecord) -> HerdrClient:
        return cast(HerdrClient, _WorkspaceClient(
            self.client, record, queue=self._queue(record.name),
            expected_workspace=self._project_workspace(),
            peer_panes=self._peer_panes(record.name),
            claims=self._peer_claims(record.name),
        ))

    @staticmethod
    def _record_identity(record: AgentRecord) -> str:
        """What a probe loop remembers of the record an attempt answered for."""
        return f"{record.token}:{record.pane_id or ''}:{record.adapter}"

    def _await_next_probe(
        self, name: str, state: dict[str, object], *, options: dict[str, object],
        started: float, budget: float, blocked: str | None,
    ) -> bool:
        """Wait lock-free until a locked probe attempt is worth making.

        A locked attempt costs several Herdr calls even when it types
        nothing, so repeating one at poll frequency held the lifecycle
        lock for nearly a whole drain on a hot host. The loop polls a
        coarse readiness signature instead and retakes the locks only
        when a new ready-looking signature or a replaced record appears,
        at housekeeping cadence, or for one final attempt near the
        budget's end. The locked attempt rechecks everything before
        claiming. Lock
        contention isn't a pane state, so it retries at poll cadence.
        """
        if state.get("final"):
            return False
        monotonic = cast("Callable[[], float]", options.get("monotonic", time.monotonic))
        sleep = cast("Callable[[float], None]", options.get("sleep", time.sleep))
        if blocked and "stayed held for the drain" in blocked:
            if monotonic() - started + self._PROBE_INTERVAL >= budget:
                state["final"] = True
                return True
            sleep(self._PROBE_INTERVAL)
            return True
        attempt_ended = monotonic()
        first_look = True
        while True:
            if monotonic() - started + self._PROBE_INTERVAL >= budget:
                state["final"] = True
                return True
            if first_look:
                # The gate sleeps the probe interval before it samples, so
                # locked attempts keep that much lock-free gap between them.
                # Sampling first would let a ready-looking signature that
                # changes on every read run attempts back to back with no
                # gap at all (#3412). The final-attempt branch above is
                # the one exception: when less than an interval of budget
                # is left, sleeping would spend the budget that attempt
                # exists to use, so it runs at once.
                first_look = False
                sleep(self._PROBE_INTERVAL)
                continue
            if monotonic() - attempt_ended >= self._PROBE_HOUSEKEEPING:
                return True
            try:
                record = self._load(name)
                identity = self._record_identity(record)
                signature, ready = agent.readiness_signature(
                    self._delivery_client(record), self._target(record),
                    deliver_while_working=bool(options.get("deliver_while_working")))
                signature = f"record:{record.token}:{record.pane_id or ''}:{signature}"
            except Exception:
                identity, signature, ready = "unreadable", "record:unreadable", True
            # A replaced or moved record earns an attempt whatever the new
            # pane looks like: only the locked attempt may judge it, and an
            # expected-token send refuses the replacement instead of polling
            # the old target until housekeeping. Every attempt seeds the
            # identity it answered for, so a replacement during the first
            # attempt or the sleep after it can't become this sample's
            # baseline. The new identity is remembered either way, so one
            # replacement earns exactly one such attempt.
            seen = state.get("identity")
            if seen is not None and seen != identity:
                state["identity"] = identity
                state["signature"] = signature if ready else None
                return True
            state["identity"] = identity
            # Only a ready-looking signature earns an attempt, and each
            # one earns exactly one: a slash behind a typeable composer
            # looks ready to the gate and isn't, while an unknown screen
            # that redraws every poll must not retake the locks with it.
            # A not-ready look clears the memory, so the same ready state
            # after a real transition is attempted again.
            if ready:
                if state.get("signature") != signature:
                    state["signature"] = signature
                    return True
            else:
                state["signature"] = None
            sleep(min(
                self._PROBE_INTERVAL,
                max(0.001, self._PROBE_HOUSEKEEPING - (monotonic() - attempt_ended)),
                max(0.001, budget - self._PROBE_INTERVAL - (monotonic() - started)),
            ))

    @staticmethod
    def _probe_budget(options: dict[str, object]) -> tuple[float, float | None, str]:
        ready = float(cast(float, options.pop("ready_timeout", 900.0)))
        deadline_value = options.pop("deadline", None)
        deadline = None if deadline_value is None else float(cast(float, deadline_value))
        if deadline is not None and deadline <= ready:
            return deadline, deadline, (
                "the send deadline: --deadline, default 600 s; this edition "
                "doesn't read send_deadline_seconds")
        return ready, deadline, "--ready-timeout"

    def _attempt_options(
        self, options: dict[str, object], started: float, deadline: float | None,
        budget: float,
    ) -> dict[str, object]:
        monotonic = cast("Callable[[], float]", options.get("monotonic", time.monotonic))
        attempt = dict(options)
        attempt["ready_timeout"] = 0.0
        # The probe serves the loop's real budget, so a foreign draft keeps
        # #1775's composer-occupied ending; a genuine zero budget keeps
        # probe wording (#3412).
        attempt["_probe_occupied_ending"] = budget > 0
        if deadline is not None:
            attempt["deadline"] = max(0.001, deadline - (monotonic() - started))
        return attempt

    def send(self, name: str, text: str, *, message_id: str | None = None, expected_token: str | None = None, **options: object) -> agent.QueueResult:
        """Serialize against stop, then use the existing durable submission transport.

        Ordinary, whatever `options` carries: an internal producer
        with a classified prompt calls `_send_kind` itself."""
        return self._send_kind(name, text, send_kind="ordinary",
                               message_id=message_id,
                               expected_token=expected_token, **options)

    def _send_kind(self, name: str, text: str, *, send_kind: str, message_id: str | None = None, expected_token: str | None = None, **options: object) -> agent.QueueResult:
        """Queue, then type once the pane is ready, holding no lock while waiting.

        The first locked attempt stamps `send_kind` on the queue
        document, so a classified producer's notice doesn't become
        ordinary work just because the pane wasn't ready; later
        attempts only drain what's queued."""
        self._auto_repin_resumed(name)
        options.setdefault("pending_expiry", self._pending_expiry())
        budget, deadline, bound = self._probe_budget(options)
        monotonic = cast("Callable[[], float]", options.get("monotonic", time.monotonic))
        started = monotonic()
        supersede = {"supersede_key": options.pop("supersede_key")} if "supersede_key" in options else {}
        state: dict[str, object] = {}
        try:
            with self._lock(name):
                record = self._load_expected(name, expected_token)
                state["identity"] = self._record_identity(record)
                self._assert_relay_sender_current()
                self._require_automation(record)
                return agent._send_kind(
                    self._delivery_client(record), self._target(record), self._queue(name), text,
                    send_kind=send_kind,
                    message_id=message_id, allow_legacy_workspace_binding=True,
                    recipient_agent=record.name, recipient_token=record.token,
                    **supersede,
                    **self._attempt_options(options, started, deadline, budget),
                )
        except AgentPending as first:
            pending, identifier = first, first.message_id
        # What the first attempt settled rides through every retry: the
        # retry drains plainly, so its result alone would drop the first
        # attempt's superseded list and earlier deliveries (#3412).
        total = pending.result
        while True:
            if not agent.pending_retryable(str(pending)) or budget <= 0:
                raise pending
            if not self._await_next_probe(
                    name, state, options=options, started=started,
                    budget=budget, blocked=str(pending)):
                raise AgentPending(
                    f"{pending}; gave up after {budget:.1f}s ({bound}), holding no "
                    "lock while waiting for the pane",
                    message_id=identifier, artifact=pending.artifact,
                    still_queued=pending.still_queued,
                    result=pending.result) from pending
            try:
                with self._lock(name):
                    record = self._load_expected(name, expected_token)
                    state["identity"] = self._record_identity(record)
                    self._assert_relay_sender_current()
                    self._require_automation(record)
                    result = agent.drain(
                        self._delivery_client(record), self._target(record), self._queue(name),
                        allow_legacy_workspace_binding=True,
                        **self._attempt_options(options, started, deadline, budget),  # type: ignore[arg-type]
                    )
                    if total is not None:
                        result = total.absorb(result)
                    return agent._send_outcome(
                        self._queue(name), identifier, result,
                        max_artifact_bytes=cast("int | None", options.get("max_artifact_bytes")))
            except AgentPending as later:
                pending = later
                if later.result is not None:
                    total = later.result

    def queue_only(self, name: str, text: str, *, message_id: str | None = None, supersede_key: str | None = None, expected_token: str | None = None) -> agent.QueueResult:
        """Queue a prompt and return at once, without waiting for the pane (#746)."""
        with self._lock(name):
            record = self._load_expected(name, expected_token)
            self._assert_relay_sender_current()
            self._require_automation(record)
            # A same-id resend of a failed filing rechecks arrival first (#2874).
            if message_id is not None:
                existing = agent.existing_id(self._queue(name), message_id)
                if existing is not None and existing[0] == "failed" and existing[1] is not None:
                    document, filing = existing[1], existing[2]
                    client = cast(HerdrClient, _WorkspaceClient(
                        self.client, record, queue=self._queue(record.name),
                        expected_workspace=self._project_workspace(),
                        peer_panes=self._peer_panes(record.name),
                        claims=self._peer_claims(record.name),
                    ))
                    try:
                        info = self._checked(record)
                    except AgentDeliveryError:
                        raise agent._failed_existing_error(
                            filing, message_id, document,
                            (agent.REACHED_UNPROVEN,
                             "the target could not be resolved to recheck arrival, so "
                             "the filing stands unrequeued"),
                            None)
                    proof, verdict, evidence = agent.arrival_recheck(client, info, document)
                    if proof:
                        agent.reclassify_failed_delivered(
                            self._queue(name), message_id, filing, proof, info.pane_id)
                        return agent.QueueResult(
                            message_id, (message_id,), (), (), None, "delivered")
                    if verdict == agent.REACHED_PROVEN_NOT:
                        agent.requeue_failed_id(self._queue(name), message_id, filing)
                        return agent.QueueResult(
                            message_id, (), (), (message_id,), None, "pending")
                    raise agent._failed_existing_error(
                        filing, message_id, document,
                        (verdict, evidence), None)
            return agent.queue_only(
                self._queue(name), self._target(record), text, message_id=message_id,
                supersede_key=supersede_key,
                recipient_agent=record.name, recipient_token=record.token,
            )

    def drain(self, name: str, **options: object) -> agent.QueueResult:
        """Retry never-submitted messages, holding no lock while the pane isn't ready."""
        options.setdefault("pending_expiry", self._pending_expiry())
        budget, deadline, bound = self._probe_budget(options)
        monotonic = cast("Callable[[], float]", options.get("monotonic", time.monotonic))
        started = monotonic()
        state: dict[str, object] = {}
        total: agent.QueueResult | None = None
        while True:
            with self._lock(name):
                record = self._load(name)
                state["identity"] = self._record_identity(record)
                self._require_automation(record)
                result = agent.drain(
                    self._delivery_client(record), self._target(record), self._queue(name),
                    allow_legacy_workspace_binding=True,
                    **self._attempt_options(options, started, deadline, budget),  # type: ignore[arg-type]
                )
            if total is not None:
                result = total.absorb(result)
            if (not result.pending or budget <= 0 or result.blocked is None
                    or not agent.pending_retryable(result.blocked)):
                return result
            if not self._await_next_probe(
                    name, state, options=options, started=started,
                    budget=budget, blocked=result.blocked):
                return replace(result, blocked=(
                    f"{result.blocked}; gave up after {budget:.1f}s ({bound}), "
                    "holding no lock while waiting for the pane"))
            total = result

    def read(self, name: str, *, lines: int = 500) -> str:
        """Read human and coordinator turns together; persist the latest bounded snapshot."""
        with self._lock(name):
            record = self._load(name)
            self._require_policy(record)
            self._checked(record)
            text = agent.read(self.client, self._target(record), lines=lines)
            agent._atomic_json(str(self._directory(record.name) / "output.json"),
                               {"text": text, "captured_at": time.time(), "pane_id": record.pane_id})
            return text

    def wait(
        self, name: str, *, timeout: float = 900.0,
        sleep: Callable[[float], None] = time.sleep,
        monotonic: Callable[[], float] = time.monotonic,
        wall: Callable[[], float] = time.time,
        expected_token: str | None = None,
    ) -> dict[str, object]:
        """Wait for idle/done, fail visibly on blocked/unknown identity or a deadline.

        This is readiness, not task completion: an active native goal may continue
        after a turn. Callers should inspect the conversation and goal separately.

        A screen-verified delivery proves the prompt left the composer, but the
        terminal server can report the agent idle until the harness visibly starts
        the turn. So an idle state within DELIVERY_SETTLE_SECONDS of the newest
        confirmed delivery counts only after this wait has seen the agent busy.
        """
        if not math.isfinite(timeout) or not 0 <= timeout <= 31_536_000:
            raise AgentDeliveryError("wait timeout must be finite and between 0 and 31536000 seconds")
        token = self._load_expected(name, expected_token).token
        delivered_at = _latest_confirmed_delivery(Path(self._queue(name)))
        seen_busy = False
        deadline = monotonic() + timeout
        while True:
            with self._lock(name):
                record = self._load_expected(name, token)
                info = self._checked(record)
                if info.status in ("working", "starting"):
                    seen_busy = True
                if info.status in ("idle", "done"):
                    if (seen_busy or delivered_at is None
                            or wall() - delivered_at >= DELIVERY_SETTLE_SECONDS):
                        return self._status_record(record)
                elif info.status not in ("working", "starting", "unknown"):
                    raise AgentDeliveryError(f"agent {name!r} requires attention (state {info.status!r}); read its pane")
            remaining = deadline - monotonic()
            if remaining <= 0:
                if info.status in ("idle", "done"):
                    raise AgentDeliveryError(
                        f"timed out waiting for agent {name!r}: it reads {info.status!r}, but a prompt "
                        f"was delivered {max(0.0, wall() - cast(float, delivered_at)):.1f}s ago and the "
                        f"agent has not been seen working since"
                    )
                raise AgentDeliveryError(f"timed out waiting for agent {name!r} (state {info.status!r})")
            sleep(min(0.25, remaining))

    def bind_session(self, name: str, session_id: str, *, goal_command: Sequence[str] | None = None) -> dict[str, object]:
        """Bind an explicitly known native session; never guess by cwd or change a queue binding."""
        if not session_id or "\0" in session_id:
            raise AgentDeliveryError("native session id must be nonempty and contain no NUL")
        if goal_command is not None and (not goal_command or any(not item or "\0" in item for item in goal_command)):
            raise AgentDeliveryError("goal command must be a nonempty argument vector")
        with self._lock(name):
            with self._identity_transaction():
                record = self._load(name)
                # An archived-owner transfer clears generations
                # before this record saves.
                self._refuse_pinned_record("bind session", record)
                info = self._checked(record)
                # Every census selector is already bound (#1603, #2731).
                if (_differing_session_selectors(record, session_id)
                        or info.session_value is not None
                        and info.session_value != session_id):
                    raise AgentDeliveryError("refusing to replace an already bound native session")
                # A live or pending-claim owner refuses absolutely (#928).
                # An archived owner (#2124) refuses too, unless the
                # explicit bind proves the same seat below and transfers
                # ownership (#2981 bind-archived-session-transfer).
                owner = self._live_identity_owner(record.harness, session_id, exclude=name)
                if owner is not None:
                    raise AgentDeliveryError(
                        f"native session is already registered as {owner.name!r}"
                    )
                archived_owners = self._archived_identity_owners(
                    record.harness, session_id, exclude=name)
                reported: list[str] = []
                for pane in self.client.panes():
                    live = self.client.pane_info(pane.pane_id)
                    if (live.session_agent == record.harness
                            and live.session_value == session_id):
                        reported.append(pane.pane_id)
                if reported and (len(reported) != 1
                                 or reported[0] != record.pane_id):
                    raise AgentDeliveryError(
                        "native session is reported by another or ambiguous live pane"
                    )
                # Same-seat proof for an archived-owner transfer: the
                # session is reported by exactly this record's live
                # pane, and every archived owner shares this record's
                # canonical cwd. Without both proofs the archived
                # ownership stands (#2124).
                transferred_from: list[dict[str, object]] = []
                transfer_lineage: list[tuple[str, dict[str, object]]] = []
                if archived_owners:
                    same_seat = (
                        reported == [record.pane_id]
                        and all(
                            self._canonical_directory(other.cwd) == self._canonical_directory(record.cwd)
                            for _, other in archived_owners
                        )
                    )
                    if not same_seat:
                        raise AgentDeliveryError(
                            "native session is already registered as "
                            f"{archived_owners[0][1].name!r}"
                        )
                    for _, other in archived_owners:
                        self._refuse_pinned_record("bind session", other)
                    # Clear the archived generations first: a failure
                    # after this point leaves the session unowned but
                    # bindable, never doubly owned.
                    for path, other in archived_owners:
                        if other._nested_storage is not None:
                            # A nested launch intent encodes the
                            # session being cleared; migrate to flat
                            # schema 1 through the canonical writer.
                            if other._session_source == "asserted":
                                other.goal_session_id = (
                                    other.session_value or other.goal_session_id)
                                other.session_agent = other.session_value = None
                            other._nested_storage = None
                            other._session_source = None
                        # Every form binds (#1603
                        # agentctl-orphaned-harness), so leaving the
                        # transferred session in any of them would keep it
                        # doubly owned. A different selector, or another
                        # provider's same id, is not this transfer's to erase.
                        _clear_session_selectors_naming(other, record.harness, session_id)
                        agent._atomic_json(str(path), other.to_document())
                        transferred_from.append({
                            "name": other.name,
                            "token": token_marker(other.token),
                        })
                        transfer_lineage.append((other.name, {
                            "kind": "generation",
                            "relation": "session-transferred",
                            "reason": (
                                "session transferred to live successor "
                                f"{name} by explicit bind"
                            ),
                            "token": other.token,
                            "harness": other.harness,
                            "session": session_id,
                            "cwd": other.cwd,
                            "successor": {"name": name, "token": record.token},
                        }))
                # Some Herdr detection sources do not expose session metadata. The
                # caller explicitly asserts the native session; the independently
                # verified live name and pane remain the lifecycle authority.
                if (record._nested_storage is not None
                        and record._nested_storage.get("schema")
                        == "agentctl-session/v3"):
                    record.session_agent = record.harness
                    record.session_value = session_id
                    record.goal_session_id = session_id
                    record._session_source = "asserted"
                else:
                    record.goal_session_id = session_id
                if record.native_session is None:
                    record.native_session = _native_session(record.harness, session_id, "asserted")
                if transferred_from:
                    if record._nested_storage is not None:
                        extensions = record._nested_storage.get("extensions")
                        if not isinstance(extensions, dict):
                            extensions = {}
                            record._nested_storage["extensions"] = extensions
                        extensions["session_transferred_from"] = transferred_from
                    else:
                        record._unknown["session_transferred_from"] = transferred_from
                if goal_command is not None:
                    record.goal_command = list(goal_command)
                self._save(record)
                # Lineage follows the completed transfer: an entry
                # appended before the target save would claim a
                # transfer a failed save never completed.
                for owner_name, entry in transfer_lineage:
                    try:
                        self._append_lineage(owner_name, entry)
                    except Exception as exc:
                        print(
                            f"agentctl: lineage of {owner_name} not recorded: {exc}",
                            file=sys.stderr,
                        )
                result: dict[str, object] = {
                    "name": name, "session_id": session_id, "source": "explicit",
                }
                if transferred_from:
                    result["transferred_from"] = transferred_from
                return result

    def bind_profile(self, name: str, profile_name: str, expected_token: str) -> dict[str, object]:
        """Attach a launch profile to an existing record (#1993), pinned to its exact token.

        An explicit operator action. The profile must exist and name the record's harness kind.
        Restore and revive then rebuild the launch from the profile; restore itself still only
        reports profile-less records (owner rule 257).
        """
        _name(name)
        if not profile_name or "\0" in profile_name:
            raise AgentDeliveryError("launch profile name must be nonempty and contain no NUL")
        if not expected_token or "\0" in expected_token:
            raise AgentDeliveryError("expected token must be nonempty and contain no NUL")
        with self._lock(name):
            with self._identity_transaction():
                record = self._load(name)
                if not token_matches(expected_token, record.token):
                    raise AgentDeliveryError(
                        f"agent {name!r} was replaced since it was read (expected token {token_display(expected_token)!r}, found {token_marker(record.token)!r}); nothing changed"
                    )
                root = str(Path(record.cwd).resolve())
                self._validate_attach_profile(root, profile_name, record.harness, record.mode)
                if record.profile == profile_name:
                    return self._status_record(record)
                if record.profile is not None:
                    raise AgentDeliveryError(
                        f"agent {name!r} already has launch profile {record.profile!r} attached; stop it and remove the profile by hand before attaching {profile_name!r}"
                    )
                record.profile = profile_name
                self._save(record)
                return self._status_record(record)

    def _goal_delivery(self, record: AgentRecord) -> str | None:
        if record.goal_message_id is not None:
            queue = Path(self._queue(record.name))
            filename = f"{record.goal_message_id}.json"
            for folder, outcome in (("processed", "delivered"), ("failed", "possibly_submitted"), ("inflight", "possibly_submitted"), ("inbox", "pending")):
                if os.path.lexists(queue / folder / filename):
                    return outcome
        return record.goal_delivery

    def _goal_result(self, record: AgentRecord, command: Sequence[str] | None) -> dict[str, object]:
        result: dict[str, object] = {"name": record.name, "goal": record.goal,
            "delivery": self._goal_delivery(record), "source": "requested", "native_status": "unverified"}
        if record.harness != "codex":
            return result
        session = record.goal_session_id or record.session_value
        if not session:
            result["native_error"] = "native session unknown; bind-session with the session id reported by this agent"
            return result
        from agentctl.codex_goal import CodexGoalError, get_goal
        try:
            native = get_goal(session, command or record.goal_command)
        except CodexGoalError as exc:
            result["native_error"] = str(exc)
        else:
            result["native"] = native
            result["source"] = "native"
            result["native_status"] = "absent" if native is None else native["status"]
            result["goal"] = None if native is None else native["objective"]
        return result

    def _dead_pane_proof(
        self, record: AgentRecord, *, operation: str, allow_reported_dead: bool = False,
        planned_session: str | None = None,
    ) -> _DeadPaneProof:
        """Prove one exact absent-agent, one-pane tab and idle shell generation."""
        pane_id = record.pane_id
        tab_id = record.tab_id
        workspace_id = record.workspace_id
        if not pane_id or not tab_id or not workspace_id:
            raise AgentDeliveryError(
                f"refusing to {operation} {record.name!r}: record lacks pane, tab, or workspace identity"
            )
        def snapshot() -> tuple[Pane, AgentPaneInfo]:
            panes = self.client.panes()
            presentations = [pane for pane in panes if pane.pane_id == pane_id]
            if len(presentations) != 1:
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: expected one recorded pane, "
                    f"found {len(presentations)}"
                )
            presentation = presentations[0]
            if (presentation.tab_id != tab_id
                    or presentation.workspace_id != workspace_id):
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: recorded pane, tab, or workspace changed"
                )
            tab_panes = [pane for pane in panes if pane.tab_id == tab_id]
            if len(tab_panes) != 1 or tab_panes[0] != presentation:
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: recorded tab is not the exact one-pane tab"
                )
            info = self.client.pane_info(pane_id)
            if (info.pane_id != pane_id or info.workspace_id != workspace_id
                    or os.path.realpath(info.cwd) != os.path.realpath(record.cwd)):
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: recorded pane, workspace, or cwd changed"
                )
            stale_report = (allow_reported_dead and record.adapter in ("herdr-pane", "herdr-relay")
                and record.pane_reported_by_agentctl and info.agent in (None, record.harness)
                and ((info.session_agent, info.session_value) in (
                    (None, None), (record.session_agent, record.session_value),
                    (record.harness, record.resume),
                    (record.harness, None if record.native_session is None else record.native_session["value"]))
                    # A goal or spec session is the recorded conversation
                    # too (#1603 agentctl-orphaned-harness), under the
                    # provider that form binds. A revive plan's pinned
                    # discovery is the same proof for a record naming
                    # none: exactly that session, never discovery again.
                    or (info.session_agent is not None and info.session_value is not None
                        and self._record_binds_session(
                            record, info.session_agent, info.session_value))
                    or (planned_session is not None
                        and (info.session_agent, info.session_value)
                        == (record.harness, planned_session))))
            if info.agent is not None and not stale_report:
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: pane still reports agent {info.agent!r}"
                )
            if (info.session_agent is not None or info.session_value is not None) and not stale_report:
                raise AgentDeliveryError(
                    f"refusing to {operation} {record.name!r}: absent agent has native session identity"
                )
            return presentation, info

        presentation, info = snapshot()
        try:
            shell = self.client.pane_idle_shell_identity(pane_id)
        except HerdrRunError as exc:
            raise AgentDeliveryError(
                f"refusing to {operation} {record.name!r}: cannot prove supported "
                f"idle shell generation: {exc}"
            ) from exc
        if shell is None:
            raise AgentDeliveryError(
                f"refusing to {operation} {record.name!r}: pane is not a supported idle shell "
                "generation without descendants"
            )
        final_presentation, final_info = snapshot()
        if final_presentation != presentation or final_info != info:
            raise AgentDeliveryError(
                f"refusing to {operation} {record.name!r}: pane membership or agent state "
                "changed during shell proof"
            )
        return _DeadPaneProof(
            info=final_info, presentation=final_presentation, shell=shell,
        )

    def _bounded_terminal_text(self, pane_id: str, *, operation: str) -> str:
        try:
            output = self.client.read(
                pane_id, source="recent-unwrapped", lines=5000
            )
            if not output:
                output = self.client.read(pane_id, source="recent", lines=5000)
            return output
        except HerdrRunError as exc:
            raise AgentDeliveryError(
                f"cannot preserve terminal output before {operation}: {exc}"
            ) from exc

    def _archive_destination(self, record: AgentRecord) -> tuple[Path, Path]:
        archive = self.registry / "archive"
        try:
            archive.mkdir(mode=0o700, exist_ok=True)
        except OSError as exc:
            raise AgentDeliveryError(f"cannot prepare agent archive: {exc}") from exc
        agent._validate_private_directory(str(archive), "agent archive")
        destination = archive / f"{record.name}-{record.token}"
        if os.path.lexists(destination):
            raise AgentDeliveryError(
                f"refusing to overwrite existing agent archive {destination.with_name(f'{record.name}-{token_marker(record.token)}')}"
            )
        return archive, destination

    @staticmethod
    def _optional_snapshot_bytes(pinned: _PinnedAgentDirectory) -> bytes | None:
        """Read an existing private snapshot exactly so publication can roll back."""
        path = pinned.path / "output.json"
        flags = (
            os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
            | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        )
        try:
            descriptor = os.open("output.json", flags, dir_fd=pinned.descriptor)
        except FileNotFoundError:
            return None
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot open existing output snapshot {agent.display_path(str(path))}: {exc}"
            ) from exc
        try:
            before = os.fstat(descriptor)
            if (not stat.S_ISREG(before.st_mode) or before.st_uid != os.getuid()
                    or stat.S_IMODE(before.st_mode) & 0o077 or before.st_nlink != 1
                    or before.st_size > _MAX_SNAPSHOT_BYTES):
                raise AgentDeliveryError(f"unsafe existing output snapshot: {agent.display_path(str(path))}")
            content = bytearray()
            while len(content) <= _MAX_SNAPSHOT_BYTES:
                block = os.read(descriptor, min(64 << 10, _MAX_SNAPSHOT_BYTES + 1 - len(content)))
                if not block:
                    break
                content.extend(block)
            after = os.fstat(descriptor)
            if (len(content) > _MAX_SNAPSHOT_BYTES or before.st_size != len(content)
                    or (after.st_dev, after.st_ino, after.st_mode, after.st_uid,
                        after.st_nlink, after.st_size, after.st_mtime_ns,
                        after.st_ctime_ns) != (
                            before.st_dev, before.st_ino, before.st_mode, before.st_uid,
                            before.st_nlink, before.st_size, before.st_mtime_ns,
                            before.st_ctime_ns,
                        )):
                raise AgentDeliveryError(f"existing output snapshot changed while reading: {agent.display_path(str(path))}")
            return bytes(content)
        except AgentDeliveryError:
            raise
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot inspect existing output snapshot {agent.display_path(str(path))}: {exc}"
            ) from exc
        finally:
            _close_descriptor(
                descriptor, "existing output snapshot", primary=sys.exc_info()[1],
            )

    @staticmethod
    def _atomic_snapshot_bytes(
        pinned: _PinnedAgentDirectory, content: bytes, *, name: str = "output.json",
    ) -> _InstalledArtifact:
        """Replace one private snapshot with exact bytes and durable directory metadata."""
        if name not in {"agent.json", "output.json", "stopped.json"} and re.fullmatch(r"[a-z0-9-]{1,80}\.json", name) is None:
            raise AgentDeliveryError("unsupported pinned registry artifact name")
        limit = _MAX_SNAPSHOT_BYTES if name == "output.json" else _MAX_AGENT_RECORD_BYTES
        if len(content) > limit:
            raise AgentDeliveryError(
                f"refusing {name} larger than {limit} bytes"
            )
        temporary = f".{name}-recovery-{os.getpid()}-{uuid.uuid4().hex}"
        descriptor = -1
        temporary_owned = False
        created: os.stat_result | None = None
        rename_attempted = False
        installed_verified = False
        failure: BaseException | None = None
        try:
            descriptor = os.open(
                temporary,
                os.O_RDWR | os.O_CREAT | os.O_EXCL | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_NOFOLLOW", 0),
                0o600,
                dir_fd=pinned.descriptor,
            )
            temporary_owned = True
            created = os.fstat(descriptor)
            if (not stat.S_ISREG(created.st_mode)
                    or created.st_uid != os.getuid()
                    or stat.S_IMODE(created.st_mode) & 0o077
                    or created.st_nlink != 1):
                raise AgentDeliveryError(
                    f"unsafe pinned registry artifact staging file for {name}"
                )
            offset = 0
            while offset < len(content):
                written = os.write(descriptor, content[offset:])
                if written <= 0:
                    raise OSError("output snapshot restoration made no progress")
                offset += written
            os.fsync(descriptor)
            held = os.fstat(descriptor)
            held_content = os.pread(descriptor, len(content) + 1, 0)
            staged = os.stat(
                temporary, dir_fd=pinned.descriptor, follow_symlinks=False,
            )
            if (not stat.S_ISREG(held.st_mode)
                    or not stat.S_ISREG(staged.st_mode)
                    or held.st_uid != os.getuid() or staged.st_uid != os.getuid()
                    or stat.S_IMODE(held.st_mode) & 0o077
                    or stat.S_IMODE(staged.st_mode) & 0o077
                    or held.st_nlink != 1 or staged.st_nlink != 1
                    or held.st_size != len(content) or staged.st_size != len(content)
                    or held_content != content
                    or (held.st_dev, held.st_ino) != (created.st_dev, created.st_ino)
                    or (staged.st_dev, staged.st_ino) != (
                        created.st_dev, created.st_ino,
                    )):
                raise AgentDeliveryError(
                    f"registry artifact staging generation changed before installing {name}"
                )
            rename_attempted = True
            try:
                os.replace(
                    temporary, name,
                    src_dir_fd=pinned.descriptor, dst_dir_fd=pinned.descriptor,
                )
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot install pinned registry artifact {name}: {exc}"
                ) from exc
            # The staging name no longer belongs to this operation.  Never
            # remove a new entry that appears there after the rename.
            temporary_owned = False
            installed = os.stat(
                name, dir_fd=pinned.descriptor, follow_symlinks=False,
            )
            held = os.fstat(descriptor)
            held_content = os.pread(descriptor, len(content) + 1, 0)
            if (not stat.S_ISREG(installed.st_mode)
                    or installed.st_uid != os.getuid()
                    or stat.S_IMODE(installed.st_mode) & 0o077
                    or installed.st_nlink != 1
                    or installed.st_size != len(content)
                    or held_content != content
                    or (installed.st_dev, installed.st_ino) != (
                        created.st_dev, created.st_ino,
                    )
                    or (held.st_dev, held.st_ino, held.st_size) != (
                        created.st_dev, created.st_ino, len(content),
                    )):
                raise AgentDeliveryError(
                    f"installed registry artifact {name} was not the staged generation"
                )
            installed_verified = True
            os.fsync(pinned.descriptor)
        except AgentDeliveryError as exc:
            failure = exc
        except OSError as exc:
            failure = AgentDeliveryError(
                f"cannot write pinned registry artifact {name}: {exc}"
            )

        # If replace(2) committed but its wrapper reported an error, classify
        # the namespace before any cleanup. A known installed generation may
        # be rolled back by a caller; a replacement or missing generation may
        # not be overwritten.
        if (failure is not None and rename_attempted and not installed_verified
                and created is not None):
            try:
                held = os.fstat(descriptor)
                held_content = os.pread(descriptor, len(content) + 1, 0)
                reconciled_staging: os.stat_result | None
                try:
                    reconciled_staging = os.stat(
                        temporary,
                        dir_fd=pinned.descriptor,
                        follow_symlinks=False,
                    )
                except FileNotFoundError:
                    reconciled_staging = None
                reconciled_install: os.stat_result | None
                try:
                    reconciled_install = os.stat(
                        name,
                        dir_fd=pinned.descriptor,
                        follow_symlinks=False,
                    )
                except FileNotFoundError:
                    reconciled_install = None
                held_exact = (
                    stat.S_ISREG(held.st_mode)
                    and held.st_uid == os.getuid()
                    and not stat.S_IMODE(held.st_mode) & 0o077
                    and held.st_nlink == 1
                    and held.st_size == len(content)
                    and held_content == content
                    and (held.st_dev, held.st_ino) == (created.st_dev, created.st_ino)
                )
                staged_exact = (
                    reconciled_staging is not None
                    and stat.S_ISREG(reconciled_staging.st_mode)
                    and reconciled_staging.st_uid == os.getuid()
                    and not stat.S_IMODE(reconciled_staging.st_mode) & 0o077
                    and reconciled_staging.st_nlink == 1
                    and (reconciled_staging.st_dev, reconciled_staging.st_ino) == (
                        created.st_dev, created.st_ino,
                    )
                )
                installed_exact = (
                    reconciled_install is not None
                    and stat.S_ISREG(reconciled_install.st_mode)
                    and reconciled_install.st_uid == os.getuid()
                    and not stat.S_IMODE(reconciled_install.st_mode) & 0o077
                    and reconciled_install.st_nlink == 1
                    and reconciled_install.st_size == len(content)
                    and (reconciled_install.st_dev, reconciled_install.st_ino) == (
                        created.st_dev, created.st_ino,
                    )
                )
                if held_exact and installed_exact and not staged_exact:
                    temporary_owned = False
                    installed_verified = True
                elif not (held_exact and staged_exact):
                    temporary_owned = False
            except OSError:
                temporary_owned = False

        cleanup_failures: list[tuple[str, BaseException]] = []
        if descriptor >= 0:
            try:
                os.close(descriptor)
            except OSError as exc:
                cleanup_failures.append(("close staging file", exc))
        if temporary_owned:
            try:
                staged = os.stat(
                    temporary,
                    dir_fd=pinned.descriptor,
                    follow_symlinks=False,
                )
                if (created is None
                        or (staged.st_dev, staged.st_ino) != (
                            created.st_dev, created.st_ino,
                        )
                        or not stat.S_ISREG(staged.st_mode)
                        or staged.st_uid != os.getuid()
                        or stat.S_IMODE(staged.st_mode) & 0o077
                        or staged.st_nlink != 1):
                    raise AgentDeliveryError(
                        "registry staging name no longer denotes the owned file; "
                        "replacement was preserved"
                    )
                # A same-uid process ignoring the cooperative registry lock can
                # still race this final identity check and unlink.
                os.unlink(temporary, dir_fd=pinned.descriptor)
            except FileNotFoundError:
                pass
            except (OSError, AgentDeliveryError) as exc:
                cleanup_failures.append(("remove staging file", exc))
        if cleanup_failures:
            detail = "; ".join(
                f"{label}: {error}" for label, error in cleanup_failures
            )
            cleanup_error = AgentDeliveryError(
                f"registry artifact cleanup failed: {detail}"
            )
            if failure is None:
                failure = cleanup_error
            else:
                failure = AgentDeliveryError(f"{failure}; {cleanup_error}")

        installed_artifact = (
            _InstalledArtifact(
                name,
                created.st_dev,
                created.st_ino,
                len(content),
                hashlib.sha256(content).hexdigest(),
            )
            if created is not None else None
        )
        if failure is not None:
            if installed_verified and installed_artifact is not None:
                raise _ArtifactInstalledError(
                    str(failure), installed_artifact,
                ) from failure
            if rename_attempted and not temporary_owned:
                raise _ArtifactPublicationUncertainError(str(failure)) from failure
            raise _ArtifactNotInstalledError(str(failure)) from failure
        if installed_artifact is None or not installed_verified:
            raise _ArtifactPublicationUncertainError(
                f"cannot prove installed registry artifact {name}"
            )
        return installed_artifact

    def _publish_pinned_directory(
        self,
        pinned: _PinnedAgentDirectory,
        destination: Path,
        *,
        expected_record: bytes,
        before_publish: Callable[[], None] | None = None,
    ) -> None:
        """Atomically publish the exact held generation and its exact record."""
        archive_path = destination.parent
        if archive_path != self.registry / "archive" or not destination.name:
            raise AgentDeliveryError("invalid agent archive destination")
        publication_state = False
        try:
            # The directory holding the agent: `REGISTRY/agents`, or the registry for layout 1.
            with self._pinned_parent_directory(
                pinned.path.parent, label="agent registry",
            ) as registry_parent, self._pinned_parent_directory(
                archive_path, label="agent archive",
            ) as archive_parent:
                self._verify_pinned_agent_directory(pinned)
                try:
                    source = os.stat(
                        pinned.name,
                        dir_fd=registry_parent.descriptor,
                        follow_symlinks=False,
                    )
                except OSError as exc:
                    raise AgentDeliveryError(
                        f"cannot inspect active agent directory: {exc}"
                    ) from exc
                if (source.st_dev, source.st_ino) != (pinned.device, pinned.inode):
                    raise AgentDeliveryError(
                        f"agent {pinned.name!r} registry directory changed before publication"
                    )
                if before_publish is not None:
                    before_publish()
                    self._verify_pinned_parent_directory(
                        registry_parent, label="agent registry",
                    )
                    self._verify_pinned_parent_directory(
                        archive_parent, label="agent archive",
                    )
                    self._verify_pinned_agent_directory(pinned)
                try:
                    _rename_directory_noreplace_at(
                        registry_parent.descriptor,
                        pinned.name,
                        archive_parent.descriptor,
                        destination.name,
                    )
                except Exception as rename_error:
                    # A successful rename may be reported as an error by the
                    # filesystem or wrapper.  Reconcile both names before the
                    # caller decides whether restoring output is safe.
                    try:
                        try:
                            active = os.stat(
                                pinned.name,
                                dir_fd=registry_parent.descriptor,
                                follow_symlinks=False,
                            )
                        except FileNotFoundError:
                            active = None
                        try:
                            archived = os.stat(
                                destination.name,
                                dir_fd=archive_parent.descriptor,
                                follow_symlinks=False,
                            )
                        except FileNotFoundError:
                            archived = None
                        opened = os.fstat(pinned.descriptor)
                    except OSError as proof_error:
                        publication_state = True
                        raise _ArchivePublicationUncertainError(
                            f"archive rename reported failure ({rename_error}) and its "
                            f"namespace outcome could not be proved: {proof_error}"
                        ) from proof_error
                    active_exact = (
                        active is not None
                        and stat.S_ISDIR(active.st_mode)
                        and active.st_uid == os.getuid()
                        and not stat.S_IMODE(active.st_mode) & 0o077
                        and (active.st_dev, active.st_ino)
                        == (pinned.device, pinned.inode)
                    )
                    archived_exact = (
                        archived is not None
                        and stat.S_ISDIR(archived.st_mode)
                        and archived.st_uid == os.getuid()
                        and not stat.S_IMODE(archived.st_mode) & 0o077
                        and (archived.st_dev, archived.st_ino)
                        == (pinned.device, pinned.inode)
                    )
                    opened_exact = (
                        stat.S_ISDIR(opened.st_mode)
                        and opened.st_uid == os.getuid()
                        and not stat.S_IMODE(opened.st_mode) & 0o077
                        and (opened.st_dev, opened.st_ino)
                        == (pinned.device, pinned.inode)
                    )
                    if active_exact and opened_exact and not archived_exact:
                        raise
                    publication_state = True
                    if active is None and archived_exact and opened_exact:
                        try:
                            published_record = self._record_bytes(
                                pinned, require_active_name=False,
                            )
                        except Exception as proof_error:
                            raise _ArchivePublicationUncertainError(
                                f"archive rename reported failure ({rename_error}); the "
                                "generation was published but its record could not be "
                                f"proved: {proof_error}"
                            ) from proof_error
                        if published_record == expected_record:
                            raise _ArchivePublicationUncertainError(
                                f"archive rename reported failure ({rename_error}) after the "
                                "proved generation was published"
                            ) from rename_error
                        raise _ArchivePublicationUncertainError(
                            f"archive rename reported failure ({rename_error}); the "
                            "generation was published but its record changed"
                        ) from rename_error
                    raise _ArchivePublicationUncertainError(
                        f"archive rename reported failure ({rename_error}) with an "
                        "ambiguous namespace outcome"
                    ) from rename_error
                publication_state = True
                try:
                    self._verify_pinned_parent_directory(
                        registry_parent, label="agent registry",
                    )
                    self._verify_pinned_parent_directory(
                        archive_parent, label="agent archive",
                    )
                    try:
                        os.stat(
                            pinned.name,
                            dir_fd=registry_parent.descriptor,
                            follow_symlinks=False,
                        )
                    except FileNotFoundError:
                        pass
                    except OSError as exc:
                        raise AgentDeliveryError(
                            f"cannot inspect active agent directory after publication: {exc}"
                        ) from exc
                    else:
                        raise AgentDeliveryError(
                            f"agent {pinned.name!r} active name reappeared during publication"
                        )
                    try:
                        published = os.stat(
                            destination.name,
                            dir_fd=archive_parent.descriptor,
                            follow_symlinks=False,
                        )
                        opened = os.fstat(pinned.descriptor)
                    except OSError as exc:
                        raise AgentDeliveryError(
                            f"cannot inspect published agent directory: {exc}"
                        ) from exc
                    if (not stat.S_ISDIR(published.st_mode)
                            or published.st_uid != os.getuid()
                            or stat.S_IMODE(published.st_mode) & 0o077
                            or not stat.S_ISDIR(opened.st_mode)
                            or opened.st_uid != os.getuid()
                            or stat.S_IMODE(opened.st_mode) & 0o077
                            or (published.st_dev, published.st_ino)
                            != (pinned.device, pinned.inode)
                            or (opened.st_dev, opened.st_ino)
                            != (pinned.device, pinned.inode)):
                        raise AgentDeliveryError(
                            f"agent {pinned.name!r} published directory was not the proved generation"
                        )
                    if self._record_bytes(
                        pinned, require_active_name=False,
                    ) != expected_record:
                        raise AgentDeliveryError(
                            f"agent {pinned.name!r} record changed during archival publication"
                        )
                except Exception as cause:
                    # All agentctl participants hold the name lock.  Reprove both
                    # namespace entries immediately before the inverse rename so a
                    # replacement at either name is never promoted to active state.
                    # renameat2 cannot compare an inode atomically, so an actor that
                    # ignores the cooperative lock can still race this last check;
                    # the no-replace rename at least refuses an occupied active name.
                    try:
                        os.stat(
                            pinned.name,
                            dir_fd=registry_parent.descriptor,
                            follow_symlinks=False,
                        )
                    except FileNotFoundError:
                        pass
                    except OSError as proof_error:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); cannot prove the "
                            f"active name absent before rollback: {proof_error}"
                        ) from proof_error
                    else:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); active name reappeared, "
                            "so rollback was not attempted"
                        ) from cause
                    try:
                        rollback_source = os.stat(
                            destination.name,
                            dir_fd=archive_parent.descriptor,
                            follow_symlinks=False,
                        )
                    except OSError as proof_error:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); cannot reprove the "
                            f"published generation before rollback: {proof_error}"
                        ) from proof_error
                    if (not stat.S_ISDIR(rollback_source.st_mode)
                            or rollback_source.st_uid != os.getuid()
                            or stat.S_IMODE(rollback_source.st_mode) & 0o077
                            or (rollback_source.st_dev, rollback_source.st_ino) != (
                                pinned.device, pinned.inode,
                            )):
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); archive destination "
                            "was replaced, or became unsafe, so rollback was not attempted"
                        ) from cause
                    try:
                        _rename_directory_noreplace_at(
                            archive_parent.descriptor,
                            destination.name,
                            registry_parent.descriptor,
                            pinned.name,
                        )
                    except Exception as rollback:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}) and rollback was incomplete: "
                            f"{rollback}"
                        ) from rollback
                    try:
                        self._verify_pinned_parent_directory(
                            registry_parent, label="agent registry",
                        )
                        self._verify_pinned_parent_directory(
                            archive_parent, label="agent archive",
                        )
                        self._verify_pinned_agent_directory(pinned)
                        restored = os.stat(
                            pinned.name,
                            dir_fd=registry_parent.descriptor,
                            follow_symlinks=False,
                        )
                        if (restored.st_dev, restored.st_ino) != (
                            pinned.device, pinned.inode,
                        ):
                            raise AgentDeliveryError(
                                "restored active name is not the proved generation"
                            )
                        try:
                            os.stat(
                                destination.name,
                                dir_fd=archive_parent.descriptor,
                                follow_symlinks=False,
                            )
                        except FileNotFoundError:
                            pass
                        else:
                            raise AgentDeliveryError(
                                "archive destination remained after rollback"
                            )
                        if self._record_bytes(pinned) != expected_record:
                            raise AgentDeliveryError(
                                "restored agent record is not the proved content"
                            )
                    except Exception as rollback_proof:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); inverse rename completed "
                            f"but rollback state could not be proved: {rollback_proof}"
                        ) from rollback_proof
                    sync_failures: list[str] = []
                    for parent, label in (
                        (archive_parent, "agent archive rollback"),
                        (registry_parent, "agent registry rollback"),
                    ):
                        try:
                            _fsync_pinned_directory(parent.descriptor, label)
                        except OSError as exc:
                            sync_failures.append(f"{label}: {exc}")
                    if sync_failures:
                        raise _ArchivePublicationUncertainError(
                            f"archive identity check failed ({cause}); rollback completed but "
                            f"directory durability is uncertain: {'; '.join(sync_failures)}"
                        ) from cause
                    publication_state = False
                    raise
                sync_failures = []
                for parent, label in (
                    (archive_parent, "published agent archive"),
                    (registry_parent, "published agent registry"),
                ):
                    try:
                        _fsync_pinned_directory(parent.descriptor, label)
                    except OSError as exc:
                        sync_failures.append(f"{label}: {exc}")
                if sync_failures:
                    raise _ArchivePublicationUncertainError(
                        "agent archive was published but directory durability is uncertain: "
                        f"{'; '.join(sync_failures)}"
                    )
        except _ArchivePublicationUncertainError:
            raise
        except Exception as error:
            if publication_state:
                raise _ArchivePublicationUncertainError(
                    f"agent archive publication state is uncertain after publication: {error}"
                ) from error
            raise

    @staticmethod
    def _restore_output_snapshot(
        pinned: _PinnedAgentDirectory, previous: bytes | None,
    ) -> None:
        if previous is None:
            try:
                os.unlink("output.json", dir_fd=pinned.descriptor)
            except FileNotFoundError:
                pass
            os.fsync(pinned.descriptor)
        else:
            ManagedAgents._atomic_snapshot_bytes(pinned, previous)

    @staticmethod
    def _verify_installed_output_snapshot(
        pinned: _PinnedAgentDirectory,
        installed: _InstalledArtifact,
    ) -> None:
        """Require output to retain the exact generation and bytes we installed."""
        descriptor = -1
        try:
            descriptor = os.open(
                installed.name,
                os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0),
                dir_fd=pinned.descriptor,
            )
            before = os.fstat(descriptor)
            content = bytearray()
            while len(content) <= installed.size:
                block = os.read(
                    descriptor,
                    min(64 << 10, installed.size + 1 - len(content)),
                )
                if not block:
                    break
                content.extend(block)
            after = os.fstat(descriptor)
        except OSError as exc:
            raise _ArchivePublicationUncertainError(
                f"cannot reprove installed output before rollback: {exc}"
            ) from exc
        finally:
            if descriptor >= 0:
                _close_descriptor(
                    descriptor,
                    "installed output rollback proof",
                    primary=sys.exc_info()[1],
                )
        if (not stat.S_ISREG(before.st_mode)
                or before.st_uid != os.getuid()
                or stat.S_IMODE(before.st_mode) & 0o077
                or before.st_nlink != 1
                or before.st_size != installed.size
                or len(content) != installed.size
                or hashlib.sha256(content).hexdigest() != installed.digest
                or (before.st_dev, before.st_ino) != (
                    installed.device, installed.inode,
                )
                or (after.st_dev, after.st_ino, after.st_mode, after.st_uid,
                    after.st_nlink, after.st_size, after.st_mtime_ns,
                    after.st_ctime_ns) != (
                        before.st_dev, before.st_ino, before.st_mode, before.st_uid,
                        before.st_nlink, before.st_size, before.st_mtime_ns,
                        before.st_ctime_ns,
                    )):
            raise _ArchivePublicationUncertainError(
                "installed output generation changed before use; replacement was preserved"
            )

    @staticmethod
    def _restore_installed_output_snapshot(
        pinned: _PinnedAgentDirectory,
        previous: bytes | None,
        installed: _InstalledArtifact,
    ) -> None:
        """Restore only while output still names the generation we installed."""
        ManagedAgents._verify_installed_output_snapshot(pinned, installed)
        # Registry participants hold the per-name lock; a same-uid process that
        # ignores it can still race this final check and replacement operation.
        ManagedAgents._restore_output_snapshot(pinned, previous)

    def _publish_archive(
        self,
        pinned: _PinnedAgentDirectory,
        destination: Path,
        snapshot: dict[str, object],
        *,
        expected_record: bytes,
        before_publish: Callable[[], None],
    ) -> None:
        """Prepare output, reprove state, then publish in one namespace move."""
        previous = self._optional_snapshot_bytes(pinned)
        installed: _InstalledArtifact | None = None
        try:
            installed = self._atomic_snapshot_bytes(
                pinned, _snapshot_json_bytes(snapshot)
            )
            self._verify_installed_output_snapshot(pinned, installed)
            before_publish()
            self._publish_pinned_directory(
                pinned, destination, expected_record=expected_record,
            )
        except _ArchivePublicationUncertainError:
            # The held directory was moved and could not be safely returned to
            # the active name.  Restoring through its fd would silently mutate a
            # retained or displaced generation rather than roll back publication.
            raise
        except _ArtifactNotInstalledError:
            # The previous named output was never replaced.
            raise
        except _ArtifactInstalledError as error:
            try:
                self._restore_installed_output_snapshot(
                    pinned, previous, error.installed,
                )
            except Exception as rollback:
                raise _ArchivePublicationUncertainError(
                    f"archive preparation failed ({error}) and exact output rollback "
                    f"was unsafe or incomplete: {rollback}"
                ) from rollback
            raise
        except Exception:
            if installed is None:
                raise
            try:
                self._restore_installed_output_snapshot(pinned, previous, installed)
            except Exception as rollback:
                raise _ArchivePublicationUncertainError(
                    "archive publication failed and exact output rollback was unsafe or "
                    f"incomplete: {rollback}"
                ) from rollback
            raise

    def _recover_legacy_adoption(
        self, record: AgentRecord, *, expected_token: str | None,
        expected_record_sha256: str | None,
        expected_token_explicit: bool,
    ) -> dict[str, object]:
        """Explicitly retire an identity-less adopted record without touching its pane."""
        if not record.pane_id:
            raise AgentDeliveryError(
                f"refusing to recover legacy adoption {record.name!r}: record lacks pane identity"
            )
        with self._pane_lock(record.pane_id):
            with self._pinned_agent_directory(record.name) as pinned:
                return self._recover_legacy_adoption_locked(
                    record, pinned=pinned, expected_token=expected_token,
                    expected_record_sha256=expected_record_sha256,
                    expected_token_explicit=expected_token_explicit,
                )

    def _recover_legacy_adoption_locked(
        self, record: AgentRecord, *, pinned: _PinnedAgentDirectory,
        expected_token: str | None,
        expected_record_sha256: str | None,
        expected_token_explicit: bool,
    ) -> dict[str, object]:
        if (not expected_token_explicit or expected_token is None
                or expected_record_sha256 is None):
            raise AgentDeliveryError(
                "legacy adoption recovery requires --expected-token and "
                "--expected-record-sha256"
            )
        initial = self._legacy_record_snapshot(
            pinned,
            expected_token=expected_token,
            expected_digest=expected_record_sha256,
        )
        if initial.record.to_document() != record.to_document():
            raise AgentDeliveryError(
                f"refusing to recover adoption {record.name!r}: registry record changed"
            )
        record = initial.record
        if (record.adapter != "herdr-foreign"
                or record.lifecycle != "running"
                or record.mode != "interactive"
                or record.backend != "herdr"
                or record.foreign_shell_identity is not None):
            raise AgentDeliveryError(
                "--recover-legacy-adoption applies only to a running herdr-foreign "
                "record missing foreign_shell_identity"
            )
        before = self._dead_pane_proof(record, operation="recover legacy adoption")
        text = self._bounded_terminal_text(
            before.info.pane_id, operation="legacy adoption recovery"
        )
        current_snapshot = self._legacy_record_snapshot(
            pinned,
            expected_token=expected_token,
            expected_digest=expected_record_sha256,
        )
        if current_snapshot != initial:
            raise AgentDeliveryError(
                f"refusing to recover legacy adoption {record.name!r}: registry record changed"
            )
        current = current_snapshot.record
        after = self._dead_pane_proof(current, operation="recover legacy adoption")
        if after != before:
            raise AgentDeliveryError(
                f"refusing to recover legacy adoption {record.name!r}: "
                "runtime identity changed during output capture"
            )
        _archive, destination = self._archive_destination(current)

        def reprove_before_publish() -> None:
            final_snapshot = self._legacy_record_snapshot(
                pinned,
                expected_token=expected_token,
                expected_digest=expected_record_sha256,
            )
            if final_snapshot != initial:
                raise AgentDeliveryError(
                    f"refusing to recover adoption {record.name!r}: registry record changed"
                )
            if self._dead_pane_proof(
                final_snapshot.record, operation="recover legacy adoption"
            ) != before:
                raise AgentDeliveryError(
                    f"refusing to recover legacy adoption {record.name!r}: "
                    "runtime identity changed before archival"
                )

        self._publish_archive(
            pinned,
            destination,
            {"text": text, "captured_at": time.time(), "pane_id": record.pane_id,
             "recovery_shell_identity": {
                 **asdict(before.shell.identity),
                 "executable_path": before.shell.executable_path,
             }},
            expected_record=initial.content,
            before_publish=reprove_before_publish,
        )
        self._raise_archived_at(destination)
        return {
            "name": record.name,
            "archive": str(destination),
            "pane_closed": False,
            "tab_closed": False,
            "runtime_preserved": True,
            "recovered_legacy_adoption": True,
            "record_sha256": expected_record_sha256,
            "recovery_shell_identity": {
                **asdict(before.shell.identity),
                "executable_path": before.shell.executable_path,
            },
        }

    def _retire_managed_dead(
        self, record: AgentRecord, *, expected_token: str | None,
        expected_token_explicit: bool,
    ) -> dict[str, object]:
        """Retire one owned pane only after proving a stable returned shell."""
        if not record.pane_id:
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: record lacks pane identity"
            )
        with self._pane_lock(record.pane_id):
            with self._pinned_agent_directory(record.name) as pinned:
                return self._retire_managed_dead_locked(
                    record, pinned=pinned, expected_token=expected_token,
                    expected_token_explicit=expected_token_explicit,
                )

    def _retire_managed_dead_locked(
        self, record: AgentRecord, *, pinned: _PinnedAgentDirectory,
        expected_token: str | None,
        expected_token_explicit: bool,
    ) -> dict[str, object]:
        initial = self._managed_record_snapshot(
            pinned, expected_token=expected_token if expected_token is not None else record.token,
        )
        if initial.record.to_document() != record.to_document():
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: registry record changed"
            )
        record = initial.record
        if (record.adapter != "herdr"
                or record.lifecycle not in ("running", "stopping")
                or record.mode != "interactive" or record.backend != "herdr"):
            raise AgentDeliveryError(
                "managed-dead retirement requires a running or stopping herdr record in "
                "interactive/herdr mode"
            )
        if not expected_token_explicit or expected_token is None:
            raise _with_recovery(AgentDeliveryError(
                f"retiring dead managed agent {record.name!r} requires --expected-token"
            ), RecoveryAction("stop", name=record.name, token=record.token))
        before = self._dead_pane_proof(record, operation="retire dead managed agent")
        text = self._bounded_terminal_text(
            before.info.pane_id, operation="managed-dead retirement"
        )
        current_snapshot = self._managed_record_snapshot(
            pinned, expected_token=expected_token,
        )
        if current_snapshot != initial:
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: registry record changed"
            )
        current = current_snapshot.record
        after = self._dead_pane_proof(current, operation="retire dead managed agent")
        if after != before:
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: "
                "runtime identity changed during output capture"
            )
        _archive, destination = self._archive_destination(current)
        final_snapshot = self._managed_record_snapshot(
            pinned, expected_token=expected_token,
        )
        if final_snapshot != initial:
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: registry record changed"
            )
        final = final_snapshot.record
        if self._dead_pane_proof(final, operation="retire dead managed agent") != before:
            raise AgentDeliveryError(
                f"refusing to retire dead managed agent {record.name!r}: "
                "runtime identity changed before close"
            )
        # #2731: capture from the proved pane report before it closes.
        native_warning = self._last_chance_native_session(final, before.info)
        final.lifecycle = "stopped"
        stopped_bytes = agent._json_text(final.to_document()).encode("utf-8")
        if len(stopped_bytes) > _MAX_AGENT_RECORD_BYTES:
            raise AgentDeliveryError(
                f"refusing stopped agent record larger than {_MAX_AGENT_RECORD_BYTES} bytes"
            )
        previous_output = self._optional_snapshot_bytes(pinned)
        installed: _InstalledArtifact | None = None
        try:
            installed = self._atomic_snapshot_bytes(
                pinned,
                _snapshot_json_bytes({
                    "text": text, "captured_at": time.time(), "pane_id": record.pane_id,
                    "retirement_shell_identity": {
                        **asdict(before.shell.identity),
                        "executable_path": before.shell.executable_path,
                    },
                }),
            )
        except _ArtifactNotInstalledError:
            raise
        except _ArtifactPublicationUncertainError:
            raise
        except _ArtifactInstalledError as error:
            try:
                self._restore_installed_output_snapshot(
                    pinned, previous_output, error.installed,
                )
            except Exception as rollback:
                raise _ArchivePublicationUncertainError(
                    f"managed retirement preparation failed ({error}) and exact output "
                    f"rollback was unsafe or incomplete: {rollback}"
                ) from rollback
            raise
        except Exception:
            if installed is None:
                raise
            try:
                self._restore_installed_output_snapshot(
                    pinned, previous_output, installed,
                )
            except Exception as rollback:
                raise _ArchivePublicationUncertainError(
                    "managed retirement preparation failed and exact output rollback was "
                    f"unsafe or incomplete: {rollback}"
                ) from rollback
            raise
        try:
            assert installed is not None
            self._verify_installed_output_snapshot(pinned, installed)
            if self._record_bytes(pinned) != initial.content:
                raise AgentDeliveryError(
                    f"refusing to retire dead managed agent {record.name!r}: "
                    "registry record changed immediately before close"
                )
            if self._dead_pane_proof(
                final, operation="retire dead managed agent"
            ) != before:
                raise AgentDeliveryError(
                    f"refusing to retire dead managed agent {record.name!r}: "
                    "runtime identity changed immediately before close"
                )
        except Exception:
            try:
                assert installed is not None
                self._restore_installed_output_snapshot(
                    pinned, previous_output, installed,
                )
            except Exception as rollback:
                raise _ArchivePublicationUncertainError(
                    "managed retirement final runtime proof failed and rollback "
                    f"was unsafe or incomplete: {rollback}"
                ) from rollback
            raise
        assert final.pane_id is not None
        self.client.close_pane(final.pane_id)
        self._atomic_snapshot_bytes(pinned, stopped_bytes, name="agent.json")
        self._publish_pinned_directory(
            pinned, destination, expected_record=stopped_bytes,
        )
        self._raise_archived_at(destination)
        try:
            tab_closed: bool | None = not any(
                pane.tab_id == final.tab_id for pane in self.client.panes()
            )
        except HerdrRunError:
            tab_closed = None
        stopped: dict[str, object] = {
            "name": record.name,
            "archive": str(destination),
            "pane_closed": True,
            "tab_closed": tab_closed,
            "managed_dead": True,
        }
        if native_warning is not None:
            stopped["native_session_warning"] = native_warning
        return stopped

    def goal(self, name: str, text: str | None = None, *, goal_command: Sequence[str] | None = None, **options: object) -> dict[str, object]:
        """Read native goal state when bound, or submit a goal to the visible conversation.

        Codex receives its native /goal command. Other harnesses receive a plain
        goal instruction. Delivery proves submission, not native goal completion.
        """
        if text is None:
            record = self._load(name)
            self._checked(record)
            return self._goal_result(record, goal_command)
        if not text.strip() or "\n" in text or "\r" in text:
            raise AgentDeliveryError("goal must be a nonempty single line")
        if goal_command is not None and (not goal_command or any(not item or "\0" in item for item in goal_command)):
            raise AgentDeliveryError("goal command must be a nonempty argument vector")
        with self._lock(name):
            record = self._load(name)
            self._require_automation(record)
            if record.adapter == "herdr-relay" and record.harness == "codex":
                # Refused before anything is queued, rather than after waiting for the pane.
                raise AgentDeliveryError(
                    "a Codex goal is the slash command /goal, and slash commands cannot be "
                    "delivered to a harness behind a root slot relay; nothing was queued. Send "
                    "the objective as an ordinary prompt with `agentctl send` instead"
                )
            record.goal, record.goal_delivery = text, "pending"
            identifier = f"{time.time_ns():020d}-{os.getpid()}"
            record.goal_message_id = identifier
            if record.harness == "codex":
                record.goal_messages[identifier] = text
                if goal_command is not None:
                    # A later drain has no transport option of its own
                    # (#3180), so the one that queued the goal is the
                    # one it asks whether Codex already holds it.
                    record.goal_command = list(goal_command)
            self._save(record)
            prompt = f"/goal {text}" if record.harness == "codex" else f"Your ongoing goal: {text}\nWork toward this goal and report completion or blockers."
            try:
                client = cast(HerdrClient, _WorkspaceClient(
                    self.client, record, queue=self._queue(name),
                    expected_workspace=self._project_workspace(),
                    peer_panes=self._peer_panes(name), claims=self._peer_claims(name),
                ))
                result = agent._send_kind(
                    client, self._target(record), self._queue(name), prompt,
                    send_kind="goal",
                    message_id=identifier, allow_legacy_workspace_binding=True,
                    **options,
                )
            except HerdrRunError as exc:
                record.goal_delivery = str(getattr(exc, "outcome", "failed"))
                self._save(record)
                raise
            record.goal_delivery = result.outcome
            self._save(record)
            return self._goal_result(record, goal_command)

    def _assert_slot_retireable(
        self, record: AgentRecord
    ) -> tuple[str, str, str, int] | None:
        """Refuse retirement while the lane's wrkslots slot cannot be removed (#2945).

        Agent teardown and slot teardown move hand in hand: stopping a
        lane that holds a slot either leaves a slot `wrkslots remove`
        can take, or refuses by name listing the blockers (unpushed
        commits, dirty tree, live processes, missing handoff). The
        judgement is wrkslots' own (`slot-blockers`), never a second
        implementation here; when it cannot be made, stopping refuses
        rather than retiring the lane and stranding the slot.

        Returns ``(slot, project, executable, generation)`` for the
        removal that follows a successful stop, or None when the lane
        holds no slot or the slot is already gone.
        """
        slot = record.slot
        if not slot:
            return None
        project = record.slot_project or discovered_slot_project(record.slot_path or record.cwd)
        executable = wrkslots_executable(self.registry)
        if not executable or not project:
            raise AgentDeliveryError(
                f"refusing to stop {record.name!r}: it holds wrkslots slot {slot!r} "
                "but the slot's blockers cannot be judged (no wrkslots executable "
                "or project root); resolve the slot first, then stop"
            )
        try:
            judged = subprocess.run(
                [executable, "--project-root", project, "slot-blockers", slot, "--json"],
                cwd=project, capture_output=True, text=True, timeout=600, check=False,
                # Captured machine call (#3004): forced colour would split
                # the parser words the skew classifier (and the operator)
                # read with ANSI codes.
                env={**os.environ, "NO_COLOR": "1"},
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise AgentDeliveryError(
                f"refusing to stop {record.name!r}: judging wrkslots slot {slot!r} "
                f"failed: {exc}; resolve the slot first, then stop"
            ) from exc
        if judged.returncode != 0:
            if _wrkslots_slot_blockers_skew(judged.returncode, judged.stderr):
                # Skew, not a slot problem (#3004): name the stale
                # executable and the remedies, never the parser's
                # choose-from list. Both editions say this verbatim.
                raise AgentDeliveryError(
                    f"refusing to stop '{record.name}': the wrkslots at "
                    f"{executable} is too old for this agentctl — it cannot "
                    "answer 'slot-blockers' (#2945 lane-retire-slot-coupling), "
                    f"so slot '{slot}' cannot be judged; nothing was changed. "
                    'Update that wrkslots, re-pin "wrkslots" in the '
                    "project's .agentctl/profiles.json to a current one, or "
                    "set AGENTCTL_WRKSLOTS_BIN to a current one for this "
                    "command; rerun the same command with --keep-slot to "
                    "retire the lane without consulting wrkslots, leaving "
                    "the slot for a coordinator decision"
                )
            if "is not an active slot" in judged.stderr:
                return None
            raise AgentDeliveryError(
                f"refusing to stop {record.name!r}: judging wrkslots slot {slot!r} "
                f"failed: {judged.stderr.strip()}; resolve the slot first, then stop"
            )
        try:
            document = json.loads(judged.stdout)
            blockers = document["blockers"]
            if not isinstance(blockers, list):
                raise TypeError("blockers is not a list")
            generation = document["generation"]
            if not isinstance(generation, int) or isinstance(generation, bool):
                raise TypeError("generation is not an integer")
        except (ValueError, KeyError, TypeError) as exc:
            raise AgentDeliveryError(
                f"refusing to stop {record.name!r}: wrkslots slot {slot!r} "
                f"blocker judgement was unreadable: {exc}"
            ) from exc
        if blockers:
            listing = "; ".join(
                f"{item.get('kind', 'blocker')}: {item.get('detail', '')}"
                for item in blockers
                if isinstance(item, dict)
            )
            raise AgentDeliveryError(
                f"refusing to stop {record.name!r}: wrkslots slot {slot!r} cannot "
                f"be removed yet: {listing}. Clear the blockers (land or publish "
                "the commits, clean the tree, stop the processes, record a "
                f"handoff), or remove the slot first with 'wrkslots remove {slot}', "
                "then stop"
            )
        return slot, project, executable, generation

    @staticmethod
    def _stop_record_state(path: Path) -> tuple[int, int, bytes] | None:
        """The ``stop.json`` at ``path`` as (device, inode, bytes) (#3000).

        ``None`` when absent; anything but a regular file refuses, so a
        kept stop learns that before any side effect. Malformed bytes
        are captured as they are, because a stale record is replaced,
        never parsed.
        """
        try:
            info = path.lstat()
        except FileNotFoundError:
            return None
        except OSError as exc:
            raise AgentDeliveryError(f"cannot inspect stop.json: {exc}") from exc
        if not stat.S_ISREG(info.st_mode):
            raise AgentDeliveryError(f"stop.json is not a regular file: {path}")
        try:
            return info.st_dev, info.st_ino, path.read_bytes()
        except OSError as exc:
            raise AgentDeliveryError(f"cannot read stop.json: {exc}") from exc

    def _remove_slot_after_retire(
        self,
        record: AgentRecord,
        judgement: tuple[str, str, str, int] | None,
        result: dict[str, object],
        *,
        keep_slot: bool = False,
        stop_record_before: tuple[int, int, bytes] | None = None,
    ) -> dict[str, object]:
        """Remove the retired lane's slot, or record it kept (#2945, #3000).

        Runs only after the lane's own retirement succeeded and the
        pre-stop judgement found no blockers. A removal refusal is
        loud: the lane stays retired, the slot stays, and the error
        names both facts plus the manual remedy, so no lane retires
        silently leaving its slot behind.
        """

        if keep_slot:
            # The existing records carry this, with no parallel state:
            # the archived agent.json keeps slot/slot_project/cwd, the
            # archive's stop.json records the slot awaiting a
            # coordinator decision, and wrkslots' own active record is
            # untouched (its owner identity stays, dead or released;
            # agentctl never rewrites it to "unowned").
            assert record.slot
            kept: dict[str, object] = {
                "slot": record.slot,
                "project": record.slot_project or discovered_slot_project(record.slot_path or record.cwd),
                "kept": True,
                "awaiting": "coordinator",
            }
            archive = Path(str(result["archive"]))
            stop_record = archive / "stop.json"
            try:
                # Merge only a stop record this retirement freshly wrote
                # (the closed-foreign archive writes one atomically, so
                # its identity or bytes differ). A record unchanged from
                # before the retirement is stale -- revive renames the
                # archive back without clearing it -- so its stopped_at,
                # source, detail and pane must not ride beside the new
                # slot_kept, and a malformed stale record is replaced
                # rather than losing slot_kept after the pane closed
                # (#3000).
                after = self._stop_record_state(stop_record)
                existing = (json.loads(after[2])
                            if after is not None and after != stop_record_before
                            else {})
                if not isinstance(existing, dict):
                    raise ValueError("archived stop.json is not an object")
                existing.setdefault("stopped_at", time.time())
                existing["slot_kept"] = kept
                agent._atomic_json(str(stop_record), existing)
            except (OSError, ValueError, HerdrRunError) as exc:
                raise AgentDeliveryError(
                    f"agent {record.name!r} retired and its wrkslots slot "
                    f"{record.slot!r} was kept untouched, but recording that "
                    f"in the archived stop.json failed: {exc}"
                ) from exc
            result["slot_kept"] = kept
            return result
        if judgement is None:
            return result
        slot, project, executable, generation = judgement
        try:
            removed = subprocess.run(
                [
                    executable, "--project-root", project, "remove", slot,
                    "--coordinator-pid", str(os.getpid()),
                    "--expected-generation", str(generation),
                ],
                cwd=project, capture_output=True, text=True, timeout=3600, check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise AgentDeliveryError(
                f"agent {record.name!r} retired, but removing its wrkslots "
                f"slot {slot!r} failed: {exc}; the slot remains: remove it "
                f"with 'wrkslots remove {slot}'"
            ) from exc
        if removed.returncode != 0:
            detail = (removed.stderr or removed.stdout).strip()
            raise AgentDeliveryError(
                f"agent {record.name!r} retired, but wrkslots remove of its "
                f"slot {slot!r} refused: {detail}; the slot remains: clear "
                f"the refusal and remove it with 'wrkslots remove {slot}'"
            )
        result["slot_removal"] = {"slot": slot, "removed": True}
        return result

    def stop(
        self, name: str, *, expected_token: str | None = None,
        recover_legacy_adoption: bool = False,
        expected_record_sha256: str | None = None,
        retire_dead_adoption: bool = False,
        retire_dead_native: bool = False,
        discard_queued_input: bool = False,
        keep_slot: bool = False,
    ) -> dict[str, object]:
        """Retire one exact registered generation or recover an adopted runtime."""
        return self._stop(
            name,
            expected_token=expected_token,
            recover_legacy_adoption=recover_legacy_adoption,
            expected_record_sha256=expected_record_sha256,
            expected_token_explicit=expected_token is not None,
            retire_dead_adoption=retire_dead_adoption,
            retire_dead_native=retire_dead_native,
            discard_queued_input=discard_queued_input,
            keep_slot=keep_slot,
        )

    def _stop(
        self, name: str, *, expected_token: str | None,
        recover_legacy_adoption: bool,
        expected_record_sha256: str | None,
        expected_token_explicit: bool,
        retire_dead_adoption: bool = False,
        retire_dead_native: bool = False,
        discard_queued_input: bool = False,
        keep_slot: bool = False,
    ) -> dict[str, object]:
        try:
            return self._stop_locked(
                name, expected_token=expected_token,
                recover_legacy_adoption=recover_legacy_adoption,
                expected_record_sha256=expected_record_sha256,
                expected_token_explicit=expected_token_explicit,
                retire_dead_adoption=retire_dead_adoption,
                retire_dead_native=retire_dead_native,
                discard_queued_input=discard_queued_input,
                keep_slot=keep_slot,
            )
        except HerdrRunError as exc:
            # A printed retry must not drop --keep-slot and re-hit the
            # slot gate the caller explicitly set aside (#3000).
            if keep_slot and exc.recovery_action is not None \
                    and exc.recovery_action.command in ("stop", "retire-dead-adoption", "retire-dead-native"):
                exc.recovery_action = replace(exc.recovery_action, keep_slot=True)
            raise

    def _stop_locked(
        self, name: str, *, expected_token: str | None,
        recover_legacy_adoption: bool,
        expected_record_sha256: str | None,
        expected_token_explicit: bool,
        retire_dead_adoption: bool = False,
        retire_dead_native: bool = False,
        discard_queued_input: bool = False,
        keep_slot: bool = False,
    ) -> dict[str, object]:
        """Close only the owned single-pane tab and archive the complete record/queue.

        A confirmed missing pane permits archival. A probe failure, changed agent
        identity, or extra human-created panes refuses teardown and keeps state.
        """
        if retire_dead_native and (retire_dead_adoption or recover_legacy_adoption):
            raise AgentDeliveryError(
                "--retire-dead-native excludes --retire-dead-adoption and --recover-legacy-adoption"
            )
        if retire_dead_adoption and recover_legacy_adoption:
            raise AgentDeliveryError(
                "--retire-dead-adoption and --recover-legacy-adoption are mutually exclusive"
            )
        if retire_dead_native:
            if (not expected_token_explicit or expected_token is None
                    or expected_record_sha256 is None):
                raise AgentDeliveryError(
                    "dead-native retirement requires --expected-token and --expected-record-sha256"
                )
            if not expected_token_shape(expected_token):
                raise AgentDeliveryError("expected-token must be a valid recorded generation token")
            if _SHA256.fullmatch(expected_record_sha256) is None:
                raise AgentDeliveryError(
                    "expected-record-sha256 must be exactly 64 lowercase hexadecimal characters"
                )
        if retire_dead_adoption:
            if (not expected_token_explicit or expected_token is None
                    or expected_record_sha256 is None):
                raise AgentDeliveryError(
                    "dead-adoption retirement requires --expected-token and --expected-record-sha256"
                )
            if not expected_token_shape(expected_token):
                raise AgentDeliveryError("expected-token must be a valid recorded generation token")
            if _SHA256.fullmatch(expected_record_sha256) is None:
                raise AgentDeliveryError(
                    "expected-record-sha256 must be exactly 64 lowercase hexadecimal characters"
                )
        with self._lock(name):
            record = self._load_expected(name, expected_token)
            confirmed_record = self._load_expected(name, record.token)
            if confirmed_record.to_document() != record.to_document():
                raise AgentDeliveryError(f"agent {name!r} record changed before stop")
            record = confirmed_record
            # Before the move, slot, and runtime guards: a coordinated
            # lane is the Rust stop's, and judging its slot first would
            # spend minutes on a command this edition then refuses.
            self._refuse_coordinated_lifecycle("stop", record)
            # That refusal sent a departure to the Rust edition and
            # the load fenced revive and rename journals. A restart
            # journal is left: archiving out from under a replace
            # refuses with its rerun named, as in the Rust edition.
            self._refuse_journal_pin("stop", record.name)
            pending_destination = self._pending_move_destination(record)
            if pending_destination is not None:
                raise _with_recovery(AgentDeliveryError(
                    f"refusing to stop {name!r}: move is incomplete"
                ), RecoveryAction("move", name=name, token=record.token))
            if keep_slot and not record.slot:
                raise AgentDeliveryError(
                    f"--keep-slot applies only to an agent that holds a wrkslots "
                    f"slot; {name!r} holds none"
                )
            # --keep-slot (#3000) is the coordinator's explicit assertion
            # that the slot stays, so wrkslots is not consulted at all:
            # no slot-blockers judgement (which counts this lane's own
            # pane as live-processes, tests only the structured finish
            # handoff so write-handoff+release still reads no-handoff,
            # and hard-blocks a successor's branch-changed checkout) and
            # no removal. Every agentctl guard below still applies.
            # Captured before any retirement side effect, so an unusable
            # stop.json refuses while the pane still stands and a stale
            # one is recognisable afterwards (#3000).
            stop_record_before = (self._stop_record_state(
                self._directory(record.name) / "stop.json") if keep_slot else None)
            slot_judgement = None if keep_slot else self._assert_slot_retireable(record)
            if retire_dead_native:
                assert expected_token is not None and expected_record_sha256 is not None
                return self._remove_slot_after_retire(
                    record, slot_judgement,
                    self._retire_dead_native(
                        record, expected_token=expected_token,
                        expected_record_sha256=expected_record_sha256,
                        keep_slot=keep_slot,
                    ), keep_slot=keep_slot, stop_record_before=stop_record_before,
                )
            if retire_dead_adoption:
                assert expected_token is not None and expected_record_sha256 is not None
                return self._remove_slot_after_retire(
                    record, slot_judgement,
                    self._retire_dead_adoption(
                        record, expected_token=expected_token,
                        expected_record_sha256=expected_record_sha256,
                    ), keep_slot=keep_slot, stop_record_before=stop_record_before,
                )
            if recover_legacy_adoption:
                return self._remove_slot_after_retire(
                    record, slot_judgement,
                    self._recover_legacy_adoption(
                        record, expected_token=expected_token,
                        expected_record_sha256=expected_record_sha256,
                        expected_token_explicit=expected_token_explicit,
                    ), keep_slot=keep_slot, stop_record_before=stop_record_before,
                )
            if expected_record_sha256 is not None:
                raise AgentDeliveryError(
                    "--expected-record-sha256 requires --recover-legacy-adoption, --retire-dead-adoption, or --retire-dead-native"
                )
            recovery = self._dead_adoption_stop_recovery(record)
            try:
                # A sessionless stop claims a session (#2731), so it
                # holds the identity lock from before any pane lock
                # through archival, exactly as back-fill apply does:
                # neither can claim a session the other just took.
                capture_lock = (record.native_session is None
                                and record.harness != "unknown"
                                and record.adapter != "turn-runner")
                with (self._identity_transaction() if capture_lock else nullcontext()):
                    # Recheck under the identity lock, as Rust does.
                    if capture_lock and self._load_expected(
                            name, record.token).to_document() != record.to_document():
                        raise AgentDeliveryError(
                            f"agent {name!r} record changed before stop")
                    stopped = self._stop_runtime(
                        record, expected_token=expected_token,
                        expected_token_explicit=expected_token_explicit,
                        discard_queued_input=discard_queued_input,
                    )
                return self._remove_slot_after_retire(
                    record, slot_judgement, stopped,
                    keep_slot=keep_slot, stop_record_before=stop_record_before,
                )
            except HerdrRunError as exc:
                if recovery is not None and exc.recovery_action is None:
                    _with_recovery(exc, recovery)
                raise

    def _stop_runtime(
        self, record: AgentRecord, *, expected_token: str | None,
        expected_token_explicit: bool,
        discard_queued_input: bool = False,
    ) -> dict[str, object]:
        """Run ordinary runtime retirement under the caller's name lock."""
        name = record.name
        if (record.adapter == "herdr-foreign" and record.pane_id is not None
                and not any(pane.pane_id == record.pane_id for pane in self.client.panes())):
            closed = self._closed_foreign_target(record)
            if closed is not None:
                return self._archive_closed_foreign(record, *closed)
        if record.adapter == "herdr-foreign":
            # This registry owns only delivery state.  Revalidate and retain
            # one final snapshot, but never close, rename, signal, or
            # otherwise mutate the adopted runtime.
            def inspect_foreign() -> tuple[str, AgentPaneInfo, Pane]:
                presentations = [
                    pane for pane in self.client.panes()
                    if pane.pane_id == record.pane_id
                ]
                if len(presentations) != 1:
                    raise AgentDeliveryError(
                        f"refusing to unregister adopted agent {name!r}: "
                        f"expected one recorded pane, found {len(presentations)}"
                    )
                presentation = presentations[0]
                if presentation.workspace_id != record.workspace_id:
                    raise AgentDeliveryError(
                        f"refusing to unregister adopted agent {name!r}: "
                        "recorded presentation workspace changed"
                    )
                info = self.client.pane_info(presentation.pane_id)
                if (info.pane_id != record.pane_id
                        or info.workspace_id != record.workspace_id
                        or os.path.realpath(info.cwd) != os.path.realpath(record.cwd)):
                    raise AgentDeliveryError(
                        f"refusing to unregister adopted agent {name!r}: "
                        "recorded pane, workspace, or cwd changed"
                    )
                shell_identity = record.foreign_shell_identity
                if shell_identity is None:
                    error = AgentDeliveryError(
                        f"refusing to unregister adopted agent {name!r}: "
                        "legacy record has no identity-bound pane shell"
                    )
                    if (presentation.tab_id == record.tab_id and info.agent is None
                            and info.session_agent is None and info.session_value is None):
                        recovery = self._legacy_stop_recovery(record)
                        if recovery is not None:
                            error = _with_recovery(error, recovery)
                    raise error
                if self.client.pane_shell_identity(info.pane_id) != shell_identity:
                    raise AgentDeliveryError(
                        f"refusing to unregister adopted agent {name!r}: "
                        "recorded pane shell generation changed"
                    )
                if info.agent is None:
                    # A live agent is pinned by its harness and, when one was
                    # reported, native session.  A returned shell has no such
                    # process identity, so its recorded tab remains part of
                    # the fallback proof.  This still lets an operator
                    # unregister a fully revalidated live agent after moving
                    # its pane between tabs in the same workspace.
                    if presentation.tab_id != record.tab_id:
                        raise AgentDeliveryError(
                            f"refusing to unregister adopted agent {name!r}: "
                            "recorded tab changed while the agent was absent"
                        )
                    if info.session_agent is not None or info.session_value is not None:
                        raise AgentDeliveryError(
                            f"refusing pane {info.pane_id}: absent agent has "
                            "native session identity"
                        )
                    if not self.client.pane_is_same_idle_shell(
                        info.pane_id, shell_identity
                    ):
                        raise AgentDeliveryError(
                            f"refusing pane {info.pane_id}: absent agent is not "
                            "at the recorded identity-bound idle shell process group"
                        )
                    return "absent", info, presentation
                return "live", self._checked(record), presentation

            state, info, presentation = inspect_foreign()
            output = self._bounded_terminal_text(
                info.pane_id, operation="unregistering"
            )
            try:
                final_state, final_info, final_presentation = inspect_foreign()
            except (AgentDeliveryError, HerdrRunError) as exc:
                raise AgentDeliveryError(
                    f"refusing to unregister adopted agent {name!r}: "
                    "runtime identity could not be reverified after output capture"
                ) from exc
            if (
                final_state,
                final_info.pane_id,
                final_info.workspace_id,
                os.path.realpath(final_info.cwd),
                final_info.agent,
                final_info.session_agent,
                final_info.session_value,
                final_presentation.tab_id,
                final_presentation.workspace_id,
            ) != (
                state,
                info.pane_id,
                info.workspace_id,
                os.path.realpath(info.cwd),
                info.agent,
                info.session_agent,
                info.session_value,
                presentation.tab_id,
                presentation.workspace_id,
            ):
                raise AgentDeliveryError(
                    f"refusing to unregister adopted agent {name!r}: "
                    "runtime identity changed during output capture"
                )
            archive, destination = self._archive_destination(record)
            agent._atomic_json(str(self._directory(name) / "output.json"),
                               {"text": output, "captured_at": time.time(),
                                "pane_id": record.pane_id})
            try:
                persisted_state, persisted_info, persisted_presentation = inspect_foreign()
            except (AgentDeliveryError, HerdrRunError) as exc:
                raise AgentDeliveryError(
                    f"refusing to unregister adopted agent {name!r}: "
                    "runtime identity could not be reverified before archival"
                ) from exc
            if (
                persisted_state,
                persisted_info.pane_id,
                persisted_info.workspace_id,
                os.path.realpath(persisted_info.cwd),
                persisted_info.agent,
                persisted_info.session_agent,
                persisted_info.session_value,
                persisted_presentation.tab_id,
                persisted_presentation.workspace_id,
            ) != (
                state,
                info.pane_id,
                info.workspace_id,
                os.path.realpath(info.cwd),
                info.agent,
                info.session_agent,
                info.session_value,
                presentation.tab_id,
                presentation.workspace_id,
            ):
                raise AgentDeliveryError(
                    f"refusing to unregister adopted agent {name!r}: "
                    "runtime identity changed before archival"
                )
            native_warning = self._last_chance_native_session(record, persisted_info)
            record.lifecycle = "stopped"
            self._save(record)
            self._move_to_archive(name, destination, archive)
            stopped_foreign: dict[str, object] = {"name": name, "archive": str(destination),
                    "pane_closed": False, "tab_closed": False,
                    "runtime_preserved": True}
            if native_warning is not None:
                stopped_foreign["native_session_warning"] = native_warning
            return stopped_foreign
        panes = self.client.panes()
        if (record.adapter == "herdr" and record.lifecycle in ("running", "stopping")
                and record.pane_id is not None):
            recorded = [pane for pane in panes if pane.pane_id == record.pane_id]
            if len(recorded) == 1:
                observed = self.client.pane_info(record.pane_id)
                if observed.agent is None:
                    # Running or half-stopped (#3050): the exact shell
                    # proof inside decides, under this lifecycle lock.
                    return self._retire_managed_dead(
                        record, expected_token=expected_token,
                        expected_token_explicit=expected_token_explicit,
                    )
        tab_closed: bool | None = False
        owned = [pane for pane in panes if pane.tab_id == record.tab_id]
        if record.pane_id is None and record.lifecycle == "launch_failed" and len(owned) == 1:
            # Recover an older partial allocation only when its unique root
            # still identifies an unclaimed shell in the recorded directory.
            info = self.client.pane_info(owned[0].pane_id)
            if (info.agent is None and info.workspace_id == record.workspace_id
                    and os.path.realpath(info.cwd) == os.path.realpath(record.cwd)):
                record.pane_id = owned[0].pane_id
                self._save(record)
        if any(pane.pane_id == record.pane_id and pane.tab_id != record.tab_id for pane in panes):
            raise AgentDeliveryError("refusing to archive an agent whose pane moved to another tab")
        if owned:
            if len(owned) != 1 or owned[0].pane_id != record.pane_id or owned[0].workspace_id != record.workspace_id:
                raise AgentDeliveryError("refusing to close a tab whose pane ownership changed")
        archive, destination = self._archive_destination(record)
        harness_ended: bool | None = None
        discarded_queued_input: list[str] = []
        native_session_warning: str | None = None
        if owned:
            if (record.adapter in ("herdr-pane", "herdr-relay") or record.lifecycle == "running"
                    or self.client.pane_info(owned[0].pane_id).agent is not None):
                self._checked_or_failed_pane_report(record, owned[0].pane_id)
            try:
                output = self.client.read(owned[0].pane_id, source="recent-unwrapped", lines=5000)
                if not output:
                    output = self.client.read(owned[0].pane_id, source="recent", lines=5000)
                agent._atomic_json(str(self._directory(name) / "output.json"),
                                   {"text": output, "captured_at": time.time(), "pane_id": record.pane_id})
            except HerdrRunError as exc:
                raise AgentDeliveryError(f"cannot preserve terminal output before stop: {exc}") from exc
            # Closing this pane drops the harness's queued UI inputs with
            # no replay (#2045): refuse while any are present unless the
            # caller explicitly discards them.
            from agentctl.queued_input import check_queued_ui_input
            discarded_queued_input = check_queued_ui_input(
                name, record.harness, output, discard_queued_input)
            # Output capture can involve another control round trip. Recheck
            # the owned native identity before acting on that pane again.
            if (record.adapter in ("herdr-pane", "herdr-relay") or record.lifecycle == "running"
                    or self.client.pane_info(owned[0].pane_id).agent is not None):
                self._checked_or_failed_pane_report(record, owned[0].pane_id)
            # #2731: last-chance capture before the pane close ends the evidence.
            try:
                stop_info = self.client.pane_info(owned[0].pane_id)
            except HerdrRunError:
                stop_info = None
            native_session_warning = self._last_chance_native_session(record, stop_info)
            record.lifecycle = "stopping"
            self._save(record)
            assert record.pane_id is not None
            # Muse records whether its session ended cleanly, and closing the pane kills it
            # mid-session: its next resume then reports the previous run ended abnormally.
            # Ask it to exit first; the pane close below ends whatever is left.
            identity = record.harness_anchor or record.custom_process_identity
            if record.harness == "muse" and identity is not None:
                harness_ended = self.client.end_harness(identity, _HARNESS_END_GRACE)
            self.client.close_pane(record.pane_id)
            # Closing the pane isn't a death certificate for Claude Code
            # (#3194 headless-session-writers): the launcher sat in the
            # pane's group while the native process ran in its own systemd
            # scope, caught the hangup, and held ``--session-id`` through a
            # headless start made 125 ms later, whose wrapper then refused a
            # second writer five times. Wait a bounded time for the pinned
            # harness and the session's writers, and report what the kernel
            # proves as ``harness_exited``, the way the Muse path above does.
            # Nothing pinned and no session named proves nothing, so that
            # stop keeps saying nothing.
            if record.harness == "claude":
                sessions = _sessions_with_writers(record)
                if identity is not None or sessions:
                    harness_ended = self.client.wait_harness_exit(
                        identity, sessions, _CLAUDE_EXIT_WAIT)
            try:
                tab_closed = not any(pane.tab_id == record.tab_id for pane in self.client.panes())
            except HerdrRunError:
                tab_closed = None
        if not owned:
            native_session_warning = self._last_chance_native_session(record, None)
        record.lifecycle = "stopped"
        self._save(record)
        self._move_to_archive(name, destination, archive)
        stopped: dict[str, object] = {
            "name": name, "archive": str(destination), "pane_closed": bool(owned),
            "tab_closed": tab_closed,
        }
        if harness_ended is not None:
            stopped["harness_exited"] = harness_ended
        if discarded_queued_input:
            stopped["discarded_queued_input"] = discarded_queued_input
        if native_session_warning is not None:
            stopped["native_session_warning"] = native_session_warning
        return stopped

    def _closed_foreign_target(self, record: AgentRecord) -> tuple[str, str] | None:
        """The doctor finding and Herdr's refusal when Herdr positively reports the
        adopted record's workspace or pane as not found; ``None`` when it may exist."""
        probes: builtins.list[Callable[[], object]] = []
        if record.workspace_id is not None:
            workspace = record.workspace_id
            probes.append(lambda: self.client.tab_labels(workspace))
        if record.pane_id is not None:
            pane = record.pane_id
            probes.append(lambda: self.client.pane_info(pane))
        for probe in probes:
            try:
                probe()
            except HerdrUnavailable as exc:
                missing = _missing_target(exc)
                if missing is not None:
                    return missing, str(exc)
        return None

    def _archive_closed_foreign(
        self, record: AgentRecord, missing: str, detail: str,
    ) -> dict[str, object]:
        """Archive an adopted record whose runtime Herdr reports closed; nothing is closed.

        There is no pane left to capture or revalidate, so the reason is kept beside the
        record as ``stop.json``.
        """
        name = record.name
        archive, destination = self._archive_destination(record)
        agent._atomic_json(str(self._directory(name) / "stop.json"), {
            "source": missing, "detail": detail, "stopped_at": time.time(),
            "pane_id": record.pane_id, "workspace_id": record.workspace_id,
        })
        native_warning = self._last_chance_native_session(record, None)
        record.lifecycle = "stopped"
        self._save(record)
        self._move_to_archive(name, destination, archive)
        stopped: dict[str, object] = {"name": name, "archive": str(destination),
                "pane_closed": False, "tab_closed": False, "source": missing}
        if native_warning is not None:
            stopped["native_session_warning"] = native_warning
        return stopped

    # Rename journals reserve both names until the rename is complete.

    def _renames_dir(self) -> Path:
        return self.registry / ".renames"

    def _rename_journals(self) -> builtins.list[dict[str, object]]:
        """Read every pending rename journal; an unreadable one refuses."""
        directory = self._renames_dir()
        if not directory.exists():
            return []
        agent._validate_private_directory(str(directory), "rename journal directory")
        journals: list[dict[str, object]] = []
        for path in sorted(directory.iterdir()):
            if path.name.startswith("."):
                continue  # an atomic writer's temporary file
            if path.name == registry_layout.RENAMES_TRIPWIRE:
                continue  # stops builds older than registry layout 2, not this one
            if not path.name.endswith(".json"):
                raise AgentDeliveryError(f"unexpected entry in rename journal directory: {agent.display_path(str(path))}")
            value = agent._read_queue_json(str(path), "rename journal", require_private=True)
            journals.append(_validate_rename_journal(value, path))
        return journals

    def _refuse_pending_rename(self, *names: str) -> None:
        # Rename first, as the Rust edition checks them, so a name
        # claimed by both journals names the same reason either way.
        for journal in self._rename_journals():
            if journal["old"] in names or journal["new"] in names:
                raise _with_recovery(AgentDeliveryError(
                    f"rename of {journal['old']!r} to {journal['new']!r} is incomplete; "
                    f"rerun `agentctl rename {journal['old']} {journal['new']}`"
                ), RecoveryAction(
                    "rename", name=cast(str, journal["old"]),
                    rename_to=cast(str, journal["new"]), token=cast(str, journal["token"]),
                ), stop_reason=f"rename of {journal['old']!r} to {journal['new']!r} is incomplete")
        from agentctl.revive import refuse_pending
        refuse_pending(self, names)

    def _write_rename_journal(self, journal: dict[str, object]) -> None:
        directory = self._renames_dir()
        if not directory.exists():
            directory.mkdir(mode=0o700)
            # Publish the new directory entry before any runtime change relies on it.
            agent._fsync_dir(str(self.registry))
        agent._validate_private_directory(str(directory), "rename journal directory")
        path = directory / f"{journal['token']}.json"
        if os.path.lexists(path):
            raise AgentDeliveryError(f"a rename journal already exists: {agent.display_path(str(path))}")
        agent._atomic_json(str(path), journal)

    def _remove_rename_journal(self, journal: dict[str, object]) -> None:
        directory = self._renames_dir()
        os.unlink(directory / f"{journal['token']}.json")
        agent._fsync_dir(str(directory))

    @contextmanager
    def _queue_locks(self, directory_name: str) -> Iterator[None]:
        """Hold one existing queue's delivery and binding locks, in drain's order.

        A queue is created by the first send, under the name lock the caller holds, so
        a missing queue has nothing to exclude; it is never created here.
        """
        queue = self._directory(directory_name) / "queue"
        if not queue.is_dir():
            yield
            return
        held_flocks: list[tuple[int, bool]] = []
        try:
            for lock_name, purpose in ((".delivery.lock", "queue delivery lock"),
                                       (".binding.lock", "queue binding lock")):
                descriptor = agent._open_private_lock(str(queue / lock_name), purpose)
                took = agent._acquire_flock(descriptor)
                held_flocks.append((descriptor, took))
            yield
        finally:
            for descriptor, took in reversed(held_flocks):
                agent._release_flock(descriptor, took)
                os.close(descriptor)

    def anchor(
        self, name: str, *, replace: bool = False, session: str | None = None,
    ) -> dict[str, object]:
        """Pin the terminal and harness process an operator has confirmed for NAME.

        The pinned process's command line becomes the record's launch spec. ``session``
        names its native conversation when Herdr does not report one, for example a
        Claude agent anchoring itself with ``$CLAUDE_CODE_SESSION_ID``.
        """
        if session is not None and (not session or "\0" in session):
            raise AgentDeliveryError("native session id must be nonempty and contain no NUL")
        with self._lock(name):
            with self._identity_transaction():
                record = self._load(name)
                self._refuse_pinned_record("anchor", record)
                migrated_from = None
                if record._nested_storage is not None:
                    # Anchors live only in flat schema-1 records, so the record is rewritten
                    # in that format. An asserted session must not become an observed one.
                    # Keys a newer agentctl added to the nested row describe that schema, and the
                    # flat record may know the same name, so they are not carried over (#813).
                    migrated_from = record._nested_storage.get("schema")
                    if record._session_source == "asserted":
                        record.goal_session_id = record.session_value or record.goal_session_id
                        record.session_agent = record.session_value = None
                    record._nested_storage = None
                    record._session_source = None
                if record.adapter in ("herdr-pane", "herdr-relay"):
                    return self._anchor_custom_spec(record, replace, session, migrated_from)
                if record.adapter not in ("herdr", "herdr-foreign"):
                    raise AgentDeliveryError(
                        "anchor applies to native, adopted, and custom-pane Herdr agents"
                    )
                if record.pane_id is None:
                    raise AgentDeliveryError(f"agent {name!r} has no confirmed pane")
                with self._pane_lock(record.pane_id):
                    info = self._checked(record)
                    harness = self.client.harness_identity(record.pane_id, record.harness)
                    if harness is None:
                        raise AgentDeliveryError(
                            f"cannot pin the {record.harness} process of pane {record.pane_id}: "
                            "an anchor needs the harness to be the pane's only foreground "
                            "process; wait until it is idle at its prompt and run anchor "
                            "again, or stop it and start a new agent"
                        )
                    changed = (record.terminal_id not in (None, info.terminal_id)
                               or record.harness_anchor not in (None, harness))
                    if changed and not replace:
                        raise AgentDeliveryError(
                            f"agent {name!r} is anchored to a different terminal or harness "
                            "process, so the pane may hold another program; inspect it, "
                            "then rerun with --replace"
                        )
                    owner = self._claim_owner(record.pane_id, info.terminal_id, exclude=name)
                    if owner is not None:
                        raise AgentDeliveryError(
                            f"pane {record.pane_id} is already registered as {owner!r}"
                        )
                    previous = {
                        "terminal_id": record.terminal_id,
                        "harness_pid": (None if record.harness_identity is None
                                        else record.harness_identity.pid),
                    }
                    record.terminal_id = info.terminal_id
                    record.harness_identity = harness
                    record.anchor_rule = ANCHOR_RULE
                    label: str | None = None
                    if record.workspace_id is not None:
                        try:
                            label = self.client.workspace_label(record.workspace_id)
                        except HerdrRunError:
                            label = None
                    spec = self._captured_launch_spec(
                        record, harness, source="anchor", workspace_label=label, session=session,
                    )
                    if spec is not None or changed:
                        if spec is None:
                            _record_checked_session(
                                record, _spec_native_session(record),
                                _spec_native_source(record) or "asserted")
                        # A replaced harness makes an older spec describe another program.
                        record.set_launch_spec(spec)
                    elif session is not None:
                        raise AgentDeliveryError(
                            f"cannot read the command line of the {record.harness} process of "
                            f"pane {record.pane_id}, so --session-id cannot be recorded"
                        )
                    _record_checked_session(record, session)
                    self._save(record)
                    current = record.launch_spec
                    return {
                        "name": name, "pane_id": record.pane_id,
                        "terminal_id": record.terminal_id, "harness_pid": harness.pid,
                        "replaced": changed, "previous": previous,
                        "migrated_from": migrated_from,
                        "launch_spec_source": None if current is None else current["source"],
                    }

    def _promote_relay(self, record: AgentRecord) -> dict[str, object]:
        """Promote a relay launch whose harness, pinned when it started, runs behind the relay.

        Herdr cannot see through the relay, so the proof is agentctl's own: the pinned process
        is alive, the relay pane still runs it, and Herdr's screen rules read that harness.
        """
        identity = record.custom_process_identity
        if not record.pane_id or not record.tab_id or not record.workspace_id or identity is None:
            raise AgentDeliveryError(
                f"agent {record.name!r} has no recorded pane, tab, workspace, or pinned process"
            )
        with self._pane_lock(record.pane_id):
            if self.client.process_liveness(identity) != "alive":
                raise AgentDeliveryError(
                    f"the {record.harness} process pinned at launch of {record.name!r} is not "
                    "provably alive"
                )
            promoted = copy.copy(record)
            promoted.lifecycle, promoted.error = "running", None
            info = self._checked(promoted)
            owner = self._claim_owner(record.pane_id, info.terminal_id, exclude=record.name)
            if owner is not None:
                raise AgentDeliveryError(f"pane {record.pane_id} is already registered as {owner!r}")
            promoted.terminal_id = info.terminal_id
            promoted.pane_reported_by_agentctl = True
            self._save(promoted)
            result = self._status_record(promoted)
            result["promoted"] = True
            return result

    def _anchor_custom_spec(
        self, record: AgentRecord, replace: bool, session: str | None, migrated_from: object,
    ) -> dict[str, object]:
        """Record the launch spec of a custom pane from the process pinned at its launch.

        A Muse pane or a root slot relay pins its harness process when it starts, so there is
        nothing to re-pin; this only reads that same process generation's command line, which
        backfills a spec for a record written before launch specs existed.
        """
        identity = record.custom_process_identity
        if record.pane_id is None or identity is None:
            raise AgentDeliveryError(
                f"agent {record.name!r} has no process pinned at launch to read a launch spec from"
            )
        if record.lifecycle not in ("running", "launch_failed"):
            raise AgentDeliveryError(f"agent {record.name!r} is {record.lifecycle}, not running")
        with self._pane_lock(record.pane_id):
            if self.client.process_liveness(identity) != "alive":
                if not replace:
                    raise AgentDeliveryError(
                        f"the {record.harness} process pinned at launch of {record.name!r} is not "
                        "provably alive; revive it instead"
                    )
                return self._anchor_resumed_custom(record, session, migrated_from, identity)
            label: str | None = None
            if record.workspace_id is not None:
                try:
                    label = self.client.workspace_label(record.workspace_id)
                except HerdrRunError:
                    label = None
            spec = self._captured_launch_spec(
                record, identity, source="anchor", workspace_label=label, session=session,
            )
            if spec is None:
                raise AgentDeliveryError(
                    f"cannot read the command line of the {record.harness} process pinned at "
                    f"launch of {record.name!r}"
                )
            record.set_launch_spec(spec)
            _record_checked_session(record, session)
            self._save(record)
            return {
                "name": record.name, "pane_id": record.pane_id,
                "terminal_id": record.terminal_id, "harness_pid": identity.pid,
                "replaced": False,
                "previous": {"terminal_id": record.terminal_id, "harness_pid": identity.pid},
                "migrated_from": migrated_from, "launch_spec_source": "anchor",
            }

    def _anchor_resumed_custom(
        self, record: AgentRecord, session: str | None, migrated_from: object,
        old: CustomProcessIdentity,
    ) -> dict[str, object]:
        """Re-pin a custom pane to the Muse or Claude process an operator resumed
        by hand in the recorded pane after a reboot (`anchor --replace`). The
        candidate must be the pane's foreground (or relay) process, in the
        recorded cwd, running the recorded launch argv plus one appended
        resume selector; that session becomes the native session. Anything
        else stays refused, as does a dead pin without `--replace`.
        """
        def refusal(detail: str) -> AgentDeliveryError:
            return AgentDeliveryError(
                f"cannot re-pin {record.name!r} to a resumed process: {detail}; revive it instead"
            )

        if record.harness not in ("muse", "claude"):
            raise refusal("only a resumed Muse or Claude process can be pinned")
        assert record.pane_id is not None
        info = self.client.pane_info(record.pane_id)
        if (
            os.path.realpath(info.cwd) != os.path.realpath(record.cwd)
            or (record.workspace_id is not None and record.workspace_id != info.workspace_id)
            or (record.tab_id is not None and info.tab_id is not None and record.tab_id != info.tab_id)
        ):
            raise refusal("the pane is not in the recorded cwd, tab, or workspace")

        def discover() -> CustomProcessIdentity | None:
            if record.adapter == "herdr-relay":
                return self.client.relay_process(record.pane_id)  # type: ignore[arg-type]
            return self.client.harness_identity(record.pane_id, record.harness)  # type: ignore[arg-type]

        candidate = discover()
        if candidate is None or candidate == old or self.client.process_liveness(candidate) != "alive":
            raise refusal("the foreground process is not provably alive")
        argv = self.client.process_command_line(candidate)
        if not argv or not launch_spec.program_matches(record.harness, argv[0]):
            raise refusal("the foreground program is not the recorded harness")
        recorded: list[str] = []
        if record.launch_spec is not None:
            spec_argv = record.launch_spec.get("argv")
            if isinstance(spec_argv, list):
                recorded = [value for value in spec_argv if isinstance(value, str)]
        if not recorded:
            recorded = list(record.arguments)
        if not recorded:
            raise refusal("the record holds no launch argv to compare against")
        try:
            value = launch_spec.resumed_session(record.harness, recorded, list(argv[1:]))
        except AgentDeliveryError:
            raise refusal("the foreground argv is not the recorded argv resumed") from None
        # Every selector counts (#1603 agentctl-orphaned-harness),
        # the spec being replaced included: a hand-resumed pin is not
        # the authorised new-conversation rebind.
        known = [
            session,
            *(held for _field, held in _recorded_session_selectors(record)),
        ]
        if any(item is not None and item != value for item in known):
            raise refusal("the resumed session contradicts the recorded session")
        if (
            discover() != candidate
            or self.client.process_command_line(candidate) != argv
            or self.client.process_liveness(candidate) != "alive"
        ):
            raise refusal("the foreground process changed while it was checked")
        owner = self._claim_owner(record.pane_id, info.terminal_id, exclude=record.name)
        if owner is not None:
            raise AgentDeliveryError(f"pane {record.pane_id} is already registered as {owner!r}")
        label: str | None = None
        if record.workspace_id is not None:
            try:
                label = self.client.workspace_label(record.workspace_id)
            except HerdrRunError:
                label = None
        spec = launch_spec.build(
            source="anchor", captured_at=time.time(), harness=record.harness,
            executable=argv[0], argv=argv[1:], cwd=record.cwd, profile=record.profile,
            environment_names=record.environment_names, slot=record.slot,
            slot_project=record.slot_project, slot_isolation=record.slot_isolation,
                        slot_path=record.slot_path, slot_checkout_alias=record.slot_checkout_alias,
            workspace_label=label, native_session=(value, "argv"),
        )
        previous = {"terminal_id": record.terminal_id, "harness_pid": old.pid}
        record.terminal_id = info.terminal_id
        record.custom_process_identity = candidate
        record.native_session = _native_session(record.harness, value, "observed")
        record.session_agent = record.harness if record.session_value is not None else None
        if record.lifecycle == "launch_failed":
            record.lifecycle, record.error = "running", None
        record.set_launch_spec(spec)
        self._save(record)
        return {
            "name": record.name, "pane_id": record.pane_id,
            "terminal_id": record.terminal_id, "harness_pid": candidate.pid,
            "replaced": True, "previous": previous,
            "migrated_from": migrated_from, "launch_spec_source": "anchor",
        }

    def anchor_new_conversation(
        self, name: str, session: str, pending: str = "refuse",
    ) -> dict[str, object]:
        """Explicitly rebind a record to a NEW conversation in its live pane
        (#987, `anchor --replace --session-id NEW --new-conversation`). The
        foreground process must be the recorded harness, in the recorded
        cwd, running the recorded argv apart from its resume tail; the old
        session is kept in the record's history.

        Routing stays on the pane and its pinned process unless the pane
        itself reports the new session. When the delivery target changes all
        the same, the queue is rebound to it before the record is saved
        (#1020 agentctl-rebind-queue-target). Prompts still queued for the old
        conversation are listed, and the rebind refuses unless ``pending`` is
        ``deliver``; this edition cannot cancel queued prompts.
        """
        if not session or "\0" in session:
            raise AgentDeliveryError("native session id must be nonempty and contain no NUL")
        if pending not in ("refuse", "deliver", "cancel"):
            raise AgentDeliveryError(f"unknown pending choice {pending!r}")
        with self._lock(name), self._identity_transaction():
            record = self._load(name)
            self._refuse_pinned_record("anchor new conversation", record)
            old_target = record.target() if record.pane_id else None
            migrated = None
            if record._nested_storage is not None:
                migrated = record._nested_storage.get("schema")
                record._nested_storage = None
                record._session_source = None

            def refusal(detail: str) -> AgentDeliveryError:
                return AgentDeliveryError(f"cannot rebind {name!r} to a new conversation: {detail}")

            if record.pane_id is None:
                raise refusal("the record has no pane")
            # The rebind below takes the queue's delivery and binding
            # locks, so both are held before the pane (#2640): waiting
            # for them under the pane would deadlock against a drain or
            # a move holding delivery and waiting for this pane, with
            # no bound on either wait.  The queue is prepared first, as
            # the rebind would, so a queue created meanwhile cannot
            # slip its locks in after the pane.
            agent._prepare(self._queue(record.name))
            with self._queue_locks(record.name), self._pane_lock(record.pane_id):
                info = self.client.pane_info(record.pane_id)
                if (os.path.realpath(info.cwd) != os.path.realpath(record.cwd)
                        or (record.terminal_id is not None and info.terminal_id != record.terminal_id)):
                    raise refusal("the pane is not in the recorded cwd or terminal")
                candidate = (self.client.relay_process(record.pane_id) if record.adapter == "herdr-relay"
                             else self.client.harness_identity(record.pane_id, record.harness))
                if candidate is None or self.client.process_liveness(candidate) != "alive":
                    raise refusal("the foreground process is not provably alive")
                argv = self.client.process_command_line(candidate)
                if not argv or not launch_spec.program_matches(record.harness, argv[0]):
                    raise refusal("the foreground program is not the recorded harness")
                recorded: list[str] = []
                if record.launch_spec is not None:
                    spec_argv = record.launch_spec.get("argv")
                    if isinstance(spec_argv, list):
                        recorded = [value for value in spec_argv if isinstance(value, str)]
                if not recorded:
                    recorded = list(record.arguments)
                try:
                    same = launch_spec.same_launch_rest(record.harness, recorded, list(argv[1:]))
                except Exception:
                    same = False
                if not recorded or not same:
                    raise refusal("the foreground argv is not the recorded argv apart from its resume tail")
                queue = self._queue(name)
                waiting = agent.pending_prompts(queue)
                if waiting and pending == "cancel":
                    raise refusal(
                        "this edition cannot cancel queued prompts; run the Rust edition "
                        "with --cancel-pending, or pass --deliver-pending"
                    )
                if waiting and pending == "refuse":
                    now = time.time() * 1000
                    listed = ", ".join(
                        identifier if queued_at is None
                        else f"{identifier} (queued {_format_age((now - queued_at) / 1000)} ago)"
                        for identifier, queued_at in waiting
                    )
                    raise refusal(
                        f"{len(waiting)} prompt(s) queued for the old conversation still wait: "
                        f"{listed}; pass --deliver-pending to deliver them to the new "
                        "conversation, or --cancel-pending to cancel them"
                    )
                # Any selector may be the only copy of an old id: a v2
                # asserted session lives in the goal field alone, and this
                # rebind also repairs selectors that disagree, so every
                # distinct former id enters the history, not the first
                # selector alone (#1603 agentctl-orphaned-harness).
                selectors = _recorded_session_selectors(record)
                previous_session = selectors[0][1] if selectors else None
                former: list[str] = []
                for _field, held in selectors:
                    if held != session and held not in former:
                        former.append(held)
                if former:
                    history = record._unknown.setdefault("former_sessions", [])
                    if isinstance(history, list):
                        history.extend(held for held in former if held not in history)
                previous_pid = (record.harness_identity if record.custom_process_identity is None
                                else record.custom_process_identity)
                if record.adapter in ("herdr-pane", "herdr-relay"):
                    record.custom_process_identity = candidate
                else:
                    record.harness_identity = candidate
                    record.anchor_rule = 2
                record.terminal_id = info.terminal_id
                # Only a session the pane reports may pin routing; an asserted one leaves the
                # pane and its pinned process as the recipient.
                reported = info.session_agent == record.harness and info.session_value == session
                record.native_session = _native_session(
                    record.harness, session, "observed" if reported else "asserted")
                record.session_agent = record.harness if reported else None
                record.session_value = session if reported else None
                # Validation requires a recorded resume to agree with the native session (#948).
                if record.resume is not None:
                    record.resume = session
                # A bound or v3-decoded goal session moves with the
                # conversation (#1603 agentctl-orphaned-harness): left
                # behind, it vetoes every relaunch and any checked read
                # of a pane reporting the new session. Only an existing
                # pin moves, as with resume; an observed record gains no
                # asserted pin here.
                if record.goal_session_id is not None:
                    record.goal_session_id = session
                # A wrapper session naming the old conversation is in
                # the history above (#2731); left beside the new native
                # it would make the rebound record disagree. It is
                # cleared, not moved: no wrapper runs the new pane.
                if _headless_session(record) not in (None, session):
                    _clear_headless_session(record)
                record._unknown.pop("native_session_unknown", None)
                if record.lifecycle == "launch_failed":
                    record.lifecycle, record.error = "running", None
                label: str | None = None
                if record.workspace_id is not None:
                    try:
                        label = self.client.workspace_label(record.workspace_id)
                    except HerdrRunError:
                        label = None
                try:
                    named = launch_spec.resumed_session(record.harness, recorded, list(argv[1:]))
                    source = "argv" if named == session else "asserted"
                except Exception:
                    source = "asserted"
                record.set_launch_spec(launch_spec.build(
                    source="anchor", captured_at=time.time(), harness=record.harness,
                    executable=argv[0], argv=argv[1:], cwd=record.cwd, profile=record.profile,
                    environment_names=record.environment_names, slot=record.slot,
                    slot_project=record.slot_project, slot_isolation=record.slot_isolation,
                        slot_path=record.slot_path, slot_checkout_alias=record.slot_checkout_alias,
                    workspace_label=label, native_session=(session, source),
                ))
                # Binding first, as a session follow does: an interruption leaves the record
                # naming the old target, and repeating the rebind accepts either binding.
                new_target = record.target()
                mismatch = agent.queue_binding_mismatch(queue, new_target)
                previous_binding = None if mismatch is None else mismatch[0]
                assert old_target is not None
                agent.rebind_queue_after(
                    queue, old_target, lambda: (new_target, None),
                    already_replacement=new_target, allow_legacy_workspace_binding=True,
                )
                if previous_binding is not None:
                    rebinds = record._unknown.setdefault("queue_rebinds", [])
                    if isinstance(rebinds, list):
                        rebinds.append({"previous": previous_binding, "at": time.time(),
                                        "reason": "new-conversation"})
                        del rebinds[:-8]
                self._save(record)
                return {
                    "name": name, "pane_id": record.pane_id,
                    "terminal_id": record.terminal_id, "harness_pid": candidate.pid,
                    "replaced": True,
                    "previous": {"harness_pid": None if previous_pid is None else previous_pid.pid,
                                 "session": previous_session},
                    "session": session,
                    "routing": "session" if reported else "pane",
                    "queue_rebound_from": previous_binding,
                    "pending": [{"message_id": identifier, "queued_at_ms": queued_at,
                                 "action": "kept"} for identifier, queued_at in waiting],
                    "migrated_from": migrated,
                    "launch_spec_source": "anchor",
                }

    def _scan_chat_bindings(
        self, name: str, tokens: set[str], explicit: Sequence[str | Path] = (),
    ) -> _RenameBindingScan:
        """Scan this registry's bridges for active bindings of the
        agent ``name``/``tokens`` (#2818 agentctl-rename-binding-guard):
        bridges registered for discovery in this registry, plus
        ``explicit`` state directories. A bridge whose bindings cannot
        be read refuses the scan; a registered bridge discovery cannot
        inspect (a ``bridges/`` entry or an index entry naming this
        registry) is reported unchecked, never as empty. A
        journal is unchecked, and unchecked here refuses: a rename
        must not proceed past bindings it cannot judge, a complete
        archive a claim still names included (#3085). Only complete
        and unclaimed is absent from discovery. The chat bindings themselves are the Rust
        bridge's; this edition only guards its rename against
        stranding them."""
        candidates, skipped, journaled = self._bridge_discovery_evidence()
        bridges: list[Path] = []

        def push(path: Path) -> None:
            canonical = Path(self._realpath_or_spelled(path))
            if canonical not in bridges:
                bridges.append(canonical)

        for state, _target in candidates:
            push(state)
        for named in explicit:
            try:
                canonical = Path(named).resolve(strict=True)
            except (OSError, RuntimeError, ValueError) as exc:
                raise AgentRefused(
                    f"rename refused: --bridge-state {agent.display_path(str(named))} "
                    f"cannot be read: {agent._shown_error(exc)}") from exc
            push(canonical)
        if journaled:
            named = ", ".join(
                f"{agent.display_path(str(path))} ({code} stage {stage})"
                for path, code, stage, _conflict in journaled)
            raise AgentRefused(
                "rename refused: unchecked chat bridges hold a deregistration "
                f"journal, so their bindings cannot be judged or written: {named}; "
                "finish or repair the deregistration, or remove the claim naming "
                "a complete archive, then rename")
        unchecked = [entry for entry in skipped
                     if Path(self._realpath_or_spelled(entry)) not in bridges]
        matched = self._read_rename_bindings(bridges, (name,), tokens)
        return _RenameBindingScan(bridges=bridges, unchecked=unchecked, matched=matched)

    def _read_rename_bindings(
        self, bridges: builtins.list[Path], names: tuple[str, ...], tokens: set[str],
    ) -> builtins.list[tuple[Path, dict[str, object]]]:
        """The active rename-owned bindings in exactly ``bridges``, each
        read one at a time under that bridge's standing state lock
        alone, so no two bridges' locks can deadlock and the read
        creates no lock file."""
        matched: list[tuple[Path, dict[str, object]]] = []
        for bridge in bridges:
            def journaled(bridge: Path = bridge) -> AgentRefused | None:
                evidence = _deregistration_evidence(bridge)
                if evidence is None:
                    return None
                return AgentRefused(
                    f"rename refused: unchecked chat bridge "
                    f"{agent.display_path(str(bridge))} holds a deregistration "
                    f"journal ({evidence[0]} stage {evidence[1]}), so its bindings "
                    "cannot be judged or written")

            if (error := journaled()) is not None:
                raise error
            if self._bridge_agent(bridge) is None:
                raise AgentRefused(
                    "rename refused: cannot read chat bindings in "
                    f"{agent.display_path(str(bridge))}: bridge state cannot be inspected")
            try:
                with _chat_state_read_lock(bridge):
                    document = _chat_bindings_document(bridge)
            except AgentRefused:
                raise
            except AgentDeliveryError as exc:
                raise AgentRefused(
                    "rename refused: cannot read chat bindings in "
                    f"{agent.display_path(str(bridge / 'thread-bindings.json'))}: "
                    f"{exc}") from exc
            if (error := journaled()) is not None:
                raise error
            if document is None:
                continue
            matched.extend(
                (bridge, binding) for binding in _chat_binding_rows(document)
                if binding["state"] == "active"
                and any(_chat_binding_matches(binding, name, tokens) for name in names))
        return matched

    def _apply_rename_bindings(
        self, bridge: Path, tokens: set[str], old: str, new: str, action: str,
        journal_id: str, targets: builtins.list[dict[str, object]] | None,
    ) -> builtins.list[str]:
        """Carry out one rename's binding action in one bridge on exactly
        the rows its journal scanned, as the Rust bridge applies it:
        ``move`` rewrites each still-active row's stored name, ``end``
        ends it with reason ``renamed``. A row someone else ended is
        left alone; a row this rename already applied is reported again
        with the same deterministic notice, so a chained rename never
        re-notices an earlier row. A journal written before targets
        were recorded falls back to active owned rows plus this
        journal's pending rows. The notice source is saved in the same
        atomic rewrite as the change. Returns the affected thread ids."""
        if self._bridge_agent(bridge) is None:
            raise AgentDeliveryError("bridge state cannot be inspected")
        with _chat_state_lock(bridge):
            document = _chat_bindings_document(bridge)
            if document is None:
                if targets:
                    raise AgentDeliveryError(
                        f"scanned chat binding {targets[0]['thread_id']} "
                        "no longer stands in this bridge")
                return []
            key = f"rename:{journal_id}"
            rows = _chat_binding_rows(document)
            if targets is not None:
                selected = []
                for target in targets:
                    row = next((binding for binding in rows
                                if _binding_is_target(binding, target)), None)
                    if row is None:
                        raise AgentDeliveryError(
                            f"scanned chat binding {target['thread_id']} "
                            "no longer stands in this bridge")
                    selected.append(row)
            else:
                selected = [
                    binding for binding in rows
                    if (binding["state"] == "active"
                        and _chat_binding_matches(binding, old, tokens))
                    or (isinstance(binding.get("pending_notice"), dict)
                        and cast(dict[str, object], binding["pending_notice"]).get("key") == key)]
            affected: list[str] = []
            notices: list[dict[str, object]] = []
            changed = False
            for binding in selected:
                pending = binding.get("pending_notice")
                pending = cast(dict[str, object], pending) if isinstance(pending, dict) else None
                already = (
                    (pending is not None and pending.get("key") == key)
                    or (action == "end" and targets is not None
                        and binding.get("ended_reason") == "renamed"))
                if binding["state"] != "active" and not already:
                    continue
                if pending is not None and pending.get("key") != key:
                    _queue_bang_post(bridge, {
                        "operation_id": pending["operation_id"],
                        "channel_id": binding["channel_id"],
                        "thread_id": binding["thread_id"],
                        "body": pending["body"],
                    })
                if action == "move":
                    if binding["state"] == "active" and binding["agent_name"] != new:
                        binding["agent_name"] = new
                        changed = True
                    body = (f"[agentctl] {old} was renamed to {new}. This thread is now "
                            f"bound to {new}; messages here go to {new}.")
                else:
                    if binding["state"] == "active":
                        binding["state"] = "ended"
                        binding["ended_reason"] = "renamed"
                        # Advisory display history (#3056), in the same
                        # atomic rewrite; a rerun ends no active row, so
                        # it never restamps an earlier ending.
                        binding["ended_at_millis"] = int(time.time() * 1000)
                        changed = True
                    body = (f"[agentctl] {old} was renamed to {new} and this thread's "
                            f"binding to {old} ended with the rename. Messages in this "
                            "thread now go to the coordinator.")
                notice: dict[str, object] = {
                    "operation_id": _rename_binding_operation_id(
                        str(binding["channel_id"]), str(binding["thread_id"]),
                        str(binding["root_message_id"]), journal_id, body),
                    "channel_id": binding["channel_id"],
                    "thread_id": binding["thread_id"],
                    "body": body,
                }
                source = {"key": key, "operation_id": notice["operation_id"], "body": body}
                if binding.get("pending_notice") != source:
                    binding["pending_notice"] = source
                    changed = True
                affected.append(str(binding["thread_id"]))
                notices.append(notice)
            if changed:
                document["schema"] = "agentctl-chat-bindings/v1"
                agent._atomic_json(str(bridge / "thread-bindings.json"), document)
            for notice in notices:
                _queue_bang_post(bridge, notice)
            return affected

    def _complete_rename_bindings(
        self, journal: dict[str, object], record: AgentRecord,
        fresh_scan: _RenameBindingScan | None = None,
        bridge_states: Sequence[str | Path] = (),
    ) -> tuple[dict[str, object], builtins.list[str], int]:
        """The binding step of a completing rename: apply the journal's
        action to its exact scanned rows, or — with no action — rescan
        exactly the scope this rename checked (the journal's, else the
        fresh scan, else discovery plus any bridge the rerun names), so
        explicit bridges never vanish. Returns ``(chat_bindings,
        unchecked, checked)``."""
        old, new = str(journal["old"]), str(journal["new"])
        tokens = {token for token in self._record_tokens(record.to_document()) if token}
        journal_token = journal.get("token")
        if isinstance(journal_token, str) and journal_token:
            tokens.add(journal_token)
        action = journal.get("bindings_action")
        if isinstance(action, str) and action in ("move", "end"):
            bridges = _journal_strings(journal, "binding_bridges")
            journal_targets = journal.get("binding_targets")
            threads: list[str] = []
            for bridge in bridges:
                targets = (
                    [cast(dict[str, object], row) for row in journal_targets
                     if isinstance(row, dict) and row.get("bridge") == bridge]
                    if isinstance(journal_targets, list) else None)
                try:
                    threads.extend(self._apply_rename_bindings(
                        Path(bridge), tokens, old, new, action,
                        str(journal["journal_id"]), targets))
                except Exception as exc:
                    raise AgentDeliveryError(
                        "rename incomplete: cannot apply chat bindings in "
                        f"{agent.display_path(bridge)}: {exc}; rerun the rename") from exc
            return ({"action": action, "threads": threads},
                    _journal_strings(journal, "bindings_unchecked"), len(bridges))
        if "binding_bridges" in journal:
            scoped: tuple[builtins.list[Path], builtins.list[str]] | None = (
                [Path(path) for path in _journal_strings(journal, "binding_bridges")],
                _journal_strings(journal, "bindings_unchecked"))
        elif fresh_scan is not None:
            scoped = (fresh_scan.bridges, [str(path) for path in fresh_scan.unchecked])
        else:
            scoped = None
        try:
            if scoped is not None:
                scoped_bridges, unchecked = scoped
            else:
                scan = self._scan_chat_bindings(new, tokens, bridge_states)
                scoped_bridges = scan.bridges
                unchecked = [str(path) for path in scan.unchecked]
            matched = self._read_rename_bindings(scoped_bridges, (old, new), tokens)
        except Exception as exc:
            # The rename itself is complete; a scan that cannot be
            # made is reported unchecked, never as no bindings.
            return ({"action": "none", "threads": []},
                    [f"binding scan at completion failed: {exc}"], 0)
        chat_bindings: dict[str, object] = {"action": "none", "threads": []}
        late = [str(binding["thread_id"]) for _bridge, binding in matched]
        if late:
            chat_bindings["late_threads"] = late
        return chat_bindings, unchecked, len(scoped_bridges)

    def rename(
        self, old: str, new: str, keep_alias: str | None = None, *,
        bindings: str = "refuse", bridge_states: Sequence[str | Path] = (),
    ) -> dict[str, object]:
        """Rename a live agent: registry entry, Herdr agent name and tab label together.

        With ``keep_alias`` (a duration such as ``14d``) the old name stays as
        an alias of the agent until it expires (#1777). ``bindings`` says
        what the rename does with the agent's active chat bindings
        (#2818 agentctl-rename-binding-guard): ``refuse`` refuses while
        any exists in a scanned bridge, ``move`` and ``end`` carry them
        through the rename journal. ``bridge_states`` names bridge state
        directories to scan beside the bridges registered for discovery.
        """
        if bindings not in ("refuse", "move", "end"):
            raise AgentDeliveryError(f"unknown bindings choice {bindings!r}")
        keep_alias_seconds = (
            parse_alias_duration(keep_alias) if keep_alias is not None else None
        )
        _name(old)
        _name(new)
        if old == new:
            raise AgentDeliveryError("rename needs two different names")
        first, second = sorted((old, new))
        # The chat-binding lock first, before the sorted name locks:
        # it stands from the binding scan through completion, so no
        # bind in either edition can land unscanned.
        with self._chat_binding_lock(), self._lock(first), self._lock(second):
            with self._identity_transaction():
                pending = [journal for journal in self._rename_journals()
                           if {journal["old"], journal["new"]} & {old, new}]
                if pending:
                    found = pending[0]
                    if len(pending) != 1 or (found["old"], found["new"]) != (old, new):
                        raise AgentDeliveryError(
                            f"rename of {found['old']!r} to {found['new']!r} is incomplete; "
                            f"rerun exactly `agentctl rename {found['old']} {found['new']}`"
                        )
                    # The journal's binding action is authoritative on a
                    # rerun; a different flag now would silently change
                    # the rename's terms mid-flight.
                    journal_action = found.get("bindings_action")
                    if journal_action not in ("move", "end"):
                        journal_action = None
                    if journal_action != (None if bindings == "refuse" else bindings):
                        flag = (f" --{journal_action}-bindings"
                                if isinstance(journal_action, str) else "")
                        raise AgentDeliveryError(
                            f"rename of {found['old']!r} to {found['new']!r} is incomplete; "
                            f"rerun exactly `agentctl rename {found['old']} "
                            f"{found['new']}{flag}`")
                    # This rerun owns its rename journal and no other
                    # pin, as in the Rust edition. A revive journal
                    # naming either name comes first: finishing the
                    # rename would move the record out from under
                    # the directory and exact bytes that journal
                    # pinned, and its completion could then prove
                    # neither. The sorted name locks and the identity
                    # transaction already stand, so no claimant can
                    # land a journal between this read and the move.
                    from agentctl.revive import journals as _revive_journals

                    for revive_journal in _revive_journals(self):
                        if revive_journal["name"] in (old, new):
                            held = str(revive_journal["name"])
                            raise AgentRefused(
                                f"rename refused: {held!r} also carries a "
                                "pending revive journal, which pins its "
                                f"exact record bytes; rerun `agentctl revive {held}` "
                                "to finish it first; nothing was changed")
                    if reserving := [journal
                                      for journal in self._restart_journals()
                                      if journal.names & {old, new}]:
                        sources = [journal.name for journal in reserving]
                        raise AgentRefused(
                            f"rename refused: {old!r} or {new!r} also carries "
                            "a pending restart journal (an interrupted "
                            f"restart, harness switch, or replace); rerun that "
                            f"restart, switch, or replace for "
                            f"{_journal_sources(sources)} with the same flags "
                            f"in the Rust edition first; "
                            f"{_rust_loser_remedy(sources)}; "
                            "nothing was changed")
                    departures = self._read_departures()
                    departures.require_clean()
                    if str(found["token"]) in departures.tokens:
                        raise AgentRefused(
                            f"rename refused: {old!r} is departing under a "
                            "departure marker for its current token; let the "
                            "departure settle first (rerun its stop in the "
                            "Rust edition, or clear the marker with "
                            f"`agentctl org departure cancel {old}`); "
                            "nothing was changed")
                    return self._finish_rename(
                        found, recovered=True, bridge_states=bridge_states)
                alias = self._read_alias(old)
                if alias is not None:
                    if time.time() >= _alias_time(alias, "expires"):
                        self._prune_alias(old)
                    else:
                        raise AgentDeliveryError(
                            f"{old!r} is an alias of {alias['new']!r} until "
                            f"{format_et(_alias_time(alias, 'expires'))}; rename {alias['new']} instead"
                        )
                self._refuse_live_alias(new)
                record = self._load(old)
                self._refuse_pinned_record("rename", record)
                self._refuse_reserved_name(new, "rename")
                if record._nested_storage is not None:
                    raise AgentDeliveryError(
                        f"agent {old!r} uses a nested record format; run `agentctl anchor {old}`, "
                        "which rewrites it as schema 1, then rename"
                    )
                if len(record.name_history) >= _MAX_NAME_HISTORY:
                    raise AgentDeliveryError(
                        f"agent {old!r} has been renamed {len(record.name_history)} times, the "
                        "most a record keeps; start a new agent instead"
                    )
                # A Muse pane (#3137) anchors on its pinned custom
                # process, and Herdr holds no agent name for it, so its
                # name is the registry entry and the tab label.
                if record.adapter not in ("herdr", "herdr-foreign", "herdr-pane") or record.lifecycle != "running":
                    raise AgentDeliveryError(
                        "rename supports running native, adopted and Muse Herdr agents"
                    )
                if record.pane_id is None or record.tab_id is None:
                    raise AgentDeliveryError(f"agent {old!r} has no confirmed pane and tab")
                if record.harness_anchor is None and record.custom_process_identity is None and not (
                        record.session_value is not None and record._session_source != "asserted"):
                    raise AgentDeliveryError(
                        f"agent {old!r} pins no harness process or observed session; "
                        f"check its pane, run `agentctl anchor {old}`, then rename"
                    )
                if self._read_move_intent(record) is not None:
                    raise AgentDeliveryError(f"move of {old!r} is incomplete; rerun `agentctl move {old}`")
                if os.path.lexists(self._directory(new)):
                    raise AgentDeliveryError(f"agent {new!r} is already registered")
                # The binding scan (#2818 agentctl-rename-binding-guard)
                # runs before the journal exists: a refusal here renames
                # nothing. Keeping an alias does not waive it; the alias
                # resolves sends only while it lives, and the binding
                # file would strand again at expiry.
                scan = self._scan_chat_bindings(
                    old,
                    {token for token in self._record_tokens(record.to_document()) if token},
                    bridge_states)
                if scan.matched and bindings == "refuse":
                    raise AgentRefused(_rename_bindings_refusal(old, new, scan))
                bindings_action = None if bindings == "refuse" else bindings
                started_at = time.time()
                journal: dict[str, object] = {
                    "schema": "agentctl-rename/v1", "token": record.token,
                    "old": old, "new": new, "adapter": record.adapter,
                    "pane_id": record.pane_id, "tab_id": record.tab_id,
                    "terminal_id": record.terminal_id, "workspace_id": record.workspace_id,
                    "journal_id": uuid.uuid4().hex, "started_at": started_at,
                }
                if keep_alias_seconds is not None:
                    journal["keep_alias_until"] = started_at + keep_alias_seconds
                # A chosen action is journalled even when nothing
                # matched, with its scope and exact rows; an explicit
                # bridge scopes the journal too. Only a plain rename
                # writes no binding key, byte-for-byte as before.
                if bindings_action is not None:
                    journal["bindings_action"] = bindings_action
                    journal["binding_targets"] = [
                        {"bridge": str(bridge), **_binding_target(binding)}
                        for bridge, binding in scan.matched]
                if bindings_action is not None or bridge_states:
                    journal["binding_bridges"] = [str(path) for path in scan.bridges]
                    journal["bindings_unchecked"] = [str(path) for path in scan.unchecked]
                with self._queue_locks(old), self._pane_lock(record.pane_id):
                    self._checked(record)
                    _WorkspaceClient(self.client, record).verify_recipient(record.pane_id)
                    owner = self._claim_owner(record.pane_id, record.terminal_id, exclude=old)
                    if owner is not None:
                        raise AgentDeliveryError(
                            f"pane {record.pane_id} is also claimed by registered agent "
                            f"{owner!r}; run `agentctl doctor`"
                        )
                    if new in self.client.agent_names():
                        raise AgentDeliveryError(f"a Herdr agent is already named {new!r}")
                    if (record.adapter in ("herdr", "herdr-pane") and record.workspace_id is not None
                            and new in self.client.tab_labels(record.workspace_id).values()):
                        raise AgentDeliveryError(f"a tab in the workspace is already labelled {new!r}")
                    self._write_rename_journal(journal)
                    return self._complete_rename(
                        journal, old, record, recovered=False,
                        fresh_scan=scan, bridge_states=bridge_states)

    def _finish_rename(
        self, journal: dict[str, object], *, recovered: bool,
        bridge_states: Sequence[str | Path] = (),
    ) -> dict[str, object]:
        """Complete a journalled rename after a crash, refusing any state it did not create."""
        old, new = str(journal["old"]), str(journal["new"])
        old_exists = os.path.lexists(self._directory(old))
        new_exists = os.path.lexists(self._directory(new))
        if old_exists == new_exists:
            raise AgentDeliveryError(
                f"rename journal for {old!r} -> {new!r} found "
                f"{'both' if old_exists else 'neither'} agent directories; refusing to guess"
            )
        current = old if old_exists else new
        path = self._directory(current) / "agent.json"
        agent._validate_private_directory(str(self._directory(current)), "agent directory")
        raw = agent._read_queue_json(str(path), "agent record", require_private=True)
        allowed = (old, new) if current == old else (new,)
        if (not isinstance(raw, dict) or raw.get("token") != journal["token"]
                or raw.get("name") not in allowed):
            raise AgentDeliveryError(
                f"agent record {agent.display_path(str(path))} does not match the rename journal; refusing to guess"
            )
        record = AgentRecord._from_value(raw, path, str(raw["name"]))
        with self._queue_locks(current), self._pane_lock(str(journal["pane_id"])):
            return self._complete_rename(
                journal, current, record, recovered=recovered,
                bridge_states=bridge_states)

    def _complete_rename(
        self, journal: dict[str, object], current: str, record: AgentRecord, *, recovered: bool,
        fresh_scan: _RenameBindingScan | None = None,
        bridge_states: Sequence[str | Path] = (),
    ) -> dict[str, object]:
        """Run the remaining rename steps; every step checks its own state first."""
        old, new = str(journal["old"]), str(journal["new"])
        pane_id, tab_id = str(journal["pane_id"]), str(journal["tab_id"])
        live = any(pane.pane_id == pane_id for pane in self.client.panes())
        herdr_steps = "skipped-pane-missing"
        verified = False
        if live:
            try:
                self._verify_rename_recipient(record, journal)
                verified = True
            except AgentDeliveryError as exc:
                # The harness exited or another program holds the pane: its name and
                # label are not ours to change, but the registry rename still completes.
                herdr_steps = f"skipped-recipient-changed: {exc}"
        if verified:
            if journal["adapter"] == "herdr":
                names = self.client.agent_names()
                if names.get(new) != pane_id:
                    if names.get(old) != pane_id:
                        raise AgentDeliveryError(
                            f"pane {pane_id} is named neither {old!r} nor {new!r} in Herdr; refusing"
                        )
                    self.client.rename_agent(pane_id, new)
                label = self.client.tab_label(tab_id)
                if label != new:
                    if label != old:
                        raise AgentDeliveryError(
                            f"tab {tab_id} is labelled {label!r}, neither {old!r} nor {new!r}; refusing"
                        )
                    self.client.rename_tab(tab_id, new)
            if journal["adapter"] == "herdr-pane":
                # Herdr reports no agent name for a pane agentctl reported
                # itself, so the tab label is the whole presentation.
                label = self.client.tab_label(tab_id)
                if label != new:
                    if label != old:
                        raise AgentDeliveryError(
                            f"tab {tab_id} is labelled {label!r}, neither {old!r} nor {new!r}; refusing"
                        )
                    self.client.rename_tab(tab_id, new)
            herdr_steps = "done"
        if current == old:
            record.name = new
            if not any(entry["journal_id"] == journal["journal_id"] for entry in record.name_history):
                # A journal from before the history limit may find it full: keep the newest
                # names rather than publish a record no edition can read.
                evicted = record.name_history[:max(0, len(record.name_history) - _MAX_NAME_HISTORY + 1)]
                del record.name_history[:len(evicted)]
                for entry in evicted:
                    if entry["name"] not in record.former_names:
                        record.former_names.append(str(entry["name"]))
                record.name_history.append({
                    "name": old, "renamed_at": journal["started_at"],
                    "journal_id": journal["journal_id"],
                })
            # The rename journal's own write, after the fences above
            # refused every pin this rename doesn't own.
            agent._atomic_json(str(self._directory(old) / "agent.json"), record.to_document())
            # A layout-1 agent leaves the registry's top level as it is renamed: the new name is
            # always created in layout 2 (#593 registry-agents-subdir).
            registry_layout.prepare(self.registry)
            flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_CLOEXEC", 0)
            source = os.open(self._directory(old).parent, flags)
            try:
                destination = os.open(registry_layout.agents_directory(self.registry), flags)
                try:
                    _rename_directory_noreplace_at(source, old, destination, new)
                    os.fsync(destination)
                    os.fsync(source)
                finally:
                    os.close(destination)
            finally:
                os.close(source)
        elif not any(entry["journal_id"] == journal["journal_id"] for entry in record.name_history):
            raise AgentDeliveryError(
                f"agent {new!r} was moved without its rename history; refusing to guess"
            )
        # The alias is written inside the journal: before it the old name
        # is simply gone, after it the alias is complete, and a crash in
        # between is finished by rerunning the rename (#1777).
        alias: dict[str, object] | None = None
        if journal.get("keep_alias_until") is not None:
            alias = {
                "schema": ALIAS_SCHEMA, "old": old, "new": new,
                "token": journal["token"], "created": journal["started_at"],
                "expires": journal["keep_alias_until"],
            }
            registry_layout.prepare(self.registry)
            agent._atomic_json(
                str(registry_layout.alias_path(self.registry, old)), alias
            )
        self._repoint_aliases(str(journal["token"]), old, new)
        # The binding step (#2818 agentctl-rename-binding-guard) runs
        # inside the journal, after the directory move: a failure leaves
        # the journal in place and the rerun finishes it, and the
        # token-keyed rewrite makes that finish idempotent.
        chat_bindings, chat_bindings_unchecked, bridges_checked = (
            self._complete_rename_bindings(journal, record, fresh_scan, bridge_states))
        self._remove_rename_journal(journal)
        result: dict[str, object] = {
            "name": new, "previous_name": old, "token": record.token, "pane_id": pane_id,
            "recovered": recovered, "herdr_steps": herdr_steps,
            "chat_bindings": chat_bindings,
            "chat_bindings_unchecked": chat_bindings_unchecked,
            "external_references": (
                f"wrkslots slots and scheduled prompts that name '{old}' are not changed by "
                f"agentctl; chat bindings were checked in {bridges_checked} bridge(s); bridges "
                "not registered for discovery were not checked"
            ),
        }
        if alias is not None:
            result["alias"] = {
                "old": old, "new": new, "until": alias["expires"],
                "until_et": format_et(_alias_time(alias, "expires")),
            }
        return result

    def _verify_rename_recipient(self, record: AgentRecord, journal: dict[str, object]) -> None:
        """Every non-presentation anchor must hold; only the name and label may be OLD or NEW."""
        pane_id = str(journal["pane_id"])
        info = self.client.pane_info(pane_id)
        failures: list[str] = []
        if info.workspace_id != record.workspace_id:
            failures.append(f"workspace is {info.workspace_id!r}, recorded {record.workspace_id!r}")
        if os.path.realpath(info.cwd) != os.path.realpath(record.cwd):
            failures.append(f"cwd is {info.cwd!r}, recorded {record.cwd!r}")
        if info.agent != record.harness:
            failures.append(f"harness is {info.agent!r}, recorded {record.harness!r}")
        if journal["terminal_id"] is not None and info.terminal_id != journal["terminal_id"]:
            failures.append(f"terminal is {info.terminal_id!r}, recorded {journal['terminal_id']!r}")
        if info.tab_id is not None and info.tab_id != journal["tab_id"]:
            failures.append(f"tab is {info.tab_id!r}, recorded {journal['tab_id']!r}")
        if not _session_matches(record, info):
            failures.append("the observed native session changed")
        if record.harness_anchor is not None:
            if not self.client.verify_harness_identity(pane_id, record.harness_anchor):
                failures.append("the anchored harness process is no longer in the foreground")
        elif record.adapter == "herdr-pane":
            try:
                self.client.verify_custom_harness(
                    pane_id, record.harness, record.custom_process_identity)
            except Exception:
                failures.append("the pinned Muse process is no longer in the foreground")
        elif record.session_value is None:
            failures.append("no anchored harness process or observed session")
        if failures:
            raise AgentDeliveryError(
                f"pane {pane_id} no longer holds this agent: " + "; ".join(failures)
            )

    def _shared_terminal_findings(
        self, records: builtins.list[AgentRecord],
    ) -> builtins.list[dict[str, object]]:
        """Agents in another registry that record the same pane or terminal as an agent here.

        The sibling registries are the ones this registry's ``restore.json`` names under
        ``also_registered`` (the chat-bridge shape). Two registries driving one pane serialise
        only at the pane lock, and each side's draft recovery sees only its own typed text, so
        doctor names the pairing wherever it finds it. Read-only; an unreadable sibling
        registry is skipped, never a doctor failure.
        """
        try:
            config = json.loads((self.registry / "restore.json").read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return []
        if not isinstance(config, dict) or config.get("schema") != "agentctl-restore/v1":
            return []
        also_registered = config.get("also_registered", [])
        if not isinstance(also_registered, list):
            return []
        siblings: builtins.list[tuple[Path, str]] = []
        for entry in also_registered:
            if not isinstance(entry, dict):
                return []
            registry, name = entry.get("registry"), entry.get("name")
            if not isinstance(registry, str) or not isinstance(name, str):
                return []
            if not Path(registry).is_absolute():
                return []
            try:
                _name(name)
            except AgentDeliveryError:
                return []
            siblings.append((Path(registry), name))

        found: builtins.list[dict[str, object]] = []
        for other_registry, other_name in siblings:
            try:
                claims = ManagedAgents(self.client, other_registry)._peer_claims("")()
            except Exception:
                continue
            for name, pane, terminal in claims:
                if name != other_name:
                    continue
                for record in records:
                    same_pane = record.pane_id == pane
                    same_terminal = (
                        terminal is not None
                        and record.terminal_id is not None
                        and record.terminal_id == terminal
                    )
                    if not same_pane and not same_terminal:
                        continue
                    found.append({
                        "finding": "terminal-shared-across-registries",
                        "agent": record.name,
                        "other_agent": name,
                        "pane_id": record.pane_id,
                        "terminal_id": record.terminal_id,
                        "detail": (
                            f"agent '{record.name}' here and agent '{name}' in another "
                            "registry both record this pane; two registries driving one "
                            "pane serialise only at the pane lock, and each side's draft "
                            "recovery sees only its own typed text"
                        ),
                    })
        return found

    def redact(self, name: str, literal: str, *, include_archived: bool = False,
               dry_run: bool = False, no_backup: bool = False) -> dict[str, object]:
        """Rewrite `literal` in one agent's processed history (#1963, #3040).

        The agent is resolved under its lifecycle lock, and only a missing
        record is retired. A retired agent scans every exact archive form;
        a live one adds them only with `include_archived`, and only its own
        event log is gated on being stopped. String tokens are rewritten
        in place, so duplicates, order, numbers, whitespace and a missing
        final newline stand, a processed item's top-level `id` stays bound
        to its file name, and `left_behind` counts keys, unparseable lines,
        names and `raw`: literal occurrences in a scanned target's final
        text that no counted key, preserved id or unparseable line already
        accounts for, such as syntax, numbers or a recreated boundary.
        Backups (0600, private, all first) and started/completed audit
        lines that never hold the literal go under `backups/`.
        """
        if len(literal) < 12:
            raise AgentDeliveryError(
                "redact literal must be at least 12 characters — remedy: pass a longer, specific string (a full token or id), not a short fragment"
            )
        # One grammar in both editions (#3040): a plain ASCII decimal,
        # with no padding, underscores, non-ASCII digits or infinities.
        if "[redacted]" in literal or re.fullmatch(
            r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?", literal
        ):
            raise AgentDeliveryError(
                "redact literal is a plain decimal number or holds the replacement itself — remedy: pass the specific string to remove, not a number or [redacted]"
            )
        try:
            return self._redact_checked(
                name, literal, include_archived=include_archived,
                dry_run=dry_run, no_backup=no_backup,
            )
        except AgentDeliveryError as exc:
            # A helper's refusal may name the agent or a path holding the
            # literal; no redact error prints it (#3040). A pending
            # journal's names and token ride the recovery fields
            # unscrubbed, so those are stripped, not scrubbed.
            exc.recovery_action = None
            exc.stop_reason = None
            if exc.args and isinstance(exc.args[0], str):
                text = exc.args[0]
                while literal in text:
                    text = text.replace(literal, "[redacted]")
                exc.args = (text, *exc.args[1:])
            raise

    def _redact_checked(self, name: str, literal: str, *, include_archived: bool,
                        dry_run: bool, no_backup: bool) -> dict[str, object]:
        replacement = "[redacted]"
        uncovered = [
            "queue/inbox and queue/inflight (live delivery state)",
            "queue/failed and queue/cancelled",
            "agent.json (the registry record)",
            "misroutes.jsonl and readback.jsonl",
            "chat bridge state",
            "harness transcripts and session files (clean those with the harness's own tooling)",
        ]

        def fixpoint(text: str) -> tuple[str, int]:
            # Each replacement shrinks the text (a literal is at least 12
            # characters, the replacement 10), so this terminates even
            # when the boundary recreates the literal.
            total = 0
            while literal in text:
                total += text.count(literal)
                text = text.replace(literal, replacement)
            return text, total

        def lossy(text: str) -> str:
            # A non-UTF-8 file name arrives surrogateescaped; shown and
            # counted lossily, as the Rust edition shows it (#3040).
            return text.encode("utf-8", "surrogateescape").decode("utf-8", "replace")

        def scrub(text: str) -> str:
            return fixpoint(lossy(text))[0]

        def shown(path: Path) -> str:
            return scrub(agent.display_path(str(path)))

        def relative(path: Path) -> str:
            return lossy(path.relative_to(self.registry).as_posix())

        def sync_directory(path: Path) -> None:
            flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
            try:
                descriptor = os.open(path, flags | getattr(os, "O_DIRECTORY", 0))
                try:
                    os.fsync(descriptor)
                finally:
                    os.close(descriptor)
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot sync {shown(path)}: {agent._os_error_text(exc)}"
                ) from exc

        left_names = 0
        counted: set[Path] = set()

        def count_path(path: Path, parent: Path | None) -> None:
            # A root once, and each base or target only what its path adds
            # to its parent's, so a literal spanning components counts too.
            nonlocal left_names
            if path in counted:
                return
            counted.add(path)
            left_names += relative(path).count(literal) - (
                relative(parent).count(literal) if parent is not None else 0
            )

        def real_directory(path: Path) -> bool:
            try:
                metadata = os.lstat(path)
            except FileNotFoundError:
                return False
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot inspect {shown(path)}: {agent._os_error_text(exc)}"
                ) from exc
            if not stat.S_ISDIR(metadata.st_mode):
                raise AgentDeliveryError(
                    f"cannot redact {shown(path)}: it is not a real directory — remedy: put a real directory there or remove it, then retry"
                )
            return True

        def list_directory(path: Path) -> list[str] | None:
            if not real_directory(path):
                return None
            try:
                with os.scandir(path) as entries:
                    return sorted(entry.name for entry in entries)
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot list {shown(path)}: {agent._os_error_text(exc)}"
                ) from exc

        def archive_dirs(record_name: str) -> list[Path]:
            root = self.registry / "archive"
            entries = list_directory(root)
            if entries is None:
                return []
            prefix = f"{record_name}-"
            dirs: list[Path] = []
            for entry in entries:
                if not entry.startswith(prefix):
                    continue
                rest = entry[len(prefix):]
                if rest.startswith("stale-"):
                    digest = rest[len("stale-"):]
                    matching = len(digest) == 64 and all(
                        character in "0123456789abcdef" for character in digest
                    )
                else:
                    token = rest[:-len("-adopt-failed")] if rest.endswith("-adopt-failed") else rest
                    parts = token.split("-")
                    matching = len(parts) == 2 and all(
                        part and part.isascii() and part.isdigit() for part in parts
                    )
                if matching:
                    path = root / entry
                    if not real_directory(path):
                        raise AgentDeliveryError(f"cannot inspect {shown(path)}: it vanished")
                    dirs.append(path)
            return dirs

        @dataclass
        class Planned:
            path: Path
            matches: int
            original: bytes
            rewritten: bytes
            mode: int
            identity: tuple[int, int, int, int]
            live_events: bool

        def identity_of(metadata: os.stat_result) -> tuple[int, int, int, int]:
            return (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns)

        def owner_file(metadata: os.stat_result) -> bool:
            return (
                stat.S_ISREG(metadata.st_mode)
                and metadata.st_uid == os.getuid()
                and metadata.st_nlink == 1
            )

        def read_checked(path: Path) -> tuple[bytes, int, tuple[int, int, int, int]]:
            flags = (
                os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
            )
            try:
                descriptor = os.open(path, flags)
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot read {shown(path)}: {agent._os_error_text(exc)}"
                ) from exc
            try:
                before = os.fstat(descriptor)
                if not owner_file(before):
                    raise AgentDeliveryError(
                        f"cannot redact {shown(path)}: it is not one owner regular file at one link — remedy: replace the link or special file with the real file, then retry"
                    )
                with os.fdopen(descriptor, "rb") as stream:
                    descriptor = -1
                    data = stream.read()
                    after = os.fstat(stream.fileno())
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot read {shown(path)}: {agent._os_error_text(exc)}"
                ) from exc
            finally:
                if descriptor >= 0:
                    os.close(descriptor)
            if len(data) != before.st_size or identity_of(before) != identity_of(after) \
                    or stat.S_IMODE(before.st_mode) != stat.S_IMODE(after.st_mode):
                raise AgentDeliveryError(
                    f"cannot redact {shown(path)}: it changed while it was read — remedy: retry the redact"
                )
            return data, stat.S_IMODE(before.st_mode), identity_of(before)

        def recheck(item: Planned) -> None:
            try:
                metadata = os.lstat(item.path)
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot redact {shown(item.path)}: it changed since it was scanned ({agent._os_error_text(exc)}) — remedy: retry the redact"
                ) from exc
            if not owner_file(metadata) or identity_of(metadata) != item.identity \
                    or stat.S_IMODE(metadata.st_mode) != item.mode:
                raise AgentDeliveryError(
                    f"cannot redact {shown(item.path)}: it changed since it was scanned — remedy: retry the redact"
                )

        def literal_spans(text: str) -> list[tuple[int, int]]:
            spans: list[tuple[int, int]] = []
            start = 0
            while (found := text.find(literal, start)) >= 0:
                spans.append((found, found + len(literal)))
                start = found + len(literal)
            return spans

        def raw_left(text: str, counted_spans: list[tuple[int, int]]) -> int:
            # Each segment between counted spans, exactly: no subtraction
            # can hide a separate raw form. An occurrence overlapping a
            # counted span is excluded, and clean is already false there.
            total = cursor = 0
            for start, end in sorted(counted_spans):
                total += text[cursor:start].count(literal)
                cursor = end
            return total + text[cursor:].count(literal)

        def counted_token_spans(token: str, decoded: str,
                                output_start: int) -> list[tuple[int, int]]:
            """Output spans where a counted decoded match stands raw.

            The token interior is unitised (an ordinary character, a
            two-character escape, a ``\\uXXXX``, a surrogate pair as one
            unit), each unit decoded on its own, so a decoded match maps
            to its raw token span. Only a span holding the literal
            exactly counts; an escaped match has no span, and a separate
            raw form elsewhere in the token still counts as raw.
            """
            if literal not in decoded:
                return []
            units: list[tuple[int, int]] = []
            index = 1
            while index < len(token) - 1:
                if token[index] != "\\":
                    end = index + 1
                elif token[index + 1] != "u":
                    end = index + 2
                else:
                    end = index + 6
                    if 0xD800 <= int(token[index + 2:end], 16) <= 0xDBFF \
                            and token[end:end + 2] == "\\u" \
                            and 0xDC00 <= int(token[end + 2:end + 6], 16) <= 0xDFFF:
                        end += 6
                for _ in json.loads('"' + token[index:end] + '"'):
                    units.append((index, end))
                index = end
            spans: list[tuple[int, int]] = []
            for start, end in literal_spans(decoded):
                raw_start, raw_end = units[start][0], units[end - 1][1]
                if token[raw_start:raw_end] == literal:
                    spans.append((output_start + raw_start, output_start + raw_end))
            return spans

        def rewrite_json(
            text: str, processed: bool,
        ) -> tuple[str, int, int, int, list[tuple[int, int]]] | None:
            """Rewrite string tokens, never the document; ``None`` is invalid.

            Returns the text, its match, key and preserved-id counts, and
            the counted raw spans in the output text. A string followed
            by ``:`` is a key; a processed item's top-level ``id`` values
            stand, duplicates included, because a stored identifier
            equals its file name.
            """
            try:
                json.loads(text, parse_constant=agent._reject_json_constant)
            except (ValueError, RecursionError):
                return None
            out: list[str] = []
            spans: list[tuple[int, int]] = []
            output_length = 0

            def emit(piece: str) -> None:
                # A re-encoded value shifts every later coordinate.
                nonlocal output_length
                out.append(piece)
                output_length += len(piece)

            stack: list[str] = []
            pending_id = False
            matches = keys = identifiers = 0
            index = 0
            while index < len(text):
                character = text[index]
                if character != '"':
                    if character in "{[":
                        stack.append(character)
                    elif character in "}]":
                        stack.pop()
                    emit(character)
                    index += 1
                    continue
                end = index + 1
                while text[end] != '"':
                    end += 2 if text[end] == "\\" else 1
                end += 1
                token = text[index:end]
                decoded = json.loads(token)
                if not isinstance(decoded, str) or any(
                    0xD800 <= ord(part) <= 0xDFFF for part in decoded
                ):
                    return None  # A lone surrogate, which the Rust parser refuses.
                following = end
                while following < len(text) and text[following] in " \t\n\r":
                    following += 1
                if following < len(text) and text[following] == ":":
                    keys += decoded.count(literal)
                    spans.extend(counted_token_spans(token, decoded, output_length))
                    pending_id = stack == ["{"] and decoded == "id"
                    emit(token)
                elif processed and pending_id and stack == ["{"]:
                    identifiers += decoded.count(literal)
                    spans.extend(counted_token_spans(token, decoded, output_length))
                    pending_id = False
                    emit(token)
                else:
                    pending_id = False
                    changed, count = fixpoint(decoded)
                    matches += count
                    emit(json.dumps(changed, ensure_ascii=False) if count else token)
                index = end
            return "".join(out), matches, keys, identifiers, spans

        # The lock resolves a live alias; re-resolve under it, so the record
        # judged is the one the lock holds, and refuse a name that moved.
        # Quietly throughout: an alias note prints the old name, which may
        # hold the literal, and records it for the result (#3040).
        before_lock = self._resolve_alias(name, note=False)
        with self._lock(name, note_alias=False):
            record_name = self._resolve_alias(name, note=False)
            if record_name != before_lock:
                raise AgentDeliveryError(
                    f"agent {scrub(name)!r} changed while its lifecycle lock was taken — remedy: retry the redact"
                )
            # Before absence is judged: a crashed rename or revive can
            # leave the name absent with a live journal, and an archive
            # must never clean in its place.
            self._refuse_pending_rename(name, record_name)
            agent_dir = self._directory(record_name)
            record_absent = False
            try:
                os.lstat(agent_dir)
            except FileNotFoundError:
                record_absent = True
            except OSError as exc:
                raise AgentDeliveryError(
                    f"cannot inspect {shown(agent_dir)}: {agent._os_error_text(exc)}"
                ) from exc
            if not record_absent:
                agent._validate_private_directory(str(agent_dir), "agent directory")
                try:
                    os.lstat(agent_dir / "agent.json")
                except FileNotFoundError:
                    record_absent = True
                except OSError as exc:
                    raise AgentDeliveryError(
                        f"cannot inspect {shown(agent_dir / 'agent.json')}: {agent._os_error_text(exc)}"
                    ) from exc
            stopped = True
            live_token = ""
            if not record_absent:
                # Every failure but absence propagates: a corrupt live
                # record never cleans an archive in its place.
                live = self._load(record_name, note_alias=False)
                stopped = live.lifecycle == "stopped"
                live_token = live.token
                real_directory(agent_dir / "queue")
            # The queue and events beside the record aren't a save,
            # so a restart journal or a departure refuses here, dry
            # run included, as the rename and revive fence did.
            if (reason := self._record_write_pin(record_name, live_token)) is not None:
                raise AgentRefused(f"redact refused: {reason}; nothing was changed")
            with self._queue_locks(record_name) if not record_absent else nullcontext():
                targets: list[tuple[Path, bool, bool]] = []

                def scan_root(root: Path, live: bool) -> None:
                    count_path(root, None)
                    queue = root / "queue"
                    if real_directory(queue):
                        count_path(queue, root)
                        base = queue / "processed"
                        entries = list_directory(base)
                        if entries is not None:
                            count_path(base, queue)
                            for entry in entries:
                                if Path(entry).suffix == ".json":
                                    count_path(base / entry, base)
                                    targets.append((base / entry, True, False))
                    events = root / "events"
                    entries = list_directory(events)
                    if entries is not None:
                        count_path(events, root)
                        for entry in entries:
                            if Path(entry).suffix == ".jsonl":
                                count_path(events / entry, events)
                                targets.append((events / entry, False, live))

                if record_absent:
                    roots = archive_dirs(record_name)
                    if not roots:
                        raise AgentDeliveryError(
                            f"unknown agent {record_name!r}; use list to inspect the registry"
                        )
                    for root in roots:
                        scan_root(root, False)
                else:
                    queue = agent_dir / "queue"
                    if real_directory(queue):
                        count_path(agent_dir, None)
                        count_path(queue, agent_dir)
                        inflight = queue / "inflight"
                        entries = list_directory(inflight)
                        if entries is not None:
                            count_path(inflight, queue)
                            if any(Path(entry).suffix == ".json" for entry in entries):
                                raise AgentDeliveryError(
                                    f"agent {scrub(record_name)!r} is mid-delivery (an inflight entry exists); refusing to redact — remedy: wait for the delivery to finish, then retry"
                                )
                    scan_root(agent_dir, True)
                    if include_archived:
                        for root in archive_dirs(record_name):
                            scan_root(root, False)
                planned: list[Planned] = []
                left_keys = 0
                left_unparseable = 0
                left_raw = 0
                for path, processed, live_events in targets:
                    data, mode, identity = read_checked(path)
                    try:
                        text = data.decode("utf-8")
                    except UnicodeDecodeError as exc:
                        raise AgentDeliveryError(
                            f"cannot redact {shown(path)}: it is not valid UTF-8"
                        ) from exc
                    matches = 0
                    if processed:
                        rewritten = rewrite_json(text, True)
                        if rewritten is None:
                            raise AgentDeliveryError(
                                f"cannot redact {shown(path)}: it is not valid JSON"
                            )
                        text, matches, keys, identifiers, spans = rewritten
                        left_keys += keys
                        left_names += identifiers
                        left_raw += raw_left(text, spans)
                    else:
                        lines: list[str] = []
                        spans = []
                        offset = 0
                        for line in text.split("\n"):
                            line_text = line
                            line_spans: list[tuple[int, int]] = []
                            if line:
                                rewritten_line = rewrite_json(line, False)
                                if rewritten_line is None:
                                    left_unparseable += line.count(literal)
                                    line_spans = literal_spans(line)
                                else:
                                    line_text, count, keys, _ids, line_spans = rewritten_line
                                    matches += count
                                    left_keys += keys
                            lines.append(line_text)
                            spans.extend((offset + start, offset + end)
                                         for start, end in line_spans)
                            offset += len(line_text) + 1  # The joining newline.
                        text = "\n".join(lines)
                        left_raw += raw_left(text, spans)
                    if matches:
                        planned.append(Planned(
                            path, matches, data, text.encode("utf-8"),
                            mode, identity, live_events,
                        ))
                if not dry_run and not stopped and any(item.live_events for item in planned):
                    raise AgentDeliveryError(
                        f"agent {scrub(record_name)!r} is not stopped and its events would be rewritten; the event log is appended live — remedy: stop the agent first (`agentctl stop {scrub(record_name)}`), then redact"
                    )
                total_matches = sum(item.matches for item in planned)
                file_names = [scrub(relative(item.path)) for item in planned]
                file_rows = [{"file": file_name, "matches": item.matches}
                             for file_name, item in zip(file_names, planned)]

                def result(backup: object) -> dict[str, object]:
                    return {"name": record_name, "dry_run": dry_run, "files": file_rows,
                            "total_matches": total_matches,
                            "left_behind": {"keys": left_keys,
                                            "unparseable_lines": left_unparseable,
                                            "names": left_names, "raw": left_raw},
                            "clean": left_keys == 0 and left_unparseable == 0
                            and left_names == 0 and left_raw == 0,
                            "backup": backup,
                            "uncovered": [scrub(area) for area in uncovered]}

                if dry_run or not planned:
                    return result(None)
                for item in planned:
                    recheck(item)
                now = int(time.time())
                who = os.environ.get("USER", "unknown")
                backups_root = self.registry / "backups"
                try:
                    backups_root.mkdir(mode=0o700)
                except FileExistsError:
                    pass
                except OSError as exc:
                    raise AgentDeliveryError(
                        f"cannot create {shown(backups_root)}: {agent._os_error_text(exc)}"
                    ) from exc
                else:
                    sync_directory(self.registry)
                agent._validate_private_directory(
                    str(backups_root), "redact backups directory", tighten=True
                )
                backup_name = scrub("none (--no-backup)")
                backup_dir: Path | None = None
                if not no_backup:
                    tried: set[str] = set()
                    for suffix in range(1000):
                        raw = f"redact-{record_name}-{now}" + (f"-{suffix}" if suffix else "")
                        candidate = scrub(raw)
                        if candidate in tried:
                            continue
                        tried.add(candidate)
                        try:
                            (backups_root / candidate).mkdir(mode=0o700)
                        except FileExistsError:
                            continue
                        except OSError as exc:
                            raise AgentDeliveryError(
                                f"cannot create a backup directory in {shown(backups_root)}: {agent._os_error_text(exc)}"
                            ) from exc
                        backup_name, backup_dir = candidate, backups_root / candidate
                        try:
                            os.chmod(backup_dir, 0o700)
                        except OSError as exc:
                            raise AgentDeliveryError(
                                f"cannot create a backup directory in {shown(backups_root)}: {agent._os_error_text(exc)}"
                            ) from exc
                        sync_directory(backups_root)
                        break
                    if backup_dir is None:
                        raise AgentDeliveryError(
                            f"cannot create a backup directory in {shown(backups_root)}: every name is taken"
                        )

                def audit_line(phase: str) -> str:
                    audit = {"schema": scrub("agentctl-redact-audit/v1"), "phase": scrub(phase),
                             "agent": scrub(record_name), "who": scrub(who), "at": now,
                             "files": [scrub(file_name) for file_name in file_names],
                             "total_matches": total_matches, "backup": scrub(backup_name)}
                    line = json.dumps(audit, ensure_ascii=False) + "\n"
                    if literal in line:
                        raise AgentDeliveryError(
                            "cannot redact: the audit line would hold the literal itself — remedy: retry in a later second"
                        )
                    return line

                def append_audit(line: str) -> None:
                    path = backups_root / "redact-audit.jsonl"
                    flags = (
                        os.O_CREAT | os.O_APPEND | os.O_WRONLY | getattr(os, "O_CLOEXEC", 0)
                        | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
                    )
                    try:
                        descriptor = os.open(path, flags, 0o600)
                    except OSError as exc:
                        raise AgentDeliveryError(
                            f"cannot open {shown(path)}: {agent._os_error_text(exc)}"
                        ) from exc
                    try:
                        if not owner_file(os.fstat(descriptor)):
                            raise AgentDeliveryError(
                                f"cannot redact {shown(path)}: the audit is not one owner regular file at one link — remedy: replace the link or special file with the real file, then retry"
                            )
                        os.fchmod(descriptor, 0o600)
                        with os.fdopen(descriptor, "ab") as stream:
                            descriptor = -1
                            stream.write(line.encode("utf-8"))
                            stream.flush()
                            os.fsync(stream.fileno())
                    except OSError as exc:
                        raise AgentDeliveryError(
                            f"cannot write {shown(path)}: {agent._os_error_text(exc)}"
                        ) from exc
                    finally:
                        if descriptor >= 0:
                            os.close(descriptor)
                    sync_directory(backups_root)

                # Both lines are judged before anything is backed up or
                # rewritten; every backup is synced before the first rewrite.
                started, completed = audit_line("started"), audit_line("completed")
                append_audit(started)
                if backup_dir is not None:
                    for index, item in enumerate(planned):
                        backup = backup_dir / f"{index:04}.bak"
                        flags = (
                            os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_CLOEXEC", 0)
                            | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
                        )
                        try:
                            descriptor = os.open(backup, flags, 0o600)
                            os.fchmod(descriptor, 0o600)  # The umask may narrow the create mode.
                            with os.fdopen(descriptor, "wb") as stream:
                                stream.write(item.original)
                                stream.flush()
                                os.fsync(stream.fileno())
                        except OSError as exc:
                            raise AgentDeliveryError(
                                f"cannot create backup {shown(backup)}: {agent._os_error_text(exc)}"
                            ) from exc
                        sync_directory(backup_dir)
                for item in planned:
                    recheck(item)
                for item in planned:
                    recheck(item)
                    try:
                        descriptor, temporary_name = tempfile.mkstemp(
                            prefix=".redact-", dir=item.path.parent
                        )
                    except OSError as exc:
                        raise AgentDeliveryError(
                            f"cannot write {shown(item.path)}: {agent._os_error_text(exc)}"
                        ) from exc
                    temporary = Path(temporary_name)
                    try:
                        os.fchmod(descriptor, item.mode)
                        with os.fdopen(descriptor, "wb") as stream:
                            descriptor = -1
                            stream.write(item.rewritten)
                            stream.flush()
                            os.fsync(stream.fileno())
                        os.replace(temporary, item.path)
                    except OSError as exc:
                        temporary.unlink(missing_ok=True)
                        raise AgentDeliveryError(
                            f"cannot write {shown(item.path)}: {agent._os_error_text(exc)}"
                        ) from exc
                    finally:
                        if descriptor >= 0:
                            os.close(descriptor)
                    sync_directory(item.path.parent)
                append_audit(completed)
                return result(scrub(f"backups/{backup_name}") if backup_dir is not None else None)

    def _session_claims(
        self,
    ) -> tuple[dict[str, builtins.list[tuple[str, str]]], set[tuple[str, str]]]:
        """Sessions bound to some generation, and pending old generations (#2731).

        Live (wrapper, cloud, and tmux included, through the scan
        reader), archived, and held by a pending revive claim. A live
        record or revive journal that cannot be read raises rather
        than guessing it owns nothing; an archived row this build
        cannot decode is skipped, as in the Rust edition.
        """
        bound: dict[str, list[tuple[str, str]]] = {}

        def bind(other: AgentRecord) -> None:
            for session in _session_bindings(other):
                owners = bound.setdefault(session, [])
                if _generation(other) not in owners:
                    owners.append(_generation(other))

        for live_name in self._registered_names():
            path = self._directory(live_name) / "agent.json"
            if not os.path.lexists(path):
                continue  # a queue-by-path leftover owns nothing
            bind(AgentRecord._load_for_scan(path, live_name))
        archive = self.registry / "archive"
        if archive.is_dir():
            for path in sorted(entry / "agent.json" for entry in archive.iterdir()):
                try:
                    peek = json.loads(path.read_text(encoding="utf-8"))
                    bind(AgentRecord._load_for_scan(path, str(peek["name"])))
                except (AgentDeliveryError, OSError, ValueError, KeyError, TypeError, RecursionError):
                    continue
        from agentctl.revive import candidate_record_pairs
        pending_old: set[tuple[str, str]] = set()
        for old, staged in candidate_record_pairs(self, registry_scan=True):
            bind(old)
            bind(staged)
            pending_old.add(_generation(old))
        return bound, pending_old

    def _guard_duplicate_capture(
        self, record: AgentRecord, before: AgentRecord,
    ) -> str | None:
        """Un-bind a freshly captured session another record owns (#2731).

        A proved duplicate clears every copy binding that
        provider-local session, as the Rust guard does (a same-name
        generation is the same seat), and leaves the
        unknown note naming the owner. A claim that cannot be read
        refuses only the new fill or capture: unreadable is never
        unowned, and every form ``before`` named is restored.
        """
        if record.native_session is None:
            return None
        value = record.native_session["value"]
        try:
            owner = self._identity_owner(
                record.native_session["agent"], value, exclude=record.name)
            unprovable = False
        except (AgentDeliveryError, OSError):
            owner, unprovable = None, True
        if owner is None and not unprovable:
            return None
        if unprovable:
            if before.native_session == record.native_session:
                return None
            reason = (
                "a live record or pending revive claim cannot be read, so "
                "the session it holds cannot be proved unbound"
            )
            kept = bool(_session_bindings(before))
            _restore_session_forms(record, before)
            if kept:
                return (f"native conversation of {record.name} was not filled: "
                        f"{reason}; its recorded session was kept")
        else:
            assert owner is not None
            _clear_session_copies(record, record.native_session["agent"], value)
            reason = (
                f"the {record.harness} session it holds ({value}) is already bound "
                f"to record {owner.name!r}"
            )
        record._unknown["native_session_unknown"] = {"reason": reason, "candidates": [value]}
        if record._nested_storage is not None:
            record._nested_storage["native_session_unknown"] = {
                "reason": reason, "candidates": [value],
            }
        return f"native conversation of {record.name} is unknown: {reason}"

    @staticmethod
    def _archived_lifetime_end(path: Path, record: AgentRecord) -> float:
        """When an archived generation's lifetime ended (#2731): its recorded
        stop/output time when one exists, else the archive directory's."""
        explicit: float | None = None
        for filename, key in (("stop.json", "stopped_at"), ("output.json", "captured_at")):
            try:
                value = json.loads((path.parent / filename).read_text(encoding="utf-8"))
            except (OSError, ValueError, RecursionError):
                continue
            at = value.get(key) if isinstance(value, dict) else None
            if isinstance(at, (int, float)) and not isinstance(at, bool) and at > 0:
                explicit = float(at) if explicit is None else max(explicit, float(at))
        if explicit is not None:
            return explicit
        try:
            return path.parent.stat().st_mtime
        except OSError:
            try:
                return path.stat().st_mtime
            except OSError:
                return record.created_at

    @staticmethod
    def _archived_backfill_exclusion(path: Path, record: AgentRecord) -> str | None:
        """Why a row may be reported but never applied (#2731).

        A stale registration archive a retry must still find byte for
        byte, or a dead turn runner, which gets no inferred apply.
        """
        prefix = f"{record.name}-stale-"
        directory = path.parent.name
        if directory.startswith(prefix) and _SHA256.fullmatch(directory[len(prefix):]):
            return "stale-registration"
        return "turn-runner" if record.adapter == "turn-runner" else None

    @staticmethod
    def _backfill_sessionless(record: AgentRecord) -> bool:
        if record.native_session is not None or _spec_native(record) is not None:
            return False
        # A v2 row has no uniform field: its one recorded session is
        # already stored in its own form, so only a conflict is a row.
        return not (record._nested_storage is not None
                    and record._nested_storage.get("schema") == "agentctl-session/v2"
                    and len(_session_bindings(record)) == 1)

    def _last_chance_native_session(
        self, record: AgentRecord, info: AgentPaneInfo | None,
    ) -> str | None:
        """Last-chance capture before archival (#2731), Python edition.

        Uses the evidence this edition already has — every recorded
        form and the pane report. Held-file discovery and wrapper or
        cloud stops stay in the Rust edition; a record this leaves
        sessionless is named by the warning and can be repaired by
        the back-fill. Never guesses, never refuses the archival.
        The caller holds the identity lock for a sessionless record.
        """
        if record.native_session is None and (
                record.harness == "unknown" or record.adapter == "turn-runner"):
            return None
        values = _session_bindings(record)
        if len(values) > 1:
            return (f"native conversation of {record.name} is unknown: "
                    "its recorded native conversation identities conflict")
        pane = (info.session_value if info is not None
                and info.session_agent == record.harness
                and info.session_value and "\0" not in info.session_value else None)
        if values and pane is not None and pane != values[0]:
            return (f"native conversation of {record.name} is unknown: "
                    "its pane reports a different native conversation "
                    "than its record names")
        had_native = record.native_session is not None
        before = copy.deepcopy(record)
        if record.native_session is None and values:
            if not _fill_recorded_native_session(record):
                return (f"native conversation of {record.name} is unknown: "
                        "its recorded native conversation is unusable")
        if record.native_session is None and info is not None:
            try:
                _capture_native_session(record, info)
            except AgentDeliveryError:
                pass
            captured = _recorded_native_value(record)
            if captured is not None and record.session_value is None:
                record.session_agent = record.harness
                record.session_value = captured
        warning = None
        if record.native_session is not None and not had_native:
            warning = self._guard_duplicate_capture(record, before)
        if record.native_session is not None:
            if record.native_session.get("source") == "observed" \
                    and record.session_value is None:
                record.session_agent = record.harness
                record.session_value = record.native_session["value"]
                record._session_source = "observed"
            _sync_launch_spec_native_session(record)
            return None
        if warning is not None:
            return warning
        # One wording in both editions: the evidence each can use
        # differs, so the warning claims only the shared outcome.
        if record.harness in ("claude", "codex", "muse", "agy", "pi", "agentcloud") \
                or record.mode == "headless":
            return (
                f"native conversation of {record.name} is unknown: no session was "
                "captured before archival"
            )
        return None

    def archived_native_session_backfill(
        self, *, apply: bool = False, show_full: bool = False,
    ) -> dict[str, object]:
        """Read-only back-fill report for archived sessionless records (#2731).

        Matches store sessions by cwd inside each record's own lifetime;
        directory and lifetime matching is inference, not proof.
        Ambiguous, contested, and already-bound matches (pending revive
        claims included) are refused. Writes only with ``apply``, only
        appliable exactly-one rows, only into the existing field, under
        the identity lock, after a generation and still-sessionless
        recheck. Stale-registration, turn-runner, and pending-revive
        old rows are report-only: writing a pending old generation
        would break the digest its journal pins. Wrapper, cloud, and
        tmux rows are read through the scan reader, and a session a
        record already names in any form needs no store. Shows a
        truncated fingerprint unless
        ``show_full``. No record token is ever part of the report (#2743).
        """
        if apply:
            with self._identity_transaction():
                return self._archived_native_session_backfill(apply=apply, show_full=show_full)
        return self._archived_native_session_backfill(apply=apply, show_full=show_full)

    def _archived_native_session_backfill(
        self, *, apply: bool, show_full: bool,
    ) -> dict[str, object]:
        archive = self.registry / "archive"
        paths: list[Path] = []
        if archive.is_dir():
            paths = sorted(path / "agent.json" for path in archive.iterdir())
        records: list[tuple[Path, AgentRecord]] = []
        for path in paths:
            try:
                peek = json.loads(path.read_text(encoding="utf-8"))
                records.append((path, AgentRecord._load_for_scan(path, str(peek["name"]))))
            except (AgentDeliveryError, OSError, ValueError, KeyError, TypeError, RecursionError):
                continue
        store = _ArchivedStoreScan([
            record for _path, record in records if self._backfill_sessionless(record)])
        # Claims are read after the long store scan, under the apply
        # identity lock (#2731): a stop that claimed a session during
        # the scan is seen here, never overwritten from a stale census.
        bound, pending_old = self._session_claims()
        # Direct archived writes, so no guarded save covers them:
        # every journal and the markers read once here, and a row
        # either pins stays report-only.
        pinned_names = self._pending_journal_names()
        departures = self._read_departures()
        departures.require_clean()

        def unbound(record: AgentRecord, candidate: str) -> bool:
            return all(owner == _generation(record) for owner in bound.get(candidate, []))

        pending: list[tuple[Path, AgentRecord, float, list[str], str | None]] = []
        for path, record in records:
            if not self._backfill_sessionless(record):
                continue
            ended_at = self._archived_lifetime_end(path, record)
            own = _session_bindings(record)
            candidates = (
                [] if record.harness == "unknown" or len(own) > 1
                else own if own
                else store.candidates(record, ended_at)
            )
            candidates = [item for item in candidates if unbound(record, item)]
            exclusion = ("pending-revive" if _generation(record) in pending_old
                         else "record-pinned" if record.name in pinned_names
                         or record.token in departures.tokens
                         else self._archived_backfill_exclusion(path, record))
            pending.append((path, record, ended_at, candidates, exclusion))
        sessionless = len(pending)
        claims: dict[str, list[tuple[str, str]]] = {}
        for _path, record, _ended_at, candidates, _exclusion in pending:
            for candidate in candidates:
                owners = claims.setdefault(candidate, [])
                if _generation(record) not in owners:
                    owners.append(_generation(record))
        contested = {session for session, owners in claims.items() if len(owners) > 1}
        rows: list[dict[str, object]] = []
        applied = 0
        applied_sessions: set[str] = set()
        for path, record, ended_at, candidates, exclusion in pending:
            is_contested = any(item in contested for item in candidates)
            status = (
                "exactly-one" if len(candidates) == 1 and not is_contested
                else "ambiguous" if candidates else "none"
            )
            row: dict[str, object] = {
                "name": record.name, "harness": record.harness, "cwd": record.cwd,
                "created_at": record.created_at, "ended_at": ended_at,
                "purpose": record.purpose,
                "candidate_count": len(candidates), "status": status,
                "contested": is_contested, "appliable": exclusion is None,
                "not_appliable_reason": exclusion, "applied": False,
            }
            if status == "exactly-one":
                row["session_fingerprint"] = _session_fingerprint(candidates[0])
                if show_full:
                    row["session_id"] = candidates[0]
            elif status == "ambiguous":
                row["session_fingerprints"] = [_session_fingerprint(item) for item in candidates]
                if show_full:
                    row["session_ids"] = candidates
            if (apply and status == "exactly-one" and exclusion is None
                    and candidates[0] not in applied_sessions):
                try:
                    current = AgentRecord._load_for_scan(path, record.name)
                except (AgentDeliveryError, OSError):
                    # A row that no longer re-reads fails its recheck;
                    # it does not abort the rest of the batch.
                    rows.append(row)
                    continue
                current_own = _session_bindings(current)
                if (
                    _generation(current) == _generation(record)
                    and _generation(current) not in pending_old
                    and self._archived_backfill_exclusion(path, current) is None
                    and self._backfill_sessionless(current)
                    and (_fill_recorded_native_session(current)
                         if current_own == [candidates[0]]
                         else not current_own
                         and _set_observed_native_session(current, candidates[0]))
                ):
                    agent._atomic_json(str(path), current.to_document())
                    row["applied"] = True
                    applied += 1
                    applied_sessions.add(candidates[0])
            rows.append(row)
        return {
            "archived_native_sessions": rows,
            "archived_records": len(records),
            "sessionless_archived_records": sessionless,
            "applied": applied,
            "writes": applied,
            "full_session_ids_shown": show_full,
        }

    def doctor(self, *, repair_labels: bool = False) -> dict[str, object]:
        """Compare every registry record with live Herdr state; read-only unless repairing labels."""
        rows: list[dict[str, object]] = []
        registry_findings: list[dict[str, object]] = []
        try:
            journals = self._rename_journals()
        except AgentDeliveryError as exc:
            journals = []
            registry_findings.append({"finding": "rename-journal-unreadable", "detail": str(exc)})
        journal_names = {str(name) for journal in journals for name in (journal["old"], journal["new"])}
        # #3136: a team a bridge serves links the chat skill where
        # its agents look for skills. Discovery proves the bridge,
        # the same pool a chat command finds one through, so an
        # unbridged team and a registry that isn't a team's owe
        # nothing and pay no scan for the second of those.
        root = _chat_skill_links.team_root(self.registry)
        if root is not None and self._bridge_candidates():
            registry_findings.extend(_chat_skill_links.findings(root))
        records: list[AgentRecord] = []
        if self.registry.exists():
            for other_name in self._registered_names():
                try:
                    records.append(AgentRecord.load(self._directory(other_name) / "agent.json", other_name))
                except AgentDeliveryError as exc:
                    # #3091: a wrapper record the ordinary loader
                    # refuses still gets a doctor row, diagnosed from
                    # its own wrapper below; anything else the scan
                    # reader accepts keeps today's unreadable row.
                    try:
                        scanned = AgentRecord._load_for_scan(
                            self._directory(other_name) / "agent.json", other_name)
                    except AgentDeliveryError:
                        scanned = None
                    if scanned is not None and scanned.adapter == "harness-wrapper":
                        records.append(scanned)
                        continue
                    if other_name in journal_names:
                        rows.append({"name": other_name, "findings": ["rename-incomplete"],
                                     "detail": str(exc)})
                    else:
                        rows.append({"name": other_name, "findings": ["record-unreadable"],
                                     "detail": str(exc)})
        # Progress (#1944): each Herdr probe is bounded but the total is not;
        # report progress on stderr so a slow registry never hangs silently.
        print(f"agentctl doctor: checking {len(records)} record(s) against live Herdr state", file=sys.stderr) if sys.stderr.isatty() else None
        # #3091: nothing for Herdr to prove (no records, or wrapper
        # records with no viewer tab) means Herdr is not called at
        # all; a viewer does need the census, and a headless-only
        # registry whose census fails keeps its wrapper diagnosis
        # with the viewer unproven.
        headless_only = all(record.adapter == "harness-wrapper" for record in records)
        needs_census = any(record.adapter != "harness-wrapper" or record.viewer_tab
                           for record in records)
        census_known = needs_census
        panes: dict[str, Pane] = {}
        agent_names: dict[str, str] = {}
        if needs_census:
            try:
                panes = {pane.pane_id: pane for pane in self.client.panes()}
                agent_names = self.client.agent_names()
            except HerdrUnavailable:
                if not headless_only:
                    raise
                panes, agent_names, census_known = {}, {}, False
        workspaces = sorted({record.workspace_id for record in records
                             if record.workspace_id and census_known
                             and record.adapter != "harness-wrapper"})
        labels: dict[str, str] = {}
        missing_workspaces: set[str] = set()
        for workspace in workspaces:
            try:
                labels.update(self.client.tab_labels(workspace))
            except HerdrUnavailable as exc:
                if _missing_target(exc) != "workspace-missing":
                    raise
                missing_workspaces.add(workspace)
        claims: dict[str, list[str]] = {}
        for record in records:
            for key in (record.pane_id, record.terminal_id):
                if key is not None:
                    claims.setdefault(key, []).append(record.name)
        shared_terminals = self._shared_terminal_findings(records)
        for index, record in enumerate(records):
            print(f"agentctl doctor: {index + 1}/{len(records)} {record.name}", file=sys.stderr) if sys.stderr.isatty() else None
            orphaned: dict[str, object] | None = None
            headless_detail: dict[str, object] | None = None
            if record.adapter == "harness-wrapper":
                # #3091: before every pane and workspace check, as Rust.
                findings, headless_detail = self._headless_doctor_findings(
                    record, panes if census_known else None)
            elif record.workspace_id in missing_workspaces:
                findings = ["workspace-missing"]
            else:
                try:
                    findings, orphaned = self._doctor_findings(
                        record, panes, agent_names, labels)
                except HerdrUnavailable as exc:
                    # Closed between the pane list and this record's checks.
                    missing = _missing_target(exc)
                    if missing is None:
                        raise
                    findings = [missing]
            if record.name in journal_names:
                findings.append("rename-incomplete")
            if any(len(claims.get(key, [])) > 1 for key in (record.pane_id, record.terminal_id)
                   if key is not None):
                findings.append("duplicate-claim")
            if any(entry["agent"] == record.name for entry in shared_terminals):
                findings.append("terminal-shared-across-registries")
            # #1604: a slot-owner bind that refused past its retries stays
            # a finding, with its remedy, until a bind lands.
            owed = record.slot_owner_owed_row()
            if owed is not None:
                findings.append("slot-owner-bind-owed")
            row: dict[str, object] = {"name": record.name, "adapter": record.adapter,
                                      "pane_id": record.pane_id, "findings": findings}
            if owed is not None:
                row[SLOT_OWNER_OWED] = owed
            if orphaned is not None:
                row["orphaned_harness"] = orphaned
            if headless_detail is not None:
                row["headless"] = headless_detail
            if (repair_labels and findings
                    and set(findings) <= {"label-mismatch", "herdr-name-mismatch"}
                    and record.adapter == "herdr" and not journals):
                repaired, skipped = self._repair_presentation(record.name)
                row["repaired"] = repaired
                if skipped is not None:
                    row["repair_skipped"] = skipped
            rows.append(row)
        registered = {record.name for record in records}
        claimed_tabs = {record.tab_id for record in records}
        workspace_findings: list[dict[str, object]] = []
        for tab_id, label in sorted(labels.items()):
            if tab_id in claimed_tabs:
                owner = next(record for record in records if record.tab_id == tab_id)
                if label in registered and label != owner.name:
                    workspace_findings.append({"finding": "label-collision", "tab_id": tab_id,
                                               "label": label})
            elif label in registered:
                workspace_findings.append({"finding": "label-collision", "tab_id": tab_id,
                                           "label": label})
            else:
                workspace_findings.append({"finding": "unmanaged-tab", "tab_id": tab_id,
                                           "label": label})
        clean = (not registry_findings
                 and all(not row["findings"]
                         or row["findings"] == ["terminal-shared-across-registries"]
                         or row.get("repaired") is True
                         for row in rows)
                 and all(item["finding"] == "unmanaged-tab" for item in workspace_findings))
        return {"clean": clean, "records": rows, "registry": registry_findings,
                "shared_terminals": shared_terminals,
                "workspace": workspace_findings,
                "journals": [{"old": journal["old"], "new": journal["new"]} for journal in journals]}

    def _headless_doctor_findings(
        self, record: AgentRecord, panes: dict[str, Pane] | None,
    ) -> tuple[builtins.list[str], dict[str, object]]:
        """Doctor's diagnosis of one wrapper record (#3091), the Rust
        edition's findings from the same evidence: the wrapper over
        its control socket, the queue, and the event log's recent
        window across segments. This edition runs no wrapper, but a
        registry it doctors may hold one, and `pane-missing` was
        never a diagnosis of it. One check is weaker here, honestly:
        a viewer tab is proved present by the census, where Rust's
        proof also knows an idle shell from a live console."""
        import socket as socket_module

        findings: list[str] = []
        evidence_errors: list[str] = []
        session = _headless_session(record)
        if _headless_spec_session(record) is None:
            findings.append("headless-session-missing")
        # The viewer is a console tab, never `pane_id`, which
        # headless start leaves empty (#3091 review).
        viewer = record.viewer_tab
        viewer_state: object = None
        if viewer:
            if panes is None:
                findings.append("viewer-unproven")
                viewer_state = {"state": "unproven", "reason":
                                f"no Herdr census could prove viewer tab {viewer}"}
            elif any(pane.tab_id == viewer for pane in panes.values()):
                viewer_state = {"state": "present"}
            else:
                findings.append("viewer-missing")
                viewer_state = {"state": "dead", "reason":
                                f"recorded viewer tab {viewer} does not exist"}
        detail: dict[str, object] = {
            "session": session, "session_pending": _headless_session_pending(record),
            "harness": record.harness,
            "lifecycle": record.lifecycle, "paused": record.paused,
            "viewer": viewer, "viewer_state": viewer_state, "wrapper": None,
        }
        directory = self._directory(record.name)
        # Only absence reads absent (#3091 review), as Rust judges the
        # marker: a link, a directory or a sealed directory at its
        # path is damaged evidence, never a stop request. A regular
        # file is the stop whatever its bytes say.
        stop_marker = directory / "stop-requested.json"
        try:
            marker_info = stop_marker.lstat()
        except FileNotFoundError:
            marker_info = None
        except OSError as exc:
            detail["stop_requested_error"] = f"inspect the recorded stop {stop_marker}: {exc}"
            findings.append("wrapper-unreachable")
            marker_info = None
        if marker_info is not None:
            if stat.S_ISREG(marker_info.st_mode):
                detail["stop_requested"] = True
                if record.lifecycle == "running":
                    findings.append("stop-requested")
            else:
                detail["stop_requested_error"] = (
                    f"the recorded stop {stop_marker} is not a regular file; "
                    "remove it by hand if no stop is wanted")
                findings.append("wrapper-unreachable")
        queue = directory / "queue"
        # The queue root answers for every lane under it (#3091
        # review): lanes reached through a symlinked or non-private
        # root are another queue's items, not this agent's evidence.
        queue_error: str | None = None
        if os.path.lexists(queue):
            try:
                agent._validate_private_directory(str(queue), "queue directory")
            except AgentDeliveryError as exc:
                queue_error = str(exc)

        def count(name: str, *lanes: str) -> int | None:
            # Unreadable evidence is a finding, never a zero.
            if queue_error is not None:
                evidence_errors.append(f"queue {name}: {queue_error}")
                return None
            total = 0
            for lane in lanes:
                path = queue / lane
                if not os.path.lexists(path):
                    continue
                try:
                    agent._validate_private_directory(str(path), "queue state directory")
                    names = [entry for entry in os.listdir(path)
                             if entry.endswith(".json")]
                except (AgentDeliveryError, OSError) as exc:
                    evidence_errors.append(f"queue {name}: {exc}")
                    return None
                if any(agent._MESSAGE_ID.fullmatch(entry[:-5]) is None
                       for entry in names):
                    evidence_errors.append(
                        f"queue {name}: an item name is not a message ID")
                    return None
                total += len(names)
            return total

        # Pending spans the classic inbox and the v2 lane, as Rust's
        # pending_identifiers does; the wrapper's own lanes live there.
        queue_state = {
            "pending": count("pending", "inbox", "inbox.v2"),
            "inflight": count("inflight", "inflight"),
            "failed": count("failed", "failed"),
        }
        detail["queue_state"] = queue_state
        if record.lifecycle == "running" and queue_state["failed"]:
            findings.append("headless-input-quarantined")
        # The recent window, across segment boundaries as Rust reads
        # it (#3091 review): only canonical segment names count, each
        # through a checked regular-file descriptor, so a FIFO or a
        # link at a segment name is a refusal by name rather than a
        # hang or another file's events, and a failure in the
        # previous generation survives a restart's first event.
        rows: list[str] = []
        events_dir = directory / "events"
        try:
            names = sorted(os.listdir(events_dir)) if events_dir.lstat() and \
                stat.S_ISDIR(events_dir.lstat().st_mode) else None
        except FileNotFoundError:
            names = []
        except OSError as exc:
            evidence_errors.append(f"event log: {exc}")
            names = None
        if names is None and not any("event log" in e for e in evidence_errors):
            evidence_errors.append(f"event log: {events_dir} is not a directory")
        segments: list[tuple[int, int, Path]] = []
        for name in names or []:
            match = re.fullmatch(r"([0-9]+)(?:\.([0-9]+))?\.jsonl", name)
            if match is None:
                continue
            generation, segment = int(match.group(1)), int(match.group(2) or 0)
            canonical = f"{generation}.jsonl" if segment == 0 else \
                f"{generation}.{segment}.jsonl"
            if generation == 0 or canonical != name \
                    or (match.group(2) is not None and segment == 0):
                continue
            segments.append((generation, segment, events_dir / name))
        chunks: list[list[str]] = []
        budget = 512 * 1024
        for _generation, _segment, path in sorted(segments, reverse=True):
            if budget <= 0:
                break
            try:
                descriptor = os.open(
                    path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
            except FileNotFoundError:
                continue
            except OSError as exc:
                evidence_errors.append(f"event log: {path}: {exc}")
                continue
            try:
                if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                    evidence_errors.append(f"event log: {path} is not a regular file")
                    continue
                length = os.fstat(descriptor).st_size
                start = max(0, length - budget)
                budget -= length - start
                prefix = 1 if start else 0
                os.lseek(descriptor, start - prefix, os.SEEK_SET)
                raw = os.read(descriptor, length - start + prefix)
            except OSError as exc:
                evidence_errors.append(f"event log: {path}: {exc}")
                continue
            finally:
                os.close(descriptor)
            if len(raw) <= prefix:
                continue
            cut = bool(start) and raw[:1] != b"\n"
            body = raw[prefix:]
            first = body.find(b"\n") + 1 if cut else 0
            if cut and first == 0:
                first = len(body)
            end = body.rfind(b"\n") + 1
            chunks.append(body[first:max(end, first)].decode(
                "utf-8", "replace").splitlines())
        for chunk in reversed(chunks):
            rows.extend(chunk)
        last_error: object = None
        last_outcome: object = None
        turn = 0
        busy = False
        for row in rows:
            try:
                event = json.loads(row)
            except ValueError:
                continue
            if not isinstance(event, dict):
                continue
            if isinstance(event.get("turn"), int):
                turn = max(turn, event["turn"])
            raw_data = event.get("data")
            data: dict[str, object] = raw_data if isinstance(raw_data, dict) else {}
            if event.get("type") == "turn.started":
                busy, last_error = True, None
            elif event.get("type") == "turn.completed":
                busy = False
                last_outcome = data.get("outcome")
                last_error = data.get("error") if isinstance(data.get("error"), dict) else None
            elif event.get("type") in ("lifecycle.harness_exited", "lifecycle.stopped",
                                       "lifecycle.started"):
                busy = False
        detail.update({"last_outcome": last_outcome, "last_error": last_error,
                       "turn": turn})
        if record.lifecycle == "running" and last_error is not None and not busy:
            findings.append("headless-turn-failed")
        if evidence_errors:
            findings.append("headless-evidence-unreadable")
            detail["evidence_errors"] = evidence_errors
        headless = record._unknown.get("headless")
        marker = headless.get("takeover") if isinstance(headless, dict) else None
        if isinstance(marker, dict) and marker.get("schema") == "agentctl-headless-takeover/v1":
            detail["takeover"] = marker
            needs = marker.get("state") in ("ended", "failed")
            if not needs and marker.get("state") in ("starting", "interactive"):
                # A holder provably dead is a takeover that is over,
                # as Rust judges it (#3091 review).
                held = marker.get("holder_identity")
                checker = getattr(self.client, "process_liveness", None)
                if isinstance(held, dict) and checker is not None:
                    fields = [held.get(k) for k in ("version", "pid", "starttime_ticks",
                                                   "executable_device", "executable_inode")]
                    if all(type(v) is int for v in fields) and isinstance(held.get("boot_id"), str):
                        identity = CustomProcessIdentity(
                            version=cast(int, fields[0]), boot_id=cast(str, held["boot_id"]),
                            pid=cast(int, fields[1]), starttime_ticks=cast(int, fields[2]),
                            executable_device=cast(int, fields[3]),
                            executable_inode=cast(int, fields[4]))
                        needs = checker(identity) == "dead"
            if needs:
                findings.append("takeover-needs-handback")
            return findings, detail
        if record.lifecycle != "running":
            return findings, detail
        try:
            with socket_module.socket(socket_module.AF_UNIX) as client:
                client.settimeout(2.0)
                client.connect(str(directory / "control.sock"))
                client.sendall(b'{"op": "status", "wait_ms": 2000}\n')
                answer = json.loads(client.makefile("rb").readline(2 * 1024 * 1024))
        except (FileNotFoundError, ConnectionRefusedError) as exc:
            detail["probe_error"] = f"the headless wrapper is not running ({exc})"
            findings.append("wrapper-not-running")
            return findings, detail
        except (OSError, ValueError) as exc:
            detail["probe_error"] = str(exc)
            findings.append("wrapper-unreachable")
            return findings, detail
        if not isinstance(answer, dict) or answer.get("ok") is not True:
            detail["probe_error"] = "the wrapper refused status"
            findings.append("wrapper-unreachable")
            return findings, detail
        if session and isinstance(answer.get("session"), str) and answer["session"] != session:
            findings.append("wrapper-session-mismatch")
        if (_headless_session_pending(record)
                and answer.get("session") == _headless_spec_session(record)):
            # The socket names the placeholder so identity checks can
            # agree on the lane; doctor mustn't print it as a session.
            # A real thread the record hasn't taken yet stays, because
            # it's true, and a pending lane is never a mismatch.
            answer = {**answer, "session": None, "session_pending": True}
        if answer.get("harness_pid") is None and answer.get("status") not in (
                "starting", "unreachable"):
            findings.append("headless-harness-not-running")
        detail["wrapper"] = answer
        return findings, detail

    def _doctor_findings(
        self, record: AgentRecord, panes: dict[str, Pane], agent_names: dict[str, str],
        labels: dict[str, str],
    ) -> tuple[builtins.list[str], dict[str, object] | None]:
        findings: list[str] = []
        if record.pane_id is None or record.pane_id not in panes:
            return ["pane-missing"], None
        info = self.client.pane_info(record.pane_id)
        if info.workspace_id != record.workspace_id:
            findings.append("workspace-mismatch")
        if os.path.realpath(info.cwd) != os.path.realpath(record.cwd):
            findings.append("cwd-mismatch")
        if record.terminal_id is not None and info.terminal_id != record.terminal_id:
            findings.append("terminal-mismatch")
        if record.adapter != "herdr-foreign":
            if record.tab_id is not None and panes[record.pane_id].tab_id != record.tab_id:
                findings.append("tab-moved")
            if record.tab_id is not None and labels.get(record.tab_id) != record.name:
                findings.append("label-mismatch")
        if record.adapter == "herdr" and agent_names.get(record.name) != record.pane_id:
            findings.append("herdr-name-mismatch")
        if not _session_matches(record, info):
            findings.append("session-mismatch")
        if info.agent is None:
            findings.append("harness-exited")
        elif info.agent != record.harness:
            findings.append("harness-kind-mismatch")
        if record.harness_anchor is not None:
            if not self.client.verify_harness_identity(record.pane_id, record.harness_anchor):
                findings.append("harness-replaced")
        elif record.adapter in ("herdr", "herdr-foreign") and not (
                record.session_value is not None and record._session_source != "asserted"):
            findings.append("unanchored")
        orphaned = self._orphaned_harness_row(record)
        if orphaned is not None:
            findings.append("harness-orphaned")
        return findings, orphaned

    def _repair_presentation(self, name: str) -> tuple[bool, str | None]:
        """Restore one owned agent's label and Herdr name when every other anchor holds."""
        with self._lock(name):
            with self._identity_transaction():
                # Raw and pin-checked: a revive journal must be one
                # row's reported skip, not the whole doctor pass.
                record = AgentRecord.load(self._directory(name) / "agent.json", name)
                try:
                    reason = self._record_write_pin(record.name, record.token)
                except AgentDeliveryError as error:
                    return False, str(error)
                if reason is not None:
                    return False, reason
                if record.pane_id is None or record.tab_id is None:
                    return False, None
                with self._queue_locks(name), self._pane_lock(record.pane_id):
                    guard = _WorkspaceClient(self.client, record, claims=self._peer_claims(name))
                    try:
                        guard.verify_recipient(record.pane_id, presentation=False)
                        if self.client.pane_info(record.pane_id).agent != record.harness:
                            return False, None
                    except (HerdrUnavailable, AgentDeliveryError):
                        return False, None
                    names = self.client.agent_names()
                    if names.get(name) not in (None, record.pane_id):
                        return False, None
                    if record.workspace_id is not None and any(
                            label == name and tab != record.tab_id
                            for tab, label in self.client.tab_labels(record.workspace_id).items()):
                        return False, None
                    if names.get(name) != record.pane_id:
                        self.client.rename_agent(record.pane_id, name)
                    if self.client.tab_label(record.tab_id) != name:
                        self.client.rename_tab(record.tab_id, name)
                    guard.verify_recipient(record.pane_id)
                    return True, None

    @staticmethod
    def _require_automation(record: AgentRecord) -> None:
        if record.paused:
            raise AgentDeliveryError(f"agent {record.name!r} is paused for human input; resume it before automated submission")

    def pause(self, name: str, *, paused: bool = True) -> dict[str, object]:
        """Pause automated input without interrupting an active harness turn.

        Pausing saves guarded. Resuming has one exception, made
        here rather than in `_save`: a switch or
        replace whose handoff owes its notice because the lane was
        paused would otherwise be stuck in a circle, and the
        operator's explicit resume is the decision that ends human
        input ownership. `_only_handoff_pin` says which exact
        handoff shapes qualify.
        """
        with self._lock(name):
            record = self._load(name)
            record.paused = paused
            if not paused and self._only_handoff_pin(record.name, record.token):
                self._save_as_owner(record)
            else:
                self._save(record)
            return {"name": name, "token": record.token, "paused": paused}

    def attach(self, name: str, *, expected_token: str | None = None) -> dict[str, object]:
        """Focus the verified native terminal; input ownership changes separately."""
        with self._lock(name):
            record = self._load_expected(name, expected_token)
            info = self._checked(record)
            self.client.focus_pane(info.pane_id)
            return {"name": name, "pane_id": info.pane_id, "paused": record.paused}


SLOT_ISOLATIONS = ("userns", "cgroup", "root")
#: Harnesses agentctl can drive behind a root slot relay: Herdr has screen rules
#: for them and agentctl has verified composer models.
_LAUNCH_ENV_RELAY_REFUSAL = (
    "profile config launch_env does not apply under root slot isolation; "
    "use userns or cgroup isolation, or remove launch_env"
)
RELAY_HARNESSES = ("claude", "codex", "muse")
#: The relayed harnesses show this hint only while a turn is running.
RELAY_WORKING_MARKER = "esc to interrupt"
SLOT_TYPES = ("agent", "validate")


def _validate_slot_refusal(slot: str, checkout: str | None = None) -> str:
    """Why agentctl won't bind a lane to a validate slot, and what to do (#3132).

    The lifecycle decides this rather than the launch, which is the
    easy half: wrkslots can box a validate checkout perfectly well.
    A lane bound to one couldn't finish, though. Validate slots
    can't carry an agent handoff, so the ``slot-blockers`` judgement
    a plain stop asks for reports ``no-handoff`` for good; removal
    skips salvage because the checkout is a throwaway run checkout;
    ``release`` refuses the type; and ``recycle`` is agent-only by
    its own words, since a validation row exists to be removed.
    Supporting the bind would mean redefining what a validate slot
    is, so agentctl refuses by name and points at the two routes
    that stand. Both editions say this verbatim.
    """

    run = f"wrkslots run {slot} --slot-type validate"
    if checkout is not None:
        run += f" --cwd {checkout}"
    return (
        f"slot {slot!r} is a validate slot, and agentctl binds lanes to agent slots only "
        "(#3132 slot-type-launch): a validate slot can't carry the handoff a plain stop "
        "requires, wrkslots doesn't salvage its work, and recycle refuses it, so a lane "
        "bound to one couldn't finish its own lifecycle. For a lane, create a fresh agent "
        "slot (wrkslots create NEW --slot-type agent ...) and start it with --slot NEW; an "
        f"Eden lane needs cgroup isolation for Sapling work. To run a command in this "
        f"checkout instead, use {run} -- COMMAND"
    )


def discovered_slot_project(slot_dir: str | Path) -> str | None:
    """The project root holding ``slot_dir``: the nearest ancestor (never the
    slot directory itself, whose worktree copy of the config names the nested
    root that broke revives, #1140) carrying ``.wrkslots.yml``."""
    try:
        canonical = Path(slot_dir).resolve()
    except OSError:
        return None
    for parent in canonical.parents:
        if (parent / ".wrkslots.yml").is_file():
            return str(parent)
    return None


def _absolute_from_cwd(value: str) -> str:
    """``value`` judged from where this command stands, lexically.

    ``Path.cwd() / value`` keeps a ``..`` the kernel would climb through
    a link, where ``os.path.abspath`` folds it away and names another
    directory. It also leaves a symlink standing, which matters more:
    the engine resolvers these tools ship dispatch on the name they were
    invoked under, so resolving one would run the resolver under its own
    name instead of the tool's.
    """
    return value if Path(value).is_absolute() else str(Path.cwd() / value)


def wrkslots_executable(registry: str | Path | None = None) -> str | None:
    """The slot manager: ``AGENTCTL_WRKSLOTS_BIN``, then the project's configured
    ``wrkslots``, then ``wrkslots`` on PATH.

    Whatever names it is settled here, in this process, because the
    manager runs with its own working directory set to the project. A
    relative path handed over as written would name the project's copy
    rather than the one ``-C`` left this command beside, and a bare name
    would be looked up on a PATH whose relative entries mean something
    else there. This edition does consult PATH, unlike the other one, so
    a bare name goes through ``shutil.which`` first and the answer is
    made absolute like the rest.

    A variable that names nothing usable still blocks the fallbacks, as
    it always did: a caller who asked for one slot manager shouldn't
    quietly get another.
    """
    configured = None if registry is None else wrkslots_for_registry(registry)
    explicit = os.environ.get("AGENTCTL_WRKSLOTS_BIN")
    if explicit:
        if "/" not in explicit:
            found = shutil.which(explicit)
            return None if found is None else _absolute_from_cwd(found)
        return _absolute_from_cwd(explicit)
    if configured:
        return configured
    found = shutil.which("wrkslots")
    return None if found is None else _absolute_from_cwd(found)


def _wrkslots_slot_blockers_skew(returncode: int, stderr: str) -> bool:
    """Whether this ``slot-blockers`` call met a wrkslots too old for it (#3004).

    Scoped to the one call agentctl makes -- ``--project-root PROJECT
    slot-blockers SLOT --json``, captured with ``NO_COLOR`` -- because
    the Rust shape means skew only in that context. Agentctl and
    wrkslots are updated independently and wrkslots has no version that
    distinguishes a stale copy, so the capability is read from that
    call. Old Python has no such subcommand: argparse's exit-2 invalid
    choice. A Rust copy predating the command, the Python-CLI
    translator, or its ``slot-blockers`` row never gets that far: clap
    has no global ``--project-root``, so it refuses the leading word at
    the top level, exit 2. The top-level usage line is required beside
    the argument, since a current copy can say ``unexpected argument
    '--project-root'`` one level down -- an option-like slot or project
    value, under ``Usage: wrkslotsd slot-blockers ...`` -- and that is
    a bad value, not skew. A current copy otherwise gets past its
    parser (Python), or refuses at exit 3 (the Rust handler is fixture-only until
    cutover), never at exit 2 this way. Matched by substring, never
    anchored, because the engine resolver writes its own stderr line
    first.
    """
    return returncode == 2 and (
        "invalid choice: 'slot-blockers'" in stderr
        or (
            "unexpected argument '--project-root'" in stderr
            and "Usage: wrkslotsd <COMMAND>" in stderr
        )
    )


def _bind_retry_delay(attempt: int, reason: str) -> float:
    """Delay before bind retry ``attempt`` (0-based failure index, #1604).

    A busy lock keeps the Rust edition's exact 2-second spacing (#786);
    any other refusal backs off 2 then 4 seconds, since a transient
    refusal cannot be told from a permanent one by its message.
    """
    return 2.0 if "lock is busy" in reason else float(2 << attempt)


def _bind_command(argv: list[str], project: str) -> subprocess.CompletedProcess[str]:
    """One bind command, its non-zero refusal retried twice (#1604).

    A command that never exited is not retried: ``OSError`` and a timeout
    raise to the caller, and a signal death returns at once, so one
    120-second timeout never becomes three. Mirrors the Rust loops.
    """
    for attempt in range(3):
        completed = subprocess.run(
            argv, cwd=project, capture_output=True, text=True, timeout=120, check=False,
        )
        if completed.returncode <= 0 or attempt == 2:
            return completed
        time.sleep(_bind_retry_delay(attempt, completed.stderr.strip()))
    raise AssertionError("unreachable")  # pragma: no cover


def _bind_launched_slot_owner(
    record: AgentRecord, slot: str, project: str, registry: str | Path | None,
) -> tuple[dict[str, object], str | None]:
    """Make a slot launch's pinned harness process the slot's wrkslots owner.

    The process is the harness anchor, or the relayed program under root isolation; both
    run inside the slot's own box, which ``wrkslots transfer-owner`` requires of a process
    outside its own ancestry. Mirrors the Rust ``bind_launched_slot_owner``.
    Returns the outcome plus the slot's recorded purpose from the status row
    the bind already read (#1342; ``None`` when it records none).
    """
    identity = record.harness_identity or record.custom_process_identity
    if identity is None:
        return ({"slot": slot, "action": "refused",
                 "reason": "the launched harness has no pinned process"}, None)
    pid = identity.pid
    executable = wrkslots_executable(registry)
    if not executable:
        return ({"slot": slot, "action": "refused", "owner_pid": pid,
                 "reason": "wrkslots is no longer available"}, None)

    def refused(reason: str) -> tuple[dict[str, object], str | None]:
        return ({"slot": slot, "action": "refused", "owner_pid": pid, "reason": reason}, None)

    base = [executable, "--project-root", project]
    try:
        # --wait-lock as the Rust edition (#786), which this read lacked.
        listed = _bind_command(
            [*base, "--wait-lock", "30", "status", "--slot", slot, "--format", "json"], project,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return refused(f"wrkslots status failed: {exc}")
    if listed.returncode != 0:
        return refused(f"wrkslots status failed: {listed.stderr.strip()}")
    try:
        document = json.loads(listed.stdout)
        row = next(item for item in document["active"] if item.get("slot") == slot)
    except (ValueError, KeyError, TypeError, StopIteration, AttributeError):
        return refused(f"slot {slot} is not active")
    # Defence in depth (#3132): a start already refuses a validate
    # slot, but a record written by hand or by an older pairing can
    # still name one, and the status row this bind reads carries
    # the type. No owner moves for such a row.
    if row.get("slot_type") == "validate":
        return refused(_validate_slot_refusal(slot))
    generation = row.get("generation")
    if not isinstance(generation, int) or isinstance(generation, bool):
        return refused("wrkslots status gave no generation")
    # The slot row names the agent wrkslots registered, which may differ from the agentctl
    # name; transfer-owner checks it against the row.
    slot_agent = row.get("agent") if isinstance(row.get("agent"), str) else record.name
    try:
        moved = _bind_command(
            [*base, "--wait-lock", "30", "transfer-owner", slot, "--agent", slot_agent,
             "--owner-pid", str(pid), "--expected-generation", str(generation)], project,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        return refused(f"transfer-owner refused: {exc}")
    if moved.returncode != 0:
        return refused(f"transfer-owner refused: {moved.stderr.strip()}")
    purpose = row.get("purpose")
    return (
        {"slot": slot, "action": "transferred", "owner_pid": pid, "generation": generation},
        purpose if isinstance(purpose, str) and purpose.strip() else None,
    )


def _resolved_spelling(path: str) -> Path:
    """``path`` with its existing components resolved, for comparing spellings.

    ``//tmp/x``, a trailing slash and a symlinked parent all land on the
    directory they'd actually name, which a lexical comparison misses
    (#3195 review). A missing tail stays, since judging a /tmp alias
    must not need the alias to exist.
    """
    try:
        return Path(path).expanduser().resolve()
    except (OSError, RuntimeError):
        return Path(os.path.normpath("/" + path.lstrip("/")))


def _alias_below_tmp(alias: str) -> bool:
    """Whether a checkout alias names a directory below /tmp, however spelt.

    The Rust edition's lexical ``starts_with`` caught ``//tmp/x`` while
    Python's ``is_relative_to`` didn't (#3195 review), and neither saw
    a symlinked parent pointing in. Relative spellings stay wrkslots'
    refusal, since only it knows what they'd be relative to.
    """
    if not Path(alias).is_absolute():
        return False
    return _resolved_spelling(alias).is_relative_to(Path("/tmp").resolve())


def _existing_slot_directory(path: str, label: str, detail: str = "") -> str:
    """Canonicalise a directory wrkslots named, refusing one that isn't there.

    This is the Rust edition's ``fs::canonicalize`` (#3195 review), plus
    the directory check its message promises: ``Path.resolve()`` alone
    happily resolves a missing or dead Eden mount, and the failure then
    lands in the pane after the record and tab exist.
    """
    try:
        resolved = Path(path).expanduser().resolve(strict=True)
    except (OSError, RuntimeError) as exc:
        raise AgentDeliveryError(f"{label} is not a directory: {path}{detail}") from exc
    if not resolved.is_dir():
        raise AgentDeliveryError(f"{label} is not a directory: {path}{detail}")
    return str(resolved)


def _slot_shell_command(
    slot: str, *, isolation: str | None, project: str, explicit_project: bool = False,
    command: Sequence[str] = (), registry: str | Path | None = None,
    checkout_alias: str | None = None,
) -> tuple[str, str, str, str, str | None, str]:
    """Ask the slot manager for the exec-only line that boxes a pane shell (or ``command``).

    Returns the line, the slot directory, the effective isolation, the
    landing directory the pane works in, an Eden checkout's mount
    (``None`` for any other slot, #3195), and the slot type wrkslots
    carried (#3132). Agentctl names no type in the call, because the
    record is the one place that knows it; a validate slot then
    refuses here, before any record, tab or pane, on every route
    that asks -- start, the root relay line, revive and restart.
    """
    if isolation is not None and isolation not in SLOT_ISOLATIONS:
        raise AgentDeliveryError("--slot-isolation must be userns, cgroup, or root")
    executable = wrkslots_executable(registry)
    if not executable:
        raise AgentDeliveryError(
            "--slot needs a wrkslots executable: AGENTCTL_WRKSLOTS_BIN, \"wrkslots\" "
            "in the project's .agentctl/profiles.json, or wrkslots on PATH"
        )
    argv = [executable, "shell-command", slot, "--format", "json"]
    if checkout_alias is not None:
        argv[3:3] = ["--checkout-alias", checkout_alias]
    if isolation is not None:
        argv[3:3] = ["--isolation", isolation]
    if explicit_project:
        argv[1:1] = ["--project-root", project]
    if command:
        argv += ["--", *command]
    completed = subprocess.run(
        argv, cwd=project, capture_output=True, text=True, timeout=60, check=False,
    )
    if completed.returncode != 0 or not completed.stdout.strip():
        detail = (completed.stderr or completed.stdout).strip() or f"exit {completed.returncode}"
        raise AgentDeliveryError(f"wrkslots shell-command {slot!r} failed: {detail}")
    try:
        document: object = json.loads(completed.stdout)
        if not isinstance(document, dict):
            raise ValueError("not an object")
        line, slot_path = document["command"], document["slot_path"]
        if not isinstance(line, str) or not isinstance(slot_path, str) or not line:
            raise ValueError("missing fields")
    except (ValueError, KeyError) as exc:
        raise AgentDeliveryError(f"wrkslots shell-command {slot!r} returned invalid JSON: {exc}") from exc
    effective = document.get("isolation", isolation or "userns")
    if effective not in SLOT_ISOLATIONS:
        raise AgentDeliveryError(
            f"wrkslots shell-command {slot!r} returned invalid JSON: unknown isolation {effective!r}"
        )
    cwd = document.get("cwd")
    if not isinstance(cwd, str) or not Path(cwd).is_absolute():
        raise AgentDeliveryError(
            f"wrkslots shell-command {slot!r} named no landing directory; that slot manager "
            "predates #3195, and an Eden lane would start in its slot directory instead of "
            "its checkout. Update wrkslots and retry")
    checkout = document.get("checkout")
    eden_checkout: str | None = None
    if isinstance(checkout, dict) and checkout.get("kind") == "eden":
        held = checkout.get("path")
        if not isinstance(held, str) or not Path(held).is_absolute():
            raise AgentDeliveryError(
                f"wrkslots shell-command {slot!r} returned invalid JSON: an Eden checkout names no absolute path")
        eden_checkout = held
    if checkout_alias is not None and eden_checkout is None:
        raise AgentDeliveryError(
            f"wrkslots shell-command {slot!r} returned invalid JSON: an alias was asked for and no Eden checkout came back")
    if eden_checkout is not None:
        # The slot manager's trusted here, but a lane records what it was
        # asked for (#3195 agentctl-eden-slot-launch review), so a reply
        # landing anywhere but the alias -- or the mount, with no alias
        # -- is a slot manager bug worth naming now rather than a wrong
        # cwd recorded quietly. Spellings compare resolved, since the
        # reply may normalise what the caller wrote.
        expected = checkout_alias if checkout_alias is not None else eden_checkout
        if _resolved_spelling(cwd) != _resolved_spelling(expected):
            raise AgentDeliveryError(
                f"wrkslots shell-command {slot!r} returned invalid JSON: it lands the lane in "
                f"{cwd}, not {'the checkout alias' if checkout_alias is not None else 'the Eden checkout'} {expected}")
        replied_alias = document.get("checkout_alias")
        alias_matches = (
            replied_alias is None and checkout_alias is None
            or isinstance(replied_alias, str) and checkout_alias is not None
            and _resolved_spelling(replied_alias) == _resolved_spelling(checkout_alias))
        if "checkout_alias" in document and not alias_matches:
            raise AgentDeliveryError(
                f"wrkslots shell-command {slot!r} returned invalid JSON: its checkout alias "
                f"{replied_alias!r} isn't the one that was asked for ({checkout_alias!r})")
    # The landing check above runs first, so a manager predating
    # #3195 still meets that refusal rather than this one. A manager
    # that names a landing directory but no type is the #3195-era
    # pairing: its omitted --slot-type defaulted to agent and a
    # mismatch refused, so a reply that stands proves an agent slot,
    # and requiring the field would break a pairing that works.
    # What the reply does carry has to be a type wrkslots holds.
    slot_type = document.get("slot_type", "agent")
    if slot_type not in SLOT_TYPES:
        raise AgentDeliveryError(
            f"wrkslots shell-command {slot!r} returned invalid JSON: unknown slot type {slot_type!r}"
        )
    if slot_type == "validate":
        # The run route names the checkout itself, never an alias:
        # an alias exists only inside the box that binds it.
        raise AgentDeliveryError(
            _validate_slot_refusal(slot, eden_checkout if eden_checkout is not None else cwd)
        )
    return line, slot_path, str(effective), cwd, eden_checkout, str(slot_type)


# The stamps typing evidence reads, beside ``typing_began`` itself: the
# Rust ``TYPING_EVIDENCE_KEYS``, key for key (#2838).
_TYPING_EVIDENCE_KEYS = (
    "paste_started_at", "paste_written_at", "key_sent_at", "prompt_written_at",
    "stranded_at", "second_enter_at", "typed_as", "paste_label",
)


def _typing_may_have_reached(document: dict[str, object]) -> bool:
    """Whether typing may already have reached ``document`` (Rust
    ``typing_may_have_reached``): ``typing_began``, any typing stamp, or
    the ``possibly_submitted`` flag alone — an item can carry the flag
    with no stamp beside it, and lacking the stamps makes it no more
    expirable as untyped (#2838)."""
    return (document.get("typing_began") is True
            or any(key in document for key in _TYPING_EVIDENCE_KEYS)
            or document.get("possibly_submitted") is True)


def _raw_slash_typing_may_have_reached(document: dict[str, object]) -> bool:
    """Whether ``document`` is a ``raw_slash`` command typing may already
    have reached (Rust ``raw_slash_typing_may_have_reached``): the guard
    taken before setting a pending item aside untyped, which would
    relabel a possibly-submitted command stranded (#2838). A repended
    stranded paste makes this an ordinary pending state, not a hand edit."""
    return "raw_slash" in document and _typing_may_have_reached(document)


def _set_aside_archived_queue(queue: Path) -> list[dict[str, str]]:
    """Set aside an archived queue's items (#2028 v2, Python mirror).

    Pending items are cancelled stranded-archived (stranded-expired past
    not_after), except a ``raw_slash`` command typing may already have
    reached (expired or not), which is quarantined failed as
    possibly_submitted (#2838); an inflight item typing may already have
    reached is quarantined the same way. Nothing is filed processed and
    nothing is re-enqueued. Returns the raised items for the caller's notice.

    Items go through the queue reader, as Rust's sweep reads them
    with ``load_message``: what that reader won't read -- torn, a lone
    surrogate, nesting past its bound, no text -- is skipped where
    it stands, because the caller runs this after the rename has
    already published the archive and a damaged file mustn't raise
    out of it. The notice row and the filing take the same care, as
    Rust's do: a field the reader accepted can still be the wrong
    shape for the notice, and a destination the sweep can't publish
    -- a directory under its name, say -- leaves that item unreported
    where it stands rather than taking the later items and the notice
    down with it. Publication is the line, not everything after it:
    an item whose sidecar can't be written, whose directory fsync
    fails after the replace, or whose source can't be unlinked from
    a read-only lane is filed either way, so its row stays rather
    than leaving a silent duplicate in two lanes. Rust can't make
    that duplicate, because it rewrites the source in place first
    and a read-only lane fails there, before anything moves.
    """
    import datetime as _dt
    items: list[dict[str, str]] = []
    if not queue.is_dir():
        return items
    now_ms = time.time() * 1000

    def describe(document: dict[str, object], identifier: str, outcome: str) -> dict[str, str]:
        sender = document.get("sender")
        if not isinstance(sender, str):
            # The queue reader doesn't judge the envelope, so either
            # level can be anything; Rust's Value::get answers
            # nothing for a non-object, and this walk does the same.
            envelope = document.get("envelope")
            source = envelope.get("from") if isinstance(envelope, dict) else None
            sender = source.get("team") if isinstance(source, dict) else None
        text = document.get("text")
        queued_at = document.get("queued_at")
        # A readable stamp can still be no time at all -- an
        # overflowing float, an integer no float holds, a year the
        # calendar hasn't got, or the first hours of year 1, which
        # the calendar holds in UTC but not five hours west of it --
        # and the notice isn't worth raising out of a published
        # archive for. The conversion sits inside the guard with
        # the reading, so the whole stamp falls back to now.
        seconds = time.time()
        if isinstance(queued_at, (int, float)) and not isinstance(queued_at, bool):
            try:
                candidate = float(queued_at)
            except OverflowError:
                candidate = math.nan
            if math.isfinite(candidate):
                seconds = candidate
        eastern = _dt.timezone(_dt.timedelta(hours=-5))
        try:
            stamp = _dt.datetime.fromtimestamp(seconds, tz=_dt.timezone.utc).astimezone(
                eastern).strftime("%Y-%m-%d %H:%M ET")
        except (OverflowError, OSError, ValueError):
            stamp = _dt.datetime.fromtimestamp(time.time(), tz=_dt.timezone.utc).astimezone(
                eastern).strftime("%Y-%m-%d %H:%M ET")
        return {"id": identifier, "sender": sender if isinstance(sender, str) else "unknown",
                "first_line": (text.splitlines()[0][:80] if isinstance(text, str) and text else ""),
                "queued_et": stamp, "outcome": outcome}

    def published(destination: Path, document: dict[str, object]) -> bool:
        # Whether `destination` holds exactly this filing. Mere
        # existence isn't enough, since a standing collision this
        # sweep couldn't replace also exists, and the queue reader
        # isn't right either: a number that overflowed a float
        # files as a literal that reader then refuses. The read is
        # nonblocking and regular files only, so a FIFO or a symlink
        # the failed write left standing can't block the sweep or
        # answer for somewhere else.
        try:
            expected = agent._json_text(document).encode("utf-8")
        except (ValueError, RecursionError):
            return False
        descriptor = -1
        try:
            descriptor = os.open(destination, os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
                                 | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != len(expected):
                return False
            found = bytearray()
            while len(found) <= len(expected):
                block = os.read(descriptor, len(expected) + 1 - len(found))
                if not block:
                    break
                found.extend(block)
            return bytes(found) == expected
        except (OSError, ValueError):
            return False
        finally:
            if descriptor >= 0:
                os.close(descriptor)

    def file(destination: Path, document: dict[str, object]) -> bool:
        # The atomic write can fail after its replace has published
        # the destination -- the directory fsync is the plain case --
        # so a raise doesn't say the item wasn't filed. Ask the
        # destination, and count the filing only where it holds
        # these exact bytes.
        try:
            agent._atomic_json(str(destination), document)
        except (AgentDeliveryError, OSError, ValueError):
            return published(destination, document)
        return True

    def remove_source(path: Path) -> None:
        try:
            path.unlink(missing_ok=True)
        except OSError:
            # A read-only lane leaves the source beside the filing.
            # The row stays, since nothing sweeps this archive again
            # on its own and an unreported duplicate won't heal; the
            # bytes are forensic in the archive either way.
            pass

    def quarantine(path: Path, document: dict[str, object], error: str) -> bool:
        # The one filing both halves share (#2838, Rust
        # file_archived_possibly_submitted): the flag and every typing
        # stamp kept, the ordinary quarantine sidecar beside it, never
        # the cancelled filing that relabels it untyped. A directory
        # planted at the destination costs its own item and nothing
        # behind it, while a sidecar that can't be written doesn't
        # fail the filing, as it doesn't in Rust. Neither does a
        # source that can't be unlinked, which only this edition can
        # meet: Rust rewrites the source in place before it moves
        # anything, so a read-only lane fails its filing outright.
        failed = dict(document)
        failed.update({"possibly_submitted": True, "delivery_state": "failed",
                       "delivery_error": error, "delivery_failed_at": time.time()})
        failed_dir = queue / "failed"
        try:
            failed_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        except OSError:
            return False
        destination = failed_dir / path.name
        if not file(destination, failed):
            return False
        try:
            agent._failed_metadata(
                str(destination), outcome="possibly_submitted", error=error)
        except (AgentDeliveryError, OSError, ValueError):
            pass  # the item is filed either way, as in Rust
        remove_source(path)
        return True

    def cancel(path: Path, document: dict[str, object], reason: str, detail: str) -> bool:
        # The cancelled half of the same per-item answer: a
        # destination this sweep can't publish leaves the item where
        # it stands, unreported, where raising used to lose the later
        # work and the whole notice after the archive had already
        # published. Once the destination holds the filing the row
        # stays, though, whatever the fsync or the unlink then does.
        aside = dict(document)
        aside.update({"delivery_state": "cancelled", "cancel_reason": reason,
                      "cancel_detail": detail, "cancelled_at": time.time()})
        cancelled = queue / "cancelled"
        try:
            cancelled.mkdir(mode=0o700, parents=True, exist_ok=True)
        except OSError:
            return False
        if not file(cancelled / path.name, aside):
            return False
        remove_source(path)
        return True

    for lane in ("inbox", "inbox.v2"):
        directory = queue / lane
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob("*.json")):
            try:
                document = agent._load(str(path))
            except (AgentDeliveryError, OSError):
                continue
            # #2838, before expiry: a slash command typing may have
            # reached is never stranded-archived/-expired "not delivered".
            if _raw_slash_typing_may_have_reached(document):
                item = describe(document, path.stem, "possibly_submitted")
                if quarantine(path, document,
                              "archived while pending; typing may already have reached this raw "
                              "slash command, never replayed"):
                    items.append(item)
                continue
            not_after = document.get("not_after")
            expired = isinstance(not_after, (int, float)) and not isinstance(not_after, bool) and not_after <= now_ms
            reason = "stranded-expired" if expired else "stranded-archived"
            item = describe(document, path.stem, reason)
            if cancel(path, document, reason,
                      "coordinator archived; raised, not delivered"):
                items.append(item)
    inflight = queue / "inflight"
    if inflight.is_dir():
        for path in sorted(inflight.glob("*.json")):
            if (inflight / f"{path.name}.claim").exists():
                continue
            try:
                document = agent._load(str(path))
            except (AgentDeliveryError, OSError):
                continue
            if _typing_may_have_reached(document):
                item = describe(document, path.stem, "possibly_submitted")
                if quarantine(path, document,
                              "archived while inflight; may have been typed, never replayed"):
                    items.append(item)
            else:
                item = describe(document, path.stem, "stranded-archived")
                if cancel(path, document, "stranded-archived",
                          "coordinator archived while inflight untyped; raised, not delivered"):
                    items.append(item)
    return items
