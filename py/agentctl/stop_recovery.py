"""Render stop refusals from captured authority and argparse's own progress."""
from __future__ import annotations

import argparse
import contextlib
import io
import os
import re
import shlex
import sys
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from typing import NoReturn, TypeVar, cast, overload

from agentctl.errors import AgentCtlError, RecoveryAction


def stop_refusal_message(
    error: BaseException, *, prefix: str, registry: str, herdr_bin: str,
    expected_token: str | None = None, expected_record_sha256: str | None = None,
) -> str:
    """Build one replayable command without reading any replacement state."""
    reason = error.stop_reason if isinstance(error, AgentCtlError) else None
    if reason is None:
        reason = str(error)
    # Defence in depth (#2743 r7): the reason can embed a stored
    # record error; mask it through the shared scan like other stderr.
    from agentctl.agent import display_token_shapes

    reason = display_token_shapes(reason)
    if not reason.strip():
        reason = "stop refused without a reason"
    action = error.recovery_action if isinstance(error, AgentCtlError) else None
    if action is None:
        action = RecoveryAction("doctor")
    from agentctl.subagents import printed_herdr_bin, token_marker, token_matches

    if ((expected_token is not None
            and not (action.token is not None
                     and token_matches(expected_token, action.token)))
            or (expected_record_sha256 is not None
                and expected_record_sha256 != action.record_sha256)):
        action = RecoveryAction("doctor")
    argv = ["agentctl", "--registry=" + os.path.abspath(registry),
            "--herdr-bin=" + printed_herdr_bin(herdr_bin)]
    if (action.command in ("retire-dead-adoption", "retire-dead-native")
            and action.name and action.token
            and "\0" not in action.name and "\0" not in action.token
            and action.record_sha256 is not None
            and re.fullmatch(r"[0-9a-f]{64}", action.record_sha256) is not None):
        argv.extend([
            "stop", action.name, f"--{action.command}",
            "--expected-token=" + token_marker(action.token),
            "--expected-record-sha256=" + action.record_sha256,
        ])
        if action.keep_slot:
            argv.append("--keep-slot")
    elif (action.command in ("stop", "revive") and action.name and action.token
            and "\0" not in action.name and "\0" not in action.token):
        argv.extend([action.command, action.name, "--expected-token=" + token_marker(action.token)])
        if action.command == "stop" and action.record_sha256 is not None:
            argv.extend([
                "--recover-legacy-adoption",
                "--expected-record-sha256=" + action.record_sha256,
            ])
        if action.command == "stop" and action.keep_slot:
            argv.append("--keep-slot")
    else:
        # Rename and move have no generation assertion in their CLI. A delayed
        # printed command could otherwise operate on a later replacement.
        argv.append("doctor")
    return f"{prefix}: {reason}\nRecovery command: {shlex.join(argv)}"


@dataclass
class _ParserContext:
    active: list[object] = field(default_factory=list)
    completed: object | None = None

    def namespace(self) -> argparse.Namespace:
        values: dict[str, object] = {}
        namespaces = self.active or ([self.completed] if self.completed is not None else [])
        for namespace in namespaces:
            values.update(vars(namespace))
        return argparse.Namespace(**values)


_Namespace = TypeVar("_Namespace")

_ARGPARSE_NEEDS_REGROUPING: bool | None = None


