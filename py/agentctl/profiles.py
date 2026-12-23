"""Strict, project-local launch profiles for :mod:`agentctl`.

Profiles are launch input, not session state.  They live in the ignored private
``.agentctl/profiles.json`` file below the selected working directory and are
read without evaluating shell syntax.
"""
from __future__ import annotations

import json
import math
import os
import re
import stat
import subprocess
import sys
import unicodedata
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import cast

from agentctl.errors import AgentDeliveryError

#: The default pending bound (6 h).
DEFAULT_PENDING_EXPIRY_SECONDS = 6 * 3600.0


def pending_expiry_seconds(registry: Path) -> float:
    """The registry's ``pending_expiry_seconds`` setting (#2874), else the 6 h default.

    A value outside 1 to 604800 seconds, or an unreadable settings file, keeps
    the default.
    """
    try:
        document = json.loads((registry / "settings.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return DEFAULT_PENDING_EXPIRY_SECONDS
    if not isinstance(document, dict):
        return DEFAULT_PENDING_EXPIRY_SECONDS
    value = document.get("pending_expiry_seconds")
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return DEFAULT_PENDING_EXPIRY_SECONDS
    seconds = float(value)
    if not math.isfinite(seconds) or not 1.0 <= seconds <= 604800.0:
        return DEFAULT_PENDING_EXPIRY_SECONDS
    return seconds


#: The direct-report cap when ``settings.json`` does not set one (#3015).
DEFAULT_DIRECT_REPORT_CAP = 8
#: Effective direct reports at which a split warning is printed, whatever
#: enabled cap is configured (#3015).
DIRECT_REPORT_WARNING_AT = 6
#: Uncounted live tree children at which the cap warns that the tree is
#: materially wider than the span it counts (#3129).
DIRECT_REPORT_TREE_WARNING_EXCESS = 3
#: Largest ``direct_report_cap`` accepted; 0 turns the cap off.
MAX_DIRECT_REPORT_CAP = 1000000
#: Largest ``settings.json`` read for the cap, as in the Rust edition.
_MAX_SETTINGS_BYTES = 64 * 1024
#: Nested JSON containers serde accepts: the Rust edition's
#: ``serde_json``, without ``unbounded_depth``, refuses the 128th, so
#: this edition refuses it too rather than reading a document the
#: other edition calls damaged.
_MAX_SERDE_NESTING = 127


def _serde_json(
    text: str,
    object_pairs_hook: Callable[[list[tuple[str, object]]], object] | None = None,
) -> object:
    """JSON parsed as the Rust edition's ``serde_json`` parses it.

    Plain ``json.loads`` accepts files ``serde_json`` refuses, so the
    editions could read different documents from one file (#3015,
    #3049): a non-standard constant, nesting past 127 containers, a
    lone surrogate escape in any key or string, and a number outside
    the finite ``f64`` range are unusable here too. An integer past
    ``u64``/``i64``, and ``-0``, read as the float ``serde_json``
    makes them, so neither is an integer. Duplicate keys are the
    caller's hook: settings keep serde's last value, an index entry
    refuses them at every depth.
    """
    def refuse_constant(value: str) -> object:
        raise ValueError(value)

    def parse_float(value: str) -> float:
        number = float(value)
        if not math.isfinite(number):
            raise ValueError("number out of range")
        return number

    def parse_int(value: str) -> int | float:
        if value == "-0":
            return -0.0
        if len(value.lstrip("-")) <= 20:
            number = int(value)
            if -(2**63) <= number < 2**64:
                return number
        return parse_float(value)

    # Scanned before decoding, not walked after it: serde_json refuses
    # deep nesting or a lone surrogate as it reads it, a discarded
    # duplicate key's value included, where a decoded document has
    # already lost that value. Brackets and escapes inside strings are
    # text; malformed JSON this scan lets through, the decoder refuses.
    depth = 0
    index = 0
    while index < len(text):
        character = text[index]
        index += 1
        if character in "{[":
            depth += 1
            if depth > _MAX_SERDE_NESTING:
                raise ValueError("nesting is too deep")
        elif character in "}]":
            depth = max(0, depth - 1)
        elif character == '"':
            while index < len(text):
                character = text[index]
                index += 1
                if character == '"':
                    break
                if character != "\\" or index >= len(text):
                    continue
                escape = text[index]
                index += 1
                if escape != "u":
                    continue
                digits = text[index:index + 4]
                if len(digits) < 4 or any(
                        digit not in "0123456789abcdefABCDEF"
                        for digit in digits):
                    continue
                code = int(digits, 16)
                index += 4
                if 0xD800 <= code <= 0xDBFF:
                    following = text[index:index + 6]
                    if (len(following) == 6 and following[:2] == "\\u"
                            and all(digit in "0123456789abcdefABCDEF"
                                    for digit in following[2:])
                            and 0xDC00 <= int(following[2:], 16) <= 0xDFFF):
                        index += 6
                    else:
                        raise ValueError("lone surrogate in hex escape")
                elif 0xDC00 <= code <= 0xDFFF:
                    raise ValueError("lone surrogate in hex escape")
    document: object = json.loads(
        text, parse_constant=refuse_constant,
        parse_float=parse_float, parse_int=parse_int,
        object_pairs_hook=object_pairs_hook)
    return document


def _settings_json(text: str) -> object:
    """``settings.json`` as the Rust edition parses it (#3015)."""
    return _serde_json(text)


def setting_value(registry: Path, key: str) -> object:
    """One key of ``registry/settings.json``, or ``None``, read tolerantly.

    The bounds match the Rust edition's ``setting_value``: a missing
    file, key or ``null`` is ``None``, and so is an unreadable,
    oversized, non-JSON or non-object file. Callers that warn about a
    damaged file read it themselves (:func:`direct_report_cap`); a
    caller whose default is always safe, such as the orientation's
    verdict words, takes this quiet form so a damaged settings file
    never stops a start or a help command.
    """
    try:
        with (registry / "settings.json").open("rb") as source:
            raw = source.read(_MAX_SETTINGS_BYTES + 1)
    except OSError:
        return None
    if len(raw) > _MAX_SETTINGS_BYTES:
        return None
    try:
        document = _settings_json(raw.decode("utf-8"))
    except (ValueError, RecursionError):
        return None
    if not isinstance(document, dict):
        return None
    return cast(dict[str, object], document).get(key)


def direct_report_cap(registry: Path) -> tuple[int, str | None]:
    """The registry's ``direct_report_cap`` (#3015), else 8.

    Read tolerantly, exactly as the other settings keys: a
    missing file, a missing key, or null is the default without
    comment, unknown keys are ignored, and an unreadable, oversized,
    non-JSON, or non-object file or an unusable value is also the
    default, with a warning for the caller to print. Only a JSON
    integer from 0 to 1000000 is usable (0 turns the cap off); a
    boolean or an integral float such as 8.0 is not an integer here.
    """
    path = registry / "settings.json"

    def fallback(problem: str) -> tuple[int, str | None]:
        return DEFAULT_DIRECT_REPORT_CAP, (
            f"{problem}; using the default direct-report cap of "
            f"{DEFAULT_DIRECT_REPORT_CAP}"
        )

    try:
        with path.open("rb") as source:
            raw = source.read(_MAX_SETTINGS_BYTES + 1)
    except FileNotFoundError:
        return DEFAULT_DIRECT_REPORT_CAP, None
    except OSError as exc:
        return fallback(f"cannot read {path}: {exc.strerror or exc}")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        return fallback(f"cannot read {path}: {exc}")
    if len(raw) > _MAX_SETTINGS_BYTES:
        return fallback(f"{path} is larger than {_MAX_SETTINGS_BYTES} bytes")

    try:
        document = _settings_json(text)
    except ValueError as exc:
        return fallback(f"{path} is not JSON: {exc}")
    except RecursionError:
        # Nesting within the size bound can still exhaust the decoder
        # on some interpreters; that is an unusable file, not a crash.
        return fallback(f"{path} is not JSON: nesting is too deep")
    if not isinstance(document, dict):
        return fallback(f"{path} is not a JSON object")
    settings = cast(dict[str, object], document)
    value = settings.get("direct_report_cap")
    if value is None:
        return DEFAULT_DIRECT_REPORT_CAP, None
    if isinstance(value, bool) or not isinstance(value, int) \
            or not 0 <= value <= MAX_DIRECT_REPORT_CAP:
        try:
            shown = json.dumps(value, ensure_ascii=False, separators=(",", ":"),
                               sort_keys=True)
        except RecursionError:
            # A value the decoder accepted can still exhaust the encoder.
            shown = "a deeply nested value"
        return fallback(
            f"direct_report_cap in {path} must be an integer from 0 to "
            f"{MAX_DIRECT_REPORT_CAP} (0 turns the cap off), got {shown}"
        )
    return value, None


SCHEMA = "agentctl-profiles/v1"
PROFILE_PATH = Path(".agentctl/profiles.json")
SHARED_PROFILE_PATH = Path("agentctl-profiles.json")
_SHARED_FORBIDDEN = frozenset(("env", "agentcloud", "masked_paths", "strict_mcp_config",
                               "coordinator_lean", "command_guard", "unset_env"))
_NAME = re.compile(r"[a-z][a-z0-9-]{0,31}\Z")
_ENVIRONMENT_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*\Z")
_SECRET_NAME = re.compile(r"(?:TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|API_KEY|PRIVATE_KEY)", re.I)
_SECRET_OPTION = re.compile(r"^--?(?:api[-_]?key|token|secret|password|passwd|credential)(?:=|$)", re.I)
_EFFORTS = frozenset(("none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"))
#: Per-harness levels, mirroring ``effort_levels`` in the Rust edition. Codex runs
#: through ultra: Codex validates the level against the chosen model itself.
_EFFORT_LEVELS = {
    "claude": ("low", "medium", "high", "xhigh", "max"),
    "muse": ("none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"),
    "codex": ("minimal", "low", "medium", "high", "xhigh", "max", "ultra"),
    "pi": ("none", "minimal", "low", "medium", "high", "xhigh", "max"),
}
_HARNESSES = frozenset(("codex", "claude", "muse", "agy", "pi", "agentcloud"))
#: Agentcloud profiles are listed and validated here but only the Rust edition launches them.
AGENTCLOUD_HARNESS = "agentcloud"
_CLOUD_DRIVERS = ("native", "claude-code", "codex", "muse-code", "pi")
_CLOUD_TEXT_FIELDS = ("envspec", "purpose", "workspace", "node_id")
_CLOUD_FIELDS = frozenset(("harness", "provision", "title", *_CLOUD_TEXT_FIELDS))
#: Placeholders the Rust launcher expands in ``title``, ``workspace``, and ``node_id``.
_CLOUD_PLACEHOLDERS = ("{name}", "{host}", "{fqdn}", "{cwd}")
#: Fixed sample values that check a template's shape, exactly as the Rust validator does.
_CLOUD_SAMPLE = {"{name}": "agent", "{host}": "host", "{fqdn}": "host.example", "{cwd}": "/directory"}
#: Options the launcher sets itself, or that must match every later agentcloud command.
_CLOUD_RESERVED_OPTIONS = frozenset((
    "--prompt", "--title", "--harness", "--model", "--effort", "--provision", "--envspec",
    "--purpose", "--workspace", "--node-id", "--ws-url", "--client-cert", "--client-key",
    "--as-crewmate",
))
_MODES = frozenset(("interactive", "headless"))
_MUSE_EXEC_OWNED_OPTIONS = frozenset(
    ("--", "--api-key-stdin", "--json", "--session-id", "--prompt-file")
)
_MAX_CONFIG_BYTES = 256 * 1024
_SYSTEM_GIT = Path("/usr/bin/git")


# The Codex option shapes the Rust launch builder consumes
# (`rs/agentctl/src/headless/codex.rs`), mirrored so both editions judge
# a bypass on the rendered exec rather than the raw vector.
_CODEX_KEEP_FLAGS = frozenset((
    "--strict-config", "--ignore-user-config", "--ignore-rules",
    "--dangerously-enable-internet-mode", "--secure-internet-mode",
    "--dangerously-disable-linux-sandbox", "--meta-sensitive-mode",
    "--meta-jail-audit-mode"))
_CODEX_VALUED = frozenset((
    "--model", "-m", "--effort", "--reasoning-effort", "-c", "--config",
    "--enable", "--disable", "--cyber-access-program", "--with-proxy",
    "--meta-agent-role", "--startup-context-mode",
    "--meta-force-enable-features", "--meta-tag", "--add-mcp-tools",
    "-s", "--sandbox", "-a", "--ask-for-approval", "-C", "--cd",
    "--add-dir", "-p", "--profile", "--color", "--local-provider",
    "-i", "--image", "--output-schema", "-o", "--output-last-message",
    "--env", "--remote", "--remote-auth-token-env", "--thread-source",
    "--meta-add-writable-dir"))
_CODEX_SHORT_VALUED = frozenset(("-m", "-c", "-s", "-a", "-C", "-p", "-i", "-o"))


def _codex_rendered_bypass(arguments: Sequence[str]) -> bool:
    """Whether the exec these arguments render to carries the bypass.

    The raw vector can't answer that: ``--color --yolo`` names the flag
    while the launch builder consumes it as ``--color``'s value, and
    everything after ``--`` is a positional. This mirrors the Rust
    builder's consumption -- known valued options take the next word,
    an unknown flag takes a following plain word, and attached short
    values (``-aon-request``) split the same way.
    """
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        index += 1
        if argument == "--":
            return False
        inline = None
        if (len(argument) > 2 and argument[0] == "-" and argument[1].isascii()
                and argument[1].isalpha() and argument[:2] in _CODEX_SHORT_VALUED):
            name, inline = argument[:2], argument[2:].removeprefix("=")
        elif "=" in argument and argument.startswith("-"):
            name, inline = argument.split("=", 1)
        else:
            name = argument
        if name in _CODEX_VALUED:
            if inline is None and index < len(arguments):
                index += 1
            continue
        if inline is not None:
            continue
        if name in ("--dangerously-bypass-approvals-and-sandbox", "--yolo"):
            return True
        if name in _CODEX_KEEP_FLAGS:
            continue
        if (argument.startswith("-") and index < len(arguments)
                and not arguments[index].startswith("-")):
            index += 1
    return False


def permission_bypass_flag(harness: str, argv: Sequence[str]) -> str | None:
    """The bypass flag to add for *harness*, or None when *argv* carries one (#1822).

    Verified against each harness's real ``--help``: claude takes
    ``--dangerously-skip-permissions`` or ``--permission-mode bypassPermissions``,
    codex takes ``--dangerously-bypass-approvals-and-sandbox`` or ``--yolo``, and
    muse takes ``--approval-mode never`` or ``--yolo``. Harnesses with no known requirement
    (agentcloud, agy, unknown) return None here; agentcloud's gap is reported
    by :func:`permission_bypass_warning` instead.
    """
    arguments = tuple(argv)

    def has_value(option: str, wanted: str) -> bool:
        return any(
            arguments[index] == option and arguments[index + 1] == wanted
            for index in range(len(arguments) - 1)
        ) or any(item == f"{option}={wanted}" for item in arguments)

    if harness == "claude":
        if "--dangerously-skip-permissions" in arguments or has_value(
            "--permission-mode", "bypassPermissions"
        ):
            return None
        return "--dangerously-skip-permissions (or --permission-mode bypassPermissions)"
    if harness == "codex":
        if _codex_rendered_bypass(arguments):
            return None
        return "--dangerously-bypass-approvals-and-sandbox (or --yolo)"
    if harness == "muse":
        if has_value("--approval-mode", "never") or "--yolo" in arguments:
            return None
        return "--approval-mode never (or --yolo)"
    return None


def require_permission_bypass(label: str, harness: str, argv: Sequence[str]) -> None:
    """Refuse a launch whose arguments carry no permission-bypass flag (#1822)."""
    flag = permission_bypass_flag(harness, argv)
    if flag is not None:
        raise AgentDeliveryError(
            f'{label} (harness "{harness}") has no permission-bypass flag: add {flag} '
            "to its argv (every agent runs on bypass permissions; without it the "
            "harness can park on a permission prompt with nobody answering)"
        )


def permission_bypass_warning(harness: str) -> str | None:
    """Why no bypass flag can be required of *harness* (#1822): warning only."""
    if harness == "agentcloud":
        return (
            "no bypass flag known: agentcloudctl has no permission-bypass or "
            "approval-off option (--dangerously-skip-sandbox is a sandbox switch, "
            "not permissions), so agentctl cannot require one for this harness"
        )
    return None


def blocking_question_warning(harness: str, argv: Sequence[str]) -> str | None:
    """Why this launch can park on a blocking question tool, if detectable (#1158).

    Only Muse is detectable from launch arguments alone: its
    ``request_user_input`` is withheld per run by
    ``--disable-request-user-input`` and Muse has no persistent settings
    key for it. Claude Code's AskUserQuestion is denied in its own settings
    files and Codex's request_user_input in its host config
    (``tools.experimental_request_user_input``), neither of which a profile's
    arguments show; the userguide names both.
    """
    if harness == "muse" and "--disable-request-user-input" not in argv:
        return (
            "does not pass --disable-request-user-input: a Muse launched this way can park "
            "its turn on request_user_input at the terminal, unread, until a person answers; "
            "a chat-driven coordinator (or any unattended lane) must pass it and ask over "
            "chat instead"
        )
    if harness == "pi" and not any(
        (
            argument in ("--exclude-tools", "-xt")
            and index + 1 < len(argv)
            and "ask_question" in argv[index + 1].split(",")
        )
        or (
            argument.startswith("--exclude-tools=")
            and "ask_question" in argument.partition("=")[2].split(",")
        )
        for index, argument in enumerate(argv)
    ):
        return (
            "does not exclude Pi's ask_question tool: a Pi pane launched this way can park "
            "its turn on a question at the terminal, unread, until a person answers, and "
            "agentctl does not answer Pi forms; pass --exclude-tools ask_question for an "
            "unattended lane, or run it headless, where extension dialogs are cancelled "
            "at once"
        )
    return None


class _DuplicateKey(ValueError):
    pass


@dataclass(frozen=True)
class LaunchProfile:
    """One validated profile; environment values are intentionally not printable."""

    name: str
    harness: str
    mode: str
    model: str | None
    reasoning_effort: str | None
    argv: tuple[str, ...]
    environment: tuple[str, ...]
    agentcloud: dict[str, object] | None = None
    #: Variable names this profile additionally requires at launch (#1429 launch-required-env).
    required_env: tuple[str, ...] = ()
    #: Muse plugin-hooks trust answer (#1932): "decline" or "trust".
    muse_hooks_trust: str | None = None
    #: Owner-declared off-limits paths (#2163); the Python edition refuses
    #: to launch with any, explicitly, rather than launching unmasked.
    masked_paths: tuple[str, ...] = ()
    #: Session variables to unset (#2163); likewise refused at launch here.
    unset_env: tuple[str, ...] = ()
    #: Start with no MCP servers (#2163); the Rust edition renders the
    #: per-harness form, this edition refuses at launch.
    no_mcp_servers: bool = False
    #: Coordinator-lean launch (#2322): the Rust edition renders its settings and
    #: hook; this edition refuses at launch rather than launching unconfined.
    coordinator_lean: bool = False
    #: Command guard (#2994): the Rust edition renders its PreToolUse hook;
    #: this edition refuses at launch rather than launching unguarded.
    command_guard: bool = False
    #: MCP config a Claude launch is pinned to (#2558); parsed here so a
    #: shared profiles file loads in both editions.
    strict_mcp_config: str | None = None
    #: Whether control edges are recorded (#2996); None keeps the default.
    record_edges: bool | None = None
    #: The guard's configured walk roots (#2999), parsed and reported
    #: here; only the Rust edition renders the hook that judges them.
    command_guard_protected_roots: tuple[str, ...] = ()
    command_guard_allowed_roots: tuple[str, ...] = ()
    #: Opt-in write sandbox (#1205): the Rust edition boxes the agent to
    #: the slot its cwd names, coercing a configured root isolation to
    #: userns for a harness with no root relay. This edition implements
    #: none of that, so it refuses the launch rather than running unboxed.
    write_sandbox: bool = False

    def public(self) -> dict[str, object]:
        """Return discovery metadata without argument or environment values."""
        result: dict[str, object] = {
            "name": self.name,
            "harness": self.harness,
            "mode": self.mode,
            "model": self.model,
            "reasoning_effort": self.reasoning_effort,
            "argv_count": len(self.argv),
            "environment": [entry.partition("=")[0] for entry in self.environment],
            "required_env": list(self.required_env),
        }
        if self.masked_paths:
            result["masked_paths"] = list(self.masked_paths)
        if self.unset_env:
            result["unset_env"] = list(self.unset_env)
        if self.no_mcp_servers:
            result["no_mcp_servers"] = True
        if self.strict_mcp_config is not None:
            result["strict_mcp_config"] = self.strict_mcp_config
        if self.coordinator_lean:
            result["coordinator_lean"] = True
            result["requires_edition"] = "rust"
        if self.command_guard:
            result["command_guard"] = True
            result["requires_edition"] = "rust"
        if self.command_guard_protected_roots:
            result["command_guard_protected_roots"] = list(self.command_guard_protected_roots)
        if self.command_guard_allowed_roots:
            result["command_guard_allowed_roots"] = list(self.command_guard_allowed_roots)
        if self.write_sandbox:
            result["write_sandbox"] = True
            result["requires_edition"] = "rust"
        if self.agentcloud is not None:
            result["agentcloud"] = dict(self.agentcloud)
            result["requires_edition"] = "rust"
        if self.harness == "pi":
            result["requires_edition"] = "rust"
        bypass = permission_bypass_warning(self.harness)
        if bypass is not None:
            result["permission_bypass_warning"] = bypass
        warning = blocking_question_warning(self.harness, self.argv)
        if warning is not None:
            result["blocking_question_warning"] = warning
        return result


def profile_path(cwd: str | Path) -> Path:
    """Return the only implicit profile location for *cwd*."""
    return Path(cwd).expanduser().resolve() / PROFILE_PATH


def _open_private_regular_file(path: Path) -> int:
    """Open and pin a same-user, single-link file below a private directory."""
    try:
        parent = path.parent.lstat()
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect profile config {path}: {exc}") from exc
    if stat.S_ISLNK(parent.st_mode) or not stat.S_ISDIR(parent.st_mode):
        raise AgentDeliveryError(f"profile config parent must be a real directory: {path.parent}")
    uid = os.getuid()
    if parent.st_uid != uid or parent.st_mode & 0o077:
        raise AgentDeliveryError(f"profile config must be private (directory 0700, file 0600): {path}")
    try:
        descriptor = os.open(
            path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
        )
    except OSError as exc:
        raise AgentDeliveryError(f"cannot open profile config {path}: {exc}") from exc
    metadata = os.fstat(descriptor)
    if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
            or metadata.st_uid != uid or metadata.st_mode & 0o077):
        os.close(descriptor)
        raise AgentDeliveryError(
            f"profile config must be a same-user private single-link regular file: {path}"
        )
    return descriptor


def _unique_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise _DuplicateKey(f"duplicate key {key!r}")
        result[key] = value
    return result


def _require_ignored(cwd: Path, path: Path) -> None:
    try:
        relative = path.relative_to(cwd)
    except ValueError as exc:
        raise AgentDeliveryError("profile config must remain below the selected working directory") from exc
    try:
        git = Path(os.path.realpath(_SYSTEM_GIT))
        metadata = git.stat()
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0
                or metadata.st_mode & (stat.S_IWGRP | stat.S_IWOTH)
                or not os.access(git, os.X_OK)):
            raise AgentDeliveryError(f"refusing unsafe Git executable: {git}")
        checked = subprocess.run(
            [str(git), "-C", str(cwd), "check-ignore", "--quiet", "--", str(relative)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
    except AgentDeliveryError:
        raise
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise AgentDeliveryError(f"cannot verify that profile config is ignored: {exc}") from exc
    if checked.returncode != 0:
        raise AgentDeliveryError(
            f"profile config is not ignored by Git: {relative}; add .agentctl/ to .gitignore"
        )


def _text(value: object, field: str, *, optional: bool = False) -> str | None:
    if value is None and optional:
        return None
    if not isinstance(value, str) or not value or "\0" in value:
        raise AgentDeliveryError(f"profile field {field} must be a nonempty NUL-free string")
    return value


def _value_option(value: str, short: str, long: str) -> bool:
    """Recognize both split and attached spellings of a value-taking option."""
    return (value == short or value == long or value.startswith(f"{long}=")
            or (not value.startswith("--") and value.startswith(short)
                and len(value) > len(short)))


def _codex_config_key(argv: tuple[str, ...], index: int) -> str | None:
    """Return the key assigned by one Codex ``-c``/``--config`` occurrence."""
    item = argv[index]
    assignment: str | None = None
    if item in ("-c", "--config"):
        if index + 1 < len(argv):
            assignment = argv[index + 1]
    elif item.startswith("--config="):
        assignment = item.removeprefix("--config=")
    elif not item.startswith("--") and item.startswith("-c") and len(item) > 2:
        assignment = item[2:].removeprefix("=")
    if assignment is None or "=" not in assignment:
        return None
    key = assignment.split("=", 1)[0].strip()
    if len(key) >= 2 and key[0] == key[-1] and key[0] in ('"', "'"):
        return key[1:-1]
    return key


def validate_raw_harness_arguments(
    harness: str, argv: tuple[str, ...] | list[str], *, label: str,
    structured_model: bool = False, structured_effort: bool = False,
    structured_resume: bool = False,
) -> None:
    """Keep structured model and effort settings authoritative over raw argv."""
    validate_structured_harness_argument_conflicts(
        harness, argv, label=label,
        structured_model=structured_model,
        structured_effort=structured_effort,
        structured_resume=structured_resume,
    )
    arguments = tuple(argv)
    option_keys = [item.split("=", 1)[0] for item in arguments if item.startswith("-")]
    config_keys = {
        key for index in range(len(arguments))
        if (key := _codex_config_key(arguments, index)) is not None
    } if harness == "codex" else set()
    has_codex_config = harness == "codex" and any(
        _value_option(item, "-c", "--config") for item in arguments
    )
    if (any(_value_option(item, "-m", "--model") for item in arguments)
            or "model" in config_keys):
        raise AgentDeliveryError(f"{label} must set model with the model field")
    if (any(key in ("--reasoning-effort", "--effort", "--thinking") for key in option_keys)
            or any(item.startswith("model_reasoning_effort=") for item in arguments)
            or "model_reasoning_effort" in config_keys):
        raise AgentDeliveryError(
            f"{label} must set reasoning effort with the reasoning_effort field"
        )
    if (harness == "codex" and (structured_model or structured_effort)
            and (has_codex_config
                 or any(_value_option(item, "-p", "--profile") for item in arguments))):
        raise AgentDeliveryError(
            f"{label} cannot combine structured model or reasoning effort "
            "with raw Codex config or profile arguments"
        )


def raw_resume_selector(harness: str, argv: tuple[str, ...] | list[str]) -> bool:
    """Whether raw ``argv`` picks an existing conversation (owner 358 review).

    ``resume ID`` for Codex and Muse, Claude's ``--resume``/``--continue``,
    and the agy and Pi selectors. Pi's ``--no-session`` isn't one, because
    an ephemeral run is fresh, and Claude's ``--session-id`` isn't either,
    since agentctl assigns it for new conversations. Freshness and the
    structured-resume conflict share this, as they do in Rust.
    """
    arguments = tuple(argv)
    keys = [item.split("=", 1)[0] for item in arguments]
    return (
        harness in ("codex", "muse") and "resume" in arguments
    ) or (
        harness == "claude" and any(
            _value_option(item, "-r", "--resume") or item in ("-c", "--continue")
            for item in arguments
        )
    ) or (
        harness == "agy" and any(
            key in ("--conversation", "--resume", "--continue", "-r", "-c")
            for key in keys
        )
    ) or (
        harness == "pi" and any(
            key in ("--session", "--session-id", "--continue", "-c",
                    "--resume", "-r", "--fork")
            for key in keys
        )
    )


def validate_structured_harness_argument_conflicts(
    harness: str, argv: tuple[str, ...] | list[str], *, label: str,
    structured_model: bool = False, structured_effort: bool = False,
    structured_resume: bool = False,
) -> None:
    """Reject only raw arguments that duplicate an active structured selector.

    The primary CLI and profiles apply the stricter raw-policy validator above.
    This narrower check protects direct API callers while leaving raw arguments
    unchanged when the corresponding structured field is absent.
    """
    arguments = tuple(argv)
    option_keys = [item.split("=", 1)[0] for item in arguments if item.startswith("-")]
    config_keys = {
        key for index in range(len(arguments))
        if (key := _codex_config_key(arguments, index)) is not None
    } if harness == "codex" else set()
    if structured_model and (
        any(_value_option(item, "-m", "--model") for item in arguments)
        or "model" in config_keys
    ):
        raise AgentDeliveryError(f"{label} must set model with the model field")
    if structured_effort and (
        any(key in ("--reasoning-effort", "--effort", "--thinking") for key in option_keys)
        or any(item.startswith("model_reasoning_effort=") for item in arguments)
        or "model_reasoning_effort" in config_keys
    ):
        raise AgentDeliveryError(
            f"{label} must set reasoning effort with the reasoning_effort field"
        )
    if (harness == "codex" and (structured_model or structured_effort)
            and ("profile" in config_keys
                 or any(_value_option(item, "-p", "--profile") for item in arguments))):
        raise AgentDeliveryError(
            f"{label} cannot combine structured model or reasoning effort "
            "with a raw Codex profile selector"
        )
    # Pi's --no-session conflicts with a structured resume even
    # though it resumes nothing, so the conflict adds it back. The
    # agy selectors join here too; Rust always refused them.
    duplicate_resume = raw_resume_selector(harness, arguments) or (
        harness == "pi"
        and any(item.split("=", 1)[0] == "--no-session" for item in arguments)
    )
    if structured_resume and duplicate_resume:
        raise AgentDeliveryError(
            f"{label} cannot repeat the structured resume selector in raw arguments"
        )


def _single_line(value: object) -> bool:
    return (isinstance(value, str) and bool(value.strip())
            and not any(character in value for character in "\0\n\r"))


def _expand_cloud_template(label: str, field: str, template: str) -> str:
    """Expand ``template`` with the sample values; refuse any unknown placeholder."""
    expanded: list[str] = []
    rest = template
    while (start := rest.find("{")) >= 0:
        expanded.append(rest[:start])
        end = rest.find("}", start)
        placeholder = rest[start:end + 1] if end >= 0 else ""
        if placeholder not in _CLOUD_PLACEHOLDERS:
            raise AgentDeliveryError(
                f"{label} agentcloud {field} {template!r} has an unknown placeholder; "
                f"use {', '.join(_CLOUD_PLACEHOLDERS)}"
            )
        expanded.append(_CLOUD_SAMPLE[placeholder])
        rest = rest[start + len(placeholder):]
    expanded.append(rest)
    return "".join(expanded)


def _agentcloud_settings(name: str, raw: object) -> dict[str, object]:
    """Validate an ``agentcloud`` block with the same rules as the Rust launcher."""
    label = f"profile {name!r}"
    if raw is None:
        raw = {}
    if not isinstance(raw, dict):
        raise AgentDeliveryError(f"{label} agentcloud must be an object")
    driver = raw.get("harness")
    if driver is not None and driver not in _CLOUD_DRIVERS:
        raise AgentDeliveryError(
            f"{label} has unsupported agentcloud driver {driver!r}; use one of {', '.join(_CLOUD_DRIVERS)}"
        )
    provision = raw.get("provision", False)
    if not isinstance(provision, bool):
        raise AgentDeliveryError(f"{label} agentcloud provision must be true or false")
    settings: dict[str, object] = {"harness": driver, "provision": provision}
    expanded: dict[str, object] = {}
    for field in (*_CLOUD_TEXT_FIELDS, "title"):
        value = raw.get(field)
        sample = value
        if isinstance(value, str) and field in ("workspace", "node_id", "title"):
            sample = _expand_cloud_template(label, field, value)
        if sample is not None and not _single_line(sample):
            raise AgentDeliveryError(
                f"{label} agentcloud {field} must be a nonempty single-line string"
            )
        expanded[field] = sample
        # Like the Rust edition, an absent title is omitted rather than listed as null.
        if field != "title" or value is not None:
            settings[field] = value
    if not provision and (settings["envspec"] is not None or settings["purpose"] is not None):
        raise AgentDeliveryError(
            f"{label} sets an agentcloud envspec or purpose without provision; "
            "enable provision (--provision) or remove them"
        )
    if provision and settings["node_id"] is not None:
        raise AgentDeliveryError(
            f"{label} cannot both provision a fresh node and bind node_id; choose one"
        )
    workspace = expanded["workspace"]
    if isinstance(workspace, str) and not workspace.startswith("/"):
        raise AgentDeliveryError(
            f"{label} agentcloud workspace must be an absolute path on the session's node"
        )
    return settings


def validate_agentcloud_create_arguments(argv: tuple[str, ...], *, label: str) -> None:
    """Allow only literal long ``agentcloudctl create`` options that the launcher does not own."""
    for item in argv:
        key = item.split("=", 1)[0]
        if not item.startswith("--") or key == "--":
            raise AgentDeliveryError(
                f"{label} agentcloud argument {item!r} must be a long option; join values as "
                "--option=value because positional values and short options are reserved"
            )
        if key in _CLOUD_RESERVED_OPTIONS:
            raise AgentDeliveryError(
                f"{label} cannot pass {key} through raw agentcloud arguments; agentctl sets it "
                "from the name, brief, model, reasoning effort, or structured agentcloud "
                "settings, and endpoint or identity options must match every later agentctl verb"
            )


def _required_names(value: object, label: str) -> tuple[str, ...]:
    """Validate one ``required_env`` name list: unique, well-formed variable names."""
    if value is None:
        return ()
    if not isinstance(value, list):
        raise AgentDeliveryError(f"{label} required_env must be an array of environment variable names")
    names: list[str] = []
    for item in cast(list[object], value):
        if not isinstance(item, str) or _ENVIRONMENT_NAME.fullmatch(item) is None:
            raise AgentDeliveryError(f"{label} required_env names must match [A-Za-z_][A-Za-z0-9_]*")
        if item in names:
            raise AgentDeliveryError(f"{label} required_env names {item!r} twice")
        names.append(item)
    return tuple(names)


def registry_required_env(value: object) -> dict[str, tuple[str, ...]]:
    """Validate the top-level ``required_env`` object: harness to required names."""
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise AgentDeliveryError(
            "profile config required_env must be an object mapping a harness to an array of environment variable names"
        )
    result: dict[str, tuple[str, ...]] = {}
    for harness, names in cast(dict[str, object], value).items():
        if harness not in _HARNESSES:
            raise AgentDeliveryError(
                f"profile config required_env has unsupported harness {harness!r}; use one of {', '.join(sorted(_HARNESSES))}"
            )
        result[harness] = _required_names(names, f"profile config required_env for harness {harness!r}")
    return result


def effective_environment(
    entries: Sequence[str], ambient: dict[str, str] | None = None,
) -> dict[str, str]:
    """The environment a launch will see: the caller's, overridden by literal entries."""
    result = dict(os.environ if ambient is None else ambient)
    for entry in entries:
        key, _sep, val = entry.partition("=")
        result[key] = val
    return result


def check_required_env(
    harness: str, effective: dict[str, str], *,
    registry_required: dict[str, tuple[str, ...]],
    profile: LaunchProfile | None = None,
    profiles: Sequence[LaunchProfile] = (),
) -> None:
    """Refuse a launch missing a required variable (#1429 launch-required-env).

    A variable counts only when present and nonempty in the launched process's
    environment. The refusal names each missing variable and the config that
    declared it, and suggests a profile that sets the missing names.
    """
    declared: list[tuple[str, str]] = []
    seen: set[str] = set()
    for var in registry_required.get(harness, ()):
        if var not in seen:
            seen.add(var)
            declared.append((var, f"registry required_env for harness {harness!r} in profiles.json"))
    if profile is not None:
        for var in profile.required_env:
            if var not in seen:
                seen.add(var)
                declared.append((var, f"profile {profile.name!r} required_env"))
    missing = [(var, source) for var, source in declared if not effective.get(var)]
    if not missing:
        return
    detail = ", ".join(f"{var} (declared by {source})" for var, source in missing)
    missing_names = {var for var, _source in missing}
    suggestion = "set the variable(s) in the launch environment or use a profile that sets them"
    for candidate in sorted(profiles, key=lambda item: item.name):
        if candidate.harness != harness or (profile is not None and candidate.name == profile.name):
            continue
        if missing_names <= {entry.partition("=")[0] for entry in candidate.environment}:
            suggestion = (
                f"use --profile {candidate.name!r} (it sets {', '.join(sorted(missing_names))}) "
                "or set the variable(s) in the launch environment"
            )
            break
    raise AgentDeliveryError(
        f"refusing to launch harness {harness!r}: required environment variable(s) "
        f"missing or empty: {detail}; {suggestion}"
    )


def required_env_for_launch(
    cwd: str | Path, registry: str | Path, profile_name: str | None = None,
) -> tuple[dict[str, tuple[str, ...]], LaunchProfile | None, tuple[LaunchProfile, ...]]:
    """Registry requirements, the selected profile, and all profiles for one launch.

    Reads only the ``required_env`` key plus the profile definitions, so a
    profile-less ``--harness X`` launch cannot bypass a registry requirement.
    No config file means no requirements (backward compatible).
    """
    root = configuration_root(cwd, registry, absent_ok=True)
    raw = _config_object_at(root)
    if raw is None:
        return {}, None, ()
    registry_required = registry_required_env(raw.get("required_env"))
    profiles: dict[str, LaunchProfile] = {}
    try:
        _path, profiles = load_profiles(root)
    except AgentDeliveryError:
        profiles = {}
    selected = profiles.get(profile_name) if profile_name is not None else None
    return registry_required, selected, tuple(profiles.values())


def _config_object_at(root: Path) -> dict[str, object] | None:
    """The raw config object at *root*, reusing the registry-policy reader."""
    return _registry_policy(root / ".agentctl")


def _profile(name: str, raw: object) -> LaunchProfile:
    if not _NAME.fullmatch(name):
        raise AgentDeliveryError(f"invalid profile name {name!r}; use lowercase letters, digits, and hyphens")
    if not isinstance(raw, dict):
        raise AgentDeliveryError(f"profile {name!r} must be an object")
    # Only the Rust edition records control edges; this edition accepts the switch and records none.
    if "record_edges" in raw and not isinstance(raw["record_edges"], bool):
        raise AgentDeliveryError(f"profile {name!r} record_edges must be true or false")
    # Only the Rust edition's chat bridge stamps a request with these; this edition checks them.
    for field, allowed in (("role", _ROLES), ("protocol", _PROTOCOLS)):
        if raw.get(field) is not None and raw[field] not in allowed:
            raise AgentDeliveryError(
                f"profile {name!r} {field} must be one of {', '.join(allowed)}, not {raw[field]!r}"
            )
    harness = _text(raw.get("harness"), f"{name}.harness")
    mode = _text(raw.get("mode"), f"{name}.mode")
    assert harness is not None and mode is not None
    if harness not in _HARNESSES:
        raise AgentDeliveryError(f"profile {name!r} has unsupported harness {harness!r}")
    if mode not in _MODES:
        raise AgentDeliveryError(f"profile {name!r} has unsupported mode {mode!r}")
    supported = (
        harness in ("codex", "claude", "muse", "pi", AGENTCLOUD_HARNESS)
        if mode == "interactive"
        else harness in ("codex", "agy", "muse")
    )
    if not supported:
        raise AgentDeliveryError(
            f"profile {name!r} has unsupported harness/mode combination "
            f"{harness!r}/{mode!r}"
        )
    model = _text(raw.get("model"), f"{name}.model", optional=True)
    effort = _text(raw.get("reasoning_effort"), f"{name}.reasoning_effort", optional=True)
    if effort is not None and effort not in _EFFORTS:
        raise AgentDeliveryError(f"profile {name!r} has unsupported reasoning effort {effort!r}")
    raw_argv = raw.get("argv", [])
    if not isinstance(raw_argv, list) or any(not isinstance(item, str) or not item or "\0" in item for item in raw_argv):
        raise AgentDeliveryError(f"profile {name!r} argv must be an array of nonempty NUL-free strings")
    argv = tuple(cast(list[str], raw_argv))
    if mode == "headless" and harness != "muse" and argv:
        raise AgentDeliveryError(
            f"profile {name!r} headless {harness} does not support raw argv"
        )
    if mode == "headless" and harness != "muse" and effort is not None:
        raise AgentDeliveryError(
            f"profile {name!r} headless {harness} does not support reasoning_effort"
        )
    for index, item in enumerate(argv):
        if _SECRET_OPTION.match(item) or (index and _SECRET_OPTION.match(argv[index - 1])):
            raise AgentDeliveryError(f"profile {name!r} argv appears to contain a secret; use the harness credential store")
    agentcloud: dict[str, object] | None = None
    if harness == AGENTCLOUD_HARNESS:
        validate_agentcloud_create_arguments(argv, label=f"profile {name!r}")
        agentcloud = _agentcloud_settings(name, raw.get("agentcloud"))
    elif raw.get("agentcloud") is not None:
        # An explicit null means absent, as in the Rust edition.
        raise AgentDeliveryError(
            f"profile {name!r} has an agentcloud block but harness {harness!r}; "
            'use harness "agentcloud" or remove the block'
        )
    else:
        # Structured and runner-owned settings never enter raw argv. This removes
        # order-dependent precedence and keeps the headless session/prompt binding
        # under agentctl's control.
        validate_raw_harness_arguments(
            harness, argv, label=f"profile {name!r}",
            structured_model=model is not None, structured_effort=effort is not None,
        )
    if harness == "muse" and mode == "headless":
        validate_muse_headless_arguments(argv, profile=name)
    raw_env = raw.get("env", {})
    if not isinstance(raw_env, dict):
        raise AgentDeliveryError(f"profile {name!r} env must be an object")
    if mode == "headless" and raw_env:
        raise AgentDeliveryError(
            f"profile {name!r} headless mode does not support environment entries"
        )
    environment: list[str] = []
    for key in sorted(raw_env):
        value = raw_env[key]
        if not isinstance(key, str) or _ENVIRONMENT_NAME.fullmatch(key) is None or "\0" in key:
            raise AgentDeliveryError(f"profile {name!r} has an invalid environment variable name")
        if _SECRET_NAME.search(key):
            raise AgentDeliveryError(f"profile {name!r} environment {key!r} appears secret; use the harness credential store")
        if not isinstance(value, str) or "\0" in value:
            raise AgentDeliveryError(f"profile {name!r} environment values must be NUL-free strings")
        environment.append(f"{key}={value}")
    required = _required_names(raw.get("required_env"), f"profile {name!r}")
    masked = raw.get("masked_paths")
    if masked is not None and (
        not isinstance(masked, list)
        or any(not isinstance(item, str) or not item.startswith("/") or "\0" in item for item in masked)
    ):
        raise AgentDeliveryError(f"profile {name!r} masked_paths must be an array of absolute paths")
    unset = raw.get("unset_env")
    if unset is not None and (
        not isinstance(unset, list)
        or any(not isinstance(item, str) or _ENVIRONMENT_NAME.fullmatch(item) is None for item in unset)
    ):
        raise AgentDeliveryError(f"profile {name!r} unset_env must be an array of environment variable names")
    hooks_trust = _hooks_trust_setting(raw.get("muse_hooks_trust"), f"profile {name!r}")
    # #2421: checked at load in both editions; only the Rust edition acts on them.
    _permission_settings(raw, f"profile {name!r}")
    # #1822: every interactive launch carries its harness's bypass flag.
    # Headless profiles are exempt at load: codex/agy headless argv is
    # empty by rule, and this edition runs no headless Claude.
    if mode == "interactive":
        require_permission_bypass(f'profile "{name}"', harness, argv)
    no_mcp = raw.get("no_mcp_servers")
    if no_mcp is not None and not isinstance(no_mcp, bool):
        raise AgentDeliveryError(f"profile {name!r} no_mcp_servers must be true or false")
    # #1205: judged as the Rust edition judges it, though this edition
    # only needs to know the sandbox is on, to refuse the launch.
    boxed = raw.get("write_sandbox")
    if boxed is not None and not isinstance(boxed, bool):
        raise AgentDeliveryError(f"profile {name!r} write_sandbox must be true or false")
    if boxed and harness == AGENTCLOUD_HARNESS:
        raise AgentDeliveryError(f"profile {name!r} write_sandbox does not apply to agentcloud agents")
    # #2322: the Rust edition validates the setting in full; this edition only
    # needs to know it is on, to refuse the launch.
    lean = raw.get("coordinator_lean")
    if lean is not None and not isinstance(lean, (bool, dict)):
        raise AgentDeliveryError(f"profile {name!r} coordinator_lean must be true, false, or an object")
    if lean and harness != "claude":
        raise AgentDeliveryError(f"profile {name!r} coordinator_lean applies only to harness claude")
    guard, guard_protected, guard_allowed = _command_guard(raw.get("command_guard"), name)
    if guard and harness != "claude":
        raise AgentDeliveryError(f"profile {name!r} command_guard applies only to harness claude")
    strict_mcp = raw.get("strict_mcp_config")
    if strict_mcp is not None and not isinstance(strict_mcp, str):
        raise AgentDeliveryError(f"profile {name!r} strict_mcp_config must be a string")
    if strict_mcp is not None and harness != "claude":
        raise AgentDeliveryError(f"profile {name!r} strict_mcp_config applies only to harness claude")
    if strict_mcp is not None and not os.path.isabs(strict_mcp):
        raise AgentDeliveryError(f"profile {name!r} strict_mcp_config must be an absolute path")
    if strict_mcp is not None and (bool(no_mcp) or bool(lean)):
        raise AgentDeliveryError(f"profile {name!r} strict_mcp_config cannot combine with no_mcp_servers or coordinator_lean")
    return LaunchProfile(
        name, harness, mode, model, effort, argv, tuple(environment), agentcloud,
        required, hooks_trust, tuple(masked or ()), tuple(unset or ()), bool(no_mcp) or bool(lean),
        bool(lean), guard, strict_mcp, raw.get("record_edges"),
        guard_protected, guard_allowed, bool(boxed),
    )


def _command_guard(value: object, name: str) -> tuple[bool, tuple[str, ...], tuple[str, ...]]:
    """A profile's ``command_guard`` (#2994/#2999), as the Rust edition
    parses it: absent or false is off, true the plain guard, an object
    absolute ``protected_roots`` and ``allowed_roots`` the fleet spells
    itself. This edition reports them and refuses the launch."""
    if value is None or value is False:
        return False, (), ()
    if value is True:
        return True, (), ()
    if not isinstance(value, dict):
        raise AgentDeliveryError(f"profile {name!r} command_guard must be true, false, or an object")
    lists: dict[str, tuple[str, ...]] = {}
    for key, item in value.items():
        if key not in ("protected_roots", "allowed_roots"):
            raise AgentDeliveryError(
                f"profile {name!r} command_guard has unknown key {key!r}; "
                "use protected_roots and/or allowed_roots"
            )
        if not isinstance(item, list):
            raise AgentDeliveryError(f"profile {name!r} command_guard.{key} must be an array of absolute paths")
        if len(item) > 64:
            raise AgentDeliveryError(f"profile {name!r} command_guard.{key} lists more than 64 roots")
        if any(
            not isinstance(path, str) or not path.startswith("/")
            or any(unicodedata.category(character) == "Cc" for character in path)
            for path in item
        ):
            raise AgentDeliveryError(f"profile {name!r} command_guard.{key} entries must be absolute paths")
        if len(set(item)) != len(item):
            raise AgentDeliveryError(f"profile {name!r} command_guard.{key} names a root twice")
        lists[key] = tuple(cast(list[str], item))
    if lists.get("allowed_roots") and not lists.get("protected_roots"):
        raise AgentDeliveryError(
            f"profile {name!r} command_guard.allowed_roots needs protected_roots: "
            "an allowed root exempts a walk only from a protected one"
        )
    return True, lists.get("protected_roots", ()), lists.get("allowed_roots", ())


def _workspace(value: object) -> str | None:
    if value is None:
        return None
    try:
        encoded_length = len(value.encode()) if isinstance(value, str) else 0
    except UnicodeEncodeError:
        encoded_length = 129
    if (not isinstance(value, str) or not value or encoded_length > 128
            or value.strip() != value
            or any(unicodedata.category(character) == "Cc" for character in value)):
        raise AgentDeliveryError(
            "profile config workspace must be 1-128 bytes, have no surrounding "
            "whitespace, and contain no control characters"
        )
    return value


def _term_backend(value: object) -> str | None:
    # Shared with the Rust edition, which selects its terminal backend from
    # this key. This edition's interactive adapter is Herdr-only, so the key
    # is validated for the shared file and otherwise ignored here.
    if value is None:
        return None
    if not isinstance(value, str) or value not in ("herdr", "tmux"):
        raise AgentDeliveryError(
            f'profile config term_backend must be "herdr" or "tmux", got {value!r}'
        )
    return value


def _wrkslots(value: object) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str) or not value or "\0" in value or not os.path.isabs(value):
        raise AgentDeliveryError("profile config wrkslots must be an absolute path to the wrkslots command")
    return value


_MAX_PATH_PREPEND = 16
_MAX_LAUNCH_PATH_BYTES = 4096


@dataclass(frozen=True)
class LaunchEnv:
    """The registry-wide launch environment (``launch_env`` in ``profiles.json``).

    Every interactive agent this registry starts or revives gets it: before the
    harness command line, agentctl types one ``export`` line into the pane's
    shell, after that shell's startup files have run, so ``path_prepend`` stays
    first on the harness ``PATH`` under Herdr and tmux alike, and ``env_file``
    becomes ``BASH_ENV``, which every non-interactive ``bash -c`` tool shell
    sources afresh (editing the file reaches running agents on their next tool
    call).
    """

    env_file: str | None
    path_prepend: tuple[str, ...]

    def shell_line(self) -> str:
        """The one line typed before the harness; a leading space keeps it out of history."""
        assignments = []
        if self.env_file is not None:
            assignments.append(f"BASH_ENV={_single_quote(self.env_file)}")
        if self.path_prepend:
            assignments.append(f'PATH={_single_quote(":".join(self.path_prepend))}:"$PATH"')
        return " export " + " ".join(assignments)

    def codex_needs_non_login_shell(self) -> bool:
        """Codex's login-shell snapshot can reorder a PATH prefix; ``allow_login_shell=false`` keeps it."""
        return bool(self.path_prepend)

    def check_present(self) -> None:
        """Refuse a launch whose configured file or directories do not exist."""
        if self.env_file is not None and not os.path.isfile(self.env_file):
            raise AgentDeliveryError(
                f"profile config launch_env.env_file is not a readable regular file: {self.env_file}"
            )
        for directory in self.path_prepend:
            if not os.path.isdir(directory):
                raise AgentDeliveryError(
                    f"profile config launch_env.path_prepend entry is not a directory: {directory}"
                )


def _single_quote(value: str) -> str:
    return "'" + value.replace("'", "'\\''") + "'"


def _launch_path(value: object) -> str | None:
    if (not isinstance(value, str) or not value
            or len(value.encode("utf-8")) > _MAX_LAUNCH_PATH_BYTES
            or not os.path.isabs(value)
            or any(unicodedata.category(char) == "Cc" for char in value)):
        return None
    return value


def _launch_env(value: object) -> LaunchEnv | None:
    """The optional ``launch_env`` key: ``{"env_file": ABS, "path_prepend": [ABS, ...]}``."""
    if value is None:
        return None
    if not isinstance(value, dict):
        raise AgentDeliveryError(
            "profile config launch_env must be an object with env_file and/or path_prepend"
        )
    for key in value:
        if key not in ("env_file", "path_prepend"):
            raise AgentDeliveryError(
                f"profile config launch_env has unknown key {json.dumps(key)}; use env_file and/or path_prepend"
            )
    env_file = None
    if value.get("env_file") is not None:
        env_file = _launch_path(value["env_file"])
        if env_file is None:
            raise AgentDeliveryError(
                "profile config launch_env.env_file must be an absolute path without control characters"
            )
    directories: list[str] = []
    raw_prepend = value.get("path_prepend")
    if raw_prepend is not None:
        if not isinstance(raw_prepend, list):
            raise AgentDeliveryError(
                "profile config launch_env.path_prepend must be an array of absolute directories"
            )
        for entry in raw_prepend:
            directory = _launch_path(entry)
            if directory is None or ":" in directory:
                raise AgentDeliveryError(
                    "profile config launch_env.path_prepend entries must be absolute directories "
                    "without ':' or control characters"
                )
            if directory in directories:
                raise AgentDeliveryError(
                    f"profile config launch_env.path_prepend names {directory} twice"
                )
            directories.append(directory)
        if not directories or len(directories) > _MAX_PATH_PREPEND:
            raise AgentDeliveryError(
                f"profile config launch_env.path_prepend must list 1-{_MAX_PATH_PREPEND} directories"
            )
    if env_file is None and not directories:
        raise AgentDeliveryError("profile config launch_env must set env_file and/or path_prepend")
    return LaunchEnv(env_file, tuple(directories))


def _hooks_trust_setting(value: object, label: str) -> str | None:
    """Validate one `muse_hooks_trust` value (#1932): fail closed."""
    if value is None:
        return None
    if not isinstance(value, str) or value not in ("decline", "trust"):
        raise AgentDeliveryError(
            f"{label} muse_hooks_trust must be \"decline\" or \"trust\", not {value!r}"
        )
    return value


def _permission_settings(raw: dict[str, object], label: str) -> None:
    """Validate the #2421 agentctl-asks-never-block keys of one object (a
    profile or the top level), failing closed as the Rust edition does:
    `permission_prompts` "deny" or "report", `approval_timeout_s` 0 or 10 to
    86400, `permission_deny_after_s` 0 to 3600. The Python edition runs no
    watcher sweep and no headless Claude, so it only checks them."""
    prompts = raw.get("permission_prompts")
    if prompts is not None and prompts not in ("deny", "report"):
        raise AgentDeliveryError(
            f'{label} permission_prompts must be "deny" or "report", not {json.dumps(prompts)}'
        )
    timeout = raw.get("approval_timeout_s")
    if timeout is not None and (
        isinstance(timeout, bool) or not isinstance(timeout, int) or not (timeout == 0 or 10 <= timeout <= 86400)
    ):
        raise AgentDeliveryError(
            f"{label} approval_timeout_s must be 0 (deny at once) or a whole number of seconds "
            f"from 10 to 86400, not {json.dumps(timeout)}"
        )
    after = raw.get("permission_deny_after_s")
    if after is not None and (isinstance(after, bool) or not isinstance(after, int) or not 0 <= after <= 3600):
        raise AgentDeliveryError(
            f"{label} permission_deny_after_s must be a whole number of seconds from 0 to 3600, "
            f"not {json.dumps(after)}"
        )


def hooks_trust_policy(
    cwd: str | Path, registry: str | Path, profile_name: str | None = None,
) -> tuple[str, str]:
    """The Muse plugin-hooks trust answer for one launch (#1932).

    Returns (decision, source): the per-profile `muse_hooks_trust` in
    profiles.json wins, then the file's top-level registry default, then
    the built-in "decline" (Continue without trusting). "trust" (Trust
    all and continue) is returned only when a setting explicitly says
    so; an invalid value refuses here, at load.
    """
    root = configuration_root(cwd, registry, absent_ok=True)
    raw = _config_object_at(root)
    if raw is not None:
        profiles = raw.get("profiles")
        if profile_name is not None and isinstance(profiles, dict):
            profile = profiles.get(profile_name)
            if isinstance(profile, dict) and profile.get("muse_hooks_trust") is not None:
                return (
                    cast(str, _hooks_trust_setting(profile["muse_hooks_trust"], f"profile {profile_name!r}")),
                    f"profile {profile_name!r} in profiles.json",
                )
        if raw.get("muse_hooks_trust") is not None:
            return (
                cast(str, _hooks_trust_setting(raw["muse_hooks_trust"], "registry default")),
                "registry default in profiles.json",
            )
    return ("decline", "built-in default")


# Unknown top-level keys are warned about once and ignored rather than refused, so a key a newer
# agentctl adds never breaks an older one reading the same file. Keys inside a profile stay strict.
_KNOWN_TOP_LEVEL_KEYS = frozenset({
    "schema", "profiles", "workspace", "wrkslots", "term_backend", "launch_env", "required_env", "muse_hooks_trust",
    "permission_prompts", "permission_deny_after_s", "approval_timeout_s",
})
_PROFILE_FIELDS = frozenset({
    "harness", "mode", "model", "reasoning_effort", "argv", "env", "agentcloud", "record_edges",
    "role", "protocol", "required_env", "muse_hooks_trust", "masked_paths", "unset_env",
    "no_mcp_servers", "coordinator_lean", "command_guard", "strict_mcp_config", "write_sandbox",
    "permission_prompts", "permission_deny_after_s", "approval_timeout_s",
})
_ROLES = ("coordinator", "liaison", "coordinator-hands", "worker")
_PROTOCOLS = ("self-tooling", "hands-delegating")


def _unknown_key_paths(raw: dict[str, object]) -> set[str]:
    """Name, by dotted path, each key a newer agentctl may have added (#809
    chat-bridge-json-forward-compat): at the top, in a profile, or in its agentcloud settings."""
    paths = set(raw) - _KNOWN_TOP_LEVEL_KEYS
    for name, profile in cast(dict[str, object], raw["profiles"]).items():
        if not isinstance(profile, dict):
            continue
        paths |= {f"profiles.{name}.{key}" for key in set(profile) - _PROFILE_FIELDS}
        cloud = profile.get("agentcloud")
        if isinstance(cloud, dict):
            paths |= {f"profiles.{name}.agentcloud.{key}" for key in set(cloud) - _CLOUD_FIELDS}
    return paths
_warned_unknown_keys = False


def unknown_keys_warning(path: Path, unknown: set[str]) -> str | None:
    """Return the one-line warning for keys this edition does not know, if any."""
    if not unknown:
        return None
    return (
        f"agentctl: warning: profile config {path} has key(s) this agentctl does not know: "
        f"{', '.join(sorted(unknown))}; ignoring them (a newer agentctl may use them)"
    )


def _read_json(data: bytes, path: Path) -> dict[str, object]:
    try:
        raw: object = json.loads(data.decode("utf-8"), object_pairs_hook=_unique_object)
    except (UnicodeError, json.JSONDecodeError, RecursionError, _DuplicateKey) as exc:
        raise AgentDeliveryError(f"cannot read profile config {path}: {exc}") from exc
    if not isinstance(raw, dict) or not {"schema", "profiles"}.issubset(raw):
        raise AgentDeliveryError("profile config must contain schema and profiles")
    if raw.get("schema") != SCHEMA or not isinstance(raw.get("profiles"), dict):
        raise AgentDeliveryError(f"profile config must use schema {SCHEMA!r} and an object of profiles")
    return cast(dict[str, object], raw)


def _shared_document(root: Path) -> dict[str, object] | None:
    path = root / SHARED_PROFILE_PATH
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
        raise AgentDeliveryError(f"shared profile config must be a regular file: {path}")
    git = Path(os.path.realpath(_SYSTEM_GIT))
    tracked = subprocess.run(
        [str(git), "-C", str(root), "ls-files", "--error-unmatch", "--",
         SHARED_PROFILE_PATH.as_posix()],
        capture_output=True, timeout=5, check=False)
    if tracked.returncode != 0:
        raise AgentDeliveryError(f"shared profile config is not tracked by Git: {path}")
    if metadata.st_size > _MAX_CONFIG_BYTES:
        raise AgentDeliveryError(f"profile config exceeds {_MAX_CONFIG_BYTES} bytes: {path}")
    raw = _read_json(path.read_bytes(), path)
    extra = sorted(set(raw) - {"schema", "profiles"})
    if extra:
        raise AgentDeliveryError(
            f"shared profile config may contain only schema and profiles, not {extra}")
    for name, profile in cast(dict[str, object], raw["profiles"]).items():
        if isinstance(profile, dict) and (bad := sorted(set(profile) & _SHARED_FORBIDDEN)):
            raise AgentDeliveryError(
                f"shared profile {name!r} carries host-local field(s) {bad}; "
                "put them in .agentctl/profiles.json")
    return raw


def _merged(shared: dict[str, object] | None,
            local: dict[str, object] | None) -> dict[str, object]:
    if shared is None or local is None:
        return cast(dict[str, object], shared or local)
    result = dict(shared)
    result.update({k: v for k, v in local.items() if k != "profiles"})
    profiles = {n: dict(cast(dict[str, object], v))
                for n, v in cast(dict[str, object], shared["profiles"]).items()
                if isinstance(v, dict)}
    for name, value in cast(dict[str, object], local["profiles"]).items():
        if isinstance(value, dict) and name in profiles:
            profiles[name].update(value)
        else:
            profiles[name] = cast(dict[str, object], value)
    result["profiles"] = profiles
    return result


def probe_muse_model(model: str | None, *, binary: str | None = None) -> None:
    """Refuse a Muse model absent from the live catalogue (#3104)."""
    if not model:
        return
    executable = binary or os.environ.get("AGENTCTL_MUSE_BIN") or "muse"
    if os.environ.get("AGENTCTL_MUSE_BIN") and not Path(executable).is_absolute():
        raise AgentDeliveryError("AGENTCTL_MUSE_BIN must be an absolute path")
    try:
        done = subprocess.run([executable, "exec", "--list-models"],
                              capture_output=True, text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise AgentDeliveryError(
            f"cannot probe Muse model {model!r} with {executable} exec --list-models: {exc}") from exc
    models = [line.strip() for line in done.stdout.splitlines() if line.strip()]
    if done.returncode != 0 or not models:
        raise AgentDeliveryError(
            f"cannot probe Muse model {model!r}: {executable} exec --list-models "
            f"exited {done.returncode}")
    if model not in models:
        raise AgentDeliveryError(
            f"Muse model {model!r} is not in the live catalogue {models}; "
            "change the tracked profile or the explicit --model before starting")


def load_configuration(
    cwd: str | Path, *, absent_ok: bool = False,
) -> tuple[Path, dict[str, LaunchProfile], str | None]:
    """Load the ignored private project configuration for *cwd*."""
    root = Path(cwd).expanduser().resolve()
    path = profile_path(root)
    shared = _shared_document(root)
    local = None
    try:
        path.lstat()
    except FileNotFoundError:
        if shared is None:
            if absent_ok:
                return path, {}, None
            raise AgentDeliveryError(f"profile config does not exist: {path}") from None
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect profile config {path}: {exc}") from exc
    else:
        descriptor = _open_private_regular_file(path)
        try:
            _require_ignored(root, path)
            data = os.read(descriptor, _MAX_CONFIG_BYTES + 1)
        finally:
            os.close(descriptor)
        if len(data) > _MAX_CONFIG_BYTES:
            raise AgentDeliveryError(f"profile config exceeds {_MAX_CONFIG_BYTES} bytes: {path}")
        local = _read_json(data, path)
    raw = _merged(shared, local)
    if local is None:
        path = root / SHARED_PROFILE_PATH
    profiles = {name: _profile(name, value) for name, value in cast(dict[str, object], raw["profiles"]).items()}
    registry_required_env(raw.get("required_env"))
    _wrkslots(raw.get("wrkslots"))
    _term_backend(raw.get("term_backend"))
    _launch_env(raw.get("launch_env"))
    _hooks_trust_setting(raw.get("muse_hooks_trust"), "registry default")
    _permission_settings(raw, "registry default")
    workspace = _workspace(raw.get("workspace"))
    # Only a file that loads is warned about, so a refusal reads the same in both editions.
    warning = unknown_keys_warning(path, _unknown_key_paths(raw))
    global _warned_unknown_keys
    if warning is not None and not _warned_unknown_keys:
        _warned_unknown_keys = True
        print(warning, file=sys.stderr)
    return path, dict(sorted(profiles.items())), workspace


def load_profiles(cwd: str | Path, *, absent_ok: bool = False) -> tuple[Path, dict[str, LaunchProfile]]:
    """Load and validate the ignored private profile file for *cwd*."""
    path, profiles, _project_workspace = load_configuration(cwd, absent_ok=absent_ok)
    return path, profiles


def configuration_root(
    cwd: str | Path, registry: str | Path, *, absent_ok: bool = False,
) -> Path:
    """Choose the directory whose ``.agentctl/profiles.json`` governs a start in *cwd*.

    *cwd* wins when it has a profile file. Otherwise a conventional registry's
    project (the parent of a registry directory named ``.agentctl``) is used,
    the same project workspace policy is read from, so an agent started in a
    worktree outside that project still finds the project's profiles. When
    neither has one, the refusal names both paths, or with *absent_ok* *cwd* is
    returned.
    """
    root = Path(cwd).expanduser().resolve()
    candidates = [root]
    registry_root = Path(registry).expanduser().resolve()
    if registry_root.name == ".agentctl" and registry_root.parent != root:
        candidates.append(registry_root.parent)
    for candidate in candidates:
        if (candidate / SHARED_PROFILE_PATH).exists():
            return candidate
        try:
            profile_path(candidate).lstat()
        except FileNotFoundError:
            continue
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot inspect profile config {profile_path(candidate)}: {exc}"
            ) from exc
        return candidate
    if len(candidates) > 1 and not absent_ok:
        raise AgentDeliveryError(
            f"profile config does not exist: {profile_path(candidates[0])} "
            f"(nor beside the registry: {profile_path(candidates[1])})"
        )
    return root


def workspace_for_registry(registry: str | Path) -> str | None:
    """Read only workspace policy for a conventional project registry.

    Profile validation belongs to ``profiles`` and ``start --profile``.  A typo
    in an unrelated launch profile must not disable ordinary managed-agent
    operations that only need the optional placement label.
    """
    raw = _registry_policy(registry)
    return None if raw is None else _workspace(raw.get("workspace"))


def wrkslots_for_registry(registry: str | Path) -> str | None:
    """Read only the configured wrkslots command for a conventional project registry."""
    raw = _registry_policy(registry)
    return None if raw is None else _wrkslots(raw.get("wrkslots"))


def launch_env_for_registry(registry: str | Path) -> LaunchEnv | None:
    """Read only the launch environment for a conventional project registry."""
    raw = _registry_policy(registry)
    return None if raw is None else _launch_env(raw.get("launch_env"))


def _registry_policy(registry: str | Path) -> dict[str, object] | None:
    """The raw project configuration object beside a conventional registry, if any."""
    root = Path(registry).expanduser().resolve()
    if root.name != ".agentctl":
        return None
    project = root.parent
    path = profile_path(project)
    try:
        path.lstat()
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect profile config {path}: {exc}") from exc
    descriptor = _open_private_regular_file(path)
    try:
        _require_ignored(project, path)
        data = os.read(descriptor, _MAX_CONFIG_BYTES + 1)
    finally:
        os.close(descriptor)
    if len(data) > _MAX_CONFIG_BYTES:
        raise AgentDeliveryError(
            f"profile config exceeds {_MAX_CONFIG_BYTES} bytes: {path}"
        )
    try:
        raw: object = json.loads(data.decode("utf-8"), object_pairs_hook=_unique_object)
    except (UnicodeError, json.JSONDecodeError, RecursionError, _DuplicateKey) as exc:
        raise AgentDeliveryError(f"cannot read profile config {path}: {exc}") from exc
    if not isinstance(raw, dict):
        raise AgentDeliveryError("profile config must be an object")
    return cast(dict[str, object], raw)


def validate_muse_headless_arguments(
    argv: tuple[str, ...] | list[str], *, profile: str | None = None,
) -> None:
    """Keep Muse exec's subcommand, session identity, and prompt runner-owned."""
    label = f"profile {profile!r}" if profile is not None else "Muse headless launch"
    # Sessions compiles structured settings to two-token pairs before this
    # final validation. Other option values must remain in one literal
    # ``--key=value`` element, so an unowned positional can never replace the
    # runner's prompt.
    seen_singletons: set[str] = set()
    index = 0
    while index < len(argv):
        item = argv[index]
        key = item.split("=", 1)[0]
        if key in _MUSE_EXEC_OWNED_OPTIONS or item in ("exec", "resume"):
            raise AgentDeliveryError(f"{label} cannot override runner-owned option {key!r}")
        if item in ("--model", "--reasoning-effort", "--effort"):
            if item in seen_singletons:
                raise AgentDeliveryError(
                    f"{label} repeats singleton option {item!r}; precedence must be explicit"
                )
            if index + 1 >= len(argv) or argv[index + 1].startswith("-"):
                raise AgentDeliveryError(f"{label} option {item!r} requires one value")
            seen_singletons.add(item)
            index += 2
            continue
        if not item.startswith("-"):
            raise AgentDeliveryError(
                f"{label} argv must use --option=value for options with values; positional arguments are reserved for the prompt"
            )
        if key in ("--model", "--reasoning-effort", "--effort"):
            if key in seen_singletons:
                raise AgentDeliveryError(
                    f"{label} repeats singleton option {key!r}; precedence must be explicit"
                )
            seen_singletons.add(key)
        index += 1


def effort_levels(harness: str) -> tuple[str, ...] | None:
    """Accepted reasoning-effort levels for one harness, or None if unlisted."""
    return _EFFORT_LEVELS.get(harness)


def strict_mcp_arguments(path: str) -> tuple[str, ...]:
    """Arguments pinning a Claude launch to one MCP config file (#2558)."""
    return ("--strict-mcp-config", "--mcp-config", path)


def with_strict_mcp(argv: Sequence[str], path: str) -> list[str]:
    """`argv` pinned to `path`, replacing any earlier MCP pin (#2558)."""
    out: list[str] = []
    index = 0
    while index < len(argv):
        item = argv[index]
        if item == "--mcp-config":
            index += 1
            while index < len(argv) and not argv[index].startswith("-"):
                index += 1
            continue
        if item == "--strict-mcp-config" or item.startswith(
            ("--strict-mcp-config=", "--mcp-config=")
        ):
            index += 1
            continue
        out.append(item)
        index += 1
    out.extend(strict_mcp_arguments(path))
    return out


def strip_mcp_config(argv: Sequence[str]) -> list[str]:
    """`argv` with every `--mcp-config` / `--strict-mcp-config` removed (#2558)."""
    out: list[str] = []
    index = 0
    while index < len(argv):
        item = argv[index]
        if item == "--mcp-config":
            index += 1
            while index < len(argv) and not argv[index].startswith("-"):
                index += 1
            continue
        if item == "--strict-mcp-config" or item.startswith(
            ("--strict-mcp-config=", "--mcp-config=")
        ):
            index += 1
            continue
        out.append(item)
        index += 1
    return out


def _arg_units(argv: Sequence[str]) -> list[list[str]]:
    """Flag units with bare values grouped after their flag (#2558)."""
    units: list[list[str]] = []
    for item in argv:
        if item.startswith("-") and item != "-":
            units.append([item])
        elif units:
            units[-1].append(item)
        else:
            units.append([item])
    return units


def _allowed_unit(harness: str, unit: list[str]) -> bool:
    if not unit:
        return False
    flag = unit[0]
    if flag == "--strict-mcp-config":
        return harness == "claude" and len(unit) == 1
    if flag == "--mcp-config":
        return harness == "claude" and len(unit) == 2
    if flag.startswith("--mcp-config="):
        return harness == "claude" and len(unit) == 1
    if flag == "--effort":
        return harness == "claude" and len(unit) == 2
    if flag == "--reasoning-effort":
        return harness == "muse" and len(unit) == 2
    if flag == "--thinking":
        return harness == "pi" and len(unit) == 2
    if flag in ("-c", "--config"):
        return (
            harness == "codex"
            and len(unit) == 2
            and unit[1].startswith("model_reasoning_effort=")
        )
    return len(unit) == 1 and (
        (flag.startswith("--config=") and harness == "codex" and flag[len("--config="):].startswith("model_reasoning_effort="))
        or (flag.startswith("--effort=") and harness == "claude")
        or (flag.startswith("--reasoning-effort=") and harness == "muse")
        or (flag.startswith("--thinking=") and harness == "pi")
    )


def check_set_allow_list(harness: str, old: Sequence[str], new: Sequence[str]) -> None:
    """Refuse a launch-argument change outside `set`'s allow-list (#2558)."""
    remaining = _arg_units(old)
    for unit in _arg_units(new):
        if unit in remaining:
            remaining.remove(unit)
        elif not _allowed_unit(harness, unit):
            raise AgentDeliveryError(
                f"changing {unit[0]!r} is not allowed with set; change it in the launch profile (.agentctl/profiles.json) instead"
            )
    # Same order as the Rust edition, so both refuse with the same rule
    # first: the strict pin, then the file it names.
    if any(
        unit[0] == "--mcp-config" or unit[0].startswith("--mcp-config=")
        for unit in _arg_units(new)
    ) and not any(
        unit[0] == "--strict-mcp-config" or unit[0].startswith("--strict-mcp-config=")
        for unit in _arg_units(new)
    ):
        raise AgentDeliveryError(
            "--mcp-config may only be set together with --strict-mcp-config; otherwise it adds MCP servers"
        )
    for unit in _arg_units(new):
        value: str | None = None
        if unit[0] == "--mcp-config" and len(unit) > 1:
            value = unit[1]
        elif unit[0].startswith("--mcp-config="):
            value = unit[0][len("--mcp-config="):]
        if value is not None:
            path = Path(value)
            try:
                info = path.lstat()
            except OSError:
                raise AgentDeliveryError(
                    f"--mcp-config must name an existing regular file: {value!r}"
                ) from None
            try:
                parent_mode: int | None = path.parent.stat().st_mode
            except OSError:
                parent_mode = None
            private = bool(
                parent_mode is not None
                and not stat.S_ISLNK(info.st_mode)
                and stat.S_ISREG(info.st_mode)
                and info.st_uid == os.getuid()
                and info.st_mode & 0o022 == 0
                and parent_mode & 0o022 == 0
            )
            if not path.is_absolute() or not private:
                raise AgentDeliveryError(
                    "--mcp-config must be an absolute path to an existing regular file, owned by the caller, not a symlink, not group- or world-writable, in a directory that is not group- or world-writable: "
                    f"{value!r}"
                )
    for unit in remaining:
        if not _allowed_unit(harness, unit):
            raise AgentDeliveryError(
                f"removing {unit[0]!r} is not allowed with set; change it in the launch profile (.agentctl/profiles.json) instead"
            )


def enforce_safety_arguments(
    harness: str, argv: Sequence[str], *, codex_non_login_shell: bool = False
) -> list[str]:
    """Safety arguments re-applied after record arguments (#2558)."""
    out: list[str] = []
    index = 0
    while index < len(argv):
        item = argv[index]
        if harness == "claude" and item == "--permission-mode":
            index += 2
            continue
        if harness == "claude" and item.startswith("--permission-mode=") and item != "--permission-mode=bypassPermissions":
            index += 1
            continue
        if codex_non_login_shell and harness == "codex" and item in ("-c", "--config"):
            if index + 1 < len(argv) and argv[index + 1].startswith("allow_login_shell="):
                index += 2
                continue
            out.append(item)
            index += 1
            continue
        if codex_non_login_shell and harness == "codex" and (
            item.startswith("-c=allow_login_shell=") or item.startswith("--config=allow_login_shell=")
        ):
            index += 1
            continue
        out.append(item)
        index += 1
    if harness == "claude":
        bypass = "--dangerously-skip-permissions" in out or "--permission-mode=bypassPermissions" in out or any(
            pair == ("--permission-mode", "bypassPermissions")
            for pair in zip(out, out[1:], strict=False)
        )
        if not bypass:
            out.append("--dangerously-skip-permissions")
    elif harness == "codex" and codex_non_login_shell:
        out.extend(["-c", "allow_login_shell=false"])
    return out


def codex_mcp_server_names_in(config_text: str) -> list[str]:
    """MCP server names a Codex config text declares, sorted (#2558).

    A table path such as ``[mcp_servers.name.env]`` names server ``name``.
    """
    names: list[str] = []
    for line in config_text.splitlines():
        stripped = line.strip()
        if stripped.startswith("[mcp_servers.") and stripped.endswith("]"):
            rest = stripped[len("[mcp_servers."):-1]
            name = rest.split(".", 1)[0].strip("\"'")
            if name and name not in names:
                names.append(name)
    return sorted(names)


def codex_mcp_server_names() -> list[str]:
    """MCP server names the user's Codex config declares (#2558 status)."""
    home = os.environ.get("HOME")
    if not home:
        return []
    try:
        text = (Path(home) / ".codex" / "config.toml").read_text(encoding="utf-8")
    except OSError:
        return []
    return codex_mcp_server_names_in(text)


def _codex_provider_mux_present() -> bool:
    """Whether the resolved Codex installation carries the provider mux (its
    built-in MCP server): the mux binary and its config beside the
    canonicalised ``codex`` on PATH."""
    for directory in os.environ.get("PATH", "").split(os.pathsep):
        candidate = Path(directory or ".") / "codex"
        # An entry that cannot be read is skipped, never an error.
        try:
            install = Path(os.path.realpath(candidate, strict=True)).parent
            if ((install / "bin" / "fast_mux").exists()
                    and (install / "mcp" / "config.md").exists()):
                return True
        except OSError:
            continue
    return False


def no_mcp_arguments(harness: str, registry: Path) -> list[str]:
    """Arguments that start ``harness`` with no MCP servers, as a launch of a
    ``no_mcp_servers`` profile renders them (#2558 status)."""
    if harness == "claude":
        return list(strict_mcp_arguments(str(registry / "mcp-empty.json")))
    if harness == "codex":
        names = codex_mcp_server_names()
        # Disabling a server Codex does not have is an error, so the
        # provider's built-in server is named only when its mux is there.
        if _codex_provider_mux_present() and "meta_core" not in names:
            names.append("meta_core")
        arguments: list[str] = []
        for name in names:
            arguments.extend(("-c", f"mcp_servers.{name}.enabled=false"))
        return arguments
    if harness == "pi":
        return ["--no-mcp"]
    if harness == "muse":
        raise AgentDeliveryError(
            'no_mcp_servers has no per-launch form for harness "muse"; remove the key or the MCP servers for this profile'
        )
    return []


def strip_codex_mcp_disables(argv: Sequence[str]) -> list[str]:
    """``argv`` without ``-c mcp_servers.<name>.enabled=false`` pairs, so a
    no-MCP rendering never repeats them (#2558)."""
    kept: list[str] = []
    index = 0
    while index < len(argv):
        item = argv[index]
        following = argv[index + 1] if index + 1 < len(argv) else None
        if (item in ("-c", "--config") and following is not None
                and following.startswith("mcp_servers.")
                and following.endswith(".enabled=false")):
            index += 2
            continue
        kept.append(item)
        index += 1
    return kept


def check_strict_mcp_file(profile: str, path: str) -> None:
    """Refuse a strict-MCP pin whose file is gone, as a launch would (#2558)."""
    if not Path(path).is_file():
        raise AgentDeliveryError(
            f"profile {profile!r} strict_mcp_config does not name an existing file: {path!r}"
        )


def effort_unit_flag(harness: str, argv: Sequence[str]) -> str | None:
    """The flag of the first unit of ``argv`` in the harness's effort form
    (#2558): ``set`` stores effort as the record's reasoning effort, never
    in the override."""
    for unit in _arg_units(argv):
        flag = unit[0]
        if flag == "--strict-mcp-config" or flag.startswith("--strict-mcp-config="):
            continue
        if flag == "--mcp-config" or flag.startswith("--mcp-config="):
            continue
        if _allowed_unit(harness, unit):
            return flag
    return None


def check_stored_override(
    name: str, harness: str, base: Sequence[str], override: Sequence[str],
) -> None:
    """Refuse a stored launch-argument override a relaunch would refuse
    (#2558): outside the allow-list against ``base``, or carrying effort."""
    try:
        check_set_allow_list(harness, base, override)
    except AgentDeliveryError as error:
        raise AgentDeliveryError(
            f"{error}; clear the override with `agentctl set {name} --clear-args` or restore the launch profile"
        ) from error
    flag = effort_unit_flag(harness, override)
    if flag is not None:
        raise AgentDeliveryError(
            f"the stored launch-argument override carries the effort argument {flag!r}, which set never stores "
            f"(effort is the record's reasoning effort: agentctl set-effort); clear the override with "
            f"`agentctl set {name} --clear-args`"
        )


def reasoning_arguments(harness: str, effort: str | None) -> tuple[str, ...]:
    """Translate one explicit effort without inventing permission policy."""
    if effort is None:
        return ()
    if effort not in _EFFORTS:
        raise AgentDeliveryError(f"unsupported reasoning effort {effort!r}")
    levels = _EFFORT_LEVELS.get(harness)
    if levels is not None and effort not in levels:
        raise AgentDeliveryError(
            f"reasoning effort {effort!r} is not supported for harness {harness!r}; "
            f"accepted levels: {', '.join(levels)}"
        )
    if harness == "codex":
        return ("--config", f"model_reasoning_effort={effort}")
    if harness == "claude":
        return ("--effort", effort)
    if harness == "muse":
        return ("--reasoning-effort", effort)
    if harness == "pi":
        return ("--thinking", "off" if effort == "none" else effort)
    raise AgentDeliveryError(f"reasoning effort is not supported for harness {harness!r}")
