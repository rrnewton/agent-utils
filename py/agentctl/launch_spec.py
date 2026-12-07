"""Replayable launch specifications kept in an agent record.

A launch spec is what ran: the harness, the program, the exact argument vector after
the program, the working directory, the private profile whose environment values the
launch used (names only are stored), the slot policy, the workspace label, and the
native conversation. ``start`` writes one before the harness exists; ``adopt`` and
``anchor`` read it from the pinned harness process's ``/proc/PID/cmdline``. ``revive``
replays it with the conversation selector replaced by an explicit resume; for a record
started from a launch profile it first rebuilds the argument vector from the profile's
current definition (#1928), so a profile edited after launch takes effect at the next
revive, restart or restore instead of replaying the stored arguments forever.

The spec lives in the record under ``launch_spec``. Both editions validate the same
shape and preserve the key through every lifecycle operation. A key a newer agentctl
added to the spec or its native session is read around and kept (#813
agent-record-schema-forward-compat); a replay uses the fields this build knows.
"""
from __future__ import annotations

import math
import os
import re
from collections.abc import Sequence
from typing import cast

from agentctl.errors import AgentDeliveryError

SCHEMA = "agentctl-launch-spec/v1"
#: Written only on a record whose launch arguments were changed with
#: `agentctl set` (#2558): older binaries reject this schema name
#: outright instead of silently launching the profile's arguments.
SCHEMA_SET = "agentctl-launch-spec/v2-set"
FIELD = "launch_spec"
SOURCES = ("start", "adopt", "anchor", "revive")
#: Where the recorded conversation came from: chosen by agentctl, reported by Herdr,
#: read from the harness's own argument vector, or supplied by the caller.
NATIVE_SOURCES = ("asserted", "observed", "argv", "caller")
_KEYS = frozenset({
    "schema", "source", "captured_at", "harness", "executable", "argv", "cwd", "profile",
    "environment_names", "slot", "slot_project", "slot_isolation", "workspace_label",
    "native_session",
})
_KIND = re.compile(r"[a-z][a-z0-9-]{0,63}\Z")
_NAME = re.compile(r"[a-z][a-z0-9-]{0,31}\Z")
_ENVIRONMENT_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")
#: Bounds that keep one record far below the record size limit.
MAX_ARGUMENTS = 512
MAX_ARGUMENT_BYTES = 64 << 10
MAX_TOTAL_ARGUMENT_BYTES = 256 << 10
#: Claude options that select, continue or fork a conversation.
_CLAUDE_VALUE_SELECTORS = ("--resume", "--session-id", "-r")
_CLAUDE_FLAG_SELECTORS = ("--continue", "-c", "--fork-session")


def _text(value: object) -> bool:
    return isinstance(value, str) and bool(value) and "\0" not in value


def _bounded_arguments(argv: object) -> bool:
    if not isinstance(argv, list) or len(argv) > MAX_ARGUMENTS:
        return False
    total = 0
    for item in argv:
        if not _text(item):
            return False
        try:
            size = len(cast(str, item).encode("utf-8"))
        except UnicodeEncodeError:
            return False
        if size > MAX_ARGUMENT_BYTES:
            return False
        total += size
    return total <= MAX_TOTAL_ARGUMENT_BYTES