def _argparse_needs_regrouping() -> bool:
    """Whether this argparse splits optional positionals around options.

    Older argparse releases match each optional positional (nargs "?" or "*")
    against only the first contiguous block of positional words, so a leaf
    grammar such as NAME [TEXT] --flag rejects "send worker --flag steer"
    with "unrecognized arguments: steer" on Python 3.10 and 3.11.
    Feature-detect instead of naming a version: the behaviour has changed
    inside a patch series before.
    """
    global _ARGPARSE_NEEDS_REGROUPING
    if _ARGPARSE_NEEDS_REGROUPING is not None:
        return _ARGPARSE_NEEDS_REGROUPING

    class _Probe(argparse.ArgumentParser):
        def error(self, message: str) -> NoReturn:
            raise ValueError(message)

        def exit(self, status: int = 0, message: str | None = None) -> NoReturn:
            raise ValueError(message or "exit")

    root = _Probe(add_help=False)
    commands = root.add_subparsers(dest="command")
    child = commands.add_parser("send", add_help=False, help="probe send parser (internal)", description="Internal probe subparser used only to detect whether this argparse build regroups an optional positional after options; it parses a fixed sample argv and is not a user-facing send command.")
    child.add_argument("name")
    child.add_argument("text", nargs="?")
    child.add_argument("--flag", action="store_true")
    try:
        with contextlib.redirect_stderr(io.StringIO()):
            parsed = root.parse_args(["send", "worker", "--flag", "steer"])
    except (SystemExit, ValueError):
        _ARGPARSE_NEEDS_REGROUPING = True
        return True
    text: object = getattr(parsed, "text", None)
    flag: object = getattr(parsed, "flag", None)
    _ARGPARSE_NEEDS_REGROUPING = not (text == "steer" and flag is True)
    return _ARGPARSE_NEEDS_REGROUPING


def _regrouped_leaf_arguments(
    parser: argparse.ArgumentParser, args: Iterable[str]
) -> list[str]:
    """Put a leaf parser's positional words together, ahead of its options.

    Returns the words unchanged unless this argparse needs regrouping, the
    parser is a leaf (no subcommands of its own) with an optional positional,
    and every option word can be classified from the parser's own actions.
    Word order inside each kind is preserved, and positional words stay
    first so an option error (a bad value, an unknown option) still happens
    after they are parsed, as the stop-context capture above relies on. A
    "--" terminator is the exception: its words can look like options, so
    they stay behind it, with the options ahead of it and every positional
    word in one block behind it. Anything unclassifiable (an unknown option,
    an option taking a variable number of values) falls back to the original
    order, where argparse reports its own error.
    """
    values = list(args)
    if not _argparse_needs_regrouping():
        return values
    actions = parser._actions
    if any(isinstance(action, argparse._SubParsersAction) for action in actions):
        return values
    if not any(
        not registered.option_strings
        and registered.nargs in (argparse.OPTIONAL, argparse.ZERO_OR_MORE)
        for registered in actions
    ):
        return values
    options: dict[str, argparse.Action] = {}
    for registered in actions:
        for option in registered.option_strings:
            options[option] = registered
    positionals: list[str] = []
    optionals: list[str] = []
    tail: list[str] | None = None
    index = 0
    while index < len(values):
        word = values[index]
        if word == "--":
            tail = values[index + 1 :]
            break
        if (
            word == "-"
            or not word.startswith("-")
            or (
                parser._negative_number_matcher.match(word)
                and not parser._has_negative_number_optionals
            )
        ):
            positionals.append(word)
            index += 1
            continue
        attached = False
        action: argparse.Action | None
        if word.startswith("--"):
            name, separator, _value = word.partition("=")
            action = options.get(name)
            if action is None and parser.allow_abbrev:
                candidates = {
                    options[option]
                    for option in options
                    if option.startswith("--") and option.startswith(name)
                }
                action = candidates.pop() if len(candidates) == 1 else None
            if action is None:
                return values
            attached = bool(separator)
        else:
            action = options.get(word) or options.get(word[:2])
            if action is None:
                return values
            if len(word) > 2:
                if action.nargs == 0 and not all(
                    options.get(f"-{letter}") is not None
                    and options[f"-{letter}"].nargs == 0
                    for letter in word[1:]
                ):
                    return values
                attached = True
        if action.nargs not in (0, None) and not (
            isinstance(action.nargs, int) and action.nargs > 0
        ):
            return values
        optionals.append(word)
        index += 1
        if attached or action.nargs == 0:
            continue
        count = action.nargs if isinstance(action.nargs, int) else 1
        for _ in range(count):
            if index >= len(values):
                # A value-starved option: regrouping would put the first
                # positional behind it and let it steal that word as its
                # value, turning a usage error into a shifted parse.
                return values
            optionals.append(values[index])
            index += 1
    if tail is None:
        return positionals + optionals
    return optionals + ["--"] + positionals + tail