def validate(value: object, *, harness: str, label: str) -> dict[str, object]:
    """Return the spec unchanged after proving its shape, or refuse.

    Keys a newer agentctl added to the spec or its native session are allowed and kept, since
    the spec is stored as written (#813 agent-record-schema-forward-compat).
    """
    def refuse(detail: str) -> AgentDeliveryError:
        return AgentDeliveryError(f"invalid launch spec ({detail}) in {label}")

    if not isinstance(value, dict) or not _KEYS <= set(value):
        raise refuse("fields")
    spec = cast(dict[str, object], value)
    captured = spec["captured_at"]
    if spec["schema"] not in (SCHEMA, SCHEMA_SET) or spec["source"] not in SOURCES:
        raise refuse("schema or source")
    if (isinstance(captured, bool) or not isinstance(captured, (int, float))
            or not math.isfinite(captured) or captured < 0):
        raise refuse("capture time")
    if spec["harness"] != harness or not isinstance(harness, str) or not _KIND.fullmatch(harness):
        raise refuse("harness")
    executable = spec["executable"]
    if executable is not None and not _text(executable):
        raise refuse("executable")
    if not _bounded_arguments(spec["argv"]):
        raise refuse("argv")
    cwd = spec["cwd"]
    if not _text(cwd) or not os.path.isabs(cast(str, cwd)):
        raise refuse("cwd")
    profile = spec["profile"]
    if profile is not None and (not isinstance(profile, str) or not _NAME.fullmatch(profile)):
        raise refuse("profile")
    names = spec["environment_names"]
    if (not isinstance(names, list)
            or any(not isinstance(name, str) or not _ENVIRONMENT_NAME.fullmatch(name) for name in names)
            or names != sorted(set(cast(list[str], names)))):
        raise refuse("environment names")
    slot, project, isolation = spec["slot"], spec["slot_project"], spec["slot_isolation"]
    if slot is not None and not _text(slot):
        raise refuse("slot")
    if project is not None and (not _text(project) or not os.path.isabs(cast(str, project))):
        raise refuse("slot project")
    if isolation not in (None, "userns", "cgroup", "root"):
        raise refuse("slot isolation")
    if slot is None and (project is not None or isolation is not None):
        raise refuse("slot policy without a slot")
    # #2889: boxed provenance and the per-launch view additions ride the
    # spec so revive replays the same box. Absent in older specs.
    boxed_source = spec.get("boxed_source")
    if boxed_source is not None and boxed_source not in ("flag", "profile", "team-default"):
        raise refuse("boxed source")
    if boxed_source is not None and slot is None:
        raise refuse("boxed source without a slot")
    unboxed_reason = spec.get("unboxed_reason")
    if unboxed_reason is not None and unboxed_reason not in (
        "explicit-opt-out", "not-configured", "headless", "remote", "adopted",
    ):
        raise refuse("unboxed reason")
    if unboxed_reason is not None and slot is not None:
        raise refuse("unboxed reason with a slot")
    slot_view = spec.get("slot_view")
    if slot_view is not None:
        if not isinstance(slot_view, dict) or set(slot_view) - {"home_shared", "home_private", "read_write"}:
            raise refuse("slot view")
        for entries in slot_view.values():
            if (
                not isinstance(entries, list) or len(entries) > 64
                or any(not _text(item) for item in entries)
            ):
                raise refuse("slot view")
        if slot is None:
            raise refuse("slot view without a slot")
    workspace = spec["workspace_label"]
    if workspace is not None and (not _text(workspace) or len(cast(str, workspace).encode("utf-8", "replace")) > 128):
        raise refuse("workspace label")
    native = spec["native_session"]
    if native is not None:
        if (not isinstance(native, dict) or not {"agent", "value", "source"} <= set(native)
                or native.get("agent") != harness or not _text(native.get("value"))
                or native.get("source") not in NATIVE_SOURCES):
            raise refuse("native session")
    return spec


def build(
    *, source: str, captured_at: float, harness: str, executable: str | None,
    argv: Sequence[str], cwd: str, profile: str | None = None,
    environment_names: Sequence[str] = (), slot: str | None = None,
    slot_project: str | None = None, slot_isolation: str | None = None,
    workspace_label: str | None = None, native_session: tuple[str, str] | None = None,
    boxed_source: str | None = None, unboxed_reason: str | None = None,
    slot_view: dict[str, Sequence[str]] | None = None,
) -> dict[str, object]:
    """Build one validated spec; ``native_session`` is ``(value, source)``."""
    spec: dict[str, object] = {
        "schema": SCHEMA, "source": source, "captured_at": captured_at,
        "harness": harness, "executable": executable, "argv": list(argv), "cwd": cwd,
        "profile": profile, "environment_names": sorted(set(environment_names)),
        "slot": slot, "slot_project": slot_project, "slot_isolation": slot_isolation,
        "workspace_label": workspace_label,
        "native_session": None if native_session is None else {
            "agent": harness, "value": native_session[0], "source": native_session[1],
        },
    }
    if boxed_source is not None:
        spec["boxed_source"] = boxed_source
    if unboxed_reason is not None:
        spec["unboxed_reason"] = unboxed_reason
    if slot_view is not None:
        spec["slot_view"] = {key: list(values) for key, values in slot_view.items()}
    return validate(spec, harness=harness, label="a new launch spec")


def _claude_selector(argument: str) -> tuple[str, str | None] | None:
    """``(option, inline value)`` for a Claude conversation option, else ``None``."""
    key, separator, inline = argument.partition("=")
    if argument.startswith("--") and key in _CLAUDE_VALUE_SELECTORS:
        return key, inline if separator else None
    if argument in _CLAUDE_FLAG_SELECTORS or (argument.startswith("--") and key in _CLAUDE_FLAG_SELECTORS):
        return key, None
    if argument == "-r":
        return "-r", None
    if argument.startswith("-r") and not argument.startswith("--"):
        return "-r", argument[2:]
    if argument.startswith("-c") and not argument.startswith("--"):
        raise AgentDeliveryError(
            f"recorded Claude argument {argument!r} combines a conversation flag and cannot be replayed"
        )
    return None


def _split(harness: str, argv: Sequence[str]) -> tuple[list[str], list[str]]:
    """Separate the conversation selectors from the rest, refusing anything ambiguous.

    Returns ``(selected conversation values, remaining arguments)``.
    """
    rest: list[str] = []
    values: list[str] = []
    items = list(argv)
    if harness == "claude":
        index = 0
        while index < len(items):
            selector = _claude_selector(items[index])
            if selector is None:
                rest.append(items[index])
                index += 1
                continue
            option, inline = selector
            if option in _CLAUDE_FLAG_SELECTORS:
                index += 1
                continue
            if inline is None:
                if index + 1 >= len(items) or items[index + 1].startswith("-"):
                    raise AgentDeliveryError(
                        f"recorded Claude {option} has no conversation value; it opens a picker and cannot be replayed"
                    )
                inline = items[index + 1]
                index += 2
            else:
                index += 1
            if not inline:
                raise AgentDeliveryError(f"recorded Claude {option} has an empty conversation value")
            values.append(inline)
        return values, rest
    if harness == "codex":
        if items[:1] == ["resume"]:
            if len(items) < 2 or items[1].startswith("-"):
                raise AgentDeliveryError(
                    "recorded Codex resume has no conversation id (for example --last) and cannot be replayed"
                )
            values.append(items[1])
            items = items[2:]
        if "resume" in items:
            raise AgentDeliveryError("recorded Codex arguments name resume in an unsupported position")
        return values, items
    if harness == "muse":
        if items[-2:-1] == ["resume"]:
            values.append(items[-1])
            items = items[:-2]
        if "resume" in items:
            raise AgentDeliveryError("recorded Muse arguments name resume in an unsupported position")
        return values, items
    raise AgentDeliveryError(f"launch specs replay Claude, Codex and Muse conversations, not {harness!r}")


def argv_conversation(harness: str, argv: Sequence[str]) -> str | None:
    """The one conversation the argument vector selects, or ``None``; refuse a conflict."""
    values, _rest = _split(harness, argv)
    if len(set(values)) > 1:
        raise AgentDeliveryError("recorded arguments select more than one conversation")
    return values[0] if values else None


def resumed_session(harness: str, recorded: Sequence[str], actual: Sequence[str]) -> str:
    """The session a hand-resumed process proves: ``actual`` must be the recorded
    arguments with exactly one resume selector appended (`resume <id>` for
    Muse, `--resume <id>` for Claude). Anything else is an unrelated process.
    """
    refusal = "foreground process is not the recorded harness resumed"
    _recorded_values, recorded_rest = _split(harness, recorded)
    sessions, actual_rest = _split(harness, actual)
    if actual_rest != recorded_rest or len(set(sessions)) != 1:
        raise AgentDeliveryError(refusal)
    value = sessions[0]
    tail = (
        len(actual) >= 2
        and actual[-1] == value
        and ((harness == "muse" and actual[-2] == "resume")
             or (harness == "claude" and actual[-2] == "--resume"))
    )
    if not tail or not _text(value):
        raise AgentDeliveryError(refusal)
    return value