class StopRecoveryParser(argparse.ArgumentParser):
    """Keep parsed stop context for syntax errors, without inspecting raw argv."""

    _stop_context: _ParserContext | None = None

    @property
    def _context(self) -> _ParserContext:
        if self._stop_context is None:
            self._stop_context = _ParserContext()
        return self._stop_context

    def share_stop_context(self, child: argparse.ArgumentParser) -> None:
        """Let a subparser retain its parent's already parsed global options."""
        if not isinstance(child, StopRecoveryParser):
            raise TypeError("stop recovery requires the same parser class for subcommands")
        child._stop_context = self._context

    @overload
    def parse_known_args(
        self, args: Iterable[str] | None = None, namespace: None = None,
    ) -> tuple[argparse.Namespace, list[str]]:
        """Parse arguments into a new namespace, retaining stop context."""
        ...

    @overload
    def parse_known_args(
        self, args: Iterable[str] | None, namespace: _Namespace,
    ) -> tuple[_Namespace, list[str]]:
        """Parse arguments into the supplied namespace, retaining stop context."""
        ...

    @overload
    def parse_known_args(self, *, namespace: _Namespace) -> tuple[_Namespace, list[str]]:
        """Parse process arguments into the supplied namespace with stop context."""
        ...

    def parse_known_args(
        self, args: Iterable[str] | None = None, namespace: object | None = None,
    ) -> tuple[object, list[str]]:
        """Track the namespace while argparse consumes the ordinary grammar."""
        current = namespace if namespace is not None else argparse.Namespace()
        context = self._context
        if not context.active:
            context.completed = None
        context.active.append(current)
        try:
            regrouped = _regrouped_leaf_arguments(self, args) if args is not None else None
            # argparse copies `args` with list(); typeshed versions differ on Sequence vs Iterable.
            result = super().parse_known_args(cast("Sequence[str] | None", regrouped), current)
            context.completed = result[0]
            return result
        finally:
            context.active.pop()

    @overload
    def parse_known_intermixed_args(
        self, args: Iterable[str] | None = None, namespace: None = None,
    ) -> tuple[argparse.Namespace, list[str]]:
        """Parse intermixed arguments into a new namespace with stop context."""
        ...

    @overload
    def parse_known_intermixed_args(
        self, args: Iterable[str] | None, namespace: _Namespace,
    ) -> tuple[_Namespace, list[str]]:
        """Parse intermixed arguments into the supplied namespace with stop context."""
        ...

    @overload
    def parse_known_intermixed_args(
        self, *, namespace: _Namespace,
    ) -> tuple[_Namespace, list[str]]:
        """Parse intermixed process arguments into the supplied namespace."""
        ...

    def parse_known_intermixed_args(
        self, args: Iterable[str] | None = None, namespace: object | None = None,
    ) -> tuple[object, list[str]]:
        """Track options and positionals across supported intermixed parsers."""
        current = namespace if namespace is not None else argparse.Namespace()
        context = self._context
        if not context.active:
            context.completed = None
        context.active.append(current)
        try:
            result = super().parse_known_intermixed_args(cast("Sequence[str] | None", args), current)
            context.completed = result[0]
            return result
        finally:
            context.active.pop()

    def _stop_registry(self, registry: str) -> str:
        """The registry a parse-error recovery names; the legacy default stands.

        agentctl's parser overrides this with its real resolution, because
        its commands discover upward. The legacy command never did, so
        borrowing that resolution here would name a registry it wouldn't
        have opened.
        """
        return registry

    def error(self, message: str) -> NoReturn:
        """Retain argparse's usage and status, adding advice for a parsed stop."""
        namespace = self._context.namespace()
        if getattr(namespace, "command", None) != "stop":
            super().error(message)
        registry = getattr(namespace, "registry", ".agentctl")
        herdr_bin = getattr(namespace, "herdr_bin", "herdr")
        self.print_usage(sys.stderr)
        self.exit(2, stop_refusal_message(
            ValueError(message), prefix=f"{self.prog}: error",
            registry=self._stop_registry(str(registry)), herdr_bin=str(herdr_bin),
        ) + "\n")