def changed_flag_names(harness: str, recorded: Sequence[str], actual: Sequence[str]) -> list[str]:
    """Names of flags whose spelling or associated value differs between two
    argument vectors, apart from any conversation selectors: names only,
    never a value, in sorted order (#1928).
    """
    def flags(argv: Sequence[str]) -> dict[str, list[str | None]]:
        result: dict[str, list[str | None]] = {}
        index = 0
        while index < len(argv):
            token = argv[index]
            if token.startswith("-") and len(token) > 1:
                if "=" in token:
                    name, value = token.split("=", 1)
                else:
                    name, value = token, None
                    if index + 1 < len(argv) and not argv[index + 1].startswith("-"):
                        value = argv[index + 1]
                        index += 1
                result.setdefault(name, []).append(value)
            index += 1
        return result

    try:
        recorded_flags = flags(_split(harness, recorded)[1])
        actual_flags = flags(_split(harness, actual)[1])
    except Exception:
        return []
    return sorted(
        name for name in {*recorded_flags, *actual_flags}
        if recorded_flags.get(name) != actual_flags.get(name)
    )


def same_launch_rest(harness: str, recorded: Sequence[str], actual: Sequence[str]) -> bool:
    """Whether two argument vectors are the same launch apart from any
    conversation selectors they name.
    """
    try:
        return _split(harness, recorded)[1] == _split(harness, actual)[1]
    except Exception:
        return False


def replay_arguments(harness: str, argv: Sequence[str], conversation: str) -> tuple[str, ...]:
    """The recorded arguments with every selector replaced by one explicit resume."""
    if not _text(conversation):
        raise AgentDeliveryError("a replay needs a nonempty native conversation id")
    _values, rest = _split(harness, argv)
    if harness == "claude":
        return ("--resume", conversation, *rest)
    if harness == "codex":
        return ("resume", conversation, *rest)
    return (*rest, "resume", conversation)


def redacted_argv(argv: Sequence[str], *, keep_program: bool = False) -> list[str]:
    """Flag names with every value elided, for human-facing output (#1937).

    A launch vector is exactly where a token can ride; status and its kin
    show which flags ran, never what they carried. ``keep_program`` keeps
    argv[0] (a nested record's program, not a secret) and redacts the rest.
    """
    shown: list[str] = []
    for index, token in enumerate(argv):
        if keep_program and index == 0:
            shown.append(token)
        elif token.startswith("-") and token != "-":
            name, separator, _value = token.partition("=")
            shown.append(f"{name}=<set>" if separator else name)
        else:
            shown.append("<set>")
    return shown


def redact_document(document: dict[str, object]) -> dict[str, object]:
    """Copy a status-shaped row with any launch argv redacted (#1937)."""
    result = dict(document)
    spec = result.get(FIELD)
    if isinstance(spec, dict) and isinstance(spec.get("argv"), list):
        copied = dict(spec)
        copied["argv"] = redacted_argv(cast(list[str], spec["argv"]))
        result[FIELD] = copied
    launch = result.get("launch")
    if isinstance(launch, dict) and isinstance(launch.get("argv"), list):
        copied_launch = dict(launch)
        copied_launch["argv"] = redacted_argv(cast(list[str], launch["argv"]), keep_program=True)
        result["launch"] = copied_launch
    arguments = result.get("arguments")
    if isinstance(arguments, list):
        result["arguments"] = redacted_argv(cast(list[str], arguments))
    # #2558: the effective/override views of the same vector redact too.
    for key in ("effective_args", "args_override", "previous", "user_args"):
        value = result.get(key)
        if isinstance(value, list):
            result[key] = redacted_argv(cast(list[str], value))
    # The last-change log carries the same vectors one level down (its
    # old and new base: profile argv, MCP config paths).
    change = result.get("args_change")
    if isinstance(change, dict):
        copied_change = dict(change)
        for key in ("previous", "arguments"):
            value = copied_change.get(key)
            if isinstance(value, list):
                copied_change[key] = redacted_argv(cast(list[str], value))
        result["args_change"] = copied_change
    return result


def program_matches(harness: str, executable: str | None) -> bool:
    """Is the recorded program the harness itself, so Herdr's kind launch reproduces it?"""
    if executable is None:
        return True
    name = os.path.basename(executable)
    return name.removesuffix(" (deleted)") == harness
